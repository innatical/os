use std::collections::BTreeMap;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::Value;

use super::{
    Admin, AppState, May, needs,
    scope::{On, Sees, Somewhere},
};
use crate::deploy::{
    Container, Reading,
    jobs::{self, Overlap},
};
use innos::error::{AppError, Result};

pub(super) fn routes(api: Router<AppState>) -> Router<AppState> {
    api.route("/deploy/jobs", get(list))
        .route("/deploy/jobs/{job}/run", post(run_now))
        .route("/deploy/runs", post(start))
        .route("/deploy/runs/{id}", get(status).delete(remove))
        .route("/deploy/runs/{id}/stop", post(stop))
}

async fn deployed(state: &AppState) -> Result<(Reading, crate::cluster::DeployState)> {
    let deploy = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    Ok((state.cluster.read_deploy(&deploy), deploy))
}

async fn list(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::See>,
) -> Result<Json<Value>> {
    let (reading, deploy) = deployed(&state).await?;
    let spec = reading.or_default();
    let view = jobs::view(&spec, &deploy, innos::now());
    Ok(Json(Sees::of(&state, &who).await.jobs(view)))
}

async fn run_now(
    State(state): State<AppState>,
    _: On<needs::Operate>,
    Path(job): Path<String>,
) -> Result<Json<jobs::Run>> {
    let (reading, deploy) = deployed(&state).await?;
    if !reading.is_current() {
        return Err(crate::failed::unreadable());
    }
    let spec = reading.or_default();
    let wanted = spec
        .jobs
        .get(&job)
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "job_not_found"))?;
    let running = deploy
        .jobs
        .get(&job)
        .is_some_and(|kept| kept.runs.iter().any(|r| !r.status.finished()));
    if running && wanted.overlap == Overlap::Forbid && !wanted.queues() {
        return Err(AppError::Api(StatusCode::CONFLICT, "job_running"));
    }
    let key = match wanted.before.is_empty() {
        true => None,
        false => crate::deploy::run::current(&state)
            .await?
            .and_then(|now| jobs::current_key(&now, &job)),
    };
    Ok(Json(jobs::fire(&state, &job, wanted, None, key).await?))
}

#[derive(Deserialize)]
struct RepoRef {
    repo: crate::deploy::git::Repo,
    commit: String,
}

#[derive(Deserialize)]
struct Start {
    id: String,
    job: String,
    container: Container,
    repo: Option<RepoRef>,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

async fn start(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Start>,
) -> Result<StatusCode> {
    super::server::checked_secrets(&body.secrets)?;
    if !body.container.problems().is_empty() {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_job"));
    }
    if body.container.from_repo() && body.repo.is_none() {
        return Err(crate::failed::git(
            "this job is built from the repository, but no repository was sent".into(),
        ));
    }
    crate::kept::hold(&state, &body.job, &body.container, &body.secrets).await?;
    let (build, cut) = (body.container.build.is_some(), body.container.cut);
    let (id, job) = (body.id.clone(), body.job.clone());
    let node = state.clone();
    let compose = async move {
        let checkout = match &body.repo {
            Some(repo) if body.container.from_repo() => {
                let git = crate::deploy::git::Git::new(&node.services, &node.data_dir);
                Some(git.checkout(&repo.repo, &repo.commit).await?)
            }
            _ => None,
        };
        let network = crate::services::network_of(&body.job, cut);
        body.container
            .job_compose(
                &body.job,
                &network,
                checkout.as_deref(),
                &body.secrets,
                &body.env,
            )
            .await
            .map_err(crate::failed::git)
    };
    state.services.start_run(&id, &job, build, cut, compose).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn status(
    State(state): State<AppState>,
    _: May<needs::See>,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    Ok(Json(state.services.run_status(&id).await?))
}

async fn stop(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.services.stop_run(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.services.remove_run(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}
