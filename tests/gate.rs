use std::{
    fs,
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use aws_lc_rs::signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair};
use axum::{
    Extension, Json, Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::BodyExt;
use innos::{
    api::Owner,
    apps::Apps,
    docker::Docker,
    gate::{Gate, Via},
    remote::Remote,
    store::{AppAccess, Store},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener},
};

const SERVER: &str = "7f1f5d0e-58a4-4d6c-9c67-0d1b7f0f9a11";
const HOST: &str = "web.adam.innatical.cloud";
const ADDRESS: &str = "adam.innatical.cloud";

fn signing_key() -> PqdsaKeyPair {
    PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[9; 32]).unwrap()
}

struct World {
    via: Via,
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

fn public(name: &str) -> AppAccess {
    AppAccess {
        name: name.into(),
        port: None,
        public: true,
        local: false,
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
    let cookie = ("set-cookie", "__Host-innos_visit=stolen; Path=/; Secure");
    ([cookie], Json(Value::Object(seen))).into_response()
}

async fn world() -> World {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let dir = PathBuf::from("/tmp").join(format!("innos-{}", &id[..12]));
    fs::create_dir_all(dir.join("apps/web")).unwrap();
    fs::write(dir.join("apps/web/compose.yaml"), "services: {}").unwrap();

    let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = app.local_addr().unwrap().port();
    let service = Router::new().fallback(any(echo));
    tokio::spawn(async move { axum::serve(app, service).await });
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

    let store = Store::open(&dir.join("innos.db")).await.unwrap();
    store
        .save_link(SERVER, "u1", "ada@example.com", ADDRESS)
        .await
        .unwrap();
    store.set_access(true).await.unwrap();
    fs::write(dir.join("device.key"), "A".repeat(43)).unwrap();
    let remote = Remote::new(&issuer, store.clone(), &dir).unwrap();
    remote.ticket().await.unwrap();
    let docker = Arc::new(Docker { socket });
    let apps = Apps::new(dir.join("apps"), docker, store.clone(), "false".into());
    let gate = Gate {
        store: store.clone(),
        remote,
        apps: Arc::new(apps),
        dashboard: Router::new().fallback(async |owner: Option<Extension<Owner>>| {
            owner.map_or_else(|| "nobody".into(), |o| o.0.0.account_email)
        }),
    };
    World {
        via: Via::Relay,
        gate,
        store,
        issuer,
        dir,
    }
}

impl World {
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
            "nonce": innos::visits::nonce(secret), "exp": now() + 60,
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
        let path = format!("/_innatical/callback?token={token}");
        self.ask(host, &path, &[("cookie", cookie)]).await
    }

    async fn finish(&self, token: &str, cookie: &str) -> Response {
        let path = format!("/_innatical/callback?token={token}");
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
async fn private_apps_need_the_owner() {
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
        ("nonce", json!(innos::visits::nonce("guess"))),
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
async fn apps_see_the_visitor_but_never_our_session() {
    let world = world().await;
    let visit = world.visit().await;
    let cookie = format!("theme=dark; {visit}");
    let headers = [
        ("cookie", cookie.as_str()),
        ("x-forwarded-for", "1.2.3.4"),
        ("x-forwarded-proto", "http"),
        ("connection", "x-secret"),
        ("x-secret", "1"),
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
async fn public_apps_open_to_anyone_but_the_dashboard_does_not() {
    let world = world().await;
    world.store.set_app_access(&public("web")).await.unwrap();
    let reply = world.ask(HOST, "/", &[]).await;
    assert_eq!(reply.status(), StatusCode::OK);
    let reply = world.ask(ADDRESS, "/", &[]).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    let reply = world.ask(ADDRESS, "/", &[("accept", "text/html")]).await;
    let to = reply.headers()[header::LOCATION].to_str().unwrap();
    assert!(to.starts_with("https://cloud.innatical.com/open") && !to.contains("app="));
}

#[tokio::test]
async fn websockets_pass_through() {
    let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = app.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = app.accept().await.unwrap();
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
    world.store.set_app_access(&public("web")).await.unwrap();
    let gate = Arc::new(Gate {
        store: world.store.clone(),
        remote: world.gate.remote.clone(),
        apps: Arc::new(Apps::new(
            world.dir.join("apps"),
            Arc::new(Docker { socket: docker }),
            world.store.clone(),
            "false".into(),
        )),
        dashboard: Router::new(),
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
    assert_eq!(body(reply).await, "ada@example.com");

    let own = format!("https://{ADDRESS}");
    let post = (":method", "POST");
    for headers in [
        vec![cookie, post],
        vec![cookie, post, ("origin", "https://web.adam.innatical.cloud")],
        vec![cookie, post, ("origin", "null")],
    ] {
        let reply = world.ask(ADDRESS, "/api/apps", &headers).await;
        assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    }
    let headers = [cookie, post, ("origin", own.as_str())];
    let reply = world.ask(ADDRESS, "/api/apps", &headers).await;
    assert_eq!(reply.status(), StatusCode::OK);
    world.ask(ADDRESS, "/_innatical/logout", &headers).await;
    let reply = world.ask(ADDRESS, "/api/status", &[cookie]).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn video_is_for_home_only() {
    const AT_HOME: &str = "web.local.adam.innatical.cloud";
    let mut world = world().await;
    world.store.set_app_access(&public("web")).await.unwrap();
    let video = [("x-want-video", "1")];
    let reply = world.ask(HOST, "/", &video).await;
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    let text = body(reply).await;
    assert!(
        text.as_str()
            .unwrap()
            .contains("local.adam.innatical.cloud")
    );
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
    assert!(to.ends_with("&local=1") && !to.contains("app="));
    let visit = world.visit_at(home).await;
    let reply = world.ask(home, "/", &[("cookie", &visit)]).await;
    assert_eq!(body(reply).await, "ada@example.com");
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
    assert!(policy.contains("script-src https://cloud.innatical.com;"));
    assert!(policy.contains("connect-src 'self';"));
    let page = body(reply).await.to_string();
    assert!(page.contains("https://cloud.innatical.com/desktop/desktop.js"));
    let reply = world.ask(ADDRESS, "/index.html", &cookie).await;
    assert_eq!(reply.status(), StatusCode::NOT_FOUND);

    world.store.set_local(true).await.unwrap();
    world.via = Via::Local;
    let home = format!("local.{ADDRESS}");
    let visit = world.visit_at(&home).await;
    let reply = world.ask(&home, "/", &[("cookie", &visit)]).await;
    assert_eq!(body(reply).await, "ada@example.com");
}

#[tokio::test]
async fn developer_tokens_reach_only_the_developer_api_and_never_as_the_owner() {
    let world = world().await;
    let bearer = ("authorization", "Bearer innd_made-up");
    let reply = world
        .ask(ADDRESS, "/api/dev/tokens", &[bearer, (":method", "POST")])
        .await;
    assert_eq!(body(reply).await, "nobody");
    let reply = world.ask(ADDRESS, "/api/apps", &[bearer]).await;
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
