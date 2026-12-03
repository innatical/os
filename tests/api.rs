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
    routing::get,
};
use http_body_util::BodyExt;
use innos::{
    api::{self, Server},
    apps::Apps,
    auth::{self, Auth},
    docker::Docker,
    error::AppError,
    front::{self, Front},
    native::Native,
    ratelimit::Limiter,
    remote::Remote,
    store::{AppAccess, Mode, Store},
};
use serde_json::{Value, json};

const PASSWORD: &str = "a long enough password";

struct Harness {
    apps: Arc<Apps>,
    native: Arc<Native>,
    front: Front,
    remote: Arc<Remote>,
    dir: PathBuf,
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
case "$*" in
  "volume ls "*) printf 'innos-web_data\tdata\n'; exit 0;;
  *"du -sk /data"*) echo '8 /data'; exit 0;;
  *"tar -czf"*) printf 'snapshot'; exit 0;;
  *"tar -xzf"*) cat > {restored}; exit 0;;
esac
case "$*" in *" pull "*) if grep -q missing-image "$7"; then echo 'image not found' >&2; exit 1; fi;; esac
case "$*" in *"config --format json --no-env-resolution")
  if grep -q privileged "$7"; then
    echo '{{"name":"'"$3"'","services":{{"web":{{"privileged":true}}}}}}'
  else
    echo '{{"name":"'"$3"'","services":{{"web":{{}}}}}}'
  fi;;
esac
case "$*" in *"config --format json")
  if grep -q hostnet "$7"; then
    echo '{{"services":{{"a":{{"network_mode":"host"}}}}}}'
  else
    echo '{{"services":{{"web":{{"ports":[{{"target":80,"published":"8080","protocol":"tcp"}}]}},"db":{{}}}}}}'
  fi;;
esac
"#,
        dir.join("calls").display(),
        restored = dir.join("restored").display()
    );
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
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
    }]);
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let fake = Router::new().route("/containers/json", get(async move || Json(containers)));
    tokio::spawn(async move { axum::serve(listener, fake).await });

    let store = Store::open(&dir.join("innos.db")).await.unwrap();
    let front_store = store.clone();
    let remote = Remote::new(api_url, store.clone(), &dir).unwrap();
    let docker = Arc::new(Docker { socket });
    let apps = Arc::new(
        Apps::new(
            dir.join("apps"),
            docker.clone(),
            store.clone(),
            stub_docker(&dir),
        )
        .settle_after(Duration::ZERO, Duration::from_millis(300)),
    );
    let native = Arc::new(Native::new(dir.join("native"), dir.join("native-data")).unwrap());
    let server = Arc::new(Server {
        auth: Auth::new(store.clone(), &dir).await.unwrap(),
        remote: remote.clone(),
        apps: apps.clone(),
        docker,
        limiter: Limiter::default(),
        native: native.clone(),
        data_dir: dir.clone(),
    });
    let front = Front {
        store: front_store,
        setup: api::setup_router(server.clone()),
        dashboard: api::router(server),
        tls: front::local_tls(&dir).unwrap(),
    };
    Harness {
        apps,
        native,
        front,
        remote,
        dir,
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

    fn calls(&self) -> String {
        fs::read_to_string(self.dir.join("calls")).unwrap_or_default()
    }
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
        ("GET", "/api/apps"),
        ("POST", "/api/apps"),
        ("DELETE", "/api/apps/web"),
        ("POST", "/api/apps/web/start"),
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
async fn installs_runs_and_removes_apps() {
    let server = harness().await;
    let token = server.set_up().await;
    let install = |name: &str, compose: &str| json!({ "name": name, "compose": compose });

    for bad in ["../x", "Web", "", "-a"] {
        let (status, _) = server
            .call("POST", "/api/apps", &token, install(bad, "services: {}"))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, reply) = server
        .call("POST", "/api/apps", &token, install("bad", "broken"))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(reply["detail"], "bad compose file");
    assert!(!server.dir.join("apps/bad").exists());

    let (status, _) = server
        .call("POST", "/api/apps", &token, install("web", "services: {}"))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, reply) = server
        .call("POST", "/api/apps", &token, install("web", "x"))
        .await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::CONFLICT, &json!("app_exists"))
    );

    let (_, apps) = server.get("/api/apps", &token).await;
    assert_eq!(apps[0]["name"], "web");
    assert_eq!(apps[0]["status"], "running");
    assert_eq!(apps[0]["containers"][0]["ports"][0]["public"], 8080);
    assert!(apps[0]["containers"][0].get("labels").is_none());

    for action in ["start", "stop", "restart"] {
        let path = format!("/api/apps/web/{action}");
        let (status, _) = server.call("POST", &path, &token, Value::Null).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let (status, _) = server
        .call("POST", "/api/apps/web/exec", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = server
        .call("POST", "/api/apps/nope/start", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let body = json!({ "delete_volumes": false });
    let (status, _) = server
        .call("DELETE", "/api/apps/web", &token, body.clone())
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!server.dir.join("apps/web").exists());
    let (status, _) = server.call("DELETE", "/api/apps/web", &token, body).await;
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
struct Innatical(Arc<std::sync::Mutex<(Vec<String>, &'static str, bool)>>);

async fn fake_innatical(state: Innatical) -> String {
    use axum::{extract::Path as Segment, extract::State, routing::post};
    const ID: &str = "7f1f5d0e-58a4-4d6c-9c67-0d1b7f0f9a11";
    type Handler = State<Innatical>;

    async fn start(State(s): Handler, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        s.0.lock().unwrap().0.push("start".into());
        assert_eq!(body["public_key"].as_str().unwrap().len(), 43);
        assert_eq!(body["signature"].as_str().unwrap().len(), 86);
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

    let app = Router::new()
        .route("/os/pairings", post(start))
        .route("/os/{kind}/{id}/{action}", post(act))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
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

#[tokio::test]
async fn forgets_a_link_removed_elsewhere_but_not_when_offline() {
    let dir = PathBuf::from("/tmp").join(format!("innos-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&dir).unwrap();
    let innatical = Innatical::default();
    innatical.0.lock().unwrap().1 = "approved";
    let url = fake_innatical(innatical.clone()).await;
    let store = Store::open(&dir.join("innos.db")).await.unwrap();
    let id = "7f1f5d0e-58a4-4d6c-9c67-0d1b7f0f9a11";
    store
        .save_link(id, "u1", "ada@example.com", "adam.innatical.cloud")
        .await
        .unwrap();
    fs::write(dir.join("device.key"), "A".repeat(43)).unwrap();

    let offline = Remote::new("http://127.0.0.1:9", store.clone(), &dir).unwrap();
    assert!(offline.check().await.is_err());
    assert!(store.link().await.unwrap().is_some());

    let remote = Remote::new(&url, store.clone(), &dir).unwrap();
    remote.check().await.unwrap();
    assert!(store.link().await.unwrap().is_some());
    innatical.0.lock().unwrap().2 = true;
    remote.check().await.unwrap();
    assert!(store.link().await.unwrap().is_none());
    assert!(!dir.join("device.key").exists());
    fs::remove_dir_all(dir).unwrap();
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
async fn cloud_closes_app_ports_and_going_local_opens_them() {
    let server = harness().await;
    let token = server.set_up().await;
    let closed = server.dir.join("apps/web/innos.closed.yaml");
    let body = json!({ "name": "web", "compose": "services: {}" });
    let (status, _) = server.call("POST", "/api/apps", &token, body).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(!closed.exists());

    let store = &server.front.store;
    store.set_mode(Mode::Cloud).await.unwrap();
    server.apps.reconcile().await.unwrap();
    let text = fs::read_to_string(&closed).unwrap();
    assert!(text.contains("\"web\":\n    ports: !override ["));
    assert!(text.contains("\"host_ip\":\"127.0.0.1\"") && text.contains("\"8080\""));
    assert!(!text.contains("db"));
    let calls = server.calls();
    let last = calls.lines().last().unwrap();
    assert!(last.contains("innos.closed.yaml up --detach"));
    server.apps.reconcile().await.unwrap();
    assert_eq!(server.calls(), calls);

    let job = server.apps.begin("host", "install").unwrap();
    let host = server
        .apps
        .install(job, "host", "hostnet", false, None)
        .await;
    assert!(host.is_err() && !server.dir.join("apps/host").exists());

    let job = server.apps.begin("host", "install").unwrap();
    server
        .apps
        .install(job, "host", "hostnet", true, None)
        .await
        .unwrap();
    let access = |name: &str, local| AppAccess {
        name: name.into(),
        port: None,
        public: false,
        local,
    };
    let stuck = server.apps.set_access(access("host", false)).await;
    assert!(matches!(stuck, Err(AppError::Api(_, "host_network"))));
    assert!(
        store
            .app_access()
            .await
            .unwrap()
            .iter()
            .any(|a| a.name == "host" && a.local)
    );

    server.apps.set_access(access("web", true)).await.unwrap();
    assert!(!closed.exists());
    assert!(
        !server
            .calls()
            .lines()
            .last()
            .unwrap()
            .contains("innos.closed.yaml")
    );
    server.apps.reconcile().await.unwrap();
    assert!(!closed.exists());
    server.apps.set_access(access("web", false)).await.unwrap();
    assert!(closed.exists());

    store.set_mode(Mode::Local).await.unwrap();
    server.apps.reconcile().await.unwrap();
    assert!(!closed.exists());
    let calls = server.calls();
    assert!(!calls.lines().last().unwrap().contains("innos.closed.yaml"));
}

#[tokio::test]
async fn lists_the_store_from_innatical() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let catalog = json!({ "apps": [{ "id": "memos", "compose": "services: {}" }] });
    let fake = Router::new().route("/store/apps", get(async move || Json(catalog)));
    tokio::spawn(async move { axum::serve(listener, fake).await });

    let server = harness_with(&url).await;
    let token = server.set_up().await;
    let (status, _) = server.get("/api/store", "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = server.get("/api/store", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["apps"][0]["id"], "memos");

    let offline = harness_with("http://127.0.0.1:9").await;
    let token = offline.set_up().await;
    let (status, body) = offline.get("/api/store", &token).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "innatical_unreachable");
}

#[tokio::test]
async fn store_apps_cannot_reach_the_server_but_owners_can() {
    let server = harness().await;
    let token = server.set_up().await;
    let compose = "services:\n  web:\n    image: x:{{version}}\n    privileged: true\n";
    let body = json!({ "name": "web", "compose": compose, "version": "1.0", "digest": DIGEST });
    let (status, reply) = server.call("POST", "/api/apps", &token, body).await;
    assert_ne!(status, StatusCode::CREATED);
    assert!(reply.to_string().contains("run privileged"), "{reply}");
    assert!(!server.dir.join("apps/web").exists());
    let (_, apps) = server.get("/api/apps", &token).await;
    assert_eq!(apps.as_array().map(Vec::len), Some(0));

    let body = json!({ "name": "web", "compose": compose });
    let (status, _) = server.call("POST", "/api/apps", &token, body).await;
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
    let compose = || fs::read_to_string(server.dir.join("apps/web/compose.yaml")).unwrap();
    let unpinned = json!({ "name": "web", "compose": template("memos"), "version": "1.0" });
    let (status, reply) = server.call("POST", "/api/apps", &token, unpinned).await;
    assert_eq!(
        (status, reply["error"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_digest"))
    );
    let wrong = json!({ "name": "web", "compose": template("memos"), "version": "1.0", "digest": "sha256:AB" });
    let (status, _) = server.call("POST", "/api/apps", &token, wrong).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body = json!({ "name": "web", "compose": template("memos"), "version": "1.0", "digest": DIGEST, "timezone": "Europe/London" });
    let (status, _) = server.call("POST", "/api/apps", &token, body).await;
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
    let (_, apps) = server.get("/api/apps", &token).await;
    assert_eq!(apps[0]["version"], "1.0");

    let update = |image: &str, version: &str| json!({ "compose": template(image), "version": version, "digest": DIGEST, "timezone": "UTC" });
    let (status, _) = server
        .call(
            "PUT",
            "/api/apps/web/version",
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
            "/api/apps/web/version",
            &token,
            update("missing-image", "3.0"),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(reply["detail"], "image not found");
    assert_eq!(compose(), second);
    assert!(!server.dir.join("apps/web/innos.previous.yaml").exists());
    let (_, apps) = server.get("/api/apps", &token).await;
    assert_eq!(apps[0]["version"], "2.0");

    let bad = json!({ "compose": template("x"), "version": "1 0" });
    let (status, _) = server
        .call("PUT", "/api/apps/web/version", &token, bad)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let custom = json!({ "name": "host", "compose": "services: {}" });
    server.call("POST", "/api/apps", &token, custom).await;
    let (status, reply) = server
        .call(
            "PUT",
            "/api/apps/host/version",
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
    let job = background(&server, &token, "POST", "/api/apps", body).await;
    assert_eq!(
        (job["name"].as_str(), job["action"].as_str()),
        (Some("web"), Some("install"))
    );
    assert!(job["error"].is_null());
    let (_, apps) = server.get("/api/apps", &token).await;
    assert_eq!(apps[0]["name"], "web");
}

#[tokio::test]
async fn refuses_an_app_that_never_starts_and_cleans_up() {
    let server = harness().await;
    let token = server.set_up().await;
    let body = json!({ "name": "ghost", "compose": "services: {}" });
    let job = background(&server, &token, "POST", "/api/apps", body).await;
    assert_eq!(job["error"], "compose_failed");
    assert!(
        job["detail"]
            .as_str()
            .unwrap()
            .starts_with("ghost didn't stay running.")
    );
    assert!(!server.dir.join("apps/ghost").exists());
    assert!(server.calls().contains("down --remove-orphans"));
    let (_, apps) = server.get("/api/apps", &token).await;
    assert_eq!(apps, json!([]));
}

#[tokio::test]
async fn goes_back_when_an_update_was_interrupted() {
    let server = harness().await;
    let dir = server.dir.join("apps/web");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("compose.yaml"), "image: new").unwrap();
    fs::write(dir.join("innos.previous.yaml"), "image: old").unwrap();
    server.apps.recover().await.unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("compose.yaml")).unwrap(),
        "image: old"
    );
    assert!(!dir.join("innos.previous.yaml").exists());
    assert!(server.calls().contains("up --detach --remove-orphans"));
}

#[tokio::test]
async fn home_network_apps_are_reached_on_their_own_port() {
    let server = harness().await;
    let token = server.set_up().await;
    let compose = "services:\n  a:\n    image: ha:{{version}}\n    network_mode: host\n";
    let body = json!({ "name": "host", "compose": compose, "version": "2026.11.3", "digest": DIGEST, "web_port": 8123, "local": true });
    let (status, _) = server.call("POST", "/api/apps", &token, body).await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, apps) = server.get("/api/apps", &token).await;
    let host = apps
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
    let compose = || fs::read_to_string(server.dir.join("apps/web/compose.yaml")).unwrap();

    let missing = json!({ "name": "web", "compose": template, "version": "1.0", "digest": DIGEST });
    let (status, reply) = server.call("POST", "/api/apps", &token, missing).await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::BAD_REQUEST, &json!("missing_setting"))
    );
    let broken = json!({ "name": "web", "compose": template, "version": "1.0", "digest": DIGEST, "settings": { "ADMIN": "a\nb" } });
    let (status, reply) = server.call("POST", "/api/apps", &token, broken).await;
    assert_eq!(
        (status, &reply["error"]),
        (StatusCode::BAD_REQUEST, &json!("invalid_setting"))
    );

    let body = json!({ "name": "web", "compose": template, "version": "1.0", "digest": DIGEST, "settings": { "ADMIN": "ada@example.com" } });
    let (status, _) = server.call("POST", "/api/apps", &token, body).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(compose().contains("ADMIN: \"ada@example.com\""));
    let (_, apps) = server.get("/api/apps", &token).await;
    assert_eq!(apps[0]["settings"], json!({ "ADMIN": "ada@example.com" }));

    let change = json!({ "compose": template, "settings": { "ADMIN": "bob \"b\" $x" } });
    let (status, _) = server
        .call("PUT", "/api/apps/web/settings", &token, change)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let changed = compose();
    assert!(changed.contains(r#"ADMIN: "bob \"b\" $$x""#) && changed.contains("memos:1.0"));

    let update = json!({ "compose": template, "version": "2.0", "digest": DIGEST });
    server
        .call("PUT", "/api/apps/web/version", &token, update)
        .await;
    assert!(compose().contains("memos:2.0") && compose().contains("bob"));
    let (_, apps) = server.get("/api/apps", &token).await;
    assert_eq!(apps[0]["settings"], json!({ "ADMIN": "bob \"b\" $x" }));
}

#[tokio::test]
async fn backs_up_restores_and_brings_back_uninstalled_apps() {
    let server = harness().await;
    let token = server.set_up().await;
    let template = "services:\n  web:\n    image: memos:{{version}}\n    volumes: [data:/data]\nvolumes:\n  data:\n";
    let compose = || fs::read_to_string(server.dir.join("apps/web/compose.yaml")).unwrap();
    let body = json!({ "name": "web", "compose": template, "version": "1.0", "digest": DIGEST });
    server.call("POST", "/api/apps", &token, body).await;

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

    let (status, _) = server
        .call("POST", "/api/apps/web/backups", &token, json!({}))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, backups) = server.get("/api/backups", &token).await;
    assert_eq!(
        (backups[0]["kind"].as_str(), backups[0]["version"].as_str()),
        (Some("manual"), Some("1.0"))
    );
    let manual = backups[0]["id"].as_str().unwrap().to_owned();
    let saved = server.dir.join(format!("backups/web/{manual}"));
    assert_eq!(
        fs::read_to_string(saved.join("data.tar.gz")).unwrap(),
        "snapshot"
    );
    assert_eq!(
        fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
        0o700
    );

    let update = json!({ "compose": template, "version": "2.0", "digest": DIGEST });
    server
        .call("PUT", "/api/apps/web/version", &token, update)
        .await;
    let (_, backups) = server.get("/api/backups", &token).await;
    assert_eq!(backups[0]["kind"], "before_update");
    assert_eq!(backups[0]["version"], "1.0");
    assert!(compose().contains("memos:2.0"));

    let path = format!("/api/apps/web/backups/{manual}/restore");
    let (status, _) = server.call("POST", &path, &token, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(compose().contains("memos:1.0"));
    assert_eq!(
        fs::read_to_string(server.dir.join("restored")).unwrap(),
        "snapshot"
    );
    let (_, apps) = server.get("/api/apps", &token).await;
    assert_eq!(apps[0]["version"], "1.0");
    let (_, backups) = server.get("/api/backups", &token).await;
    assert_eq!(backups[0]["kind"], "before_restore");
    assert_eq!(backups[0]["version"], "2.0");

    server
        .call(
            "DELETE",
            "/api/apps/web",
            &token,
            json!({ "delete_volumes": false }),
        )
        .await;
    let (status, _) = server.call("POST", &path, &token, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(compose().contains("memos:1.0"));
    let (_, apps) = server.get("/api/apps", &token).await;
    assert_eq!(apps[0]["version"], "1.0");

    let (status, _) = server
        .call(
            "DELETE",
            &format!("/api/apps/web/backups/{manual}"),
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
            "/api/apps/web/backups/../restore",
            &token,
            json!({}),
        )
        .await;
    assert_ne!(status, StatusCode::NO_CONTENT);

    server
        .call(
            "DELETE",
            "/api/apps/web",
            &token,
            json!({ "delete_volumes": true }),
        )
        .await;
    assert!(!server.dir.join("backups/web").exists());
}

fn counter_app() -> PathBuf {
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("sdk");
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
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("sdk/examples/counter/innatical.toml");
    fs::copy(example, folder.join("innatical.toml")).unwrap();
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
                ("innatical.toml", manifest("0.1.0").as_bytes()),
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
                ("innatical.toml", manifest("0.2.0").as_bytes()),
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
                ("innatical.toml", manifest("0.2.0").as_bytes()),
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
        (bundle(&[("app.wasm", &wasm)]), "no innatical.toml"),
        (b"garbage".to_vec(), "valid .inapp"),
        (
            bundle(&[
                ("innatical.toml", bad_action.as_bytes()),
                ("app.wasm", &wasm),
            ]),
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
            "innatical.toml",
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
    let (status, _) = server.get("/api/apps", &secret).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = server
        .call("POST", "/api/dev/tokens", &secret, json!({ "name": "x" }))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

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
