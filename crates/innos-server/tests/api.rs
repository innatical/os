use innos_server::store::{Hosting as _, Screen, ServiceAccess};
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    http::{Request, StatusCode, header},
    routing::{get, post},
};
use http_body_util::BodyExt;
use innos::{
    accounts::Accounts,
    api::{self, Server},
    auth::{self, Auth},
    cloud::Cloud,
    error::AppError,
    files::Files,
    native::Native,
    ratelimit::Limiter,
    seats::Seat,
    store::{Mode, Store},
};
use innos_server::{
    docker::Docker,
    node::{Hooks, Hosted, Node},
    port::{self, Port},
    remote::Remote,
    server_ui::ServerUi,
    services::{Opens, Services},
};
use serde_json::{Value, json};

const PASSWORD: &str = "a long enough password";

struct Harness {
    server: Node,
    cluster: Arc<innos_server::cluster::Cluster>,
    store: Store,
    services: Arc<Services>,
    native: Arc<Native>,
    front: Arc<Port>,
    remote: Arc<Remote>,
    dir: PathBuf,
    _opened_seats: tokio::sync::mpsc::UnboundedReceiver<innos::seats::Opened>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn stub_docker(dir: &Path) -> PathBuf {
    let path = dir.join("docker");
    let script = format!(
        r#"#!/bin/sh
printf '%s|%s|%s\n' "$*" "$DOCKER_HOST" "$CARGO" >> {}
if grep -q broken "$7" 2>/dev/null; then echo 'bad compose file' >&2; exit 1; fi
case "$3" in innos-*) while grep -q "$3 " {slow} 2>/dev/null; do sleep 0.1; done;; esac
case "$*" in
  "volume ls "*) printf 'innos-web_data\tinnos-web\tdata\n'; exit 0;;
  *"du -sk /data"*) echo '8 /data'; exit 0;;
  *"tar -czf"*|*"tar -cf"*) printf 'snapshot'; exit 0;;
  *"tar -xzf"*|*"tar -xf"*)
    if rm {breaks} 2>/dev/null; then echo 'no space left' >&2; exit 1; fi
    cat > {restored}; exit 0;;
esac
case "$*" in *" pull "*) if grep -q missing-image "$7"; then echo 'image not found' >&2; exit 1; fi;; esac
case "$*" in *"config --format json --no-env-resolution")
  if grep -q privileged "$7"; then
    echo '{{"name":"'"$3"'","services":{{"web":{{"privileged":true}}}}}}'
  else
    echo '{{"name":"'"$3"'","services":{{"web":{{}}}}}}'
  fi;;
esac
case "$*" in *" config") echo 'services:'; echo '  hb: {{image: homebridge}}  # casaos';; esac
case "$*" in *"config --format json")
  if grep -q casaos "$7"; then
    echo '{{"x-casaos":{{"port_map":"8581"}},"services":{{"hb":{{"network_mode":"host"}}}}}}'
  elif [ -n "$DB_PASSWORD" ]; then
    echo '{{"services":{{"web":{{"image":"y","environment":{{"DB_PASSWORD":"'"$DB_PASSWORD"'"}}}}}}}}'
  elif grep -q hostnet "$7"; then
    echo '{{"services":{{"a":{{"network_mode":"host"}}}}}}'
  else
    echo '{{"services":{{"web":{{"ports":[{{"target":80,"published":"8080","protocol":"tcp"}}]}},"db":{{}}}}}}'
  fi;;
esac
"#,
        dir.join("calls").display(),
        slow = dir.join("slow").display(),
        breaks = dir.join("breaks-once").display(),
        restored = dir.join("restored").display()
    );
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn stub_accounts(dir: &Path) -> Accounts {
    let etc = dir.join("etc");
    let bin = dir.join("bin");
    let home = dir.join("homes");
    fs::create_dir_all(&etc).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::write(etc.join("passwd"), "root:x:0:0:root:/root:/bin/bash\n").unwrap();
    fs::write(etc.join("shadow"), "root:*:20000:0:99999:7:::\n").unwrap();
    fs::write(etc.join("login.defs"), "UID_MIN 1\n").unwrap();
    let id = |flag: &str| {
        let out = std::process::Command::new("id").arg(flag).output().unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let scripts = [
        (
            "useradd",
            format!(
                r#"#!/bin/sh
for a; do name="$a"; done
comment=""; prev=""
for a; do [ "$prev" = "--comment" ] && comment="$a"; prev="$a"; done
mkdir -p {home}/"$name"
echo "$name:x:{uid}:{gid}:$comment:{home}/$name:/bin/bash" >> {etc}/passwd
echo "$name:!:20000:0:99999:7:::" >> {etc}/shadow
echo "useradd $*" >> {calls}
"#,
                etc = etc.display(),
                home = home.display(),
                uid = id("-u"),
                gid = id("-g"),
                calls = dir.join("account-calls").display()
            ),
        ),
        (
            "chpasswd",
            format!(
                r#"#!/bin/sh
read line
name="${{line%%:*}}"; hash="${{line#*:}}"
awk -F: -v OFS=: -v n="$name" -v h="$hash" '$1==n{{$2=h}}1' {etc}/shadow > {etc}/shadow.new
mv {etc}/shadow.new {etc}/shadow
echo "chpasswd $*" >> {calls}
"#,
                etc = etc.display(),
                calls = dir.join("account-calls").display()
            ),
        ),
    ];
    for (name, script) in scripts {
        let path = bin.join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    Accounts::at(etc, bin)
}

fn add_linux_user(dir: &Path, name: &str, hash: &str) {
    let home = dir.join("files/home").join(name);
    fs::create_dir_all(&home).unwrap();
    let mut passwd = fs::read_to_string(dir.join("etc/passwd")).unwrap();
    passwd.push_str(&format!(
        "{name}:x:1500:1500:{name}:{}:/bin/bash\n",
        home.display()
    ));
    fs::write(dir.join("etc/passwd"), passwd).unwrap();
    let mut shadow = fs::read_to_string(dir.join("etc/shadow")).unwrap();
    shadow.push_str(&format!("{name}:{hash}:20000:0:99999:7:::\n"));
    fs::write(dir.join("etc/shadow"), shadow).unwrap();
}

/// Repeats what it's sent as output, then says bye as an error, like Docker without a terminal.
async fn fake_session(request: Request<Body>) -> axum::response::Response {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    tokio::spawn(async move {
        let session = hyper::upgrade::on(request).await.unwrap();
        let mut session = hyper_util::rt::TokioIo::new(session);
        let mut typed = Vec::new();
        session.read_to_end(&mut typed).await.unwrap();
        for (from, text) in [(1, typed.as_slice()), (2, b"bye")] {
            let head = [from, 0, 0, 0, 0, 0, 0, text.len() as u8];
            session.write_all(&head).await.unwrap();
            session.write_all(text).await.unwrap();
        }
        session.shutdown().await.unwrap();
    });
    axum::response::Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "tcp")
        .body(Body::empty())
        .unwrap()
}

async fn harness() -> Harness {
    harness_with("http://127.0.0.1:9").await
}

async fn harness_with(api_url: &str) -> Harness {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let dir = PathBuf::from("/tmp").join(format!("innos-{}", &id[..12]));
    fs::create_dir(&dir).unwrap();
    let socket = dir.join("docker.sock");
    let containers = json!([{
        "Id": "c1", "Names": ["/innos-web-web-1"], "Image": "nginx", "State": "running",
        "Status": "Up 2 hours", "Labels": { "com.docker.compose.project": "innos-web", "secret": "s" },
        "Ports": [{ "IP": "0.0.0.0", "PrivatePort": 80, "PublicPort": 8080, "Type": "tcp" }],
    }, {
        "Id": "c2", "Names": ["/innos-host-a-1"], "Image": "nginx", "State": "running",
        "Status": "Up 2 hours", "Labels": { "com.docker.compose.project": "innos-host" },
    }, {
        "Id": "c3", "Names": ["/hb-hb-1"], "Image": "homebridge", "State": "running",
        "Status": "Up 2 days", "Labels": {
            "com.docker.compose.project": "hb",
            "com.docker.compose.project.config_files": dir.join("hb/docker-compose.yml"),
            "com.docker.compose.project.working_dir": dir.join("hb"),
        },
    }, {
        "Id": "c4", "Names": ["/innos-hb-hb-1"], "Image": "homebridge", "State": "running",
        "Status": "Up 1 second", "Labels": { "com.docker.compose.project": "innos-hb" },
    }, {
        "Id": "c5", "Names": ["/matter-server"], "Image": "matter", "State": "running",
        "Status": "Up 2 days", "Labels": {
            "com.docker.compose.project": "matter",
            "com.docker.compose.project.config_files": "/data/compose/1/docker-compose.yml",
            "com.docker.compose.project.working_dir": "/data/compose/1",
        },
    }, {
        "Id": "c6", "Names": ["/portainer"], "Image": "portainer", "State": "running",
        "Status": "Up 2 days", "Labels": { "com.docker.compose.project": "Old_Portainer" },
        "Mounts": [{ "Type": "bind", "Source": dir.join("portainer"), "Destination": "/data" }],
    }, {
        "Id": "c7", "Names": ["/loose"], "Image": "redis", "State": "exited",
        "Status": "Exited (0) 3 days ago", "Labels": {},
    }]);
    for file in [
        "hb/docker-compose.yml",
        "portainer/compose/1/docker-compose.yml",
    ] {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "services: {}").unwrap();
    }
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let fake = Router::new()
        .route("/containers/json", get(async move || Json(containers)))
        .route(
            "/networks",
            get(async || Json(json!([{ "Name": "innos-mesh", "IPAM": { "Config": [{ "Gateway": "127.0.0.1" }] } }]))),
        )
        .route("/containers/{id}/exec", post(async || Json(json!({ "Id": "e1" }))))
        .route("/exec/e1/start", post(fake_session))
        .route(
            "/exec/e1/json",
            get(async || Json(json!({ "Running": false, "ExitCode": 3, "Pid": 0 }))),
        );
    tokio::spawn(async move { axum::serve(listener, fake).await });

    let store = innos_server::store::open(&dir.join("innos.db"))
        .await
        .unwrap();
    let front_store = store.clone();
    let cloud = Cloud::new(api_url, None, store.clone()).unwrap();
    let remote = Remote::new(cloud.clone(), store.clone(), &dir);
    let docker = Arc::new(Docker::new(socket));
    let services = Arc::new(
        Services::new(
            dir.join("services"),
            docker.clone(),
            store.clone(),
            stub_docker(&dir),
        )
        .settle_after(Duration::ZERO, Duration::from_millis(300)),
    );
    let native = Arc::new(Native::new(dir.join("native"), dir.join("native-data")).unwrap());
    let cluster_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let cluster = innos_server::cluster::Cluster::new(
        &dir,
        ([127, 0, 0, 1], cluster_port).into(),
        Some(format!("127.0.0.1:{cluster_port}")),
    );
    cluster.serve_services(services.clone());
    remote.use_cluster(&cluster);
    let embeds =Arc::new(innos_server::embeds::Embeds::new(
        services.clone(),
        cluster.clone(),
        store.clone(),
        port::local_tls(&dir).unwrap(),
        "127.0.0.1:8090".parse().unwrap(),
    ));
    let vaults = innos::vault::Vaults::new(store.clone(), &dir);
    vaults.use_link(Arc::new(innos_server::node::VaultLink {
        remote: remote.clone(),
        cluster: cluster.clone(),
    }));
    vaults.start().await.unwrap();
    let (seats, opened_seats) = innos::seats::Seats::new(&dir.join("seat"));
    let seats = Arc::new(seats);
    let core = Arc::new(Server {
        role: Arc::new(Hooks {
            docker: docker.clone(),
            remote: remote.clone(),
            cluster: cluster.clone(),
        }),
        vaults,
        linux: innos::linux::Linux::new(cloud.clone()),
        auth: Auth::new(store.clone(), &dir, stub_accounts(&dir))
            .await
            .unwrap(),
        cloud,
        limiter: Limiter::default(),
        native: native.clone(),
        files: Files::new(dir.join("files"), dir.join("trash")).unwrap(),
        updater: innos::update::Updater::new(&dir, innos::release::Flavor::Server),
        data_dir: dir.clone(),
        seats: seats.clone(),
        search: innos::search::Search::new(&dir),
    });
    let tailscale = Arc::new(
        innos_server::tailscale::Tailscale::new(
            &dir,
            services.clone(),
            cluster.clone(),
            core.vaults.clone(),
            Arc::new(innos_server::tls::Tls::new(&dir)),
            "127.0.0.1:0".parse().unwrap(),
        ),
    );
    let server = Node::new(Hosted {
        tailscale,
        core,
        deployer: Default::default(),
        sync: Arc::new(
            innos_server::sync::Syncer::new(&dir, &dir.join("files"), services.clone()).unwrap(),
        ),
        cluster,
        embeds,
        remote: remote.clone(),
        services: services.clone(),
        docker,
        packages: Arc::new(innos_server::packages::Packages::new(&dir, store.clone())),
        terminals: Default::default(),
    });
    let cluster = server.cluster.clone();
    let handle = server.clone();
    cluster.replicate(&store, Some(stub_accounts(&dir)));
    let ui = ServerUi::new(None, &dir, None).unwrap();
    let setup = innos_server::api::setup_router(server.clone(), ui.clone());
    let extra = innos_server::api::extra(server.clone(), ui);
    let dashboard = api::router(server.core.clone(), extra);
    cluster.serve_api(dashboard.clone());
    let front = Arc::new(Port {
        store: front_store,
        setup,
        dashboard,
        tls: port::local_tls(&dir).unwrap(),
        tailnet: handle.tailscale.snapshot.subscribe(),
    });
    Harness {
        server: handle,
        cluster,
        store,
        services,
        native,
        front,
        remote,
        dir,
        _opened_seats: opened_seats,
    }
}

impl Harness {
    async fn call(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if !token.is_empty() {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let address: SocketAddr = ([192, 168, 1, 20], 5000).into();
        let response = self.front.answer(request, address, true).await;
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn raw(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = request.body(Body::from(body.to_vec())).unwrap();
        let address: SocketAddr = ([192, 168, 1, 20], 5000).into();
        let response = self.front.answer(request, address, true).await;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, headers, bytes.to_vec())
    }

    async fn get(&self, path: &str, token: &str) -> (StatusCode, Value) {
        self.call("GET", path, token, Value::Null).await
    }

    fn code(&self) -> Option<String> {
        auth::setup_code(&self.dir).unwrap()
    }

    async fn plain(&self, from: &str, path: &str, code: &str) -> (StatusCode, Value) {
        let method = if path == "/api/status" || path == "/" {
            "GET"
        } else {
            "POST"
        };
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "server.local:8090")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Setup {code}"))
            .body(Body::from("{}"))
            .unwrap();
        let address = SocketAddr::new(from.parse().unwrap(), 5000);
        let response = self.front.answer(request, address, false).await;
        let status = response.status();
        let to = response.headers().get(header::LOCATION).cloned();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (
            status,
            to.map_or(body, |to| json!({ "to": to.to_str().unwrap() })),
        )
    }

    async fn go_local(&self) {
        let code = self.code().unwrap();
        let (status, _) = self.plain("192.168.1.20", "/api/setup/local", &code).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_ne!(self.code().unwrap(), code);
    }

    async fn set_up(&self) -> String {
        self.go_local().await;
        let body = json!({ "code": self.code(), "username": "Ada", "password": PASSWORD });
        let (status, reply) = self.call("POST", "/api/setup", "", body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply["token"].as_str().unwrap().to_owned()
    }

    async fn seat_call_with(
        &self,
        method: &str,
        path: &str,
        seat: Option<Seat>,
        body: Value,
    ) -> (StatusCode, Value) {
        self.seat_request(method, path, "", seat, Some(body)).await
    }

    async fn seat_call(
        &self,
        method: &str,
        path: &str,
        token: &str,
        seat: Option<Seat>,
    ) -> (StatusCode, Value) {
        self.seat_request(method, path, token, seat, None).await
    }

    async fn seat_request(
        &self,
        method: &str,
        path: &str,
        token: &str,
        seat: Option<Seat>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if !token.is_empty() {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
        let mut request = request.body(body).unwrap();
        let loopback: SocketAddr = ([127, 0, 0, 1], 0).into();
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(loopback));
        if let Some(seat) = seat {
            request.extensions_mut().insert(seat);
        }
        let response = tower::ServiceExt::oneshot(self.front.dashboard.clone(), request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.dir.join("calls")).unwrap_or_default()
    }
}

fn opens(local: bool) -> Opens {
    Opens {
        local,
        embed: false,
        screen: None,
    }
}

#[tokio::test]
async fn search_needs_a_sign_in_and_remembers_what_was_chosen() {
    let server = harness().await;
    let token = server.set_up().await;
    for (method, path) in [("GET", "/api/search?q=notes"), ("POST", "/api/search/open"), ("GET", "/api/search/settings")] {
        let (status, _) = server.call(method, path, "", json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    let (status, found) = server.get("/api/search?q=notes", &token).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert!(found["files"].is_array());
    let pick = json!({ "query": "no", "key": "app/notes" });
    let (status, _) = server.call("POST", "/api/search/picks", &token, pick.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, opened) = server.call("POST", "/api/search/open", &token, json!({})).await;
    assert_eq!(opened["picks"], json!([pick]));
    let (status, _) = server.call("PUT", "/api/search/settings", &token, json!({ "files": false, "apps": { "gone": false } })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, settings) = server.get("/api/search/settings", &token).await;
    assert_eq!(settings["files"], false);
    assert!(settings["apps"].is_array());
    let (status, _) = server.call("DELETE", "/api/search/picks", &token, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, opened) = server.call("POST", "/api/search/open", &token, json!({})).await;
    assert_eq!(opened["picks"], json!([]));
}

#[tokio::test]
async fn only_the_setup_code_claims_a_server_and_only_once() {
    let server = harness().await;
    let first = server.code().unwrap();
    for (from, code, expected) in [
        ("203.0.113.9", first.as_str(), StatusCode::FORBIDDEN),
        ("192.168.1.20", "0000-0000-0000-0000", StatusCode::FORBIDDEN),
        ("192.168.1.20", "", StatusCode::FORBIDDEN),
        ("192.168.1.20", first.as_str(), StatusCode::NO_CONTENT),
    ] {
        let (status, _) = server.plain(from, "/api/setup/check", code).await;
        assert_eq!(status, expected, "{from}");
    }
    let (status, _) = server.plain("192.168.1.20", "/", "").await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "setup shows the interface, or waits for it"
    );
    let (status, _) = server.call("POST", "/api/setup", "", json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = server.plain("192.168.1.20", "/api/setup", &first).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    server.go_local().await;
    let (status, reply) = server.plain("192.168.1.20", "/api/status", "").await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(reply["to"], "https://server.local:8090/");
    let body = json!({ "code": first, "username": "ada", "password": PASSWORD });
    let (_, reply) = server.call("POST", "/api/setup", "", body).await;
    assert_eq!(reply["error"], "wrong_setup_code");

    let code = server.code().unwrap();
    let mode = fs::metadata(server.dir.join("setup-code"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    let body = |code: &str, password: &str| json!({ "code": code, "username": "ada", "password": password });
    let (status, reply) = server
        .call(
            "POST",
            "/api/setup",
            "",
            body("0000-0000-0000-0000", PASSWORD),
        )
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::FORBIDDEN, &json!("wrong_setup_code"))
    );
    let (_, reply) = server
        .call("POST", "/api/setup", "", body("", PASSWORD))
        .await;
    assert_eq!(reply["error"], "wrong_setup_code");
    let (_, reply) = server
        .call("POST", "/api/setup", "", body(&code, "short"))
        .await;
    assert_eq!(reply["error"], "invalid_password");

    let typed = code.to_lowercase().replace('-', " ");
    let (status, reply) = server
        .call("POST", "/api/setup", "", body(&typed, PASSWORD))
        .await;
    assert_eq!(status, StatusCode::OK);
    let token = reply["token"].as_str().unwrap();
    let (_, me) = server.get("/api/status", token).await;
    assert_eq!(me["user"]["username"], "ada");
    assert_eq!(me["user"]["role"], "admin");
    assert_eq!(me["setup_required"], false);
    assert!(server.code().is_none());

    let (_, reply) = server
        .call("POST", "/api/setup", "", body(&code, PASSWORD))
        .await;
    assert_eq!(reply["error"], "already_set_up");
}

#[tokio::test]
async fn setup_guesses_are_limited() {
    let server = harness().await;
    for _ in 0..10 {
        let (_, reply) = server
            .plain("192.168.1.9", "/api/setup/check", "nope")
            .await;
        assert_eq!(reply["error"], "wrong_setup_code");
    }
    let code = server.code().unwrap();
    let (status, _) = server.plain("192.168.1.9", "/api/setup/check", &code).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    server.go_local().await;
    let body = json!({ "code": "wrong", "username": "ada", "password": PASSWORD });
    for _ in 0..10 {
        let (_, reply) = server.call("POST", "/api/setup", "", body.clone()).await;
        assert_eq!(reply["error"], "wrong_setup_code");
    }
    let (status, _) = server.call("POST", "/api/setup", "", body).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn signs_in_out_and_limits_guesses() {
    let server = harness().await;
    server.set_up().await;
    let body = |name: &str, password: &str| json!({ "username": name, "password": password });

    let (status, reply) = server
        .call("POST", "/api/login", "", body(" ADA ", PASSWORD))
        .await;
    assert_eq!(status, StatusCode::OK);
    let token = reply["token"].as_str().unwrap().to_owned();
    assert_eq!(server.get("/api/system", &token).await.0, StatusCode::OK);
    let (status, _) = server
        .call("POST", "/api/logout", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        server.get("/api/system", &token).await.0,
        StatusCode::UNAUTHORIZED
    );

    for attempt in 0..19 {
        let name = if attempt % 2 == 0 { "ada" } else { "nobody" };
        let (_, reply) = server
            .call("POST", "/api/login", "", body(name, "wrong"))
            .await;
        assert_eq!(reply["error"], "invalid_credentials");
    }
    let (status, _) = server
        .call("POST", "/api/login", "", body("ada", PASSWORD))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn nothing_works_without_a_token() {
    let server = harness().await;
    server.set_up().await;
    for (method, path) in [
        ("GET", "/api/system"),
        ("GET", "/api/containers"),
        ("GET", "/api/services"),
        ("POST", "/api/services"),
        ("DELETE", "/api/services/web"),
        ("POST", "/api/services/web/start"),
        ("POST", "/api/logout"),
    ] {
        for token in ["", "wrong"] {
            let body = json!({ "name": "web", "compose": "x", "delete_volumes": true });
            let (status, _) = server.call(method, path, token, body).await;
            let open = path == "/api/logout" && token == "wrong";
            let expected = if open {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::UNAUTHORIZED
            };
            assert_eq!(status, expected, "{method} {path}");
        }
    }
    assert!(server.calls().is_empty());
    assert_eq!(server.get("/api/nope", "").await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        server.get("/../etc/passwd", "").await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn installs_runs_and_removes_services() {
    let server = harness().await;
    let token = server.set_up().await;
    let install = |name: &str, compose: &str| json!({ "name": name, "compose": compose });

    for bad in ["../x", "Web", "", "-a"] {
        let (status, _) = server
            .call(
                "POST",
                "/api/services",
                &token,
                install(bad, "services: {}"),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, reply) = server
        .call("POST", "/api/services", &token, install("bad", "broken"))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(reply["detail"], "bad compose file");
    assert!(!server.dir.join("services/bad").exists());

    let (status, _) = server
        .call(
            "POST",
            "/api/services",
            &token,
            install("web", "services: {}"),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, reply) = server
        .call("POST", "/api/services", &token, install("web", "x"))
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::CONFLICT, &json!("service_exists"))
    );

    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services[0]["name"], "web");
    assert_eq!(services[0]["status"], "running");
    assert_eq!(services[0]["containers"][0]["ports"][0]["public"], 8080);
    assert!(services[0]["containers"][0].get("labels").is_none());

    for action in ["start", "stop", "restart"] {
        let path = format!("/api/services/web/{action}");
        let (status, _) = server.call("POST", &path, &token, Value::Null).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let (status, _) = server
        .call("POST", "/api/services/web/exec", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = server
        .call("POST", "/api/services/nope/start", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let body = json!({ "delete_volumes": false });
    let (status, _) = server
        .call("DELETE", "/api/services/web", &token, body.clone())
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!server.dir.join("services/web").exists());
    let (status, _) = server
        .call("DELETE", "/api/services/web", &token, body)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let calls = server.calls();
    assert!(calls.contains("--project-name innos-web"));
    assert!(calls.contains("down --remove-orphans|unix://"));
    assert!(!calls.contains("--volumes"));
    assert!(
        calls.lines().all(|line| line.ends_with('|')),
        "environment leaked"
    );
}

#[derive(Clone, Default)]
struct Innatical(Arc<std::sync::Mutex<(Vec<String>, &'static str, bool, Value)>>);

async fn fake_innatical(state: Innatical) -> String {
    use axum::{extract::Path as Segment, extract::State, routing::post};
    const ID: &str = "7f1f5d0e-58a4-4d6c-9c67-0d1b7f0f9a11";
    type Handler = State<Innatical>;

    async fn start(State(s): Handler, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        {
            let mut state = s.0.lock().unwrap();
            state.0.push("start".into());
            state.3 = body.clone();
        }
        use aws_lc_rs::signature::{ML_DSA_65, UnparsedPublicKey};
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let decode = |name: &str| {
            URL_SAFE_NO_PAD
                .decode(body[name].as_str().unwrap())
                .unwrap()
        };
        let public = decode("public_key");
        assert_eq!(public.len(), 1952);
        let message = format!(
            "innos/agent/v1\npair\n{}\n{}\n{}",
            body["public_key"].as_str().unwrap(),
            body["name"].as_str().unwrap(),
            body["timestamp"]
        );
        UnparsedPublicKey::new(&ML_DSA_65, &public)
            .verify(message.as_bytes(), &decode("signature"))
            .unwrap();
        let reply = json!({
            "id": ID, "code": "ABCD-1234", "expires_at": 4_000_000_000_u64,
            "url": "https://cloud.innatical.com/link?code=ABCD-1234",
        });
        (StatusCode::CREATED, Json(reply))
    }
    async fn act(
        State(s): Handler,
        Segment((_, id, action)): Segment<(String, String, String)>,
    ) -> (StatusCode, Json<Value>) {
        assert_eq!(id, ID);
        let mut state = s.0.lock().unwrap();
        state.0.push(action.clone());
        if state.2 {
            return (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" })));
        }
        let account = json!({ "id": "u1", "email": "ada@example.com" });
        let status = state.1;
        let account = if status == "approved" {
            account
        } else {
            Value::Null
        };
        (
            StatusCode::OK,
            Json(
                json!({ "status": status, "account": account, "address": "adam.innatical.cloud" }),
            ),
        )
    }

    let service = Router::new()
        .route("/os/pairings", post(start))
        .route("/os/{kind}/{id}/{action}", post(act))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, service).await });
    url
}

async fn wait_for(server: &Harness, token: &str, status: &str) {
    for _ in 0..40 {
        let (_, view) = server.get("/api/remote", token).await;
        if view["pairing"]["status"] == status {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    panic!("never became {status}");
}

#[tokio::test]
async fn links_only_to_the_account_the_admin_confirmed() {
    let innatical = Innatical::default();
    innatical.0.lock().unwrap().1 = "pending";
    let server = harness_with(&fake_innatical(innatical.clone()).await).await;
    let token = server.set_up().await;
    for (method, path) in [
        ("GET", "/api/remote"),
        ("DELETE", "/api/remote"),
        ("POST", "/api/remote/pair"),
        ("POST", "/api/remote/confirm"),
        ("POST", "/api/remote/cancel"),
    ] {
        let body = json!({ "account_id": "u1" });
        let (status, _) = server.call(method, path, "", body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }

    let confirm = |id: &str| json!({ "account_id": id });
    let (_, reply) = server
        .call("POST", "/api/remote/confirm", &token, confirm("u1"))
        .await;
    assert_eq!(reply["error"], "no_pairing");

    let (_, view) = server
        .call("POST", "/api/remote/pair", &token, Value::Null)
        .await;
    assert_eq!(view["pairing"]["code"], "ABCD-1234");
    assert_eq!(view["fingerprint"].as_str().unwrap().len(), 19);
    assert!(view["link"].is_null());
    let mode = fs::metadata(server.dir.join("device.key"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let (_, reply) = server
        .call("POST", "/api/remote/confirm", &token, confirm("u1"))
        .await;
    assert_eq!(reply["error"], "no_pairing");

    innatical.0.lock().unwrap().1 = "approved";
    wait_for(&server, &token, "approved").await;
    let (_, reply) = server
        .call("POST", "/api/remote/confirm", &token, confirm("u2"))
        .await;
    assert_eq!(reply["error"], "no_pairing");
    assert!(
        !innatical
            .0
            .lock()
            .unwrap()
            .0
            .contains(&"confirm".to_owned())
    );
    let (status, _) = server
        .call("POST", "/api/remote/confirm", &token, confirm("u1"))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, view) = server.get("/api/remote", &token).await;
    assert_eq!(view["link"]["account_email"], "ada@example.com");
    assert_eq!(view["link"]["address"], "adam.innatical.cloud");
    assert!(view["pairing"].is_null());
    let (_, reply) = server
        .call("POST", "/api/remote/pair", &token, Value::Null)
        .await;
    assert_eq!(reply["error"], "already_linked");

    let (status, _) = server
        .call("DELETE", "/api/remote", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, view) = server.get("/api/remote", &token).await;
    assert!(view["link"].is_null() && view["fingerprint"].is_null());
    assert_eq!(innatical.0.lock().unwrap().0.last().unwrap(), "unlink");
}

#[tokio::test(flavor = "multi_thread")]
async fn any_server_links_the_whole_cluster() {
    let innatical = Innatical::default();
    innatical.0.lock().unwrap().1 = "approved";
    let url = fake_innatical(innatical.clone()).await;
    let a = harness_with(&url).await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" })).await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" })).await;
    let (_, join) = a.get("/api/cluster/token", &token).await;
    let b = harness_with(&url).await;
    fs::write(b.dir.join("edition"), "pro").unwrap();
    b.cluster.join(join["token"].as_str().unwrap()).await.unwrap();
    for _ in 0..100 {
        if b.store.has_users().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let login = json!({ "username": "ada", "password": PASSWORD });
    let (_, reply) = b.call("POST", "/api/login", "", login).await;
    let there = reply["token"].as_str().unwrap().to_owned();
    let (_, view) = b.call("POST", "/api/remote/pair", &there, Value::Null).await;
    assert_eq!(view["pairing"]["code"], "ABCD-1234", "{view}");
    assert_eq!(view["cluster"], "Lab");
    assert!(!b.dir.join("device.key").exists(), "the leader pairs for everyone");
    wait_for(&a, &token, "approved").await;
    let (_, view) = b.get("/api/remote", &there).await;
    assert_eq!(view["pairing"]["status"], "approved");
    let (status, _) = b
        .call("POST", "/api/remote/confirm", &there, json!({ "account_id": "u1" }))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    for _ in 0..100 {
        if b.dir.join("device.key").exists() && b.store.link().await.unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(b.store.link().await.unwrap().unwrap().address, "adam.innatical.cloud");
    assert_eq!(
        fs::read_to_string(a.dir.join("device.key")).unwrap(),
        fs::read_to_string(b.dir.join("device.key")).unwrap(),
    );
    let started = innatical.0.lock().unwrap().3.clone();
    assert_eq!((&started["name"], &started["servers"]), (&json!("Lab"), &json!(2)));
}

#[tokio::test]
async fn forgets_a_link_removed_elsewhere_but_not_when_offline() {
    let dir = PathBuf::from("/tmp").join(format!("innos-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&dir).unwrap();
    let innatical = Innatical::default();
    innatical.0.lock().unwrap().1 = "approved";
    let url = fake_innatical(innatical.clone()).await;
    let store = innos_server::store::open(&dir.join("innos.db"))
        .await
        .unwrap();
    let id = "7f1f5d0e-58a4-4d6c-9c67-0d1b7f0f9a11";
    store
        .save_link(id, "u1", "ada@example.com", "adam.innatical.cloud")
        .await
        .unwrap();
    fs::write(dir.join("device.key"), "A".repeat(43)).unwrap();

    let offline = Remote::new(
        Cloud::new("http://127.0.0.1:9", None, store.clone()).unwrap(),
        store.clone(),
        &dir,
    );
    assert!(offline.check().await.is_err());
    assert!(store.link().await.unwrap().is_some());

    let remote = Remote::new(
        Cloud::new(&url, None, store.clone()).unwrap(),
        store.clone(),
        &dir,
    );
    remote.check().await.unwrap();
    assert!(store.link().await.unwrap().is_some());
    innatical.0.lock().unwrap().2 = true;
    remote.check().await.unwrap();
    assert!(store.link().await.unwrap().is_none());
    assert!(!dir.join("device.key").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn setup_can_unlink_a_leftover_link() {
    let innatical = Innatical::default();
    let server = harness_with(&fake_innatical(innatical.clone()).await).await;
    let code = server.code().unwrap();
    let store = &server.front.store;
    store
        .save_link(
            "7f1f5d0e-58a4-4d6c-9c67-0d1b7f0f9a11",
            "u1",
            "ada@example.com",
            "adam.innatical.cloud",
        )
        .await
        .unwrap();
    let (status, reply) = server
        .plain("192.168.1.20", "/api/setup/cloud", &code)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["error"], "already_linked");
    let (status, _) = server
        .plain("192.168.1.20", "/api/setup/cloud/unlink", "")
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(store.link().await.unwrap().is_some());

    let (status, _) = server
        .plain("192.168.1.20", "/api/setup/cloud/unlink", &code)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(store.link().await.unwrap().is_none());
    assert_eq!(server.code().unwrap(), code);
    let (status, view) = server
        .plain("192.168.1.20", "/api/setup/cloud", &code)
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
}

#[tokio::test]
async fn cloud_needs_no_password_and_closes_plain_http() {
    let innatical = Innatical::default();
    innatical.0.lock().unwrap().1 = "approved";
    let server = harness_with(&fake_innatical(innatical.clone()).await).await;
    let code = server.code().unwrap();
    let (status, view) = server
        .plain("192.168.1.20", "/api/setup/cloud", &code)
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["pairing"]["code"], "ABCD-1234");
    let (status, _) = server.plain("192.168.1.20", "/api/setup/cloud", "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let id = "7f1f5d0e-58a4-4d6c-9c67-0d1b7f0f9a11";
    let store = &server.front.store;
    store
        .save_link(id, "u1", "ada@example.com", "adam.innatical.cloud")
        .await
        .unwrap();
    store.set_access(true).await.unwrap();
    store.set_mode(Mode::Cloud).await.unwrap();
    for path in ["/", "/api/status", "/api/setup/check", "/api/setup/local"] {
        let (status, reply) = server.plain("192.168.1.20", path, &code).await;
        assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(reply["to"], "https://adam.innatical.cloud/");
    }
    use tower::ServiceExt;
    let as_owner = async |method: &str, path: &str, body: Value| {
        let owner = innos::store::User {
            id: "u1".into(),
            username: "ada@example.com".into(),
            role: "admin".into(),
        };
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .extension(innos::api::CloudUser(owner, None))
            .body(Body::from(body.to_string()))
            .unwrap();
        server.front.dashboard.clone().oneshot(request).await.unwrap().status()
    };
    let off = json!({ "on": false });
    assert_eq!(as_owner("PUT", "/api/remote/access", off).await, StatusCode::CONFLICT);
    assert!(store.link().await.unwrap().unwrap().access);
    store.set_access(false).await.unwrap();
    assert_eq!(as_owner("POST", "/api/tailscale/disconnect", Value::Null).await, StatusCode::CONFLICT);
    let (status, _) = server.plain("192.168.1.20", "/", &code).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    server.server.tailscale.snapshot.send_replace(innos_server::tailscale::Snapshot {
        phase: innos_server::tailscale::Phase::Connected,
        ip: Some("100.101.1.2".parse().unwrap()),
        name: Some("adam.tail1.ts.net".into()),
        https: true,
        ..Default::default()
    });
    let (_, reply) = server.plain("192.168.1.20", "/", &code).await;
    assert_eq!(reply["to"], "https://adam.tail1.ts.net/");
    for on in [true, false, true] {
        let status = as_owner("PUT", "/api/remote/access", json!({ "on": on })).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{on}");
    }
    let body = json!({ "code": code, "username": "eve", "password": PASSWORD });
    let (status, _) = server.call("POST", "/api/setup", "", body).await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);

    fs::write(server.dir.join("device.key"), "A".repeat(43)).unwrap();
    innatical.0.lock().unwrap().2 = true;
    server.remote.check().await.unwrap();
    assert_eq!(store.mode().await.unwrap(), Mode::Setup);
    assert_ne!(server.code().unwrap(), code);
}

#[tokio::test]
async fn cloud_closes_service_ports_and_going_local_opens_them() {
    let server = harness().await;
    let token = server.set_up().await;
    let closed = server.dir.join("services/web/innos.closed.yaml");
    let body = json!({ "name": "web", "compose": "services: {}" });
    let (status, _) = server.call("POST", "/api/services", &token, body).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(!closed.exists());

    let store = &server.front.store;
    store.set_mode(Mode::Cloud).await.unwrap();
    server.services.reconcile().await.unwrap();
    let text = fs::read_to_string(&closed).unwrap();
    assert!(text.contains("\"web\":\n    ports: !override ["));
    assert!(text.contains("\"host_ip\":\"127.0.0.1\"") && text.contains("\"8080\""));
    assert!(!text.contains("db"));
    let calls = server.calls();
    let last = calls.lines().last().unwrap();
    assert!(last.contains("innos.closed.yaml up --detach"));
    server.services.reconcile().await.unwrap();
    assert_eq!(server.calls(), calls);

    let job = server.services.begin("host", "install").unwrap();
    let host = server
        .services
        .install(job, "host", "hostnet", opens(false), None)
        .await;
    assert!(host.is_err() && !server.dir.join("services/host").exists());

    let job = server.services.begin("host", "install").unwrap();
    server
        .services
        .install(job, "host", "hostnet", opens(true), None)
        .await
        .unwrap();
    let access = |name: &str, local| ServiceAccess {
        name: name.into(),
        port: None,
        public: false,
        local,
        embed: false,
        screen: None,
    };
    let stuck = server.services.set_access(access("host", false)).await;
    assert!(matches!(stuck, Err(AppError::Api(_, "host_network"))));
    assert!(
        store
            .service_access()
            .await
            .unwrap()
            .iter()
            .any(|a| a.name == "host" && a.local)
    );

    server
        .services
        .set_access(access("web", true))
        .await
        .unwrap();
    assert!(!closed.exists());
    assert!(
        !server
            .calls()
            .lines()
            .last()
            .unwrap()
            .contains("innos.closed.yaml")
    );
    server.services.reconcile().await.unwrap();
    assert!(!closed.exists());
    server
        .services
        .set_access(access("web", false))
        .await
        .unwrap();
    assert!(closed.exists());

    store.set_mode(Mode::Local).await.unwrap();
    server.services.reconcile().await.unwrap();
    assert!(!closed.exists());
    let calls = server.calls();
    assert!(!calls.lines().last().unwrap().contains("innos.closed.yaml"));

    let streamed = ServiceAccess {
        screen: Some(Screen::Page),
        embed: true,
        ..access("web", false)
    };
    store.set_service_access(&streamed).await.unwrap();
    server.services.reconcile().await.unwrap();
    assert!(closed.exists());
    let opened = ServiceAccess {
        public: true,
        ..access("web", true)
    };
    server.services.set_access(opened).await.unwrap();
    let saved = store.service_access().await.unwrap();
    let web = saved.iter().find(|a| a.name == "web").unwrap();
    assert!(!web.public && !web.local && web.screen == Some(Screen::Page));
    assert!(closed.exists());
}

#[tokio::test]
async fn lists_the_store_from_innatical() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let catalog = json!({ "services": [{ "id": "memos", "compose": "services: {}" }] });
    let fake = Router::new().route("/store/services", get(async move || Json(catalog)));
    tokio::spawn(async move { axum::serve(listener, fake).await });

    let server = harness_with(&url).await;
    let token = server.set_up().await;
    let (status, _) = server.get("/api/store/services", "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = server.get("/api/store/services", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["services"][0]["id"], "memos");

    let offline = harness_with("http://127.0.0.1:9").await;
    let token = offline.set_up().await;
    let (status, body) = offline.get("/api/store/services", &token).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "innatical_unreachable");
}

#[tokio::test]
async fn store_services_cannot_reach_the_server_but_owners_can() {
    let server = harness().await;
    let token = server.set_up().await;
    let compose = "services:\n  web:\n    image: x:{{version}}\n    privileged: true\n";
    let body = json!({ "name": "web", "compose": compose, "version": "1.0", "digest": DIGEST });
    let (status, reply) = server.call("POST", "/api/services", &token, body).await;
    assert_ne!(status, StatusCode::CREATED);
    assert!(reply.to_string().contains("run privileged"), "{reply}");
    assert!(!server.dir.join("services/web").exists());
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services.as_array().map(Vec::len), Some(0));

    let body = json!({ "name": "web", "compose": compose });
    let (status, _) = server.call("POST", "/api/services", &token, body).await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn installs_a_store_version_and_updates_it_keeping_its_values() {
    let server = harness().await;
    let token = server.set_up().await;
    let template = |image: &str| {
        format!(
            "services:\n  web:\n    image: {image}:{{{{version}}}}\n    ports: [\"{{{{port}}}}:80\"]\n    environment:\n      KEY: \"{{{{secret:KEY}}}}\"\n      TZ: \"{{{{timezone}}}}\"\n"
        )
    };
    let compose = || fs::read_to_string(server.dir.join("services/web/compose.yaml")).unwrap();
    let unpinned = json!({ "name": "web", "compose": template("memos"), "version": "1.0" });
    let (status, reply) = server.call("POST", "/api/services", &token, unpinned).await;
    assert_eq!(
        (status, reply["error"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_digest"))
    );
    let wrong = json!({ "name": "web", "compose": template("memos"), "version": "1.0", "digest": "sha256:AB" });
    let (status, _) = server.call("POST", "/api/services", &token, wrong).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body = json!({ "name": "web", "compose": template("memos"), "version": "1.0", "digest": DIGEST, "timezone": "Europe/London" });
    let (status, _) = server.call("POST", "/api/services", &token, body).await;
    assert_eq!(status, StatusCode::CREATED);
    let first = compose();
    assert!(first.contains(&format!("image: memos:1.0@{DIGEST}\n")));
    assert!(first.contains("TZ: \"Europe/London\""));
    assert!(!first.contains("{{"));
    let port = first
        .split("ports: [\"")
        .nth(1)
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .to_owned();
    let key = first
        .split("KEY: \"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(key.len(), 43);
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services[0]["version"], "1.0");

    let update = |image: &str, version: &str| json!({ "compose": template(image), "version": version, "digest": DIGEST, "timezone": "UTC" });
    let (status, _) = server
        .call(
            "PUT",
            "/api/services/web/version",
            &token,
            update("memos", "2.0"),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let second = compose();
    assert!(second.contains("image: memos:2.0"));
    assert!(second.contains(&format!("\"{port}:80\"")) && second.contains(&key));
    assert!(server.calls().contains(" pull --ignore-buildable|"));

    let (status, reply) = server
        .call(
            "PUT",
            "/api/services/web/version",
            &token,
            update("missing-image", "3.0"),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(reply["detail"], "image not found");
    assert_eq!(compose(), second);
    assert!(!server.dir.join("services/web/innos.previous.yaml").exists());
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services[0]["version"], "2.0");

    let bad = json!({ "compose": template("x"), "version": "1 0" });
    let (status, _) = server
        .call("PUT", "/api/services/web/version", &token, bad)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let custom = json!({ "name": "host", "compose": "services: {}" });
    server.call("POST", "/api/services", &token, custom).await;
    let (status, reply) = server
        .call(
            "PUT",
            "/api/services/host/version",
            &token,
            update("memos", "2.0"),
        )
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::CONFLICT, &json!("not_from_store"))
    );
}

async fn background(server: &Harness, token: &str, method: &str, path: &str, body: Value) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("prefer", "respond-async")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let request = request.body(Body::from(body.to_string())).unwrap();
    let address: SocketAddr = ([192, 168, 1, 20], 5000).into();
    let response = server.front.answer(request, address, true).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    for _ in 0..100 {
        let (_, jobs) = server.get("/api/jobs", token).await;
        if let Some(job) = jobs.as_array().unwrap().iter().find(|j| j["done"] == true) {
            return job.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the job never finished");
}

#[tokio::test]
async fn installs_in_the_background_and_reports_how_it_went() {
    let server = harness().await;
    let token = server.set_up().await;
    let body = json!({ "name": "web", "compose": "services: {}" });
    let job = background(&server, &token, "POST", "/api/services", body).await;
    assert_eq!(
        (job["name"].as_str(), job["action"].as_str()),
        (Some("web"), Some("install"))
    );
    assert!(job["error"].is_null());
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services[0]["name"], "web");
}

#[tokio::test]
async fn refuses_an_service_that_never_starts_and_cleans_up() {
    let server = harness().await;
    let token = server.set_up().await;
    let body = json!({ "name": "ghost", "compose": "services: {}" });
    let job = background(&server, &token, "POST", "/api/services", body).await;
    assert_eq!(job["error"], "compose_failed");
    assert!(
        job["detail"]
            .as_str()
            .unwrap()
            .starts_with("ghost didn't stay running.")
    );
    assert!(!server.dir.join("services/ghost").exists());
    assert!(server.calls().contains("down --remove-orphans"));
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services, json!([]));
}

#[tokio::test]
async fn goes_back_when_an_update_was_interrupted() {
    let server = harness().await;
    let dir = server.dir.join("services/web");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("compose.yaml"), "image: new").unwrap();
    fs::write(dir.join("innos.previous.yaml"), "image: old").unwrap();
    server.services.recover().await.unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("compose.yaml")).unwrap(),
        "image: old"
    );
    assert!(!dir.join("innos.previous.yaml").exists());
    assert!(server.calls().contains("up --detach --remove-orphans"));
}

#[tokio::test]
async fn home_network_services_are_reached_on_their_own_port() {
    let server = harness().await;
    let token = server.set_up().await;
    let compose = "services:\n  a:\n    image: ha:{{version}}\n    network_mode: host\n";
    let body = json!({ "name": "host", "compose": compose, "version": "2026.11.3", "digest": DIGEST, "web_port": 8123, "local": true });
    let (status, _) = server.call("POST", "/api/services", &token, body).await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, services) = server.get("/api/services", &token).await;
    let host = services
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "host")
        .unwrap();
    assert_eq!(
        (host["port"].as_u64(), host["local"].as_bool()),
        (Some(8123), Some(true))
    );
    assert_eq!(host["version"], "2026.11.3");
}

#[tokio::test]
async fn settings_are_asked_for_kept_and_changed() {
    let server = harness().await;
    let token = server.set_up().await;
    let template = "services:\n  web:\n    image: memos:{{version}}\n    environment:\n      ADMIN: \"{{setting:ADMIN}}\"\n";
    let compose = || fs::read_to_string(server.dir.join("services/web/compose.yaml")).unwrap();

    let missing = json!({ "name": "web", "compose": template, "version": "1.0", "digest": DIGEST });
    let (status, reply) = server.call("POST", "/api/services", &token, missing).await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::BAD_REQUEST, &json!("missing_setting"))
    );
    let broken = json!({ "name": "web", "compose": template, "version": "1.0", "digest": DIGEST, "settings": { "ADMIN": "a\nb" } });
    let (status, reply) = server.call("POST", "/api/services", &token, broken).await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::BAD_REQUEST, &json!("invalid_setting"))
    );

    let body = json!({ "name": "web", "compose": template, "version": "1.0", "digest": DIGEST, "settings": { "ADMIN": "ada@example.com" } });
    let (status, _) = server.call("POST", "/api/services", &token, body).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(compose().contains("ADMIN: \"ada@example.com\""));
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(
        services[0]["settings"],
        json!({ "ADMIN": "ada@example.com" })
    );

    let change = json!({ "compose": template, "settings": { "ADMIN": "bob \"b\" $x" } });
    let (status, _) = server
        .call("PUT", "/api/services/web/settings", &token, change)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let changed = compose();
    assert!(changed.contains(r#"ADMIN: "bob \"b\" $$x""#) && changed.contains("memos:1.0"));

    let update = json!({ "compose": template, "version": "2.0", "digest": DIGEST });
    server
        .call("PUT", "/api/services/web/version", &token, update)
        .await;
    assert!(compose().contains("memos:2.0") && compose().contains("bob"));
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services[0]["settings"], json!({ "ADMIN": "bob \"b\" $x" }));
}

#[tokio::test]
async fn a_backup_only_pauses_services_with_volumes() {
    let server = harness().await;
    let token = server.set_up().await;
    for (name, pauses) in [("web", true), ("host", false)] {
        let compose = "services:\n  a:\n    image: nginx\n";
        server.call("POST", "/api/services", &token, json!({ "name": name, "compose": compose })).await;
        let (_, services) = server.get("/api/services", &token).await;
        let service = services.as_array().unwrap().iter().find(|s| s["name"] == name).unwrap();
        assert_eq!(service["containers"][0]["state"], "running", "{service}");
        let before = server.calls().len();
        let (status, _) = server.call("POST", &format!("/api/services/{name}/backups"), &token, json!({})).await;
        assert_eq!(status, StatusCode::CREATED);
        let calls = server.calls();
        let during = &calls[before..];
        assert_eq!((during.contains(" pause|"), during.contains(" unpause|")), (pauses, pauses), "{name}: {during}");
        let (_, backups) = server.get("/api/backups", &token).await;
        assert!(backups.as_array().unwrap().iter().any(|b| b["service"] == name), "{backups}");
    }
}

#[tokio::test]
async fn backs_up_restores_and_brings_back_uninstalled_services() {
    let server = harness().await;
    let token = server.set_up().await;
    let template = "services:\n  web:\n    image: memos:{{version}}\n    volumes: [data:/data]\nvolumes:\n  data:\n";
    let compose = || fs::read_to_string(server.dir.join("services/web/compose.yaml")).unwrap();
    let body = json!({ "name": "web", "compose": template, "version": "1.0", "digest": DIGEST });
    server.call("POST", "/api/services", &token, body).await;

    let (_, schedule) = server.get("/api/backups/schedule", &token).await;
    assert_eq!(
        schedule,
        json!({ "enabled": true, "hour": 3, "chosen": false })
    );
    let mine = json!({ "enabled": false, "hour": 10 });
    server
        .call("PUT", "/api/backups/schedule", &token, mine)
        .await;
    let (_, schedule) = server.get("/api/backups/schedule", &token).await;
    assert_eq!(
        schedule,
        json!({ "enabled": false, "hour": 10, "chosen": true })
    );
    let bad = json!({ "enabled": true, "hour": 24 });
    let (status, _) = server
        .call("PUT", "/api/backups/schedule", &token, bad)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let before = fs::read_to_string(server.dir.join("calls")).unwrap_or_default();
    let (status, _) = server
        .call("POST", "/api/services/web/backups", &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let calls = fs::read_to_string(server.dir.join("calls")).unwrap();
    let during = &calls[before.len()..];
    assert!(during.contains(" pause|"), "{during}");
    assert!(during.contains(" unpause|"), "{during}");
    assert!(
        !during.contains(" stop|"),
        "a backup doesn't stop the service: {during}"
    );
    let (_, backups) = server.get("/api/backups", &token).await;
    assert_eq!(
        (backups[0]["kind"].as_str(), backups[0]["version"].as_str()),
        (Some("manual"), Some("1.0"))
    );
    let manual = backups[0]["id"].as_str().unwrap().to_owned();
    let saved = server.dir.join(format!("backups/web/{manual}"));
    let meta: Value =
        serde_json::from_str(&fs::read_to_string(saved.join("backup.json")).unwrap()).unwrap();
    let chunk = meta["chunks"]["data"][0].as_str().unwrap().to_owned();
    assert!(
        server
            .dir
            .join("backups/.chunks")
            .join(&chunk[..2])
            .join(&chunk)
            .exists()
    );
    assert_eq!(
        fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
        0o700
    );

    let update = json!({ "compose": template, "version": "2.0", "digest": DIGEST });
    server
        .call("PUT", "/api/services/web/version", &token, update)
        .await;
    let (_, backups) = server.get("/api/backups", &token).await;
    assert_eq!(backups[0]["kind"], "before_update");
    assert_eq!(backups[0]["version"], "1.0");
    assert!(compose().contains("memos:2.0"));

    let path = format!("/api/services/web/backups/{manual}/restore");
    let (status, _) = server.call("POST", &path, &token, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(compose().contains("memos:1.0"));
    assert_eq!(
        fs::read_to_string(server.dir.join("restored")).unwrap(),
        "snapshot"
    );
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services[0]["version"], "1.0");
    let (_, backups) = server.get("/api/backups", &token).await;
    assert_eq!(backups[0]["kind"], "before_restore");
    assert_eq!(backups[0]["version"], "2.0");

    let piece = server.dir.join("backups/.chunks").join(&chunk[..2]).join(&chunk);
    let kept = fs::read(&piece).unwrap();
    fs::remove_file(&piece).unwrap();
    let before = fs::read_to_string(server.dir.join("calls")).unwrap();
    let (status, _) = server.call("POST", &path, &token, json!({})).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let calls = fs::read_to_string(server.dir.join("calls")).unwrap();
    assert!(!calls[before.len()..].contains(" stop|"), "it stopped the service for a backup with a missing piece");
    fs::write(&piece, kept).unwrap();

    fs::write(server.dir.join("breaks-once"), "").unwrap();
    let update = json!({ "compose": template, "version": "3.0", "digest": DIGEST });
    server.call("PUT", "/api/services/web/version", &token, update).await;
    let (status, _) = server.call("POST", &path, &token, json!({})).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(compose().contains("memos:3.0"), "a restore that failed left the service half changed");
    assert_eq!(fs::read_to_string(server.dir.join("restored")).unwrap(), "snapshot");
    let calls = fs::read_to_string(server.dir.join("calls")).unwrap();
    let after = calls.rsplit_once("tar -xf").unwrap().1;
    assert!(after.contains(" up --detach"), "it wasn't started again: {after}");

    server
        .call(
            "DELETE",
            "/api/services/web",
            &token,
            json!({ "delete_volumes": false }),
        )
        .await;
    let (status, _) = server.call("POST", &path, &token, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(compose().contains("memos:1.0"));
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services[0]["version"], "1.0");

    let (status, _) = server
        .call(
            "DELETE",
            &format!("/api/services/web/backups/{manual}"),
            &token,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = server.call("POST", &path, &token, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = server
        .call(
            "POST",
            "/api/services/web/backups/../restore",
            &token,
            json!({}),
        )
        .await;
    assert_ne!(status, StatusCode::NO_CONTENT);

    server
        .call(
            "DELETE",
            "/api/services/web",
            &token,
            json!({ "delete_volumes": true }),
        )
        .await;
    assert!(!server.dir.join("backups/web").exists());
}

#[tokio::test]
async fn restoring_a_custom_backup_over_a_store_install_forgets_the_store_version() {
    let server = harness().await;
    let token = server.set_up().await;
    let custom = "services:\n  web:\n    image: memos:latest\n    volumes: [data:/data]\nvolumes:\n  data:\n";
    let body = json!({ "name": "web", "compose": custom });
    server.call("POST", "/api/services", &token, body).await;
    server
        .call("POST", "/api/services/web/backups", &token, json!({}))
        .await;
    let (_, backups) = server.get("/api/backups", &token).await;
    let id = backups[0]["id"].as_str().unwrap().to_owned();
    server
        .call(
            "DELETE",
            "/api/services/web",
            &token,
            json!({ "delete_volumes": false }),
        )
        .await;

    let template = "services:\n  web:\n    image: memos:{{version}}\n    volumes: [data:/data]\nvolumes:\n  data:\n";
    let body = json!({ "name": "web", "compose": template, "version": "2.0", "digest": DIGEST });
    server.call("POST", "/api/services", &token, body).await;
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services[0]["version"], "2.0");

    let path = format!("/api/services/web/backups/{id}/restore");
    let (status, _) = server.call("POST", &path, &token, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let compose = fs::read_to_string(server.dir.join("services/web/compose.yaml")).unwrap();
    assert!(compose.contains("memos:latest"));
    let (_, services) = server.get("/api/services", &token).await;
    assert_eq!(services[0]["version"], Value::Null);
}

fn counter_app() -> PathBuf {
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../innos-sdk");
    let built = std::process::Command::new(env!("CARGO"))
        .args([
            "build",
            "--quiet",
            "--release",
            "--target",
            "wasm32-wasip2",
            "-p",
            "counter",
        ])
        .current_dir(&sdk)
        .status()
        .unwrap();
    assert!(
        built.success(),
        "building the counter example needs the wasm32-wasip2 target"
    );
    sdk.join("target/wasm32-wasip2/release/counter.wasm")
}

#[tokio::test]
async fn runs_a_native_app_with_its_own_storage() {
    let server = harness().await;
    let token = server.set_up().await;
    let folder = server.dir.join("native/counter");
    fs::create_dir_all(&folder).unwrap();
    fs::copy(counter_app(), folder.join("app.wasm")).unwrap();
    let example =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../innos-sdk/examples/counter/innapp.toml");
    fs::copy(example, folder.join("innapp.toml")).unwrap();
    server.native.load_all().await;

    let (_, apps) = server.get("/api/native", &token).await;
    assert_eq!(apps[0]["id"], "counter");
    assert_eq!(apps[0]["widgets"][0]["name"], "count");

    let (status, screen) = server
        .call("POST", "/api/native/counter/view", &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK);
    let nodes = &screen["tree"]["nodes"];
    assert_eq!(
        nodes[0],
        json!({ "type": "stack", "horizontal": false, "gap": "medium", "children": [1, 2, 3] })
    );
    assert_eq!(nodes[1]["type"], "heading");
    assert_eq!(nodes[2]["value"], "0");

    let press = json!({ "event": { "action": "add" } });
    server
        .call("POST", "/api/native/counter/view", &token, press.clone())
        .await;
    let (_, screen) = server
        .call("POST", "/api/native/counter/view", &token, press)
        .await;
    assert_eq!(screen["tree"]["nodes"][2]["value"], "2");

    let (_, widget) = server
        .call(
            "POST",
            "/api/native/counter/widgets/count",
            &token,
            json!({ "size": "small" }),
        )
        .await;
    assert_eq!(widget["tree"]["nodes"][0]["value"], "2");
    assert_eq!(widget["refresh_seconds"], 60);

    let (status, _) = server
        .call("POST", "/api/native/nope/view", &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = server
        .call("POST", "/api/native/counter/view", "", json!({}))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

fn bundle(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, content) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        archive.append(&header, *content).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}

impl Harness {
    async fn upload(&self, token: &str, body: Vec<u8>) -> (StatusCode, Value) {
        self.upload_to("/api/native", token, body).await
    }

    async fn upload_to(&self, path: &str, token: &str, body: Vec<u8>) -> (StatusCode, Value) {
        let request = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(body))
            .unwrap();
        let address: SocketAddr = ([192, 168, 1, 20], 5000).into();
        let response = self.front.answer(request, address, true).await;
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

#[tokio::test]
async fn installs_updates_and_removes_native_apps_from_bundles() {
    let server = harness().await;
    let token = server.set_up().await;
    let wasm = fs::read(counter_app()).unwrap();
    let manifest = |version: &str| {
        format!(
            "id = \"counter\"\nname = \"Counter\"\nversion = \"{version}\"\n\n[[actions]]\ntitle = \"Start over\"\nroute = \"/reset\"\n"
        )
    };
    let bad_action = "id = \"counter\"\nname = \"Counter\"\nversion = \"0.3.0\"\n\n[[actions]]\ntitle = \"Oops\"\nroute = \"elsewhere\"\n";

    let (status, app) = server
        .upload(
            &token,
            bundle(&[
                ("innapp.toml", manifest("0.1.0").as_bytes()),
                ("app.wasm", &wasm),
            ]),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(app["version"], "0.1.0");
    assert_eq!(
        app["actions"],
        json!([{ "title": "Start over", "route": "/reset" }])
    );
    let press = json!({ "event": { "action": "add" } });
    server
        .call("POST", "/api/native/counter/view", &token, press)
        .await;

    let (status, reply) = server
        .upload(
            &token,
            bundle(&[
                ("innapp.toml", manifest("0.2.0").as_bytes()),
                ("app.wasm", b"not wasm"),
            ]),
        )
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::BAD_GATEWAY, &json!("app_failed"))
    );
    let (_, apps) = server.get("/api/native", &token).await;
    assert_eq!(apps[0]["version"], "0.1.0");
    let (_, screen) = server
        .call("POST", "/api/native/counter/view", &token, json!({}))
        .await;
    assert_eq!(screen["tree"]["nodes"][2]["value"], "1");

    let (status, _) = server
        .upload(
            &token,
            bundle(&[
                ("innapp.toml", manifest("0.2.0").as_bytes()),
                ("app.wasm", &wasm),
            ]),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, screen) = server
        .call("POST", "/api/native/counter/view", &token, json!({}))
        .await;
    assert_eq!(screen["tree"]["nodes"][2]["value"], "1");

    for (files, why) in [
        (bundle(&[("../evil", b"x")]), "can't be in an app"),
        (bundle(&[("app.wasm", &wasm)]), "no innapp.toml"),
        (b"garbage".to_vec(), "valid .inapp"),
        (
            bundle(&[("innapp.toml", bad_action.as_bytes()), ("app.wasm", &wasm)]),
            "route starting with /",
        ),
    ] {
        let (status, reply) = server.upload(&token, files).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(reply["detail"].as_str().unwrap().contains(why), "{reply}");
    }
    assert!(!server.dir.join("evil").exists());

    let (status, _) = server
        .call(
            "DELETE",
            "/api/native/counter",
            &token,
            json!({ "delete_data": true }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, apps) = server.get("/api/native", &token).await;
    assert_eq!(apps, json!([]));
    assert!(!server.dir.join("native-data/counter").exists());
}

#[tokio::test]
async fn developer_tokens_install_apps_until_revoked() {
    let server = harness().await;
    let token = server.set_up().await;
    let wasm = fs::read(counter_app()).unwrap();
    let app = bundle(&[
        (
            "innapp.toml",
            b"id = \"counter\"\nname = \"Counter\"\nversion = \"0.1.0\"\n",
        ),
        ("app.wasm", &wasm),
    ]);

    let (status, created) = server
        .call(
            "POST",
            "/api/dev/tokens",
            &token,
            json!({ "name": "Laptop" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let secret = created["secret"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("innd_"));

    let (status, _) = server.get("/api/dev/check", &secret).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = server.get("/api/dev/check", "innd_wrong").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = server.get("/api/dev/check", &token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = server.get("/api/services", &secret).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = server
        .call("POST", "/api/dev/tokens", &secret, json!({ "name": "x" }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, installed) = server
        .upload_to("/api/dev/apps", &secret, app.clone())
        .await;
    assert_eq!(
        (status, &installed["id"]),
        (StatusCode::CREATED, &json!("counter"))
    );
    let (_, tokens) = server.get("/api/dev/tokens", &token).await;
    assert_eq!(tokens[0]["name"], "Laptop");
    assert!(tokens[0]["last_used_at"].is_number());
    assert!(tokens[0].get("secret").is_none() && tokens[0].get("token_hash").is_none());

    let id = tokens[0]["id"].as_str().unwrap();
    server
        .call(
            "DELETE",
            &format!("/api/dev/tokens/{id}"),
            &token,
            json!({}),
        )
        .await;
    let (status, _) = server.upload_to("/api/dev/apps", &secret, app).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn keeps_each_persons_home_screen() {
    let server = harness().await;
    let token = server.set_up().await;
    let (status, home) = server.get("/api/home", &token).await;
    assert_eq!((status, home), (StatusCode::OK, json!({})));

    let layout = json!({ "widgets": [{ "id": "widget/storage", "size": "medium" }], "spots": { "6": { "store": { "x": 2, "y": 1 } } } });
    let (status, _) = server
        .call("PUT", "/api/home", &token, layout.clone())
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, home) = server.get("/api/home", &token).await;
    assert_eq!(home, layout);

    let (status, _) = server.call("PUT", "/api/home", &token, json!([1])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let big = json!({ "junk": "x".repeat(70 * 1024) });
    let (status, _) = server.call("PUT", "/api/home", &token, big).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let (status, _) = server.get("/api/home", "nope").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn first_secrets_saved_together_share_one_vault() {
    let server = harness().await;
    let token = server.set_up().await;
    let bodies: Vec<_> = (0..16)
        .map(|i| json!({ "name": format!("S{i}"), "value": "x" }))
        .collect();
    let saves = bodies
        .iter()
        .map(|body| server.call("POST", "/api/secrets/server", &token, body.clone()));
    for (status, reply) in futures_util::future::join_all(saves).await {
        assert_eq!(status, StatusCode::CREATED, "{reply}");
    }
    let (_, listed) = server.get("/api/secrets/server", &token).await;
    assert_eq!(listed.as_array().unwrap().len(), 16, "{listed}");
}

#[tokio::test]
async fn the_deploy_file_owns_the_backups_it_sets() {
    use innos_server::deploy::{parse_toml, run::keep_backup_policies};
    let server = harness().await;
    let token = server.set_up().await;
    let path = "/api/services/main/backups/policy";
    let plain = "[databases.main]\nengine = 'postgres'\n";
    let weekly = parse_toml(&format!("{plain}backups = {{ every = '7d', days = ['sunday'] }}\n")).unwrap();
    let plain = parse_toml(plain).unwrap();

    keep_backup_policies(&server.store, &weekly).await.unwrap();
    let (_, view) = server.get("/api/backups/policy", &token).await;
    let mut policy = view["services"]["main"].clone();
    assert_eq!(policy["every_hours"], 168);
    let (status, reply) = server.call("PUT", path, &token, policy.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");

    keep_backup_policies(&server.store, &plain).await.unwrap();
    let (_, view) = server.get("/api/backups/policy", &token).await;
    assert_eq!(view["services"]["main"], Value::Null);
    policy["every_hours"] = json!(12);
    let (status, _) = server.call("PUT", path, &token, policy).await;
    assert_eq!(status, StatusCode::OK);
    keep_backup_policies(&server.store, &plain).await.unwrap();
    let (_, view) = server.get("/api/backups/policy", &token).await;
    assert_eq!(view["services"]["main"]["every_hours"], 12, "Settings keeps its own");
}

#[tokio::test]
async fn the_config_connects_the_backup_bucket_once() {
    use innos_server::provision::{Provision, keep_provisioned};
    let server = harness().await;
    let token = server.set_up().await;
    let wanted = |clustered| Provision {
        tailscale_auth_key: None,
        entry: None,
        backups: Some(
            serde_json::from_value(json!({
                "endpoint": "https://s3.example.com/",
                "bucket": "backups",
                "access_key": "access",
                "secret_key": "secret",
                "key": "0a".repeat(32),
            }))
            .unwrap(),
        ),
        alert_webhook: None,
        secrets: Default::default(),
        clustered,
    };
    let waiting = keep_provisioned(server.server.clone(), wanted(true));
    assert!(tokio::time::timeout(Duration::from_millis(300), waiting).await.is_err());
    let (_, view) = server.get("/api/backups/offsite", &token).await;
    assert_eq!(view["target"], Value::Null, "waits for the cluster");

    keep_provisioned(server.server.clone(), wanted(false)).await;
    let (_, view) = server.get("/api/backups/offsite", &token).await;
    assert_eq!(view["target"]["endpoint"], "https://s3.example.com");
    assert_eq!(view["target"]["region"], "auto");
    assert_eq!(view["has_access_keys"], true);
    let (_, reply) = server
        .get("/api/backups/offsite/recovery-key", &token)
        .await;
    assert_eq!(
        reply["recovery_key"],
        innos_server::offsite::seal::recovery_text(&[10; 32])
    );

    let (status, _) = server
        .call("DELETE", "/api/backups/offsite", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    keep_provisioned(server.server.clone(), wanted(false)).await;
    let (_, view) = server.get("/api/backups/offsite", &token).await;
    assert_eq!(view["target"], Value::Null, "stays disconnected");
}

#[tokio::test]
async fn the_config_sets_the_alert_webhook_once() {
    use innos_server::provision::{Provision, keep_provisioned};
    let server = harness().await;
    let token = server.set_up().await;
    let wanted = |clustered| Provision {
        tailscale_auth_key: None,
        entry: None,
        backups: None,
        alert_webhook: Some("https://hooks.example.com/innos\n".into()),
        secrets: Default::default(),
        clustered,
    };
    let waiting = keep_provisioned(server.server.clone(), wanted(true));
    assert!(tokio::time::timeout(Duration::from_millis(300), waiting).await.is_err());
    let (_, view) = server.get("/api/alerts/webhook", &token).await;
    assert_eq!(view["url"], Value::Null, "waits for the cluster");

    keep_provisioned(server.server.clone(), wanted(false)).await;
    let (_, view) = server.get("/api/alerts/webhook", &token).await;
    assert_eq!(view["url"], "https://hooks.example.com/innos");

    let (status, _) = server.call("DELETE", "/api/alerts/webhook", &token, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    keep_provisioned(server.server.clone(), wanted(false)).await;
    let (_, view) = server.get("/api/alerts/webhook", &token).await;
    assert_eq!(view["url"], Value::Null, "stays removed");
}

#[tokio::test]
async fn the_config_saves_secrets_once_and_keeps_the_ones_there() {
    use innos_server::{offsite::set_secret, provision::{Provision, keep_provisioned}};
    let server = harness().await;
    server.set_up().await;
    let wanted = |clustered| Provision {
        tailscale_auth_key: None,
        entry: None,
        backups: None,
        alert_webhook: None,
        secrets: [("CLOUD_TOKEN", "from the config\n"), ("OTHER", "new")].map(|(k, v)| (k.to_owned(), v.to_owned())).into(),
        clustered,
    };
    let secret = async |name| server.server.vaults.server_secret(name).await.unwrap();
    set_secret(&server.server, "OTHER", "mine").await.unwrap();
    let waiting = keep_provisioned(server.server.clone(), wanted(true));
    assert!(tokio::time::timeout(Duration::from_millis(300), waiting).await.is_err());
    assert_eq!(secret("CLOUD_TOKEN").await, None, "waits for the cluster");

    keep_provisioned(server.server.clone(), wanted(false)).await;
    assert_eq!(secret("CLOUD_TOKEN").await.as_deref(), Some("from the config"));
    assert_eq!(secret("OTHER").await.as_deref(), Some("mine"));

    set_secret(&server.server, "CLOUD_TOKEN", "changed").await.unwrap();
    keep_provisioned(server.server.clone(), wanted(false)).await;
    assert_eq!(secret("CLOUD_TOKEN").await.as_deref(), Some("changed"));
}

#[tokio::test]
async fn admins_start_a_cluster_and_get_a_join_token() {
    let server = harness().await;
    let token = server.set_up().await;
    let (status, reply) = server.get("/api/cluster", &token).await;
    assert_eq!(
        (status, reply),
        (StatusCode::OK, json!({ "cluster": null }))
    );
    let (status, reply) = server
        .call(
            "POST",
            "/api/cluster",
            &token,
            json!({ "name": "Home lab" }),
        )
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::FORBIDDEN, &json!("clustering_off"))
    );
    let (_, status_reply) = server.get("/api/status", &token).await;
    assert_eq!(status_reply["edition"], "home");
    let (_, reply) = server.get("/api/edition", &token).await;
    assert_eq!(reply, json!({ "edition": "home" }));
    let (status, reply) = server
        .call(
            "PUT",
            "/api/edition",
            &token,
            json!({ "edition": "enterprise" }),
        )
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::BAD_REQUEST, &json!("edition_unavailable"))
    );
    let (status, _) = server
        .call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, reply) = server.get("/api/edition", &token).await;
    assert_eq!(reply, json!({ "edition": "pro" }));
    let (status, _) = server.get("/api/cluster/token", &token).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, reply) = server
        .call(
            "POST",
            "/api/cluster",
            &token,
            json!({ "name": "Home lab" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["cluster"]["name"], "Home lab");
    let servers = reply["cluster"]["servers"].as_array().unwrap();
    let (_, status_reply) = server.get("/api/status", &token).await;
    assert_eq!(status_reply["cluster"]["name"], "Home lab");
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["me"], true);
    assert_eq!(servers[0]["leader"], true);
    assert_eq!(servers[0]["role"], "voter");
    assert_eq!(servers[0]["health"], "up");

    let (_, first) = server.get("/api/cluster/token", &token).await;
    assert!(first["token"].as_str().unwrap().starts_with("INNOS1"));
    let (_, second) = server
        .call("POST", "/api/cluster/token", &token, json!({}))
        .await;
    assert_ne!(first["token"], second["token"]);

    let (status, _) = server
        .call("PUT", "/api/cluster", &token, json!({ "name": "Rack" }))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, reply) = server.get("/api/cluster", &token).await;
    assert_eq!(reply["cluster"]["name"], "Rack");

    let (status, reply) = server
        .call("POST", "/api/cluster", &token, json!({ "name": "Again" }))
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::CONFLICT, &json!("already_in_cluster"))
    );
    let id = servers[0]["id"].as_str().unwrap();
    let (status, reply) = server
        .call(
            "DELETE",
            &format!("/api/cluster/servers/{id}"),
            &token,
            json!({}),
        )
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::BAD_REQUEST, &json!("cannot_remove_self"))
    );
    let (status, reply) = server
        .call("PUT", "/api/edition", &token, json!({ "edition": "home" }))
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::CONFLICT, &json!("in_cluster"))
    );
    let (status, _) = server.get("/api/cluster", "nope").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn keeps_each_persons_open_windows() {
    let server = harness().await;
    let ada = server.set_up().await;
    let (status, saved) = server.get("/api/windows", &ada).await;
    assert_eq!((status, saved), (StatusCode::OK, json!({})));

    let session =
        json!({ "windows": [{ "key": "files", "route": "/at/%2Fhome", "layout": "left" }] });
    let (status, _) = server
        .call("PUT", "/api/windows", &ada, session.clone())
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, saved) = server.get("/api/windows", &ada).await;
    assert_eq!(saved, session);

    let bob =
        json!({ "username": "bob", "password": PASSWORD, "role": "standard", "confirm": PASSWORD });
    let (status, _) = server.call("POST", "/api/people", &ada, bob).await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, reply) = server
        .call(
            "POST",
            "/api/login",
            "",
            json!({ "username": "bob", "password": PASSWORD }),
        )
        .await;
    let (_, saved) = server
        .get("/api/windows", reply["token"].as_str().unwrap())
        .await;
    assert_eq!(saved, json!({}));

    let (status, _) = server.call("PUT", "/api/windows", &ada, json!([1])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let big = json!({ "junk": "x".repeat(70 * 1024) });
    let (status, _) = server.call("PUT", "/api/windows", &ada, big).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let (status, _) = server.get("/api/windows", "nope").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn media_keys_only_read_files() {
    let server = harness().await;
    let token = server.set_up().await;
    let bearer = format!("Bearer {token}");
    let (status, _, _) = server
        .raw(
            "PUT",
            "/api/files/content?path=a.txt",
            &[("authorization", bearer.as_str())],
            b"hello",
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, status_reply) = server.get("/api/status", &token).await;
    let key = status_reply["media_key"].as_str().unwrap().to_owned();
    assert_ne!(key, token);
    let (_, anonymous) = server.get("/api/status", "").await;
    assert!(anonymous["media_key"].is_null());

    let (status, _, body) = server
        .raw(
            "GET",
            &format!("/api/files/content?path=a.txt&key={key}"),
            &[],
            b"",
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"hello");
    let (status, _, _) = server
        .raw(
            "GET",
            &format!("/api/files/archive?path=a.txt&key={key}"),
            &[],
            b"",
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = server
        .raw("GET", "/api/files/content?path=a.txt&key=nope", &[], b"")
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = server.get("/api/files?path=", &key).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = server
        .raw(
            "PUT",
            &format!("/api/files/content?path=b.txt&key={key}"),
            &[],
            b"x",
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = server.call("POST", "/api/logout", &token, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = server
        .raw(
            "GET",
            &format!("/api/files/content?path=a.txt&key={key}"),
            &[],
            b"",
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn tells_open_views_what_changed() {
    let server = harness().await;
    let token = server.set_up().await;
    let (status, start) = server.get("/api/changes", &token).await;
    assert_eq!(status, StatusCode::OK);
    let (epoch, seq) = (start["epoch"].as_str().unwrap().to_owned(), start["seq"].as_u64().unwrap());
    let (status, _) = server
        .call("POST", "/api/files/folder", &token, json!({ "path": "Photos" }))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, _) = server.get("/api/files?path=", &token).await;
    let (_, batch) = server
        .get(&format!("/api/changes?epoch={epoch}&after={seq}"), &token)
        .await;
    assert!(batch["areas"].as_array().unwrap().contains(&json!("files")));
    assert_eq!(batch["reset"], json!(false));
    let (_, stale) = server.get("/api/changes?epoch=old&after=1", &token).await;
    assert_eq!(stale["reset"], json!(true));
    let (status, _) = server.get("/api/changes", "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn sizes_pictures_for_the_screen() {
    let server = harness().await;
    let token = server.set_up().await;
    let bearer = format!("Bearer {token}");
    let auth = [("authorization", bearer.as_str())];
    let accent = "1f9a5c,7fd9a4,03110a,f2fbf5";
    let wallpaper = format!("/api/wallpaper?style=lines&accent={accent}&dark=true&width=1440");
    let (_, _, original) = server.raw("GET", &wallpaper, &auth, b"").await;
    let tall = format!("{wallpaper}&across=480&down=960");
    let (status, _, cut) = server.raw("GET", &tall, &auth, b"").await;
    assert_eq!(status, StatusCode::OK);
    assert!(cut.len() < original.len());
    server.raw("PUT", "/api/files/content?path=sky.jpg", &auth, &original).await;

    let sized = "/api/files/picture?path=sky.jpg&across=480&down=960";
    let (status, headers, body) = server.raw("GET", sized, &auth, b"").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/jpeg");
    assert!(body.starts_with(&[0xff, 0xd8, 0xff]) && body.len() < original.len());
    let tag = headers["etag"].to_str().unwrap().to_owned();
    let again = [auth[0], ("if-none-match", tag.as_str())];
    let (status, _, body) = server.raw("GET", sized, &again, b"").await;
    assert_eq!((status, body.len()), (StatusCode::NOT_MODIFIED, 0));

    let (status, _, _) = server.raw("GET", sized, &[], b"").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let odd = "/api/files/picture?path=sky.jpg&across=481&down=960";
    let (status, _, _) = server.raw("GET", odd, &auth, b"").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    server.raw("PUT", "/api/files/content?path=notes.txt", &auth, b"hello").await;
    let words = "/api/files/picture?path=notes.txt&across=480&down=960";
    let (status, _, _) = server.raw("GET", words, &auth, b"").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn keeps_files_in_folders_with_a_trash() {
    let server = harness().await;
    let token = server.set_up().await;
    let bearer = format!("Bearer {token}");
    let auth = [("authorization", bearer.as_str())];
    let (status, _) = server
        .call(
            "POST",
            "/api/files/folder",
            &token,
            json!({ "path": "Photos" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = server
        .raw(
            "PUT",
            "/api/files/content?path=Photos/a%20b.txt",
            &auth,
            b"hello world",
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = server
        .raw(
            "PUT",
            "/api/files/content?path=Photos/a%20b.txt",
            &auth,
            b"again",
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _, _) = server
        .raw("PUT", "/api/files/content?path=Missing/x.txt", &auth, b"x")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, list) = server.get("/api/files?path=Photos", &token).await;
    assert_eq!(list["entries"][0]["name"], "a b.txt");
    assert_eq!(list["entries"][0]["size"], 11);
    assert_eq!(list["entries"][0]["type"], "text/plain");
    let (_, root) = server.get("/api/files", &token).await;
    assert_eq!(root["entries"].as_array().unwrap().len(), 1, "{root}");

    let ranged = [auth[0], ("range", "bytes=6-")];
    let (status, headers, body) = server
        .raw(
            "GET",
            "/api/files/content?path=Photos/a%20b.txt",
            &ranged,
            b"",
        )
        .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, b"world");
    assert_eq!(headers["content-range"], "bytes 6-10/11");
    assert!(
        headers["content-security-policy"]
            .to_str()
            .unwrap()
            .starts_with("sandbox")
    );

    for bad in ["../innos.db", ".innos-trash", "Photos/../../x"] {
        let (status, _) = server.get(&format!("/api/files?path={bad}"), &token).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }

    let copy = json!({ "from": "Photos", "to": "Photos/Inside" });
    let (_, reply) = server.call("POST", "/api/files/copy", &token, copy).await;
    assert_eq!(reply["error"], "into_itself");
    let copy = json!({ "from": "Photos", "to": "Copy" });
    let (status, _) = server.call("POST", "/api/files/copy", &token, copy).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let moved = json!({ "from": "Copy/a b.txt", "to": "Photos/a b.txt" });
    let (_, reply) = server.call("POST", "/api/files/move", &token, moved).await;
    assert_eq!(reply["error"], "file_exists");
    let moved = json!({ "from": "Copy/a b.txt", "to": "Photos/a b.txt", "replace": true });
    let (status, _) = server.call("POST", "/api/files/move", &token, moved).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, found) = server.get("/api/files/search?q=A%20B", &token).await;
    assert_eq!(found[0]["path"], "Photos/a b.txt", "{found}");

    let (_, trash) = server.get("/api/files/trash", &token).await;
    assert_eq!(
        trash.as_array().unwrap().len(),
        1,
        "a replaced file goes to the trash"
    );
    let gone = json!({ "paths": ["Photos"] });
    let (status, _) = server.call("POST", "/api/files/trash", &token, gone).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, trash) = server.get("/api/files/trash", &token).await;
    let folder = trash
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["path"] == "Photos")
        .unwrap();
    assert_eq!(folder["kind"], "folder");
    assert_eq!(folder["size"], 11);
    let id = folder["id"].as_str().unwrap();
    let (status, reply) = server
        .call(
            "POST",
            &format!("/api/files/trash/{id}/restore"),
            &token,
            Value::Null,
        )
        .await;
    assert_eq!((status, &reply["path"]), (StatusCode::OK, &json!("Photos")));
    let (status, _) = server
        .call("DELETE", "/api/files/trash", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, trash) = server.get("/api/files/trash", &token).await;
    assert_eq!(trash, json!([]));

    let (status, headers, body) = server
        .raw("GET", "/api/files/archive?path=Photos", &auth, b"")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers["content-disposition"]
            .to_str()
            .unwrap()
            .contains("Photos.tar")
    );
    let mut archive = tar::Archive::new(body.as_slice());
    let names: Vec<String> = archive
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().display().to_string())
        .collect();
    assert_eq!(names, ["Photos", "Photos/a b.txt"]);

    let (status, _) = server.get("/api/files", "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

fn basic(user: &str, password: &str) -> String {
    use base64::Engine;
    let pair = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
    format!("Basic {pair}")
}

#[tokio::test]
async fn computers_mount_the_files_with_their_own_password() {
    let server = harness().await;
    let token = server.set_up().await;
    let (status, made) = server
        .call(
            "POST",
            "/api/files/passwords",
            &token,
            json!({ "name": "MacBook" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(made["username"], "ada");
    let secret = made["secret"].as_str().unwrap().to_owned();
    let login = basic("ada", &secret.to_lowercase());
    let auth = [("authorization", login.as_str())];

    let (status, headers, _) = server.raw("PROPFIND", "/files/", &[], b"").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        headers["www-authenticate"]
            .to_str()
            .unwrap()
            .starts_with("Basic")
    );
    let wrong = basic("ada", "AAAA-AAAA-AAAA-AAAA");
    let (status, _, _) = server
        .raw("PROPFIND", "/files/", &[("authorization", &wrong)], b"")
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, headers, _) = server.raw("OPTIONS", "/files/", &[], b"").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["dav"], "1, 2");

    let (status, _, _) = server.raw("MKCOL", "/files/Docs", &auth, b"").await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = server
        .raw("PUT", "/files/Docs/n%C3%B6te.txt", &auth, b"notes")
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = server
        .raw("PUT", "/files/Docs/n%C3%B6te.txt", &auth, b"notes!")
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, body) = server
        .raw("GET", "/files/Docs/n%C3%B6te.txt", &auth, b"")
        .await;
    assert_eq!(
        (status, body.as_slice()),
        (StatusCode::OK, b"notes!".as_slice())
    );

    let depth = [auth[0], ("depth", "1")];
    let ask = br#"<?xml version="1.0"?><D:propfind xmlns:D="DAV:"><D:prop><D:getcontentlength/><D:resourcetype/><D:quota-available-bytes/><Z:x xmlns:Z="urn:z"/></D:prop></D:propfind>"#;
    let (status, headers, body) = server.raw("PROPFIND", "/files/Docs/", &depth, ask).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    assert!(headers["content-type"].to_str().unwrap().contains("xml"));
    let text = String::from_utf8(body).unwrap();
    assert!(text.contains("<D:href>/files/Docs/</D:href>"), "{text}");
    assert!(
        text.contains("<D:href>/files/Docs/n%C3%B6te.txt</D:href>"),
        "{text}"
    );
    assert!(
        text.contains("<D:getcontentlength>6</D:getcontentlength>"),
        "{text}"
    );
    assert!(text.contains("<D:collection/>"), "{text}");
    assert!(
        text.contains("<X:x xmlns:X=\"urn:z\"/>") && text.contains("404 Not Found"),
        "{text}"
    );

    let lock = br#"<?xml version="1.0"?><D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockinfo>"#;
    let (status, headers, _) = server.raw("LOCK", "/files/Docs/new.txt", &auth, lock).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(
        headers["lock-token"]
            .to_str()
            .unwrap()
            .starts_with("<opaquelocktoken:")
    );
    let (status, _, _) = server
        .raw("UNLOCK", "/files/Docs/new.txt", &auth, b"")
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let moving = [
        auth[0],
        ("destination", "https://server.local/files/Docs/moved.txt"),
    ];
    let (status, _, _) = server
        .raw("MOVE", "/files/Docs/new.txt", &moving, b"")
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let keep = [
        auth[0],
        ("destination", "/files/Docs/moved.txt"),
        ("overwrite", "F"),
    ];
    let (status, _, _) = server
        .raw("COPY", "/files/Docs/n%C3%B6te.txt", &keep, b"")
        .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    let (status, _, _) = server
        .raw("DELETE", "/files/Docs/moved.txt", &auth, b"")
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, trash) = server.get("/api/files/trash", &token).await;
    assert_eq!(trash[0]["path"], "Docs/moved.txt");

    let (status, _, _) = server
        .raw("PROPFIND", "/files/.innos-trash", &auth, b"")
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let other_site = [
        auth[0],
        ("origin", "https://evil.example"),
        ("host", "server.local"),
    ];
    let (status, _, _) = server.raw("DELETE", "/files/Docs", &other_site, b"").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (_, listed) = server.get("/api/files/passwords", &token).await;
    assert_eq!(listed["username"], "ada");
    assert!(listed["passwords"][0]["last_used_at"].is_i64());
    let id = listed["passwords"][0]["id"].as_str().unwrap();
    let (status, _) = server
        .call(
            "DELETE",
            &format!("/api/files/passwords/{id}"),
            &token,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = server.raw("PROPFIND", "/files/", &auth, b"").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn follows_links_and_lists_places() {
    let server = harness().await;
    let token = server.set_up().await;
    let root = server.dir.join("files");
    fs::create_dir_all(root.join("usr/bin")).unwrap();
    fs::write(root.join("usr/bin/tool"), "x").unwrap();
    std::os::unix::fs::symlink("usr/bin", root.join("bin")).unwrap();
    let (_, list) = server.get("/api/files", &token).await;
    let bin = list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "bin")
        .unwrap();
    assert_eq!(bin["kind"], "folder");
    let (_, inside) = server.get("/api/files?path=bin", &token).await;
    assert_eq!(inside["entries"][0]["name"], "tool");
    let gone = json!({ "paths": ["bin"] });
    let (status, _) = server.call("POST", "/api/files/trash", &token, gone).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        root.join("usr/bin/tool").exists(),
        "only the link goes to the trash"
    );
    let (status, places) = server.get("/api/files/places", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert!(places["home"].is_null() && places["disks"].is_array());
}

#[tokio::test]
async fn local_setup_makes_a_linux_account_and_signs_in_with_it() {
    let server = harness().await;
    server.set_up().await;
    let shadow = fs::read_to_string(server.dir.join("etc/shadow")).unwrap();
    let line = shadow.lines().find(|l| l.starts_with("ada:")).unwrap();
    assert!(line.starts_with("ada:$6$"), "{line}");
    let calls = fs::read_to_string(server.dir.join("account-calls")).unwrap();
    assert!(calls.contains("useradd --create-home") && calls.contains("chpasswd -e"));
    let body = json!({ "username": "ada", "password": PASSWORD });
    let (status, reply) = server.call("POST", "/api/login", "", body).await;
    assert_eq!(status, StatusCode::OK);
    let token = reply["token"].as_str().unwrap();
    let (_, view) = server.get("/api/account", token).await;
    assert_eq!(view["user"], "ada");
    let (status, reply) = server
        .call("PUT", "/api/account", token, json!({ "name": "ada" }))
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::CONFLICT, &json!("account_chosen"))
    );
    assert_eq!(
        view["accounts"],
        json!([]),
        "only a Cloud owner picks from the list"
    );
}

#[tokio::test]
async fn local_people_sign_in_on_their_own_and_standard_ones_keep_to_their_home() {
    let server = harness().await;
    let ada = server.set_up().await;
    let mut bob = json!({ "username": "Bob", "password": PASSWORD, "role": "standard" });
    let (status, reply) = server.call("POST", "/api/people", &ada, bob.clone()).await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::UNAUTHORIZED, &json!("invalid_credentials"))
    );
    bob["confirm"] = json!("not my password");
    let (_, reply) = server.call("POST", "/api/people", &ada, bob.clone()).await;
    assert_eq!(reply["error"], "invalid_credentials");
    bob["confirm"] = json!(PASSWORD);
    let (status, reply) = server.call("POST", "/api/people", &ada, bob.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let (_, reply) = server.call("POST", "/api/people", &ada, bob).await;
    assert_eq!(reply["error"], "account_exists");
    let odd =
        json!({ "username": "cy", "password": PASSWORD, "role": "owner", "confirm": PASSWORD });
    let (_, reply) = server.call("POST", "/api/people", &ada, odd).await;
    assert_eq!(reply["error"], "invalid_role");
    let shadow = fs::read_to_string(server.dir.join("etc/shadow")).unwrap();
    assert!(shadow.lines().any(|l| l.starts_with("bob:$6$")));

    let (_, list) = server.get("/api/people", &ada).await;
    assert_eq!(list["cloud"], false);
    let names: Vec<_> = list["people"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["name"].clone(), p["role"].clone(), p["me"].clone()))
        .collect();
    assert_eq!(
        names,
        [
            (json!("ada"), json!("admin"), json!(true)),
            (json!("bob"), json!("standard"), json!(false)),
        ]
    );
    let bob_id = list["people"][1]["id"].as_str().unwrap().to_owned();
    let ada_id = list["people"][0]["id"].as_str().unwrap().to_owned();

    let login = json!({ "username": "bob", "password": PASSWORD });
    let (_, reply) = server.call("POST", "/api/login", "", login).await;
    let bob = reply["token"].as_str().unwrap().to_owned();
    let (_, status) = server.get("/api/status", &bob).await;
    assert_eq!(status["user"]["role"], "standard");
    for path in [
        "/api/people",
        "/api/containers",
        "/api/backups",
        "/api/found",
    ] {
        let (status, _) = server.get(path, &bob).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    let (status, _) = server.get("/api/services", &bob).await;
    assert_eq!(status, StatusCode::OK);
    let promote = json!({ "role": "admin" });
    let (status, _) = server
        .call(
            "PUT",
            &format!("/api/people/{bob_id}"),
            &bob,
            promote.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (_, places) = server.get("/api/files/places", &bob).await;
    assert_eq!(places, json!({ "home": "", "disks": [] }));
    let (status, _) = server
        .call("POST", "/api/files/folder", &bob, json!({ "path": "docs" }))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let home = server.dir.join("homes/bob");
    assert!(home.join("docs").is_dir());
    let (_, listed) = server.get("/api/files?path=", &bob).await;
    let names: Vec<_> = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].clone())
        .collect();
    assert_eq!(names, [json!("docs")]);
    std::os::unix::fs::symlink(server.dir.join("etc"), home.join("out")).unwrap();
    let (status, reply) = server.get("/api/files?path=out", &bob).await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::NOT_FOUND, &json!("file_not_found"))
    );
    let (status, _, _) = server
        .raw(
            "GET",
            "/api/files/content?path=out/shadow",
            &[("authorization", &format!("Bearer {bob}"))],
            b"",
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = server
        .call(
            "POST",
            "/api/files/trash",
            &bob,
            json!({ "paths": ["docs"] }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, trashed) = server.get("/api/files/trash", &bob).await;
    assert_eq!(trashed[0]["name"], "docs");
    let (_, theirs) = server.get("/api/files/trash", &ada).await;
    assert_eq!(theirs, json!([]), "each person has their own trash");

    let (status, reply) = server
        .call(
            "PUT",
            &format!("/api/people/{ada_id}"),
            &ada,
            json!({ "role": "standard" }),
        )
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::CONFLICT, &json!("yourself"))
    );
    let (status, _) = server
        .call("PUT", &format!("/api/people/{bob_id}"), &ada, promote)
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "making an admin needs the password"
    );
    let promote = json!({ "role": "admin", "confirm": PASSWORD });
    let (status, _) = server
        .call("PUT", &format!("/api/people/{bob_id}"), &ada, promote)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = server.get("/api/people", &bob).await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = server
        .call(
            "DELETE",
            &format!("/api/people/{bob_id}"),
            &ada,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = server.get("/api/home", &bob).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let passwd = fs::read_to_string(server.dir.join("etc/passwd")).unwrap();
    assert!(
        passwd.lines().any(|l| l.starts_with("bob:")),
        "keeps the account and its files"
    );
}

#[tokio::test]
async fn a_local_owner_without_a_linux_account_confirms_their_password() {
    let server = harness().await;
    let token = server.set_up().await;
    let etc = server.dir.join("etc");
    let without = |file: &str| {
        let text = fs::read_to_string(etc.join(file)).unwrap();
        let kept: String = text
            .lines()
            .filter(|l| !l.starts_with("ada:"))
            .map(|l| format!("{l}\n"))
            .collect();
        fs::write(etc.join(file), kept).unwrap();
    };
    without("passwd");
    without("shadow");
    let (_, view) = server.get("/api/account", &token).await;
    assert!(view["user"].is_null());
    assert_eq!(view["has_password"], true);
    let wrong = json!({ "name": "other", "create": true, "password": "not my password" });
    let (_, reply) = server.call("PUT", "/api/account", &token, wrong).await;
    assert_eq!(reply["error"], "invalid_credentials");
    let body = json!({ "name": "other", "create": true, "password": PASSWORD });
    let (status, reply) = server.call("PUT", "/api/account", &token, body).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    let (_, view) = server.get("/api/account", &token).await;
    assert_eq!(view["user"], "ada", "named after the sign-in account");
    let shadow = fs::read_to_string(etc.join("shadow")).unwrap();
    assert!(shadow.lines().any(|l| l.starts_with("ada:$6$")));
    let login = json!({ "username": "ada", "password": PASSWORD });
    let (status, _) = server.call("POST", "/api/login", "", login).await;
    assert_eq!(status, StatusCode::OK);
}

async fn sign_in_from(server: &Harness, username: &str, password: &str, agent: &str) -> Option<String> {
    let body = json!({ "username": username, "password": password }).to_string();
    let headers = [("content-type", "application/json"), ("user-agent", agent)];
    let (status, _, reply) = server.raw("POST", "/api/login", &headers, body.as_bytes()).await;
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    (status == StatusCode::OK).then(|| reply["token"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn people_see_their_devices_and_sign_them_out() {
    let server = harness().await;
    let token = server.set_up().await;
    let body = json!({ "username": "bob", "password": PASSWORD, "role": "standard", "confirm": PASSWORD });
    assert_eq!(server.call("POST", "/api/people", &token, body).await.0, StatusCode::CREATED);
    let bob = sign_in_from(&server, "bob", PASSWORD, "").await.unwrap();
    let phone = sign_in_from(&server, "ada", PASSWORD, "innatical-ios (iPhone; iOS 27.0)").await.unwrap();
    let tablet = sign_in_from(&server, "ada", PASSWORD, "innatical-ios (iPad; iOS 27.0)").await.unwrap();

    let (status, devices) = server.get("/api/account/sessions", &phone).await;
    assert_eq!(status, StatusCode::OK);
    let devices = devices.as_array().unwrap();
    assert_eq!(devices.len(), 3);
    assert_eq!((&devices[0]["device"], &devices[0]["current"]), (&json!("innatical app on iPhone"), &json!(true)));
    assert!(devices[1..].iter().all(|device| device["current"] == false));
    assert!(devices.iter().all(|device| device["created_at"].is_i64() && device["seen_at"].is_i64()));
    let id = devices.iter().find(|device| device["device"] == "innatical app on iPad").unwrap()["id"].as_str().unwrap();

    let path = format!("/api/account/sessions/{id}");
    assert_eq!(server.call("DELETE", &path, &bob, Value::Null).await.0, StatusCode::NOT_FOUND);
    assert_eq!(server.get("/api/account", &tablet).await.0, StatusCode::OK);
    assert_eq!(server.call("DELETE", &path, &phone, Value::Null).await.0, StatusCode::NO_CONTENT);
    assert_eq!(server.get("/api/account", &tablet).await.0, StatusCode::UNAUTHORIZED);

    assert_eq!(server.call("DELETE", "/api/account/sessions", &phone, Value::Null).await.0, StatusCode::NO_CONTENT);
    assert_eq!(server.get("/api/account", &token).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(server.get("/api/account", &phone).await.0, StatusCode::OK);
    assert_eq!(server.get("/api/account", &bob).await.0, StatusCode::OK);
}

#[tokio::test]
async fn changing_a_password_signs_out_everything_else() {
    const NEXT: &str = "a whole new password";
    let server = harness().await;
    let token = server.set_up().await;
    let other = sign_in_from(&server, "ada", PASSWORD, "").await.unwrap();
    let shadow = || fs::read_to_string(server.dir.join("etc/shadow")).unwrap();
    let before = shadow();

    let change = |current: &str, password: &str| json!({ "current": current, "password": password });
    let (status, reply) = server.call("PUT", "/api/account/password", &token, change("not my password", NEXT)).await;
    assert_eq!((status, &reply["error"]), (StatusCode::FORBIDDEN, &json!("wrong_password")));
    let (_, reply) = server.call("PUT", "/api/account/password", &token, change(PASSWORD, "short")).await;
    assert_eq!(reply["error"], "invalid_password");
    assert_eq!(server.get("/api/account", &other).await.0, StatusCode::OK);
    assert_eq!(shadow(), before);

    let (status, reply) = server.call("PUT", "/api/account/password", &token, change(PASSWORD, NEXT)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert_eq!(server.get("/api/account", &token).await.0, StatusCode::OK);
    assert_eq!(server.get("/api/account", &other).await.0, StatusCode::UNAUTHORIZED);
    assert!(sign_in_from(&server, "ada", PASSWORD, "").await.is_none());
    assert!(sign_in_from(&server, "ada", NEXT, "").await.is_some());
    let changed = shadow();
    assert_ne!(changed, before, "the account on the server gets it too");

    let ada = server.store.user_named("ada").await.unwrap().unwrap();
    server.store.set_password(&ada.id, "changed on another server").await.unwrap();
    assert_eq!(server.get("/api/account", &token).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_linux_account_with_its_own_password_keeps_it() {
    let server = harness().await;
    add_linux_user(&server.dir, "grace", "!");
    server.go_local().await;
    let body = json!({ "code": server.code(), "username": "grace", "password": PASSWORD });
    let (_, reply) = server.call("POST", "/api/setup", "", body).await;
    let token = reply["token"].as_str().unwrap();
    let body = json!({ "current": PASSWORD, "password": "a whole new password" });
    assert_eq!(server.call("PUT", "/api/account/password", token, body).await.0, StatusCode::NO_CONTENT);
    let shadow = fs::read_to_string(server.dir.join("etc/shadow")).unwrap();
    assert!(shadow.lines().any(|line| line.starts_with("grace:!")), "{shadow}");
}

#[tokio::test]
async fn local_setup_uses_an_existing_linux_account_of_that_name() {
    let server = harness().await;
    add_linux_user(&server.dir, "grace", "!");
    server.go_local().await;
    let body = json!({ "code": server.code(), "username": "grace", "password": PASSWORD });
    let (status, reply) = server.call("POST", "/api/setup", "", body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(!server.dir.join("account-calls").exists());
    let shadow = fs::read_to_string(server.dir.join("etc/shadow")).unwrap();
    assert!(
        shadow.contains("grace:!:"),
        "its Linux password is left alone"
    );
    let token = reply["token"].as_str().unwrap();
    let (_, places) = server.get("/api/files/places", token).await;
    assert_eq!(places["home"], "home/grace");
    let login = json!({ "username": "Grace", "password": PASSWORD });
    let (status, _) = server.call("POST", "/api/login", "", login).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn reports_updates_and_refuses_them_outside_systemd() {
    let server = harness().await;
    let token = server.set_up().await;
    let (status, view) = server.get("/api/update", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["version"], innos::VERSION);
    assert_eq!(view["supported"], false);
    assert_eq!(view["state"], "idle");
    assert_eq!(view["beta"], false);

    let (status, _) = server
        .call(
            "PUT",
            "/api/update/channel",
            &token,
            json!({ "beta": true }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(server.get("/api/update", &token).await.1["beta"], true);
    assert_eq!(server.get("/api/update", &token).await.1["channel"], "beta");
    let (status, _) = server
        .call(
            "PUT",
            "/api/update/channel",
            &token,
            json!({ "channel": "dev" }),
        )
        .await;
    if innos::update::dev_build() {
        assert_eq!(status, StatusCode::NO_CONTENT);
        let view = server.get("/api/update", &token).await.1;
        assert_eq!(
            (view["channel"].as_str(), view["beta"].as_bool()),
            (Some("dev"), Some(true))
        );
    } else {
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(server.get("/api/update", &token).await.1["channel"], "beta");
    }

    let (status, body) = server
        .call(
            "POST",
            "/api/update",
            &token,
            json!({ "version": "99.0.0" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "update_unsupported");
    assert_eq!(
        server.get("/api/update", "").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        server.get("/api/system", &token).await.1["version"],
        innos::VERSION
    );
}

#[tokio::test]
async fn finds_containers_it_did_not_start_and_brings_them_in() {
    let server = harness().await;
    let token = server.set_up().await;

    let (status, reply) = server.get("/api/found", &token).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let found = reply["found"].as_array().unwrap();
    let get = |project: &str| found.iter().find(|f| f["project"] == project).unwrap();
    assert!(
        found
            .iter()
            .all(|f| !f["project"].as_str().unwrap().starts_with("innos-"))
    );
    assert_eq!(get("hb")["problem"], Value::Null);
    assert_eq!(get("hb")["name"], "hb");
    assert_eq!(get("matter")["problem"], Value::Null);
    assert_eq!(get("Old_Portainer")["problem"], "compose_file_missing");
    assert_eq!(get("Old_Portainer")["name"], "old-portainer");
    assert_eq!(get("loose")["problem"], "not_compose");
    assert!(get("hb")["containers"][0].get("labels").is_none());

    let body = json!({ "name": "hb" });
    let (status, reply) = server
        .call("POST", "/api/found/hb/import", &token, body.clone())
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let compose = fs::read_to_string(server.dir.join("services/hb/compose.yaml")).unwrap();
    assert!(compose.contains("image: homebridge"));
    let calls = server.calls();
    let down = calls
        .lines()
        .position(|l| l.contains("--project-name hb ") && l.contains(" down --remove-orphans|"))
        .unwrap();
    let up = calls
        .lines()
        .position(|l| l.contains("--project-name innos-hb ") && l.contains(" up --detach"))
        .unwrap();
    assert!(down < up);
    assert!(!calls.contains("--volumes"));
    assert!(!calls.contains(" pull "));

    let (_, services) = server.get("/api/services", &token).await;
    let hb = services
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "hb")
        .unwrap();
    assert_eq!(hb["local"], true);
    assert_eq!(hb["port"], 8581);
    let access = |port: u16| json!({ "port": port, "public": false, "local": true });
    let (status, _) = server
        .call("PUT", "/api/services/hb/access", &token, access(8582))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, services) = server.get("/api/services", &token).await;
    let hb = services
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "hb")
        .unwrap();
    assert_eq!(hb["port"], 8582);
    let (status, reply) = server
        .call("PUT", "/api/services/hb/access", &token, access(0))
        .await;
    assert_eq!(reply["error"], "invalid_port", "{status}");
    let (status, reply) = server
        .call("POST", "/api/found/hb/import", &token, body)
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::CONFLICT, &json!("service_exists"))
    );

    let (status, _) = server
        .call(
            "POST",
            "/api/found/innos-web/import",
            &token,
            json!({ "name": "web2" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = server
        .call("POST", "/api/found/hb/import", "", json!({ "name": "x" }))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn embedded_services_open_over_https_at_home() {
    let service = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let service_port = service.local_addr().unwrap().port();
    let page =
        Router::new().fallback(async || ([(header::X_FRAME_OPTIONS, "DENY")], "hello from hb"));
    tokio::spawn(async move { axum::serve(service, page).await });

    let server = harness().await;
    let token = server.set_up().await;
    let auth = format!("Bearer {token}");
    let ask = async || {
        let headers = [("authorization", auth.as_str()), ("host", "localhost:8090")];
        server
            .raw("POST", "/api/services/hb/embed", &headers, b"")
            .await
    };
    fs::create_dir_all(server.dir.join("services/hb")).unwrap();
    fs::write(server.dir.join("services/hb/compose.yaml"), "services: {}").unwrap();
    let mut access = ServiceAccess {
        name: "hb".into(),
        port: Some(service_port),
        public: false,
        local: false,
        embed: false,
        screen: None,
    };
    server.store.set_service_access(&access).await.unwrap();
    assert_eq!(ask().await.0, StatusCode::NOT_FOUND);

    access.embed = true;
    server.store.set_service_access(&access).await.unwrap();
    let (status, _, body) = ask().await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let url: Value = serde_json::from_slice(&body).unwrap();
    let url = url["url"].as_str().unwrap().to_owned();
    let port: u16 = url
        .strip_prefix("https://localhost:")
        .and_then(|rest| rest.strip_suffix('/'))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(server.store.secure_port("hb").await.unwrap(), Some(port));
    let (_, _, again) = ask().await;
    assert_eq!(again, body);

    let cert = port::local_certificate(&server.dir).unwrap().0;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.into()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let socket = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect("localhost".try_into().unwrap(), socket)
        .await
        .unwrap();
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(tls))
            .await
            .unwrap();
    tokio::spawn(connection);
    let request = Request::builder()
        .uri("/")
        .header(header::HOST, format!("localhost:{port}"))
        .body(Body::empty())
        .unwrap();
    let response = sender.send_request(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response.headers().contains_key(header::X_FRAME_OPTIONS));
    assert_eq!(
        response.headers()[header::CONTENT_SECURITY_POLICY],
        "frame-ancestors https://localhost:8090"
    );
    let text = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(text, "hello from hb");

    access.screen = Some(Screen::Page);
    server.store.set_service_access(&access).await.unwrap();
    let mut send = async |path: &str, cookie: Option<&str>| {
        let mut request = Request::builder()
            .uri(path)
            .header(header::HOST, format!("localhost:{port}"));
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        sender
            .send_request(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    };
    assert_eq!(send("/", None).await.status(), StatusCode::FORBIDDEN);
    let (_, _, body) = ask().await;
    let url: Value = serde_json::from_slice(&body).unwrap();
    let url = url["url"].as_str().unwrap().to_owned();
    let enter = url
        .strip_prefix(&format!("https://localhost:{port}"))
        .unwrap()
        .to_owned();
    assert!(enter.starts_with("/_innos/enter?ticket="));
    let entered = send(&enter, None).await;
    assert_eq!(entered.status(), StatusCode::SEE_OTHER);
    let cookie = entered.headers()[header::SET_COOKIE].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    assert!(cookie.starts_with("__Host-innos_screen_hb="));
    assert_eq!(send(&enter, None).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(send("/", Some(&cookie)).await.status(), StatusCode::OK);
    let forged = "__Host-innos_screen_hb=made-up";
    assert_eq!(
        send("/", Some(forged)).await.status(),
        StatusCode::FORBIDDEN
    );

    access.screen = Some(Screen::Windows);
    access.embed = false;
    server.store.set_service_access(&access).await.unwrap();
    assert_eq!(
        send("/", Some(&cookie)).await.status(),
        StatusCode::FORBIDDEN
    );
    let (_, _, body) = ask().await;
    let url: Value = serde_json::from_slice(&body).unwrap();
    let url = url["url"].as_str().unwrap();
    assert!(url.starts_with(&format!("wss://localhost:{port}/_innos/socket?ticket=")));
}

#[tokio::test(flavor = "multi_thread")]
async fn copies_and_moves_files_between_servers() {
    let a = harness().await;
    let token = a.set_up().await;
    let (status, _) = a
        .call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = a
        .call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, join) = a.get("/api/cluster/token", &token).await;

    let b = harness().await;
    fs::write(b.dir.join("edition"), "pro").unwrap();
    b.cluster
        .join(join["token"].as_str().unwrap())
        .await
        .unwrap();
    for _ in 0..100 {
        if b.store.has_users().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let photos = b.dir.join("files/Photos");
    fs::create_dir_all(photos.join("Trip")).unwrap();
    fs::write(photos.join("a.txt"), "hello").unwrap();
    fs::write(photos.join("Trip/b.txt"), "world").unwrap();
    let b_id = b.cluster.me().await.unwrap().to_string();

    let (status, reply) = a
        .call(
            "POST",
            "/api/files/import",
            &token,
            json!({ "server": b_id, "paths": ["Photos"], "to": "" }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    let copied = a.dir.join("files/Photos");
    assert_eq!(fs::read_to_string(copied.join("a.txt")).unwrap(), "hello");
    assert_eq!(
        fs::read_to_string(copied.join("Trip/b.txt")).unwrap(),
        "world"
    );
    assert!(photos.join("a.txt").exists(), "a copy leaves the original");

    fs::create_dir_all(a.dir.join("files/Moved")).unwrap();
    let (status, reply) = a
        .call(
            "POST",
            "/api/files/import",
            &token,
            json!({ "server": b_id, "paths": ["Photos/a.txt"], "to": "Moved", "remove": true }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert_eq!(
        fs::read_to_string(a.dir.join("files/Moved/a.txt")).unwrap(),
        "hello"
    );
    assert!(
        !photos.join("a.txt").exists(),
        "a move takes the original away"
    );

    let (_, reply) = a
        .call(
            "POST",
            "/api/files/import",
            &token,
            json!({ "server": b_id, "paths": ["Photos/missing.txt"], "to": "" }),
        )
        .await;
    assert_eq!(reply["error"], "file_not_found");
}

#[tokio::test(flavor = "multi_thread")]
async fn moves_an_service_and_its_data_to_another_server() {
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    let (_, join) = a.get("/api/cluster/token", &token).await;
    let b = harness().await;
    fs::write(b.dir.join("edition"), "pro").unwrap();
    b.cluster
        .join(join["token"].as_str().unwrap())
        .await
        .unwrap();
    for _ in 0..100 {
        if b.store.has_users().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let b_id = b.cluster.me().await.unwrap().to_string();

    let template = "services:\n  web:\n    image: memos:{{version}}\n    ports: [\"{{port}}:5230\"]\n    volumes: [data:/data]\nvolumes:\n  data:\n";
    let body = json!({ "name": "web", "compose": template, "version": "1.0", "digest": DIGEST });
    let (status, reply) = a
        .call(
            "POST",
            &format!("/api/servers/{b_id}/services"),
            &token,
            body,
        )
        .await;
    assert!(status.is_success(), "{status} {reply}");
    assert!(b.dir.join("services/web/compose.yaml").exists());

    let (status, reply) = a
        .call(
            "POST",
            "/api/services/web/move-here",
            &token,
            json!({ "from": b_id }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    assert!(
        fs::read_to_string(a.dir.join("services/web/compose.yaml"))
            .unwrap()
            .contains("memos:1.0")
    );
    assert_eq!(
        fs::read_to_string(a.dir.join("restored")).unwrap(),
        "snapshot",
        "the service's data came along"
    );
    assert!(
        !b.dir.join("services/web/compose.yaml").exists(),
        "the original is gone"
    );
    let (_, services) = a.get("/api/services", &token).await;
    assert_eq!(services[0]["name"], "web");

    let (_, reply) = a
        .call(
            "POST",
            "/api/services/web/move-here",
            &token,
            json!({ "from": b_id }),
        )
        .await;
    assert_eq!(reply["error"], "service_exists");
}

#[tokio::test(flavor = "multi_thread")]
async fn keeps_copies_of_backups_on_other_servers() {
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    let (_, join) = a.get("/api/cluster/token", &token).await;
    let b = harness().await;
    fs::write(b.dir.join("edition"), "pro").unwrap();
    b.cluster
        .join(join["token"].as_str().unwrap())
        .await
        .unwrap();
    for _ in 0..100 {
        if b.store.has_users().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (_, copies) = a.get("/api/backups/copies", &token).await;
    assert_eq!(copies, json!({ "copies": 2 }));

    let template = "services:\n  web:\n    image: memos:{{version}}\n    volumes: [data:/data]\nvolumes:\n  data:\n";
    let body = json!({ "name": "web", "compose": template, "version": "1.0", "digest": DIGEST });
    a.call("POST", "/api/services", &token, body).await;
    let (status, _) = a
        .call("POST", "/api/services/web/backups", &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, backups) = a.get("/api/backups", &token).await;
    let id = backups[0]["id"].as_str().unwrap().to_owned();

    innos_server::copies::pass(&a.server).await.unwrap();
    let copy = b.dir.join(format!("backups/web/{id}"));
    assert!(copy.join("backup.json").exists(), "the backup reached b");
    let meta: Value =
        serde_json::from_str(&fs::read_to_string(copy.join("backup.json")).unwrap()).unwrap();
    let chunk = meta["chunks"]["data"][0].as_str().unwrap().to_owned();
    assert!(
        b.dir
            .join("backups/.chunks")
            .join(&chunk[..2])
            .join(&chunk)
            .exists()
    );

    let (status, _) = a
        .call("PUT", "/api/backups/copies", &token, json!({ "copies": 1 }))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    for _ in 0..100 {
        if b.server.services.backup_copies().await.unwrap() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    innos_server::copies::pass(&b.server).await.unwrap();
    assert!(
        !copy.exists(),
        "b lets go of its copy once only one is wanted"
    );
    assert!(
        a.dir.join(format!("backups/web/{id}/backup.json")).exists(),
        "the server running the service keeps it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn replicates_folders_across_the_cluster() {
    let a = harness().await;
    let token = a.set_up().await;
    let (status, _) = a.get("/api/folders", &token).await;
    assert_eq!(status, StatusCode::OK);
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    let (_, join) = a.get("/api/cluster/token", &token).await;
    let b = harness().await;
    fs::write(b.dir.join("edition"), "pro").unwrap();
    b.cluster
        .join(join["token"].as_str().unwrap())
        .await
        .unwrap();
    let b_id = b.cluster.me().await.unwrap().to_string();
    add_linux_user(&a.dir, "ada", "!");
    fs::create_dir_all(a.dir.join("files/home/ada/Photos/Trip")).unwrap();
    fs::create_dir_all(a.dir.join("files/home/ada/.ssh")).unwrap();
    fs::create_dir_all(a.dir.join("files/etc")).unwrap();

    for (path, error) in [
        ("../etc", "invalid_path"),
        ("home/ada/Missing", "file_not_found"),
        ("etc", "not_keepable"),
        ("home/ada", "not_keepable"),
        ("home/ada/.ssh", "not_keepable"),
    ] {
        let (_, reply) = a
            .call(
                "POST",
                "/api/folders",
                &token,
                json!({ "path": path, "servers": [b_id] }),
            )
            .await;
        assert_eq!(reply["error"], error, "{path}");
    }
    let (_, reply) = a
        .call(
            "POST",
            "/api/folders",
            &token,
            json!({ "path": "home/ada/Photos", "servers": [] }),
        )
        .await;
    assert_eq!(reply["error"], "choose_another_server");

    let (status, made) = a
        .call(
            "POST",
            "/api/folders",
            &token,
            json!({ "path": "/home/ada/Photos/", "servers": [b_id] }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let id = made["id"].as_str().unwrap().to_owned();
    let (_, reply) = a
        .call(
            "POST",
            "/api/folders",
            &token,
            json!({ "path": "home/ada/Photos/Trip", "servers": [b_id] }),
        )
        .await;
    assert_eq!(reply["error"], "already_replicated");

    for _ in 0..100 {
        if b.cluster
            .folder_view()
            .await
            .is_some_and(|v| v.folders.contains_key(&id))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let view = b.cluster.folder_view().await.unwrap();
    let folder = &view.folders[&id];
    assert_eq!(folder.path, "home/ada/Photos");
    assert_eq!(folder.label, "Photos");
    assert_eq!(folder.servers.len(), 2);

    let (_, listed) = a.get("/api/folders", &token).await;
    assert_eq!(listed[0]["path"], "home/ada/Photos");
    assert_eq!(listed[0]["servers"].as_array().unwrap().len(), 2);

    let (status, reply) = a
        .call(
            "PUT",
            &format!("/api/folders/{id}"),
            &token,
            json!({ "servers": [] }),
        )
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::BAD_REQUEST, &json!("choose_another_server"))
    );
    let (status, _) = a
        .call("DELETE", &format!("/api/folders/{id}"), &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, listed) = a.get("/api/folders", &token).await;
    assert_eq!(listed, json!([]));
    assert!(
        a.dir.join("files/home/ada/Photos/Trip").exists(),
        "stopping keeps the files"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn embedded_services_open_from_any_server_in_the_cluster() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let service = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let service_port = service.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = service.accept().await.unwrap();
            tokio::spawn(async move {
                let mut head = vec![0; 4096];
                let count = socket.read(&mut head).await.unwrap();
                let head = String::from_utf8_lossy(&head[..count]).to_lowercase();
                if head.contains("upgrade: websocket") {
                    socket
                        .write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: websocket\r\n\r\n")
                        .await
                        .unwrap();
                    let mut message = [0; 4];
                    socket.read_exact(&mut message).await.unwrap();
                    socket.write_all(&message).await.unwrap();
                } else {
                    let host = head
                        .lines()
                        .find_map(|line| line.strip_prefix("x-forwarded-host: "))
                        .unwrap_or_default()
                        .to_owned();
                    let body = format!("hello from b via {host}");
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(reply.as_bytes()).await.unwrap();
                }
            });
        }
    });

    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    let (_, join) = a.get("/api/cluster/token", &token).await;
    let b = harness().await;
    fs::write(b.dir.join("edition"), "pro").unwrap();
    b.cluster
        .join(join["token"].as_str().unwrap())
        .await
        .unwrap();
    fs::create_dir_all(b.dir.join("services/hb")).unwrap();
    fs::write(b.dir.join("services/hb/compose.yaml"), "services: {}").unwrap();
    b.store
        .set_service_access(&ServiceAccess {
            name: "hb".into(),
            port: Some(service_port),
            public: false,
            local: false,
            embed: true,
            screen: None,
        })
        .await
        .unwrap();

    let auth = format!("Bearer {token}");
    let headers = [("authorization", auth.as_str()), ("host", "localhost:8090")];
    let mut reply = (
        StatusCode::NOT_FOUND,
        Default::default(),
        Default::default(),
    );
    for _ in 0..50 {
        reply = a.raw("POST", "/api/services/hb/embed", &headers, b"").await;
        if reply.0 == StatusCode::OK {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let (status, _, body) = reply;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let url: Value = serde_json::from_slice(&body).unwrap();
    let port: u16 = url["url"]
        .as_str()
        .unwrap()
        .strip_prefix("https://localhost:")
        .and_then(|rest| rest.strip_suffix('/'))
        .unwrap()
        .parse()
        .unwrap();

    let cert = port::local_certificate(&a.dir).unwrap().0;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.into()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let open = async || {
        let socket = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        tokio_rustls::TlsConnector::from(config.clone())
            .connect("localhost".try_into().unwrap(), socket)
            .await
            .unwrap()
    };

    let mut page = open().await;
    let request = format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n");
    page.write_all(request.as_bytes()).await.unwrap();
    let mut text = String::new();
    page.read_to_string(&mut text).await.ok();
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(
        text.to_lowercase()
            .contains("content-security-policy: frame-ancestors https://localhost:8090"),
        "{text}"
    );
    assert!(
        text.ends_with(&format!("hello from b via localhost:{port}")),
        "{text}"
    );

    let mut socket = open().await;
    let request = format!(
        "GET /ws HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n"
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(socket.read_u8().await.unwrap());
    }
    assert!(
        head.starts_with(b"HTTP/1.1 101"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    socket.write_all(b"ping").await.unwrap();
    let mut echoed = [0; 4];
    socket.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"ping");
}

#[tokio::test(flavor = "multi_thread")]
async fn databases_get_a_password_and_hand_their_address_to_services() {
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    let source = "[databases.main]\nengine = \"postgres\"\n\n[services.web]\nimage = \"y\"\ndatabases = [\"main\"]\n";
    let (status, reply) = a
        .call("PUT", "/api/deploy", &token, json!({ "source": source }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    assert!(
        !a.dir.join("services/web").exists(),
        "a service waits until its database takes writes"
    );
    let writer = innos_server::cluster::Writer {
        server: a.cluster.me().await.unwrap(),
        since: 0,
        took_over_from: None,
    };
    a.cluster
        .deploy_change(innos_server::cluster::DeployChange::Writer {
            service: "main".into(),
            writer: Some(writer),
        })
        .await
        .unwrap();
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();

    let (_, reply) = a.get("/api/deploy", &token).await;
    let main = reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "main")
        .unwrap()
        .clone();
    assert_eq!(main["kind"], "database", "{reply}");
    assert_eq!(main["from"], "postgres 18");
    assert_eq!(main["database"]["address"], "main.innos");
    assert_eq!(main["database"]["used_by"], json!(["web"]));
    assert!(
        !reply.to_string().contains("postgres://"),
        "passwords stay out of the view"
    );

    let (status, found) = a.get("/api/deploy/databases/main/connection", &token).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    let url = found["url"].as_str().unwrap().to_owned();
    assert!(
        url.starts_with("postgres://app:") && url.ends_with("@main.innos:5432/app"),
        "{url}"
    );
    let password = &url["postgres://app:".len()..url.find('@').unwrap()];
    assert_eq!(password.len(), 32);

    let compose = fs::read_to_string(a.dir.join("services/web/compose.yaml")).unwrap();
    assert!(
        !compose.contains(&url),
        "services don't get the admin login: {compose}"
    );
    assert!(
        compose.contains("postgres://web:") && compose.contains("@main.innos:5432/web"),
        "services get their own database: {compose}"
    );
    assert!(compose.contains("\"PGHOST\": \"main.innos\""), "{compose}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_service_waits_and_says_why_without_holding_up_others() {
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" })).await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" })).await;
    let calls = || fs::read_to_string(a.dir.join("calls")).unwrap_or_default();
    let tried = || calls().lines().filter(|l| l.contains("innos-bad ") && l.contains(" config --quiet")).count();
    let deploy = async |source: &str| {
        let (status, reply) = a.call("PUT", "/api/deploy", &token, json!({ "source": source })).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    };
    let bad = "[services.bad]\nimage = \"broken\"\n";
    deploy(bad).await;
    assert_eq!(tried(), 1);
    let (_, view) = a.get("/api/deploy", &token).await;
    assert_eq!(view["history"][0]["status"], "failed", "{view}");
    assert!(view["history"][0]["error"].as_str().unwrap().contains("bad compose file"), "{view}");
    let (_, alerts) = a.get("/api/alerts", &token).await;
    assert_eq!(alerts["alerts"][0]["key"], "cluster:service:bad:deploy", "{alerts}");

    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    assert_eq!(tried(), 1, "it waits before it tries again");

    deploy(&format!("{bad}[services.web]\nimage = \"x\"\n")).await;
    assert!(calls().contains("--project-name innos-web "), "others go ahead");

    deploy("[services.web]\nimage = \"x\"\n").await;
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let (_, alerts) = a.get("/api/alerts", &token).await;
    assert!(alerts["alerts"][0]["resolved_at"].is_number(), "{alerts}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_service_holds_up_neither_the_others_nor_a_newer_deploy() {
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" })).await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" })).await;
    fs::write(a.dir.join("slow"), "innos-aaa ").unwrap();
    let slow = "[services.aaa]\nimage = \"x\"\n";
    let deploy = async |source: &str| {
        let (status, reply) = a.call("PUT", "/api/deploy", &token, json!({ "source": source })).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    };
    let up = |name: &str| a.dir.join(format!("services/{name}/compose.yaml")).exists();
    let round = innos_server::deploy::run::round;
    let soon = async |what: &str, test: &dyn Fn() -> bool| {
        for _ in 0..100 {
            if test() {
                return;
            }
            round(&a.server).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("{what}");
    };
    deploy(&format!("{slow}[services.web]\nimage = \"x\"\n")).await;
    soon("web installs beside it", &|| up("web")).await;
    let (_, view) = a.get("/api/deploy", &token).await;
    assert!(view["activity"]["rolling"]["aaa"].is_string(), "{view}");
    assert_eq!(view["history"][0]["status"], "deploying", "{view}");

    deploy(&format!("{slow}[services.new]\nimage = \"x\"\n")).await;
    soon("a newer deploy goes ahead", &|| up("new")).await;
    soon("the service it leaves out is removed", &|| !up("web")).await;
    assert!(a.server.deployer.activity().rolling.contains_key("aaa"));

    fs::remove_file(a.dir.join("slow")).unwrap();
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    assert!(a.server.deployer.activity().rolling.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_that_lost_its_compose_file_is_installed_again() {
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" })).await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" })).await;
    let source = "[services.web]\nimage = \"x\"\n";
    a.call("PUT", "/api/deploy", &token, json!({ "source": source })).await;
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let folder = a.dir.join("services/web");
    fs::remove_file(folder.join("compose.yaml")).unwrap();
    fs::write(folder.join("kept"), "data").unwrap();
    a.call("PUT", "/api/deploy", &token, json!({ "source": source })).await;
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    assert!(folder.join("compose.yaml").exists());
    assert_eq!(fs::read_to_string(folder.join("kept")).unwrap(), "data");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_file_from_a_newer_server_changes_nothing() {
    use innos_server::cluster::DeployChange;
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" })).await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" })).await;
    let source = "[services.web]\nimage = \"x\"\nbackups = { every = \"1h\" }\n";
    let (status, reply) = a.call("PUT", "/api/deploy", &token, json!({ "source": source })).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let compose = a.dir.join("services/web/compose.yaml");
    assert!(compose.exists());

    let mut newer = a.cluster.deploy_state().await.unwrap().deployed.unwrap();
    newer.source = "[services.other]\nimage = \"y\"\nfrom_the_future = true\n".into();
    newer.services = ["other".to_owned()].into();
    a.cluster.deploy_change(DeployChange::Apply(newer)).await.unwrap();
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    assert!(compose.exists(), "nothing is removed");
    let (_, policies) = a.get("/api/backups/policy", &token).await;
    assert_eq!(policies["services"]["web"]["every_hours"], 1, "{policies}");
    let (status, view) = a.get("/api/deploy", &token).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let (status, reply) = a.call("POST", "/api/deploy/jobs/report/run", &token, json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
    assert_eq!(reply["error"], "deploy_unreadable");

    let (status, reply) = a.call("PUT", "/api/deploy", &token, json!({ "source": source })).await;
    assert_eq!(status, StatusCode::OK, "a file it can read puts it right: {reply}");
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    assert!(compose.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_can_be_let_go_by_its_repository() {
    use innos_server::cluster::{DeployChange, Repository};
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" })).await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" })).await;
    let source = "[projects.shop]\n\n[services.web]\nimage = \"x\"\n";
    a.call("PUT", "/api/deploy", &token, json!({ "source": source })).await;
    let mut deployed = a.cluster.deploy_state().await.unwrap().deployed.unwrap();
    let owner = Repository {
        id: 42,
        name: "acme/shop".into(),
        environment: None,
    };
    deployed.repositories.insert("shop".into(), owner);
    a.cluster.deploy_change(DeployChange::Apply(deployed)).await.unwrap();

    let (status, reply) = a.call("PUT", "/api/deploy", &token, json!({ "source": source })).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let kept = a.cluster.deploy_state().await.unwrap().deployed.unwrap();
    assert_eq!(kept.repositories["shop"].id, 42, "a new cluster file keeps it");

    let (_, made) = a
        .call("POST", "/api/dev/tokens", &token, json!({ "name": "ci", "project": "shop" }))
        .await;
    let ci = made["secret"].as_str().unwrap().to_owned();
    let path = "/api/dev/projects/shop/repository";
    let (status, _) = a.call("DELETE", path, &ci, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a project can't let itself go");
    let (_, project) = a.get("/api/dev/projects/shop", &ci).await;
    assert_eq!(project["repository"], "acme/shop");
    let (status, reply) = a.call("DELETE", path, &token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["repository"], Value::Null);
    let (status, _) = a.call("DELETE", path, &token, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn projects_deploy_their_own_files() {
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    let me = a.cluster.me().await.unwrap().to_string();
    let root = format!(
        "[projects.shop]\n\n[services.cache]\nbackground = true\nimage = \"cache\"\non = \"{me}\"\n"
    );
    let (status, reply) = a
        .call("PUT", "/api/deploy", &token, json!({ "source": root }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (_, made) = a
        .call(
            "POST",
            "/api/dev/tokens",
            &token,
            json!({ "name": "ci", "project": "shop" }),
        )
        .await;
    let ci = made["secret"].as_str().unwrap().to_owned();
    let (status, view) = a.get("/api/dev/deploy", &ci).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(!view.to_string().contains("cache"), "a project token sees the rest: {view}");
    let (status, _) = a
        .call("PUT", "/api/dev/deploy", &ci, json!({ "source": root }))
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a project token can't touch the cluster file"
    );
    let (status, _) = a
        .call(
            "POST",
            "/api/dev/tokens",
            &ci,
            json!({ "name": "more", "project": "shop" }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let shop = format!(
        "[services.api]\nbackground = true\nimage = \"api:1\"\non = \"{me}\"\nsecrets = [\"KEY\"]\n\n\
         [jobs.report]\nfrom = \"api\"\ncommand = [\"report\"]\nschedule = \"@daily\"\n"
    );
    let (status, reply) = a
        .call(
            "PUT",
            "/api/deploy/projects/shop/secrets/KEY",
            &token,
            json!({ "value": "once" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = a
        .call(
            "POST",
            "/api/dev/projects/shop/plan",
            &ci,
            json!({ "source": shop }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let steps = reply["plan"]["steps"].as_array().unwrap();
    assert!(steps.iter().any(|step| step["service"] == "shop-api"), "{reply}");
    let (status, reply) = a
        .call(
            "PUT",
            "/api/dev/projects/shop",
            &ci,
            json!({ "source": shop }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["file"], shop);
    assert!(reply["release"]["id"].is_number(), "{reply}");

    let (_, view) = a.get("/api/deploy", &token).await;
    assert_eq!(view["file"], root, "the cluster file stays as written");
    assert_eq!(view["projects"]["shop"]["names"], json!(["shop-api", "shop-report"]));
    assert_eq!(view["history"][0]["title"], "Deployed shop");
    let vaults = view["vaults"]["services"].as_array().unwrap();
    let vault = |name: &str| vaults.iter().find(|v| v["service"] == name).unwrap().clone();
    assert_eq!(vault("shop-api")["project"], "shop");
    assert_eq!(
        vault("shop-api")["needs"],
        json!([{ "name": "KEY", "from": "project", "vault": "shop" }])
    );
    assert_eq!(vault("shop-report")["needs"][0]["from"], "project");
    assert_eq!(vault("cache")["project"], Value::Null);
    assert_eq!(view["vaults"]["projects"][0]["project"], "shop");
    assert_eq!(view["vaults"]["projects"][0]["own"][0]["name"], "KEY");

    a.call(
        "PUT",
        "/api/deploy/services/shop-api/secrets/KEY",
        &token,
        json!({ "value": "own" }),
    )
    .await;
    let (_, view) = a.get("/api/deploy", &token).await;
    let vaults = view["vaults"]["services"].as_array().unwrap();
    let vault = |name: &str| vaults.iter().find(|v| v["service"] == name).unwrap().clone();
    assert_eq!(vault("shop-api")["needs"][0]["from"], "service");
    assert_eq!(
        vault("shop-report")["needs"][0],
        json!({ "name": "KEY", "from": "inherited", "vault": "shop-api" }),
        "a job uses its service's secrets before the project's"
    );
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let (_, view) = a.get("/api/deploy", &token).await;
    let names: Vec<&str> = view["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["name"].as_str())
        .collect();
    assert!(names.contains(&"shop-api") && names.contains(&"cache"), "{view}");
    let api = view["items"].as_array().unwrap().iter().find(|item| item["name"] == "shop-api").unwrap();
    assert_eq!((&api["short"], &api["project"]), (&json!("api"), &json!("shop")));

    let (status, reply) = a
        .call(
            "PUT",
            "/api/dev/projects/other",
            &ci,
            json!({ "source": shop }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    let (status, reply) = a
        .call(
            "PUT",
            "/api/deploy/projects/shop/secrets/FROM_CI",
            &ci,
            json!({ "value": "v" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "a project sets its own secrets: {reply}");
    assert_eq!(reply, json!({ "project": "shop", "secret": "FROM_CI" }));
    let (status, _) = a
        .call(
            "PUT",
            "/api/deploy/projects/other/secrets/FROM_CI",
            &ci,
            json!({ "value": "v" }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let same = format!("[services.cache]\nimage = \"x\"\non = \"{me}\"\n");
    let (status, reply) = a
        .call(
            "POST",
            "/api/dev/projects/shop/plan",
            &ci,
            json!({ "source": same }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "it's the project's own cache: {reply}");
    let clash = format!("{root}\n[services.shop-api]\nimage = \"x\"\non = \"{me}\"\n");
    let (status, reply) = a
        .call("PUT", "/api/deploy", &token, json!({ "source": clash }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(
        reply["problems"][0]["message"],
        "shop-api is already in the cluster file."
    );
    let (status, _) = a
        .call("DELETE", "/api/dev/projects/shop", &ci, json!({}))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let updated =
        format!("{root}\n[services.extra]\nbackground = true\nimage = \"extra\"\non = \"{me}\"\n");
    a.call("PUT", "/api/deploy", &token, json!({ "source": updated }))
        .await;
    let (_, view) = a.get("/api/deploy", &token).await;
    assert_eq!(
        view["projects"]["shop"]["file"], shop,
        "the project survives a new cluster file"
    );

    let (_, global) = a
        .call(
            "POST",
            "/api/dev/tokens",
            &token,
            json!({ "name": "terraform" }),
        )
        .await;
    let global = global["secret"].as_str().unwrap().to_owned();
    let (status, reply) = a
        .call("DELETE", "/api/dev/projects/shop", &global, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply["file"].is_null());
    let (status, reply) = a
        .call(
            "PUT",
            "/api/dev/projects/fresh",
            &global,
            json!({ "source": shop }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "a project doesn't need declaring: {reply}");
    let (_, view) = a.get("/api/deploy", &token).await;
    assert_eq!(view["projects"]["fresh"]["file"], shop);
    let (status, _) = a
        .call(
            "PUT",
            "/api/dev/projects/Not_Valid",
            &global,
            json!({ "source": shop }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn deploys_services_across_the_cluster_from_a_file() {
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    let (_, join) = a.get("/api/cluster/token", &token).await;
    let b = harness().await;
    fs::write(b.dir.join("edition"), "pro").unwrap();
    b.cluster
        .join(join["token"].as_str().unwrap())
        .await
        .unwrap();
    let a_id = a.cluster.me().await.unwrap().to_string();
    let b_id = b.cluster.me().await.unwrap().to_string();
    for _ in 0..50 {
        let (_, servers) = a.get("/api/servers", &token).await;
        if servers
            .as_array()
            .is_some_and(|s| s.len() == 2 && s.iter().all(|s| s["health"] == "up"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let (_, made) = a
        .call(
            "POST",
            "/api/dev/tokens",
            &token,
            json!({ "name": "laptop" }),
        )
        .await;
    let developer = made["secret"].as_str().unwrap().to_owned();
    let (status, reply) = a
        .call(
            "POST",
            "/api/dev/deploy/plan",
            &developer,
            json!({ "source": "" }),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the CLI plans with a developer token: {reply}"
    );
    let (status, _) = a
        .call(
            "POST",
            "/api/deploy/plan",
            &developer,
            json!({ "source": "" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "and the same way people do");
    let (status, reply) = a
        .call(
            "PUT",
            "/api/deploy/services/worker/secrets/API_KEY",
            &developer,
            json!({ "value": "s3cret" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "Terraform sets secrets with a developer token: {reply}");
    let (status, _) = a.get("/api/tailscale", &developer).await;
    assert_eq!(status, StatusCode::OK, "and reads the tailnet");
    let (status, _) = a.get("/api/servers", &developer).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "but nothing outside what it manages");

    let (status, reply) = a
        .call(
            "POST",
            "/api/deploy/plan",
            &token,
            json!({ "source": "[services.Web]\nimage = \"x\"" }),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply["problems"][0]["service"], "Web");

    let on = |server: &str| format!("[services.web]\nimage = \"x\"\non = \"{server}\"\n");
    let (status, reply) = a
        .call(
            "POST",
            "/api/deploy/plan",
            &token,
            json!({ "source": on(&b_id) }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["plan"]["steps"][0]["kind"], "install");
    assert_eq!(
        reply["plan"]["steps"][0]["on"],
        json!(b_id.parse::<u64>().unwrap())
    );

    let (status, reply) = a
        .call(
            "PUT",
            "/api/deploy",
            &token,
            json!({ "source": on(&b_id), "name": "cluster.toml" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["file"], on(&b_id));
    assert_eq!(reply["source"]["kind"], "upload");
    assert_eq!(reply["source"]["name"], "cluster.toml");
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(reply["items"][0]["name"], "web");
    assert_eq!(reply["items"][0]["servers"][0]["id"], b_id);
    let on_b = format!("/api/servers/{b_id}/services");
    let (_, services) = a.get(&on_b, &token).await;
    assert!(services[0]["revision"].is_string(), "{services}");
    assert_eq!((&services[0]["deployed"], &services[0]["background"]), (&json!(true), &json!(false)));

    let background = format!("[services.web]\nbackground = true\nimage = \"y\"\non = \"{b_id}\"\n");
    a.call(
        "PUT",
        "/api/deploy",
        &token,
        json!({ "source": background }),
    )
    .await;
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(reply["plan"]["steps"][0]["kind"], "update", "{reply}");
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let (_, services) = a.get(&on_b, &token).await;
    let (_, why) = a.get("/api/deploy", &token).await;
    assert_eq!(
        services[0]["background"], true,
        "services stay off the desktop: {why}"
    );
    let compose = fs::read_to_string(b.dir.join("services/web/compose.yaml")).unwrap();
    assert!(
        compose.contains("\"image\": \"y\""),
        "a new compose file is applied: {compose}"
    );

    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(reply["history"][0]["title"], "Uploaded deploy.toml");
    assert_eq!(reply["history"][0]["status"], "done", "{reply}");
    assert_eq!(reply["history"][1]["status"], "done");
    let background_release = reply["history"][0]["id"].clone();

    let secret =
        format!("[services.web]\nimage = \"y\"\non = \"{b_id}\"\nsecrets = [\"DB_PASSWORD\"]\n");
    a.call("PUT", "/api/deploy", &token, json!({ "source": secret }))
        .await;
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(reply["plan"]["steps"], json!([]), "{reply}");
    assert!(
        reply["plan"]["notes"][0]["text"]
            .as_str()
            .unwrap()
            .contains("DB_PASSWORD")
    );
    let vault = &reply["vaults"]["services"][0];
    assert_eq!(vault["service"], "web");
    assert_eq!(
        vault["needs"],
        json!([{ "name": "DB_PASSWORD", "from": null, "vault": null }])
    );
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(reply["history"][0]["status"], "deploying", "the secret may still be on its way: {reply}");
    tokio::time::sleep(std::time::Duration::from_secs(11)).await;
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(reply["history"][0]["status"], "failed", "{reply}");

    let (status, _) = a
        .call(
            "POST",
            "/api/secrets/server",
            &token,
            json!({ "name": "DB_PASSWORD", "value": "shared-pw" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(
        reply["vaults"]["services"][0]["needs"][0]["from"], "server",
        "falls back to the shared server vault: {reply}"
    );
    assert_eq!(reply["vaults"]["shared"][0]["name"], "DB_PASSWORD");
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let compose = fs::read_to_string(b.dir.join("services/web/compose.yaml")).unwrap();
    assert!(compose.contains("shared-pw"), "{compose}");

    let (status, reply) = a
        .call(
            "PUT",
            "/api/deploy/services/web/secrets/DB_PASSWORD",
            &token,
            json!({ "value": "hunter2" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let vault = &reply["vaults"]["services"][0];
    assert_eq!(vault["needs"][0]["from"], "service", "its own vault wins");
    assert_eq!(vault["own"][0]["name"], "DB_PASSWORD");
    assert!(
        !reply.to_string().contains("hunter2"),
        "secret values never leave the cluster"
    );
    assert_eq!(reply["plan"]["steps"][0]["kind"], "update", "{reply}");
    assert!(
        reply["plan"]["steps"][0]["text"]
            .as_str()
            .unwrap()
            .contains("new secrets")
    );
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let compose = fs::read_to_string(b.dir.join("services/web/compose.yaml")).unwrap();
    assert!(compose.contains("hunter2"), "{compose}");
    let (status, _) = a
        .call(
            "PUT",
            "/api/deploy/services/web/secrets/lower",
            &token,
            json!({ "value": "x" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, reply) = a
        .call(
            "POST",
            "/api/deploy/rollback",
            &token,
            json!({ "id": background_release }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["file"], background, "{}", reply["history"]);
    assert_eq!(reply["history"][0]["rollback_of"], background_release);
    assert_eq!(reply["held"], false, "uploads don't hold new deploys");
    let (status, _) = a
        .call("POST", "/api/deploy/approve", &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing is waiting");
    let (status, _) = a
        .call(
            "POST",
            "/api/deploy/move-now",
            &token,
            json!({ "service": "nope" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, reply) = a
        .call(
            "POST",
            "/api/deploy/move-now",
            &token,
            json!({ "service": "web" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["items"][0]["moving_now"], true, "{reply}");
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(
        reply["items"][0]["moving_now"], false,
        "nothing is lost, so it stops hurrying"
    );
    a.call(
        "PUT",
        "/api/deploy/services/gone/secrets/OLD",
        &token,
        json!({ "value": "x" }),
    )
    .await;
    let (_, reply) = a.get("/api/deploy", &token).await;
    let gone = reply["vaults"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["service"] == "gone")
        .cloned()
        .unwrap();
    assert_eq!(gone["removed"], true);
    let (_, reply) = a
        .call(
            "DELETE",
            "/api/deploy/services/gone/vault",
            &token,
            json!({}),
        )
        .await;
    assert!(
        !reply["vaults"]["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["service"] == "gone")
    );
    let (status, logs) = a
        .get(&format!("/api/servers/{b_id}/services/web/logs"), &token)
        .await;
    assert_eq!(status, StatusCode::OK, "{logs}");

    let (status, reply) = a
        .call(
            "PUT",
            "/api/deploy",
            &token,
            json!({ "source": "[services.api]\nbuild = \"api\"" }),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        reply["problems"][0]["message"]
            .as_str()
            .unwrap()
            .contains("git")
    );
    a.call("PUT", "/api/deploy", &token, json!({ "source": on(&b_id) }))
        .await;
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    assert!(
        b.dir.join("services/web/compose.yaml").exists(),
        "installed where the file says"
    );
    assert!(!a.dir.join("services/web").exists());
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(reply["plan"]["steps"], json!([]), "{reply}");

    a.call("PUT", "/api/deploy", &token, json!({ "source": on(&a_id) }))
        .await;
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(reply["plan"]["steps"][0]["kind"], "move", "{reply}");
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    assert!(
        a.dir.join("services/web/compose.yaml").exists(),
        "moved with its data"
    );
    assert!(!b.dir.join("services/web/compose.yaml").exists());

    a.call("PUT", "/api/deploy", &token, json!({ "source": "" }))
        .await;
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(reply["plan"]["steps"][0]["kind"], "remove", "{reply}");
    innos_server::deploy::run::round_to_the_end(&a.server).await.unwrap();
    assert!(!a.dir.join("services/web/compose.yaml").exists());
    let (_, reply) = a.get("/api/deploy", &token).await;
    assert_eq!(reply["plan"]["steps"], json!([]));
    assert!(a.cluster.deploy_state().await.unwrap().retired.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn named_vaults_are_shared_with_chosen_people() {
    let server = harness().await;
    let ada = server.set_up().await;
    let bob = json!({ "username": "bob", "password": PASSWORD, "role": "standard", "confirm": PASSWORD });
    server.call("POST", "/api/people", &ada, bob).await;
    let (_, reply) = server
        .call(
            "POST",
            "/api/login",
            "",
            json!({ "username": "bob", "password": PASSWORD }),
        )
        .await;
    let bob = reply["token"].as_str().unwrap().to_owned();

    let (status, _) = server
        .call("POST", "/api/vaults", &bob, json!({ "title": "Bob's", "deploys": true }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only admins make deploy vaults");
    let (status, made) = server
        .call("POST", "/api/vaults", &ada, json!({ "title": "Shop keys", "deploys": true }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["name"], "shop-keys");
    let (status, _) = server
        .call(
            "POST",
            "/api/secrets/shop-keys",
            &ada,
            json!({ "name": "API_KEY", "value": "k1" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = server.get("/api/secrets/shop-keys", &bob).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "bob isn't a member yet");
    let (_, status_view) = server.get("/api/secrets", &bob).await;
    assert!(
        !status_view["vaults"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["which"] == "shop-keys")
    );

    let (_, people) = server.get("/api/vaults/people", &bob).await;
    let id = |name: &str| {
        people
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (ada_id, bob_id) = (id("ada"), id("bob"));
    let (status, reply) = server
        .call(
            "PUT",
            "/api/vaults/shop-keys",
            &ada,
            json!({ "members": [ada_id, bob_id] }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (_, listed) = server.get("/api/secrets/shop-keys", &bob).await;
    assert_eq!(listed[0]["name"], "API_KEY");
    let (_, status_view) = server.get("/api/secrets", &bob).await;
    let vault = status_view["vaults"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["which"] == "shop-keys")
        .unwrap()
        .clone();
    assert_eq!(vault["title"], "Shop keys");
    assert_eq!(vault["members"].as_array().unwrap().len(), 2);
    assert_eq!(vault["deploys"], true);
    let (status, _) = server
        .call(
            "PUT",
            "/api/vaults/shop-keys",
            &ada,
            json!({ "members": ["someone-else"] }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    server
        .call("PUT", "/api/edition", &ada, json!({ "edition": "pro" }))
        .await;
    server
        .call("POST", "/api/cluster", &ada, json!({ "name": "Lab" }))
        .await;
    let me = server.cluster.me().await.unwrap().to_string();
    server
        .call("POST", "/api/vaults", &ada, json!({ "title": "Private" }))
        .await;
    let file = format!(
        "[services.api]\nbackground = true\nimage = \"api\"\non = \"{me}\"\nsecrets = [\"private/API_KEY\"]\nenv = {{ TOKEN = \"${{API_KEY}}\" }}\n"
    );
    let (status, reply) = server
        .call("PUT", "/api/deploy", &ada, json!({ "source": file }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (_, view) = server.get("/api/deploy", &ada).await;
    assert_eq!(view["plan"]["steps"], json!([]), "{view}");
    assert!(
        view["plan"]["notes"][0]["text"]
            .as_str()
            .unwrap()
            .contains("deploys can't open locked ones"),
        "{view}"
    );

    let (status, reply) = server
        .call("PUT", "/api/deploy", &ada, json!({ "source": file.replace("private/", "shop-keys/") }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (_, view) = server.get("/api/deploy", &ada).await;
    assert_eq!(view["plan"]["steps"][0]["kind"], "install", "{view}");
    let api = view["vaults"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["service"] == "api")
        .unwrap()
        .clone();
    assert_eq!(
        api["needs"],
        json!([{ "name": "shop-keys/API_KEY", "from": "vault", "vault": "shop-keys" }])
    );
    let dup = "[services.x]\nimage = \"x\"\nsecrets = [\"API_KEY\", \"shop-keys/API_KEY\"]\n";
    let (status, _) = server
        .call("POST", "/api/deploy/plan", &ada, json!({ "source": dup }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let vault_id = || async {
        sqlx::query_scalar::<_, String>("SELECT id FROM vaults WHERE kind = 'named'")
            .fetch_one(&server.store.pool())
            .await
            .unwrap()
    };
    let before = vault_id().await;
    server.server.vaults.check_admins().await.unwrap();
    assert_eq!(vault_id().await, before, "nobody left, so the key stays");
    server
        .call(
            "PUT",
            "/api/vaults/shop-keys",
            &ada,
            json!({ "members": [ada_id] }),
        )
        .await;
    server.server.vaults.check_admins().await.unwrap();
    assert_ne!(vault_id().await, before, "removing bob changes the key");
    let (status, _) = server.get("/api/secrets/shop-keys", &bob).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, listed) = server.get("/api/secrets/shop-keys", &ada).await;
    assert_eq!(listed[0]["name"], "API_KEY", "{listed}");

    let (status, _) = server.call("DELETE", "/api/vaults/shop-keys", &bob, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = server.call("DELETE", "/api/vaults/shop-keys", &ada, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = server.get("/api/secrets/shop-keys", &ada).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn keeps_secrets_encrypted_per_person_and_for_the_server() {
    let server = harness().await;
    let ada = server.set_up().await;
    let (status, made) = server
        .call(
            "POST",
            "/api/secrets/mine",
            &ada,
            json!({ "name": "GitHub", "value": "ghp_supersecret", "note": "work" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = made["id"].as_str().unwrap().to_owned();
    let (_, listed) = server.get("/api/secrets/mine", &ada).await;
    assert_eq!(listed[0]["name"], "GitHub");
    assert!(listed[0].get("value").is_none());
    let (_, read) = server.get(&format!("/api/secrets/mine/{id}"), &ada).await;
    assert_eq!(read["value"], "ghp_supersecret");

    let (status, _) = server
        .call(
            "POST",
            "/api/secrets/mine",
            &ada,
            json!({ "name": "GitHub", "value": "x" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = server
        .call(
            "PUT",
            &format!("/api/secrets/mine/{id}"),
            &ada,
            json!({ "name": "GitHub", "value": "ghp_rotated" }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _) = server
        .call(
            "POST",
            "/api/secrets/server",
            &ada,
            json!({ "name": "STRIPE_KEY", "value": "sk_live_1" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        server
            .server
            .vaults
            .server_secret("STRIPE_KEY")
            .await
            .unwrap()
            .as_deref(),
        Some("sk_live_1")
    );

    let bob =
        json!({ "username": "bob", "password": PASSWORD, "role": "standard", "confirm": PASSWORD });
    server.call("POST", "/api/people", &ada, bob).await;
    let (_, reply) = server
        .call(
            "POST",
            "/api/login",
            "",
            json!({ "username": "bob", "password": PASSWORD }),
        )
        .await;
    let bob = reply["token"].as_str().unwrap();
    let (_, listed) = server.get("/api/secrets/mine", bob).await;
    assert_eq!(listed, json!([]));
    let (status, _) = server.get(&format!("/api/secrets/mine/{id}"), bob).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = server.get("/api/secrets/server", bob).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, status) = server.get("/api/secrets", bob).await;
    assert_eq!(status["vaults"].as_array().unwrap().len(), 1);

    let (_, status) = server.get("/api/secrets", &ada).await;
    assert_eq!(status["protection"], "none");
    assert_eq!(status["vaults"][0]["unlocked"], true);
    assert_eq!(status["vaults"][1]["secrets"], 1);

    let rows: Vec<Vec<u8>> = sqlx::query_scalar("SELECT sealed FROM secrets")
        .fetch_all(&server.store.pool())
        .await
        .unwrap();
    for sealed in rows {
        let text = String::from_utf8_lossy(&sealed);
        assert!(!text.contains("ghp_") && !text.contains("GitHub") && !text.contains("sk_live"));
    }

    let again = innos::vault::Vaults::new(server.store.clone(), &server.dir);
    again.use_link(Arc::new(innos_server::node::VaultLink {
        remote: server.remote.clone(),
        cluster: server.cluster.clone(),
    }));
    again.start().await.unwrap();
    assert_eq!(
        again.server_secret("STRIPE_KEY").await.unwrap().as_deref(),
        Some("sk_live_1")
    );

    let (status, _) = server
        .call(
            "DELETE",
            &format!("/api/secrets/mine/{id}"),
            &ada,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn demoting_an_admin_changes_the_server_vault_key() {
    let server = harness().await;
    let ada = server.set_up().await;
    let bob =
        json!({ "username": "bob", "password": PASSWORD, "role": "admin", "confirm": PASSWORD });
    let (status, made) = server.call("POST", "/api/people", &ada, bob).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let (_, list) = server.get("/api/people", &ada).await;
    let bob_id = list["people"][1]["id"].as_str().unwrap().to_owned();
    let secret = json!({ "name": "DB_PASSWORD", "value": "hunter2" });
    let (status, _) = server
        .call("POST", "/api/secrets/server", &ada, secret)
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let service_item = json!({
        "name": "Chrome Safe Storage", "value": "aGVsbG8=",
        "attributes": { "application": "chrome" },
    });
    let (status, _) = server
        .call("POST", "/api/secrets/server", &ada, service_item.clone())
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = server
        .call("POST", "/api/secrets/server", &ada, service_item)
        .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "items with attributes may share a label"
    );

    let vault_id = || async {
        sqlx::query_scalar::<_, String>("SELECT id FROM vaults WHERE kind = 'server'")
            .fetch_one(&server.store.pool())
            .await
            .unwrap()
    };
    let before = vault_id().await;
    server.server.vaults.check_admins().await.unwrap();
    assert_eq!(vault_id().await, before, "adding nobody changes nothing");

    let demote = json!({ "role": "standard" });
    let (status, _) = server
        .call("PUT", &format!("/api/people/{bob_id}"), &ada, demote)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    server.server.vaults.check_admins().await.unwrap();
    let after = vault_id().await;
    assert_ne!(after, before);
    let old_keys: i64 = sqlx::query_scalar("SELECT count(*) FROM vault_keys WHERE vault_id = $1")
        .bind(&before)
        .fetch_one(&server.store.pool())
        .await
        .unwrap();
    assert_eq!(old_keys, 0);
    let vaults: i64 = sqlx::query_scalar("SELECT count(*) FROM vaults WHERE kind = 'server'")
        .fetch_one(&server.store.pool())
        .await
        .unwrap();
    assert_eq!(vaults, 1);
    assert_eq!(
        server
            .server
            .vaults
            .server_secret("DB_PASSWORD")
            .await
            .unwrap()
            .as_deref(),
        Some("hunter2")
    );
    let (_, listed) = server.get("/api/secrets/server", &ada).await;
    assert_eq!(listed.as_array().unwrap().len(), 3);
    assert_eq!(listed[0]["attributes"]["application"], "chrome");

    let again = innos::vault::Vaults::new(server.store.clone(), &server.dir);
    again.use_link(Arc::new(innos_server::node::VaultLink {
        remote: server.remote.clone(),
        cluster: server.cluster.clone(),
    }));
    again.start().await.unwrap();
    assert_eq!(
        again.server_secret("DB_PASSWORD").await.unwrap().as_deref(),
        Some("hunter2")
    );
    server.server.vaults.check_admins().await.unwrap();
    assert_eq!(vault_id().await, after);
}

#[tokio::test]
async fn the_local_socket_knows_who_is_asking() {
    let server = harness().await;
    let ada = server.set_up().await;
    let item = json!({ "name": "GitHub", "value": "ghp_local" });
    let (status, _) = server.call("POST", "/api/secrets/mine", &ada, item).await;
    assert_eq!(status, StatusCode::CREATED);
    let socket = server.dir.join("run/control.sock");
    innos::vault::socket::listen(server.server.core.clone(), &socket).unwrap();
    let cli = |args: &[&str]| {
        let mut all = vec!["--socket".to_owned(), socket.display().to_string()];
        all.extend(args.iter().map(|a| a.to_string()));
        inn::secret::run(all.into_iter())
    };
    let refused = cli(&["list"]).await.unwrap_err();
    assert!(refused.contains("only root"), "{refused}");
    cli(&["--mine", "list"]).await.unwrap();
    cli(&["--mine", "get", "GitHub"]).await.unwrap();
    let missing = cli(&["--mine", "get", "Nope"]).await.unwrap_err();
    assert!(missing.contains("no secret"), "{missing}");
    cli(&["--mine", "rm", "GitHub"]).await.unwrap();
    let (_, listed) = server.get("/api/secrets/mine", &ada).await;
    assert_eq!(listed, json!([]));
}

#[tokio::test]
async fn marks_entry_servers_and_connects_a_tunnel() {
    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    let me = a.cluster.me().await.unwrap().to_string();
    let source = "[services.web]\nimage = \"y\"\nport = 8080\ndomains = [\"App.Example.com\"]\n";
    let (status, reply) = a
        .call("PUT", "/api/deploy", &token, json!({ "source": source }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["traffic"]["domains"][0]["domain"], "app.example.com");
    assert_eq!(reply["traffic"]["domains"][0]["service"], "web");
    assert!(reply["traffic"]["domains"][0]["through"].is_null());
    assert_eq!(reply["traffic"]["entries"][0]["entry"], false);

    let split = "[services.web]\nimage = \"y\"\nport = 8080\ndomains = [\"example.com\"]\ndns = \"${CF}\"\n\
                 [services.api]\nimage = \"y\"\nport = 8080\ndomains = [\"Example.com/api/\"]\n";
    let (status, reply) = a
        .call("PUT", "/api/deploy", &token, json!({ "source": split }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let domains = reply["traffic"]["domains"].as_array().unwrap();
    let shown: Vec<_> = domains
        .iter()
        .map(|d| (d["domain"].as_str().unwrap(), d["service"].as_str().unwrap()))
        .collect();
    assert_eq!(shown, [("example.com", "web"), ("example.com/api", "api")]);
    assert!(domains.iter().all(|d| d["through"] == "dns"), "{reply}");
    let (status, reply) = a
        .call("PUT", "/api/deploy", &token, json!({ "source": source }))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (status, reply) = a
        .call(
            "PUT",
            &format!("/api/cluster/servers/{me}/entry"),
            &token,
            json!({ "entry": true, "only": true }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let entry = &reply["traffic"]["entries"][0];
    assert_eq!(entry["entry"], true);
    assert_eq!(entry["ports"], true);
    assert_eq!(entry["only"], true);
    assert!(
        reply["plan"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["service"] == "web"),
        "nothing else can run it, so it says so: {reply}"
    );
    let (status, _) = a
        .call(
            "PUT",
            "/api/cluster/servers/123/entry",
            &token,
            json!({ "entry": true }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, reply) = a
        .call(
            "PUT",
            "/api/deploy/tunnel",
            &token,
            json!({ "token": "eyJhIjoidGVzdCJ9" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["traffic"]["tunnel"]["by"], "ada");
    assert!(!reply.to_string().contains("eyJhIjoidGVzdCJ9"));
    let (status, _) = a
        .call("PUT", "/api/deploy/tunnel", &token, json!({ "token": " " }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, reply) = a
        .call("DELETE", "/api/deploy/tunnel", &token, json!({}))
        .await;
    assert!(reply["traffic"]["tunnel"].is_null());

    let (status, reply) = a.get("/api/entry/status", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["entry"], true);
    let (status, _) = a
        .call("POST", "/api/deploy/certificates/retry", &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn only_the_sign_in_screen_lists_who_can_sign_in() {
    let server = harness().await;
    let token = server.set_up().await;
    for seat in [None, Some(Seat::User("ada".into()))] {
        let (status, _) = server
            .seat_call("GET", "/api/desktop/people", &token, seat)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, people) = server
        .seat_call("GET", "/api/desktop/people", "", Some(Seat::Greeter))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        people,
        json!([{ "username": "ada", "name": "ada", "look": null }])
    );

    let look =
        json!({ "accent": "moss", "mode": "light", "image": { "path": "/home/ada/me.png" } });
    let (status, _) = server.call("PUT", "/api/look", &token, look).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, people) = server
        .seat_call("GET", "/api/desktop/people", "", Some(Seat::Greeter))
        .await;
    assert_eq!(
        people,
        json!([{ "username": "ada", "name": "ada", "look": { "accent": "moss", "mode": "light" } }])
    );
}

#[tokio::test]
async fn the_desktop_only_trusts_its_own_seat() {
    let server = harness().await;
    let token = server.set_up().await;
    let ada = || Some(Seat::User("ada".into()));
    let bob = || Some(Seat::User("bob".into()));

    for (method, path) in [
        ("POST", "/api/desktop/session"),
        ("DELETE", "/api/desktop/session"),
        ("POST", "/api/desktop/token"),
    ] {
        let (status, _) = server.seat_call(method, path, &token, None).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{method} {path} without a seat"
        );
    }
    let (status, _) = server
        .seat_call("POST", "/api/desktop/session", &token, ada())
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "only the sign-in screen starts desktops"
    );
    let (status, _) = server
        .seat_call("POST", "/api/desktop/token", "", Some(Seat::Greeter))
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the sign-in screen gets no one's token"
    );
    let (status, _) = server
        .seat_call("POST", "/api/desktop/token", "", ada())
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a seat that isn't open gets nothing"
    );

    server.server.seats.open(Seat::User("ada".into())).unwrap();
    let (status, reply) = server
        .seat_call("POST", "/api/desktop/token", "", ada())
        .await;
    assert_eq!(status, StatusCode::OK);
    let minted = reply["token"].as_str().unwrap().to_owned();
    assert_eq!(server.get("/api/system", &minted).await.0, StatusCode::OK);
    let (status, _) = server
        .seat_call("POST", "/api/desktop/token", "", bob())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    assert_eq!(
        server
            .seat_call("GET", "/api/system", &minted, ada())
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        server
            .seat_call("GET", "/api/system", &minted, bob())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .seat_call("GET", "/api/system", &minted, Some(Seat::Greeter))
            .await
            .0,
        StatusCode::OK
    );

    let (_, reply) = server
        .seat_call("POST", "/api/desktop/token", "", ada())
        .await;
    let other = reply["token"].as_str().unwrap().to_owned();
    let (status, _) = server
        .seat_call("DELETE", "/api/desktop/session", &other, bob())
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a seat only ends its own desktop"
    );
    server
        .seat_call("DELETE", "/api/desktop/session", &other, ada())
        .await;
    assert_eq!(
        server.get("/api/system", &other).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        server.get("/api/system", &minted).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, _) = server
        .seat_call("POST", "/api/desktop/token", "", ada())
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "an ended seat can't sign in again"
    );
    assert_eq!(server.get("/api/system", &token).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_locked_desktop_unlocks_only_with_its_own_password() {
    let server = harness().await;
    server.set_up().await;
    let ada = || Some(Seat::User("ada".into()));
    let right = json!({ "password": PASSWORD });
    let wrong = json!({ "password": "not the password" });

    for seat in [None, Some(Seat::Greeter)] {
        let (status, _) = server
            .seat_call_with("POST", "/api/desktop/unlock", seat, right.clone())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "only a person's own desktop unlocks");
    }
    let (status, _) = server
        .seat_call_with("POST", "/api/desktop/unlock", Some(Seat::User("bob".into())), right.clone())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = server
        .seat_call_with("POST", "/api/desktop/unlock", ada(), wrong.clone())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = server
        .seat_call_with("POST", "/api/desktop/unlock", ada(), right.clone())
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    for _ in 0..20 {
        server
            .seat_call_with("POST", "/api/desktop/unlock", ada(), wrong.clone())
            .await;
    }
    let (status, _) = server
        .seat_call_with("POST", "/api/desktop/unlock", ada(), right)
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "guessing is slowed down");
}

#[tokio::test]
async fn only_the_sign_in_screen_makes_the_first_account_without_a_code() {
    let server = harness().await;
    server.go_local().await;
    let body = json!({ "username": "Ada", "password": PASSWORD });
    let (status, _) = server.call("POST", "/api/setup", "", body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = server
        .seat_call_with(
            "POST",
            "/api/setup",
            Some(Seat::User("ada".into())),
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, reply) = server
        .seat_call_with("POST", "/api/setup", Some(Seat::Greeter), body.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        server
            .get("/api/system", reply["token"].as_str().unwrap())
            .await
            .0,
        StatusCode::OK
    );
    let (status, _) = server
        .seat_call_with("POST", "/api/setup", Some(Seat::Greeter), body)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn signs_a_person_in_to_innatical_once_they_approve_elsewhere() {
    use axum::{extract::State, routing::post};
    type Calls = Arc<std::sync::Mutex<Vec<String>>>;

    async fn device(State(calls): State<Calls>, body: String) -> Json<Value> {
        assert!(body.contains("client_id=innos-desktop"));
        assert!(body.contains("device_name=innaticalOS%20on%20"));
        calls.lock().unwrap().push("device".into());
        Json(json!({
            "device_code": "secret-device-code", "user_code": "WXYZ-2345",
            "verification_uri": "https://id.innatical.com/device",
            "verification_uri_complete": "https://id.innatical.com/device?code=WXYZ-2345",
            "expires_in": 600, "interval": 1,
        }))
    }
    async fn token(State(calls): State<Calls>, body: String) -> (StatusCode, Json<Value>) {
        if body.contains("grant_type=refresh_token") {
            calls.lock().unwrap().push("refresh".into());
            if !body.contains("refresh_token=refresh&") {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant" })),
                );
            }
            return (
                StatusCode::OK,
                Json(
                    json!({ "access_token": "renamed", "refresh_token": "refresh2", "token_type": "Bearer" }),
                ),
            );
        }
        assert!(body.contains("device_code=secret-device-code"));
        let mut calls = calls.lock().unwrap();
        calls.push("token".into());
        if calls.iter().filter(|c| *c == "token").count() < 2 {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "authorization_pending" })),
            );
        }
        (
            StatusCode::OK,
            Json(
                json!({ "access_token": "access", "refresh_token": "refresh", "token_type": "Bearer" }),
            ),
        )
    }
    async fn userinfo(headers: axum::http::HeaderMap) -> Json<Value> {
        let email = match headers["authorization"].to_str().unwrap() {
            "Bearer access" => "ada@example.com",
            "Bearer renamed" => "ada@lovelace.example",
            other => panic!("unexpected {other}"),
        };
        Json(json!({ "sub": "u1", "name": email, "email": email }))
    }
    async fn revoke(State(calls): State<Calls>, body: String) -> StatusCode {
        assert!(body.contains("token=refresh"));
        calls.lock().unwrap().push("revoke".into());
        StatusCode::OK
    }

    let calls = Calls::default();
    let fake = Router::new()
        .route("/oauth2/device_authorization", post(device))
        .route("/oauth2/token", post(token))
        .route("/oauth2/userinfo", get(userinfo))
        .route("/oauth2/revoke", post(revoke))
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, fake).await });

    let server = harness_with(&url).await;
    let token = server.set_up().await;
    let (status, _) = server
        .call("POST", "/api/cloud/sign-in", "", json!({}))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, view) = server
        .call("POST", "/api/cloud/sign-in", &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["account"], Value::Null);
    assert_eq!(view["sign_in"]["user_code"], "WXYZ-2345");
    assert_eq!(view["sign_in"]["status"], "pending");
    assert!(!view.to_string().contains("secret-device-code"));

    let signed_in = signed_in_to_innatical(&server, &token).await;
    assert_eq!(signed_in["account"]["email"], "ada@example.com");
    assert_eq!(signed_in["sign_in"], Value::Null);
    assert!(!signed_in.to_string().contains("refresh"));

    let (status, _) = server
        .call("DELETE", "/api/cloud/account", &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, view) = server.get("/api/cloud/account", &token).await;
    assert_eq!(view["account"], Value::Null);
    assert_eq!(calls.lock().unwrap().last().unwrap(), "revoke");

    server
        .call("POST", "/api/cloud/sign-in", &token, json!({}))
        .await;
    signed_in_to_innatical(&server, &token).await;
    let later = innos::now() as i64 + 1;
    server.server.cloud.refresh_due(later).await.unwrap();
    let (_, view) = server.get("/api/cloud/account", &token).await;
    assert_eq!(view["account"]["email"], "ada@lovelace.example");

    server
        .server
        .cloud
        .refresh_due(innos::now() as i64 + 1)
        .await
        .unwrap();
    let (_, view) = server.get("/api/cloud/account", &token).await;
    assert_eq!(view["account"], Value::Null, "innatical ended the sign-in");
}

async fn signed_in_to_innatical(server: &Harness, token: &str) -> Value {
    for _ in 0..40 {
        let (_, view) = server.get("/api/cloud/account", token).await;
        if view["account"] != Value::Null {
            return view;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    panic!("never signed in");
}

#[tokio::test]
async fn store_services_claim_domains_through_the_entry() {
    let a = harness().await;
    let token = a.set_up().await;
    let digest = format!("sha256:{}", "0".repeat(64));
    let install = |domain: &str| {
        json!({ "name": "ghost", "compose": "services: {}\n", "version": "6.81.2",
                "digest": digest, "domain": domain })
    };
    let (status, reply) = a
        .call("POST", "/api/services", &token, install("blog.example.com"))
        .await;
    assert_eq!(
        (status, reply["error"].as_str()),
        (StatusCode::CONFLICT, Some("no_entry"))
    );

    let (_, reply) = a.get("/api/sites/entry", &token).await;
    assert_eq!(reply, json!({ "cluster": false, "entry": false }));
    let (status, reply) = a.call("POST", "/api/sites/entry", &token, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["error"], "clustering_off");

    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    let (status, reply) = a.call("POST", "/api/sites/entry", &token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply, json!({ "cluster": true, "entry": true }));

    let source = "[services.web]\nimage = \"y\"\nport = 8080\ndomains = [\"taken.example.com\"]\n";
    a.call("PUT", "/api/deploy", &token, json!({ "source": source }))
        .await;
    for (domain, status, error) in [
        ("taken.example.com", StatusCode::CONFLICT, "domain_taken"),
        (
            "ghost.adam.innatical.cloud",
            StatusCode::BAD_REQUEST,
            "invalid_domain",
        ),
    ] {
        let (got, reply) = a
            .call("POST", "/api/services", &token, install(domain))
            .await;
        assert_eq!(
            (got, reply["error"].as_str()),
            (status, Some(error)),
            "{domain}"
        );
    }
}

#[tokio::test]
async fn metrics_need_the_scrape_token_or_an_admin() {
    let server = harness().await;
    let ada = server.set_up().await;
    let scrape = |token: String| {
        let server = &server;
        async move {
            let auth = format!("Bearer {token}");
            let headers: Vec<(&str, &str)> = if token.is_empty() {
                Vec::new()
            } else {
                vec![("authorization", auth.as_str())]
            };
            let (status, headers, body) = server.raw("GET", "/metrics", &headers, b"").await;
            (status, headers, String::from_utf8(body).unwrap())
        }
    };
    assert_eq!(scrape(String::new()).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(scrape("innm_guess".into()).await.0, StatusCode::UNAUTHORIZED);

    let (status, first) = server.get("/api/metrics/token", &ada).await;
    assert_eq!(status, StatusCode::OK);
    let first = first["token"].as_str().unwrap().to_owned();
    assert!(first.starts_with("innm_"));
    assert_eq!(server.get("/api/metrics/token", &ada).await.1["token"], first);

    let (status, headers, body) = scrape(first.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/plain; version=0.0.4"));
    assert!(body.contains("# TYPE innos_alerts_active gauge"));
    assert!(body.contains("innos_build_info{server="));
    assert_eq!(scrape(ada.clone()).await.0, StatusCode::OK);

    let (status, rotated) = server.call("POST", "/api/metrics/token", &ada, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let rotated = rotated["token"].as_str().unwrap().to_owned();
    assert_ne!(rotated, first);
    assert_eq!(scrape(first).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(scrape(rotated.clone()).await.0, StatusCode::OK);

    let (status, _) = server.get("/api/metrics/local", &rotated).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn alert_webhooks_get_a_signing_secret_shown_once() {
    let server = harness().await;
    let ada = server.set_up().await;
    let (status, _) = server.call("POST", "/api/alerts/webhook/secret", &ada, json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let url = json!({ "url": "https://hooks.example.com/innos" });
    let (status, set) = server.call("PUT", "/api/alerts/webhook", &ada, url.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let secret = set["secret"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("innw_"));
    let (_, seen) = server.get("/api/alerts/webhook", &ada).await;
    assert_eq!(seen, json!({ "url": "https://hooks.example.com/innos", "signed": true }));

    let (_, again) = server.call("PUT", "/api/alerts/webhook", &ada, url).await;
    assert_eq!(again["secret"], Value::Null);

    let (status, rotated) = server.call("POST", "/api/alerts/webhook/secret", &ada, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let rotated = rotated["secret"].as_str().unwrap().to_owned();
    assert_ne!(rotated, secret);
    let saved = server
        .server
        .vaults
        .server_secret(innos_server::alerts::WEBHOOK_SECRET)
        .await
        .unwrap();
    assert_eq!(saved.as_deref(), Some(rotated.as_str()));

    let (status, _) = server.call("DELETE", "/api/alerts/webhook", &ada, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, seen) = server.get("/api/alerts/webhook", &ada).await;
    assert_eq!(seen, json!({ "url": null, "signed": false }));
    let saved = server
        .server
        .vaults
        .server_secret(innos_server::alerts::WEBHOOK_SECRET)
        .await
        .unwrap();
    assert_eq!(saved, None);
}

async fn terminal_socket(
    server: &Harness,
    path: &str,
) -> tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<tokio::net::TcpStream>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(server.front.clone().serve(listener));
    let cert = port::local_certificate(&server.dir).unwrap().0;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.into()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let socket = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect("localhost".try_into().unwrap(), socket)
        .await
        .unwrap();
    let url = format!("wss://localhost:{port}{path}");
    tokio_tungstenite::client_async(url, tls).await.unwrap().0
}

async fn read_until(
    socket: &mut tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>,
    wanted: &str,
) -> String {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    let mut seen = String::new();
    let found = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(Ok(message)) = socket.next().await {
            match message {
                Message::Binary(data) => seen.push_str(&String::from_utf8_lossy(&data)),
                Message::Text(text) => seen.push_str(&text),
                _ => {}
            }
            if seen.contains(wanted) {
                return;
            }
        }
    })
    .await;
    assert!(found.is_ok(), "never saw {wanted:?} in {seen:?}");
    seen
}

#[tokio::test]
async fn opens_a_terminal_as_the_persons_account_and_keeps_it_across_reconnects() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;

    let server = harness().await;
    let token = server.set_up().await;
    let runuser = server.dir.join("bin/runuser");
    fs::write(&runuser, "#!/bin/sh\necho \"runuser $*\"\nexec /bin/sh\n").unwrap();
    fs::set_permissions(&runuser, fs::Permissions::from_mode(0o755)).unwrap();

    let (status, opened) = server
        .call("POST", "/api/terminals", &token, json!({ "cols": 100, "rows": 30 }))
        .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    assert_eq!(opened["account"], "ada");
    let id = opened["id"].as_str().unwrap().to_owned();
    let (_, listed) = server.get("/api/terminals", &token).await;
    assert_eq!(listed[0]["id"], id.as_str());

    let (_, ticket) = server.call("POST", "/api/terminals/ticket", &token, Value::Null).await;
    let ticket = ticket["ticket"].as_str().unwrap().to_owned();
    let path = format!("/api/terminals/{id}/socket?ticket={ticket}");
    let mut socket = terminal_socket(&server, &path).await;
    read_until(&mut socket, "runuser -l ada").await;
    socket.send(Message::Text(r#"{"cols":120,"rows":40}"#.into())).await.unwrap();
    socket.send(Message::Binary(b"stty size; echo hel''lo\n".to_vec().into())).await.unwrap();
    read_until(&mut socket, "hello").await;
    drop(socket);

    let reused = format!("/api/terminals/{id}/socket?ticket={ticket}");
    let (status, _, _) = server.raw("GET", &reused, &[], b"").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a ticket works once");

    let (_, ticket) = server.call("POST", "/api/terminals/ticket", &token, Value::Null).await;
    let path = format!("/api/terminals/{id}/socket?ticket={}", ticket["ticket"].as_str().unwrap());
    let mut socket = terminal_socket(&server, &path).await;
    let replayed = read_until(&mut socket, "hello").await;
    assert!(replayed.contains("40 120"), "resized before running stty: {replayed:?}");
    socket.send(Message::Binary(b"exit 3\n".to_vec().into())).await.unwrap();
    read_until(&mut socket, r#"{"exit":3}"#).await;

    let (_, listed) = server.get("/api/terminals", &token).await;
    assert_eq!(listed, json!([]));
    let (status, _) = server.call("DELETE", &format!("/api/terminals/{id}"), &token, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn terminals_belong_to_whoever_opened_them() {
    let server = harness().await;
    let token = server.set_up().await;
    let runuser = server.dir.join("bin/runuser");
    fs::write(&runuser, "#!/bin/sh\nexec sleep 30\n").unwrap();
    fs::set_permissions(&runuser, fs::Permissions::from_mode(0o755)).unwrap();
    let (_, opened) = server
        .call("POST", "/api/terminals", &token, json!({ "cols": 80, "rows": 24 }))
        .await;
    let id = opened["id"].as_str().unwrap();
    let (status, _) = server.get("/api/terminals", "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let path = format!("/api/terminals/{id}/socket?ticket=forged");
    let (status, _, _) = server.raw("GET", &path, &[], b"").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = server.call("DELETE", &format!("/api/terminals/{id}"), &token, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, listed) = server.get("/api/terminals", &token).await;
    assert_eq!(listed, json!([]));
}

#[tokio::test]
async fn opens_terminals_on_other_servers_through_the_one_signed_in_to() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;

    let a = harness().await;
    let token = a.set_up().await;
    a.call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    a.call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    let (_, join) = a.get("/api/cluster/token", &token).await;
    let b = harness().await;
    fs::write(b.dir.join("edition"), "pro").unwrap();
    b.cluster
        .join(join["token"].as_str().unwrap())
        .await
        .unwrap();
    let b_id = b.cluster.me().await.unwrap().to_string();
    add_linux_user(&b.dir, "ada", "!");
    let runuser = b.dir.join("bin/runuser");
    fs::write(&runuser, "#!/bin/sh\necho \"on b as $2\"\nexec /bin/sh\n").unwrap();
    fs::set_permissions(&runuser, fs::Permissions::from_mode(0o755)).unwrap();

    let on_b = format!("/api/servers/{b_id}/terminals");
    let mut opened = Value::Null;
    for _ in 0..50 {
        let (status, reply) = a
            .call("POST", &on_b, &token, json!({ "cols": 80, "rows": 24 }))
            .await;
        opened = reply;
        if status == StatusCode::OK {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let id = opened["id"].as_str().unwrap_or_else(|| panic!("{opened}")).to_owned();
    let (_, mine) = a.get("/api/terminals", &token).await;
    assert_eq!(mine, json!([]), "it runs on b, not a");

    let (_, ticket) = a.call("POST", "/api/terminals/ticket", &token, Value::Null).await;
    let path = format!("{on_b}/{id}/socket?ticket={}", ticket["ticket"].as_str().unwrap());
    let mut socket = terminal_socket(&a, &path).await;
    read_until(&mut socket, "on b as ada").await;
    socket.send(Message::Binary(b"echo fr''om-b\n".to_vec().into())).await.unwrap();
    read_until(&mut socket, "from-b").await;
}

#[tokio::test]
async fn only_admins_run_commands_in_services() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;

    let server = harness().await;
    let token = server.set_up().await;
    let member = innos::store::User {
        id: "m".into(),
        username: "grace".into(),
        role: "member".into(),
    };
    for path in ["exec", "forward"] {
        let ticket = server.server.terminals.ticket(member.clone());
        let path = format!("/api/terminals/{path}?ticket={ticket}");
        let (status, _, _) = server.raw("GET", &path, &[], b"").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    for path in [
        "/api/terminals/exec",
        "/api/terminals/exec?ticket=forged",
        "/api/terminals/forward",
        "/api/terminals/forward?ticket=forged",
    ] {
        let (status, _) = server.get(path, &token).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
    let (status, _) = server.get("/api/servers/1/terminals/exec", &token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "relaying needs a ticket too");

    let open = async |first: Value| {
        let (_, ticket) = server
            .call("POST", "/api/terminals/ticket", &token, Value::Null)
            .await;
        let ticket = ticket["ticket"].as_str().unwrap();
        let path = format!("/api/terminals/exec?ticket={ticket}");
        let mut socket = terminal_socket(&server, &path).await;
        socket.send(Message::text(first.to_string())).await.unwrap();
        socket
    };
    let wanted = |container: &str| json!({ "service": "web", "container": container, "command": ["cat"] });
    let mut socket = open(wanted("c1")).await;
    socket.send(Message::binary(b"hello".to_vec())).await.unwrap();
    socket.send(Message::text(r#"{"eof":true}"#)).await.unwrap();
    let seen = read_until(&mut socket, r#"{"exit":3}"#).await;
    assert_eq!(seen, "\u{1}hello\u{2}bye{\"exit\":3}");

    let mut socket = open(wanted("c3")).await;
    read_until(&mut socket, r#"{"error":"copy_not_found"}"#).await;
    let mut socket = open(json!({ "service": "web", "container": "c1", "command": [] })).await;
    read_until(&mut socket, r#"{"error":"invalid_command"}"#).await;
}

#[tokio::test]
async fn locked_vaults_only_hold_sealed_data() {
    use innos_seal::{Keys, b64, context, open_box, password_key, random, seal, seal_box};

    let server = harness().await;
    let ada = server.set_up().await;
    let bob = json!({ "username": "bob", "password": PASSWORD, "role": "standard", "confirm": PASSWORD });
    server.call("POST", "/api/people", &ada, bob).await;
    let (_, reply) = server
        .call("POST", "/api/login", "", json!({ "username": "bob", "password": PASSWORD }))
        .await;
    let bob = reply["token"].as_str().unwrap().to_owned();
    let (_, people) = server.get("/api/vaults/people", &ada).await;
    let id = |name: &str| {
        people.as_array().unwrap().iter().find(|p| p["name"] == name).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (ada_id, bob_id) = (id("ada"), id("bob"));

    let make_keyring = |person: String, token: String| {
        let server = &server;
        async move {
            let keys = Keys::generate().unwrap();
            let ring_key: [u8; 32] = random().unwrap();
            let salt: [u8; 16] = random().unwrap();
            let lock = password_key("hunter2 hunter2", &salt).unwrap();
            let body = json!({
                "public": keys.public,
                "ring": b64::encode(&seal_box(&ring_key, &keys.to_bytes(), &context::ring(&person)).unwrap()),
                "password": {
                    "salt": b64::encode(&salt),
                    "sealed": b64::encode(&seal_box(&lock, &ring_key, &context::password(&person)).unwrap()),
                },
            });
            let (status, reply) = server.call("POST", "/api/keyring", &token, body).await;
            assert_eq!(status, StatusCode::CREATED, "{reply}");
            keys
        }
    };
    let (_, view) = server.get("/api/keyring", &ada).await;
    assert_eq!(view["keyring"], Value::Null);
    let ada_keys = make_keyring(ada_id.clone(), ada.clone()).await;
    let (status, _) = server.call("POST", "/api/keyring", &ada, json!({ "public": ada_keys.public, "ring": "AAAA" })).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (_, view) = server.get("/api/keyring", &ada).await;
    let keyring = &view["keyring"];
    let salt = b64::decode(keyring["password"]["salt"].as_str().unwrap()).unwrap();
    let lock = password_key("hunter2 hunter2", &salt).unwrap();
    let ring_key: [u8; 32] = open_box(
        &lock,
        &b64::decode(keyring["password"]["sealed"].as_str().unwrap()).unwrap(),
        &context::password(&ada_id),
    )
    .unwrap()
    .try_into()
    .unwrap();
    let opened = open_box(
        &ring_key,
        &b64::decode(keyring["ring"].as_str().unwrap()).unwrap(),
        &context::ring(&ada_id),
    )
    .unwrap();
    assert_eq!(Keys::from_bytes(&opened).unwrap().public, ada_keys.public);
    assert!(password_key("wrong", &salt).ok().and_then(|k| open_box(&k, &b64::decode(keyring["password"]["sealed"].as_str().unwrap()).unwrap(), &context::password(&ada_id)).ok()).is_none());

    let (_, vaults) = server.get("/api/locked", &ada).await;
    let personal = vaults[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(vaults[0]["personal"], true);
    assert_eq!(vaults[0]["wrap"], Value::Null);
    let key: [u8; 32] = random().unwrap();
    let wrap = |vault: &str, person: &str, public: &innos_seal::Public, key: &[u8; 32]| {
        b64::encode(&seal(public, key, &context::wrap(vault, person)).unwrap())
    };
    let (status, reply) = server
        .call(
            "POST",
            &format!("/api/locked/{personal}/rotate"),
            &ada,
            json!({ "wraps": { ada_id.clone(): wrap(&personal, &ada_id, &ada_keys.public, &key) } }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    let item = b64::encode(&seal_box(&key, br#"{"title":"Mail"}"#, &context::item(&personal, "i1")).unwrap());
    let (status, _) = server
        .call("PUT", &format!("/api/locked/{personal}/items/i1"), &ada, json!({ "sealed": item }))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, items) = server.get(&format!("/api/locked/{personal}/items"), &ada).await;
    let sealed = b64::decode(items[0]["sealed"].as_str().unwrap()).unwrap();
    assert_eq!(open_box(&key, &sealed, &context::item(&personal, "i1")).unwrap(), br#"{"title":"Mail"}"#);
    let (status, _) = server.get(&format!("/api/locked/{personal}/items"), &bob).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nobody else reads a personal vault");
    let stored: Vec<Vec<u8>> = sqlx::query_scalar("SELECT sealed FROM locked_items")
        .fetch_all(&server.store.pool())
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&stored[0]).contains("Mail"));

    let (status, made) = server.call("POST", "/api/vaults", &bob, json!({ "title": "Family" })).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let (status, _) = server.get("/api/secrets/family", &bob).await;
    assert_eq!(status, StatusCode::CONFLICT, "the server can't read a locked vault");
    let bob_keys = make_keyring(bob_id.clone(), bob.clone()).await;
    let (_, vaults) = server.get("/api/locked", &bob).await;
    let family = vaults
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "family")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let family_key: [u8; 32] = random().unwrap();
    server
        .call(
            "POST",
            &format!("/api/locked/{family}/rotate"),
            &bob,
            json!({ "wraps": { bob_id.clone(): wrap(&family, &bob_id, &bob_keys.public, &family_key) } }),
        )
        .await;
    server
        .call("PUT", "/api/vaults/family", &bob, json!({ "members": [ada_id.clone(), bob_id.clone()] }))
        .await;
    let (_, vaults) = server.get("/api/locked", &bob).await;
    let view = vaults.as_array().unwrap().iter().find(|v| v["id"] == family.as_str()).unwrap().clone();
    assert_eq!(view["missing"], json!([ada_id.clone()]));
    let ada_public: innos_seal::Public = serde_json::from_value(
        view["people"].as_array().unwrap().iter().find(|p| p["person"] == ada_id.as_str()).unwrap()["public"].clone(),
    )
    .unwrap();
    let (status, reply) = server
        .call(
            "POST",
            &format!("/api/locked/{family}/keys"),
            &bob,
            json!({ "wraps": { ada_id.clone(): wrap(&family, &ada_id, &ada_public, &family_key) } }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    let (_, vaults) = server.get("/api/locked", &ada).await;
    let view = vaults.as_array().unwrap().iter().find(|v| v["id"] == family.as_str()).unwrap().clone();
    let sealed = b64::decode(view["wrap"].as_str().unwrap()).unwrap();
    assert_eq!(ada_keys.open(&sealed, &context::wrap(&family, &ada_id)).unwrap(), family_key);

    let (status, _) = server
        .call("POST", &format!("/api/locked/{family}/rotate"), &ada, json!({ "wraps": {} }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing to rotate yet");
    server
        .call("PUT", "/api/vaults/family", &ada, json!({ "members": [ada_id.clone()] }))
        .await;
    let (_, vaults) = server.get("/api/locked", &ada).await;
    let view = vaults.as_array().unwrap().iter().find(|v| v["id"] == family.as_str()).unwrap().clone();
    assert_eq!(view["rotate"], true);
    let (status, _) = server.get(&format!("/api/locked/{family}/items"), &bob).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let new_key: [u8; 32] = random().unwrap();
    let (status, reply) = server
        .call(
            "POST",
            &format!("/api/locked/{family}/rotate"),
            &ada,
            json!({ "wraps": { ada_id.clone(): wrap(&family, &ada_id, &ada_keys.public, &new_key) } }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");

    let (status, _) = server.call("DELETE", "/api/keyring", &ada, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, vaults) = server.get("/api/locked", &ada).await;
    assert!(vaults.as_array().unwrap().iter().all(|v| v["personal"] == false));
    let (status, _) = server.get(&format!("/api/locked/{personal}/items"), &ada).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn service_logs_outlive_the_server_that_wrote_them() {
    let a = harness().await;
    let token = a.set_up().await;
    let (status, _) = a
        .call("PUT", "/api/edition", &token, json!({ "edition": "pro" }))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = a
        .call("POST", "/api/cluster", &token, json!({ "name": "Lab" }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, join) = a.get("/api/cluster/token", &token).await;
    let b = harness().await;
    fs::write(b.dir.join("edition"), "pro").unwrap();
    b.cluster
        .join(join["token"].as_str().unwrap())
        .await
        .unwrap();
    for _ in 0..100 {
        if b.store.has_users().await.unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let b_id = b.cluster.me().await.unwrap().to_string();
    let at = |ago: i64| {
        innos_server::logbook::fixed(
            jiff::Timestamp::now()
                .checked_sub(jiff::SignedDuration::from_secs(ago))
                .unwrap(),
        )
    };
    b.services.logbook.set_source(b_id.clone());
    b.services
        .logbook
        .take("c1", "api", "innos-api-web-1", vec![format!("{} started", at(20)), format!("{} crashed", at(10))])
        .await;
    tokio::spawn(innos_server::logbook::keep_shipping(b.server.clone()));
    let mut shipped = false;
    for _ in 0..100 {
        if !a.services.logbook.have(&b_id).await.is_empty() {
            shipped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(shipped, "b never shipped its logs to a");

    let (status, dev) = a
        .call("POST", "/api/dev/tokens", &token, json!({ "name": "Laptop" }))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let dev = dev["secret"].as_str().unwrap().to_owned();
    let (status, lines) = a.get("/api/deploy/services/api/logs?tail=10", &dev).await;
    assert_eq!(status, StatusCode::OK, "{lines}");
    let lines = lines.as_array().unwrap();
    let texts: Vec<_> = lines.iter().map(|l| l["text"].as_str().unwrap()).collect();
    assert_eq!(texts, ["started", "crashed"]);
    assert_eq!(lines[0]["server"], b_id.as_str());
    assert_ne!(lines[0]["server_name"], b_id.as_str());
    let (_, since) = a
        .get(&format!("/api/deploy/services/api/logs?since={}", at(15)), &token)
        .await;
    assert_eq!(since.as_array().unwrap().len(), 1);
    let (status, _) = a.get("/api/deploy/services/api/logs?since=soon", &token).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    drop(b);
    let (status, lines) = a.get("/api/deploy/services/api/logs", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(lines.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn accounts_link_an_innatical_id_and_keep_a_way_in() {
    let server = harness().await;
    let token = server.set_up().await;
    let (status, reply) = server.get("/api/account/innatical-id", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply, json!({ "linked": false, "cloud": false, "email": null }));
    let (status, reply) = server
        .call("POST", "/api/account/innatical-id", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["error"], "not_linked");
    let (_, reply) = server.call("GET", "/api/innatical-id", "", Value::Null).await;
    assert_eq!(reply["available"], false);

    let ada = server.store.user_named("ada").await.unwrap().unwrap();
    server.store.set_cloud_id(&ada.id, Some("cloud-ada")).await.unwrap();
    let (_, reply) = server.get("/api/account/innatical-id", &token).await;
    assert_eq!(reply, json!({ "linked": true, "cloud": false, "email": null }));
    let found = server.store.user_by_cloud_id("cloud-ada").await.unwrap().unwrap();
    assert_eq!(found.id, ada.id);

    let grace = server
        .store
        .create_linked_user("grace", innos::auth::STANDARD, "cloud-grace")
        .await
        .unwrap()
        .unwrap();
    let (status, reply) = server
        .call("POST", "/api/login", "", json!({ "username": "grace", "password": PASSWORD }))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply["error"], "invalid_credentials");
    let session = server.server.core.auth.session_for(&grace.id, None).await.unwrap();
    let (status, reply) = server
        .call("DELETE", "/api/account/innatical-id", &session, Value::Null)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["error"], "no_password");

    let (status, _) = server
        .call("DELETE", "/api/account/innatical-id", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(server.get("/api/account/innatical-id", &token).await.1["linked"], false);

    let (status, headers, _) = server
        .raw("GET", "/_innos/callback?token=forged", &[], b"")
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/#innatical-id-error=sign_in_failed");
}

fn declared_in(path: &Path, found: &mut std::collections::BTreeSet<String>) {
    if path.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            declared_in(&entry.unwrap().path(), found);
        }
        return;
    }
    let source = fs::read_to_string(path).unwrap_or_default();
    for (start, _) in source.match_indices(".route(") {
        let rest = &source[start + ".route(".len()..];
        let mut depth = 1;
        let end = rest.find(|c| {
            depth += i32::from(c == '(') - i32::from(c == ')');
            depth == 0
        });
        let body = &rest[..end.unwrap()];
        let Some(route) = body.split('"').nth(1).filter(|route| !route.starts_with("{}")) else {
            continue;
        };
        for method in ["get", "post", "put", "delete", "patch", "any"] {
            let used = body.match_indices(&format!("{method}(")).any(|(at, _)| {
                !body[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            });
            if used {
                found.insert(format!("{} {route}", method.to_uppercase()));
            }
        }
    }
}

/// Every route with who may use it, and whether the test may let a request through.
fn routes() -> Vec<(String, String, String, bool)> {
    include_str!("routes.txt")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut parts = line.split(' ').map(str::to_owned);
            let mut next = || parts.next().unwrap_or_else(|| panic!("{line}"));
            let (method, path, access) = (next(), next(), next());
            let tried = !access.ends_with('!');
            (method, path, access.trim_end_matches('!').to_owned(), tried)
        })
        .collect()
}

async fn limited(server: &Harness, admin: &str, name: &str) -> (String, String) {
    let body = json!({ "username": name, "password": PASSWORD, "role": "limited", "confirm": PASSWORD });
    let (status, reply) = server.call("POST", "/api/people", admin, body).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let (_, reply) = server
        .call("POST", "/api/login", "", json!({ "username": name, "password": PASSWORD }))
        .await;
    let token = reply["token"].as_str().unwrap().to_owned();
    let (_, people) = server.get("/api/people", admin).await;
    let person = people["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|person| person["name"] == name)
        .unwrap();
    (person["id"].as_str().unwrap().to_owned(), token)
}

async fn give(server: &Harness, admin: &str, id: &str, roles: Value) {
    let path = format!("/api/people/{id}/roles");
    let (status, reply) = server.call("PUT", &path, admin, json!({ "roles": roles })).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
}

#[test]
fn every_route_says_who_may_use_it() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Default::default();
    declared_in(&root.join("src"), &mut found);
    declared_in(&root.join("../innos-core/src/api"), &mut found);
    declared_in(&root.join("../innos-core/src/search"), &mut found);
    let listed: std::collections::BTreeSet<String> = routes()
        .into_iter()
        .map(|(method, path, ..)| format!("{method} {path}"))
        .collect();
    let missing: Vec<_> = found.difference(&listed).collect();
    let gone: Vec<_> = listed.difference(&found).collect();
    assert!(missing.is_empty(), "add these to tests/routes.txt: {missing:#?}");
    assert!(gone.is_empty(), "remove these from tests/routes.txt: {gone:#?}");
    let known = ["open", "anyone", "person", "admin", "token"];
    for (method, path, access, _) in routes() {
        assert!(
            known.contains(&&*access) || innos::roles::Permission::named(&access).is_some(),
            "{method} {path} needs {access:?}, which isn't a permission"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_needs_its_permission() {
    let server = harness().await;
    let ada = server.set_up().await;
    let (kit, session) = limited(&server, &ada, "kit").await;
    let all: Vec<&str> = innos::roles::Permission::ALL.iter().map(|p| p.name()).collect();
    let role = async |name: String, permissions: Vec<&str>| {
        let path = format!("/api/roles/{name}");
        let body = json!({ "permissions": permissions, "note": "" });
        let (status, reply) = server.call("PUT", &path, &ada, body).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{name}: {reply}");
    };
    let ask = |method: String, path: String| {
        let (server, session) = (&server, &session);
        async move {
            let filled: Vec<String> = path
                .split('/')
                .map(|part| if part.starts_with('{') { "x".into() } else { part.to_owned() })
                .collect();
            let path = format!("/api{}", filled.join("/"));
            let (status, reply) = server
                .call(&method, &path, session, json!({ "source": "", "value": "v" }))
                .await;
            let refused = status == StatusCode::FORBIDDEN && reply["error"] == "forbidden";
            (status, refused)
        }
    };

    for (method, path, access, tried) in routes() {
        let (status, refused) = match &*access {
            "open" => continue,
            "anyone" if !tried => continue,
            _ => ask(method.clone(), path.clone()).await,
        };
        match &*access {
            "anyone" => assert!(!refused, "{method} {path} refused someone with no roles"),
            "token" => assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}"),
            _ => assert!(refused, "{method} {path} let someone with no roles in: {status}"),
        }
    }

    role("everything".into(), all.clone()).await;
    give(&server, &ada, &kit, json!([{ "role": "everything" }])).await;
    for (method, path, access, _) in routes() {
        if access == "admin" || access == "person" {
            let (status, refused) = ask(method.clone(), path.clone()).await;
            assert!(refused, "{method} {path} let a limited account in: {status}");
        }
    }

    for permission in &all {
        let mine: Vec<_> = routes().into_iter().filter(|route| route.2 == *permission).collect();
        assert!(!mine.is_empty(), "nothing needs {permission}");
        if *permission != "see" {
            let others = all.iter().copied().filter(|other| other != permission).collect();
            role(format!("no-{permission}"), others).await;
            give(&server, &ada, &kit, json!([{ "role": format!("no-{permission}") }])).await;
            for (method, path, ..) in &mine {
                let (status, refused) = ask(method.clone(), path.clone()).await;
                assert!(refused, "{method} {path} works without {permission}: {status}");
            }
        }
        role(format!("only-{permission}"), vec![permission]).await;
        give(&server, &ada, &kit, json!([{ "role": format!("only-{permission}") }])).await;
        for (method, path, _, tried) in &mine {
            if *tried {
                let (status, refused) = ask(method.clone(), path.clone()).await;
                let fine = !refused && status != StatusCode::UNAUTHORIZED;
                assert!(fine, "{method} {path} needs more than {permission}: {status}");
            }
        }
    }
}

async fn two_projects() -> (Harness, String) {
    let a = harness().await;
    let ada = a.set_up().await;
    a.call("PUT", "/api/edition", &ada, json!({ "edition": "pro" })).await;
    a.call("POST", "/api/cluster", &ada, json!({ "name": "Lab" })).await;
    let me = a.cluster.me().await.unwrap().to_string();
    let service = |name: &str| {
        format!("[services.{name}]\nbackground = true\nimage = \"{name}\"\non = \"{me}\"\n")
    };
    let root = format!("[projects.shop]\n\n[projects.blog]\n\n{}", service("proxy"));
    let (status, reply) = a.call("PUT", "/api/deploy", &ada, json!({ "source": root })).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    for (project, name) in [("shop", "web"), ("blog", "posts")] {
        let path = format!("/api/dev/projects/{project}");
        let (status, reply) =
            a.call("PUT", &path, &ada, json!({ "source": service(name) })).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }
    (a, ada)
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_in_one_project_stays_in_it() {
    let (a, ada) = two_projects().await;
    let (id, kit) = limited(&a, &ada, "kit").await;
    let (status, _) = a.get("/api/deploy", &kit).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "someone with no roles sees nothing");
    give(&a, &ada, &id, json!([{ "role": "developer", "project": "shop" }])).await;

    let (status, view) = a.get("/api/deploy", &kit).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let names: Vec<_> = view["items"].as_array().unwrap().iter().map(|i| &i["name"]).collect();
    assert_eq!(names, ["shop-web"]);
    assert_eq!(view["items"][0]["project"], "shop");
    for other in ["blog", "posts", "proxy"] {
        assert!(!view.to_string().contains(other), "it shows {other}: {view}");
    }
    let (_, me) = a.get("/api/status", &kit).await;
    assert_eq!(me["reach"]["everywhere"], json!([]));
    assert!(me["reach"]["projects"]["shop"].as_array().unwrap().contains(&json!("deploy")));

    let file = json!({ "source": "" });
    for (method, path, body) in [
        ("GET", "/api/dev/projects/shop", Value::Null),
        ("POST", "/api/dev/projects/shop/plan", file.clone()),
        ("PUT", "/api/deploy/projects/shop/secrets/KEY", json!({ "value": "hush" })),
        ("PUT", "/api/deploy/services/shop-web/secrets/KEY", json!({ "value": "hush" })),
    ] {
        let (status, reply) = a.call(method, path, &kit, body).await;
        assert_eq!(status, StatusCode::OK, "{method} {path}: {reply}");
    }
    for (method, path, body) in [
        ("GET", "/api/dev/projects/blog", Value::Null),
        ("POST", "/api/dev/projects/blog/plan", file.clone()),
        ("PUT", "/api/dev/projects/blog", file.clone()),
        ("DELETE", "/api/dev/projects/blog", Value::Null),
        ("PUT", "/api/deploy/projects/blog/secrets/KEY", json!({ "value": "hush" })),
        ("PUT", "/api/deploy/services/blog-posts/secrets/KEY", json!({ "value": "hush" })),
        ("PUT", "/api/deploy/services/proxy/secrets/KEY", json!({ "value": "hush" })),
        ("POST", "/api/services/blog-posts/restart", Value::Null),
        ("GET", "/api/services/blog-posts/logs", Value::Null),
        ("GET", "/api/deploy/services/proxy/logs", Value::Null),
        ("POST", "/api/deploy/move-now", json!({ "service": "blog-posts" })),
        ("PUT", "/api/deploy", file.clone()),
        ("POST", "/api/deploy/rollback", json!({ "id": 1 })),
        ("POST", "/api/dev/tokens", json!({ "name": "more", "project": "shop" })),
        ("GET", "/api/people", Value::Null),
        ("GET", "/api/audit", Value::Null),
        ("GET", "/api/files", Value::Null),
    ] {
        let (status, reply) = a.call(method, path, &kit, body).await;
        let error = (status, &reply["error"]);
        assert_eq!(error, (StatusCode::FORBIDDEN, &json!("forbidden")), "{method} {path}");
    }

    let (status, _) = a.call("DELETE", &format!("/api/people/{id}"), &ada, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, known) = a.get("/api/roles", &ada).await;
    assert_eq!(known["people"], json!({}), "the next kit would get this one's roles");
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_gives_out_more_than_they_have() {
    let a = harness().await;
    let ada = a.set_up().await;
    let body = json!({ "permissions": ["logs", "people"], "note": "" });
    let (status, reply) = a.call("PUT", "/api/roles/helper", &ada, body.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    let (status, _) = a.call("PUT", "/api/roles/viewer", &ada, body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a built-in role was changed");
    let (kit, session) = limited(&a, &ada, "kit").await;
    give(&a, &ada, &kit, json!([{ "role": "helper" }])).await;

    let person = |name: &str, role: &str| {
        json!({ "username": name, "password": PASSWORD, "role": role, "confirm": PASSWORD })
    };
    for role in ["admin", "standard"] {
        let (status, _) = a.call("POST", "/api/people", &session, person("mal", role)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "made someone {role}");
    }
    let (mal, _) = limited(&a, &session, "mal").await;
    give(&a, &session, &mal, json!([{ "role": "viewer" }])).await;
    let (_, people) = a.get("/api/people", &ada).await;
    let everyone = people["people"].as_array().unwrap();
    let boss = everyone.iter().find(|p| p["role"] == "admin").unwrap()["id"].as_str().unwrap();
    let viewer = json!({ "roles": [{ "role": "viewer" }] });
    for (method, path, body) in [
        ("PUT", format!("/api/people/{mal}/roles"), json!({ "roles": [{ "role": "developer" }] })),
        ("PUT", format!("/api/people/{mal}"), json!({ "role": "admin", "confirm": PASSWORD })),
        ("PUT", format!("/api/people/{boss}"), json!({ "role": "limited" })),
        ("PUT", format!("/api/people/{boss}/roles"), viewer),
        ("DELETE", format!("/api/people/{boss}"), Value::Null),
        ("PUT", "/api/roles/helper".into(), body),
    ] {
        let (status, reply) = a.call(method, &path, &session, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {reply}");
    }

    let (status, reply) = a.call("DELETE", "/api/roles/helper", &ada, Value::Null).await;
    assert_eq!((status, &reply["error"]), (StatusCode::CONFLICT, &json!("role_in_use")));
}

#[tokio::test(flavor = "multi_thread")]
async fn organization_roles_follow_innatical_cloud() {
    const SERVER: &str = "7f1f5d0e-58a4-4d6c-9c67-0d1b7f0f9a11";
    const BACKEND: &str = "11111111-1111-4111-8111-111111111111";
    const KIT: &str = "22222222-2222-4222-8222-222222222222";
    let told = Arc::new(std::sync::Mutex::new(json!({ "organization": {
        "name": "Acme",
        "roles": [{ "id": BACKEND, "name": "Backend", "everyone": false }],
        "people": [{ "id": KIT, "access": "standard", "roles": [BACKEND] }],
    } })));
    let reply = told.clone();
    let service = Router::new().route(
        "/os/servers/{id}/check",
        post(async move || Json(reply.lock().unwrap().clone())),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, service).await });

    let a = harness_with(&url).await;
    let ada = a.set_up().await;
    a.remote.use_accounts(stub_accounts(&a.dir));
    a.store
        .save_link(SERVER, "u1", "ada@example.com", "acme.innatical.cloud")
        .await
        .unwrap();
    fs::write(a.dir.join("device.key"), "A".repeat(43)).unwrap();
    let (id, kit) = limited(&a, &ada, "kit").await;
    a.store.set_cloud_id(&id, Some(KIT)).await.unwrap();
    let may = async || a.get("/api/status", &kit).await.1["reach"]["everywhere"].clone();
    assert_eq!(may().await, json!([]));

    a.remote.check().await.unwrap();
    let (_, known) = a.get("/api/roles", &ada).await;
    let organization = &known["organization"];
    assert_eq!(organization["name"], "Acme");
    assert_eq!(organization["people"]["kit"], json!([BACKEND]));
    let path = format!("/api/roles/organization/{BACKEND}");
    let viewer = json!({ "roles": [{ "role": "viewer" }] });
    let (status, reply) = a.call("PUT", &path, &ada, viewer.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    let (status, _) = a.call("PUT", "/api/roles/organization/x", &ada, viewer.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(may().await, json!(["see", "logs"]));
    let (_, known) = a.get("/api/roles", &ada).await;
    assert_eq!(known["organization"]["roles"][0]["grants"][0]["role"], "viewer");
    assert_eq!(known["people"], json!({}), "it isn't kit's own role");
    let (_, log) = a.get("/api/audit", &ada).await;
    let entry = &log["entries"][0];
    assert_eq!((&entry["result"], &entry["target"]), (&json!("failed"), &json!("x")));
    assert_eq!(log["entries"][1]["target"], "Backend");

    let helper = json!({ "permissions": ["people"], "note": "" });
    a.call("PUT", "/api/roles/helper", &ada, helper).await;
    let (lin, session) = limited(&a, &ada, "lin").await;
    give(&a, &ada, &lin, json!([{ "role": "helper" }])).await;
    let (status, _) = a.call("PUT", &path, &session, viewer).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "gave out more than they have");
    let (status, _) = a.call("PUT", &path, &session, json!({ "roles": [] })).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "took away more than they have");
    let own = format!("/api/people/{id}");
    let (status, _) = a.call("DELETE", &own, &session, Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "kit can do more through the organization");

    told.lock().unwrap()["organization"]["people"] = json!([]);
    a.remote.check().await.unwrap();
    assert_eq!(may().await, json!([]), "kit left the organization");

    *told.lock().unwrap() = json!({});
    a.remote.check().await.unwrap();
    let (_, known) = a.get("/api/roles", &ada).await;
    assert_eq!(known["organization"]["name"], "Acme", "an older Cloud says nothing about it");
    *told.lock().unwrap() = json!({ "organization": null });
    a.remote.check().await.unwrap();
    let (_, known) = a.get("/api/roles", &ada).await;
    assert_eq!(known["organization"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn tokens_only_do_what_their_roles_allow() {
    let (a, ada) = two_projects().await;
    let all: Vec<&str> = innos::roles::Permission::ALL.iter().map(|p| p.name()).collect();
    let body = json!({ "permissions": all, "note": "" });
    a.call("PUT", "/api/roles/everything", &ada, body).await;
    let made = async |roles: Value| {
        let body = json!({ "name": "ci", "roles": roles });
        let (status, made) = a.call("POST", "/api/dev/tokens", &ada, body).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert_eq!(made["token"]["roles"].as_array().unwrap().len(), 1);
        made["secret"].as_str().unwrap().to_owned()
    };

    let viewer = made(json!([{ "role": "viewer", "project": "shop" }])).await;
    let (status, view) = a.get("/api/dev/deploy", &viewer).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(!view.to_string().contains("posts"), "{view}");
    let (status, _) = a
        .call("PUT", "/api/dev/projects/shop", &viewer, json!({ "source": "" }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let everything = made(json!([{ "role": "everything" }])).await;
    let (status, _) = a.get("/api/audit", &everything).await;
    assert_eq!(status, StatusCode::OK);
    for path in ["/api/people", "/api/roles", "/api/cluster/token"] {
        let (status, _) = a.get(path, &everything).await;
        let refused = [StatusCode::FORBIDDEN, StatusCode::UNAUTHORIZED];
        assert!(refused.contains(&status), "a token read {path}: {status}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_public_api_stays_in_a_tokens_project() {
    let (a, ada) = two_projects().await;
    let me = a.cluster.me().await.unwrap().to_string();
    let source = format!(
        "[services.web]\nbackground = true\nimage = \"web\"\non = \"{me}\"\n\n[jobs.send]\nfrom = \"web\"\ncommand = [\"send\"]\non_demand = true\nparallel = 2\n"
    );
    let (status, _) = a.call("PUT", "/api/v1/projects/shop", "", json!({ "source": source })).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, made) = a.call("PUT", "/api/v1/projects/shop", &ada, json!({ "source": source })).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!((&made["project"], &made["status"]), (&json!("shop"), &json!("deploying")));

    let body = json!({ "name": "ci", "roles": [{ "role": "operator", "project": "shop" }] });
    let (_, token) = a.call("POST", "/api/dev/tokens", &ada, body).await;
    let token = token["secret"].as_str().unwrap();
    let (_, me) = a.get("/api/v1", token).await;
    assert_eq!(me["everywhere"], json!([]));
    assert!(me["projects"]["shop"].as_array().unwrap().contains(&json!("operate")), "{me}");
    for (path, key, mine) in [
        ("/api/v1/services", "name", json!(["shop-web"])),
        ("/api/v1/jobs", "name", json!(["shop-send"])),
    ] {
        let (status, found) = a.get(path, token).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        let found: Vec<_> = found.as_array().unwrap().iter().map(|one| &one[key]).collect();
        assert_eq!(json!(found), mine, "{path}");
    }
    let (_, deploys) = a.get("/api/v1/deploys", token).await;
    assert!(deploys.as_array().unwrap().iter().all(|one| one["project"] == "shop"), "{deploys}");
    let (_, page) = a.get("/api/v1/events?after=0", token).await;
    let events = page["events"].as_array().unwrap();
    assert!(events.iter().any(|event| event["type"] == "deploy.started"), "{page}");
    assert!(events.iter().all(|event| event["project"] == "shop"), "{page}");
    for (method, path) in [
        ("GET", "/api/v1/servers"),
        ("GET", "/api/v1/services/blog-posts"),
        ("GET", "/api/v1/services/proxy/logs"),
        ("POST", "/api/v1/services/blog-posts/restart"),
        ("GET", "/api/v1/jobs/blog-send/runs"),
        ("PUT", "/api/v1/projects/blog"),
    ] {
        let (status, reply) = a.call(method, path, token, json!({ "source": "" })).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {reply}");
    }
    let (_, all) = a.get("/api/v1/services", &ada).await;
    assert_eq!(all.as_array().unwrap().len(), 3, "{all}");
    let (status, reply) = a.get("/api/v1/jobs/ghost/runs", &ada).await;
    assert_eq!((status, &reply["error"]), (StatusCode::NOT_FOUND, &json!("job_not_found")));
}

#[tokio::test(flavor = "multi_thread")]
async fn code_puts_runs_of_a_job_in_line() {
    let a = harness().await;
    let ada = a.set_up().await;
    a.call("PUT", "/api/edition", &ada, json!({ "edition": "pro" })).await;
    a.call("POST", "/api/cluster", &ada, json!({ "name": "Lab" })).await;
    let source = "[jobs.send]\nimage = \"acme/send\"\non_demand = true\n";
    let (status, reply) = a.call("PUT", "/api/deploy", &ada, json!({ "source": source })).await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let path = "/api/v1/jobs/send/runs";
    let body = json!({ "args": ["42"], "env": { "MODE": "quiet" }, "key": "order-42" });
    let (status, first) = a.call("POST", path, &ada, body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let run = &first["runs"][0];
    assert_eq!((&run["status"], &run["args"]), (&json!("waiting"), &json!(["42"])));
    assert!(!first.to_string().contains("quiet"), "it shows the run's env: {first}");
    let (status, again) = a.call("POST", path, &ada, body).await;
    assert_eq!((status, &again["runs"][0]["id"]), (StatusCode::OK, &run["id"]));

    let (status, many) = a.call("POST", path, &ada, json!({ "count": 3 })).await;
    assert_eq!(status, StatusCode::CREATED, "{many}");
    let numbers: Vec<_> = many["runs"].as_array().unwrap().iter().map(|r| (&r["number"], &r["count"])).collect();
    assert_eq!(numbers, [(&json!(1), &json!(3)), (&json!(2), &json!(3)), (&json!(3), &json!(3))]);
    let (status, reply) = a.call("POST", path, &ada, json!({ "count": 101 })).await;
    assert_eq!((status, &reply["error"]), (StatusCode::BAD_REQUEST, &json!("invalid_run")));
    let (_, jobs) = a.get("/api/v1/jobs", &ada).await;
    assert_eq!((&jobs[0]["waiting"], &jobs[0]["running"]), (&json!(4), &json!(0)));

    let one = format!("{path}/{}", run["id"].as_str().unwrap());
    let (status, stopped) = a.call("DELETE", &one, &ada, Value::Null).await;
    assert_eq!((status, &stopped["status"]), (StatusCode::OK, &json!("stopped")), "{stopped}");
    let (_, runs) = a.get(path, &ada).await;
    assert_eq!(runs.as_array().unwrap().len(), 4);
    let (_, log) = a.get("/api/audit", &ada).await;
    let has = |action: &str| {
        let mut entries = log["entries"].as_array().unwrap().iter();
        entries.any(|entry| entry["action"] == action && entry["target"] == "send")
    };
    assert!(has("Ran a job") && has("Stopped a job's run"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_can_refuse_a_deploy() {
    let asked = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let seen = asked.clone();
    let guard = Router::new().route(
        "/check",
        post(async move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
            assert_eq!(headers["authorization"], "Bearer hush");
            let bad = body["file"].as_str().unwrap().contains("worse");
            seen.lock().unwrap().push(body);
            Json(match bad {
                true => json!({ "allow": false, "reason": "worse hasn't been scanned." }),
                false => json!({ "allow": true }),
            })
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/check", listener.local_addr().unwrap());
    let serving = tokio::spawn(async move { axum::serve(listener, guard).await });

    let a = harness().await;
    let ada = a.set_up().await;
    a.call("PUT", "/api/edition", &ada, json!({ "edition": "pro" })).await;
    a.call("POST", "/api/cluster", &ada, json!({ "name": "Lab" })).await;
    let me = a.cluster.me().await.unwrap().to_string();
    let secret = json!({ "name": "GUARD", "value": "hush" });
    let (status, reply) = a.call("POST", "/api/secrets/server", &ada, secret).await;
    assert!(status.is_success(), "{reply}");
    let guard = format!("[checks.scan]\nurl = \"{url}\"\ntoken = \"${{GUARD}}\"\ntimeout = \"2s\"\n");
    let web = |image: &str| format!("[services.web]\nbackground = true\nimage = \"{image}\"\non = \"{me}\"\n");
    let deploy = async |source: String, skip: bool| {
        a.call("PUT", "/api/deploy", &ada, json!({ "source": source, "skip_checks": skip })).await
    };

    let (status, reply) = deploy(format!("{guard}{}", web("good")), false).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(asked.lock().unwrap().is_empty(), "a new check was asked about its own deploy");
    let (status, reply) = deploy(web("worse"), false).await;
    assert_eq!((status, &reply["error"]), (StatusCode::CONFLICT, &json!("check_refused")), "{reply}");
    assert_eq!(reply["detail"], "scan refused this deploy. worse hasn't been scanned.");
    let sent = asked.lock().unwrap()[0].clone();
    assert_eq!((&sent["deploy"]["by"], &sent["services"]), (&json!("ada"), &json!(["web"])), "{sent}");
    let (_, now) = a.get("/api/deploy", &ada).await;
    assert!(!now["file"].as_str().unwrap().contains("worse"), "a refused file was kept");

    let (status, _) = deploy(format!("{guard}{}", web("better")), false).await;
    assert_eq!(status, StatusCode::OK);
    let (status, reply) = deploy(format!("{guard}{}", web("worse")), true).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    serving.abort();
    let _ = serving.await;
    let (status, reply) = deploy(format!("{guard}{}", web("fine")), false).await;
    assert_eq!(status, StatusCode::CONFLICT, "nobody approved it: {reply}");

    let body = json!({ "name": "ci", "roles": [{ "role": "developer", "project": "shop" }] });
    let (_, token) = a.call("POST", "/api/dev/tokens", &ada, body).await;
    let body = json!({ "source": "", "skip_checks": true });
    let (status, reply) = a
        .call("PUT", "/api/v1/projects/shop", token["secret"].as_str().unwrap(), body)
        .await;
    assert_eq!((status, &reply["error"]), (StatusCode::FORBIDDEN, &json!("checks_need_admin")));
}

async fn fake_bucket() -> String {
    use axum::{body::Bytes, extract::Query, http::{Method, Uri}, response::IntoResponse};
    type Objects = std::sync::Mutex<std::collections::BTreeMap<String, Bytes>>;
    let objects = Arc::new(Objects::default());
    let serve = async move |method: Method, uri: Uri, Query(query): Query<std::collections::HashMap<String, String>>, body: Bytes| {
        let path = uri.path().trim_start_matches("/bucket/").to_owned();
        let mut objects = objects.lock().unwrap();
        match method {
            Method::GET if query.contains_key("list-type") => {
                let prefix = query.get("prefix").cloned().unwrap_or_default();
                let found = objects.iter().filter(|(key, _)| key.starts_with(&prefix));
                let items: String = found
                    .map(|(key, data)| {
                        let size = data.len();
                        format!("<Contents><Key>{key}</Key><LastModified>2026-12-12T10:00:00Z</LastModified><Size>{size}</Size></Contents>")
                    })
                    .collect();
                format!("<ListBucketResult><IsTruncated>false</IsTruncated>{items}</ListBucketResult>").into_response()
            }
            Method::PUT => {
                objects.insert(path, body);
                StatusCode::OK.into_response()
            }
            Method::DELETE => {
                objects.remove(&path);
                StatusCode::NO_CONTENT.into_response()
            }
            _ => match objects.get(&path) {
                Some(found) => found.clone().into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            },
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, Router::new().fallback(serve)).await });
    url
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_cluster_comes_back_from_its_bucket() {
    use innos_server::offsite::{self, whole};
    let bucket = fake_bucket().await;
    let connect = |key: Value| {
        json!({
            "endpoint": bucket, "region": "auto", "bucket": "bucket", "path_style": true,
            "access_key": "access", "secret_key": "secret", "recovery_key": key,
        })
    };
    let a = harness().await;
    let ada = a.set_up().await;
    a.call("PUT", "/api/edition", &ada, json!({ "edition": "pro" })).await;
    a.call("POST", "/api/cluster", &ada, json!({ "name": "Lab" })).await;
    let source = "[jobs.send]\nimage = \"acme/send\"\non_demand = true\n\n[projects.shop]\n";
    let (status, reply) = a.call("PUT", "/api/deploy", &ada, json!({ "source": source })).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (id, _) = limited(&a, &ada, "kit").await;
    give(&a, &ada, &id, json!([{ "role": "developer", "project": "shop" }])).await;
    let secret = json!({ "name": "GUARD", "value": "hush" });
    a.call("POST", "/api/secrets/server", &ada, secret).await;
    let (status, made) = a.call("PUT", "/api/backups/offsite", &ada, connect(Value::Null)).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let remote = offsite::remote(&a.server).await.unwrap().unwrap();
    let mut last = whole::Last::default();
    whole::save(&a.server, &remote, &mut last).await.unwrap();
    let kept = remote.bucket.list("cluster/").await.unwrap();
    whole::save(&a.server, &remote, &mut last).await.unwrap();
    let now = remote.bucket.list("cluster/").await.unwrap();
    assert_eq!((kept.len(), now.len()), (1, 1), "nothing changed, so there's one copy");

    tokio::time::sleep(Duration::from_millis(1100)).await;
    let empty = harness().await;
    let lin = empty.set_up().await;
    empty.call("PUT", "/api/edition", &lin, json!({ "edition": "pro" })).await;
    empty.call("POST", "/api/cluster", &lin, json!({ "name": "Empty" })).await;
    empty.call("PUT", "/api/backups/offsite", &lin, connect(made["recovery_key"].clone())).await;
    let theirs = offsite::remote(&empty.server).await.unwrap().unwrap();
    whole::save(&empty.server, &theirs, &mut whole::Last::default()).await.unwrap();
    assert_eq!(remote.bucket.list("cluster/").await.unwrap().len(), 2);

    let b = harness().await;
    let ada = b.set_up().await;
    let (status, reply) = b.call("PUT", "/api/backups/offsite", &ada, connect(made["recovery_key"].clone())).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, found) = b.get("/api/backups/offsite/clusters", &ada).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["clusters"][1]["name"], "Empty", "{found}");
    let copy = &found["clusters"][0];
    assert_eq!((&copy["name"], &copy["people"], &copy["mine"]), (&json!("Lab"), &json!(2), &json!(false)), "{copy}");
    let path = "/api/backups/offsite/restore-cluster";
    let (status, reply) = b.call("POST", path, &ada, json!({ "id": "abc/1" })).await;
    assert_eq!((status, &reply["error"]), (StatusCode::NOT_FOUND, &json!("no_copy")));
    let (status, reply) = b.call("POST", path, &ada, json!({ "id": copy["id"] })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
    let mut recovery = Value::Null;
    for _ in 0..300 {
        let (status, view) = b.get("/api/backups/offsite", &ada).await;
        if status == StatusCode::OK {
            recovery = view["status"]["recovery"].clone();
        }
        if matches!(recovery["step"].as_str(), Some("done" | "stopped")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(recovery["step"], "done", "{recovery}");

    let (_, cluster) = b.get("/api/cluster", &ada).await;
    assert_eq!(cluster["cluster"]["name"], "Lab", "{cluster}");
    let (_, deploy) = b.get("/api/deploy", &ada).await;
    assert_eq!(deploy["file"], source, "{deploy}");
    assert_eq!(b.server.vaults.server_secret("GUARD").await.unwrap().as_deref(), Some("hush"));
    let (_, people) = b.get("/api/people", &ada).await;
    assert_eq!(people["people"].as_array().unwrap().len(), 2, "{people}");
    let kit = json!({ "username": "kit", "password": PASSWORD });
    let (status, kit) = b.call("POST", "/api/login", "", kit).await;
    assert_eq!(status, StatusCode::OK, "{kit}");
    let (status, seen) = b.get("/api/deploy", kit["token"].as_str().unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    let (_, found) = b.get("/api/backups/offsite/clusters", &ada).await;
    assert_eq!(found["clusters"][0]["mine"], true, "it isn't the same cluster: {found}");
    let (status, reply) = b.call("POST", path, &ada, json!({ "id": copy["id"] })).await;
    assert_eq!((status, &reply["error"]), (StatusCode::CONFLICT, &json!("already_deployed")));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_audit_log_says_who_did_what() {
    let (a, ada) = two_projects().await;
    let (id, kit) = limited(&a, &ada, "kit").await;
    give(&a, &ada, &id, json!([{ "role": "developer", "project": "shop" }])).await;
    let secret = "a value nobody should keep";
    let body = json!({ "value": secret });
    a.call("PUT", "/api/deploy/services/shop-web/secrets/KEY", &kit, body.clone()).await;
    a.call("PUT", "/api/deploy/services/blog-posts/secrets/KEY", &kit, body).await;
    a.call("POST", "/api/login", "", json!({ "username": "kit", "password": "not this one" }))
        .await;

    let (status, log) = a.get("/api/audit?who=kit", &ada).await;
    assert_eq!(status, StatusCode::OK, "{log}");
    let entries = log["entries"].as_array().unwrap();
    let has = |action: &str, target: &str, result: &str| {
        entries.iter().any(|entry| {
            entry["who"] == "kit"
                && entry["action"] == action
                && entry["target"] == target
                && entry["result"] == result
        })
    };
    assert!(has("Set a secret", "KEY for shop-web", "done"), "{log}");
    assert!(has("Set a secret", "KEY for blog-posts", "refused"), "{log}");
    assert!(has("Signed in", "", "done"), "{log}");
    assert!(has("Signed in", "", "refused"), "{log}");
    assert!(entries.iter().all(|entry| entry["address"] == "192.168.1.20"), "{log}");
    let (_, log) = a.get("/api/audit", &ada).await;
    assert!(!log.to_string().contains(secret), "a secret's value was kept");
    assert!(!log.to_string().contains(PASSWORD), "a password was kept");
}
