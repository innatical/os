use axum::routing::any;

use super::*;

pub(super) fn setup_routes(api: Router<AppState>) -> Router<AppState> {
    api
        .route("/setup/local", post(setup_local))
        .route("/setup/cloud", get(setup_view).post(setup_pair))
        .route("/setup/cloud/confirm", post(setup_confirm))
        .route("/setup/cloud/cancel", post(setup_cancel))
        .route("/setup/cloud/unlink", post(setup_unlink))
        .route("/setup/cluster/join", post(setup_join_cluster))
}

pub(super) fn routes(api: Router<AppState>) -> Router<AppState> {
    api
        .route("/containers", get(containers))
        .route("/store", get(store))
        .route("/remote", get(remote).delete(unlink))
        .route("/remote/pair", post(pair))
        .route("/remote/confirm", post(confirm_pairing))
        .route("/remote/access", put(set_remote_access))
        .route("/remote/local", put(set_local))
        .route("/remote/cancel", post(cancel_pairing))
        .route("/apps", get(list_apps).post(install_app))
        .route("/found", get(list_found))
        .route("/found/{project}/import", post(import_found))
        .route("/jobs", get(jobs))
        .route("/apps/{name}", delete(remove_app))
        .route("/apps/{name}/export", post(export_app))
        .route("/apps/{name}/move-here", post(move_app_here))
        .route("/apps/{name}/backups/{id}/files", get(backup_files))
        .route("/apps/{name}/backups/{id}/files/{file}", get(backup_file))
        .route("/backups/chunks/{chunk}", get(backup_chunk))
        .route("/backups/receive", post(receive_backup))
        .route("/backups/copies", get(backup_copies).put(set_backup_copies))
        .route("/apps/{name}/access", put(set_app_access))
        .route("/apps/{name}/embed", post(embed_app))
        .route("/apps/{name}/version", put(change_version))
        .route("/apps/{name}/settings", put(change_settings))
        .route("/apps/{name}/domain", put(change_domain))
        .route("/sites/entry", get(site_entries).post(set_up_site_entry))
        .route("/apps/{name}/deploy", put(redeploy_app))
        .route("/deploy/checkout", post(deploy_checkout))
        .route("/edition", get(edition).put(set_edition))
        .route("/servers", get(list_servers))
        .route("/folders", get(list_folders).post(replicate_folder))
        .route("/folders/status", get(folder_status))
        .route("/folders/{id}", put(change_folder).delete(stop_replicating))
        .route("/servers/{server}/{*rest}", any(relay_to_server))
        .route(
            "/cluster",
            get(cluster).post(create_cluster).put(rename_cluster),
        )
        .route("/cluster/join", post(join_cluster))
        .route("/cluster/recover", post(recover_cluster))
        .route("/cluster/leave", post(leave_cluster))
        .route("/cluster/primary", put(set_primary))
        .route(
            "/cluster/token",
            get(cluster_token).post(rotate_cluster_token),
        )
        .route("/cluster/servers", post(add_cluster_server))
        .route("/cluster/servers/{id}", delete(remove_cluster_server))
        .route("/dev/deploy", get(dev_deployment).put(dev_apply_deploy))
        .route("/dev/deploy/plan", post(dev_plan_deploy))
        .route(
            "/deploy",
            get(deployment).put(apply_deploy).delete(stop_deploy),
        )
        .route("/deploy/plan", post(plan_deploy))
        .route("/deploy/activity", get(deploy_activity))
        .route("/deploy/git", put(connect_git).delete(disconnect_git))
        .route("/deploy/key", post(deploy_key))
        .route("/deploy/pull", post(pull_deploy))
        .route("/apps/{name}/stats", get(app_stats))
        .route("/apps/{name}/logs", get(app_logs))
        .route("/apps/{name}/mesh", get(app_mesh_ports))
        .route("/apps/{name}/database", get(app_database))
        .route("/apps/{name}/database/query", post(app_database_query))
        .route("/apps/{name}/database/tables", get(app_database_tables))
        .route(
            "/apps/{name}/database/rewind",
            get(app_rewind_window).post(app_rewind),
        )
        .route(
            "/apps/{name}/database/accounts",
            post(app_database_accounts),
        )
        .route("/apps/{name}/database/{action}", post(app_database_role))
        .route("/deploy/databases/{name}/switch", post(switch_writer))
        .route(
            "/deploy/databases/{name}/connection",
            get(database_connection),
        )
        .route("/deploy/rollback", post(rollback_deploy))
        .route("/deploy/approve", post(approve_deploy))
        .route("/deploy/skip", post(skip_deploy))
        .route("/deploy/resume", post(resume_deploy))
        .route("/deploy/settings", put(deploy_settings))
        .route(
            "/deploy/services/{app}/secrets/{name}",
            put(set_service_secret).delete(delete_service_secret),
        )
        .route("/deploy/services/{app}/vault", delete(forget_service_vault))
        .route("/deploy/move-now", post(move_now))
        .route("/deploy/tunnel", put(set_tunnel).delete(remove_tunnel))
        .route("/deploy/certificates/retry", post(retry_certificates))
        .route("/cluster/servers/{id}/entry", put(set_entry))
        .route("/entry/status", get(entry_status))
        .route("/backups", get(list_backups))
        .route(
            "/backups/schedule",
            get(backup_schedule).put(set_backup_schedule),
        )
        .route("/apps/{name}/backups", post(back_up_app))
        .route("/apps/{name}/backups/{id}", delete(delete_backup))
        .route("/apps/{name}/backups/{id}/restore", post(restore_backup))
        .route("/apps/{name}/{action}", post(app_action))
        .route("/files/import", post(import_files))
        .route(
            "/files/passwords",
            get(file_passwords).post(create_file_password),
        )
        .route("/files/passwords/{id}", delete(delete_file_password))
}

pub(super) fn dav(router: Router<AppState>) -> Router<AppState> {
    router
        .route(dav::PREFIX, any(dav_route))
        .route(&format!("{}/", dav::PREFIX), any(dav_route))
        .route(&format!("{}/{{*path}}", dav::PREFIX), any(dav_route))
}

async fn dav_route(
    State(state): State<AppState>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    dav::handle(state, client, request).await
}

async fn setup_local(State(state): State<AppState>, _: SetupCode) -> Result<StatusCode> {
    state.remote.cancel().await?;
    state.remote.unlink().await?;
    state.auth.choose_local().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn setup_view(State(state): State<AppState>, _: SetupCode) -> Result<Json<View>> {
    Ok(Json(state.remote.view().await?))
}

async fn setup_pair(State(state): State<AppState>, _: SetupCode) -> Result<Json<View>> {
    to_completion(async move {
        state.remote.start().await?;
        Ok(Json(state.remote.view().await?))
    })
    .await
}

async fn setup_confirm(
    State(state): State<AppState>,
    _: SetupCode,
    Json(body): Json<ConfirmPairing>,
) -> Result<StatusCode> {
    to_completion(async move {
        state.remote.confirm(&body.account_id).await?;
        state.remote.set_access(true).await
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn setup_cancel(State(state): State<AppState>, _: SetupCode) -> Result<StatusCode> {
    to_completion(async move { state.remote.cancel().await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn setup_unlink(State(state): State<AppState>, _: SetupCode) -> Result<StatusCode> {
    to_completion(async move {
        state.remote.cancel().await?;
        state.remote.unlink().await
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn containers(State(state): State<AppState>, _: Admin) -> Result<Json<Vec<Container>>> {
    Ok(Json(state.docker.containers().await?))
}

async fn store(State(state): State<AppState>, _: SignedIn) -> Result<Response> {
    let apps = state.cloud.store().await?;
    let headers = [(header::CONTENT_TYPE, "application/json")];
    Ok((headers, apps).into_response())
}

async fn remote(State(state): State<AppState>, _: SignedIn) -> Result<Json<View>> {
    Ok(Json(state.remote.view().await?))
}

async fn pair(State(state): State<AppState>, _: Admin) -> Result<Json<View>> {
    to_completion(async move {
        state.remote.start().await?;
        Ok(Json(state.remote.view().await?))
    })
    .await
}

#[derive(Deserialize)]
struct ConfirmPairing {
    account_id: String,
}

async fn confirm_pairing(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<ConfirmPairing>,
) -> Result<StatusCode> {
    to_completion(async move { state.remote.confirm(&body.account_id).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel_pairing(State(state): State<AppState>, _: Admin) -> Result<StatusCode> {
    to_completion(async move { state.remote.cancel().await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct RemoteAccess {
    on: bool,
}

async fn set_remote_access(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<RemoteAccess>,
) -> Result<StatusCode> {
    state.remote.set_access(body.on).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_local(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<RemoteAccess>,
) -> Result<StatusCode> {
    state.remote.set_local(body.on).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct SetAppAccess {
    port: Option<u16>,
    public: bool,
    local: bool,
    #[serde(default)]
    embed: bool,
}

async fn set_app_access(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Json(body): Json<SetAppAccess>,
) -> Result<StatusCode> {
    let access = AppAccess {
        name,
        port: body.port,
        public: body.public,
        local: body.local,
        embed: body.embed,
        screen: None,
    };
    to_completion(async move { state.apps.set_access(access).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn embed_app(
    State(state): State<AppState>,
    _: SignedIn,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let url = state.embeds.url(&name, host).await?;
    Ok(Json(json!({ "url": url })))
}

async fn unlink(State(state): State<AppState>, _: Admin) -> Result<StatusCode> {
    to_completion(async move { state.remote.unlink().await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_apps(State(state): State<AppState>, _: SignedIn) -> Result<Json<Vec<App>>> {
    let mut apps = state.apps.list().await?;
    let me = state.cluster.me().await;
    let sites = state
        .cluster
        .traffic_state()
        .await
        .map(|t| t.sites)
        .unwrap_or_default();
    for app in &mut apps {
        app.domain = sites
            .iter()
            .find(|(_, site)| Some(site.server) == me && site.app == app.name())
            .map(|(domain, _)| domain.clone());
    }
    Ok(Json(apps))
}

#[derive(Deserialize)]
struct Install {
    name: String,
    #[serde(default)]
    compose: String,
    #[serde(default)]
    deploy: Option<DeployInstall>,
    #[serde(default)]
    local: bool,
    #[serde(default)]
    embed: bool,
    screen: Option<Screen>,
    version: Option<String>,
    digest: Option<String>,
    timezone: Option<String>,
    web_port: Option<u16>,
    #[serde(default)]
    settings: BTreeMap<String, String>,
    domain: Option<String>,
}

fn checked(settings: BTreeMap<String, String>) -> Result<BTreeMap<String, String>> {
    if settings.len() > 50
        || settings
            .iter()
            .any(|(name, value)| !template::valid_setting(name, value))
    {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_setting"));
    }
    Ok(settings)
}

fn pinned(version: &str, digest: Option<String>, compose: &str) -> Result<String> {
    if !template::valid_version(version) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_version"));
    }
    let digest = digest.filter(|d| !d.is_empty());
    match digest {
        None if compose.contains("dockerfile_inline") => Ok(version.to_owned()),
        Some(digest) if template::valid_digest(&digest) => Ok(template::pinned(version, &digest)),
        _ => Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_digest")),
    }
}

fn from_store(body: &mut Install) -> Result<Option<FromStore>> {
    let Some(version) = body.version.take() else {
        return Ok(None);
    };
    let version = pinned(&version, body.digest.take(), &body.compose)?;
    Ok(Some(FromStore {
        version,
        timezone: body.timezone.take().unwrap_or_default(),
        web_port: body.web_port.filter(|port| *port > 0),
        settings: checked(std::mem::take(&mut body.settings))?,
        domain: body.domain.clone(),
    }))
}

#[derive(Deserialize)]
struct ChangeVersion {
    compose: String,
    version: String,
    digest: Option<String>,
    timezone: Option<String>,
    #[serde(default)]
    settings: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct ChangeSettings {
    compose: String,
    timezone: Option<String>,
    settings: BTreeMap<String, String>,
}

async fn change_settings(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<ChangeSettings>,
) -> Result<StatusCode> {
    let to = FromStore {
        version: String::new(),
        timezone: body.timezone.unwrap_or_default(),
        web_port: None,
        settings: checked(body.settings)?,
        domain: crate::sites::domain_of(&state, &name).await,
    };
    let job = state.apps.begin(&name, "settings")?;
    let work = async move { state.apps.update(job, &name, &body.compose, to).await };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

async fn change_version(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<ChangeVersion>,
) -> Result<StatusCode> {
    let to = FromStore {
        version: pinned(&body.version, body.digest, &body.compose)?,
        timezone: body.timezone.unwrap_or_default(),
        web_port: None,
        settings: checked(body.settings)?,
        domain: crate::sites::domain_of(&state, &name).await,
    };
    let job = state.apps.begin(&name, "update")?;
    let work = async move { state.apps.update(job, &name, &body.compose, to).await };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

async fn site_entries(State(state): State<AppState>, _: Admin) -> Json<crate::sites::Entries> {
    Json(crate::sites::entries(&state).await)
}

#[derive(Deserialize)]
struct SetUpEntry {
    server: Option<String>,
}

async fn set_up_site_entry(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<SetUpEntry>,
) -> Result<Json<crate::sites::Entries>> {
    let on = match body.server {
        Some(id) => Some(
            id.parse()
                .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?,
        ),
        None => None,
    };
    let entries =
        to_completion(async move { crate::sites::set_up_entry(&state, on).await }).await?;
    Ok(Json(entries))
}

#[derive(Deserialize)]
struct ChangeDomain {
    compose: String,
    timezone: Option<String>,
    domain: Option<String>,
}

async fn change_domain(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<ChangeDomain>,
) -> Result<StatusCode> {
    let uses_domain = body.compose.contains("{{domain}}");
    match &body.domain {
        Some(domain) => crate::sites::claim(&state, &name, domain).await?,
        None if uses_domain => {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "domain_required"));
        }
        None => {}
    }
    let job = state.apps.begin(&name, "domain")?;
    let work = async move {
        if uses_domain {
            let to = FromStore {
                version: String::new(),
                timezone: body.timezone.unwrap_or_default(),
                web_port: None,
                settings: BTreeMap::new(),
                domain: body.domain.clone(),
            };
            state.apps.update(job, &name, &body.compose, to).await?;
        } else {
            job.finish(&Ok(()));
        }
        match &body.domain {
            Some(domain) => crate::sites::register(&state, &name, domain).await,
            None => crate::sites::release(&state, &name).await,
        }
    };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

#[derive(Deserialize)]
struct RepoRef {
    repo: crate::deploy::git::Repo,
    commit: String,
}

#[derive(Deserialize)]
struct Deployed {
    repo: Option<RepoRef>,
    container: Option<crate::deploy::Container>,
    database: Option<crate::databases::Database>,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct DeployInstall {
    #[serde(default)]
    service: bool,
    revision: Option<String>,
    #[serde(flatten)]
    deployed: Deployed,
}

fn checked_secrets(secrets: &BTreeMap<String, String>) -> Result<()> {
    if secrets.len() > 100
        || secrets.iter().any(|(name, value)| {
            !crate::deploy::valid_secret(name) || value.len() > 8192 || value.contains('\0')
        })
    {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_secret"));
    }
    Ok(())
}

async fn rendered_inline(
    state: &Server,
    name: &str,
    compose: &str,
    secrets: &BTreeMap<String, String>,
) -> Result<String> {
    checked_secrets(secrets)?;
    let dir = state
        .data_dir
        .join("deploy")
        .join("inline")
        .join(uuid::Uuid::new_v4().simple().to_string());
    tokio::fs::create_dir_all(&dir).await?;
    let file = dir.join("compose.yaml");
    let rendered = async {
        crate::tls::write_private(&file, compose)?;
        state.apps.render(name, &file, secrets).await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    rendered
}

async fn deployed_compose(
    state: &Server,
    name: &str,
    deployed: &Deployed,
) -> Result<Option<String>> {
    checked_secrets(&deployed.secrets)?;
    if let Some(database) = &deployed.database {
        if database.image().is_none() {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_database"));
        }
        let compose = database.compose();
        return rendered_inline(state, name, &compose, &deployed.secrets)
            .await
            .map(Some);
    }
    let Some(container) = &deployed.container else {
        return Ok(None);
    };
    if !container.problems().is_empty() {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_service"));
    }
    let checkout = match (container.from_repo(), &deployed.repo) {
        (false, _) => None,
        (true, Some(repo)) => {
            let git = crate::deploy::git::Git::new(&state.apps, &state.data_dir);
            Some(git.checkout(&repo.repo, &repo.commit).await?)
        }
        (true, None) => {
            return Err(AppError::Git(
                "this service is built from the repository, but no repository was sent".into(),
            ));
        }
    };
    container
        .compose(name, checkout.as_deref(), &deployed.secrets, &deployed.env)
        .await
        .map(Some)
        .map_err(AppError::Git)
}

async fn install_app(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Json(mut body): Json<Install>,
) -> Result<StatusCode> {
    let deploy = body.deploy.take();
    if deploy.is_some() && !crate::apps::valid_name(&body.name) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    if let Some(deploy) = &deploy
        && let Some(compose) = deployed_compose(&state, &body.name, &deploy.deployed).await?
    {
        body.compose = compose;
    }
    let from = from_store(&mut body)?;
    if let Some(domain) = &body.domain {
        crate::sites::claim(&state, &body.name, domain).await?;
    }
    let opens = Opens {
        local: body.local,
        embed: body.embed,
        screen: body.screen,
    };
    let job = state.apps.begin(&body.name, "install")?;
    let work = async move {
        if let Some(deploy) = &deploy
            && !state.apps.exists(&body.name).await
        {
            state
                .apps
                .mark_deployed(&crate::store::DeployedApp {
                    name: body.name.clone(),
                    service: deploy.service,
                    revision: None,
                })
                .await?;
        }
        state
            .apps
            .install(job, &body.name, &body.compose, opens, from)
            .await?;
        if let Some(domain) = &body.domain {
            crate::sites::register(&state, &body.name, domain).await?;
        }
        if let Some(deploy) = deploy {
            state
                .apps
                .mark_deployed(&crate::store::DeployedApp {
                    name: body.name.clone(),
                    service: deploy.service,
                    revision: deploy.revision,
                })
                .await?;
        }
        Ok(())
    };
    respond(&headers, StatusCode::CREATED, work).await
}

#[derive(Deserialize)]
struct Redeploy {
    #[serde(default)]
    service: bool,
    revision: Option<String>,
    #[serde(flatten)]
    deployed: Deployed,
}

async fn redeploy_app(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<Redeploy>,
) -> Result<StatusCode> {
    if !crate::apps::valid_name(&name) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    let compose = deployed_compose(&state, &name, &body.deployed).await?;
    let deployed = crate::store::DeployedApp {
        name: name.clone(),
        service: body.service,
        revision: body.revision,
    };
    let Some(compose) = compose else {
        state.apps.mark_deployed(&deployed).await?;
        return Ok(StatusCode::NO_CONTENT);
    };
    let job = state.apps.begin(&name, "update")?;
    let work = async move {
        if !state.apps.is_deployed(&name).await? {
            state
                .apps
                .mark_deployed(&crate::store::DeployedApp {
                    revision: None,
                    ..deployed.clone()
                })
                .await?;
        }
        state.apps.redeploy(job, &name, &compose).await?;
        state.apps.mark_deployed(&deployed).await
    };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

#[derive(Deserialize)]
struct Checkout {
    repo: crate::deploy::git::Repo,
    commit: String,
}

async fn deploy_checkout(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Checkout>,
) -> Result<StatusCode> {
    to_completion(async move {
        let git = crate::deploy::git::Git::new(&state.apps, &state.data_dir);
        git.checkout(&body.repo, &body.commit).await.map(drop)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn wants_background(headers: &HeaderMap) -> bool {
    headers
        .get("prefer")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|p| p.trim() == "respond-async"))
}

async fn respond(
    headers: &HeaderMap,
    done: StatusCode,
    work: impl Future<Output = Result<()>> + Send + 'static,
) -> Result<StatusCode> {
    if wants_background(headers) {
        tokio::spawn(async move {
            if let Err(error) = work.await {
                tracing::debug!(%error, "app job");
            }
        });
        return Ok(StatusCode::ACCEPTED);
    }
    to_completion(work).await?;
    Ok(done)
}

async fn jobs(State(state): State<AppState>, _: SignedIn) -> Json<Vec<Job>> {
    Json(state.apps.jobs.list())
}

#[derive(Deserialize)]
struct Remove {
    delete_volumes: bool,
}

async fn list_found(State(state): State<AppState>, _: Admin) -> Result<Json<Others>> {
    Ok(Json(state.apps.others().await?))
}

#[derive(Deserialize)]
struct Import {
    name: String,
    #[serde(default)]
    embed: bool,
}

async fn import_found(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(project): Path<String>,
    Json(body): Json<Import>,
) -> Result<StatusCode> {
    let job = state.apps.begin(&body.name, "install")?;
    let work = async move {
        state
            .apps
            .import(job, &project, &body.name, body.embed)
            .await
    };
    respond(&headers, StatusCode::CREATED, work).await
}

async fn remove_app(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<Remove>,
) -> Result<StatusCode> {
    let job = state.apps.begin(&name, "remove")?;
    let work = async move {
        state.apps.remove(job, &name, body.delete_volumes).await?;
        crate::sites::release(&state, &name).await
    };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

async fn export_app(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    let job = state.apps.begin(&name, "backup")?;
    let apps = state.apps.clone();
    let (id, running) =
        to_completion(async move { apps.back_up_for_move(job, &name).await }).await?;
    Ok(Json(json!({ "id": id, "running": running })))
}

async fn backup_files(
    State(state): State<AppState>,
    _: Admin,
    Path((name, id)): Path<(String, String)>,
) -> Result<Json<Vec<String>>> {
    Ok(Json(state.apps.backup_files(&name, &id).await?))
}

async fn backup_file(
    State(state): State<AppState>,
    _: Admin,
    Path((name, id, file)): Path<(String, String, String)>,
) -> Result<Response> {
    let path = state.apps.backup_file(&name, &id, &file).await?;
    let opened = tokio::fs::File::open(&path).await?;
    let length = opened.metadata().await?.len();
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(opened));
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, length.to_string()),
        ],
        body,
    )
        .into_response())
}

async fn backup_chunk(
    State(state): State<AppState>,
    _: Admin,
    Path(chunk): Path<String>,
) -> Result<Response> {
    let path = state.apps.chunk_file(&chunk).await?;
    let bytes = tokio::fs::read(path).await?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

#[derive(Deserialize)]
struct MoveHere {
    from: String,
}

pub async fn relayed(
    state: &Server,
    source: u64,
    person: &User,
    client: SocketAddr,
    method: &str,
    path: String,
    body: Option<Value>,
) -> Result<Response> {
    let mut request = Request::builder().method(method).uri(path);
    let body = match body {
        Some(json) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let request = request.body(body).map_err(AppError::internal)?;
    let response = state
        .cluster
        .relay(source, person.clone(), client, request)
        .await?;
    if !response.status().is_success() {
        return Err(relayed_error(response).await);
    }
    Ok(response)
}

pub async fn relayed_json(response: Response) -> Result<Value> {
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .map_err(AppError::internal)?
        .to_bytes();
    serde_json::from_slice::<Value>(&bytes).map_err(AppError::internal)
}

pub async fn pull_backup(
    state: &Server,
    source: u64,
    person: &User,
    client: SocketAddr,
    name: &str,
    id: &str,
) -> Result<()> {
    let get = |path: String| relayed(state, source, person, client, "GET", path, None);
    let listed = relayed_json(get(format!("/api/apps/{name}/backups/{id}/files")).await?).await?;
    let dir = state.apps.incoming_backup(name, id).await?;
    for file in listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if file.contains('/') || file.starts_with('.') {
            return Err(AppError::internal("unexpected backup file"));
        }
        let response = get(format!("/api/apps/{name}/backups/{id}/files/{file}")).await?;
        let mut out = tokio::fs::File::create(dir.join(file)).await?;
        let mut body = response.into_body();
        while let Some(frame) = http_body_util::BodyExt::frame(&mut body).await {
            if let Ok(data) = frame.map_err(AppError::internal)?.into_data() {
                tokio::io::AsyncWriteExt::write_all(&mut out, &data).await?;
            }
        }
        tokio::io::AsyncWriteExt::flush(&mut out).await?;
    }
    for chunk in state.apps.missing_chunks(&dir).await? {
        let response = get(format!("/api/backups/chunks/{chunk}")).await?;
        let packed = http_body_util::BodyExt::collect(response.into_body())
            .await
            .map_err(AppError::internal)?
            .to_bytes();
        state.apps.receive_chunk(&chunk, packed.to_vec()).await?;
    }
    Ok(())
}

async fn move_app_here(
    State(state): State<AppState>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    _: Admin,
    Person(person): Person,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<MoveHere>,
) -> Result<StatusCode> {
    let source: u64 = body
        .from
        .parse()
        .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
    if state.cluster.me().await == Some(source) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "same_server"));
    }
    let job = state.apps.begin(&name, "move")?;
    if state
        .data_dir
        .join("apps")
        .join(&name)
        .join("compose.yaml")
        .exists()
    {
        job.finish(&Err(AppError::Api(StatusCode::CONFLICT, "app_exists")));
        return Err(AppError::Api(StatusCode::CONFLICT, "app_exists"));
    }
    let work = async move {
        let call = |method: &'static str, path: String, body: Option<Value>| {
            relayed(&state, source, &person, client, method, path, body)
        };
        let mut was_running = false;
        let result = async {
            job.step("copying");
            let exported =
                relayed_json(call("POST", format!("/api/apps/{name}/export"), None).await?).await?;
            was_running = exported["running"].as_bool().unwrap_or(false);
            let id = exported["id"]
                .as_str()
                .ok_or_else(|| AppError::internal("no backup id"))?
                .to_owned();
            pull_backup(&state, source, &person, client, &name, &id).await?;
            state.apps.finish_incoming(&name, &id).await?;
            state.apps.restore_moved(&job, &name, &id).await?;
            job.step("removing_original");
            call(
                "DELETE",
                format!("/api/apps/{name}"),
                Some(json!({ "delete_volumes": true })),
            )
            .await?;
            Ok(())
        }
        .await;
        if result.is_err()
            && was_running
            && let Err(error) = call("POST", format!("/api/apps/{name}/start"), None).await
        {
            tracing::warn!(%error, app = name, "starting the original again after a failed move");
        }
        job.finish(&result);
        result
    };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

#[derive(Deserialize)]
struct Receive {
    from: String,
    app: String,
    id: String,
}

async fn receive_backup(
    State(state): State<AppState>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    _: Admin,
    Person(person): Person,
    Json(body): Json<Receive>,
) -> Result<StatusCode> {
    let source: u64 = body
        .from
        .parse()
        .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
    if state.apps.has_backup(&body.app, &body.id).await {
        return Ok(StatusCode::NO_CONTENT);
    }
    to_completion(async move {
        pull_backup(&state, source, &person, client, &body.app, &body.id).await?;
        state.apps.accept_copy(&body.app, &body.id).await
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Serialize)]
struct Copies {
    copies: u8,
}

async fn backup_copies(State(state): State<AppState>, _: Admin) -> Result<Json<Copies>> {
    Ok(Json(Copies {
        copies: state.apps.backup_copies().await?,
    }))
}

async fn set_backup_copies(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Copies>,
) -> Result<StatusCode> {
    if body.copies > 10 {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_copies"));
    }
    state.apps.set_backup_copies(body.copies).await?;
    state.apps.backed_up.send_modify(|count| *count += 1);
    Ok(StatusCode::NO_CONTENT)
}

async fn list_folders(State(state): State<AppState>, _: SignedIn) -> Json<Value> {
    let folders = state
        .cluster
        .folder_view()
        .await
        .map(|view| {
            view.folders
                .into_iter()
                .map(|(id, f)| {
                    json!({
                        "id": id,
                        "path": f.path,
                        "label": f.label,
                        "servers": f.servers.iter().map(u64::to_string).collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Json(json!(folders))
}

async fn folder_status(State(state): State<AppState>, _: SignedIn) -> Json<Value> {
    let Some(view) = state.cluster.folder_view().await else {
        return Json(json!({}));
    };
    if !state.sync.started() {
        return Json(json!({}));
    }
    let mine: Vec<String> = view
        .folders
        .iter()
        .filter(|(_, f)| f.servers.contains(&view.me))
        .map(|(id, _)| id.clone())
        .collect();
    Json(json!(state.sync.statuses(&mine).await))
}

#[derive(Deserialize)]
struct Replicate {
    path: String,
    servers: Vec<String>,
}

#[derive(Deserialize)]
struct FolderServers {
    servers: Vec<String>,
}

fn folder_servers(listed: &[String], me: u64) -> Result<Vec<u64>> {
    let mut servers: Vec<u64> = listed
        .iter()
        .map(|s| {
            s.parse()
                .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))
        })
        .collect::<Result<_>>()?;
    if !servers.contains(&me) {
        servers.push(me);
    }
    servers.sort_unstable();
    servers.dedup();
    if servers.len() < 2 {
        return Err(AppError::Api(
            StatusCode::BAD_REQUEST,
            "choose_another_server",
        ));
    }
    Ok(servers)
}

async fn replicate_folder(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Replicate>,
) -> Result<Json<Value>> {
    let view = state
        .cluster
        .folder_view()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    let path = body.path.trim_matches('/').to_owned();
    let bad = path.is_empty()
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if bad {
        return Err(files::invalid());
    }
    let local = state.sync.files_root.join(&path);
    let meta = std::fs::metadata(&local).map_err(|_| files::missing())?;
    if !meta.is_dir() {
        return Err(AppError::Api(StatusCode::CONFLICT, "not_a_folder"));
    }
    let real = local.canonicalize().map_err(|_| files::missing())?;
    if !crate::sync::keepable(&real, &crate::sync::homes(state.auth.accounts())) {
        return Err(AppError::Api(StatusCode::FORBIDDEN, "not_keepable"));
    }
    if view.folders.values().any(|f| {
        path.starts_with(&format!("{}/", f.path))
            || f.path.starts_with(&format!("{path}/"))
            || f.path == path
    }) {
        return Err(AppError::Api(StatusCode::CONFLICT, "already_replicated"));
    }
    let servers = folder_servers(&body.servers, view.me)?;
    let id: String = crate::visits::random()?
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(12)
        .collect::<String>()
        .to_ascii_lowercase();
    let label = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let owner = crate::sync::owner_name(std::os::unix::fs::MetadataExt::uid(&meta));
    state
        .cluster
        .set_folder(
            &id,
            Some(crate::cluster::SharedFolder {
                path,
                label,
                servers,
                owner,
            }),
        )
        .await?;
    Ok(Json(json!({ "id": id })))
}

async fn change_folder(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
    Json(body): Json<FolderServers>,
) -> Result<StatusCode> {
    let view = state
        .cluster
        .folder_view()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    let mut folder = view
        .folders
        .get(&id)
        .cloned()
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "folder_not_found"))?;
    folder.servers = folder_servers(&body.servers, view.me)?;
    state.cluster.set_folder(&id, Some(folder)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stop_replicating(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.cluster.set_folder(&id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_servers(State(state): State<AppState>, _: SignedIn) -> Result<Json<Value>> {
    let servers = state
        .cluster
        .view()
        .await?
        .map(|view| {
            view.servers
                .into_iter()
                .map(|s| {
                    let host = s.address.rsplit_once(':').map_or(s.address.as_str(), |(h, _)| h);
                    json!({ "id": s.id, "name": s.name, "me": s.me, "health": s.health, "host": host, "primary": s.primary })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(Json(json!(servers)))
}

async fn relay_to_server(
    State(state): State<AppState>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    Path((server, rest)): Path<(String, String)>,
    request: Request,
) -> Result<Response> {
    let (mut parts, body) = request.into_parts();
    let query = parts.uri.query().unwrap_or_default().to_owned();
    let key = files::query_values(&query, "key").and_then(|keys| keys.into_iter().next());
    let person = match key {
        Some(key) => state
            .auth
            .media_user(&key)
            .await?
            .ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))?,
        None => current_user(&mut parts, &state).await?,
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty() && !pair.starts_with("key="))
        .collect();
    let uri = if kept.is_empty() {
        format!("/api/{rest}")
    } else {
        format!("/api/{rest}?{}", kept.join("&"))
    };
    parts.uri = uri
        .parse()
        .map_err(|_| AppError::Api(StatusCode::BAD_REQUEST, "invalid_path"))?;
    let server = server
        .parse()
        .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
    state
        .cluster
        .relay(server, person, client, Request::from_parts(parts, body))
        .await
}

#[derive(Deserialize)]
struct ClusterName {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct ClusterToken {
    token: String,
}

#[derive(Deserialize)]
struct ChooseEdition {
    edition: crate::edition::Edition,
}

async fn edition(State(state): State<AppState>, _: Admin) -> Json<Value> {
    Json(json!({ "edition": state.cluster.edition() }))
}

async fn set_edition(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<ChooseEdition>,
) -> Result<StatusCode> {
    state.cluster.set_edition(body.edition).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cluster(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

async fn cluster_home(state: &Server, headers: &HeaderMap) -> Option<String> {
    if let Some(link) = state.remote.accessible().await {
        return Some(format!("https://{}", link.address));
    }
    let host = headers.get(header::HOST)?.to_str().ok()?;
    host.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        .then(|| format!("https://{host}"))
}

async fn remember_home(state: &Server, headers: &HeaderMap) {
    let mode = match state.auth.mode().await {
        Ok(Mode::Local) => Some("local"),
        Ok(Mode::Cloud) => Some("cloud"),
        _ => None,
    };
    if let Some(mode) = mode
        && let Err(error) = state.cluster.set_mode(mode).await
    {
        tracing::warn!(%error, "saving how the cluster is reached");
    }
    let Some(home) = cluster_home(state, headers).await else {
        return;
    };
    if let Err(error) = state.cluster.set_home(&home).await {
        tracing::warn!(%error, "saving where the cluster is managed");
    }
}

async fn create_cluster(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Json(body): Json<ClusterName>,
) -> Result<Json<Value>> {
    let cluster = state.cluster.clone();
    to_completion(async move { cluster.create(&body.name).await }).await?;
    remember_home(&state, &headers).await;
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

async fn rename_cluster(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<ClusterName>,
) -> Result<StatusCode> {
    state.cluster.rename(&body.name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn join_cluster(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<ClusterToken>,
) -> Result<Json<Value>> {
    let cluster = state.cluster.clone();
    to_completion(async move { cluster.join(&body.token).await }).await?;
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

async fn setup_join_cluster(
    State(state): State<AppState>,
    _: SetupCode,
    Json(body): Json<ClusterToken>,
) -> Result<StatusCode> {
    let cluster = state.cluster.clone();
    to_completion(async move {
        cluster.set_edition(crate::edition::Edition::Pro).await?;
        cluster.join(&body.token).await
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewServer {
    address: String,
    code: String,
}

async fn add_cluster_server(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Json(body): Json<NewServer>,
) -> Result<Json<Value>> {
    remember_home(&state, &headers).await;
    let cluster = state.cluster.clone();
    to_completion(async move { cluster.add_server(&body.address, &body.code).await }).await?;
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

async fn recover_cluster(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    let cluster = state.cluster.clone();
    to_completion(async move { cluster.recover().await }).await?;
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

#[derive(Deserialize)]
struct Primary {
    server: Option<String>,
}

async fn set_primary(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Primary>,
) -> Result<Json<Value>> {
    let server = body
        .server
        .map(|id| {
            id.parse()
                .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))
        })
        .transpose()?;
    state.cluster.set_primary(server).await?;
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

async fn leave_cluster(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    let cluster = state.cluster.clone();
    to_completion(async move { cluster.leave().await }).await?;
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

async fn cluster_token(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    Ok(Json(json!({ "token": state.cluster.token().await? })))
}

async fn rotate_cluster_token(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    Ok(Json(
        json!({ "token": state.cluster.rotate_token().await? }),
    ))
}

async fn remove_cluster_server(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    let id = id
        .parse()
        .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
    state.cluster.remove(id).await?;
    state.vaults.nudge();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct DeploySource {
    source: String,
    #[serde(default)]
    name: Option<String>,
}

fn invalid_deploy(problems: Vec<crate::deploy::Problem>) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "error": "invalid_deploy", "problems": problems })),
    )
        .into_response()
}

fn plan_json(world: &crate::deploy::plan::World, plan: &crate::deploy::plan::Plan) -> Value {
    let steps: Vec<Value> = plan
        .steps
        .iter()
        .map(|step| {
            let mut value = serde_json::to_value(step).unwrap_or_default();
            value["text"] = json!(step.describe(world));
            value
        })
        .collect();
    json!({ "steps": steps, "notes": plan.notes })
}

fn items_json(now: &crate::deploy::run::Current) -> Vec<Value> {
    use crate::deploy::{Kind, Placement, Source};
    now.spec
        .apps
        .iter()
        .map(|(name, app)| {
            let from = match &app.source {
                Source::Store(id) => format!("store:{id}"),
                Source::Container(container) => container.describe(),
                Source::Database => app
                    .database
                    .as_ref()
                    .map(|db| format!("{} {}", db.engine.name(), db.version))
                    .unwrap_or_default(),
            };
            let on = match &app.on {
                Placement::Any => "any".to_owned(),
                Placement::Primary => "primary".to_owned(),
                Placement::Servers(names) => names.join(", "),
            };
            let servers: Vec<Value> = crate::deploy::plan::holders(&now.world, name)
                .into_iter()
                .map(|server| {
                    let installed = now
                        .world
                        .apps
                        .get(&server.id)
                        .and_then(|apps| apps.iter().find(|a| &a.name == name));
                    json!({
                        "id": server.id.to_string(),
                        "name": server.name,
                        "up": server.up,
                        "status": installed.map(|a| a.status.clone()),
                        "version": installed.and_then(|a| a.version.clone()),
                        "revision": installed.and_then(|a| a.revision.clone()),
                        "temporary": server.temporary,
                    })
                })
                .collect();
            let database = app.database.as_ref().map(|db| {
                let used_by: Vec<&String> = now
                    .spec
                    .apps
                    .iter()
                    .filter(|(_, other)| other.databases.contains_key(name))
                    .map(|(other, _)| other)
                    .collect();
                json!({
                    "engine": db.engine,
                    "version": db.version,
                    "port": db.engine.port(),
                    "address": crate::databases::address(name),
                    "used_by": used_by,
                    "writer": now.state.writers.get(name).map(|w| json!({
                        "server": w.server.to_string(),
                        "since": w.since,
                        "took_over_from": w.took_over_from.map(|id| id.to_string()),
                    })),
                })
            });
            let kind = match (&database, app.kind) {
                (Some(_), _) => "database",
                (None, Kind::Service) => "service",
                (None, Kind::App) => "app",
            };
            let from = match &app.database {
                Some(db) => format!("{} {}", db.engine.name(), db.version),
                None => from,
            };
            json!({
                "name": name,
                "kind": kind,
                "database": database,
                "databases": app.databases.keys().collect::<Vec<_>>(),
                "group": now.spec.group(name),
                "from": from,
                "on": on,
                "copies": app.running(),
                "scale": app.scale,
                "secrets": app.secrets,
                "heal_after": app.heal_after.map(|d| d.as_secs()),
                "moving_now": now.state.hurry.contains(name),
                "ports": now.state.ports.get(name).cloned().unwrap_or_default(),
                "servers": servers,
            })
        })
        .collect()
}

fn activity_json(state: &Server) -> Value {
    let mut activity = serde_json::to_value(state.deployer.activity()).unwrap_or_default();
    activity["issuing"] = serde_json::to_value(state.deployer.front.issuing()).unwrap_or_default();
    activity["scaled"] = serde_json::to_value(state.deployer.scaler.last()).unwrap_or_default();
    activity["autoscale"] =
        serde_json::to_value(state.deployer.autoscaler.status()).unwrap_or_default();
    activity
}

async fn autoscale_json(state: &Server, spec: &crate::deploy::Spec, activity: &Value) -> Value {
    let made = state.cluster.autoscale_state().await.unwrap_or_default();
    if spec.servers.is_none() && made.servers.is_empty() {
        return Value::Null;
    }
    let servers: Vec<Value> = made
        .servers
        .iter()
        .map(|(name, m)| {
            json!({
                "name": name,
                "cloud": m.cloud.name(),
                "node": m.node.map(|id| id.to_string()),
                "created_at": m.created_at,
                "draining": m.draining,
            })
        })
        .collect();
    json!({
        "cloud": spec.servers.as_ref().map(|s| s.cloud.name()),
        "secrets": spec.servers.as_ref().map(|s| s.cloud.secrets()),
        "min": spec.servers.as_ref().map(|s| s.min),
        "max": spec.servers.as_ref().map(|s| s.max),
        "idle_after": spec.servers.as_ref().map(|s| s.idle_after.as_secs()),
        "servers": servers,
        "problem": activity["autoscale"]["problem"],
        "retry_at": activity["autoscale"]["retry_at"],
    })
}

async fn leader_activity(state: &Server) -> Value {
    if state.cluster.leading().await {
        return activity_json(state);
    }
    let Some(leader) = state.cluster.leader_id().await else {
        return Value::Null;
    };
    let client = SocketAddr::from(([127, 0, 0, 1], 0));
    let asked = relayed(
        state,
        leader,
        &crate::copies::robot(),
        client,
        "GET",
        "/api/deploy/activity".into(),
        None,
    )
    .await;
    match asked {
        Ok(response) => relayed_json(response).await.unwrap_or_default(),
        Err(_) => Value::Null,
    }
}

async fn service_vaults_json(state: &Server, spec: &crate::deploy::Spec) -> Result<Value> {
    use crate::vault::Place;
    let mut names: std::collections::BTreeSet<String> = spec
        .apps
        .iter()
        .filter(|(_, app)| !matches!(app.source, crate::deploy::Source::Store(_)))
        .map(|(name, _)| name.clone())
        .collect();
    names.extend(state.vaults.service_vaults().await?);
    let mut locked = false;
    let mut services = Vec::new();
    for app in names {
        let wanted = spec.apps.get(&app);
        let needs = wanted.map(|w| w.secrets.clone()).unwrap_or_default();
        let (own, own_locked) = match state.vaults.service_secrets(&app).await {
            Ok(found) => (found.unwrap_or_default(), false),
            Err(_) => (Vec::new(), true),
        };
        let resolved = match state.vaults.resolve(&app, &needs).await {
            Ok(found) => found,
            Err(_) => {
                locked = true;
                BTreeMap::new()
            }
        };
        locked |= own_locked;
        let needs: Vec<Value> = needs
            .iter()
            .map(|name| {
                let from = resolved.get(name).map(|(_, place)| match place {
                    Place::Service => "service",
                    Place::Server => "server",
                });
                json!({ "name": name, "from": from })
            })
            .collect();
        services.push(json!({
            "app": app,
            "needs": needs,
            "own": own,
            "removed": wanted.is_none(),
            "locked": own_locked,
        }));
    }
    let shared = match state.vaults.shared_secrets().await {
        Ok(found) => found.unwrap_or_default(),
        Err(_) => {
            locked = true;
            Vec::new()
        }
    };
    Ok(json!({ "locked": locked, "shared": shared, "services": services }))
}

async fn traffic_json(
    state: &Server,
    spec: &crate::deploy::Spec,
    deploy: &crate::cluster::DeployState,
) -> Value {
    let traffic = state.cluster.traffic_state().await.unwrap_or_default();
    let servers = match state.cluster.view().await {
        Ok(Some(view)) => view.servers,
        _ => Vec::new(),
    };
    let entries: Vec<Value> = servers
        .iter()
        .map(|server| {
            let role = server
                .id
                .parse::<u64>()
                .ok()
                .and_then(|id| traffic.entries.get(&id));
            json!({
                "id": server.id,
                "name": server.name,
                "address": server.address,
                "up": server.health == crate::cluster::Health::Up,
                "entry": role.is_some(),
                "ports": role.is_some_and(|r| r.ports),
                "only": role.is_some_and(|r| r.only),
            })
        })
        .collect();
    let certificate = |domain: &str| {
        traffic
            .certificates
            .get(domain)
            .map(|c| json!({ "expires_at": c.expires_at, "issued_at": c.issued_at }))
    };
    let mut domains: Vec<Value> = spec
        .routes()
        .into_iter()
        .map(|(domain, app)| {
            json!({
                "domain": domain,
                "app": app,
                "ports": deploy.ports.get(&app).cloned().unwrap_or_default(),
                "certificate": certificate(&domain),
            })
        })
        .collect();
    domains.extend(traffic.sites.iter().map(|(domain, site)| {
        json!({
            "domain": domain,
            "app": site.app,
            "server": site.server.to_string(),
            "ports": [site.port],
            "certificate": certificate(domain),
        })
    }));
    json!({
        "entries": entries,
        "domains": domains,
        "tunnel": traffic.tunnel.map(|t| json!({ "set_at": t.set_at, "by": t.by })),
        "internal_port": crate::entry::INTERNAL,
    })
}

fn unused_note(names: &[&str]) -> String {
    let (what, them) = match names {
        [one] => (format!("the database {one}"), "it"),
        [rest @ .., last] => (
            format!("the databases {} and {last}", rest.join(", ")),
            "them",
        ),
        [] => return String::new(),
    };
    format!(
        "It still has {what}, which no service uses anymore. The data is kept, so open {them} as the admin and drop {them} once you're sure."
    )
}

async fn deploy_view(state: &Server) -> Result<Value> {
    use crate::cluster::Origin;
    let deploy = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    let (mut plan, items) = match crate::deploy::run::current(state).await? {
        Some(now) => (plan_json(&now.world, &now.plan), items_json(&now)),
        None => (json!({ "steps": [], "notes": [] }), Vec::new()),
    };
    let activity = leader_activity(state).await;
    if let (Some(notes), Some(unused)) =
        (plan["notes"].as_array_mut(), activity["unused"].as_object())
    {
        for (app, names) in unused {
            let names: Vec<&str> = names
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            notes.push(json!({ "app": app, "text": unused_note(&names) }));
        }
    }
    let waiting = match &deploy.waiting {
        Some(waiting) => {
            let plan = match crate::deploy::parse_toml(&waiting.source) {
                Ok(spec) => {
                    match crate::deploy::run::preview(state, &spec, Some(&waiting.commit), &deploy)
                        .await
                    {
                        Ok((world, plan)) => plan_json(&world, &plan),
                        Err(_) => json!({ "steps": [], "notes": [] }),
                    }
                }
                Err(_) => json!({ "steps": [], "notes": [] }),
            };
            json!({
                "commit": waiting.commit,
                "title": waiting.title,
                "author": waiting.author,
                "at": waiting.at,
                "plan": plan,
            })
        }
        None => Value::Null,
    };
    let spec = deploy
        .deployed
        .as_ref()
        .and_then(|d| crate::deploy::parse_toml(&d.source).ok())
        .unwrap_or_default();
    let vaults = service_vaults_json(state, &spec).await?;
    let autoscale = autoscale_json(state, &spec, &activity).await;
    let traffic = traffic_json(state, &spec, &deploy).await;
    let history: Vec<Value> = deploy
        .history
        .iter()
        .rev()
        .map(|release| {
            json!({
                "id": release.id,
                "at": release.at,
                "by": release.by,
                "origin": release.origin,
                "title": release.title,
                "author": release.author,
                "changes": release.changes,
                "status": release.status,
                "finished_at": release.finished_at,
                "error": release.error,
                "rollback_of": release.rollback_of,
            })
        })
        .collect();
    let deployed = deploy.deployed.as_ref();
    let source = match (&deploy.git, deployed.map(|d| &d.origin)) {
        (Some(repo), origin) => json!({
            "kind": "git",
            "url": repo.url,
            "branch": repo.branch,
            "path": repo.path,
            "access": repo.access.kind(),
            "commit": match origin {
                Some(Origin::Git { commit }) => Some(commit.clone()),
                _ => None,
            },
            "applied_at": deployed.map(|d| d.applied_at),
        }),
        (None, Some(Origin::Upload { name })) => json!({
            "kind": "upload",
            "name": name,
            "applied_at": deployed.map(|d| d.applied_at),
            "by": deployed.map(|d| d.by.clone()),
        }),
        (None, Some(Origin::Editor)) => json!({
            "kind": "upload",
            "name": "deploy.toml",
            "applied_at": deployed.map(|d| d.applied_at),
            "by": deployed.map(|d| d.by.clone()),
        }),
        _ => Value::Null,
    };
    Ok(json!({
        "source": source,
        "file": deployed.map(|d| d.source.clone()),
        "items": items,
        "plan": plan,
        "activity": activity,
        "key": deploy.key.map(|k| k.public),
        "history": history,
        "waiting": waiting,
        "held": deploy.held,
        "approve": deploy.approve,
        "vaults": vaults,
        "traffic": traffic,
        "autoscale": autoscale,
    }))
}

fn uploadable(spec: &crate::deploy::Spec) -> Option<Response> {
    let apps = spec.from_repo();
    if apps.is_empty() {
        return None;
    }
    Some(invalid_deploy(
        apps.into_iter()
            .map(|app| crate::deploy::Problem {
                app: Some(app.to_owned()),
                message: "Building and mounting files from a repository only work when deploying from git. Use a published image instead.".into(),
            })
            .collect(),
    ))
}

async fn plan_deploy_for(state: &Server, source: &str) -> Result<Response> {
    let spec = match crate::deploy::parse_toml(source) {
        Ok(spec) => spec,
        Err(problems) => return Ok(invalid_deploy(problems)),
    };
    if let Some(refused) = uploadable(&spec) {
        return Ok(refused);
    }
    let current = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    let commit = match current.deployed.as_ref().map(|d| &d.origin) {
        Some(crate::cluster::Origin::Git { commit }) => Some(commit.clone()),
        _ => None,
    };
    let (world, plan) =
        crate::deploy::run::preview(state, &spec, commit.as_deref(), &current).await?;
    Ok(Json(json!({ "plan": plan_json(&world, &plan) })).into_response())
}

async fn apply_deploy_for(
    state: &Server,
    source: String,
    name: Option<String>,
    by: String,
) -> Result<Response> {
    let spec = match crate::deploy::parse_toml(&source) {
        Ok(spec) => spec,
        Err(problems) => return Ok(invalid_deploy(problems)),
    };
    if let Some(refused) = uploadable(&spec) {
        return Ok(refused);
    }
    let name: String = name
        .unwrap_or_else(|| "deploy.toml".into())
        .chars()
        .filter(|c| !c.is_control() && *c != '/')
        .take(100)
        .collect();
    state.cluster.set_deploy_git(None).await?;
    crate::deploy::run::release(
        state,
        source,
        &spec,
        by,
        crate::cluster::Origin::Upload { name: name.clone() },
        crate::cluster::About {
            title: format!("Uploaded {name}"),
            author: None,
            changes: Vec::new(),
            rollback_of: None,
            hold: false,
        },
    )
    .await?;
    Ok(Json(deploy_view(state).await?).into_response())
}

async fn deployment(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    Ok(Json(deploy_view(&state).await?))
}

async fn deploy_activity(State(state): State<AppState>, _: Admin) -> Json<Value> {
    Json(activity_json(&state))
}

async fn plan_deploy(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<DeploySource>,
) -> Result<Response> {
    plan_deploy_for(&state, &body.source).await
}

async fn apply_deploy(
    State(state): State<AppState>,
    _: Admin,
    Person(person): Person,
    Json(body): Json<DeploySource>,
) -> Result<Response> {
    apply_deploy_for(&state, body.source, body.name, person.username).await
}

async fn stop_deploy(State(state): State<AppState>, _: Admin) -> Result<StatusCode> {
    state.cluster.stop_deploy().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ConnectGit {
    url: String,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    path: Option<String>,
    access: String,
    #[serde(default)]
    token: Option<String>,
}

async fn connect_git(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<ConnectGit>,
) -> Result<Json<Value>> {
    use crate::deploy::git::{self, Access, Repo};
    let url = body.url.trim().to_owned();
    let branch = body
        .branch
        .unwrap_or_else(|| "main".into())
        .trim()
        .to_owned();
    let path = body
        .path
        .unwrap_or_else(|| "innatical.toml".into())
        .trim()
        .to_owned();
    if !git::valid_url(&url) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_repository"));
    }
    if !git::valid_branch(&branch) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_branch"));
    }
    if !git::valid_path(&path) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_path"));
    }
    let deploy = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    let access = match body.access.as_str() {
        "public" => Access::Public,
        "key" => {
            let key = deploy
                .key
                .clone()
                .ok_or(AppError::Api(StatusCode::CONFLICT, "no_deploy_key"))?;
            Access::Key {
                private: key.private,
                public: key.public,
            }
        }
        "token" => {
            let token = body.token.unwrap_or_default().trim().to_owned();
            if token.is_empty() || token.len() > 500 || !token.chars().all(|c| c.is_ascii_graphic())
            {
                return Err(AppError::Api(
                    StatusCode::BAD_REQUEST,
                    "invalid_access_token",
                ));
            }
            Access::Token { token }
        }
        _ => return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_access")),
    };
    let repo = Repo {
        url,
        branch,
        path,
        access,
    };
    let before = deploy.git.clone();
    state.cluster.set_deploy_git(Some(repo)).await?;
    let pulled = {
        let state = state.clone();
        to_completion(async move { crate::deploy::run::pull(&state, true).await }).await
    };
    if let Err(error) = pulled {
        state.cluster.set_deploy_git(before).await?;
        return Err(error);
    }
    Ok(Json(deploy_view(&state).await?))
}

async fn disconnect_git(State(state): State<AppState>, _: Admin) -> Result<StatusCode> {
    state.cluster.set_deploy_git(None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn deploy_key(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    let deploy = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    if let Some(key) = deploy.key {
        return Ok(Json(json!({ "key": key.public })));
    }
    let made = {
        let state = state.clone();
        to_completion(async move {
            crate::deploy::git::Git::new(&state.apps, &state.data_dir)
                .keygen()
                .await
        })
        .await?
    };
    let (private, public) = made;
    state
        .cluster
        .set_deploy_key(crate::cluster::DeployKey {
            private,
            public: public.clone(),
        })
        .await?;
    Ok(Json(json!({ "key": public })))
}

async fn pull_deploy(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    {
        let state = state.clone();
        to_completion(async move { crate::deploy::run::pull(&state, false).await }).await?;
    }
    Ok(Json(deploy_view(&state).await?))
}

async fn app_stats(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
) -> Result<Json<Vec<Value>>> {
    Ok(Json(state.apps.stats(&name).await?))
}

async fn app_mesh_ports(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
) -> Result<Json<Vec<u16>>> {
    Ok(Json(state.apps.mesh_ports(&name).await?))
}

#[derive(Deserialize)]
struct LogsQuery {
    tail: Option<u32>,
}

async fn app_logs(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Query(query): Query<LogsQuery>,
) -> Result<Json<Vec<Value>>> {
    Ok(Json(
        state.apps.logs(&name, query.tail.unwrap_or(200)).await?,
    ))
}

async fn app_database(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    let (database, stats) = state
        .apps
        .database_stats(&name)
        .await?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_a_database"))?;
    Ok(Json(json!({
        "engine": database.engine,
        "version": database.version,
        "stats": stats,
    })))
}

#[derive(Deserialize)]
struct DatabaseQuery {
    #[serde(default)]
    inside: String,
    query: String,
    #[serde(default)]
    write: bool,
}

async fn app_database_query(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Json(body): Json<DatabaseQuery>,
) -> Result<Json<crate::databases::Answer>> {
    let inside = if body.inside.is_empty() {
        "app".to_owned()
    } else {
        body.inside
    };
    let started = std::time::Instant::now();
    let answer = to_completion(async move {
        state
            .apps
            .database_query(&name, &inside, &body.query, body.write)
            .await
    })
    .await?;
    tracing::debug!(took = ?started.elapsed(), "ran a database query");
    Ok(Json(answer))
}

async fn app_rewind_window(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    let remote = crate::offsite::remote(&state).await.ok().flatten();
    let window = state.apps.rewind_window(&name, remote.as_ref()).await?;
    Ok(Json(match window {
        Some((from, to)) => json!({ "from": from, "to": to }),
        None => Value::Null,
    }))
}

#[derive(Deserialize)]
struct RewindTo {
    at: u64,
}

async fn app_rewind(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<RewindTo>,
) -> Result<StatusCode> {
    let job = state.apps.begin(&name, "restore")?;
    let remote = crate::offsite::remote(&state).await.ok().flatten();
    let work = async move { state.apps.rewind(job, &name, body.at, remote).await };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

#[derive(Deserialize)]
struct TablesQuery {
    #[serde(default)]
    inside: String,
}

async fn app_database_tables(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Query(query): Query<TablesQuery>,
) -> Result<Json<Vec<crate::databases::Table>>> {
    let inside = query.inside;
    Ok(Json(
        to_completion(async move {
            let database = state.apps.database(&name).await;
            let inside = match (inside.is_empty(), database.map(|d| d.engine)) {
                (true, Some(crate::databases::Engine::Redis)) => "*".to_owned(),
                (true, _) => "app".to_owned(),
                (false, _) => inside,
            };
            state.apps.database_tables(&name, &inside).await
        })
        .await?,
    ))
}

#[derive(Deserialize)]
struct RoleChange {
    #[serde(default)]
    host: String,
    #[serde(default)]
    server_id: u64,
}

async fn app_database_role(
    State(state): State<AppState>,
    _: Admin,
    Path((name, action)): Path<(String, String)>,
    Json(body): Json<RoleChange>,
) -> Result<StatusCode> {
    if !body.host.is_empty() && !crate::apps::valid_name(body.host.trim_end_matches(".innos")) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    to_completion(async move {
        state
            .apps
            .database_role(&name, &action, &body.host, body.server_id)
            .await
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn app_database_accounts(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Json(wanted): Json<crate::databases::accounts::Wanted>,
) -> Result<Json<Value>> {
    if !wanted.valid() {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_account"));
    }
    let unused =
        to_completion(async move { state.apps.database_accounts(&name, &wanted).await }).await?;
    Ok(Json(json!({ "unused": unused })))
}

#[derive(Deserialize)]
struct SwitchTo {
    server: String,
}

async fn switch_writer(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Json(body): Json<SwitchTo>,
) -> Result<Json<Value>> {
    let to = body
        .server
        .parse::<u64>()
        .map_err(|_| AppError::Api(StatusCode::BAD_REQUEST, "invalid_server"))?;
    crate::deploy::run::switch_writer(&state, &name, to).await?;
    Ok(Json(deploy_view(&state).await?))
}

async fn database_connection(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    let spec = state
        .cluster
        .deploy_state()
        .await
        .and_then(|s| s.deployed)
        .and_then(|d| crate::deploy::parse_toml(&d.source).ok())
        .unwrap_or_default();
    let engine = spec
        .apps
        .get(&name)
        .and_then(|app| app.database.as_ref())
        .map(|db| db.engine)
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_a_database"))?;
    let found = state
        .vaults
        .resolve(&name, &["PASSWORD".to_owned()])
        .await?;
    let password = found
        .get("PASSWORD")
        .map(|(value, _)| value.clone())
        .ok_or(AppError::Api(StatusCode::CONFLICT, "database_not_ready"))?;
    let env = crate::databases::env_for(&[crate::databases::Use {
        server: name.clone(),
        engine,
        user: crate::databases::ADMIN.into(),
        database: crate::databases::ADMIN.into(),
        password,
    }]);
    let url = env
        .get(&format!(
            "{}_URL",
            name.to_ascii_uppercase().replace('-', "_")
        ))
        .cloned();
    Ok(Json(json!({ "url": url, "env": env })))
}

#[derive(Deserialize)]
struct RollbackTo {
    id: u64,
}

async fn rollback_deploy(
    State(state): State<AppState>,
    _: Admin,
    Person(person): Person,
    Json(body): Json<RollbackTo>,
) -> Result<Json<Value>> {
    crate::deploy::run::rollback(&state, body.id, person.username).await?;
    Ok(Json(deploy_view(&state).await?))
}

async fn approve_deploy(
    State(state): State<AppState>,
    _: Admin,
    Person(person): Person,
) -> Result<Json<Value>> {
    crate::deploy::run::approve(&state, person.username).await?;
    Ok(Json(deploy_view(&state).await?))
}

async fn skip_deploy(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    let deploy = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    let waiting = deploy
        .waiting
        .ok_or(AppError::Api(StatusCode::CONFLICT, "nothing_waiting"))?;
    state
        .cluster
        .deploy_change(crate::cluster::DeployChange::Skip(waiting.commit))
        .await?;
    Ok(Json(deploy_view(&state).await?))
}

async fn resume_deploy(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    state
        .cluster
        .deploy_change(crate::cluster::DeployChange::Hold(false))
        .await?;
    let pulled = {
        let state = state.clone();
        to_completion(async move { crate::deploy::run::pull(&state, true).await }).await
    };
    pulled?;
    Ok(Json(deploy_view(&state).await?))
}

#[derive(Deserialize)]
struct DeploySettings {
    approve: bool,
}

async fn deploy_settings(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<DeploySettings>,
) -> Result<Json<Value>> {
    state
        .cluster
        .deploy_change(crate::cluster::DeployChange::Approve(body.approve))
        .await?;
    Ok(Json(deploy_view(&state).await?))
}

#[derive(Deserialize)]
struct SecretValue {
    value: String,
}

fn service_and_secret(app: &str, name: &str) -> Result<()> {
    if !crate::apps::valid_name(app) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    if !crate::deploy::valid_secret(name) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_secret"));
    }
    Ok(())
}

async fn set_service_secret(
    State(state): State<AppState>,
    _: Admin,
    Path((app, name)): Path<(String, String)>,
    Json(body): Json<SecretValue>,
) -> Result<Json<Value>> {
    service_and_secret(&app, &name)?;
    if body.value.is_empty() || body.value.contains('\0') {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_secret"));
    }
    state
        .vaults
        .set_service_secret(&app, &name, &body.value)
        .await?;
    Ok(Json(deploy_view(&state).await?))
}

async fn delete_service_secret(
    State(state): State<AppState>,
    _: Admin,
    Path((app, name)): Path<(String, String)>,
) -> Result<Json<Value>> {
    service_and_secret(&app, &name)?;
    state.vaults.delete_service_secret(&app, &name).await?;
    Ok(Json(deploy_view(&state).await?))
}

async fn forget_service_vault(
    State(state): State<AppState>,
    _: Admin,
    Path(app): Path<String>,
) -> Result<Json<Value>> {
    if !crate::apps::valid_name(&app) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    state.vaults.forget_service(&app).await?;
    Ok(Json(deploy_view(&state).await?))
}

#[derive(Deserialize)]
struct SetEntry {
    entry: bool,
    #[serde(default = "yes")]
    ports: bool,
    #[serde(default)]
    only: bool,
}

fn yes() -> bool {
    true
}

async fn set_entry(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
    Json(body): Json<SetEntry>,
) -> Result<Json<Value>> {
    let node: u64 = id
        .parse()
        .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
    let known = state
        .cluster
        .view()
        .await?
        .is_some_and(|view| view.servers.iter().any(|s| s.id == id));
    if !known {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "server_not_found"));
    }
    let entry = body.entry.then_some(crate::cluster::EntryRole {
        ports: body.ports,
        only: body.only,
    });
    state
        .cluster
        .traffic_change(crate::cluster::TrafficChange::Entry { node, entry })
        .await?;
    Ok(Json(deploy_view(&state).await?))
}

#[derive(Deserialize)]
struct SetTunnel {
    token: String,
}

async fn set_tunnel(
    State(state): State<AppState>,
    _: Admin,
    Person(person): Person,
    Json(body): Json<SetTunnel>,
) -> Result<Json<Value>> {
    let token = body.token.trim().to_owned();
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(AppError::Api(
            StatusCode::BAD_REQUEST,
            "invalid_tunnel_token",
        ));
    }
    state
        .cluster
        .traffic_change(crate::cluster::TrafficChange::Tunnel(Some(
            crate::cluster::Tunnel {
                token,
                set_at: crate::now(),
                by: person.username,
            },
        )))
        .await?;
    Ok(Json(deploy_view(&state).await?))
}

async fn remove_tunnel(State(state): State<AppState>, _: Admin) -> Result<Json<Value>> {
    state
        .cluster
        .traffic_change(crate::cluster::TrafficChange::Tunnel(None))
        .await?;
    Ok(Json(deploy_view(&state).await?))
}

async fn retry_certificates(State(state): State<AppState>, _: Admin) -> Result<StatusCode> {
    if state.cluster.leading().await {
        state.deployer.front.retry();
        return Ok(StatusCode::NO_CONTENT);
    }
    let leader = state
        .cluster
        .leader_id()
        .await
        .ok_or(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader"))?;
    let client = SocketAddr::from(([127, 0, 0, 1], 0));
    relayed(
        &state,
        leader,
        &crate::copies::robot(),
        client,
        "POST",
        "/api/deploy/certificates/retry".into(),
        Some(json!({})),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn entry_status(State(state): State<AppState>, _: Admin) -> Json<crate::entry::Status> {
    Json(crate::entry::status(&state).await)
}

#[derive(Deserialize)]
struct MoveNow {
    app: String,
}

async fn move_now(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<MoveNow>,
) -> Result<Json<Value>> {
    let deploy = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    if !deploy.deployed.is_some_and(|d| d.apps.contains(&body.app)) {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "app_not_found"));
    }
    state
        .cluster
        .deploy_change(crate::cluster::DeployChange::Hurry {
            app: body.app,
            on: true,
        })
        .await?;
    Ok(Json(deploy_view(&state).await?))
}

async fn dev_deployment(State(state): State<AppState>, _: Developer) -> Result<Json<Value>> {
    Ok(Json(deploy_view(&state).await?))
}

async fn dev_plan_deploy(
    State(state): State<AppState>,
    _: Developer,
    Json(body): Json<DeploySource>,
) -> Result<Response> {
    plan_deploy_for(&state, &body.source).await
}

async fn dev_apply_deploy(
    State(state): State<AppState>,
    _: Developer,
    Json(body): Json<DeploySource>,
) -> Result<Response> {
    apply_deploy_for(&state, body.source, body.name, "a developer token".into()).await
}

async fn list_backups(State(state): State<AppState>, _: Admin) -> Result<Json<Vec<Backup>>> {
    Ok(Json(state.apps.backups().await?))
}

async fn backup_schedule(State(state): State<AppState>, _: Admin) -> Result<Json<Schedule>> {
    Ok(Json(state.apps.backup_schedule().await?))
}

async fn set_backup_schedule(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Schedule>,
) -> Result<StatusCode> {
    if body.hour > 23 {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_hour"));
    }
    state.apps.set_backup_schedule(body).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn back_up_app(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let job = state.apps.begin(&name, "backup")?;
    let work = async move { state.apps.back_up(job, &name, BackupKind::Manual).await };
    respond(&headers, StatusCode::CREATED, work).await
}

async fn restore_backup(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path((name, id)): Path<(String, String)>,
) -> Result<StatusCode> {
    let job = state.apps.begin(&name, "restore")?;
    let work = async move { state.apps.restore_backup(job, &name, &id).await };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

async fn delete_backup(
    State(state): State<AppState>,
    _: Admin,
    Path((name, id)): Path<(String, String)>,
) -> Result<StatusCode> {
    state.apps.delete_backup(&name, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn app_action(
    State(state): State<AppState>,
    _: Admin,
    Path((name, action)): Path<(String, String)>,
) -> Result<StatusCode> {
    let job = state.apps.begin(&name, "action")?;
    to_completion(async move { state.apps.action(job, &name, &action).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct FileImport {
    server: String,
    paths: Vec<String>,
    to: String,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    remove: bool,
}

const IMPORT_LIMIT: usize = 10_000;

async fn relayed_error(response: Response) -> AppError {
    let status = response.status();
    let body = http_body_util::BodyExt::collect(http_body_util::Limited::new(
        response.into_body(),
        64 * 1024,
    ))
    .await
    .map(|b| b.to_bytes())
    .unwrap_or_default();
    let code = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let known = [
        "file_not_found",
        "not_a_folder",
        "permission_denied",
        "system_files",
        "file_exists",
        "disk_full",
        "invalid_path",
        "forbidden",
    ];
    match known.into_iter().find(|k| *k == code) {
        Some(code) => AppError::Api(status, code),
        None => AppError::internal(format!("the other server answered {status} {code}")),
    }
}

async fn import_files(
    State(state): State<AppState>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    Drive(files, user): Drive,
    RawQuery(raw): RawQuery,
    Json(body): Json<FileImport>,
) -> Result<StatusCode> {
    let server: u64 = body
        .server
        .parse()
        .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
    let system = files::query_values(raw.as_deref().unwrap_or(""), "system")
        .is_some_and(|values| values.iter().any(|v| v == "1"));
    let flag = if system { "&system=1" } else { "" };
    let get = |path: String| {
        let state = state.clone();
        let user = user.clone();
        async move {
            let request = Request::get(path)
                .body(Body::empty())
                .map_err(AppError::internal)?;
            state.cluster.relay(server, user, client, request).await
        }
    };
    let replace = replacing(body.replace);
    let mut stack: Vec<(String, String)> = body
        .paths
        .iter()
        .map(|path| (path.clone(), body.to.clone()))
        .collect();
    let mut count = 0;
    while let Some((source, parent)) = stack.pop() {
        count += 1;
        if count > IMPORT_LIMIT {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "too_many_files"));
        }
        let name = source.rsplit('/').next().unwrap_or(&source).to_owned();
        if name.is_empty() {
            return Err(files::invalid());
        }
        let target = if parent.is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", parent.trim_end_matches('/'))
        };
        let listing = get(format!("/api/files?path={}{flag}", encoded(&source))).await?;
        if listing.status().is_success() {
            let listed: Value = serde_json::from_slice(
                &http_body_util::BodyExt::collect(listing.into_body())
                    .await
                    .map_err(AppError::internal)?
                    .to_bytes(),
            )
            .map_err(AppError::internal)?;
            match files.create_folder(target.clone()).await {
                Err(AppError::Api(_, "file_exists")) if body.replace => {}
                other => other?,
            }
            for entry in listed["entries"].as_array().into_iter().flatten() {
                if let Some(child) = entry["name"].as_str() {
                    stack.push((format!("{source}/{child}"), target.clone()));
                }
            }
            continue;
        }
        let error = relayed_error(listing).await;
        if !matches!(error, AppError::Api(_, "not_a_folder")) {
            return Err(error);
        }
        let content = get(format!(
            "/api/files/content?path={}{flag}",
            encoded(&source)
        ))
        .await?;
        if !content.status().is_success() {
            return Err(relayed_error(content).await);
        }
        let length = content
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        files
            .upload(target, content.into_body(), replace, length)
            .await?;
    }
    if body.remove {
        let request = Request::post(format!("/api/files/trash?{}", flag.trim_start_matches('&')))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "paths": body.paths }).to_string()))
            .map_err(AppError::internal)?;
        let response = state.cluster.relay(server, user, client, request).await?;
        if !response.status().is_success() {
            return Err(relayed_error(response).await);
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct Passwords {
    username: String,
    passwords: Vec<FilePassword>,
}

async fn file_passwords(
    State(state): State<AppState>,
    _: Admin,
    Person(person): Person,
) -> Result<Json<Passwords>> {
    let passwords = state.auth.file_passwords(&person).await?;
    Ok(Json(Passwords {
        username: person.username,
        passwords,
    }))
}

#[derive(Deserialize)]
struct NewPassword {
    name: String,
}

async fn create_file_password(
    State(state): State<AppState>,
    _: Admin,
    Person(person): Person,
    Json(body): Json<NewPassword>,
) -> Result<(StatusCode, Json<Value>)> {
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    let (saved, password) = state.auth.create_file_password(&person, name).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "password": saved, "secret": password, "username": person.username })),
    ))
}

async fn delete_file_password(
    State(state): State<AppState>,
    _: Admin,
    Person(person): Person,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    if !state.auth.delete_file_password(&person, &id).await? {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "not_found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn invite_person(
    state: &AppState,
    body: NewPerson,
) -> Result<StatusCode> {
    let admin = body.role == auth::ADMIN;
    let email = email_address(&body.email.unwrap_or_default())?;
    let name = body.account.unwrap_or_default().trim().to_ascii_lowercase();
    if !accounts::valid_name(&name) {
        return Err(invalid("invalid_username"));
    }
    let store = state.auth.store();
    let link = store
        .link()
        .await?
        .ok_or(AppError::Api(StatusCode::CONFLICT, "not_linked"))?;
    let taken = || AppError::Api(StatusCode::CONFLICT, "account_exists");
    if link.account_email.eq_ignore_ascii_case(&email) {
        return Err(invalid("owner_email"));
    }
    if store.members().await?.iter().any(|m| m.email == email) {
        return Err(AppError::Api(StatusCode::CONFLICT, "already_invited"));
    }
    let list = state.auth.accounts();
    if list.find(&name).is_some() || store.linux_user().await?.as_deref() == Some(name.as_str()) {
        return Err(taken());
    }
    state.remote.invite(&email).await?;
    let made = async {
        list.create(&name, &name, None).await?;
        if admin {
            list.allow_admin(&name, true)?;
        }
        if !store.add_member(&email, &body.role, &name).await? {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_invited"));
        }
        Ok(())
    }
    .await;
    if made.is_err() {
        let _ = state.remote.uninvite(&email).await;
    }
    made.map(|()| StatusCode::CREATED)
}

fn encoded(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            b => format!("%{b:02X}"),
        })
        .collect()
}

fn email_address(email: &str) -> Result<String> {
    let email = email.trim().to_lowercase();
    let valid = email.len() <= 254
        && email.split_once('@').is_some_and(|(name, domain)| {
            !name.is_empty() && domain.contains('.') && !domain.starts_with('.')
        })
        && !email.chars().any(|c| c.is_whitespace() || c.is_control());
    if valid {
        Ok(email)
    } else {
        Err(invalid("invalid_email"))
    }
}
