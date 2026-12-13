use std::sync::Arc;

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use innos::{
    api::{Admin, AppState, Boxed, Role, Server, Standing},
    edition::{self, Edition},
    error::Result,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub struct Desktop;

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
