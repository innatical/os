use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::Value;

use super::{AppState, May, needs};
use crate::{
    cluster::MaintenanceChange,
    fleet,
    packages::{Choice, View, overview, set_schedule},
};
use innos::error::{AppError, Result};

use innos::store::UpdateSchedule;

pub(super) fn routes(api: Router<AppState>) -> Router<AppState> {
    api.route("/system/packages", get(packages))
        .route("/system/packages/check", post(check))
        .route("/system/packages/apply", post(apply))
        .route("/system/packages/reboot", post(reboot))
        .route("/system/updates", get(updates))
        .route("/system/updates/schedule", put(schedule))
        .route("/system/updates/now", post(now))
        .route("/system/updates/resume", post(resume))
        .route("/cluster/update", get(fleet_view).post(fleet_start).delete(fleet_cancel))
        .route("/cluster/update/resume", post(fleet_resume))
        .route("/cluster/update/channel", put(fleet_channel))
}

#[derive(Deserialize)]
struct FleetQuery {
    #[serde(default)]
    check: bool,
}

async fn fleet_view(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Query(query): Query<FleetQuery>,
) -> Result<Json<Value>> {
    Ok(Json(fleet::overview(&state, query.check).await?))
}

#[derive(Deserialize)]
struct FleetStart {
    #[serde(default)]
    version: Option<String>,
}

async fn fleet_start(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Json(body): Json<FleetStart>,
) -> Result<Json<Value>> {
    fleet::start(&state, body.version).await?;
    Ok(Json(fleet::overview(&state, false).await?))
}

async fn fleet_cancel(State(state): State<AppState>, _: May<needs::Servers>) -> Result<Json<Value>> {
    fleet::cancel(&state).await?;
    Ok(Json(fleet::overview(&state, false).await?))
}

async fn fleet_resume(State(state): State<AppState>, _: May<needs::Servers>) -> Result<Json<Value>> {
    fleet::resume(&state).await?;
    Ok(Json(fleet::overview(&state, false).await?))
}

#[derive(Deserialize)]
struct FleetChannel {
    channel: String,
}

async fn fleet_channel(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Json(body): Json<FleetChannel>,
) -> Result<Json<Value>> {
    fleet::set_channel(&state, &body.channel).await?;
    Ok(Json(fleet::overview(&state, true).await?))
}

fn failed(error: String) -> AppError {
    AppError::Internal(error)
}

async fn packages(State(state): State<AppState>, _: May<needs::Servers>) -> Json<View> {
    Json(state.packages.view())
}

async fn check(State(state): State<AppState>, _: May<needs::Servers>) -> Result<Json<View>> {
    if !state.packages.supported() {
        return Err(AppError::Api(StatusCode::CONFLICT, "packages_unsupported"));
    }
    state.packages.check().await.map_err(failed)?;
    Ok(Json(state.packages.view()))
}

#[derive(Deserialize)]
struct Apply {
    #[serde(default)]
    security_only: Option<bool>,
    #[serde(default)]
    ready_before: Option<u64>,
    #[serde(default)]
    fix: bool,
}

async fn apply(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Json(body): Json<Apply>,
) -> Result<Json<View>> {
    if !state.packages.supported() {
        return Err(AppError::Api(StatusCode::CONFLICT, "packages_unsupported"));
    }
    let security_only = match body.security_only {
        Some(only) => only,
        None => state.packages.schedule().await?.security_only,
    };
    let choice = Choice {
        security_only,
        ready_before: body.ready_before,
        fix: body.fix,
    };
    state.packages.apply(choice).await.map_err(failed)?;
    Ok(Json(state.packages.view()))
}

async fn reboot(State(state): State<AppState>, _: May<needs::Servers>) -> Result<StatusCode> {
    if !innos::power::managed() {
        return Err(AppError::Api(StatusCode::CONFLICT, "power_unmanaged"));
    }
    let server = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if let Err(error) = server.packages.reboot() {
            tracing::warn!(error, "restarting after system updates");
        }
    });
    Ok(StatusCode::ACCEPTED)
}

async fn updates(State(state): State<AppState>, _: May<needs::Servers>) -> Result<Json<Value>> {
    Ok(Json(overview(&state).await?))
}

async fn schedule(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Json(body): Json<UpdateSchedule>,
) -> Result<Json<Value>> {
    Ok(Json(set_schedule(&state, body).await?))
}

async fn now(State(state): State<AppState>, _: May<needs::Servers>) -> Result<Json<Value>> {
    if state.cluster.in_cluster() {
        state
            .cluster
            .maintenance_change(MaintenanceChange::Resume)
            .await?;
        state
            .cluster
            .maintenance_change(MaintenanceChange::Now(true))
            .await?;
    } else {
        state
            .packages
            .now
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(Json(overview(&state).await?))
}

async fn resume(State(state): State<AppState>, _: May<needs::Servers>) -> Result<Json<Value>> {
    state
        .cluster
        .maintenance_change(MaintenanceChange::Resume)
        .await?;
    Ok(Json(overview(&state).await?))
}
