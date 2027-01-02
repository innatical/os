use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::State,
    http::HeaderMap,
    routing::{get, post},
};
use innos::{cloud::Cloud, store::Store};
use innos_desktop::companion::{Computer, Meetings};
use serde_json::{Value, json};

type Asked = Arc<Mutex<Vec<Value>>>;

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

async fn nearby(
    State(asked): State<Asked>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert_eq!(headers["authorization"], "Bearer access");
    asked.lock().unwrap().push(body);
    Json(json!({ "phones": [{ "key": "phone", "name": "iPhone" }] }))
}

#[tokio::test]
async fn innatical_is_asked_once_until_something_changes() {
    let asked = Asked::default();
    let innatical = Router::new()
        .route("/oauth2/device_authorization", post(device))
        .route("/oauth2/token", post(token))
        .route("/oauth2/userinfo", get(userinfo))
        .route("/oauth2/revoke", post(async || ()))
        .route("/os/desktop/nearby", post(nearby))
        .route("/os/desktop/nearby/sign-out", post(nearby))
        .with_state(asked.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, innatical).await });

    let id = uuid::Uuid::new_v4().simple().to_string();
    let dir = std::env::temp_dir().join(format!("innos-{}", &id[..12]));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("innos.db")).await.unwrap();
    let ada = store
        .create_user("ada", "x", "admin")
        .await
        .unwrap()
        .unwrap();
    let cloud = Cloud::new(&url, None, store.clone()).unwrap();
    let meetings = Meetings::default();
    let phones = async |name: &str, now: bool| {
        let computer = Computer {
            key: "computer".into(),
            name: name.into(),
            now,
        };
        meetings
            .phones(&cloud, &store, &ada.id, computer)
            .await
            .unwrap()
    };
    let times = || asked.lock().unwrap().len();

    assert_eq!(phones("laptop", true).await, None);
    assert_eq!(times(), 0);

    cloud.start_sign_in(&ada.id).await.unwrap();
    for _ in 0..80 {
        if store.cloud_account(&ada.id).await.unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let found = phones("laptop", false).await.unwrap().phones;
    assert_eq!(
        (found[0].key.as_str(), found[0].name.as_str()),
        ("phone", "iPhone")
    );
    assert!(phones("laptop", false).await.is_some());
    assert_eq!(times(), 1);
    phones("laptop", true).await;
    phones("desktop", false).await;
    let computer = |name: &str| json!({ "key": "computer", "name": name });
    assert_eq!(
        *asked.lock().unwrap(),
        [computer("laptop"), computer("laptop"), computer("desktop")]
    );

    cloud.sign_out_nearby(&ada.id, "phone").await.unwrap();
    assert_eq!(
        asked.lock().unwrap().pop().unwrap(),
        json!({ "key": "phone" })
    );

    cloud.sign_out(&ada.id).await.unwrap();
    assert_eq!(phones("desktop", false).await, None);
    assert_eq!(times(), 3);
    std::fs::remove_dir_all(&dir).unwrap();
}
