use axum::{extract::FromRequestParts, http::request::Parts, routing::any};

use super::scope::{On, Sees, Somewhere};
use super::*;
use crate::node::Hosted;
use crate::store::{BY_ROLES, DevToken, Hosting as _};
use crate::vaults::ServiceVaults as _;

pub(super) fn setup_routes(api: Router<AppState>) -> Router<AppState> {
    api.route("/setup/check", post(setup_check))
        .route("/setup/local", post(setup_local))
        .route("/setup/cloud", get(setup_view).post(setup_pair))
        .route("/setup/cloud/confirm", post(setup_confirm))
        .route("/setup/cloud/cancel", post(setup_cancel))
        .route("/setup/cloud/unlink", post(setup_unlink))
        .route("/setup/cluster/join", post(setup_join_cluster))
}

pub(super) fn routes(api: Router<AppState>) -> Router<AppState> {
    api.route("/containers", get(containers))
        .route("/dev/tokens", get(list_dev_tokens).post(create_dev_token))
        .route("/dev/tokens/{id}", delete(delete_dev_token))
        .route("/dev/check", get(dev_check))
        .route(
            "/dev/apps",
            post(dev_install).layer(axum::extract::DefaultBodyLimit::max(
                innos::native::MAX_BUNDLE,
            )),
        )
        .route("/dev/apps/{id}", delete(dev_uninstall))
        .route("/store/services", get(store))
        .route("/remote", get(remote).delete(unlink))
        .route("/remote/pair", post(pair))
        .route("/remote/confirm", post(confirm_pairing))
        .route("/remote/access", put(set_remote_access))
        .route("/tailscale", get(tailscale))
        .route("/tailscale/connect", post(connect_tailscale))
        .route("/tailscale/disconnect", post(disconnect_tailscale))
        .route("/tailscale/panel", put(add_panel).delete(remove_panel))
        .route(
            "/tailscale/services/{name}",
            put(add_to_tailnet).delete(remove_from_tailnet),
        )
        .route("/remote/cancel", post(cancel_pairing))
        .route("/services", get(list_services).post(install_service))
        .route("/found", get(list_found))
        .route("/found/{project}/import", post(import_found))
        .route("/jobs", get(jobs))
        .route("/services/{name}", delete(remove_service))
        .route("/services/{name}/export", post(export_service))
        .route("/services/{name}/move-here", post(move_service_here))
        .route("/services/{name}/give-up", post(give_up))
        .route("/services/{name}/backups/{id}/files", get(backup_files))
        .route(
            "/services/{name}/backups/{id}/files/{file}",
            get(backup_file),
        )
        .route("/backups/chunks/{chunk}", get(backup_chunk))
        .route("/backups/receive", post(receive_backup))
        .route("/backups/copies", get(backup_copies).put(set_backup_copies))
        .route("/services/{name}/access", put(set_service_access))
        .route("/services/{name}/embed", post(embed_service))
        .route("/services/{name}/version", put(change_version))
        .route("/services/{name}/settings", put(change_settings))
        .route("/services/{name}/domain", put(change_domain))
        .route("/sites/entry", get(site_entries).post(set_up_site_entry))
        .route("/visit", get(visit))
        .route("/services/{name}/deploy", put(redeploy_service))
        .route("/deploy/checkout", post(deploy_checkout))
        .route("/deploy/disks", get(list_disks))
        .route("/deploy/disks/{name}", delete(delete_disk))
        .route("/deploy/disks/ready", post(ready_disk))
        .route("/deploy/disks/release", post(release_disk))
        .route("/deploy/disks/providers/{name}/try", post(try_provider))
        .route("/edition", get(edition).put(set_edition))
        .route("/servers", get(list_servers))
        .route("/folders", get(list_folders).post(replicate_folder))
        .route("/folders/status", get(folder_status))
        .route("/folders/{id}", put(change_folder).delete(stop_replicating))
        .route("/servers/{server}/{*rest}", any(relay_to_server))
        .route(
            "/terminals",
            get(crate::terminal::list).post(crate::terminal::open),
        )
        .route("/terminals/ticket", post(crate::terminal::ticket))
        .route("/terminals/exec", get(crate::exec::socket))
        .route("/terminals/forward", get(crate::forward::socket))
        .route("/terminals/{id}", delete(crate::terminal::close))
        .route("/terminals/{id}/socket", get(crate::terminal::socket))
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
        .route("/cluster/servers/{id}/witness", put(set_witness))
        .route("/cluster/servers/{id}/labels", put(set_labels))
        .route("/cluster/servers/{id}/empty", get(emptying).put(set_empty))
        .route("/dev/deploy", get(dev_deployment).put(dev_apply_deploy))
        .route("/dev/deploy/plan", post(dev_plan_deploy))
        .route(
            "/dev/projects/{name}",
            get(dev_project)
                .put(dev_apply_project)
                .delete(dev_remove_project),
        )
        .route("/dev/projects/{name}/plan", post(dev_plan_project))
        .route(
            "/dev/projects/{name}/repository",
            delete(dev_forget_repository),
        )
        .route(
            "/deploy",
            get(deployment).put(apply_deploy).delete(stop_deploy),
        )
        .route("/deploy/plan", post(plan_deploy))
        .route("/deploy/activity", get(deploy_activity))
        .route("/deploy/git", put(connect_git).delete(disconnect_git))
        .route("/deploy/key", post(deploy_key))
        .route("/deploy/pull", post(pull_deploy))
        .route("/deploy/services/{name}/logs", get(service_history))
        .route("/services/{name}/stats", get(service_stats))
        .route("/services/{name}/load", get(service_load))
        .route("/services/{name}/logs", get(service_logs))
        .route("/services/{name}/mesh", get(service_mesh_ports))
        .route("/services/{name}/database", get(service_database))
        .route(
            "/services/{name}/database/query",
            post(service_database_query),
        )
        .route(
            "/services/{name}/database/tables",
            get(service_database_tables),
        )
        .route(
            "/services/{name}/database/imports",
            get(database_imports).post(start_database_import),
        )
        .route(
            "/services/{name}/database/imports/{inside}",
            delete(abort_database_import),
        )
        .route(
            "/services/{name}/database/imports/{inside}/cutover",
            post(cut_over_database_import),
        )
        .route(
            "/services/{name}/database/rewind",
            get(service_rewind_window).post(service_rewind),
        )
        .route(
            "/services/{name}/database/accounts",
            post(service_database_accounts),
        )
        .route(
            "/services/{name}/database/{action}",
            post(service_database_role),
        )
        .route("/deploy/databases/{name}/switch", post(switch_writer))
        .route(
            "/deploy/databases/{name}/connection",
            get(database_connection),
        )
        .route(
            "/deploy/databases/{name}/logins/{login}",
            get(database_login),
        )
        .route("/deploy/rollback", post(rollback_deploy))
        .route("/deploy/approve", post(approve_deploy))
        .route("/deploy/skip", post(skip_deploy))
        .route("/deploy/resume", post(resume_deploy))
        .route("/deploy/settings", put(deploy_settings))
        .route(
            "/deploy/services/{service}/secrets/{name}",
            put(set_service_secret).delete(delete_service_secret),
        )
        .route(
            "/deploy/services/{service}/vault",
            delete(forget_service_vault),
        )
        .route(
            "/deploy/projects/{project}/secrets/{name}",
            put(set_project_secret).delete(delete_project_secret),
        )
        .route("/deploy/move-now", post(move_now))
        .route("/deploy/rollout", post(steer_rollout))
        .route("/deploy/tunnel", put(set_tunnel).delete(remove_tunnel))
        .route("/deploy/certificates/retry", post(retry_certificates))
        .route("/cluster/servers/{id}/entry", put(set_entry))
        .route("/entry/status", get(entry_status))
        .route("/backups", get(list_backups))
        .route(
            "/backups/schedule",
            get(backup_schedule).put(set_backup_schedule),
        )
        .route("/services/{name}/backups", post(back_up_service))
        .route("/services/{name}/backups/{id}", delete(delete_backup))
        .route(
            "/services/{name}/backups/{id}/restore",
            post(restore_backup),
        )
        .route("/services/{name}/{action}", post(service_action))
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

pub struct SetupCode;

impl FromRequestParts<Node> for SetupCode {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &Node) -> Result<Self> {
        let ConnectInfo(address) = ConnectInfo::<SocketAddr>::from_request_parts(parts, state)
            .await
            .map_err(AppError::internal)?;
        let code = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Setup "))
            .unwrap_or_default()
            .to_owned();
        if state.cluster.settled().await {
            return Err(AppError::Api(StatusCode::CONFLICT, "in_cluster"));
        }
        let key = format!("setup:{}", address.ip());
        state.limiter.peek(&key, 10)?;
        let checked = state.auth.check_code(&code).await;
        if checked.is_err() {
            state.limiter.check(key, 10)?;
        }
        checked.map(|()| Self)
    }
}

async fn setup_check(_: SetupCode) -> StatusCode {
    StatusCode::NO_CONTENT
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

async fn store(State(state): State<AppState>, _: Anyone) -> Result<Response> {
    let services = state.cloud.services().await?;
    let headers = [(header::CONTENT_TYPE, "application/json")];
    Ok((headers, services).into_response())
}

struct ByLeader {
    person: User,
    client: SocketAddr,
    leader: Option<u64>,
}

impl FromRequestParts<AppState> for ByLeader {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        let person = current_user(parts, &state.core).await?;
        let client = match parts.extensions.get::<ConnectInfo<SocketAddr>>() {
            Some(ConnectInfo(client)) => *client,
            None => SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let relayed = parts.extensions.get::<Forwarded>().is_some();
        let me = state.cluster.me().await;
        let leader = state.cluster.leader_id().await;
        Ok(Self { person, client, leader: leader.filter(|id| !relayed && Some(*id) != me) })
    }
}

impl ByLeader {
    async fn ask(&self, state: &AppState, method: &str, path: &str, body: Option<Value>) -> Result<Option<Response>> {
        let Some(leader) = self.leader else {
            return Ok(None);
        };
        relayed(state, leader, &self.person, self.client, method, path.to_owned(), body)
            .await
            .map(Some)
    }
}

async fn remote(State(state): State<AppState>, _: SignedIn, leader: ByLeader) -> Result<Response> {
    if let Ok(Some(answer)) = leader.ask(&state, "GET", "/api/remote", None).await {
        return Ok(answer);
    }
    Ok(Json(state.remote.view().await?).into_response())
}

async fn pair(State(state): State<AppState>, _: Admin, leader: ByLeader) -> Result<Response> {
    if let Some(answer) = leader.ask(&state, "POST", "/api/remote/pair", None).await? {
        return Ok(answer);
    }
    to_completion(async move {
        state.remote.start().await?;
        Ok(Json(state.remote.view().await?).into_response())
    })
    .await
}

#[derive(Serialize, Deserialize)]
struct ConfirmPairing {
    account_id: String,
}

async fn confirm_pairing(
    State(state): State<AppState>,
    _: Admin,
    Person(user): Person,
    leader: ByLeader,
    Json(body): Json<ConfirmPairing>,
) -> Result<StatusCode> {
    if leader.ask(&state, "POST", "/api/remote/confirm", Some(json!(body))).await?.is_some() {
        return Ok(StatusCode::NO_CONTENT);
    }
    let account = body.account_id.clone();
    let remote = state.remote.clone();
    to_completion(async move { remote.confirm(&body.account_id).await }).await?;
    let store = state.core.auth.store();
    if store.mode().await? == Mode::Local
        && store.cloud_id_of(&user.id).await?.is_none()
        && store.user_by_cloud_id(&account).await?.is_none()
    {
        store.set_cloud_id(&user.id, Some(&account)).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel_pairing(State(state): State<AppState>, _: Admin, leader: ByLeader) -> Result<StatusCode> {
    if leader.ask(&state, "POST", "/api/remote/cancel", None).await?.is_some() {
        return Ok(StatusCode::NO_CONTENT);
    }
    to_completion(async move { state.remote.cancel().await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, Deserialize)]
struct RemoteAccess {
    on: bool,
}

async fn set_remote_access(
    State(state): State<AppState>,
    _: Admin,
    leader: ByLeader,
    Json(body): Json<RemoteAccess>,
) -> Result<StatusCode> {
    if leader.ask(&state, "PUT", "/api/remote/access", Some(json!(body))).await?.is_some() {
        return Ok(StatusCode::NO_CONTENT);
    }
    if !body.on
        && state.core.auth.store().mode().await? == Mode::Cloud
        && state.tailscale.view().panel_host().is_none()
    {
        return Err(only_way_in());
    }
    state.remote.set_access(body.on).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn only_way_in() -> AppError {
    AppError::Api(StatusCode::CONFLICT, "only_way_in")
}

async fn tailscale(
    State(state): State<AppState>,
    _: May<needs::Deploy>,
) -> Json<crate::tailscale::Snapshot> {
    Json(state.tailscale.view())
}

#[derive(Deserialize)]
struct ConnectTailscale {
    auth_key: Option<String>,
}

async fn connect_tailscale(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<ConnectTailscale>,
) -> Result<Json<crate::tailscale::Snapshot>> {
    Ok(Json(state.tailscale.connect(body.auth_key).await?))
}

async fn disconnect_tailscale(State(state): State<AppState>, _: Admin) -> Result<StatusCode> {
    if state.remote.needs_tailnet().await? {
        return Err(only_way_in());
    }
    state.tailscale.disconnect().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_panel(
    State(state): State<AppState>,
    _: May<needs::Deploy>,
    Json(body): Json<ConnectTailscale>,
) -> Result<Json<crate::tailscale::Snapshot>> {
    Ok(Json(state.tailscale.add_panel(body.auth_key).await?))
}

async fn remove_panel(
    State(state): State<AppState>,
    _: May<needs::Deploy>,
) -> Result<Json<crate::tailscale::Snapshot>> {
    if state.tailscale.view().magic().is_none() && state.remote.needs_tailnet().await? {
        return Err(only_way_in());
    }
    Ok(Json(state.tailscale.remove_panel().await?))
}

async fn add_to_tailnet(
    State(state): State<AppState>,
    _: May<needs::Deploy>,
    Path(name): Path<String>,
) -> Result<Json<crate::tailscale::Snapshot>> {
    Ok(Json(state.tailscale.add(&name).await?))
}

async fn remove_from_tailnet(
    State(state): State<AppState>,
    _: May<needs::Deploy>,
    Path(name): Path<String>,
) -> Result<Json<crate::tailscale::Snapshot>> {
    Ok(Json(state.tailscale.remove(&name).await?))
}

#[derive(Deserialize)]
struct SetServiceAccess {
    port: Option<u16>,
    public: bool,
    local: bool,
    #[serde(default)]
    embed: bool,
}

async fn set_service_access(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Json(body): Json<SetServiceAccess>,
) -> Result<StatusCode> {
    let access = ServiceAccess {
        name,
        port: body.port,
        public: body.public,
        local: body.local,
        embed: body.embed,
        screen: None,
    };
    to_completion(async move { state.services.set_access(access).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn embed_service(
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

async fn unlink(State(state): State<AppState>, _: Admin, leader: ByLeader) -> Result<StatusCode> {
    if leader.ask(&state, "DELETE", "/api/remote", None).await?.is_some() {
        return Ok(StatusCode::NO_CONTENT);
    }
    to_completion(async move { state.remote.unlink().await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_services(
    State(state): State<AppState>,
    _: Anyone,
    who: Caller,
) -> Result<Json<Vec<Service>>> {
    let sees = Sees::on_machine(&state, &who).await;
    let mut services = state.services.known_list().await?;
    services.retain(|service| sees.service(service.name()));
    let me = state.cluster.me().await;
    let sites = state
        .cluster
        .traffic_state()
        .await
        .map(|t| t.sites)
        .unwrap_or_default();
    for service in &mut services {
        service.domain = sites
            .iter()
            .find(|(_, site)| Some(site.server) == me && site.service == service.name())
            .map(|(domain, _)| domain.clone());
    }
    Ok(Json(services))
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
    let job = state.services.begin(&name, "settings")?;
    let work = async move { state.services.update(job, &name, &body.compose, to).await };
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
    let job = state.services.begin(&name, "update")?;
    let work = async move { state.services.update(job, &name, &body.compose, to).await };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

#[derive(Deserialize)]
struct VisitTo {
    to: String,
}

async fn visit(State(state): State<AppState>, Anyone(user): Anyone, Query(asked): Query<VisitTo>) -> Result<Response> {
    let to = crate::visitors::send_on(&state, &user, &asked.to).await?;
    let to = to.ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_found"))?;
    Ok(crate::gate::redirect(&to, &[]))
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
    let job = state.services.begin(&name, "domain")?;
    let work = async move {
        if uses_domain {
            let to = FromStore {
                version: String::new(),
                timezone: body.timezone.unwrap_or_default(),
                web_port: None,
                settings: BTreeMap::new(),
                domain: body.domain.clone(),
            };
            state.services.update(job, &name, &body.compose, to).await?;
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
    database_settings: BTreeMap<String, String>,
    #[serde(default)]
    database_tls: bool,
    #[serde(default)]
    database_limits: crate::databases::Limits,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    numbers: Option<Vec<u16>>,
    #[serde(default)]
    instances: u16,
    #[serde(default)]
    copies: u16,
    #[serde(default)]
    surge: bool,
    disks: Option<BTreeMap<String, crate::deploy::disks::Mounted>>,
}

#[derive(Deserialize)]
struct DeployInstall {
    #[serde(default)]
    background: bool,
    revision: Option<String>,
    #[serde(flatten)]
    deployed: Deployed,
}

pub(super) fn checked_secrets(secrets: &BTreeMap<String, String>) -> Result<()> {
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
    state: &Hosted,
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
        state.services.render(name, &file, secrets).await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    rendered
}

async fn deployed_compose(
    state: &Hosted,
    name: &str,
    deployed: &Deployed,
) -> Result<Option<String>> {
    checked_secrets(&deployed.secrets)?;
    if let Some(database) = &deployed.database {
        if database.image().is_none() {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_database"));
        }
        if deployed
            .database_settings
            .iter()
            .any(|(key, value)| crate::databases::setting_problem(key, value).is_some())
            || deployed.database_limits.problem().is_some()
        {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_database"));
        }
        let mut compose = database.compose_with(
            &deployed.database_settings,
            deployed.database_tls,
            &deployed.database_limits,
        );
        if state.services.docker_api().checks_starts().await {
            compose = crate::databases::Database::check_less(&compose);
        }
        let compose = rendered_inline(state, name, &compose, &deployed.secrets).await?;
        return with_disks(compose, deployed).map(Some);
    }
    let Some(container) = &deployed.container else {
        return Ok(None);
    };
    if !container.problems().is_empty()
        || deployed.instances > crate::deploy::MAX_SCALE
        || (deployed.instances > 1 && !container.volumes.is_empty() && deployed.numbers.is_none())
        || deployed.numbers.as_ref().is_some_and(|numbers| {
            numbers.is_empty() || numbers.iter().any(|n| *n >= deployed.copies)
        })
    {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_service"));
    }
    crate::kept::hold(state, name, container, &deployed.secrets).await?;
    let checkout = match (container.from_repo(), &deployed.repo) {
        (false, _) => None,
        (true, Some(repo)) => {
            let git = crate::deploy::git::Git::new(&state.services, &state.data_dir);
            Some(git.checkout(&repo.repo, &repo.commit).await?)
        }
        (true, None) => {
            return Err(crate::failed::git(
                "this service is built from the repository, but no repository was sent".into(),
            ));
        }
    };
    container
        .compose_copies(
            name,
            checkout.as_deref(),
            &deployed.secrets,
            &deployed.env,
            match deployed.numbers.as_deref() {
                Some(numbers) => crate::deploy::Copies::Numbered {
                    numbers,
                    of: deployed.copies,
                },
                None => crate::deploy::Copies::Same(deployed.instances.max(1)),
            },
        )
        .await
        .map_err(crate::failed::git)
        .and_then(|compose| with_disks(compose, deployed))
        .map(Some)
}

fn with_disks(compose: String, deployed: &Deployed) -> Result<String> {
    match &deployed.disks {
        Some(disks) => crate::deploy::disks::on_disks(&compose, disks)
            .ok_or(AppError::Api(StatusCode::BAD_REQUEST, "invalid_disk")),
        None => Ok(compose),
    }
}

async fn install_service(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Json(mut body): Json<Install>,
) -> Result<StatusCode> {
    let deploy = body.deploy.take();
    if deploy.is_some() && !crate::services::valid_name(&body.name) {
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
    let job = state.services.begin(&body.name, "install")?;
    let work = async move {
        if let Some(deploy) = &deploy
            && !state.services.exists(&body.name).await
        {
            state
                .services
                .mark_deployed(&crate::store::DeployedService {
                    name: body.name.clone(),
                    background: deploy.background,
                    revision: None,
                })
                .await?;
        }
        state
            .services
            .install(job, &body.name, &body.compose, opens, from)
            .await?;
        if let Some(domain) = &body.domain {
            crate::sites::register(&state, &body.name, domain).await?;
        }
        if let Some(deploy) = deploy {
            state
                .services
                .mark_deployed(&crate::store::DeployedService {
                    name: body.name.clone(),
                    background: deploy.background,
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
    background: bool,
    revision: Option<String>,
    #[serde(flatten)]
    deployed: Deployed,
}

async fn redeploy_service(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<Redeploy>,
) -> Result<StatusCode> {
    if !crate::services::valid_name(&name) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    let compose = deployed_compose(&state, &name, &body.deployed).await?;
    let deployed = crate::store::DeployedService {
        name: name.clone(),
        background: body.background,
        revision: body.revision,
    };
    let Some(compose) = compose else {
        state.services.mark_deployed(&deployed).await?;
        return Ok(StatusCode::NO_CONTENT);
    };
    let job = state.services.begin(&name, "update")?;
    let work = async move {
        if !state.services.is_deployed(&name).await? {
            state
                .services
                .mark_deployed(&crate::store::DeployedService {
                    revision: None,
                    ..deployed.clone()
                })
                .await?;
        }
        let surge = body.deployed.surge && body.deployed.numbers.is_none();
        state.services.redeploy(job, &name, &compose, surge).await?;
        state.services.mark_deployed(&deployed).await
    };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

async fn ready_disk(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<crate::services::disks::Prepare>,
) -> Result<StatusCode> {
    to_completion(async move { state.services.prepare_disk(&body).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn release_disk(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<crate::deploy::disks::Mounted>,
) -> Result<StatusCode> {
    to_completion(async move { state.services.release_disk(&body).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_disks(
    State(state): State<AppState>,
    _: May<needs::Servers>,
) -> Result<Json<Vec<Value>>> {
    let deploy = state.cluster.deploy_state().await.unwrap_or_default();
    let servers = state.cluster.view().await?.map(|view| view.servers).unwrap_or_default();
    let used = state.cluster.read_deploy(&deploy).or_default();
    Ok(Json(
        deploy
            .disks
            .iter()
            .map(|(name, disk)| {
                let on = disk.server.map(|id| id.to_string());
                json!({
                    "name": name,
                    "service": disk.service,
                    "volume": disk.volume,
                    "cloud": disk.cloud,
                    "zone": disk.zone,
                    "size": disk.size,
                    "server": servers.iter().find(|s| Some(&s.id) == on.as_ref()).map(|s| s.name.clone()),
                    "used": disk_used(&used, &deploy.placed, disk),
                })
            })
            .collect(),
    ))
}

fn disk_used(
    spec: &crate::deploy::Spec,
    placed: &BTreeMap<String, std::collections::BTreeSet<u64>>,
    disk: &crate::deploy::disks::Disk,
) -> bool {
    let Some(service) = spec.services.get(&disk.service) else {
        return false;
    };
    if service.database.is_some() {
        let copies = placed.get(&disk.service);
        let spare = copies.is_some_and(|on| {
            on.len() >= service.running() && !disk.server.is_some_and(|server| on.contains(&server))
        });
        return !spare;
    }
    service.container().is_some_and(|container| container.volumes.contains_key(&disk.volume))
}

#[derive(Deserialize)]
struct TryProvider {
    server: String,
}

async fn try_provider(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Path(name): Path<String>,
    Json(body): Json<TryProvider>,
) -> Result<Json<Value>> {
    let now = crate::deploy::run::current(&state)
        .await?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    if !now.spec.providers.contains_key(&name) {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "provider_not_found"));
    }
    let steps = to_completion(async move {
        crate::deploy::providers::try_on(&state, &now.spec, &name, &body.server)
            .await
            .map_err(crate::failed::disk)
    })
    .await?;
    Ok(Json(json!({ "steps": steps })))
}

async fn delete_disk(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let deploy = state.cluster.deploy_state().await.unwrap_or_default();
    let disk = deploy
        .disks
        .get(&name)
        .cloned()
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "disk_not_found"))?;
    let reading = state.cluster.read_deploy(&deploy);
    let leaving = deploy.retired.contains(&disk.service);
    if !reading.is_current() || disk_used(&reading.or_default(), &deploy.placed, &disk) || leaving {
        return Err(AppError::Api(StatusCode::CONFLICT, "disk_in_use"));
    }
    to_completion(async move {
        let up = state.cluster.view().await?.is_some_and(|view| {
            view.servers.iter().any(|s| {
                Some(&s.id) == disk.server.map(|id| id.to_string()).as_ref()
                    && s.health == crate::cluster::Health::Up
            })
        });
        if let Some(server) = disk.server.filter(|_| up) {
            crate::deploy::disks::let_go(&state, &disk.service, server).await?;
        }
        let cloud = crate::deploy::disks::cloud_of(&state, &disk.cloud, None)
            .await
            .map_err(crate::failed::disk)?;
        let hosted: &Hosted = &state;
        crate::deploy::disks::forget(&cloud, hosted, &name, &disk)
            .await
            .map_err(crate::failed::disk)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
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
        let git = crate::deploy::git::Git::new(&state.services, &state.data_dir);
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
                tracing::debug!(%error, "service job");
            }
        });
        return Ok(StatusCode::ACCEPTED);
    }
    to_completion(work).await?;
    Ok(done)
}

async fn jobs(State(state): State<AppState>, _: Anyone, who: Caller) -> Json<Vec<Job>> {
    let sees = Sees::on_machine(&state, &who).await;
    let mut jobs = state.services.jobs.list();
    jobs.retain(|job| sees.service(&job.name));
    Json(jobs)
}

#[derive(Deserialize)]
struct Remove {
    delete_volumes: bool,
}

async fn list_found(State(state): State<AppState>, _: Admin) -> Result<Json<Others>> {
    Ok(Json(state.services.others().await?))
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
    let job = state.services.begin(&body.name, "install")?;
    let work = async move {
        state
            .services
            .import(job, &project, &body.name, body.embed)
            .await
    };
    respond(&headers, StatusCode::CREATED, work).await
}

async fn remove_service(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<Remove>,
) -> Result<StatusCode> {
    let job = state.services.begin(&name, "remove")?;
    let work = async move {
        state
            .services
            .remove(job, &name, body.delete_volumes)
            .await?;
        crate::sites::release(&state, &name).await
    };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

async fn export_service(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    let job = state.services.begin(&name, "backup")?;
    let services = state.services.clone();
    let (id, running) =
        to_completion(async move { services.back_up_for_move(job, &name).await }).await?;
    Ok(Json(json!({ "id": id, "running": running })))
}

async fn backup_files(
    State(state): State<AppState>,
    _: Admin,
    Path((name, id)): Path<(String, String)>,
) -> Result<Json<Vec<String>>> {
    Ok(Json(state.services.backup_files(&name, &id).await?))
}

async fn backup_file(
    State(state): State<AppState>,
    _: Admin,
    Path((name, id, file)): Path<(String, String, String)>,
) -> Result<Response> {
    let path = state.services.backup_file(&name, &id, &file).await?;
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
    let path = state.services.chunk_file(&chunk).await?;
    let bytes = tokio::fs::read(path).await?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

#[derive(Deserialize)]
struct MoveHere {
    from: String,
}

pub async fn relayed(
    state: &Hosted,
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
    state: &Hosted,
    source: u64,
    person: &User,
    client: SocketAddr,
    name: &str,
    id: &str,
) -> Result<()> {
    let get = |path: String| relayed(state, source, person, client, "GET", path, None);
    let listed =
        relayed_json(get(format!("/api/services/{name}/backups/{id}/files")).await?).await?;
    let dir = state.services.incoming_backup(name, id).await?;
    for file in listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if file.contains('/') || file.starts_with('.') {
            return Err(AppError::internal("unexpected backup file"));
        }
        let response = get(format!("/api/services/{name}/backups/{id}/files/{file}")).await?;
        let mut out = tokio::fs::File::create(dir.join(file)).await?;
        let mut body = response.into_body();
        while let Some(frame) = http_body_util::BodyExt::frame(&mut body).await {
            if let Ok(data) = frame.map_err(AppError::internal)?.into_data() {
                tokio::io::AsyncWriteExt::write_all(&mut out, &data).await?;
            }
        }
        tokio::io::AsyncWriteExt::flush(&mut out).await?;
    }
    for chunk in state.services.missing_chunks(&dir).await? {
        let response = get(format!("/api/backups/chunks/{chunk}")).await?;
        let packed = http_body_util::BodyExt::collect(response.into_body())
            .await
            .map_err(AppError::internal)?
            .to_bytes();
        state
            .services
            .receive_chunk(&chunk, packed.to_vec())
            .await?;
    }
    Ok(())
}

async fn move_service_here(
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
    let job = state.services.begin(&name, "move")?;
    if state
        .data_dir
        .join("services")
        .join(&name)
        .join("compose.yaml")
        .exists()
    {
        job.finish(&Err(AppError::Api(StatusCode::CONFLICT, "service_exists")));
        return Err(AppError::Api(StatusCode::CONFLICT, "service_exists"));
    }
    let work = async move {
        let call = |method: &'static str, path: String, body: Option<Value>| {
            relayed(&state, source, &person, client, method, path, body)
        };
        let mut was_running = false;
        let result = async {
            job.step("copying");
            let exported =
                relayed_json(call("POST", format!("/api/services/{name}/export"), None).await?)
                    .await?;
            was_running = exported["running"].as_bool().unwrap_or(false);
            let id = exported["id"]
                .as_str()
                .ok_or_else(|| AppError::internal("no backup id"))?
                .to_owned();
            pull_backup(&state, source, &person, client, &name, &id).await?;
            state.services.finish_incoming(&name, &id).await?;
            state.services.restore_moved(&job, &name, &id).await?;
            job.step("removing_original");
            call(
                "DELETE",
                format!("/api/services/{name}"),
                Some(json!({ "delete_volumes": true })),
            )
            .await?;
            Ok(())
        }
        .await;
        if result.is_err()
            && was_running
            && let Err(error) = call("POST", format!("/api/services/{name}/start"), None).await
        {
            tracing::warn!(%error, service = name, "starting the original again after a failed move");
        }
        job.finish(&result);
        result
    };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

#[derive(Deserialize)]
struct Receive {
    from: String,
    service: String,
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
    if state.services.has_backup(&body.service, &body.id).await {
        return Ok(StatusCode::NO_CONTENT);
    }
    to_completion(async move {
        pull_backup(&state, source, &person, client, &body.service, &body.id).await?;
        state.services.accept_copy(&body.service, &body.id).await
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
        copies: state.services.backup_copies().await?,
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
    state.services.set_backup_copies(body.copies).await?;
    state.services.backed_up.send_modify(|count| *count += 1);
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

async fn list_servers(State(state): State<AppState>, _: Anyone) -> Result<Json<Value>> {
    let servers = state
        .cluster
        .view()
        .await?
        .map(|view| {
            view.servers
                .into_iter()
                .map(|s| {
                    let host = s.address.rsplit_once(':').map_or(s.address.as_str(), |(h, _)| h);
                    json!({ "id": s.id, "name": s.name, "me": s.me, "health": s.health, "host": host, "primary": s.primary, "witness": s.witness })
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
    let first = |name| files::query_values(&query, name).and_then(|v| v.into_iter().next());
    let terminal = rest.starts_with("terminals/");
    let ticket = first("ticket").filter(|_| terminal);
    if rest == "terminals/exec" && ticket.is_none() {
        return Err(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"));
    }
    let person = match (first("key"), ticket) {
        (_, Some(ticket)) => state
            .terminals
            .redeem(&ticket)
            .ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))?,
        (Some(key), None) => state
            .auth
            .media_user(&key)
            .await?
            .ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))?,
        (None, None) => caller(&mut parts, &state.core).await?.user,
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty() && !pair.starts_with("key=") && !(terminal && pair.starts_with("ticket=")))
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
    edition: innos::edition::Edition,
}

async fn edition(State(state): State<AppState>, _: Somewhere<needs::See>) -> Json<Value> {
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

async fn cluster(
    State(state): State<AppState>,
    _: Somewhere<needs::See>,
) -> Result<Json<Value>> {
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

async fn cluster_home(state: &Hosted, headers: &HeaderMap) -> Option<String> {
    if let Some(link) = state.remote.accessible().await {
        return Some(format!("https://{}", link.address));
    }
    let host = headers.get(header::HOST)?.to_str().ok()?;
    host.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        .then(|| format!("https://{host}"))
}

async fn remember_home(state: &Hosted, headers: &HeaderMap) {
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
        cluster.set_edition(innos::edition::Edition::Pro).await?;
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

#[derive(Deserialize)]
struct Recover {
    #[serde(default)]
    force: bool,
}

async fn recover_cluster(
    State(state): State<AppState>,
    _: Admin,
    body: Option<Json<Recover>>,
) -> Result<Json<Value>> {
    let force = body.is_some_and(|Json(body)| body.force);
    let cluster = state.cluster.clone();
    to_completion(async move { cluster.recover(force).await }).await?;
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

#[derive(Deserialize)]
struct Primary {
    server: Option<String>,
}

async fn set_primary(
    State(state): State<AppState>,
    _: May<needs::Servers>,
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

#[derive(Deserialize)]
struct Witness {
    witness: bool,
}

async fn set_witness(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Path(id): Path<String>,
    Json(body): Json<Witness>,
) -> Result<Json<Value>> {
    let id = id
        .parse()
        .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
    state.cluster.set_witness(id, body.witness).await?;
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

#[derive(Deserialize)]
struct Labels {
    zone: Option<String>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

async fn set_labels(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Path(id): Path<String>,
    Json(body): Json<Labels>,
) -> Result<Json<Value>> {
    let id = id
        .parse()
        .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
    let set = crate::cluster::Traits {
        arch: None,
        zone: body.zone.filter(|zone| !zone.is_empty()),
        labels: body.labels,
    };
    state.cluster.describe(id, set).await?;
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

#[derive(Deserialize)]
struct Empty {
    empty: bool,
}

async fn set_empty(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Path(id): Path<String>,
    Json(body): Json<Empty>,
) -> Result<Json<Value>> {
    let id = id
        .parse()
        .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
    state.cluster.set_empty(id, body.empty).await?;
    Ok(Json(json!({ "cluster": state.cluster.view().await? })))
}

async fn emptying(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let view = state.cluster.view().await?;
    let listed = view.as_ref().and_then(|v| v.servers.iter().find(|s| s.id == id));
    let missing = AppError::Api(StatusCode::NOT_FOUND, "server_not_found");
    let (Some(listed), Ok(node)) = (listed, id.parse()) else {
        return Err(missing);
    };
    let staying = crate::emptying::staying(&state, node).await?;
    Ok(Json(json!({ "empty": listed.empty, "staying": staying })))
}

async fn leave_cluster(State(state): State<AppState>, _: Admin)-> Result<Json<Value>> {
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
    #[serde(default)]
    skip_checks: bool,
}

/// Only someone who may do everything can deploy without asking the deploy file's checks.
fn skips_checks(who: &Caller, wanted: bool) -> Result<bool> {
    match wanted && !who.reach.covers(&innos::roles::Reach::full()) {
        true => Err(AppError::Api(StatusCode::FORBIDDEN, "checks_need_admin")),
        false => Ok(wanted),
    }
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

fn items_json(
    now: &crate::deploy::run::Current,
    tunnels: &std::collections::BTreeMap<String, String>,
) -> Vec<Value> {
    use crate::deploy::{Kind, Source};
    now.spec
        .services
        .iter()
        .map(|(name, service)| {
            let from = match &service.source {
                Source::Store(id) => format!("store:{id}"),
                Source::Container(container) => container.describe(),
                Source::Database => service
                    .database
                    .as_ref()
                    .map(|db| format!("{} {}", db.engine.name(), db.version))
                    .unwrap_or_default(),
            };
            let on = service.on.describe();
            let servers: Vec<Value> = crate::deploy::plan::holders(&now.world, name)
                .into_iter()
                .map(|server| {
                    let installed = now
                        .world
                        .services
                        .get(&server.id)
                        .and_then(|services| services.iter().find(|a| &a.name == name));
                    json!({
                        "id": server.id.to_string(),
                        "name": server.name,
                        "up": server.up,
                        "status": installed.map(|a| a.status.clone()),
                        "version": installed.and_then(|a| a.version.clone()),
                        "revision": installed.and_then(|a| a.revision.clone()),
                        "running": installed.map(|a| match service.stacks() {
                            true => a.running,
                            false => usize::from(a.status == "running"),
                        }),
                        "temporary": server.temporary,
                    })
                })
                .collect();
            let database = service.database.as_ref().map(|db| {
                let used_by: Vec<&String> = now
                    .spec
                    .services
                    .iter()
                    .filter(|(_, other)| other.databases.contains_key(name))
                    .map(|(other, _)| other)
                    .collect();
                json!({
                    "engine": db.engine,
                    "version": db.version,
                    "port": db.engine.client_port(service.tls),
                    "address": crate::databases::address(name),
                    "pool": service.limits.pool.map(|_| {
                        format!("{}:{}", crate::databases::address(name), crate::databases::POOL_PORT)
                    }),
                    "reads": (db.engine == crate::databases::Engine::Postgres
                        && !now.spec.services.contains_key(&crate::databases::read_name(name)))
                    .then(|| crate::databases::address(&crate::databases::read_name(name))),
                    "used_by": used_by,
                    "writer": now.state.writers.get(name).map(|w| json!({
                        "server": w.server.to_string(),
                        "since": w.since,
                        "took_over_from": w.took_over_from.map(|id| id.to_string()),
                    })),
                })
            });
            let kind = match (&database, service.kind) {
                (Some(_), _) => "database",
                (None, Kind::Background) => "background",
                (None, Kind::Shown) => "service",
            };
            let from = match &service.database {
                Some(db) => format!("{} {}", db.engine.name(), db.version),
                None => from,
            };
            json!({
                "name": name,
                "project": now.spec.project_of(name),
                "short": now.spec.short(name),
                "kind": kind,
                "database": database,
                "databases": service.databases.keys().collect::<Vec<_>>(),
                "uses": now.spec.uses(name),
                "group": now.spec.group(name),
                "from": from,
                "on": on,
                "copies": crate::deploy::plan::running(name, service, &now.world),
                "every": service.every,
                "rollout": crate::deploy::rollout::view(&now.spec, &now.state, name),
                "next_of": now.spec.rollouts.from.get(name),
                "scale": service.scale,
                "priority": service.priority,
                "secrets": service.secrets,
                "heal_after": service.heal_after.map(|d| d.as_secs()),
                "moving_now": now.state.hurry.contains(name),
                "ports": now.state.ports.get(name).cloned().unwrap_or_default(),
                "udp": service.container().map(|c| c.udp.clone()).unwrap_or_default(),
                "servers": servers,
                "tunnel": service.tunnel.as_ref().map(|secret| json!({
                    "secret": secret,
                    "problem": tunnels.get(&crate::project_tunnels::key_for(&now.spec, name)),
                })),
            })
        })
        .collect()
}

fn activity_json(state: &Hosted) -> Value {
    let mut activity = serde_json::to_value(state.deployer.activity()).unwrap_or_default();
    activity["issuing"] = serde_json::to_value(state.deployer.front.issuing()).unwrap_or_default();
    activity["scaled"] = serde_json::to_value(state.deployer.scaler.last()).unwrap_or_default();
    activity["autoscale"] =
        serde_json::to_value(state.deployer.autoscaler.status()).unwrap_or_default();
    activity
}

async fn autoscale_json(state: &Hosted, spec: &crate::deploy::Spec, activity: &Value) -> Value {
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

async fn leader_activity(state: &Hosted) -> Value {
    if state.cluster.leader_id().await == state.cluster.me().await {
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

async fn service_vaults_json(state: &Hosted, spec: &crate::deploy::Spec) -> Result<Value> {
    let mut names: std::collections::BTreeSet<String> = spec
        .services
        .iter()
        .filter(|(_, service)| !matches!(service.source, crate::deploy::Source::Store(_)))
        .map(|(name, _)| name.clone())
        .collect();
    names.extend(spec.jobs.keys().cloned());
    names.extend(state.vaults.service_vaults().await?);
    let mut locked = false;
    let mut services = Vec::new();
    for service in names {
        let wanted = spec.services.get(&service);
        let needs = wanted
            .map(|w| w.secrets.clone())
            .or_else(|| spec.jobs.get(&service).map(|j| j.secrets.clone()))
            .unwrap_or_default();
        let (own, own_locked) = match state.vaults.service_secrets(&service).await {
            Ok(found) => (found.unwrap_or_default(), false),
            Err(_) => (Vec::new(), true),
        };
        let lookup = spec.lookup(&service);
        let resolved = match state.vaults.resolve_in(&lookup, &needs).await {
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
                let place = resolved.get(name).map(|(_, place)| *place);
                json!({
                    "name": name,
                    "from": place,
                    "vault": match place {
                        Some(crate::vaults::Place::Vault) => name.split_once('/').map(|(vault, _)| vault),
                        place => place.and_then(|place| lookup.owner(place)),
                    },
                })
            })
            .collect();
        services.push(json!({
            "service": service,
            "project": lookup.project,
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
    let mut project_names: std::collections::BTreeSet<String> =
        spec.projects.keys().cloned().collect();
    project_names.extend(state.vaults.project_vaults().await?);
    let mut projects = Vec::new();
    for project in project_names {
        let (own, own_locked) = match state.vaults.project_secrets(&project).await {
            Ok(found) => (found.unwrap_or_default(), false),
            Err(_) => (Vec::new(), true),
        };
        locked |= own_locked;
        projects.push(json!({
            "project": project,
            "own": own,
            "removed": !spec.projects.contains_key(&project),
            "locked": own_locked,
        }));
    }
    Ok(json!({ "locked": locked, "shared": shared, "services": services, "projects": projects }))
}

async fn traffic_json(
    state: &Hosted,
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
    let own = state.deployer.front.own.read().unwrap().clone();
    let certificate = |domain: &str| match own.get(domain).filter(|own| own.key.is_some()) {
        Some(own) => Some(json!({ "expires_at": own.expires_at.unwrap_or_default(), "issued_at": 0, "own": true })),
        None => traffic
            .certificates
            .get(domain)
            .map(|c| json!({ "expires_at": c.expires_at, "issued_at": c.issued_at })),
    };
    let tunnels = crate::project_tunnels::problems(state).await;
    let records = crate::dns::problems(state).await;
    let mut domains: Vec<Value> = spec
        .routes()
        .into_iter()
        .map(|(domain, service)| {
            let host = crate::deploy::address::host(&domain);
            let key = |publisher| crate::project_tunnels::key_for(spec, publisher);
            let (through, problem) = if let Some(publisher) = spec.tunnel_for(host) {
                (Some("tunnel"), tunnels.get(&key(publisher)))
            } else if let Some((publisher, _)) = spec.dns_for(host) {
                (Some("dns"), records.get(&key(publisher)))
            } else {
                (None, None)
            };
            let problem = own.get(host).and_then(|own| own.problem.as_ref()).or(problem);
            let visitors = spec.services.get(&service).and_then(|service| service.visitors.as_ref());
            json!({
                "rules": visitors.map(crate::deploy::visitors::Visitors::told).unwrap_or_default(),
                "domain": domain,
                "service": service,
                "ports": deploy.ports.get(&service).cloned().unwrap_or_default(),
                "certificate": certificate(host),
                "through": through,
                "sealed": spec.is_sealed(host),
                "problem": problem,
            })
        })
        .collect();
    domains.extend(spec.identity.iter().map(|domain| {
        json!({
            "rules": ["Clouds check here who a service is"],
            "domain": domain,
            "service": "",
            "ports": [],
            "certificate": certificate(domain),
        })
    }));
    domains.extend(traffic.sites.iter().map(|(domain, site)| {
        json!({
            "domain": domain,
            "service": site.service,
            "server": site.server.to_string(),
            "ports": [site.port],
            "certificate": certificate(domain),
        })
    }));
    let public: Vec<Value> = spec
        .services
        .iter()
        .flat_map(|(name, service)| service.public.iter().map(move |port| (name, port)))
        .map(|(service, port)| {
            json!({ "port": port.port, "to": port.to, "udp": port.udp, "service": service })
        })
        .collect();
    json!({
        "entries": entries,
        "domains": domains,
        "public": public,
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

async fn deploy_view(state: &Hosted, who: &Caller) -> Result<Value> {
    use crate::cluster::Origin;
    let deploy = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    let reading = state.cluster.read_deploy(&deploy);
    let shown = match reading {
        crate::deploy::Reading::Unreadable => None,
        _ => crate::deploy::run::current_view(state).await?,
    };
    let (mut plan, items) = match shown {
        Some(now) => {
            let tunnels = crate::project_tunnels::problems(state).await;
            (plan_json(&now.world, &now.plan), items_json(&now, &tunnels))
        }
        None => (json!({ "steps": [], "notes": [] }), Vec::new()),
    };
    let activity = leader_activity(state).await;
    if let (Some(notes), Some(unused)) =
        (plan["notes"].as_array_mut(), activity["unused"].as_object())
    {
        for (service, names) in unused {
            let names: Vec<&str> = names
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            notes.push(json!({ "service": service, "text": unused_note(&names) }));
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
    let spec = reading.or_default();
    let vaults = service_vaults_json(state, &spec).await?;
    let logs = spec.logs.as_ref().map(|logs| json!({
        "hours": logs.keep.hours,
        "to": logs.send.as_ref().map(|send| send.host()),
    }));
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
                "project": release.project,
                "commit": release.commit,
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
    Ok(Sees::of(state, who).await.deployment(json!({
        "source": source,
        "file": deployed.map(|d| d.cluster_file().to_owned()),
        "projects": projects_json(deployed, &spec),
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
        "logs": logs,
    })))
}

fn projects_json(deployed: Option<&crate::cluster::Deployed>, spec: &crate::deploy::Spec) -> Value {
    let Some(deployed) = deployed else {
        return json!({});
    };
    let files: serde_json::Map<String, Value> =
        crate::deploy::known_projects(deployed.cluster_file(), deployed.projects.keys().cloned())
            .into_iter()
            .map(|name| {
                let file = deployed.projects.get(&name);
                let own = deployed.naming.get(&name).copied().unwrap_or(false);
                let names: std::collections::BTreeSet<String> = file
                    .map(|file| crate::deploy::project_names(&file.source))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|service| if own { crate::deploy::names::full(&name, &service) } else { service })
                    .collect();
                let value = json!({
                    "file": file.map(|f| f.source.clone()),
                    "applied_at": file.map(|f| f.applied_at),
                    "by": file.map(|f| f.by.clone()),
                    "names": names,
                    "limits": spec.limits_of(&name),
                });
                (name, value)
            })
            .collect();
    Value::Object(files)
}

fn uploadable(spec: &crate::deploy::Spec) -> Option<Response> {
    let services = spec.from_repo();
    if services.is_empty() {
        return None;
    }
    Some(invalid_deploy(
        services.into_iter()
            .map(|service| crate::deploy::Problem {
                service: Some(service.to_owned()),
                message: "Building and mounting files from a repository only work when deploying from git. Use a published image instead.".into(),
            })
            .collect(),
    ))
}

async fn plan_deploy_for(state: &Hosted, source: &str) -> Result<Response> {
    let current = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    let spec = match crate::deploy::run::effective(&current, source, None) {
        Ok((_, spec)) => spec,
        Err(problems) => return Ok(invalid_deploy(problems)),
    };
    if let Some(refused) = uploadable(&spec) {
        return Ok(refused);
    }
    let commit = match current.deployed.as_ref().map(|d| &d.origin) {
        Some(crate::cluster::Origin::Git { commit }) => Some(commit.clone()),
        _ => None,
    };
    let (world, plan) =
        crate::deploy::run::preview(state, &spec, commit.as_deref(), &current).await?;
    Ok(Json(json!({ "plan": plan_json(&world, &plan) })).into_response())
}

async fn apply_deploy_for(
    state: &Hosted,
    DeploySource { source, name, skip_checks }: DeploySource,
    who: &Caller,
) -> Result<Response> {
    let unchecked = skips_checks(who, skip_checks)?;
    let current = state.cluster.deploy_state().await.unwrap_or_default();
    let spec = match crate::deploy::run::effective(&current, &source, None) {
        Ok((_, spec)) => spec,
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
    let released = crate::deploy::run::release(
        state,
        source,
        &spec,
        who.by.clone(),
        crate::cluster::Origin::Upload { name: name.clone() },
        crate::cluster::About {
            title: format!("Uploaded {name}"),
            author: None,
            changes: Vec::new(),
            rollback_of: None,
            hold: false,
            project: None,
            commit: None,
        },
        unchecked,
    )
    .await;
    if let Err(error) = released {
        if current.git.is_some() {
            state.cluster.set_deploy_git(current.git).await?;
        }
        return Err(error);
    }
    Ok(Json(deploy_view(state, who).await?).into_response())
}

async fn deployment(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::See>,
) -> Result<Json<Value>> {
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn deploy_activity(State(state): State<AppState>, _: May<needs::See>) -> Json<Value> {
    Json(activity_json(&state))
}

async fn plan_deploy(
    State(state): State<AppState>,
    _: May<needs::See>,
    Json(body): Json<DeploySource>,
) -> Result<Response> {
    plan_deploy_for(&state, &body.source).await
}

async fn apply_deploy(
    State(state): State<AppState>,
    May(who, _): May<needs::Deploy>,
    Json(body): Json<DeploySource>,
) -> Result<Response> {
    apply_deploy_for(&state, body, &who).await
}

async fn stop_deploy(State(state): State<AppState>, _: May<needs::Deploy>) -> Result<StatusCode> {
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
    May(who, _): May<needs::Deploy>,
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
        .unwrap_or_else(|| "innos.toml".into())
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
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn disconnect_git(
    State(state): State<AppState>,
    _: May<needs::Deploy>,
) -> Result<StatusCode> {
    state.cluster.set_deploy_git(None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn deploy_key(
    State(state): State<AppState>,
    _: May<needs::Deploy>,
) -> Result<Json<Value>> {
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
            crate::deploy::git::Git::new(&state.services, &state.data_dir)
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

async fn pull_deploy(
    State(state): State<AppState>,
    May(who, _): May<needs::Deploy>,
) -> Result<Json<Value>> {
    {
        let state = state.clone();
        to_completion(async move { crate::deploy::run::pull(&state, false).await }).await?;
    }
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn service_stats(
    State(state): State<AppState>,
    _: On<needs::See>,
    Path(name): Path<String>,
) -> Result<Json<Vec<Value>>> {
    Ok(Json(state.services.stats(&name).await?))
}

#[derive(Deserialize)]
struct LoadQuery {
    #[serde(default = "a_minute")]
    within: u64,
}

fn a_minute() -> u64 {
    60
}

async fn service_load(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Query(query): Query<LoadQuery>,
) -> Result<Json<crate::deploy::scale::Load>> {
    let reading = state.cluster.deploy_reading().await;
    let gauge = reading
        .spec()
        .and_then(|spec| spec.services.get(&name)?.scale.as_ref()?.metric.as_ref());
    let metric = match gauge {
        Some(gauge) => state.services.gauge(&name, gauge).await?,
        None => Vec::new(),
    };
    let within = std::time::Duration::from_secs(query.within);
    let (requests, failed) = state.deployer.front.answers(&name, within);
    let quiet = Some(state.services.uses.quiet(&name));
    Ok(Json(crate::deploy::scale::Load { requests, failed, metric, quiet }))
}

async fn service_mesh_ports(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
) -> Result<Json<Vec<u16>>> {
    Ok(Json(state.services.mesh_ports(&name).await?))
}

#[derive(Deserialize)]
struct LogsQuery {
    tail: Option<u32>,
    since: Option<String>,
    #[serde(default)]
    follow: bool,
}

async fn service_logs(
    State(state): State<AppState>,
    _: On<needs::Logs>,
    Path(name): Path<String>,
    Query(query): Query<LogsQuery>,
) -> Result<Response> {
    let tail = query.tail.unwrap_or(200);
    let since = query.since.as_deref().filter(|s| !s.is_empty());
    if query.follow {
        let lines = state.services.follow(&name, tail, since).await?;
        return Ok((
            [
                (header::CONTENT_TYPE, "application/x-ndjson"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            Body::from_stream(lines),
        )
            .into_response());
    }
    Ok(Json(state.services.logs(&name, tail, since).await?).into_response())
}

#[derive(Deserialize)]
pub(super) struct HistoryQuery {
    tail: Option<usize>,
    since: Option<String>,
}

pub(super) async fn service_history(
    State(state): State<AppState>,
    _: On<needs::Logs>,
    Path(name): Path<String>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<Vec<Value>>> {
    use crate::logbook::{self, Line};
    if !crate::services::valid_name(&name) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    let since = match query.since.as_deref().filter(|s| !s.is_empty()) {
        Some(since) => Some(logbook::since(since)?),
        None => None,
    };
    let tail = query.tail.unwrap_or(200).clamp(1, logbook::TAIL_MAX);
    let mut lines = state.services.logbook.read(&name, since.as_deref(), tail).await;
    let mut names = std::collections::HashMap::new();
    names.insert(logbook::LOCAL.to_owned(), crate::cluster::host_name());
    if let Some((me, members)) = state.cluster.log_members().await {
        let asked = logbook::Read { service: name.clone(), since: since.clone(), tail };
        let asks = members
            .iter()
            .filter(|m| m.id != me && !m.down)
            .map(|m| state.cluster.log_call::<_, Vec<Line>>(m.id, "/logs/read", &asked));
        for found in futures_util::future::join_all(asks).await.into_iter().flatten() {
            lines.extend(found);
        }
        names.extend(members.into_iter().map(|m| (m.id.to_string(), m.name)));
    }
    Ok(Json(
        logbook::merge(lines, tail)
            .into_iter()
            .map(|line| {
                let server_name = names.get(&line.server).cloned().unwrap_or_else(|| line.server.clone());
                json!({
                    "server": line.server,
                    "server_name": server_name,
                    "container": line.container,
                    "at": line.at,
                    "text": line.text,
                })
            })
            .collect(),
    ))
}

async fn service_database(
    State(state): State<AppState>,
    _: On<needs::See>,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    let (database, stats) = state
        .services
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

async fn service_database_query(
    State(state): State<AppState>,
    _: On<needs::Query>,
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
            .services
            .database_query(&name, &inside, &body.query, body.write)
            .await
    })
    .await?;
    tracing::debug!(took = ?started.elapsed(), "ran a database query");
    Ok(Json(answer))
}

async fn database_imports(
    State(state): State<AppState>,
    _: On<needs::Query>,
    Path(name): Path<String>,
) -> Result<Json<Vec<crate::databases::import::Import>>> {
    Ok(Json(state.services.database_imports(&name).await?))
}

#[derive(Deserialize)]
struct StartImport {
    database: String,
    from: String,
    #[serde(default)]
    full_identity: bool,
}

async fn start_database_import(
    State(state): State<AppState>,
    _: On<needs::Query>,
    Path(name): Path<String>,
    Json(body): Json<StartImport>,
) -> Result<StatusCode> {
    to_completion(async move {
        state
            .services
            .database_import(&name, &body.database, &body.from, body.full_identity)
            .await
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cut_over_database_import(
    State(state): State<AppState>,
    _: On<needs::Query>,
    Path((name, inside)): Path<(String, String)>,
) -> Result<StatusCode> {
    to_completion(async move { state.services.database_cutover(&name, &inside).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn abort_database_import(
    State(state): State<AppState>,
    _: On<needs::Query>,
    Path((name, inside)): Path<(String, String)>,
) -> Result<StatusCode> {
    to_completion(async move { state.services.database_import_abort(&name, &inside).await })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn service_rewind_window(
    State(state): State<AppState>,
    _: On<needs::Restore>,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    let remote = crate::offsite::remote(&state).await.ok().flatten();
    let window = state.services.rewind_window(&name, remote.as_ref()).await?;
    Ok(Json(match window {
        Some((from, to)) => json!({ "from": from, "to": to }),
        None => Value::Null,
    }))
}

#[derive(Deserialize)]
struct RewindTo {
    at: u64,
}

async fn service_rewind(
    State(state): State<AppState>,
    _: On<needs::Restore>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<RewindTo>,
) -> Result<StatusCode> {
    takes_writes(&state, &name).await?;
    let job = state.services.begin(&name, "restore")?;
    let remote = crate::offsite::remote(&state).await.ok().flatten();
    let work = async move { state.services.rewind(job, &name, body.at, remote, None).await };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

#[derive(Deserialize)]
struct TablesQuery {
    #[serde(default)]
    inside: String,
}

async fn service_database_tables(
    State(state): State<AppState>,
    _: On<needs::Query>,
    Path(name): Path<String>,
    Query(query): Query<TablesQuery>,
) -> Result<Json<Vec<crate::databases::Table>>> {
    let inside = query.inside;
    Ok(Json(
        to_completion(async move {
            let database = state.services.database(&name).await;
            let inside = match (inside.is_empty(), database.map(|d| d.engine)) {
                (true, Some(crate::databases::Engine::Redis)) => "*".to_owned(),
                (true, _) => "app".to_owned(),
                (false, _) => inside,
            };
            state.services.database_tables(&name, &inside).await
        })
        .await?,
    ))
}

async fn service_database_role(
    State(state): State<AppState>,
    _: Admin,
    Path((name, action)): Path<(String, String)>,
    Json(body): Json<crate::services::RoleChange>,
) -> Result<StatusCode> {
    if !body.host.is_empty() && !crate::services::valid_name(body.host.trim_end_matches(".innos")) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    if matches!(action.as_str(), "promote" | "unsync") && !state.cluster.reaches_quorum().await {
        return Err(AppError::Api(StatusCode::CONFLICT, "cut_off"));
    }
    to_completion(async move { state.services.database_role(&name, &action, &body).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn service_database_accounts(
    State(state): State<AppState>,
    _: Admin,
    Path(name): Path<String>,
    Json(wanted): Json<crate::databases::accounts::Wanted>,
) -> Result<Json<Value>> {
    if !wanted.valid() {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_account"));
    }
    let unused =
        to_completion(async move { state.services.database_accounts(&name, &wanted).await })
            .await?;
    Ok(Json(json!({ "unused": unused })))
}

#[derive(Deserialize)]
struct SwitchTo {
    server: String,
}

async fn switch_writer(
    State(state): State<AppState>,
    On(who, _): On<needs::Operate>,
    Path(name): Path<String>,
    Json(body): Json<SwitchTo>,
) -> Result<Json<Value>> {
    let to = body
        .server
        .parse::<u64>()
        .map_err(|_| AppError::Api(StatusCode::BAD_REQUEST, "invalid_server"))?;
    if state.cluster.leader_id().await == state.cluster.me().await {
        let state = state.clone();
        to_completion(async move { crate::deploy::run::switch_writer(&state, &name, to).await }).await?;
    } else {
        let robot = crate::copies::robot();
        let leader = state.cluster.leader_id().await.filter(|_| who.user.id != robot.id);
        let leader = leader.ok_or(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader"))?;
        relayed(
            &state,
            leader,
            &robot,
            SocketAddr::from(([127, 0, 0, 1], 0)),
            "POST",
            format!("/api/deploy/databases/{name}/switch"),
            Some(json!({ "server": body.server })),
        )
        .await?;
    }
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn database_connection(
    State(state): State<AppState>,
    _: On<needs::Reveal>,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    let reading = state.cluster.deploy_reading().await;
    if matches!(reading, crate::deploy::Reading::Unreadable) {
        return Err(crate::failed::unreadable());
    }
    let spec = reading.or_default();
    let engine = spec
        .services
        .get(&name)
        .and_then(|service| service.database.as_ref())
        .map(|db| db.engine)
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_a_database"))?;
    let found = state
        .vaults
        .resolve_for(&name, &["PASSWORD".to_owned()])
        .await?;
    let password = found
        .get("PASSWORD")
        .map(|(value, _)| value.clone())
        .ok_or(AppError::Api(StatusCode::CONFLICT, "database_not_ready"))?;
    let env = crate::databases::env_for(&[crate::databases::Use {
        server: name.clone(),
        called: name.clone(),
        engine,
        user: crate::databases::ADMIN.into(),
        database: crate::databases::ADMIN.into(),
        password,
        ca: None,
        pooled: false,
    }]);
    let url = env
        .get(&format!(
            "{}_URL",
            name.to_ascii_uppercase().replace('-', "_")
        ))
        .cloned();
    Ok(Json(json!({ "url": url, "env": env })))
}

async fn database_login(
    State(state): State<AppState>,
    _: On<needs::Reveal>,
    Path((name, login)): Path<(String, String)>,
) -> Result<Json<Value>> {
    let reading = state.cluster.deploy_reading().await;
    if matches!(reading, crate::deploy::Reading::Unreadable) {
        return Err(crate::failed::unreadable());
    }
    let spec = reading.or_default();
    let wanted = spec
        .services
        .get(&name)
        .filter(|service| service.database.is_some())
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_a_database"))?;
    let grant = wanted
        .logins
        .get(&login)
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "login_not_found"))?;
    let engine = wanted.database.as_ref().map(|db| db.engine).unwrap_or(crate::databases::Engine::Postgres);
    let secret = crate::databases::login_secret(&login);
    let found = state.vaults.resolve_for(&name, std::slice::from_ref(&secret)).await?;
    let password = found
        .get(&secret)
        .map(|(value, _)| value.clone())
        .ok_or(AppError::Api(StatusCode::CONFLICT, "database_not_ready"))?;
    let snapshot = state.tailscale.view();
    let host = snapshot.host_of(&name).map(str::to_owned);
    let port = engine.port();
    let scheme = match engine {
        crate::databases::Engine::Mysql => "mysql",
        _ => "postgres",
    };
    let ssl = match (engine, wanted.tls) {
        (crate::databases::Engine::Postgres, true) => "?sslmode=require",
        (crate::databases::Engine::Postgres, false) => "?sslmode=disable",
        (crate::databases::Engine::Mysql, true) => "?ssl-mode=REQUIRED",
        _ => "",
    };
    let url = host.as_ref().map(|host| {
        format!("{scheme}://{login}:{password}@{host}:{port}/{}{ssl}", grant.database)
    });
    let ca = match wanted.tls {
        true => state
            .vaults
            .server_secret(crate::databases::tls::CA_CERT)
            .await
            .ok()
            .flatten(),
        false => None,
    };
    Ok(Json(json!({
        "user": login,
        "password": password,
        "database": grant.database,
        "access": grant.access,
        "host": host,
        "port": port,
        "url": url,
        "ca": ca,
    })))
}

#[derive(Deserialize)]
struct RollbackTo {
    id: u64,
    #[serde(default)]
    skip_checks: bool,
}

async fn rollback_deploy(
    State(state): State<AppState>,
    May(who, _): May<needs::Deploy>,
    Json(body): Json<RollbackTo>,
) -> Result<Json<Value>> {
    let unchecked = skips_checks(&who, body.skip_checks)?;
    crate::deploy::run::rollback(&state, body.id, who.by.clone(), unchecked).await?;
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn approve_deploy(
    State(state): State<AppState>,
    May(who, _): May<needs::Deploy>,
) -> Result<Json<Value>> {
    crate::deploy::run::approve(&state, who.by.clone()).await?;
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn skip_deploy(
    State(state): State<AppState>,
    May(who, _): May<needs::Deploy>,
) -> Result<Json<Value>> {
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
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn resume_deploy(
    State(state): State<AppState>,
    May(who, _): May<needs::Deploy>,
) -> Result<Json<Value>> {
    state
        .cluster
        .deploy_change(crate::cluster::DeployChange::Hold(false))
        .await?;
    let pulled = {
        let state = state.clone();
        to_completion(async move { crate::deploy::run::pull(&state, true).await }).await
    };
    pulled?;
    Ok(Json(deploy_view(&state, &who).await?))
}

#[derive(Deserialize)]
struct DeploySettings {
    approve: bool,
}

async fn deploy_settings(
    State(state): State<AppState>,
    May(who, _): May<needs::Deploy>,
    Json(body): Json<DeploySettings>,
) -> Result<Json<Value>> {
    state
        .cluster
        .deploy_change(crate::cluster::DeployChange::Approve(body.approve))
        .await?;
    Ok(Json(deploy_view(&state, &who).await?))
}

#[derive(Deserialize)]
struct SecretValue {
    value: String,
}

fn service_and_secret(service: &str, name: &str) -> Result<()> {
    if !crate::services::valid_name(service) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    if !crate::deploy::valid_secret(name) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_secret"));
    }
    Ok(())
}

async fn set_service_secret(
    State(state): State<AppState>,
    On(who, _): On<needs::Secrets>,
    Path((service, name)): Path<(String, String)>,
    Json(body): Json<SecretValue>,
) -> Result<Json<Value>> {
    service_and_secret(&service, &name)?;
    if body.value.is_empty() || body.value.contains('\0') {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_secret"));
    }
    state
        .vaults
        .set_service_secret(&service, &name, &body.value)
        .await?;
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn delete_service_secret(
    State(state): State<AppState>,
    On(who, _): On<needs::Secrets>,
    Path((service, name)): Path<(String, String)>,
) -> Result<Json<Value>> {
    service_and_secret(&service, &name)?;
    state.vaults.delete_service_secret(&service, &name).await?;
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn after_project_secret(
    state: &AppState,
    who: &ProjectDeveloper,
    project: &str,
    name: &str,
) -> Result<Json<Value>> {
    match who {
        ProjectDeveloper::Caller(who)
            if !auth::is_token(&who.user) || who.may(Permission::See) =>
        {
            Ok(Json(deploy_view(state, who).await?))
        }
        _ => Ok(Json(json!({ "project": project, "secret": name }))),
    }
}

async fn set_project_secret(
    State(state): State<AppState>,
    who: ProjectDeveloper,
    Path((project, name)): Path<(String, String)>,
    Json(body): Json<SecretValue>,
) -> Result<Json<Value>> {
    who.may(&project, Permission::Secrets)?;
    service_and_secret(&project, &name)?;
    if body.value.is_empty() || body.value.contains('\0') {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_secret"));
    }
    state
        .vaults
        .set_project_secret(&project, &name, &body.value)
        .await?;
    after_project_secret(&state, &who, &project, &name).await
}

async fn delete_project_secret(
    State(state): State<AppState>,
    who: ProjectDeveloper,
    Path((project, name)): Path<(String, String)>,
) -> Result<Json<Value>> {
    who.may(&project, Permission::Secrets)?;
    service_and_secret(&project, &name)?;
    state.vaults.delete_project_secret(&project, &name).await?;
    after_project_secret(&state, &who, &project, &name).await
}

async fn forget_service_vault(
    State(state): State<AppState>,
    On(who, _): On<needs::Secrets>,
    Path(service): Path<String>,
) -> Result<Json<Value>> {
    if !crate::services::valid_name(&service) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    state.vaults.forget_service(&service).await?;
    Ok(Json(deploy_view(&state, &who).await?))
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
    May(who, _): May<needs::Traffic>,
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
    Ok(Json(deploy_view(&state, &who).await?))
}

#[derive(Deserialize)]
struct SetTunnel {
    token: String,
}

async fn set_tunnel(
    State(state): State<AppState>,
    May(who, _): May<needs::Traffic>,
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
                token: crate::entry::seal_tunnel(&state, token).await,
                set_at: innos::now(),
                by: who.by.clone(),
            },
        )))
        .await?;
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn remove_tunnel(
    State(state): State<AppState>,
    May(who, _): May<needs::Traffic>,
) -> Result<Json<Value>> {
    state
        .cluster
        .traffic_change(crate::cluster::TrafficChange::Tunnel(None))
        .await?;
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn retry_certificates(
    State(state): State<AppState>,
    _: May<needs::Traffic>,
) -> Result<StatusCode> {
    if state.cluster.leader_id().await == state.cluster.me().await {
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

async fn entry_status(
    State(state): State<AppState>,
    _: May<needs::See>,
) -> Json<crate::entry::Status> {
    Json(crate::entry::status(&state).await)
}

#[derive(Deserialize)]
struct Steer {
    service: String,
    action: crate::deploy::rollout::Action,
}

async fn steer_rollout(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::Deploy>,
    Json(body): Json<Steer>,
) -> Result<Json<Value>> {
    super::scope::require(&state, &who, Permission::Deploy, &body.service).await?;
    crate::deploy::rollout::act(&state, &body.service, body.action, &who.by).await?;
    Ok(Json(deploy_view(&state, &who).await?))
}

#[derive(Deserialize)]
struct MoveNow {
    service: String,
}

async fn move_now(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::Operate>,
    Json(body): Json<MoveNow>,
) -> Result<Json<Value>> {
    super::scope::require(&state, &who, Permission::Operate, &body.service).await?;
    let deploy = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    if !deploy
        .deployed
        .is_some_and(|d| d.services.contains(&body.service))
    {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "service_not_found"));
    }
    state
        .cluster
        .deploy_change(crate::cluster::DeployChange::Hurry {
            service: body.service,
            on: true,
        })
        .await?;
    Ok(Json(deploy_view(&state, &who).await?))
}

/// A token that can deploy to the whole cluster.
pub struct Developer(Caller);

impl FromRequestParts<Node> for Developer {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &Node) -> Result<Self> {
        let who = caller(parts, &state.core).await?;
        if !auth::is_token(&who.user) {
            return Err(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"));
        }
        match who.may(Permission::Deploy) {
            true => Ok(Self(who)),
            false => Err(refused(&who, Permission::Deploy)),
        }
    }
}

/// Whoever works on a project: a person, a token or a workflow on GitHub.
pub enum ProjectDeveloper {
    Caller(Caller),
    Workflow(Box<crate::github::Workflow>),
}

impl ProjectDeveloper {
    fn may(
        &self,
        project: &str,
        permission: Permission,
    ) -> Result<Option<crate::cluster::Repository>> {
        match self {
            Self::Workflow(workflow) => workflow.may(project).map(Some),
            Self::Caller(who) if who.reach.may_in(permission, Some(project)) => Ok(None),
            Self::Caller(who)
                if auth::is_token(&who.user) && who.reach.may_somewhere(permission) =>
            {
                Err(crate::github::wrong_project())
            }
            Self::Caller(_) => Err(forbidden()),
        }
    }

    fn reason(&self, described: Option<crate::github::Described>) -> crate::deploy::run::Reason {
        match self {
            Self::Caller(_) => crate::deploy::run::Reason::default(),
            Self::Workflow(workflow) => workflow.reason(described),
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Caller(who) => who.by.clone(),
            Self::Workflow(workflow) => {
                format!("GitHub Actions in the {} repository", workflow.project)
            }
        }
    }
}

impl FromRequestParts<Node> for ProjectDeveloper {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &Node) -> Result<Self> {
        let sent = Token::from_request_parts(parts, state).await.ok();
        let Some(Token(token)) = sent.filter(|Token(token)| crate::github::looks_like(token)) else {
            return caller(parts, &state.core).await.map(Self::Caller);
        };
        let workflow = crate::github::workflow(state, &token).await?;
        let who = Self::Workflow(Box::new(workflow));
        if let Some(seen) = parts.extensions.get::<Seen>() {
            seen.person(&User {
                id: auth::token_id("github"),
                username: who.describe(),
                role: auth::LIMITED.into(),
            });
        }
        Ok(who)
    }
}

async fn token_json(state: &AppState, token: DevToken) -> Result<Value> {
    let store = state.auth.store();
    let mut grants = crate::roles::grants(store).await?;
    let by_roles = token.project.as_deref() == Some(BY_ROLES);
    let grants = grants.remove(&auth::token_id(&token.id)).unwrap_or_default();
    let mut value = serde_json::to_value(&token).map_err(AppError::internal)?;
    if by_roles {
        value["project"] = Value::Null;
        value["roles"] = json!(grants);
    }
    Ok(value)
}

async fn list_dev_tokens(
    State(state): State<AppState>,
    _: May<needs::Deploy>,
) -> Result<Json<Vec<Value>>> {
    let mut tokens = Vec::new();
    for token in state.auth.store().dev_tokens().await? {
        tokens.push(token_json(&state, token).await?);
    }
    Ok(Json(tokens))
}

#[derive(Deserialize)]
struct NewDevToken {
    name: String,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    roles: Vec<crate::roles::Grant>,
}

async fn create_dev_token(
    State(state): State<AppState>,
    May(who, _): May<needs::Deploy>,
    Json(body): Json<NewDevToken>,
) -> Result<(StatusCode, Json<Value>)> {
    let by_roles = !body.roles.is_empty();
    if by_roles && body.project.is_some() {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_body"));
    }
    let whole = match by_roles {
        true => body.roles.iter().any(|grant| grant.project.is_none()),
        false => body.project.is_none(),
    };
    if !who.is_admin() && whole {
        return Err(AppError::Api(StatusCode::FORBIDDEN, "project_only"));
    }
    let store = state.auth.store();
    if by_roles {
        state.role.takes_roles().await?;
        let wanted = crate::roles::check(store, &body.roles).await?;
        if !who.reach.covers(&wanted) {
            return Err(forbidden());
        }
    }
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    if body
        .project
        .as_deref()
        .is_some_and(|project| !crate::services::valid_name(project))
    {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_project"));
    }
    let project = match by_roles {
        true => Some(BY_ROLES),
        false => body.project.as_deref(),
    };
    let (token, secret) = crate::access::create_dev_token(store, name, project).await?;
    if by_roles {
        crate::roles::set_grants(store, &auth::token_id(&token.id), &body.roles).await?;
    }
    let token = token_json(&state, token).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "token": token, "secret": secret })),
    ))
}

async fn delete_dev_token(
    State(state): State<AppState>,
    May(who, _): May<needs::Deploy>,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    let store = state.auth.store();
    let token = store
        .dev_token(&id)
        .await?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_found"))?;
    let theirs = crate::roles::token_reach(store, &token).await?;
    if !who.is_admin() && !who.reach.covers(&theirs) {
        return Err(forbidden());
    }
    store.delete_dev_token(&id).await?;
    if token.project.as_deref() == Some(BY_ROLES) {
        crate::roles::set_grants(store, &auth::token_id(&id), &[]).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn dev_check(State(state): State<AppState>, Token(token): Token) -> Result<StatusCode> {
    let token = crate::access::dev_token(state.auth.store(), &token)
        .await?
        .ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))?;
    match token.project.as_deref() {
        None | Some(BY_ROLES) => Ok(StatusCode::NO_CONTENT),
        Some(_) => Err(AppError::Api(StatusCode::FORBIDDEN, "project_token")),
    }
}

async fn dev_install(
    State(state): State<AppState>,
    _: Developer,
    body: axum::body::Bytes,
) -> Result<(StatusCode, Json<innos::native::Listing>)> {
    let work = async move { state.native.install(body.to_vec()).await };
    Ok((StatusCode::CREATED, Json(to_completion(work).await?)))
}

async fn dev_uninstall(
    State(state): State<AppState>,
    _: Developer,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.native.uninstall(&id, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn dev_deployment(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::See>,
) -> Result<Json<Value>> {
    Ok(Json(deploy_view(&state, &who).await?))
}

async fn dev_plan_deploy(
    State(state): State<AppState>,
    _: May<needs::See>,
    Json(body): Json<DeploySource>,
) -> Result<Response> {
    plan_deploy_for(&state, &body.source).await
}

async fn dev_apply_deploy(
    State(state): State<AppState>,
    Developer(who): Developer,
    Json(body): Json<DeploySource>,
) -> Result<Response> {
    apply_deploy_for(&state, body, &who).await
}

async fn project_spec(
    state: &Hosted,
    name: &str,
    source: &str,
) -> Result<std::result::Result<(crate::cluster::DeployState, crate::deploy::Spec), Response>> {
    let current = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    if !crate::services::valid_name(name) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_project"));
    }
    let root = current.deployed.as_ref().map_or("", |d| d.cluster_file());
    let spec = match crate::deploy::run::effective(&current, root, Some((name, Some(source)))) {
        Ok((_, spec)) => spec,
        Err(problems) => return Ok(Err(invalid_deploy(problems))),
    };
    if let Some(refused) = uploadable(&spec) {
        return Ok(Err(refused));
    }
    Ok(Ok((current, spec)))
}

fn project_json(state: &crate::cluster::DeployState, name: &str) -> Value {
    let deployed = state.deployed.as_ref();
    let file = deployed.and_then(|d| d.projects.get(name));
    let release = state
        .history
        .iter()
        .rev()
        .find(|release| release.project.as_deref() == Some(name));
    json!({
        "name": name,
        "file": file.map(|f| f.source.clone()),
        "applied_at": file.map(|f| f.applied_at),
        "by": file.map(|f| f.by.clone()),
        "repository": deployed.and_then(|d| d.repositories.get(name)).map(|r| &r.name),
        "release": release.map(|release| json!({
            "id": release.id,
            "status": release.status,
            "error": release.error,
            "finished_at": release.finished_at,
        })),
    })
}

async fn dev_project(
    State(state): State<AppState>,
    who: ProjectDeveloper,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    who.may(&name, Permission::See)?;
    let current = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    let known = current.deployed.as_ref().is_some_and(|d| {
        crate::deploy::known_projects(d.cluster_file(), d.projects.keys().cloned()).contains(&name)
    });
    if !known {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "unknown_project"));
    }
    Ok(Json(project_json(&current, &name)))
}

#[derive(Deserialize)]
pub(super) struct ProjectSource {
    source: String,
    #[serde(default)]
    environment: Option<String>,
    #[serde(default)]
    skip_checks: bool,
    #[serde(default)]
    commit: Option<crate::github::Described>,
}

impl ProjectSource {
    async fn expanded(self, server: &Hosted, project: &str) -> Result<std::result::Result<String, Response>> {
        use crate::deploy::{Problem, environments, names, previews};
        let state = server.cluster.deploy_state().await.unwrap_or_default();
        let deployed = state.deployed.as_ref();
        let rules = deployed.and_then(|deployed| previews::rules(deployed.cluster_file()));
        let preview = rules.as_ref().and_then(|rules| Some((rules, rules.of(project)?)));
        if let Some((_, preview)) = &preview
            && self.environment != Some(previews::environment(preview.number))
        {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_project"));
        }
        let Some(environment) = self.environment else {
            return Ok(Ok(self.source));
        };
        if environments::base(project, &environment).is_none() {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_project"));
        }
        if let (Some((rules, _)), Some(deployed)) = (&preview, deployed)
            && !deployed.projects.contains_key(project)
            && deployed.projects.keys().filter(|name| rules.of(name).is_some()).count() >= rules.count
        {
            return Ok(Err(invalid_deploy(vec![Problem::file(format!(
                "There are {} previews already. Close a pull request, or raise count under [previews] in the cluster file.",
                rules.count
            ))])));
        }
        let own_names = names::naming(&state, Some(project))[project];
        let expanded = environments::expand(&self.source, project, &environment, own_names, rules.as_ref());
        Ok(expanded.map_err(invalid_deploy))
    }
}

async fn dev_plan_project(
    State(state): State<AppState>,
    who: ProjectDeveloper,
    Path(name): Path<String>,
    Json(body): Json<ProjectSource>,
) -> Result<Response> {
    who.may(&name, Permission::See)?;
    let source = match body.expanded(&state, &name).await? {
        Ok(source) => source,
        Err(refused) => return Ok(refused),
    };
    let (current, spec) = match project_spec(&state, &name, &source).await? {
        Ok(found) => found,
        Err(refused) => return Ok(refused),
    };
    let commit = match current.deployed.as_ref().map(|d| &d.origin) {
        Some(crate::cluster::Origin::Git { commit }) => Some(commit.clone()),
        _ => None,
    };
    let (world, plan) =
        crate::deploy::run::preview(&state, &spec, commit.as_deref(), &current).await?;
    let mut plan = plan_json(&world, &plan);
    if let ProjectDeveloper::Caller(who) = &who
        && !auth::is_token(&who.user)
        && !who.may(Permission::See)
    {
        plan = Sees::Some(Box::new(spec), who.reach.clone()).plan(plan);
    }
    Ok(Json(json!({ "plan": plan })).into_response())
}

pub(super) async fn dev_apply_project(
    State(state): State<AppState>,
    who: ProjectDeveloper,
    Path(name): Path<String>,
    Json(mut body): Json<ProjectSource>,
) -> Result<Response> {
    let repository = who.may(&name, Permission::Deploy)?;
    let reason = who.reason(body.commit.take());
    let unchecked = match &who {
        ProjectDeveloper::Caller(who) => skips_checks(who, body.skip_checks)?,
        ProjectDeveloper::Workflow(_) if body.skip_checks => {
            return Err(AppError::Api(StatusCode::FORBIDDEN, "checks_need_admin"));
        }
        ProjectDeveloper::Workflow(_) => false,
    };
    let source = match body.expanded(&state, &name).await? {
        Ok(source) => source,
        Err(refused) => return Ok(refused),
    };
    if let Err(refused) = project_spec(&state, &name, &source).await? {
        return Ok(refused);
    }
    crate::deploy::run::release_project(
        &state,
        &name,
        Some(source),
        who.describe(),
        reason,
        repository.as_ref(),
        unchecked,
    )
    .await?;
    let current = state.cluster.deploy_state().await.unwrap_or_default();
    Ok(Json(project_json(&current, &name)).into_response())
}

async fn dev_remove_project(
    State(state): State<AppState>,
    who: ProjectDeveloper,
    Path(name): Path<String>,
) -> Result<Response> {
    if let ProjectDeveloper::Caller(who) = &who
        && !who.may(Permission::Deploy)
    {
        return Err(refused(who, Permission::Deploy));
    }
    let repository = who.may(&name, Permission::Deploy)?;
    let (by, reason) = (who.describe(), who.reason(None));
    crate::deploy::run::release_project(&state, &name, None, by, reason, repository.as_ref(), false).await?;
    let current = state.cluster.deploy_state().await.unwrap_or_default();
    Ok(Json(project_json(&current, &name)).into_response())
}

async fn dev_forget_repository(
    State(state): State<AppState>,
    _: May<needs::Deploy>,
    Path(name): Path<String>,
) -> Result<Json<Value>> {
    let mut deployed = state
        .cluster
        .deploy_state()
        .await
        .and_then(|deploy| deploy.deployed)
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "unknown_project"))?;
    if deployed.repositories.remove(&name).is_none() {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "no_repository"));
    }
    state
        .cluster
        .deploy_change(crate::cluster::DeployChange::Apply(deployed))
        .await?;
    let current = state.cluster.deploy_state().await.unwrap_or_default();
    Ok(Json(project_json(&current, &name)))
}

async fn list_backups(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::Backups>,
) -> Result<Json<Vec<Backup>>> {
    let mut backups = state.services.backups().await?;
    if !who.may(Permission::Backups) {
        let spec = super::scope::spec(&state).await;
        backups.retain(|backup| {
            who.reach.may_in(Permission::Backups, spec.project_of(backup.service()))
        });
    }
    Ok(Json(backups))
}

async fn backup_schedule(
    State(state): State<AppState>,
    _: May<needs::Backups>,
) -> Result<Json<Schedule>> {
    Ok(Json(state.services.backup_schedule().await?))
}

async fn set_backup_schedule(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Schedule>,
) -> Result<StatusCode> {
    if body.hour > 23 {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_hour"));
    }
    state.services.set_backup_schedule(body).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn back_up_service(
    State(state): State<AppState>,
    _: On<needs::Backups>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let job = state.services.begin(&name, "backup")?;
    let work = async move { state.services.back_up(job, &name, BackupKind::Manual).await };
    respond(&headers, StatusCode::CREATED, work).await
}

pub(super) async fn takes_writes(state: &Hosted, name: &str) -> Result<()> {
    let writer = state.cluster.deploy_state().await.and_then(|s| s.writers.get(name).map(|w| w.server));
    let (Some(writer), Some(me)) = (writer, state.cluster.me().await) else {
        return Ok(());
    };
    if writer == me || state.services.database(name).await.is_none() {
        return Ok(());
    }
    let Some(view) = state.cluster.view().await? else {
        return Ok(());
    };
    let up = view
        .servers
        .iter()
        .find(|s| s.id == writer.to_string() && s.health == crate::cluster::Health::Up);
    match up {
        Some(server) => Err(crate::failed::not_the_writer(format!(
            "This copy follows the one on {0}, so restoring it here would be undone. Restore it on {0} instead.",
            server.name
        ))),
        None => Ok(()),
    }
}

async fn restore_backup(
    State(state): State<AppState>,
    _: On<needs::Restore>,
    headers: HeaderMap,
    Path((name, id)): Path<(String, String)>,
) -> Result<StatusCode> {
    takes_writes(&state, &name).await?;
    let job = state.services.begin(&name, "restore")?;
    let remote = crate::offsite::remote(&state).await.ok().flatten();
    let work = async move { state.services.restore_backup(job, &name, &id, remote).await };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

async fn delete_backup(
    State(state): State<AppState>,
    _: Admin,
    Path((name, id)): Path<(String, String)>,
) -> Result<StatusCode> {
    state.services.delete_backup(&name, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn give_up(State(state): State<AppState>, _: Admin, Path(name): Path<String>) -> StatusCode {
    state.services.give_up(&name);
    StatusCode::NO_CONTENT
}

async fn service_action(
    State(state): State<AppState>,
    _: On<needs::Operate>,
    Path((name, action)): Path<(String, String)>,
) -> Result<StatusCode> {
    let job = state.services.begin(&name, "action")?;
    to_completion(async move { state.services.action(job, &name, &action).await }).await?;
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
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let code = body["error"].as_str().unwrap_or_default();
    let explained = [
        "compose_failed",
        "git_failed",
        "database_change_refused",
        "not_the_writer",
        "deploy_unreadable",
        "servers_behind",
        "wrong_repository",
    ];
    if let Some(code) = explained.into_iter().find(|k| *k == code)
        && let Some(detail) = body["detail"].as_str()
    {
        return AppError::Failed {
            status,
            code,
            detail: detail.to_owned(),
            shown: true,
        };
    }
    let known = [
        "file_not_found",
        "not_a_folder",
        "permission_denied",
        "system_files",
        "file_exists",
        "disk_full",
        "invalid_path",
        "forbidden",
        "busy",
        "no_leader",
        "no_standby",
        "standby_not_ready",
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
    let passwords = state.auth.store().file_passwords(&person.id).await?;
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
    let (saved, password) =
        crate::access::create_file_password(state.auth.store(), &person, name).await?;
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
    if !state
        .auth
        .store()
        .delete_file_password(&person.id, &id)
        .await?
    {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "not_found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn invite_person(
    server: &Server,
    remote: &Remote,
    body: NewPerson,
) -> Result<StatusCode> {
    let admin = body.role == auth::ADMIN;
    let email = email_address(&body.email.unwrap_or_default())?;
    let name = body.account.unwrap_or_default().trim().to_ascii_lowercase();
    if !accounts::valid_name(&name) {
        return Err(invalid("invalid_username"));
    }
    let store = server.auth.store();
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
    let list = server.auth.accounts();
    let username = remote.invite(&email).await?;
    let chosen = match username {
        Some(username) => crate::people::free_name(store, list, &username).await,
        None if list.find(&name).is_some()
            || store.linux_user().await?.as_deref() == Some(name.as_str()) =>
        {
            Err(taken())
        }
        None => Ok(name),
    };
    let name = match chosen {
        Ok(name) => name,
        Err(error) => {
            let _ = remote.uninvite(&email).await;
            return Err(error);
        }
    };
    let made = async {
        list.create(&name, &name, None).await?;
        if admin {
            list.allow_admin(&name, true)?;
        } else if body.role == auth::LIMITED {
            list.set_login(&name, false).await?;
        }
        if !store.add_member(&email, &body.role, &name).await? {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_invited"));
        }
        Ok(())
    }
    .await;
    if made.is_err() {
        let _ = remote.uninvite(&email).await;
    }
    made.map(|()| StatusCode::CREATED)
}

pub(super) fn encoded(value: &str) -> String {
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
