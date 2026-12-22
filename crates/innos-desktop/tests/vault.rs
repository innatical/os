use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use innos::{
    cloud::Cloud,
    store::Store,
    vault::{
        Item, Vaults, Which, account_context, holder_context,
        hybrid::{self, Keys, Public, b64},
    },
};
use innos_desktop::vault::CloudLink;
use serde_json::{Value, json};

#[derive(Default)]
struct Innatical {
    wraps: Vec<(String, Vec<u8>)>,
    requested: Vec<String>,
}

#[derive(Clone)]
struct Fake {
    account: Arc<Keys>,
    state: Arc<Mutex<Innatical>>,
}

fn bearer(headers: &HeaderMap) {
    assert_eq!(headers["authorization"], "Bearer access");
}

async fn device() -> Json<Value> {
    Json(json!({
        "device_code": "device", "user_code": "WXYZ-2345",
        "verification_uri": "https://id.innatical.com/device",
        "expires_in": 600, "interval": 1,
    }))
}

async fn token() -> Json<Value> {
    Json(json!({
        "access_token": "access", "refresh_token": "refresh",
        "token_type": "Bearer", "expires_in": 900,
    }))
}

async fn userinfo() -> Json<Value> {
    Json(json!({ "sub": "u1", "name": "Ada", "email": "ada@example.com" }))
}

async fn account_key(State(fake): State<Fake>, headers: HeaderMap) -> Json<Value> {
    bearer(&headers);
    Json(json!({
        "account_id": "u1", "key_set_id": "k1",
        "xwing_public_key": b64::encode(fake.account.public.bytes()),
    }))
}

async fn vault_wraps(State(fake): State<Fake>, headers: HeaderMap, Json(body): Json<Value>) {
    bearer(&headers);
    let mut state = fake.state.lock().unwrap();
    for forget in body["forget"].as_array().unwrap() {
        state
            .wraps
            .retain(|(vault, _)| vault != forget.as_str().unwrap());
    }
    for wrap in body["wraps"].as_array().unwrap() {
        assert_eq!(wrap["key_set_id"], "k1");
        let vault = wrap["vault_id"].as_str().unwrap().to_owned();
        let sealed = b64::decode(wrap["sealed"].as_str().unwrap()).unwrap();
        state.wraps.retain(|(v, _)| *v != vault);
        state.wraps.push((vault, sealed));
    }
}

async fn vault_requests(
    State(fake): State<Fake>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    bearer(&headers);
    assert!(!body["name"].as_str().unwrap().is_empty());
    let holder = Public::new(b64::decode(body["holder"].as_str().unwrap()).unwrap()).unwrap();
    let mut state = fake.state.lock().unwrap();
    let mut keys = Vec::new();
    for vault in body["vaults"].as_array().unwrap() {
        let vault = vault.as_str().unwrap();
        let (_, sealed) = state.wraps.iter().find(|(v, _)| v == vault).unwrap();
        let key = fake
            .account
            .open(sealed, &account_context(vault, "u1"))
            .unwrap();
        let resealed = hybrid::seal(&holder, &key, &holder_context(vault, &holder.id())).unwrap();
        keys.push(json!({ "vault_id": vault, "sealed": b64::encode(&resealed) }));
    }
    state.requested = keys.iter().map(|k| k.to_string()).collect();
    Json(json!({
        "id": "r1", "url": "https://id.innatical.com/vault?request=r1",
        "expires_at": innos::now() + 600,
    }))
}

async fn vault_request(State(fake): State<Fake>, headers: HeaderMap) -> Json<Value> {
    bearer(&headers);
    let keys: Vec<Value> = std::mem::take(&mut fake.state.lock().unwrap().requested)
        .iter()
        .map(|k| serde_json::from_str(k).unwrap())
        .collect();
    if keys.is_empty() {
        return Json(json!({ "status": "gone" }));
    }
    Json(json!({ "status": "approved", "keys": keys }))
}

async fn eventually(mut done: impl AsyncFnMut() -> bool) {
    for _ in 0..80 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("never happened");
}

#[tokio::test]
async fn a_desktop_unlocks_its_vault_through_the_innatical_account() {
    let fake = Fake {
        account: Arc::new(Keys::generate().unwrap()),
        state: Arc::default(),
    };
    let innatical = Router::new()
        .route("/oauth2/device_authorization", post(device))
        .route("/oauth2/token", post(token))
        .route("/oauth2/userinfo", axum::routing::get(userinfo))
        .route("/os/desktop/account-key", post(account_key))
        .route("/os/desktop/vault-wraps", post(vault_wraps))
        .route("/os/desktop/vault-requests", post(vault_requests))
        .route("/os/desktop/vault-request", post(vault_request))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, innatical).await });

    let id = uuid::Uuid::new_v4().simple().to_string();
    let dir = PathBuf::from("/tmp").join(format!("innos-{}", &id[..12]));
    std::fs::create_dir_all(dir.join("reinstalled")).unwrap();
    let store = Store::open(&dir.join("innos.db")).await.unwrap();
    let ada = store
        .create_user("ada", "x", "admin")
        .await
        .unwrap()
        .unwrap();
    let cloud = Cloud::new(&url, None, store.clone()).unwrap();
    let vaults = Vaults::new(store.clone(), &dir);
    vaults.use_link(CloudLink::new(cloud.clone()));
    vaults.start().await.unwrap();
    let item = Item {
        name: "GitHub".into(),
        value: "ghp_desktop".into(),
        ..Default::default()
    };
    let secret = vaults.save(Which::Mine, &ada, None, item).await.unwrap();

    cloud.start_sign_in(&ada.id).await.unwrap();
    eventually(async || store.cloud_account(&ada.id).await.unwrap().is_some()).await;
    vaults.nudge();
    eventually(async || !fake.state.lock().unwrap().wraps.is_empty()).await;
    let sealed = fake.state.lock().unwrap().wraps[0].1.clone();
    assert!(!String::from_utf8_lossy(&sealed).contains("ghp_desktop"));

    let locked = Vaults::new(store.clone(), &dir.join("reinstalled"));
    locked.use_link(CloudLink::new(cloud.clone()));
    locked.start().await.unwrap();
    assert!(!locked.status(&ada).await.unwrap().vaults[0].unlocked);
    let url = locked.recover(Which::Mine, &ada).await.unwrap();
    assert!(url.starts_with("https://id.innatical.com/vault?request=r1#holder="));
    eventually(async || locked.status(&ada).await.unwrap().vaults[0].unlocked).await;
    assert_eq!(
        locked.get(Which::Mine, &ada, &secret).await.unwrap().value,
        "ghp_desktop"
    );

    locked.forget_account(&ada.id).await.unwrap();
    cloud.sign_out(&ada.id).await.unwrap();
    assert!(fake.state.lock().unwrap().wraps.is_empty());
}

#[tokio::test]
async fn signing_in_opens_the_keyring_and_app_secrets() {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let dir = PathBuf::from("/tmp").join(format!("innos-{}", &id[..12]));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("innos.db")).await.unwrap();
    let ada = store
        .create_user("ada", "x", "admin")
        .await
        .unwrap()
        .unwrap();
    let start = async || {
        let vaults = Vaults::new(store.clone(), &dir);
        vaults.seal_people();
        vaults.start().await.unwrap();
        vaults
    };
    let readable = async |vaults: &Vaults| {
        matches!(vaults.list(Which::Mine, &ada).await, Ok(list) if list.iter().any(|s| s.name == "GitHub"))
    };
    let item = Item {
        name: "GitHub".into(),
        value: "ghp_desktop".into(),
        ..Default::default()
    };

    let vaults = start().await;
    assert!(vaults.save(Which::Mine, &ada, None, item.clone()).await.is_err(), "no keyring yet");
    vaults.sign_in_keyring(&ada, "first password").await.unwrap();
    vaults.save(Which::Mine, &ada, None, item).await.unwrap();
    let ring = vaults.session_ring(&ada).unwrap();
    vaults.close_apps_vault(&ada.id).await.unwrap();
    assert!(!readable(&vaults).await, "signing out locks app secrets");
    assert!(vaults.session_ring(&ada).is_none());

    let restarted = start().await;
    assert!(!readable(&restarted).await, "nothing opens before sign-in");
    restarted.sign_in_keyring(&ada, "first password").await.unwrap();
    assert!(readable(&restarted).await);
    assert_eq!(restarted.session_ring(&ada), Some(ring));

    restarted.close_apps_vault(&ada.id).await.unwrap();
    restarted.sign_in_keyring(&ada, "second password").await.unwrap();
    assert!(restarted.session_ring(&ada).is_none());
    assert!(restarted.keyring(&ada).await.unwrap().changed);
    assert!(restarted.adopt_ring(&ada, [7; 32]).await.is_err());
    restarted.adopt_ring(&ada, ring).await.unwrap();
    assert!(!restarted.keyring(&ada).await.unwrap().changed);
    assert!(readable(&restarted).await);

    restarted.close_apps_vault(&ada.id).await.unwrap();
    restarted.sign_in_keyring(&ada, "second password").await.unwrap();
    assert_eq!(restarted.session_ring(&ada), Some(ring), "the new password opens it now");
    assert!(readable(&restarted).await);

    restarted.close_apps_vault(&ada.id).await.unwrap();
    assert_eq!(restarted.open_keyring(&ada, "second password").await.unwrap(), ring);
    restarted.close_apps_vault(&ada.id).await.unwrap();
    assert!(restarted.open_keyring(&ada, "third password").await.is_err());
    assert!(restarted.previous_password(&ada, "first password").await.is_err());
    assert_eq!(restarted.previous_password(&ada, "second password").await.unwrap(), ring);
    assert!(!restarted.keyring(&ada).await.unwrap().changed);

    std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
    let elsewhere = Vaults::new(store.clone(), &dir.join("elsewhere"));
    elsewhere.seal_people();
    elsewhere.start().await.unwrap();
    assert!(
        elsewhere.open_keyring(&ada, "second password").await.is_err(),
        "the password alone doesn't open it on another machine"
    );
}
