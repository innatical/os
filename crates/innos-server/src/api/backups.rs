use std::collections::BTreeMap;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Admin, AppState};
use crate::store::BackupTarget;
use crate::store::Hosting as _;
use crate::services::policies::Policies as _;
use crate::{
    services::{BackupKind, RemoteBackup, policy::Policy},
    offsite::{self, ACCESS_KEY, BACKUP_KEY, Remote, SECRET_KEY, seal},
};
use innos::{
    error::{AppError, Result},
};

pub(super) fn routes(api: Router<AppState>) -> Router<AppState> {
    api.route("/backups/policy", get(policy).put(set_policy))
        .route("/services/{name}/backups/policy", put(set_service_policy))
        .route(
            "/backups/offsite",
            get(offsite_view).put(connect).delete(disconnect),
        )
        .route("/backups/offsite/recovery-key", get(recovery_key))
        .route("/backups/offsite/backups", get(remote_backups))
        .route("/backups/offsite/restore", post(restore))
        .route("/backups/offsite/restore-all", post(restore_all))
}

fn bad(code: &'static str) -> AppError {
    AppError::Api(StatusCode::BAD_REQUEST, code)
}

fn failed(error: String) -> AppError {
    crate::failed::compose(error)
}

async fn policy_json(state: &AppState) -> Result<Json<Value>> {
    let store = state.services.store();
    Ok(Json(json!({
        "policy": store.backup_policy().await?,
        "services": store.service_backup_policies().await?,
    })))
}

async fn policy(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    policy_json(&state).await
}

async fn set_policy(
    State(state): State<AppState>,
    _: Admin,
    Json(policy): Json<Policy>,
) -> Result<Json<Value>> {
    if !policy.valid() {
        return Err(bad("invalid_policy"));
    }
    state.services.store().set_backup_policy(&policy).await?;
    policy_json(&state).await
}

async fn set_service_policy(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Json(policy): Json<Option<Policy>>,
) -> Result<Json<Value>> {
    if !crate::services::valid_name(&name) || policy.is_some_and(|p| !p.valid()) {
        return Err(bad("invalid_policy"));
    }
    let store = state.services.store();
    if store.service_backup_policies().await?.get(&name).is_some_and(|p| p.deployed) {
        return Err(AppError::Api(StatusCode::CONFLICT, "backups_from_deploy_file"));
    }
    let policy = policy.map(|policy| Policy { deployed: false, ..policy });
    store.set_service_backup_policy(&name, policy.as_ref()).await?;
    policy_json(&state).await
}

async fn offsite_view(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    let target = state.services.backup_target().await?;
    let has = |name: &'static str| {
        let state = state.clone();
        async move {
            state
                .vaults
                .server_secret(name)
                .await
                .ok()
                .flatten()
                .is_some()
        }
    };
    Ok(Json(json!({
        "target": target,
        "has_access_keys": has(ACCESS_KEY).await && has(SECRET_KEY).await,
        "has_backup_key": has(BACKUP_KEY).await,
        "status": state.services.offsite.status(),
    })))
}

#[derive(Deserialize)]
struct Connect {
    endpoint: String,
    region: String,
    bucket: String,
    #[serde(default)]
    prefix: String,
    #[serde(default)]
    path_style: bool,
    #[serde(default)]
    access_key: Option<String>,
    #[serde(default)]
    secret_key: Option<String>,
    #[serde(default)]
    recovery_key: Option<String>,
}

async fn connect(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Connect>,
) -> Result<Json<Value>> {
    let target = BackupTarget {
        endpoint: body.endpoint.trim().trim_end_matches('/').to_owned(),
        region: body.region.trim().to_owned(),
        bucket: body.bucket.trim().to_owned(),
        prefix: offsite::prefix(&body.prefix),
        path_style: body.path_style,
    };
    if !target.endpoint.starts_with("https://") && !target.endpoint.starts_with("http://") {
        return Err(bad("invalid_endpoint"));
    }
    if target.region.is_empty() || target.bucket.is_empty() {
        return Err(bad("invalid_bucket"));
    }
    let secret = |name: &'static str| {
        let state = state.clone();
        async move {
            state
                .vaults
                .server_secret(name)
                .await
                .map_err(|_| AppError::Api(StatusCode::CONFLICT, "vault_locked"))
        }
    };
    let access = match body.access_key.filter(|k| !k.trim().is_empty()) {
        Some(key) => key.trim().to_owned(),
        None => secret(ACCESS_KEY)
            .await?
            .ok_or(bad("missing_access_keys"))?,
    };
    let secret_key = match body.secret_key.filter(|k| !k.trim().is_empty()) {
        Some(key) => key.trim().to_owned(),
        None => secret(SECRET_KEY)
            .await?
            .ok_or(bad("missing_access_keys"))?,
    };
    let (master, created) = match body.recovery_key.filter(|k| !k.trim().is_empty()) {
        Some(text) => (seal::parse_recovery(&text).map_err(failed)?, false),
        None => match secret(BACKUP_KEY).await? {
            Some(text) => (seal::parse_recovery(&text).map_err(failed)?, false),
            None => (seal::random_master(), true),
        },
    };
    let remote = Remote::new(&target, &access, &secret_key, &master);
    remote.check().await.map_err(failed)?;
    offsite::save(&state, &target, &access, &secret_key, &master).await?;
    Ok(Json(json!({
        "recovery_key": created.then(|| seal::recovery_text(&master)),
    })))
}

async fn disconnect(State(state): State<AppState>, _: Admin) -> Result<StatusCode> {
    state.services.store().set_backup_target(None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn recovery_key(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    let key = state
        .vaults
        .server_secret(BACKUP_KEY)
        .await
        .map_err(|_| AppError::Api(StatusCode::CONFLICT, "vault_locked"))?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_backup_key"))?;
    Ok(Json(json!({ "recovery_key": key })))
}

async fn connected(state: &AppState) -> Result<Remote> {
    offsite::remote(state)
        .await
        .map_err(failed)?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_bucket"))
}

async fn remote_backups(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    let remote = connected(&state).await?;
    let backups = state.services.offsite_backups(&remote).await.map_err(failed)?;
    let mut services: BTreeMap<String, Vec<&RemoteBackup>> = BTreeMap::new();
    for backup in &backups {
        services.entry(backup.service.clone()).or_default().push(backup);
    }
    let installed: Vec<String> = state
        .services
        .list()
        .await?
        .into_iter()
        .map(|a| a.name().to_owned())
        .collect();
    let mut listed = Vec::new();
    for (service, backups) in services {
        let window = state.services.offsite_window(&remote, &service).await;
        listed.push(json!({
            "service": service,
            "installed": installed.contains(&service),
            "backups": backups,
            "rewind": window.map(|(from, to)| json!({ "from": from, "to": to })),
        }));
    }
    Ok(Json(json!({ "services": listed })))
}

#[derive(Deserialize)]
struct Restore {
    service: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    at: Option<u64>,
}

async fn restore_one(state: &AppState, remote: Remote, service: String, body: Restore) -> Result<()> {
    let installed = state.services.exists(&service).await;
    let base = match (&body.id, body.at) {
        (Some(id), _) => Some(id.clone()),
        (None, Some(at)) if !installed => state
            .services
            .newest_offsite_base(&remote, &service, at)
            .await
            .map(|b| b.id),
        (None, Some(_)) => None,
        (None, None) => state
            .services
            .offsite_backups(&remote)
            .await
            .map_err(failed)?
            .into_iter()
            .filter(|b| b.service == service)
            .max_by_key(|b| b.created_at)
            .map(|b| b.id),
    };
    if let Some(id) = base {
        let job = state.services.begin(&service, "restore")?;
        state.services.restore_offsite(job, &remote, &service, &id).await?;
    }
    if let (None, Some(at)) = (&body.id, body.at)
        && state.services.database(&service).await.is_some_and(|d| d.rewinds())
    {
        let job = state.services.begin(&service, "restore")?;
        state.services.rewind(job, &service, at, Some(remote)).await?;
    }
    Ok(())
}

async fn restore(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Restore>,
) -> Result<StatusCode> {
    if !crate::services::valid_name(&body.service) {
        return Err(bad("invalid_name"));
    }
    super::server::takes_writes(&state, &body.service).await?;
    let remote = connected(&state).await?;
    let service = body.service.clone();
    tokio::spawn(async move {
        if let Err(error) = restore_one(&state, remote, service, body).await {
            tracing::warn!(%error, "restoring from the bucket");
        }
    });
    Ok(StatusCode::ACCEPTED)
}

async fn restore_all(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    let remote = connected(&state).await?;
    let backups = state.services.offsite_backups(&remote).await.map_err(failed)?;
    let mut newest: BTreeMap<String, RemoteBackup> = BTreeMap::new();
    for backup in backups {
        if !matches!(backup.kind, BackupKind::Scheduled | BackupKind::Manual) {
            continue;
        }
        let newer = newest
            .get(&backup.service)
            .is_none_or(|b| b.created_at < backup.created_at);
        if newer {
            newest.insert(backup.service.clone(), backup);
        }
    }
    let mut chosen = Vec::new();
    for service in newest.keys() {
        if !state.services.exists(service).await {
            chosen.push(service.clone());
        }
    }
    let services = chosen.clone();
    tokio::spawn(async move {
        for service in chosen {
            let Ok(remote) = connected(&state).await else {
                return;
            };
            let body = Restore {
                service: service.clone(),
                id: newest.get(&service).map(|b| b.id.clone()),
                at: None,
            };
            if let Err(error) = restore_one(&state, remote, service.clone(), body).await {
                tracing::warn!(%error, service, "restoring from the bucket");
            }
        }
    });
    Ok(Json(json!({ "services": services })))
}
