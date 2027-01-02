use innos_server::store::{Hosting as _, Schedule};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use innos::{
    edition::Edition,
    error::AppError,
    store::{Mode, Store},
};
use innos_server::cluster::{Cluster, Health, Role, View};
use innos_server::services::policies::Policies as _;

/// Stays below the ports the system gives to outgoing connections, which could take one before it's used.
fn free_port() -> u16 {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(20_000);
    loop {
        let port = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

struct Node {
    dir: PathBuf,
    port: u16,
    store: Store,
    cluster: Arc<Cluster>,
}

impl Node {
    async fn new() -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = PathBuf::from("/tmp").join(format!("innos-cluster-{}", &id[..12]));
        fs::create_dir(&dir).unwrap();
        let port = free_port();
        fs::write(dir.join("edition"), "pro").unwrap();
        let store = innos_server::store::open(&dir.join("innos.db"))
            .await
            .unwrap();
        let cluster = Self::open(&dir, port, &store);
        Self {
            dir,
            port,
            store,
            cluster,
        }
    }

    fn open(dir: &Path, port: u16, store: &Store) -> Arc<Cluster> {
        let cluster = Cluster::new(
            dir,
            ([127, 0, 0, 1], port).into(),
            Some(format!("127.0.0.1:{port}")),
        );
        cluster.replicate(store, None);
        cluster
    }

    async fn view(&self) -> View {
        self.cluster.view().await.unwrap().expect("in a cluster")
    }

    async fn restart(&mut self) {
        self.cluster.stop().await;
        self.store = innos_server::store::open(&self.dir.join("innos.db"))
            .await
            .unwrap();
        self.cluster = Self::open(&self.dir, self.port, &self.store);
        self.cluster.start().await.unwrap();
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..150 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting until {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_link_vote_and_carry_on_without_their_leader() {
    let a = Node::new().await;
    let b = Node::new().await;
    let mut c = Node::new().await;

    assert!(a.cluster.view().await.unwrap().is_none());
    a.cluster.create("Home lab").await.unwrap();
    let view = a.view().await;
    assert_eq!(view.name, "Home lab");
    assert_eq!(view.servers.len(), 1);
    assert!(view.servers[0].me && view.servers[0].leader);
    assert!(matches!(
        a.cluster.create("Again").await,
        Err(AppError::Api(_, "already_in_cluster"))
    ));

    let token = a.cluster.token().await.unwrap();
    b.cluster.join(&token).await.unwrap();
    eventually("b is up as a learner", || async {
        let view = a.view().await;
        view.servers.len() == 2
            && view.servers.iter().all(|s| s.health == Health::Up)
            && view
                .servers
                .iter()
                .filter(|s| s.role == Role::Voter)
                .count()
                == 1
    })
    .await;
    eventually("b knows the cluster", || async {
        b.cluster
            .view()
            .await
            .unwrap()
            .is_some_and(|v| v.name == "Home lab")
    })
    .await;

    c.cluster.join(&token).await.unwrap();
    eventually("three voters", || async {
        a.view()
            .await
            .servers
            .iter()
            .filter(|s| s.role == Role::Voter && s.health == Health::Up)
            .count()
            == 3
    })
    .await;

    for node in [&b, &c] {
        eventually("the others know they vote", || async {
            node.view().await.servers.iter().filter(|s| s.role == Role::Voter).count() == 3
        })
        .await;
    }

    let old = a.view().await;
    let a_id = old.servers.iter().find(|s| s.me).unwrap().id.clone();
    a.cluster.stop().await;
    eventually("b or c takes over", || async {
        let view = b.view().await;
        view.servers.iter().any(|s| s.leader && s.id != a_id)
            && view
                .servers
                .iter()
                .any(|s| s.id == a_id && s.health == Health::Down)
    })
    .await;

    c.cluster
        .remove(a_id.parse().unwrap())
        .await
        .expect("removing the stopped server");
    eventually("a is gone", || async {
        b.view().await.servers.iter().all(|s| s.id != a_id)
    })
    .await;

    c.restart().await;
    eventually("c comes back after a restart", || async {
        let view = b.view().await;
        view.servers.len() == 2 && view.servers.iter().all(|s| s.health == Health::Up)
    })
    .await;
    assert_eq!(c.view().await.name, "Home lab");
}

#[tokio::test(flavor = "multi_thread")]
async fn joining_needs_the_current_token() {
    let a = Node::new().await;
    let b = Node::new().await;
    a.cluster.create("").await.unwrap();
    let old = a.cluster.token().await.unwrap();
    let new = a.cluster.rotate_token().await.unwrap();
    assert_ne!(old, new);
    assert!(matches!(
        b.cluster.join(&old).await,
        Err(AppError::Api(_, "invalid_token"))
    ));
    assert!(matches!(
        b.cluster.join("nonsense").await,
        Err(AppError::Api(_, "invalid_token"))
    ));
    assert!(b.cluster.view().await.unwrap().is_none());
    b.cluster.join(&new).await.unwrap();
    assert_eq!(b.view().await.servers.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_set_up_from_one_secret_form_a_cluster_and_the_witness_marks_itself() {
    let secret = "s".repeat(48);
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    a.cluster.be_witness();
    a.cluster.bootstrap("rack".into(), secret.clone(), None);
    let address = format!("127.0.0.1:{}", a.port);
    b.cluster.bootstrap(String::new(), secret.clone(), Some(address.clone()));
    c.cluster.bootstrap(String::new(), "w".repeat(48), Some(address));
    eventually("the second server joins with the secret", || async {
        b.cluster.view().await.ok().flatten().is_some_and(|v| v.servers.len() == 2)
    })
    .await;
    eventually("the first server marks itself as the witness", || async {
        a.view().await.servers.iter().any(|s| s.me && s.witness)
    })
    .await;
    let me = a.cluster.me().await.unwrap();
    let entry = Some(innos_server::cluster::EntryRole { ports: true, only: false });
    a.cluster.traffic_change(innos_server::cluster::TrafficChange::Entry { node: me, entry }).await.unwrap();
    a.cluster.set_witness(me, false).await.unwrap();
    a.cluster.set_witness(me, true).await.unwrap();
    assert!(a.cluster.traffic_state().await.unwrap().entries.contains_key(&me), "a witness can be an entry");
    assert_eq!(a.view().await.name, "rack");
    assert!(a.dir.join("bootstrapped").exists() && b.dir.join("bootstrapped").exists());
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(c.cluster.view().await.unwrap().is_none(), "a wrong secret never gets in");
    assert!(!c.dir.join("bootstrapped").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_server_picks_up_a_join_made_from_the_command_line() {
    let a = Node::new().await;
    let b = Node::new().await;
    a.cluster.create("Rack").await.unwrap();
    b.cluster.resume().await;
    let token = a.cluster.token().await.unwrap();
    let port = b.port;
    let identity = innos_server::cluster::request_join(&token, |_| format!("127.0.0.1:{port}"))
        .await
        .unwrap();
    identity.save(&b.dir.join("cluster")).unwrap();
    eventually("b starts on its own and is up", || async {
        let view = a.view().await;
        view.servers.len() == 2 && view.servers.iter().all(|s| s.health == Health::Up)
    })
    .await;
    eventually("b sees the cluster", || async {
        b.cluster
            .view()
            .await
            .unwrap()
            .is_some_and(|v| v.name == "Rack" && v.servers.len() == 2)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn clustering_needs_the_pro_edition() {
    let a = Node::new().await;
    fs::remove_file(a.dir.join("edition")).unwrap();
    assert!(!a.cluster.enabled());
    assert!(matches!(
        a.cluster.create("Home").await,
        Err(AppError::Api(_, "clustering_off"))
    ));
    assert!(matches!(
        a.cluster.join("INNOS1x").await,
        Err(AppError::Api(_, "clustering_off"))
    ));
    a.cluster.resume().await;
    assert!(std::net::TcpListener::bind(("127.0.0.1", a.port)).is_ok());

    assert!(matches!(
        a.cluster.set_edition(Edition::Enterprise).await,
        Err(AppError::Api(_, "edition_unavailable"))
    ));
    a.cluster.set_edition(Edition::Pro).await.unwrap();
    a.cluster.create("Home").await.unwrap();
    assert!(std::net::TcpListener::bind(("127.0.0.1", a.port)).is_err());
    assert!(matches!(
        a.cluster.set_edition(Edition::Home).await,
        Err(AppError::Api(_, "in_cluster"))
    ));
    assert!(a.cluster.enabled());
}

#[tokio::test(flavor = "multi_thread")]
async fn tickets_let_one_server_in() {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    a.cluster.create("Rack").await.unwrap();
    let ticket = a.cluster.ticket().await.unwrap();
    b.cluster.join(&ticket).await.unwrap();
    assert!(matches!(
        c.cluster.join(&ticket).await,
        Err(AppError::Api(_, "invalid_token"))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cluster_sets_up_a_new_server_from_its_address_and_setup_code() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    let a = Node::new().await;
    let b = Node::new().await;
    fs::remove_file(b.dir.join("edition")).unwrap();
    a.cluster.create("Rack").await.unwrap();
    let joining = b.cluster.clone();
    let setup = Router::new().route(
        "/api/setup/cluster/join",
        post(
            move |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
                let joining = joining.clone();
                async move {
                    if headers["authorization"] != "Setup ABCD-EFGH" {
                        let error = serde_json::json!({ "error": "wrong_setup_code" });
                        return (StatusCode::UNAUTHORIZED, Json(error));
                    }
                    joining.set_edition(Edition::Pro).await.unwrap();
                    match joining.join(body["token"].as_str().unwrap()).await {
                        Ok(()) => (StatusCode::NO_CONTENT, Json(serde_json::json!({}))),
                        Err(error) => (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({ "error": error.to_string() })),
                        ),
                    }
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, setup).await });

    assert!(matches!(
        a.cluster.add_server(&address, "WRONG").await,
        Err(AppError::Api(_, "wrong_setup_code"))
    ));
    assert!(matches!(
        a.cluster.add_server("127.0.0.1:1", "ABCD-EFGH").await,
        Err(AppError::Api(_, "loopback_address"))
    ));
    a.cluster.add_server(&address, " ABCD-EFGH ").await.unwrap();
    assert_eq!(b.cluster.edition(), Edition::Pro);
    eventually("b is up in the cluster", || async {
        let view = a.view().await;
        view.servers.len() == 2 && view.servers.iter().all(|s| s.health == Health::Up)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_know_where_the_cluster_is_managed() {
    let a = Node::new().await;
    let b = Node::new().await;
    assert!(!b.cluster.in_cluster());
    a.store
        .create_first_user("ada", "hash", "admin")
        .await
        .unwrap();
    a.cluster.create("Docky").await.unwrap();
    assert!(
        !a.cluster.settled().await,
        "without Cloud or a mode, nobody could get in yet"
    );
    a.cluster.set_mode("local").await.unwrap();
    a.cluster
        .set_home("https://docky.innatical.cloud.test")
        .await
        .unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    assert!(b.cluster.in_cluster());
    eventually("b knows the cluster's home", || async {
        b.cluster.summary().await.is_some_and(|s| {
            s.name == "Docky" && s.home.as_deref() == Some("https://docky.innatical.cloud.test")
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn people_and_their_desktop_follow_them_to_every_server() {
    let a = Node::new().await;
    let b = Node::new().await;
    let ada = a
        .store
        .create_first_user("ada", "argon-hash", "admin")
        .await
        .unwrap()
        .unwrap();
    a.store
        .set_home(&ada.id, r#"{"widgets":[]}"#)
        .await
        .unwrap();
    b.store
        .create_first_user("stranger", "x", "admin")
        .await
        .unwrap();
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();

    eventually("b has ada and her home screen", || async {
        b.store.user(&ada.id).await.unwrap().is_some()
            && b.store.home(&ada.id).await.unwrap().as_deref() == Some(r#"{"widgets":[]}"#)
    })
    .await;
    let names: Vec<String> = b
        .store
        .locals()
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.username)
        .collect();
    assert_eq!(names, ["ada"], "b's own people give way to the cluster's");

    b.store
        .set_look(&ada.id, r#"{"accent":"moss"}"#)
        .await
        .unwrap();
    b.store
        .set_windows(&ada.id, r#"{"windows":[{"key":"files"}]}"#)
        .await
        .unwrap();
    b.store
        .set_backup_schedule(Schedule {
            enabled: false,
            hour: 5,
            chosen: true,
        })
        .await
        .unwrap();
    eventually("a sees what was changed on b", || async {
        a.store.look(&ada.id).await.unwrap().as_deref() == Some(r#"{"accent":"moss"}"#)
            && a.store.windows(&ada.id).await.unwrap().is_some()
            && a.store.backup_schedule().await.unwrap().hour == 5
    })
    .await;

    let token = a.store.add_dev_token("Laptop", b"hash", None).await.unwrap();
    eventually("the token reaches b", || async {
        b.store.dev_tokens().await.unwrap().len() == 1
    })
    .await;
    b.store.delete_dev_token(&token.id).await.unwrap();
    eventually("its removal reaches a", || async {
        a.store.dev_tokens().await.unwrap().is_empty()
    })
    .await;

    a.store.delete_user(&ada.id).await.unwrap();
    eventually("ada leaves b too, with her settings", || async {
        b.store.user(&ada.id).await.unwrap().is_none()
            && b.store.home(&ada.id).await.unwrap().is_none()
            && b.store.look(&ada.id).await.unwrap().is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_member_uses_the_clusters_people_instead_of_asking_to_be_set_up() {
    let a = Node::new().await;
    let b = Node::new().await;
    fs::write(b.dir.join("setup-code"), "ABCD-EFGH").unwrap();
    assert_eq!(b.store.mode().await.unwrap(), Mode::Setup);
    a.cluster.create("Docky").await.unwrap();
    a.cluster.set_mode("local").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    eventually("b switches to local mode", || async {
        b.store.mode().await.unwrap() == Mode::Local
    })
    .await;
    assert!(!b.dir.join("setup-code").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn any_server_can_answer_for_another() {
    use axum::{
        Extension, Json, Router,
        body::{Body, Bytes},
        extract::Request,
        routing::{get, post},
    };
    use http_body_util::BodyExt;
    use innos::{api::Forwarded, store::User};

    let a = Node::new().await;
    let b = Node::new().await;
    for (node, name) in [(&a, "a"), (&b, "b")] {
        let api = Router::new()
            .route(
                "/api/hello",
                get(
                    move |Extension(Forwarded(who)): Extension<Forwarded>| async move {
                        Json(serde_json::json!({ "server": name, "who": who.username }))
                    },
                ),
            )
            .route("/api/echo", post(|body: Bytes| async move { body }))
            .layer(axum::extract::DefaultBodyLimit::disable());
        node.cluster.serve_api(api);
    }
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    let b_id = b.cluster.me().await.unwrap();
    let a_id = a.cluster.me().await.unwrap();
    let ada = User {
        id: "u1".into(),
        username: "ada".into(),
        role: "admin".into(),
    };
    let client = "10.0.0.9:5000".parse().unwrap();
    let call = |server: u64, request: Request| {
        let cluster = a.cluster.clone();
        let ada = ada.clone();
        async move {
            let response = cluster.relay(server, ada, client, request).await.unwrap();
            let status = response.status();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            (status, body)
        }
    };

    let (status, body) = call(
        b_id,
        Request::get("/api/hello").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({ "server": "b", "who": "ada" })
    );
    let (_, body) = call(
        a_id,
        Request::get("/api/hello").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["server"],
        "a"
    );
    let big = vec![7u8; 3 * 1024 * 1024];
    let (_, body) = call(
        b_id,
        Request::post("/api/echo")
            .body(Body::from(big.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(body.len(), big.len());
    assert!(matches!(
        a.cluster
            .relay(
                42,
                ada.clone(),
                client,
                Request::get("/api/hello").body(Body::empty()).unwrap()
            )
            .await,
        Err(AppError::Api(_, "server_not_found"))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lone_survivor_recovers_the_cluster_after_the_others_are_gone() {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    let ada = a
        .store
        .create_first_user("ada", "hash", "admin")
        .await
        .unwrap()
        .unwrap();
    a.cluster.create("Docky").await.unwrap();
    let token = a.cluster.token().await.unwrap();
    b.cluster.join(&token).await.unwrap();
    c.cluster.join(&token).await.unwrap();
    eventually("three voters", || async {
        a.view()
            .await
            .servers
            .iter()
            .filter(|s| s.role == Role::Voter && s.health == Health::Up)
            .count()
            == 3
    })
    .await;
    b.cluster.stop().await;
    c.cluster.stop().await;
    drop(b);
    drop(c);

    a.cluster.recover(true).await.unwrap();
    let view = a.view().await;
    assert_eq!(view.name, "Docky");
    assert_eq!(view.servers.len(), 1);
    assert!(view.servers[0].me && view.servers[0].leader);
    assert!(a.store.user(&ada.id).await.unwrap().is_some());
    a.cluster.rename("Docky 2").await.unwrap();
    eventually("changes work again", || async {
        a.view().await.name == "Docky 2"
    })
    .await;

    let d = Node::new().await;
    d.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    eventually("a new server joins and gets ada", || async {
        d.store.user(&ada.id).await.unwrap().is_some() && a.view().await.servers.len() == 2
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_left_without_a_leader_still_reports_itself_and_can_recover() {
    let mut a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    a.cluster.create("Docky").await.unwrap();
    let token = a.cluster.token().await.unwrap();
    b.cluster.join(&token).await.unwrap();
    c.cluster.join(&token).await.unwrap();
    eventually("three voters", || async {
        a.view()
            .await
            .servers
            .iter()
            .filter(|s| s.role == Role::Voter)
            .count()
            == 3
    })
    .await;
    b.cluster.stop().await;
    c.cluster.stop().await;
    drop(b);
    drop(c);
    a.restart().await;
    eventually("a is up and the others show as down", || async {
        let servers = a.view().await.servers;
        servers.len() == 3
            && servers
                .iter()
                .all(|s| s.health == if s.me { Health::Up } else { Health::Down })
            && servers.iter().any(|s| s.me)
    })
    .await;
    assert!(
        a.view().await.servers.iter().all(|s| !s.leader),
        "no leader without a majority"
    );
    a.cluster.recover(false).await.unwrap();
    assert_eq!(a.view().await.servers.len(), 1);
}

async fn link_to_cloud(node: &Node) {
    node.store
        .save_link(
            "server-id",
            "owner-account",
            "owner@example.com",
            "docky.innatical.cloud.test",
        )
        .await
        .unwrap();
    node.store.set_access(true).await.unwrap();
    node.store.set_mode(Mode::Cloud).await.unwrap();
    node.store.set_linux_user("ada").await.unwrap();
    fs::write(node.dir.join("device.key"), "SEED").unwrap();
    let tls = node.dir.join("tls");
    fs::create_dir_all(&tls).unwrap();
    fs::write(
        tls.join("address"),
        "docky.innatical.cloud.test with local, P-384",
    )
    .unwrap();
    fs::write(tls.join("key.pem"), "KEY").unwrap();
    fs::write(tls.join("chain.pem"), "CHAIN").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_clusters_cloud_link_reaches_every_server_and_one_holds_the_tunnel() {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    link_to_cloud(&a).await;
    a.cluster.create("Docky").await.unwrap();
    a.cluster.set_mode("cloud").await.unwrap();
    let token = a.cluster.token().await.unwrap();
    b.cluster.join(&token).await.unwrap();
    c.cluster.join(&token).await.unwrap();

    for node in [&b, &c] {
        eventually("the member takes the cluster's Cloud link", || async {
            fs::read_to_string(node.dir.join("device.key"))
                .ok()
                .as_deref()
                == Some("SEED")
                && fs::read_to_string(node.dir.join("tls/chain.pem"))
                    .ok()
                    .as_deref()
                    == Some("CHAIN")
                && node
                    .store
                    .link()
                    .await
                    .unwrap()
                    .is_some_and(|l| l.address == "docky.innatical.cloud.test" && l.access)
                && node.store.mode().await.unwrap() == Mode::Cloud
                && node.store.linux_user().await.unwrap().as_deref() == Some("ada")
        })
        .await;
    }

    eventually("three voters", || async {
        a.view()
            .await
            .servers
            .iter()
            .filter(|s| s.role == Role::Voter && s.health == Health::Up)
            .count()
            == 3
    })
    .await;
    let gates = [
        a.cluster.tunnel_gate(),
        b.cluster.tunnel_gate(),
        c.cluster.tunnel_gate(),
    ];
    eventually("only the leader may hold the tunnel", || async {
        gates.iter().filter(|g| *g.borrow()).count() == 1 && *gates[0].borrow()
    })
    .await;
    a.cluster.stop().await;
    eventually("another server takes the tunnel", || async {
        *gates[1].borrow() ^ *gates[2].borrow()
    })
    .await;

    b.store.delete_link().await.unwrap();
    fs::remove_file(b.dir.join("device.key")).unwrap();
    eventually("unlinking reaches the others", || async {
        !c.dir.join("device.key").exists()
            && !c.dir.join("tls").exists()
            && c.store.link().await.unwrap().is_none()
            && c.store.mode().await.unwrap() == Mode::Setup
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leaders_new_certificate_settles_when_another_server_made_the_link() {
    let mut a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    link_to_cloud(&a).await;
    a.cluster.create("Docky").await.unwrap();
    a.cluster.set_mode("cloud").await.unwrap();
    let token = a.cluster.token().await.unwrap();
    b.cluster.join(&token).await.unwrap();
    c.cluster.join(&token).await.unwrap();
    let chain = |node: &Node| fs::read_to_string(node.dir.join("tls/chain.pem")).unwrap_or_default();
    eventually("every server votes and has the certificate", || async {
        let voters = a.view().await.servers.iter().filter(|s| s.role == Role::Voter && s.health == Health::Up).count();
        voters == 3 && [&b, &c].iter().all(|node| chain(node) == "CHAIN")
    })
    .await;

    a.cluster.stop().await;
    eventually("another server leads", || async {
        b.cluster.leading().await || c.cluster.leading().await
    })
    .await;
    fs::remove_dir_all(a.dir.join("tls")).unwrap();
    let leader = if b.cluster.leading().await { &b } else { &c };
    fs::write(leader.dir.join("tls/chain.pem"), "RENEWED").unwrap();
    a.restart().await;
    assert!(!a.cluster.leading().await);

    eventually("every server has the new certificate", || async {
        [&a, &b, &c].iter().all(|node| chain(node) == "RENEWED")
    })
    .await;
    let written = || async {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(leader.dir.join("cluster/cluster.db"))
            .read_only(true);
        let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
        sqlx::query_scalar::<_, i64>("SELECT max(idx) FROM raft_log").fetch_one(&pool).await.unwrap()
    };
    let before = written().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let added = written().await - before;
    assert!(added < 10, "the servers keep replacing each other's copy: {added} writes in 3 seconds");
    assert!([&a, &b, &c].iter().all(|node| chain(node) == "RENEWED"));
}

#[tokio::test(flavor = "multi_thread")]
async fn resetting_to_old_state_leaves_newly_shared_tables_alone() {
    use innos_server::cluster::rows::{Mirror, Rows};
    let a = Node::new().await;
    link_to_cloud(&a).await;
    let mirror = Mirror {
        pool: a.store.pool(),
        accounts: None,
        generation: a.store.generation(),
    };
    let old: Rows = [("users".to_owned(), Default::default())].into();
    mirror.reset(&old).await.unwrap();
    assert!(
        a.store.link().await.unwrap().is_some(),
        "a snapshot that predates the link table must not delete the link"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_coming_back_never_undoes_a_newer_one_made_here() {
    use innos_server::cluster::rows::{Mirror, everything, everything_as_changes, over};
    let a = Node::new().await;
    let mirror = Mirror {
        pool: a.store.pool(),
        accounts: None,
        generation: a.store.generation(),
    };
    let empty = everything(&mirror.pool).await.unwrap();
    link_to_cloud(&a).await;
    a.store.set_access(false).await.unwrap();
    let off = everything(&mirror.pool).await.unwrap();
    let came_back = over(&empty, &everything_as_changes(off.clone()));
    a.store.set_access(true).await.unwrap();
    let on = everything(&mirror.pool).await.unwrap();

    mirror.mend(came_back).await.unwrap();
    assert!(a.store.link().await.unwrap().unwrap().access, "a newer change here is kept");

    mirror.mend(over(&on, &everything_as_changes(off))).await.unwrap();
    assert!(!a.store.link().await.unwrap().unwrap().access, "a later change still replaces another server's");
}

#[tokio::test(flavor = "multi_thread")]
async fn relinking_after_an_unlink_reaches_the_others_and_keys_are_never_lost() {
    let a = Node::new().await;
    let b = Node::new().await;
    link_to_cloud(&a).await;
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    eventually("b takes the first link", || async {
        fs::read_to_string(b.dir.join("device.key")).ok().as_deref() == Some("SEED")
    })
    .await;

    a.store.delete_link().await.unwrap();
    fs::remove_file(a.dir.join("device.key")).unwrap();
    eventually("b lets go of it, keeping a copy", || async {
        !b.dir.join("device.key").exists()
            && fs::read_to_string(b.dir.join("device.key.old"))
                .ok()
                .as_deref()
                == Some("SEED")
    })
    .await;

    link_to_cloud(&a).await;
    fs::write(a.dir.join("device.key"), "SEED2").unwrap();
    eventually("b takes the new link", || async {
        fs::read_to_string(b.dir.join("device.key")).ok().as_deref() == Some("SEED2")
            && b.store.mode().await.unwrap() == Mode::Cloud
    })
    .await;
    assert_eq!(
        fs::read_to_string(a.dir.join("device.key")).unwrap(),
        "SEED2",
        "the linked server keeps its own key"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cluster_nobody_can_get_into_lets_its_servers_be_set_up_again() {
    let a = Node::new().await;
    link_to_cloud(&a).await;
    a.cluster.create("Docky").await.unwrap();
    a.cluster.set_mode("cloud").await.unwrap();
    eventually("the Cloud link is shared", || async {
        a.cluster.settled().await
    })
    .await;
    a.store.delete_link().await.unwrap();
    fs::remove_file(a.dir.join("device.key")).unwrap();
    eventually("losing it leaves the cluster open to setup", || async {
        !a.cluster.settled().await && a.cluster.summary().await.is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn quick_successive_changes_end_with_the_last_one_everywhere() {
    let a = Node::new().await;
    let b = Node::new().await;
    let ada = a
        .store
        .create_first_user("ada", "hash", "admin")
        .await
        .unwrap()
        .unwrap();
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    eventually("b has ada", || async {
        b.store.user(&ada.id).await.unwrap().is_some()
    })
    .await;

    a.store
        .save_link(
            "server-id",
            "owner",
            "owner@example.com",
            "docky.innatical.cloud.test",
        )
        .await
        .unwrap();
    a.store.set_access(true).await.unwrap();
    for i in 0..30 {
        a.store
            .set_home(&ada.id, &format!("{{\"v\":{i}}}"))
            .await
            .unwrap();
    }
    for node in [&a, &b] {
        eventually("the last change wins on every server", || async {
            node.store.link().await.unwrap().is_some_and(|l| l.access)
                && node.store.home(&ada.id).await.unwrap().as_deref() == Some("{\"v\":29}")
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn simultaneous_changes_on_two_servers_agree_in_the_end() {
    let a = Node::new().await;
    let b = Node::new().await;
    let ada = a
        .store
        .create_first_user("ada", "hash", "admin")
        .await
        .unwrap()
        .unwrap();
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    eventually("b has ada", || async {
        b.store.user(&ada.id).await.unwrap().is_some()
    })
    .await;
    for round in 0..5 {
        let (left, right) = (format!("{{\"a\":{round}}}"), format!("{{\"b\":{round}}}"));
        let (x, y) = tokio::join!(
            a.store.set_look(&ada.id, &left),
            b.store.set_look(&ada.id, &right),
        );
        x.unwrap();
        y.unwrap();
    }
    eventually("both servers end up the same", || async {
        let left = a.store.look(&ada.id).await.unwrap();
        let right = b.store.look(&ada.id).await.unwrap();
        left.is_some() && left == right
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_whose_copy_drifts_is_brought_back_in_step() {
    let a = Node::new().await;
    let b = Node::new().await;
    let ada = a
        .store
        .create_first_user("ada", "hash", "admin")
        .await
        .unwrap()
        .unwrap();
    a.store.set_home(&ada.id, "{\"right\":true}").await.unwrap();
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    eventually("b has the home screen", || async {
        b.store.home(&ada.id).await.unwrap().is_some()
    })
    .await;
    sqlx::query("UPDATE home_layouts SET layout = '{\"wrong\":true}'")
        .execute(&b.store.pool())
        .await
        .unwrap();
    eventually("b is put right", || async {
        b.store.home(&ada.id).await.unwrap().as_deref() == Some("{\"right\":true}")
    })
    .await;
}

async fn looks(node: &Node) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM looks")
        .fetch_one(&node.store.pool())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn no_write_is_lost_in_a_busy_burst() {
    let a = Node::new().await;
    a.cluster.create("Docky").await.unwrap();
    for wave in 0..20 {
        let writes = (0..20).map(|i| {
            let store = a.store.clone();
            tokio::spawn(async move { store.set_look(&format!("{wave}-{i}"), "{}").await.unwrap() })
        });
        for write in writes.collect::<Vec<_>>() {
            write.await.unwrap();
        }
    }
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(looks(&a).await, 400);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_not_yet_announced_is_not_taken_for_drift() {
    let a = Node::new().await;
    a.cluster.create("Docky").await.unwrap();
    a.store.set_look("first", "{}").await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    for i in 0..10 {
        let id = format!("late-{i}");
        sqlx::query("INSERT INTO looks (user_id, look) VALUES ($1, '{}')")
            .bind(&id)
            .execute(&a.store.pool())
            .await
            .unwrap();
        a.cluster.rename(&format!("Docky {i}")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        a.store.touched("looks", "user_id", id.as_str());
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(looks(&a).await, 11);
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_made_while_the_leader_is_away_are_shared_later() {
    let mut a = Node::new().await;
    let b = Node::new().await;
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    b.store.set_look("before", "{}").await.unwrap();
    eventually("a has the first", || async { looks(&a).await == 1 }).await;
    a.cluster.stop().await;
    b.store.set_look("away", "{}").await.unwrap();
    tokio::time::sleep(Duration::from_secs(10)).await;
    a.restart().await;
    b.store.set_look("after", "{}").await.unwrap();
    patiently("a has all three", || async { looks(&a).await == 3 }).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!((looks(&a).await, looks(&b).await), (3, 3));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_in_progress_keeps_its_key() {
    let a = Node::new().await;
    a.cluster.create("Docky").await.unwrap();
    fs::write(a.dir.join("device.key"), "PAIRING").unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    a.cluster.set_mode("cloud").await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        fs::read_to_string(a.dir.join("device.key")).unwrap(),
        "PAIRING"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_last_server_standing_answers_for_the_cluster_until_it_recovers() {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    a.cluster.create("Docky").await.unwrap();
    let token = a.cluster.token().await.unwrap();
    b.cluster.join(&token).await.unwrap();
    c.cluster.join(&token).await.unwrap();
    eventually("three voters", || async {
        a.view()
            .await
            .servers
            .iter()
            .filter(|s| s.role == Role::Voter && s.health == Health::Up)
            .count()
            == 3
    })
    .await;
    let gates = [
        a.cluster.tunnel_gate(),
        b.cluster.tunnel_gate(),
        c.cluster.tunnel_gate(),
    ];
    eventually("only the leader holds the tunnel", || async {
        gates.iter().filter(|g| *g.borrow()).count() == 1 && *gates[0].borrow()
    })
    .await;

    a.cluster.stop().await;
    b.cluster.stop().await;
    eventually("the survivor sees the others are down", || async {
        c.view()
            .await
            .servers
            .iter()
            .filter(|s| s.health == Health::Down)
            .count()
            == 2
    })
    .await;
    eventually("the survivor answers for the cluster", || async {
        *gates[2].borrow()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_sign_ins_work_on_every_server() {
    let a = Node::new().await;
    let b = Node::new().await;
    link_to_cloud(&a).await;
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    let host = "docky.innatical.cloud.test";
    a.store
        .save_visit(
            b"visit",
            host,
            Duration::from_secs(600),
            "owner-account",
            Some(1),
        )
        .await
        .unwrap();
    eventually("the sign-in reaches the other server", || async {
        b.store.visit(b"visit", host).await.unwrap() == Some(("owner-account".to_owned(), Some(1)))
    })
    .await;
    b.store.delete_visit(b"visit").await.unwrap();
    eventually("signing out reaches the first server", || async {
        a.store.visit(b"visit", host).await.unwrap().is_none()
    })
    .await;
}

async fn patiently<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..300 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting until {what}");
}

async fn three() -> (Node, Node, Node) {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    a.cluster.create("Docky").await.unwrap();
    let token = a.cluster.token().await.unwrap();
    b.cluster.join(&token).await.unwrap();
    c.cluster.join(&token).await.unwrap();
    eventually("three voters", || async {
        a.view()
            .await
            .servers
            .iter()
            .filter(|s| s.role == Role::Voter && s.health == Health::Up)
            .count()
            == 3
    })
    .await;
    (a, b, c)
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_leave_on_their_own_even_the_leader() {
    let (a, b, c) = three().await;
    let token = a.cluster.token().await.unwrap();
    c.cluster.leave().await.unwrap();
    assert!(!c.cluster.in_cluster());
    eventually("the others see it go", || async {
        a.view().await.servers.len() == 2
    })
    .await;
    assert_ne!(
        a.cluster.token().await.unwrap(),
        token,
        "a removed server's join token stops working"
    );

    a.cluster.leave().await.unwrap();
    assert!(!a.cluster.in_cluster());
    eventually("the last one carries on alone", || async {
        let view = b.view().await;
        view.servers.len() == 1 && view.servers[0].leader
    })
    .await;
    b.cluster.leave().await.unwrap();
    assert!(!b.cluster.in_cluster());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_server_notices_and_leaves() {
    let (a, _b, c) = three().await;
    let id: u64 = c.cluster.me().await.unwrap();
    a.cluster.remove(id).await.unwrap();
    slowly("the removed server leaves", || async {
        !c.cluster.in_cluster()
    })
    .await;
    assert!(c.cluster.view().await.unwrap().is_none());
    let departed = fs::read_dir(c.dir.join("cluster/departed"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(
        departed.join("identity.json").exists() && departed.join("cluster.db").exists(),
        "the old state is set aside, not deleted"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn recovering_is_refused_while_the_others_still_answer() {
    let (a, _b, _c) = three().await;
    match a.cluster.recover(false).await {
        Err(AppError::Api(_, code)) => assert_eq!(code, "others_online"),
        other => panic!("recovering next to live servers should be refused, got {other:?}"),
    }
    let view = a.view().await;
    assert_eq!(view.servers.len(), 3);
    assert!(view.servers.iter().all(|s| s.health == Health::Up));
}

async fn slowly<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..1200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting until {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_that_return_after_a_recovery_leave_instead_of_splitting() {
    let (a, mut b, mut c) = three().await;
    b.cluster.stop().await;
    c.cluster.stop().await;
    eventually("a sees the others are down", || async {
        let view = a.view().await;
        view.servers
            .iter()
            .filter(|s| s.health == Health::Down)
            .count()
            == 2
    })
    .await;
    a.cluster.recover(true).await.unwrap();
    b.restart().await;
    c.restart().await;
    slowly("the returning servers leave", || async {
        !b.cluster.in_cluster() && !c.cluster.in_cluster()
    })
    .await;
    let view = a.view().await;
    assert_eq!(view.servers.len(), 1);
    assert!(view.servers[0].leader);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_leaving_lets_go_of_the_clusters_cloud_address() {
    let a = Node::new().await;
    let b = Node::new().await;
    link_to_cloud(&a).await;
    a.cluster.create("Docky").await.unwrap();
    a.cluster.set_mode("cloud").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    eventually("b takes the cluster's Cloud link", || async {
        b.store.link().await.unwrap().is_some()
            && b.store.mode().await.unwrap() == Mode::Cloud
            && b.dir.join("device.key").exists()
    })
    .await;
    b.cluster.leave().await.unwrap();
    assert!(b.store.link().await.unwrap().is_none());
    assert!(!b.dir.join("device.key").exists());
    assert_eq!(b.store.mode().await.unwrap(), Mode::Setup);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        a.store.link().await.unwrap().is_some(),
        "the cluster keeps its link"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_whose_address_changes_tells_the_cluster() {
    let a = Node::new().await;
    let mut b = Node::new().await;
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    let id = b.cluster.me().await.unwrap().to_string();
    b.cluster.stop().await;
    b.store = innos_server::store::open(&b.dir.join("innos.db"))
        .await
        .unwrap();
    b.cluster = Cluster::new(
        &b.dir,
        ([127, 0, 0, 1], b.port).into(),
        Some(format!("localhost:{}", b.port)),
    );
    b.cluster.replicate(&b.store, None);
    b.cluster.start().await.unwrap();
    patiently("the cluster learns the new address", || async {
        a.view()
            .await
            .servers
            .iter()
            .any(|s| s.id == id && s.address == format!("localhost:{}", b.port))
    })
    .await;
    eventually("it is still reachable", || async {
        a.view()
            .await
            .servers
            .iter()
            .any(|s| s.id == id && s.health == Health::Up)
    })
    .await;
}

async fn very_patiently<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..700 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting until {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_primary_takes_the_lead_and_cannot_be_removed_while_online() {
    let (a, b, c) = three().await;
    let primary = c.cluster.me().await.unwrap();
    a.cluster.set_primary(Some(primary)).await.unwrap();
    very_patiently("the primary leads", || async {
        a.view()
            .await
            .servers
            .iter()
            .any(|s| s.primary && s.leader && s.id == primary.to_string())
    })
    .await;
    match a.cluster.remove(primary).await {
        Err(AppError::Api(_, code)) => assert_eq!(code, "primary_online"),
        other => panic!("removing the online primary should be refused, got {other:?}"),
    }
    match c.cluster.leave().await {
        Err(AppError::Api(_, code)) => assert_eq!(code, "primary_online"),
        other => panic!("the primary shouldn't leave, got {other:?}"),
    }

    c.cluster.stop().await;
    eventually("another server takes over", || async {
        a.view()
            .await
            .servers
            .iter()
            .any(|s| s.leader && s.id != primary.to_string())
    })
    .await;
    eventually("the primary shows as offline", || async {
        a.view()
            .await
            .servers
            .iter()
            .any(|s| s.id == primary.to_string() && s.health == Health::Down)
    })
    .await;
    a.cluster.remove(primary).await.unwrap();
    eventually("removing the offline primary clears it", || async {
        b.cluster.primary().await.is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_standby_primary_becomes_a_voter_and_leads() {
    let a = Node::new().await;
    let b = Node::new().await;
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    let primary = b.cluster.me().await.unwrap();
    eventually("b joins as a standby", || async {
        a.view().await.servers.iter().any(|s| {
            s.id == primary.to_string() && s.role == Role::Learner && s.health == Health::Up
        })
    })
    .await;
    a.cluster.set_primary(Some(primary)).await.unwrap();
    very_patiently("the standby primary votes and leads", || async {
        b.cluster.view().await.ok().flatten().is_some_and(|view| {
            view.servers
                .iter()
                .any(|s| s.me && s.role == Role::Voter && s.leader && s.primary)
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_the_cluster_made_joins_itself_and_never_votes() {
    use innos_server::{
        autoscale::{Cloud, DigitalOcean},
        cluster::{AutoscaleChange, Made},
    };
    let a = Node::new().await;
    let b = Node::new().await;
    let made = Node::new().await;
    fs::remove_file(made.dir.join("edition")).unwrap();
    a.cluster.create("Docky").await.unwrap();
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    let (token, ticket) = a
        .cluster
        .ticket_lasting(Duration::from_secs(1800))
        .await
        .unwrap();
    a.cluster
        .autoscale_change(AutoscaleChange::Made {
            name: "innos-test".into(),
            made: Box::new(Made {
                cloud: Cloud::DigitalOcean(DigitalOcean {
                    region: "nyc3".into(),
                    size: "s-1vcpu-1gb".into(),
                    image: None,
                    vpc: None,
                    tags: Vec::new(),
                    ssh_keys: Vec::new(),
                }),
                ticket,
                created_at: 0,
                node: None,
                draining: false,
            }),
        })
        .await
        .unwrap();
    fs::write(made.dir.join("join"), format!("{token}\n")).unwrap();
    made.cluster.join_when_made();
    eventually("the made server links to its record", || async {
        let state = a.cluster.autoscale_state().await.unwrap_or_default();
        state.servers["innos-test"].node.is_some()
    })
    .await;
    eventually("the made server forgets its ticket", || async {
        !made.dir.join("join").exists()
    })
    .await;
    let node = a.cluster.autoscale_state().await.unwrap().servers["innos-test"]
        .node
        .unwrap()
        .to_string();
    tokio::time::sleep(Duration::from_secs(6)).await;
    let view = a.view().await;
    assert_eq!(view.servers.len(), 3);
    for server in &view.servers {
        let voter = server.role == Role::Voter;
        assert_eq!(voter, server.me, "{} voting: {voter}", server.name);
    }
    assert!(view.servers.iter().any(|s| s.id == node));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_current_writer_renews_a_database_lease() {
    use innos_server::cluster::{DeployChange, Writer};
    let (a, b, c) = three().await;
    let (a_id, b_id) = (a.cluster.me().await.unwrap(), b.cluster.me().await.unwrap());
    let writer = |server| DeployChange::Writer {
        service: "main".into(),
        writer: Some(Writer {
            server,
            since: 1,
            took_over_from: None,
        }),
    };
    eventually("every server knows leases", || async {
        a.cluster.leases_on().await && b.cluster.leases_on().await && c.cluster.leases_on().await
    })
    .await;
    a.cluster.deploy_change(writer(a_id)).await.unwrap();
    eventually("the writer renews", || async {
        a.cluster.renew_lease("main").await
    })
    .await;
    assert!(!b.cluster.renew_lease("main").await);

    for node in [&a, &b, &c] {
        if node.cluster.leading().await {
            assert!(!node.cluster.lease_lapsed("main").await);
        }
    }

    b.cluster.deploy_change(writer(b_id)).await.unwrap();
    eventually("the new writer renews", || async {
        b.cluster.renew_lease("main").await
    })
    .await;
    assert!(!a.cluster.renew_lease("main").await);

    tokio::time::sleep(innos_server::cluster::LEASE + innos_server::cluster::LEASE_MARGIN).await;
    let mut lapsed = false;
    for node in [&a, &b, &c] {
        if node.cluster.leading().await {
            lapsed = node.cluster.lease_lapsed("main").await;
        }
    }
    assert!(
        lapsed,
        "the leader calls a lease lapsed once its writer stops renewing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn first_secrets_saved_on_every_server_at_once_share_one_vault() {
    use innos::{
        store::User,
        vault::{PERSON, Vaults, Which},
    };

    const PEOPLE: usize = 5;
    let (a, b, c) = three().await;
    let nodes = [&a, &b, &c];
    let mut vaults = Vec::new();
    for node in nodes {
        let opened = Vaults::new(node.store.clone(), &node.dir);
        opened.start().await.unwrap();
        vaults.push(opened);
    }
    eventually("every server knows the others' vault keys", || async {
        for node in nodes {
            let holders: i64 = sqlx::query_scalar("SELECT count(*) FROM vault_holders")
                .fetch_one(&node.store.pool())
                .await
                .unwrap();
            if holders != 3 {
                return false;
            }
        }
        true
    })
    .await;
    for person in 0..PEOPLE {
        let owner = format!("person-{person}");
        let (one, two, three) = tokio::join!(
            vaults[0].set_secret_in(PERSON, &owner, "ONE", "1"),
            vaults[1].set_secret_in(PERSON, &owner, "TWO", "2"),
            vaults[2].set_secret_in(PERSON, &owner, "THREE", "3"),
        );
        one.unwrap();
        two.unwrap();
        three.unwrap();
    }
    eventually("every server reads all three of everyone's secrets", || async {
        for (node, vaults) in nodes.iter().zip(&vaults) {
            let made: i64 = sqlx::query_scalar("SELECT count(*) FROM vaults")
                .fetch_one(&node.store.pool())
                .await
                .unwrap();
            if made != PEOPLE as i64 {
                return false;
            }
            for person in 0..PEOPLE {
                let user = User {
                    id: format!("person-{person}"),
                    username: "ada".into(),
                    role: "user".into(),
                };
                if !matches!(vaults.list(Which::Mine, &user).await, Ok(listed) if listed.len() == 3)
                {
                    return false;
                }
            }
        }
        true
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_made_while_a_cluster_is_created_keep_what_was_there() {
    let a = Node::new().await;
    for n in 0..50 {
        a.store.set_look(&format!("before-{n}"), "{}").await.unwrap();
    }
    let (created, ()) = tokio::join!(a.cluster.create("Docky"), async {
        for n in 0..300 {
            a.store.set_look(&format!("during-{n}"), "{}").await.unwrap();
        }
    });
    created.unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(looks(&a).await, 350);
    let b = Node::new().await;
    b.cluster
        .join(&a.cluster.token().await.unwrap())
        .await
        .unwrap();
    eventually("the new server has them all", || async { looks(&b).await == 350 }).await;
}

async fn count(node: &Node, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(&node.store.pool())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_saved_under_one_name_on_every_server_ends_as_one() {
    use innos::vault::{PERSON, Vaults};

    const ROUNDS: usize = 5;
    let (a, b, c) = three().await;
    let nodes = [&a, &b, &c];
    let mut vaults = Vec::new();
    for node in nodes {
        let opened = Vaults::new(node.store.clone(), &node.dir);
        opened.start().await.unwrap();
        vaults.push(opened);
    }
    vaults[0]
        .set_secret_in(PERSON, "ada", "FIRST", "0")
        .await
        .unwrap();
    slowly("every server opens the vault", || async {
        for vaults in &vaults {
            if vaults.names_in(PERSON, "ada").await.is_ok_and(|n| n.is_some_and(|n| n.len() == 1)) {
                continue;
            }
            return false;
        }
        true
    })
    .await;
    for round in 0..ROUNDS {
        let name = format!("SAME-{round}");
        let saves = vaults.iter().enumerate().flat_map(|(n, vaults)| {
            let name = &name;
            (0..2).map(move |m| async move {
                vaults
                    .set_secret_in(PERSON, "ada", name, &format!("{n}-{m}"))
                    .await
                    .unwrap();
            })
        });
        futures_util::future::join_all(saves).await;
    }
    eventually("each name is there once on every server", || async {
        for node in nodes {
            if count(node, "secrets").await != ROUNDS as i64 + 1 {
                return false;
            }
        }
        true
    })
    .await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let mut held = Vec::new();
    for node in nodes {
        let rows: Vec<(String, Vec<u8>)> =
            sqlx::query_as("SELECT id, sealed FROM secrets ORDER BY id")
                .fetch_all(&node.store.pool())
                .await
                .unwrap();
        assert_eq!(rows.len(), ROUNDS + 1);
        held.push(rows);
    }
    assert!(held.iter().all(|rows| *rows == held[0]));
}

#[tokio::test(flavor = "multi_thread")]
async fn vaults_named_alike_on_every_server_at_once_stay_apart() {
    use innos::{
        auth::ADMIN,
        store::User,
        vault::Vaults,
    };

    let (a, b, c) = three().await;
    let nodes = [&a, &b, &c];
    let mut vaults = Vec::new();
    for node in nodes {
        let opened = Vaults::new(node.store.clone(), &node.dir);
        opened.start().await.unwrap();
        vaults.push(opened);
    }
    for deploys in [true, false] {
        let title = format!("Payments {deploys}");
        let made = futures_util::future::join_all(vaults.iter().enumerate().map(|(n, vaults)| {
            let title = &title;
            async move {
                let user = User {
                    id: format!("person-{n}"),
                    username: "ada".into(),
                    role: ADMIN.into(),
                };
                vaults.create_named(&user, title, deploys).await.unwrap()
            }
        }))
        .await;
        eventually("each person kept their own vault on every server", || async {
            for vaults in &vaults {
                for (n, vault) in made.iter().enumerate() {
                    let saved = vaults.named(&vault.name).await.unwrap();
                    if !saved.is_some_and(|v| v.members.len() == 1 && v.members.contains(&format!("person-{n}"))) {
                        return false;
                    }
                }
            }
            true
        })
        .await;
    }
    eventually("nothing is left over", || async {
        for node in nodes {
            if (
                count(node, "named_vaults").await,
                count(node, "vaults").await,
                count(node, "locked_vaults").await,
            ) != (6, 3, 3)
            {
                return false;
            }
        }
        true
    })
    .await;
}
