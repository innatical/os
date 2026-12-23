use std::sync::{Arc, Mutex};

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use innos::{
    api::{Admin, AppState, Boxed, Role, Server, Standing},
    edition::{self, Edition},
    error::Result,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::disk;

#[derive(Default)]
pub struct Desktop {
    disk_password: Mutex<Option<String>>,
}

impl Desktop {
    pub fn new() -> Self {
        Self {
            disk_password: Mutex::new(disk::take_typed()),
        }
    }
}

impl Role for Desktop {
    fn server(&self) -> bool {
        false
    }

    fn standing<'a>(&'a self, server: &'a Server, _: bool) -> Boxed<'a, Standing> {
        Box::pin(async move {
            Standing {
                cloud_url: None,
                edition: edition::load(&server.data_dir),
                cluster: None,
            }
        })
    }

    fn disk_password(&self) -> Option<String> {
        self.disk_password.lock().unwrap().clone()
    }

    fn forget_disk_password(&self) {
        *self.disk_password.lock().unwrap() = None;
    }

    fn set_disk_password<'a>(&'a self, user: &'a str, password: Option<&'a str>) -> Boxed<'a, Result<()>> {
        Box::pin(disk::sync(json!({ "user": user, "password": password })))
    }

    fn keyboard_changed(&self) -> Boxed<'_, Result<()>> {
        Box::pin(disk::sync(json!({})))
    }
}

pub fn routes(server: Arc<Server>) -> Router {
    Router::new()
        .route("/edition", get(current).put(choose))
        .with_state(server)
}

async fn current(State(state): State<AppState>, _: Admin) -> Json<Value> {
    Json(json!({ "edition": edition::load(&state.data_dir) }))
}

#[derive(Deserialize)]
struct Choice {
    edition: Edition,
}

async fn choose(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Choice>,
) -> Result<StatusCode> {
    edition::save(&state.data_dir, body.edition)?;
    Ok(StatusCode::NO_CONTENT)
}
