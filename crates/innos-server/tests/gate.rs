use innos_server::store::{Hosting as _, Screen, ServiceAccess};
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use aws_lc_rs::signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair};
use axum::{
    Extension, Json, Router,
    body::Body,
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{any, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::BodyExt;
use innos::{accounts::Accounts, api::CloudUser, cloud::Cloud, store::Store};
use innos_server::{
    docker::Docker,
    gate::{Gate, Via},
    remote::Remote,
    services::Services,
    tailscale::{Named, Naming, Phase, Snapshot},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener},
    sync::watch,
};

const SERVER: &str = "7f1f5d0e-58a4-4d6c-9c67-0d1b7f0f9a11";
const HOST: &str = "web.adam.innatical.cloud";
const ADDRESS: &str = "adam.innatical.cloud";

fn signing_key() -> PqdsaKeyPair {
    PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[9; 32]).unwrap()
}

struct World {
    via: Via,
    tailnet: watch::Sender<Snapshot>,
    gate: Gate,
    store: Store,
    issuer: String,
    dir: PathBuf,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_secs()
}

fn public(name: &str) -> ServiceAccess {
    ServiceAccess {
        name: name.into(),
        port: None,
        public: true,
        local: false,
        embed: false,
        screen: None,
    }
}

async fn echo(headers: HeaderMap) -> Response {
    if headers.contains_key("x-want-video") {
        return (
            [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
            "frames",
        )
            .into_response();
    }
    let seen: serde_json::Map<_, _> = headers
        .iter()
        .map(|(n, v)| (n.to_string(), json!(v.to_str().unwrap())))
        .collect();
    let mut reply = Json(Value::Object(seen)).into_response();
    let mut set = vec!["__Host-innos_visit=stolen; Path=/; Secure"];
    if headers.contains_key("x-set-cookies") {
        set.extend(["sid=s1; HttpOnly; Path=/", "csrftoken=t1; Max-Age=60"]);
    }
    for cookie in set {
        reply
            .headers_mut()
            .append(header::SET_COOKIE, HeaderValue::from_static(cookie));
    }
    reply
}

fn stub_accounts(dir: &Path) -> Accounts {
    let etc = dir.join("etc");
    let bin = dir.join("bin");
    fs::create_dir_all(etc.join("sudoers.d")).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::write(etc.join("passwd"), "root:x:0:0:root:/root:/bin/bash\n").unwrap();
    fs::write(etc.join("login.defs"), "UID_MIN 1000\nUID_MAX 60000\n").unwrap();
    let script = format!(
        r#"#!/bin/sh
for a; do name="$a"; done
mkdir -p {homes}/"$name"
echo "$name:x:1001:1001::{homes}/$name:/bin/bash" >> {etc}/passwd
"#,
        homes = dir.join("homes").display(),
        etc = etc.display(),
    );
    let useradd = bin.join("useradd");
    fs::write(&useradd, script).unwrap();
    fs::set_permissions(&useradd, fs::Permissions::from_mode(0o755)).unwrap();
    let script = format!(
        r#"#!/bin/sh
new="$2"; home="$5"; old="$7"
mv {homes}/"$old" "$home"
sed -i.bak "s|^$old:\(.*\):{homes}/$old:|$new:\1:$home:|" {etc}/passwd
"#,
        homes = dir.join("homes").display(),
        etc = etc.display(),
    );
    let usermod = bin.join("usermod");
    fs::write(&usermod, script).unwrap();
    fs::set_permissions(&usermod, fs::Permissions::from_mode(0o755)).unwrap();
    Accounts::at(etc, bin)
}

async fn world() -> World {
    world_serving(Router::new().fallback(any(echo))).await
}

async fn world_serving(service: Router) -> World {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, service).await });
    world_with(port).await
}

async fn world_with(port: u16) -> World {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let dir = PathBuf::from("/tmp").join(format!("innos-{}", &id[..12]));
    fs::create_dir_all(dir.join("services/web")).unwrap();
    fs::write(dir.join("services/web/compose.yaml"), "services: {}").unwrap();

    let containers = json!([{
        "Id": "c", "Names": ["/w"], "Image": "i", "State": "running", "Status": "Up",
        "Labels": { "com.docker.compose.project": "innos-web" },
        "Ports": [{ "PrivatePort": 80, "PublicPort": port, "Type": "tcp" }],
    }]);
    let socket = dir.join("docker.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let docker = Router::new().route("/containers/json", get(async move || Json(containers)));
    tokio::spawn(async move { axum::serve(listener, docker).await });

    let api = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", api.local_addr().unwrap());
    let ticket = json!({
        "ticket": "t", "relay": "relay", "issuer": issuer,
        "cloud_url": "https://cloud.innatical.com",
    });
    let public = URL_SAFE_NO_PAD.encode(signing_key().public_key().as_ref());
    let jwks =
        json!({ "keys": [{ "kty": "AKP", "alg": "ML-DSA-65", "kid": "k1", "pub": public }] });
    let service = Router::new()
        .route("/os/servers/{id}/ticket", post(async move || Json(ticket)))
        .route("/.well-known/jwks.json", get(async move || Json(jwks)));
    tokio::spawn(async move { axum::serve(api, service).await });

    let store = innos_server::store::open(&dir.join("innos.db"))
        .await
        .unwrap();
    store
        .save_link(SERVER, "u1", "ada@example.com", ADDRESS)
        .await
        .unwrap();
    store.set_access(true).await.unwrap();
    fs::write(dir.join("device.key"), "A".repeat(43)).unwrap();
    let remote = Remote::new(
        Cloud::new(&issuer, None, store.clone()).unwrap(),
        store.clone(),
        &dir,
    );
    remote.ticket().await.unwrap();
    let docker = Arc::new(Docker::new(socket));
    let services = Services::new(dir.join("services"), docker, store.clone(), "false".into());
    let tailnet = watch::Sender::new(Snapshot::default());
    let gate = Gate {
        direct: None,
        tailnet: tailnet.subscribe(),
        store: store.clone(),
        accounts: stub_accounts(&dir),
        remote,
        services: Arc::new(services),
        cluster: innos_server::cluster::Cluster::new(&dir, "127.0.0.1:0".parse().unwrap(), None),
        data_dir: dir.clone(),
        tickets: Default::default(),
        desktop_local: false,
        published: Arc::new(|| Some("https://cdn.innatical.com/releases/os/server-ui/26.50.1".into())),
        dashboard: Router::new().fallback(async |user: Option<Extension<CloudUser>>| {
            user.map_or_else(
                || "nobody".into(),
                |u| format!("{} {}", u.0.0.username, u.0.0.role),
            )
        }),
    };
    World {
        via: Via::Relay,
        tailnet,
        gate,
        store,
        issuer,
        dir,
    }
}

impl World {
    fn with_direct(&self, stun: &str) -> Arc<Gate> {
        Arc::new(Gate {
            store: self.store.clone(),
            accounts: self.gate.accounts.clone(),
            remote: self.gate.remote.clone(),
            services: self.gate.services.clone(),
            cluster: self.gate.cluster.clone(),
            dashboard: self.gate.dashboard.clone(),
            desktop_local: false,
            published: self.gate.published.clone(),
            data_dir: self.dir.clone(),
            tickets: Default::default(),
            tailnet: self.tailnet.subscribe(),
            direct: Some(innos_server::direct::Direct::new(Some(stun.into()), None)),
        })
    }

    async fn ask(&self, host: &str, path: &str, headers: &[(&str, &str)]) -> Response {
        let mut request = Request::builder().uri(path).header(header::HOST, host);
        for (name, value) in headers {
            if *name == ":method" {
                request = request.method(*value);
            } else {
                request = request.header(*name, *value);
            }
        }
        let client: SocketAddr = "203.0.113.5:4000".parse().unwrap();
        let request = request.body(Body::empty()).unwrap();
        self.gate.handle(request, host, client, self.via).await
    }

    fn token(&self, secret: &str, changes: &[(&str, Value)]) -> String {
        let mut claims = json!({
            "iss": self.issuer, "aud": HOST, "sub": "u1", "server": SERVER,
            "nonce": innos_server::visits::nonce(secret), "exp": now() + 60,
        });
        let mut header = json!({ "alg": "ML-DSA-65", "typ": "visit+jwt", "kid": "k1" });
        for (name, value) in changes {
            if *name == "typ" {
                header["typ"] = value.clone();
            } else {
                claims[name] = value.clone();
            }
        }
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
        let len = signing_key()
            .sign(input.as_bytes(), &mut signature)
            .unwrap();
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(&signature[..len]))
    }

    async fn login(&self, host: &str) -> (String, String) {
        let reply = self
            .ask(host, "/page?x=1", &[("accept", "text/html")])
            .await;
        assert_eq!(reply.status(), StatusCode::SEE_OTHER);
        let to = reply.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .to_owned();
        let cookie = reply.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.contains("Secure") && cookie.contains("HttpOnly"));
        let cookie = cookie.split(';').next().unwrap().to_owned();
        (to, cookie)
    }

    async fn finish_at(&self, host: &str, token: &str, cookie: &str) -> Response {
        let path = format!("/_innos/callback?token={token}");
        self.ask(host, &path, &[("cookie", cookie)]).await
    }

    async fn finish(&self, token: &str, cookie: &str) -> Response {
        let path = format!("/_innos/callback?token={token}");
        self.ask(HOST, &path, &[("cookie", cookie)]).await
    }

    async fn visit(&self) -> String {
        self.visit_at(HOST).await
    }

    async fn visit_at(&self, host: &str) -> String {
        let (_, cookie) = self.login(host).await;
        let secret = cookie.split('=').nth(1).unwrap().split('.').next().unwrap();
        let token = self.token(secret, &[("aud", json!(host))]);
        let reply = self.finish_at(host, &token, &cookie).await;
        assert_eq!(reply.headers()[header::LOCATION], "/page?x=1");
        let cookie = reply.headers()[header::SET_COOKIE].to_str().unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }
}

async fn body(reply: Response) -> Value {
    let bytes = reply.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)))
}

#[tokio::test]
async fn private_services_need_the_owner() {
    let world = world().await;
    let (to, cookie) = world.login(HOST).await;
    assert!(to.starts_with(&format!(
        "https://cloud.innatical.com/open?server={SERVER}&nonce="
    )));
    assert!(to.ends_with("&app=web"));
    let secret = cookie.split('=').nth(1).unwrap().split('.').next().unwrap();
    assert!(!to.contains(secret));
    let api = world.ask(HOST, "/api", &[]).await;
    assert_eq!(api.status(), StatusCode::UNAUTHORIZED);

    for change in [
        ("sub", json!("someone-else")),
        ("server", json!("another-server")),
        ("aud", json!("other.adam.innatical.cloud")),
        ("iss", json!("https://evil.example")),
        ("nonce", json!(innos_server::visits::nonce("guess"))),
        ("exp", json!(now() - 300)),
        ("typ", json!("relay+jwt")),
    ] {
        let token = world.token(secret, std::slice::from_ref(&change));
        let reply = world.finish(&token, &cookie).await;
        assert_eq!(reply.status(), StatusCode::FORBIDDEN, "{change:?}");
    }
    let stolen = world.finish(&world.token(secret, &[]), "x=1").await;
    assert_eq!(stolen.status(), StatusCode::FORBIDDEN);

    let visit = world.visit().await;
    let reply = world.ask(HOST, "/", &[("cookie", &visit)]).await;
    assert_eq!(reply.status(), StatusCode::OK);
    for other in [ADDRESS, "other.adam.innatical.cloud"] {
        let reply = world.ask(other, "/", &[("cookie", &visit)]).await;
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED, "{other}");
    }
    for wrong in [
        "bob.innatical.cloud",
        "a.web.adam.innatical.cloud",
        "evil.example",
    ] {
        let reply = world.ask(wrong, "/", &[("cookie", &visit)]).await;
        assert_eq!(reply.status(), StatusCode::MISDIRECTED_REQUEST);
    }
    world.store.set_access(false).await.unwrap();
    let off = world.ask(HOST, "/", &[("cookie", &visit)]).await;
    assert_eq!(off.status(), StatusCode::MISDIRECTED_REQUEST);
    world.store.set_access(true).await.unwrap();
    let again = world.ask(HOST, "/", &[("cookie", &visit)]).await;
    assert_eq!(again.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn invited_people_get_in_as_themselves_until_removed() {
    let world = world().await;
    world
        .store
        .add_member("eve@example.com", "standard", "eve")
        .await
        .unwrap();
    let enter = async |changes: &[(&str, Value)]| {
        let (_, cookie) = world.login(ADDRESS).await;
        let secret = cookie.split('=').nth(1).unwrap().split('.').next().unwrap();
        let mut changes = changes.to_vec();
        changes.push(("aud", json!(ADDRESS)));
        let token = world.token(secret, &changes);
        world.finish_at(ADDRESS, &token, &cookie).await
    };
    let stranger = enter(&[
        ("sub", json!("u3")),
        ("email", json!("mallory@example.com")),
    ])
    .await;
    assert_eq!(stranger.status(), StatusCode::FORBIDDEN);
    let unclaimed = enter(&[("sub", json!("u2"))]).await;
    assert_eq!(unclaimed.status(), StatusCode::FORBIDDEN);

    let eve = enter(&[("sub", json!("u2")), ("email", json!("Eve@Example.com"))]).await;
    assert_eq!(eve.status(), StatusCode::SEE_OTHER);
    let cookie = eve.headers()[header::SET_COOKIE].to_str().unwrap();
    let visit = cookie.split(';').next().unwrap().to_owned();
    let page = world.ask(ADDRESS, "/api/x", &[("cookie", &visit)]).await;
    assert_eq!(body(page).await, json!("eve@example.com standard"));

    let thief = enter(&[("sub", json!("u4")), ("email", json!("eve@example.com"))]).await;
    assert_eq!(
        thief.status(),
        StatusCode::FORBIDDEN,
        "claimed by the first account"
    );
    let again = enter(&[("sub", json!("u2"))]).await;
    assert_eq!(
        again.status(),
        StatusCode::SEE_OTHER,
        "known by account now"
    );

    let owner = world.visit_at(ADDRESS).await;
    let page = world.ask(ADDRESS, "/api/x", &[("cookie", &owner)]).await;
    assert_eq!(body(page).await, json!("ada@example.com admin"));

    world.store.remove_member("eve@example.com").await.unwrap();
    let gone = world.ask(ADDRESS, "/api/x", &[("cookie", &visit)]).await;
    assert_eq!(gone.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn invited_accounts_follow_the_innaticalid_username() {
    let world = world().await;
    for (email, name) in [("eve@example.com", "eve"), ("bob@example.com", "bob")] {
        world
            .store
            .add_member(email, "standard", name)
            .await
            .unwrap();
        world.gate.accounts.create(name, name, None).await.unwrap();
    }
    world
        .gate
        .accounts
        .create("taken", "taken", None)
        .await
        .unwrap();
    let enter = async |changes: &[(&str, Value)]| {
        let (_, cookie) = world.login(ADDRESS).await;
        let secret = cookie.split('=').nth(1).unwrap().split('.').next().unwrap();
        let mut changes = changes.to_vec();
        changes.push(("aud", json!(ADDRESS)));
        let token = world.token(secret, &changes);
        world.finish_at(ADDRESS, &token, &cookie).await
    };
    let eve = enter(&[
        ("sub", json!("u2")),
        ("email", json!("eve@example.com")),
        ("username", json!("Eve.S")),
    ])
    .await;
    assert_eq!(eve.status(), StatusCode::SEE_OTHER);
    let bob = enter(&[
        ("sub", json!("u3")),
        ("email", json!("bob@example.com")),
        ("username", json!("taken")),
    ])
    .await;
    assert_eq!(bob.status(), StatusCode::SEE_OTHER);

    let members = world.store.members().await.unwrap();
    let name = |email: &str| {
        let member = members.iter().find(|m| m.email == email).unwrap();
        member.linux_user.clone()
    };
    assert_eq!(name("eve@example.com"), "eve-s");
    assert_eq!(name("bob@example.com"), "bob", "the name is taken");
    let accounts = &world.gate.accounts;
    assert!(accounts.find("eve").is_none());
    let eve = accounts.find("eve-s").unwrap();
    assert!(eve.home.ends_with("homes/eve-s") && eve.home.is_dir());
    assert!(accounts.find("bob").is_some());
}

#[tokio::test]
async fn organization_members_get_in_with_their_org_role() {
    let world = world().await;
    world
        .store
        .add_member("eve@example.com", "standard", "eve")
        .await
        .unwrap();
    let enter = async |changes: &[(&str, Value)]| {
        let (_, cookie) = world.login(ADDRESS).await;
        let secret = cookie.split('=').nth(1).unwrap().split('.').next().unwrap();
        let mut changes = changes.to_vec();
        changes.push(("aud", json!(ADDRESS)));
        let token = world.token(secret, &changes);
        world.finish_at(ADDRESS, &token, &cookie).await
    };
    let page = async |reply: Response| {
        assert_eq!(reply.status(), StatusCode::SEE_OTHER);
        let cookie = reply.headers()[header::SET_COOKIE].to_str().unwrap();
        let visit = cookie.split(';').next().unwrap().to_owned();
        body(world.ask(ADDRESS, "/api/x", &[("cookie", &visit)]).await).await
    };
    let sudo = world.dir.join("etc/sudoers.d/innos-dev");
    let dev = |access: Option<&str>| {
        let mut claims = vec![("sub", json!("u5")), ("email", json!("Dev@Corot.dev"))];
        if let Some(access) = access {
            claims.push(("access", json!(access)));
        }
        claims
    };

    let nobody = enter(&dev(None)).await;
    assert_eq!(nobody.status(), StatusCode::FORBIDDEN);
    let bogus = enter(&dev(Some("root"))).await;
    assert_eq!(bogus.status(), StatusCode::FORBIDDEN);

    let standard = enter(&dev(Some("standard"))).await;
    assert_eq!(page(standard).await, json!("dev@corot.dev standard"));
    let members = world.store.members().await.unwrap();
    let member = members.iter().find(|m| m.email == "dev@corot.dev").unwrap();
    assert!(member.via_org);
    assert_eq!(member.linux_user, "dev");
    assert!(
        fs::read_to_string(world.dir.join("etc/passwd"))
            .unwrap()
            .contains("\ndev:")
    );
    assert!(!sudo.exists());

    let admin = enter(&dev(Some("admin"))).await;
    assert_eq!(page(admin).await, json!("dev@corot.dev admin"));
    assert!(sudo.exists());
    let back = enter(&dev(Some("standard"))).await;
    assert_eq!(page(back).await, json!("dev@corot.dev standard"));
    assert!(!sudo.exists());

    let left = enter(&dev(None)).await;
    assert_eq!(left.status(), StatusCode::FORBIDDEN, "org access is gone");

    let other = enter(&[
        ("sub", json!("u6")),
        ("email", json!("dev@elsewhere.dev")),
        ("access", json!("standard")),
    ])
    .await;
    assert_eq!(other.status(), StatusCode::SEE_OTHER);
    let members = world.store.members().await.unwrap();
    let other = members
        .iter()
        .find(|m| m.email == "dev@elsewhere.dev")
        .unwrap();
    assert_eq!(other.linux_user, "dev2");

    let named = enter(&[
        ("sub", json!("u9")),
        ("email", json!("grace@corot.dev")),
        ("username", json!("Grace.H")),
        ("access", json!("standard")),
    ])
    .await;
    assert_eq!(named.status(), StatusCode::SEE_OTHER);
    let members = world.store.members().await.unwrap();
    let named = members
        .iter()
        .find(|m| m.email == "grace@corot.dev")
        .unwrap();
    assert_eq!(
        named.linux_user, "grace-h",
        "named after the innaticalID username"
    );

    let eve = enter(&[
        ("sub", json!("u2")),
        ("email", json!("eve@example.com")),
        ("access", json!("admin")),
    ])
    .await;
    assert_eq!(
        page(eve).await,
        json!("eve@example.com standard"),
        "invited people keep their role"
    );

    let thief = enter(&[
        ("sub", json!("u7")),
        ("email", json!("eve@example.com")),
        ("access", json!("admin")),
    ])
    .await;
    assert_eq!(thief.status(), StatusCode::FORBIDDEN);
    let owner_email = enter(&[
        ("sub", json!("u8")),
        ("email", json!("ada@example.com")),
        ("access", json!("admin")),
    ])
    .await;
    assert_eq!(owner_email.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn confirming_signs_in_again_in_a_small_window() {
    let world = world().await;
    let html = [("accept", "text/html")];
    let service = world.ask(HOST, "/_innos/confirm", &html).await;
    assert!(
        !service.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .contains("reauth"),
        "only the dashboard confirms"
    );
    let reply = world.ask(ADDRESS, "/_innos/confirm", &html).await;
    let to = reply.headers()[header::LOCATION].to_str().unwrap();
    assert!(to.ends_with("&reauth=1"), "{to}");
    let cookie = reply.headers()[header::SET_COOKIE].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let secret = cookie.split('=').nth(1).unwrap().split('.').next().unwrap();
    let signed = now() as i64 - 10;
    let token = world.token(
        secret,
        &[("aud", json!(ADDRESS)), ("auth_time", json!(signed))],
    );
    let done = world.finish_at(ADDRESS, &token, &cookie).await;
    assert_eq!(done.headers()[header::LOCATION], "/_innos/confirmed");
    let visit = done.headers()[header::SET_COOKIE].to_str().unwrap();
    let visit = visit.split(';').next().unwrap().split_once('=').unwrap().1;
    let saved = world
        .store
        .visit(&innos_server::visits::sha256(visit), ADDRESS)
        .await
        .unwrap();
    assert_eq!(saved, Some(("u1".into(), Some(signed))));
    let page = world.ask(ADDRESS, "/_innos/confirmed", &[]).await;
    assert!(
        page.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("script-src 'self'")
    );
    assert!(
        body(page)
            .await
            .as_str()
            .unwrap()
            .contains("/_innos/close.js")
    );
    let script = world.ask(ADDRESS, "/_innos/close.js", &[]).await;
    assert!(
        body(script)
            .await
            .as_str()
            .unwrap()
            .contains("innos-confirmed")
    );
}

#[tokio::test]
async fn services_see_the_visitor_but_never_our_session() {
    let world = world().await;
    let visit = world.visit().await;
    let cookie = format!("theme=planted; __Host-innos_js_theme=dark; {visit}");
    let headers = [
        ("cookie", cookie.as_str()),
        ("x-forwarded-for", "1.2.3.4"),
        ("x-forwarded-proto", "http"),
        ("connection", "x-secret"),
        ("x-secret", "1"),
        ("cf-connecting-ip", "6.6.6.6"),
        ("cf-ipcountry", "XX"),
        ("true-client-ip", "6.6.6.6"),
    ];
    let reply = world.ask(HOST, "/", &headers).await;
    assert!(!reply.headers().contains_key(header::SET_COOKIE));
    let seen = body(reply).await;
    assert_eq!(seen["cookie"], "theme=dark");
    assert_eq!(seen["x-forwarded-for"], "203.0.113.5");
    assert_eq!(seen["x-forwarded-proto"], "https");
    assert_eq!(seen["x-forwarded-host"], HOST);
    assert_eq!(seen["host"], HOST);
    assert!(seen.get("x-secret").is_none());
    for faked in ["cf-connecting-ip", "cf-ipcountry", "true-client-ip"] {
        assert!(seen.get(faked).is_none(), "{faked} reached the service");
    }
}

#[tokio::test]
async fn service_cookies_stay_on_the_server_for_their_visit() {
    let world = world().await;
    let visit = world.visit().await;
    let set = world
        .ask(HOST, "/", &[("cookie", visit.as_str()), ("x-set-cookies", "1")])
        .await;
    let shown: Vec<_> = set.headers().get_all(header::SET_COOKIE).iter().collect();
    assert_eq!(
        shown,
        ["__Host-innos_js_csrftoken=t1; Path=/; Secure; SameSite=Lax; Max-Age=60"]
    );

    let cookie = format!("sid=planted; __Host-innos_js_csrftoken=t1; {visit}");
    let seen = body(world.ask(HOST, "/", &[("cookie", cookie.as_str())]).await).await;
    assert_eq!(seen["cookie"], "sid=s1; csrftoken=t1");

    let other = world.visit().await;
    let seen = body(world.ask(HOST, "/", &[("cookie", other.as_str())]).await).await;
    assert!(seen.get("cookie").is_none());
}

#[tokio::test]
async fn other_sites_cannot_act_as_the_owner() {
    let world = world().await;
    let visit = world.visit().await;
    let send = async |origin: &str, kind: (&str, &str)| {
        let headers = [("cookie", visit.as_str()), ("origin", origin), kind];
        world.ask(HOST, "/", &headers).await.status()
    };
    let own = format!("https://{HOST}");
    for origin in [
        "https://evil.example",
        "https://other.adam.innatical.cloud",
        "null",
    ] {
        assert_eq!(
            send(origin, (":method", "POST")).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(origin, ("upgrade", "websocket")).await,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(send(&own, (":method", "POST")).await, StatusCode::OK);
}

#[tokio::test]
async fn public_services_open_to_anyone_but_the_dashboard_does_not() {
    let world = world().await;
    world
        .store
        .set_service_access(&public("web"))
        .await
        .unwrap();
    let reply = world.ask(HOST, "/", &[]).await;
    assert_eq!(reply.status(), StatusCode::OK);
    let reply = world.ask(ADDRESS, "/", &[]).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    let reply = world.ask(ADDRESS, "/", &[("accept", "text/html")]).await;
    let to = reply.headers()[header::LOCATION].to_str().unwrap();
    assert!(to.starts_with("https://cloud.innatical.com/open") && !to.contains("service="));
}

#[tokio::test]
async fn websockets_pass_through() {
    let service = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = service.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = service.accept().await.unwrap();
        let mut head = vec![0; 2048];
        let count = socket.read(&mut head).await.unwrap();
        let head = String::from_utf8_lossy(&head[..count]).to_lowercase();
        assert!(head.contains("upgrade: websocket") && head.contains("connection: upgrade"));
        socket
            .write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: websocket\r\n\r\n")
            .await
            .unwrap();
        let mut message = [0; 4];
        socket.read_exact(&mut message).await.unwrap();
        socket.write_all(&message).await.unwrap();
    });

    let world = world().await;
    let docker = world.dir.join("ws.sock");
    let containers = json!([{
        "Id": "c", "Names": ["/w"], "Image": "i", "State": "running", "Status": "Up",
        "Labels": { "com.docker.compose.project": "innos-web" },
        "Ports": [{ "PrivatePort": 80, "PublicPort": port, "Type": "tcp" }],
    }]);
    let listener = UnixListener::bind(&docker).unwrap();
    let service = Router::new().route("/containers/json", get(async move || Json(containers)));
    tokio::spawn(async move { axum::serve(listener, service).await });
    world
        .store
        .set_service_access(&public("web"))
        .await
        .unwrap();
    let gate = Arc::new(Gate {
        store: world.store.clone(),
        accounts: world.gate.accounts.clone(),
        remote: world.gate.remote.clone(),
        services: Arc::new(Services::new(
            world.dir.join("services"),
            Arc::new(Docker::new(docker)),
            world.store.clone(),
            "false".into(),
        )),
        cluster: world.gate.cluster.clone(),
        dashboard: Router::new(),
        desktop_local: false,
        published: Arc::new(|| None),
        data_dir: world.dir.clone(),
        tickets: Default::default(),
        tailnet: world.tailnet.subscribe(),
        direct: None,
    });
    let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = front.local_addr().unwrap();
    tokio::spawn(async move {
        let (socket, client) = front.accept().await.unwrap();
        let service = hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
            let gate = gate.clone();
            async move {
                let reply = gate
                    .handle(request.map(Body::new), HOST, client, Via::Relay)
                    .await;
                Ok::<_, std::convert::Infallible>(reply)
            }
        });
        hyper::server::conn::http1::Builder::new()
            .serve_connection(hyper_util::rt::TokioIo::new(socket), service)
            .with_upgrades()
            .await
    });
    let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = format!(
        "GET /ws HTTP/1.1\r\nHost: {HOST}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n"
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(socket.read_u8().await.unwrap());
    }
    assert!(head.starts_with(b"HTTP/1.1 101"));
    socket.write_all(b"ping").await.unwrap();
    let mut echoed = [0; 4];
    socket.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"ping");
}

#[tokio::test]
async fn the_owner_is_admin_without_a_password_until_signing_out() {
    let world = world().await;
    let visit = world.visit_at(ADDRESS).await;
    let cookie = ("cookie", visit.as_str());
    let reply = world.ask(ADDRESS, "/api/status", &[cookie]).await;
    assert_eq!(body(reply).await, "ada@example.com admin");

    let own = format!("https://{ADDRESS}");
    let post = (":method", "POST");
    for headers in [
        vec![cookie, post],
        vec![cookie, post, ("origin", "https://web.adam.innatical.cloud")],
        vec![cookie, post, ("origin", "null")],
    ] {
        let reply = world.ask(ADDRESS, "/api/services", &headers).await;
        assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    }
    let headers = [cookie, post, ("origin", own.as_str())];
    let reply = world.ask(ADDRESS, "/api/services", &headers).await;
    assert_eq!(reply.status(), StatusCode::OK);
    world.ask(ADDRESS, "/_innos/logout", &headers).await;
    let reply = world.ask(ADDRESS, "/api/status", &[cookie]).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn video_is_for_home_only() {
    const AT_HOME: &str = "web.local.adam.innatical.cloud";
    let mut world = world().await;
    world
        .store
        .set_service_access(&public("web"))
        .await
        .unwrap();
    let video = [("x-want-video", "1")];
    let reply = world.ask(HOST, "/", &video).await;
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    assert!(!reply.headers().contains_key("innos-direct-only"));
    assert_eq!(world.ask(HOST, "/", &[]).await.status(), StatusCode::OK);
    let sneaky = world.ask(AT_HOME, "/", &video).await;
    assert_eq!(sneaky.status(), StatusCode::MISDIRECTED_REQUEST);

    world.via = Via::Local;
    let off = world.ask(AT_HOME, "/", &video).await;
    assert_eq!(off.status(), StatusCode::MISDIRECTED_REQUEST);
    world.store.set_local(true).await.unwrap();
    assert_eq!(
        world.ask(AT_HOME, "/", &video).await.status(),
        StatusCode::OK
    );
    let wrong = world.ask(HOST, "/", &video).await;
    assert_eq!(wrong.status(), StatusCode::MISDIRECTED_REQUEST);
    let home = "local.adam.innatical.cloud";
    let reply = world.ask(home, "/", &[("accept", "text/html")]).await;
    let to = reply.headers()[header::LOCATION].to_str().unwrap();
    assert!(to.ends_with("&local=1") && !to.contains("service="));
    let visit = world.visit_at(home).await;
    let reply = world.ask(home, "/", &[("cookie", &visit)]).await;
    assert_eq!(body(reply).await, "ada@example.com admin");
}

async fn relayed(gate: &Arc<Gate>, method: &str, host: &str, path: &str, headers: &[(&str, &str)]) -> Response {
    let mut request = Request::builder().method(method).uri(path).header("host", host);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from("not an offer")).unwrap();
    let client = "203.0.113.5:4000".parse().unwrap();
    gate.serve(request, host, client, Via::Relay).await
}

#[tokio::test]
async fn direct_connections_need_a_sign_in_over_the_relay() {
    use innos_server::direct::{OFFER, SCRIPT};
    let world = world().await;
    let off = Arc::new(Gate { direct: None, ..Arc::into_inner(world.with_direct("")).unwrap() });
    let on = world.with_direct("127.0.0.1:9");
    for (host, other) in [(ADDRESS, HOST), (HOST, ADDRESS)] {
        let visit = world.visit_at(host).await;
        let elsewhere = world.visit_at(other).await;
        let signed_in = ("cookie", visit.as_str());
        let (ours, theirs) = (format!("https://{host}"), format!("https://{other}"));
        let (ours, theirs) = (("origin", ours.as_str()), ("origin", theirs.as_str()));
        let status = async |gate, method, path, headers: &[(&str, &str)]| {
            relayed(gate, method, host, path, headers).await.status()
        };
        assert_ne!(status(&off, "POST", OFFER, &[signed_in, ours]).await, StatusCode::BAD_REQUEST);

        assert_eq!(status(&on, "GET", SCRIPT, &[]).await, StatusCode::OK);
        assert_eq!(status(&on, "GET", OFFER, &[]).await, StatusCode::UNAUTHORIZED);
        let wrong = ("cookie", elsewhere.as_str());
        assert_eq!(status(&on, "GET", OFFER, &[wrong]).await, StatusCode::UNAUTHORIZED);
        assert_eq!(status(&on, "GET", OFFER, &[signed_in]).await, StatusCode::OK);
        assert_eq!(status(&on, "POST", OFFER, &[ours]).await, StatusCode::UNAUTHORIZED);
        for origin in [&[signed_in][..], &[signed_in, theirs]] {
            assert_eq!(status(&on, "POST", OFFER, origin).await, StatusCode::FORBIDDEN);
        }
        let reply = status(&on, "POST", OFFER, &[signed_in, ours]).await;
        assert_eq!(reply, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn screens_and_video_open_through_cloud_but_never_stream_through_it() {
    let world = world_serving(
        Router::new()
            .route("/", get(async || Html("<html><head><title>Screen</title></head></html>")))
            .route("/frames", get(async || {
                let endless = futures_util::stream::pending::<Result<&str, std::io::Error>>();
                ([(header::CONTENT_TYPE, "multipart/x-mixed-replace")], Body::from_stream(endless))
            }))
            .route("/film", get(async || ([(header::CONTENT_TYPE, "video/mp2t")], "film")))
            .route("/clip", get(async || ([(header::CONTENT_TYPE, "video/mp4")], "clip"))),
    )
    .await;
    let gate = world.with_direct("127.0.0.1:9");
    let visit = world.visit_at(HOST).await;
    let signed_in = ("cookie", visit.as_str());
    let load = [signed_in, ("accept", "text/html")];
    let only = |reply: &Response| {
        reply.status() == StatusCode::FORBIDDEN && reply.headers().contains_key("innos-direct-only")
    };
    let socket = [
        signed_in,
        ("origin", "https://web.adam.innatical.cloud"),
        ("connection", "upgrade"),
        ("upgrade", "websocket"),
    ];

    for kind in [Screen::Page, Screen::Windows] {
        let screen = ServiceAccess {
            public: false,
            screen: Some(kind),
            ..public("web")
        };
        world.store.set_service_access(&screen).await.unwrap();
        let page = body(relayed(&gate, "GET", HOST, "/", &load).await).await;
        let page = page.as_str().unwrap();
        assert!(page.contains("</script><script src=\"/_innos/direct.js?service&amp;screen\"></script>"), "{page}");
        assert!(only(&relayed(&gate, "GET", HOST, "/frames", &[signed_in]).await));
        assert!(only(&relayed(&gate, "GET", HOST, "/socket", &socket).await));
        let stranger = relayed(&gate, "GET", HOST, "/", &load[1..]).await;
        assert_eq!(stranger.status(), StatusCode::SEE_OTHER);
    }

    world.store.set_service_access(&public("web")).await.unwrap();
    assert!(only(&relayed(&gate, "GET", HOST, "/film", &[signed_in]).await));
    assert!(only(&relayed(&gate, "GET", HOST, "/clip", &[signed_in]).await));
    let clip = relayed(&gate, "GET", HOST, "/clip", &[]).await;
    assert_eq!(clip.status(), StatusCode::OK);
    let page = body(relayed(&gate, "GET", HOST, "/", &load).await).await;
    assert!(page.as_str().unwrap().contains("/_innos/direct.js?service\""));
    let page = body(relayed(&gate, "GET", HOST, "/", &load[1..]).await).await;
    assert!(!page.as_str().unwrap().contains("/_innos/"), "only for people who signed in");

    let entrance = relayed(&gate, "GET", HOST, "/_innos/sign-in", &load[1..]).await;
    let to = entrance.headers()[header::LOCATION].to_str().unwrap();
    assert!(to.starts_with("https://cloud.innatical.com/open?"), "{to}");
    let entrance = relayed(&gate, "GET", HOST, "/_innos/sign-in", &load).await;
    assert_eq!(entrance.headers()[header::LOCATION], "/");
}

/// Puts a service on this computer behind the gate for a browser to try. `PORT` is the service's.
#[tokio::test]
#[ignore = "runs until it's stopped"]
async fn serve_for_browsers() {
    use innos_server::tls::Tls;
    let port = std::env::var("PORT").unwrap().parse().unwrap();
    let world = world_with(port).await;
    let visit = world.visit_at(HOST).await;
    let access = match std::env::var("KIND").as_deref() {
        Ok("windows") => ServiceAccess {
            public: false,
            screen: Some(Screen::Windows),
            ..public("web")
        },
        Ok("screen") => ServiceAccess {
            public: false,
            screen: Some(Screen::Page),
            ..public("web")
        },
        Ok("public") => public("web"),
        _ => ServiceAccess {
            public: false,
            ..public("web")
        },
    };
    world.store.set_service_access(&access).await.unwrap();

    let outward = tokio::net::UdpSocket::bind("0.0.0.0:0").await.unwrap();
    outward.connect("192.0.2.1:9").await.unwrap();
    let ip = outward.local_addr().unwrap().ip();
    let names = vec![ADDRESS.to_owned(), format!("*.{ADDRESS}")];
    let made = rcgen::generate_simple_self_signed(names).unwrap();
    let tls = Tls::new(&world.dir);
    let (chain, key) = (made.cert.pem(), made.signing_key.serialize_pem());
    tls.set_magic(HOST, &chain, &key).unwrap();
    let gate = world.with_direct(&format!("{ip}:9"));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ready = json!({
        "port": listener.local_addr().unwrap().port(),
        "visit": visit,
    });
    println!("READY {ready}");
    let config = tls.server_config();
    loop {
        let (socket, client) = listener.accept().await.unwrap();
        let (config, gate) = (config.clone(), gate.clone());
        tokio::spawn(innos_server::tunnel::serve_tls(socket, client, config, gate, Via::Relay));
    }
}

#[tokio::test]
async fn cloud_shows_the_desktop_and_home_shows_the_basic_page() {
    let mut world = world().await;
    let reply = world.ask(ADDRESS, "/", &[("accept", "text/html")]).await;
    assert_eq!(reply.status(), StatusCode::SEE_OTHER);

    let visit = world.visit_at(ADDRESS).await;
    let cookie = [("cookie", visit.as_str())];
    let reply = world.ask(ADDRESS, "/", &cookie).await;
    let policy = reply.headers()[header::CONTENT_SECURITY_POLICY].to_str();
    let policy = policy.unwrap().to_owned();
    let sources = "'self' https://cdn.innatical.com";
    assert!(policy.contains(&format!("script-src {sources} 'wasm-unsafe-eval';")));
    assert!(policy.contains(&format!("connect-src {sources};")));
    let page = body(reply).await.to_string();
    assert!(page.contains("https://cdn.innatical.com/releases/os/server-ui/26.50.1/boot.js"));
    let reply = world.ask(ADDRESS, "/index.html", &cookie).await;
    assert_eq!(reply.status(), StatusCode::NOT_FOUND);

    world.store.set_local(true).await.unwrap();
    world.via = Via::Local;
    let home = format!("local.{ADDRESS}");
    let visit = world.visit_at(&home).await;
    let reply = world.ask(&home, "/", &[("cookie", &visit)]).await;
    assert_eq!(body(reply).await, "ada@example.com admin");
}

#[tokio::test]
async fn the_desktop_installs_as_an_app_over_cloud() {
    let world = world().await;
    let icon = "/_innos/app-icon-180.png";
    let reply = world.ask(ADDRESS, icon, &[]).await;
    assert_eq!(reply.status(), StatusCode::OK, "phones fetch icons without signing in");
    assert_eq!(reply.headers()[header::CONTENT_TYPE], "image/png");
    assert_ne!(world.ask(HOST, icon, &[]).await.headers()[header::CONTENT_TYPE], "image/png", "services keep their own");

    let manifest = "/_innos/app.webmanifest";
    assert_ne!(world.ask(ADDRESS, manifest, &[]).await.status(), StatusCode::OK, "it names the server");
    let visit = world.visit_at(ADDRESS).await;
    let cookie = [("cookie", visit.as_str())];
    let reply = body(world.ask(ADDRESS, manifest, &cookie).await).await;
    assert_eq!(reply["display"], "standalone");

    let reply = world.ask(ADDRESS, "/", &cookie).await;
    let policy = reply.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().to_owned();
    assert!(policy.contains("manifest-src 'self';"), "{policy}");
    let page = body(reply).await;
    assert!(page.as_str().unwrap().contains("href=\"/_innos/app.webmanifest\" crossorigin=\"use-credentials\""));
}

#[tokio::test]
async fn developer_tokens_reach_only_the_developer_api_and_never_as_the_owner() {
    let world = world().await;
    let bearer = ("authorization", "Bearer innd_made-up");
    let reply = world
        .ask(ADDRESS, "/api/dev/tokens", &[bearer, (":method", "POST")])
        .await;
    assert_eq!(body(reply).await, "nobody");
    let reply = world.ask(ADDRESS, "/api/services", &[bearer]).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    let reply = world
        .ask(&format!("web.{ADDRESS}"), "/api/dev/check", &[bearer])
        .await;
    assert_ne!(body(reply).await, "nobody");
    let session = ("authorization", "Bearer not-a-dev-token");
    let reply = world.ask(ADDRESS, "/api/dev/check", &[session]).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn webdav_signs_in_on_its_own_and_never_as_the_owner() {
    let world = world().await;
    let text = |reply: Response| async {
        let bytes = reply.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(bytes.to_vec()).unwrap()
    };
    let reply = world
        .ask(ADDRESS, "/files/notes.txt", &[(":method", "PROPFIND")])
        .await;
    assert_eq!(text(reply).await, "nobody");
    let cookie = world.visit_at(ADDRESS).await;
    let reply = world
        .ask(
            ADDRESS,
            "/files/",
            &[(":method", "PUT"), ("cookie", &cookie)],
        )
        .await;
    assert_eq!(text(reply).await, "nobody");
    let reply = world.ask(ADDRESS, "/filesros", &[]).await;
    assert_ne!(reply.status(), StatusCode::OK);
}

#[tokio::test]
async fn embedded_services_sign_in_from_the_desktop() {
    let world = world().await;
    let desktop = world.visit_at(ADDRESS).await;
    let origin = format!("https://{ADDRESS}");
    let mint = async || {
        let headers = [
            (":method", "POST"),
            ("cookie", desktop.as_str()),
            ("origin", origin.as_str()),
        ];
        world.ask(ADDRESS, "/_innos/embed/web", &headers).await
    };
    assert_eq!(mint().await.status(), StatusCode::FORBIDDEN);

    let embedded = ServiceAccess {
        embed: true,
        public: false,
        ..public("web")
    };
    world.store.set_service_access(&embedded).await.unwrap();
    let forged = [
        (":method", "POST"),
        ("cookie", desktop.as_str()),
        ("origin", "https://evil.example"),
    ];
    let reply = world.ask(ADDRESS, "/_innos/embed/web", &forged).await;
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);

    let reply = mint().await;
    assert_eq!(reply.status(), StatusCode::OK);
    let url = body(reply).await["url"].as_str().unwrap().to_owned();
    let path = url
        .strip_prefix(&format!("https://{HOST}"))
        .unwrap()
        .to_owned();
    assert!(path.starts_with("/_innos/enter?ticket="));
    assert_eq!(
        world
            .ask("other.adam.innatical.cloud", &path, &[])
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    let reply = world.ask(HOST, &path, &[]).await;
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    let url = body(mint().await).await["url"].as_str().unwrap().to_owned();
    let path = url
        .strip_prefix(&format!("https://{HOST}"))
        .unwrap()
        .to_owned();
    let reply = world.ask(HOST, &path, &[]).await;
    assert_eq!(reply.status(), StatusCode::SEE_OTHER);
    assert_eq!(reply.headers()[header::LOCATION], "/");
    let cookie = reply.headers()[header::SET_COOKIE].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    assert_eq!(
        world.ask(HOST, &path, &[]).await.status(),
        StatusCode::FORBIDDEN
    );

    let reply = world.ask(HOST, "/", &[("cookie", &cookie)]).await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(
        reply.headers()[header::CONTENT_SECURITY_POLICY],
        format!("frame-ancestors https://{ADDRESS}")
    );
}

#[tokio::test]
async fn screen_services_open_only_at_home_and_windows_by_ticket() {
    let mut world = world().await;
    let streamed = ServiceAccess {
        embed: true,
        screen: Some(Screen::Page),
        ..public("web")
    };
    world.store.set_service_access(&streamed).await.unwrap();
    let reply = world.ask(HOST, "/", &[]).await;
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);

    let desktop = world.visit_at(ADDRESS).await;
    let origin = format!("https://{ADDRESS}");
    let headers = [
        (":method", "POST"),
        ("cookie", desktop.as_str()),
        ("origin", origin.as_str()),
    ];
    let reply = world.ask(ADDRESS, "/_innos/embed/web", &headers).await;
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);

    world.store.set_local(true).await.unwrap();
    world.via = Via::Local;
    let home = format!("local.{ADDRESS}");
    let service_host = format!("web.{home}");
    let windows = ServiceAccess {
        embed: false,
        public: false,
        screen: Some(Screen::Windows),
        ..public("web")
    };
    world.store.set_service_access(&windows).await.unwrap();
    let desktop = world.visit_at(&home).await;
    let origin = format!("https://{home}");
    let mint = async || {
        let headers = [
            (":method", "POST"),
            ("cookie", desktop.as_str()),
            ("origin", origin.as_str()),
        ];
        let reply = world.ask(&home, "/_innos/embed/web", &headers).await;
        assert_eq!(reply.status(), StatusCode::OK);
        let url = body(reply).await["url"].as_str().unwrap().to_owned();
        url.strip_prefix(&format!("wss://{service_host}"))
            .unwrap()
            .to_owned()
    };
    let upgrade = [("connection", "upgrade"), ("upgrade", "websocket")];
    let path = mint().await;
    assert!(path.starts_with("/_innos/socket?ticket="));
    let plain = world.ask(&service_host, &path, &[]).await;
    assert_eq!(plain.status(), StatusCode::FORBIDDEN);

    let path = mint().await;
    let reply = world.ask(&service_host, &path, &upgrade).await;
    assert_ne!(reply.status(), StatusCode::FORBIDDEN);
    let again = world.ask(&service_host, &path, &upgrade).await;
    assert_eq!(again.status(), StatusCode::FORBIDDEN);
    let made_up = "/_innos/socket?ticket=made-up";
    let reply = world.ask(&service_host, made_up, &upgrade).await;
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_tailnet_name_reaches_only_the_dashboard() {
    let mut world = world().await;
    world.via = Via::Tailnet;
    let html = [("accept", "text/html")];
    let off = world.ask("adam.tail1.ts.net", "/", &html).await;
    assert_eq!(off.status(), StatusCode::MISDIRECTED_REQUEST);

    world.tailnet.send_replace(Snapshot {
        phase: Phase::Connected,
        ip: Some("100.101.1.2".parse().unwrap()),
        name: Some("adam.tail1.ts.net".into()),
        https: true,
        services: vec![Named {
            service: "web".into(),
            port: None,
            host: Some("web.tail1.ts.net".into()),
            login_url: None,
            state: Naming::Ready,
            problem: None,
        }],
        ..Snapshot::default()
    });
    let reply = world.ask("adam.tail1.ts.net", "/", &html).await;
    let to = reply.headers()[header::LOCATION].to_str().unwrap();
    assert!(to.contains("&host=adam.tail1.ts.net&host_at="), "{to}");
    assert!(to.contains("&host_sig="), "{to}");

    for wrong in [
        ADDRESS,
        "local.adam.innatical.cloud",
        "web.tail1.ts.net",
        "other.tail1.ts.net",
        "tailnet.adam.innatical.cloud",
    ] {
        let reply = world.ask(wrong, "/", &html).await;
        assert_eq!(reply.status(), StatusCode::MISDIRECTED_REQUEST, "{wrong}");
    }

    let visit = world.visit_at("adam.tail1.ts.net").await;
    let reply = world
        .ask("adam.tail1.ts.net", "/", &[("cookie", &visit)])
        .await;
    assert_eq!(body(reply).await, "ada@example.com admin");

    world.store.set_access(false).await.unwrap();
    let reply = world
        .ask("adam.tail1.ts.net", "/", &[("cookie", &visit)])
        .await;
    assert_eq!(body(reply).await, "ada@example.com admin", "turning Cloud access off keeps the tailnet signed in");
    let reply = world.ask("adam.tail1.ts.net", "/", &html).await;
    assert!(reply.headers().contains_key(header::LOCATION), "and lets people sign in there");
}
