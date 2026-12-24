use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

use super::{
    Admin, AppState, May, needs,
    scope::{Sees, Somewhere},
};
use crate::{
    alerts::{self, Alert},
    copies::robot,
};
use innos::error::{AppError, Result};

const ASK_WAIT: Duration = Duration::from_secs(4);

pub(super) fn routes(api: Router<AppState>) -> Router<AppState> {
    api.route("/alerts", get(list))
        .route("/alerts/local", get(local))
        .route("/alerts/local/{id}/dismiss", post(dismiss_local))
        .route("/alerts/{server}/{id}/dismiss", post(dismiss))
        .route(
            "/alerts/webhook",
            get(webhook).put(set_webhook).delete(remove_webhook),
        )
        .route("/alerts/webhook/test", post(test_webhook))
        .route("/alerts/webhook/secret", post(rotate_secret))
}

#[derive(Serialize)]
struct Seen {
    #[serde(flatten)]
    alert: Alert,
    server_id: String,
    server_name: String,
}

#[derive(Serialize)]
struct Listed {
    alerts: Vec<Seen>,
    unreachable: Vec<String>,
}

async fn list(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::See>,
) -> Result<Json<Listed>> {
    let mut listed = everything(&state).await?;
    if let sees @ Sees::Some(..) = Sees::of(&state, &who).await {
        listed
            .alerts
            .retain(|seen| seen.alert.service.as_deref().is_some_and(|name| sees.service(name)));
    }
    Ok(Json(listed))
}

async fn everything(state: &AppState) -> Result<Listed> {
    let Some(view) = state.cluster.view().await? else {
        let alerts = state.services.alerts.list().await?;
        return Ok(Listed {
            alerts: alerts
                .into_iter()
                .map(|alert| Seen {
                    alert,
                    server_id: String::new(),
                    server_name: String::new(),
                })
                .collect(),
            unreachable: Vec::new(),
        });
    };
    let asked = view.servers.iter().map(|server| {
        let state = state.clone();
        async move {
            let found = if server.me {
                state.services.alerts.list().await
            } else {
                ask(&state, &server.id).await
            };
            (server.id.clone(), server.name.clone(), found)
        }
    });
    let mut listed = Listed {
        alerts: Vec::new(),
        unreachable: Vec::new(),
    };
    for (id, name, found) in futures_util::future::join_all(asked).await {
        match found {
            Ok(alerts) => listed.alerts.extend(alerts.into_iter().map(|alert| Seen {
                alert,
                server_id: id.clone(),
                server_name: name.clone(),
            })),
            Err(_) => listed.unreachable.push(name),
        }
    }
    listed.alerts.sort_by_key(|seen| {
        (
            seen.alert.resolved_at.is_some(),
            std::cmp::Reverse(seen.alert.raised_at),
        )
    });
    Ok(listed)
}

async fn ask(state: &AppState, server: &str) -> Result<Vec<Alert>> {
    let id = parse(server)?;
    let asked = async {
        let response = super::relayed(
            state,
            id,
            &robot(),
            local_client(),
            "GET",
            "/api/alerts/local".into(),
            None,
        )
        .await?;
        serde_json::from_value(super::relayed_json(response).await?).map_err(AppError::internal)
    };
    tokio::time::timeout(ASK_WAIT, asked)
        .await
        .map_err(|_| AppError::Api(StatusCode::BAD_GATEWAY, "server_unreachable"))?
}

fn parse(server: &str) -> Result<u64> {
    server
        .parse()
        .map_err(|_| AppError::Api(StatusCode::BAD_REQUEST, "invalid_server"))
}

fn local_client() -> std::net::SocketAddr {
    std::net::SocketAddr::from(([127, 0, 0, 1], 0))
}

async fn local(
    State(state): State<AppState>,
    _: May<needs::See>,
) -> Result<Json<Vec<Alert>>> {
    Ok(Json(state.services.alerts.list().await?))
}

async fn dismiss_local(
    State(state): State<AppState>,
    _: May<needs::Operate>,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.services.alerts.dismiss(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn dismiss(
    State(state): State<AppState>,
    _: May<needs::Operate>,
    Path((server, id)): Path<(String, String)>,
) -> Result<StatusCode> {
    let me = state.cluster.me().await;
    if server.is_empty() || server == "local" || me.is_some_and(|me| me.to_string() == server) {
        state.services.alerts.dismiss(&id).await?;
        return Ok(StatusCode::NO_CONTENT);
    }
    let path = format!("/api/alerts/local/{id}/dismiss");
    super::relayed(
        &state,
        parse(&server)?,
        &robot(),
        local_client(),
        "POST",
        path,
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct Webhook {
    url: Option<String>,
    signed: bool,
}

async fn webhook(State(state): State<AppState>, _: Admin) -> Result<Json<Webhook>> {
    let url = state.services.alerts.webhook().await?;
    let signed = url.is_some() && alerts::secret(&state).await.ok().flatten().is_some();
    Ok(Json(Webhook { url, signed }))
}

#[derive(Serialize)]
struct Secret {
    secret: Option<String>,
}

#[derive(Deserialize)]
struct SetWebhook {
    url: String,
}

async fn set_webhook(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<SetWebhook>,
) -> Result<Json<Secret>> {
    alerts::valid_webhook(body.url.trim())?;
    let secret = match alerts::secret(&state).await? {
        Some(_) => None,
        None => Some(alerts::rotate_secret(&state).await?),
    };
    state.services.alerts.set_webhook(Some(body.url.trim())).await?;
    Ok(Json(Secret { secret }))
}

async fn remove_webhook(State(state): State<AppState>, _: Admin) -> Result<StatusCode> {
    state.services.alerts.set_webhook(None).await?;
    if let Err(error) = alerts::forget_secret(&state).await {
        tracing::warn!(%error, "forgetting the webhook signing secret");
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn rotate_secret(State(state): State<AppState>, _: Admin) -> Result<Json<Secret>> {
    if state.services.alerts.webhook().await?.is_none() {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "no_webhook"));
    }
    Ok(Json(Secret {
        secret: Some(alerts::rotate_secret(&state).await?),
    }))
}

#[derive(Deserialize)]
struct TestWebhook {
    url: Option<String>,
}

async fn test_webhook(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<TestWebhook>,
) -> Result<StatusCode> {
    let url = match body.url {
        Some(url) => url.trim().to_owned(),
        None => state
            .services
            .alerts
            .webhook()
            .await?
            .ok_or(AppError::Api(StatusCode::BAD_REQUEST, "no_webhook"))?,
    };
    alerts::valid_webhook(&url)?;
    alerts::test_webhook(&state, &url)
        .await
        .map_err(|error| AppError::Failed {
            status: StatusCode::BAD_GATEWAY,
            code: "webhook_failed",
            detail: error.to_string(),
            shown: true,
        })?;
    Ok(StatusCode::NO_CONTENT)
}
