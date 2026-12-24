use aws_lc_rs::constant_time::verify_slices_are_equal;
use axum::{
    Json, Router,
    extract::{FromRequestParts, State},
    http::{HeaderValue, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;

use super::{Admin, AppState, May, needs};
use crate::metrics::{self, Sample, TOKEN};
use innos::error::{AppError, Result};

pub(super) fn routes(api: Router<AppState>) -> Router<AppState> {
    api.route("/metrics/local", get(local))
        .route("/metrics/token", get(token).post(rotate_token))
}

pub(super) fn scrape_routes(root: Router<AppState>) -> Router<AppState> {
    root.route("/metrics", get(scrape_here))
        .route("/metrics/cluster", get(scrape_cluster))
}

pub struct Scrape;

impl FromRequestParts<AppState> for Scrape {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        let sent = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let Some(sent) = metrics::scrape_token(sent) else {
            return May::<needs::See>::from_request_parts(parts, state)
                .await
                .map(|_| Self);
        };
        let saved = state
            .vaults
            .server_secret(TOKEN)
            .await
            .map_err(|_| AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "vault_locked"))?;
        match saved {
            Some(saved) if verify_slices_are_equal(saved.as_bytes(), sent.as_bytes()).is_ok() => Ok(Self),
            _ => Err(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated")),
        }
    }
}

fn exposition(samples: &[Sample]) -> Response {
    let mut response = metrics::render(samples).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn scrape_here(State(state): State<AppState>, _: Scrape) -> Response {
    exposition(&metrics::local(&state).await)
}

async fn scrape_cluster(State(state): State<AppState>, _: Scrape) -> Response {
    exposition(&metrics::cluster_wide(&state).await)
}

async fn local(State(state): State<AppState>, _: May<needs::See>) -> Json<Vec<Sample>> {
    Json(metrics::local(&state).await)
}

#[derive(Serialize)]
struct Token {
    token: String,
}

fn locked(_: AppError) -> AppError {
    AppError::Api(StatusCode::CONFLICT, "vault_locked")
}

async fn save(state: &AppState) -> Result<String> {
    let token = metrics::new_token()?;
    state
        .vaults
        .set_secret_in(innos::vault::SERVER, "", TOKEN, &token)
        .await?;
    Ok(token)
}

async fn token(State(state): State<AppState>, _: Admin) -> Result<Json<Token>> {
    let token = match state.vaults.server_secret(TOKEN).await.map_err(locked)? {
        Some(token) => token,
        None => save(&state).await?,
    };
    Ok(Json(Token { token }))
}

async fn rotate_token(State(state): State<AppState>, _: Admin) -> Result<Json<Token>> {
    Ok(Json(Token {
        token: save(&state).await?,
    }))
}
