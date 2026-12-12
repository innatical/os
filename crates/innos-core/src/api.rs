use std::{collections::BTreeMap, future::Future, net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{
        ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, Query, RawQuery, Request, State,
    },
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header, request::Parts},
    middleware::{Next, from_fn_with_state, map_response},
    response::{IntoResponse, Response},
    routing::{any, delete, get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower_http::{set_header::SetResponseHeaderLayer, trace::TraceLayer};

use crate::{
    accounts::{self, Account},
    apps::{App, Apps, Backup, BackupKind, FromStore, Opens, Others},
    auth::{self, Auth},
    dav,
    docker::{Container, Docker},
    error::{AppError, Result},
    files::{self, Files, Replace},
    jobs::Job,
    native::{self, Native},
    people,
    ratelimit::Limiter,
    remote::{Remote, View},
    seats::Seat,
    store::{AppAccess, DevToken, FilePassword, Mode, Schedule, Screen, User},
    system, template,
    update::{self, Updater},
    web,
};

const CSP: &str = "default-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; \
                   frame-ancestors 'none'; object-src 'none'";

pub struct Server {
    pub auth: Auth,
    pub apps: Arc<Apps>,
    pub docker: Arc<Docker>,
    pub limiter: Limiter,
    pub remote: Arc<Remote>,
    pub native: Arc<Native>,
    pub files: Files,
    pub updater: Updater,
    pub data_dir: PathBuf,
    pub embeds: Arc<crate::embeds::Embeds>,
    pub cluster: Arc<crate::cluster::Cluster>,
    pub sync: Arc<crate::sync::Syncer>,
    pub deployer: crate::deploy::run::Deployer,
    pub vaults: Arc<crate::vault::Vaults>,
    pub linux: crate::linux::Linux,
    pub seats: Arc<crate::seats::Seats>,
}

type AppState = Arc<Server>;

#[derive(Clone)]
pub struct CloudUser(pub User, pub Option<i64>);

#[derive(Clone)]
pub struct Forwarded(pub User);

pub fn setup_router(server: Arc<Server>) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/setup/check", post(setup_check))
        .route("/setup/local", post(setup_local))
        .route("/setup/cloud", get(setup_view).post(setup_pair))
        .route("/setup/cloud/confirm", post(setup_confirm))
        .route("/setup/cloud/cancel", post(setup_cancel))
        .route("/setup/cloud/unlink", post(setup_unlink))
        .route("/setup/cluster/join", post(setup_join_cluster));
    finish(api, server, false)
}

pub fn router(server: Arc<Server>) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/setup", post(setup))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/system", get(system_info))
        .route("/machine", get(machine_view).put(machine_change))
        .route("/network", get(network_view))
        .route("/network/wifi", put(network_wifi))
        .route("/network/wifi/connect", post(network_join))
        .route("/network/wifi/forget", post(network_forget))
        .route("/network/wifi/scan", post(network_scan))
        .route("/power", get(power_view).post(power_action))
        .route("/stats", get(stats))
        .route("/stats/processes", get(stats_processes))
        .route(
            "/update",
            get(update_view).post(start_update).delete(dismiss_update),
        )
        .route("/update/channel", put(set_update_channel))
        .route("/containers", get(containers))
        .route("/store", get(store))
        .route("/desktop/session", post(start_desktop).delete(end_desktop))
        .route("/desktop/token", post(desktop_token))
        .route("/desktop/people", get(desktop_people))
        .route("/linux", get(linux_status))
        .route("/linux/search", get(linux_search))
        .route("/linux/{id}", post(linux_install).delete(linux_remove))
        .route("/linux/{id}/dismiss", post(linux_dismiss))
        .route("/linux/{id}/pause", post(linux_pause))
        .route("/linux/{id}/resume", post(linux_resume))
        .route("/linux/{id}/cancel", post(linux_cancel))
        .route("/linux/{id}/update", post(linux_update))
        .route("/linux/check", post(linux_check))
        .route("/linux/app/{id}", get(linux_app))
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
        .route("/apps/{name}/deploy", put(redeploy_app))
        .route("/deploy/checkout", post(deploy_checkout))
        .route(
            "/native",
            get(list_native)
                .post(install_native)
                .layer(DefaultBodyLimit::max(native::MAX_BUNDLE)),
        )
        .route("/native/{id}", delete(uninstall_native))
        .route("/home", get(home).put(set_home))
        .route("/windows", get(windows).put(set_windows))
        .route("/edition", get(edition).put(set_edition))
        .route("/look", get(look).put(set_look))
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
        .route("/account", get(account).put(set_account))
        .route("/people", get(people).post(add_person))
        .route("/people/{id}", put(change_person).delete(remove_person))
        .route("/dev/tokens", get(list_dev_tokens).post(create_dev_token))
        .route("/dev/tokens/{id}", delete(delete_dev_token))
        .route("/dev/check", get(dev_check))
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
        .route(
            "/dev/apps",
            post(dev_install).layer(DefaultBodyLimit::max(native::MAX_BUNDLE)),
        )
        .route("/dev/apps/{id}", delete(dev_uninstall))
        .route("/native/{id}/view", post(native_view))
        .route("/native/{id}/search", post(native_search))
        .route("/native/{id}/widgets/{name}", post(native_widget))
        .route(
            "/native/{id}/widgets/{name}/event",
            post(native_widget_event),
        )
        .route("/backups", get(list_backups))
        .route(
            "/backups/schedule",
            get(backup_schedule).put(set_backup_schedule),
        )
        .route("/apps/{name}/backups", post(back_up_app))
        .route("/apps/{name}/backups/{id}", delete(delete_backup))
        .route("/apps/{name}/backups/{id}/restore", post(restore_backup))
        .route("/apps/{name}/{action}", post(app_action))
        .route("/files", get(list_files))
        .route(
            "/files/content",
            get(download_file)
                .put(upload_file)
                .layer(DefaultBodyLimit::disable()),
        )
        .route("/files/archive", get(archive_files))
        .route("/files/folder", post(create_folder))
        .route("/files/move", post(move_files))
        .route("/files/copy", post(copy_files))
        .route("/files/import", post(import_files))
        .route("/files/search", get(search_files))
        .route("/files/usage", get(files_usage))
        .route("/files/places", get(file_places))
        .route(
            "/files/trash",
            get(trashed_files).post(trash_files).delete(empty_trash),
        )
        .route("/files/trash/{id}", delete(delete_trashed))
        .route("/files/trash/{id}/restore", post(restore_trashed))
        .route(
            "/files/passwords",
            get(file_passwords).post(create_file_password),
        )
        .route("/files/passwords/{id}", delete(delete_file_password))
        .route("/secrets", get(secrets_status))
        .route("/secrets/{vault}", get(list_secrets).post(create_secret))
        .route("/secrets/{vault}/unlock", post(unlock_vault))
        .route(
            "/secrets/{vault}/{id}",
            get(read_secret).put(change_secret).delete(delete_secret),
        );
    finish(api, server.clone(), true).layer(from_fn_with_state(server, seat_guard))
}

async fn dav_route(
    State(state): State<AppState>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    dav::handle(state, client, request).await
}

fn finish(api: Router<AppState>, server: Arc<Server>, files: bool) -> Router {
    let api = api
        .fallback(async || AppError::Api(StatusCode::NOT_FOUND, "not_found"))
        .layer(map_response(no_store));
    let header = |name: HeaderName, value: &'static str| {
        SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
    };
    let mut router = Router::new().nest("/api", api);
    if files {
        router = router
            .route(dav::PREFIX, any(dav_route))
            .route(&format!("{}/", dav::PREFIX), any(dav_route))
            .route(&format!("{}/{{*path}}", dav::PREFIX), any(dav_route));
    }
    router
        .fallback_service(get(web::serve))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(header(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(header(header::X_FRAME_OPTIONS, "DENY"))
        .layer(header(header::REFERRER_POLICY, "no-referrer"))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        ))
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request| {
                tracing::info_span!("http", method = %request.method(), path = request.uri().path())
            }),
        )
        .with_state(server)
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

struct Token(String);

impl<S: Sync> FromRequestParts<S> for Token {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|token| Self(token.to_owned()))
            .ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))
    }
}

struct SignedIn;

struct Admin;

async fn current_user(parts: &mut Parts, state: &AppState) -> Result<User> {
    if let Some(CloudUser(user, _)) = parts.extensions.get::<CloudUser>() {
        return Ok(user.clone());
    }
    if let Some(Forwarded(user)) = parts.extensions.get::<Forwarded>() {
        return Ok(user.clone());
    }
    let Token(token) = Token::from_request_parts(parts, state).await?;
    let user = state.auth.user(&token).await?;
    user.ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))
}

impl FromRequestParts<AppState> for SignedIn {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        current_user(parts, state).await.map(|_| Self)
    }
}

struct Reader(Files);

impl FromRequestParts<AppState> for Reader {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        let key = files::query_values(parts.uri.query().unwrap_or_default(), "key")
            .and_then(|keys| keys.into_iter().next());
        let user = match key {
            Some(key) => state.auth.media_user(&key).await?,
            None => Some(current_user(parts, state).await?),
        };
        let user = user.ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))?;
        drive(state, &user, system_files(parts)).await.map(Self)
    }
}

struct Drive(Files, User);

impl FromRequestParts<AppState> for Drive {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        let user = current_user(parts, state).await?;
        Ok(Self(drive(state, &user, system_files(parts)).await?, user))
    }
}

fn system_files(parts: &Parts) -> bool {
    files::query_values(parts.uri.query().unwrap_or_default(), "system")
        .is_some_and(|values| values.iter().any(|value| value == "1"))
}

pub async fn drive(state: &Server, user: &User, system: bool) -> Result<Files> {
    if user.role == auth::ADMIN {
        if system {
            return Ok(state.files.clone());
        }
        let home = linux_account(state, user)
            .await?
            .map(|account| account.home);
        return Ok(state.files.fenced(home));
    }
    let account = linux_account(state, user)
        .await?
        .filter(|account| account.uid != 0)
        .ok_or(AppError::Api(StatusCode::FORBIDDEN, "no_account"))?;
    Files::scoped(account.home, account.uid, account.gid).await
}

struct Developer;

impl FromRequestParts<AppState> for Developer {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        let Token(token) = Token::from_request_parts(parts, state).await?;
        if state.auth.is_dev_token(&token).await? {
            return Ok(Self);
        }
        Err(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))
    }
}

struct Person(User);

impl FromRequestParts<AppState> for Person {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        current_user(parts, state).await.map(Self)
    }
}

impl FromRequestParts<AppState> for Admin {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        if current_user(parts, state).await?.role != auth::ADMIN {
            return Err(AppError::Api(StatusCode::FORBIDDEN, "forbidden"));
        }
        Ok(Self)
    }
}

async fn status(
    State(state): State<AppState>,
    cloud: Option<Extension<CloudUser>>,
    token: Result<Token>,
) -> Result<Json<Value>> {
    let (user, media_key) = match (&cloud, token) {
        (Some(Extension(CloudUser(user, _))), _) => (Some(user.clone()), None),
        (None, Ok(Token(token))) => {
            let user = state.auth.user(&token).await?;
            let key = user.as_ref().map(|_| auth::media_key(&token));
            (user, key)
        }
        (None, Err(_)) => (None, None),
    };
    Ok(Json(json!({
        "mode": state.auth.mode().await?,
        "setup_required": state.auth.setup_required().await?,
        "cloud": cloud.is_some(),
        "cloud_url": cloud.and_then(|_| state.remote.cloud_url()),
        "user": user,
        "media_key": media_key,
        "edition": state.cluster.edition(),
        "cluster": state.cluster.summary().await,
    })))
}

struct SetupCode;

impl FromRequestParts<AppState> for SetupCode {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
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

#[derive(Serialize)]
struct SignedInResponse {
    token: String,
}

#[derive(Deserialize)]
struct Setup {
    #[serde(default)]
    code: String,
    username: String,
    password: String,
}

fn check_new_password(password: &str) -> Result<()> {
    if (12..=256).contains(&password.chars().count()) {
        Ok(())
    } else {
        Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_password"))
    }
}

async fn setup(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    seat: Option<Extension<Seat>>,
    Json(body): Json<Setup>,
) -> Result<Json<SignedInResponse>> {
    let username = body.username.trim().to_ascii_lowercase();
    if !accounts::valid_name(&username) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
    }
    check_new_password(&body.password)?;
    if state.auth.mode().await? != Mode::Local {
        return Err(AppError::Api(StatusCode::CONFLICT, "already_set_up"));
    }
    let token = if matches!(seat, Some(Extension(Seat::Greeter))) {
        state
            .auth
            .setup_at_screen(&username, &body.password)
            .await?
    } else {
        state.limiter.check(format!("setup:{}", address.ip()), 10)?;
        state
            .auth
            .setup(&body.code, &username, &body.password)
            .await?
    };
    Ok(Json(SignedInResponse { token }))
}

#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
}

async fn login(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Json(body): Json<Login>,
) -> Result<Json<SignedInResponse>> {
    let username = body.username.trim().to_ascii_lowercase();
    if username.chars().count() > 64 || body.password.chars().count() > 256 {
        return Err(AppError::Api(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
        ));
    }
    state.limiter.check(format!("login:{}", address.ip()), 20)?;
    let token = state.auth.login(&username, body.password).await?;
    Ok(Json(SignedInResponse { token }))
}

async fn logout(State(state): State<AppState>, Token(token): Token) -> Result<StatusCode> {
    state.auth.logout(&token).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn system_info(State(state): State<AppState>, _: SignedIn) -> Result<Json<system::Info>> {
    tokio::task::spawn_blocking(move || Json(system::snapshot(&state.data_dir)))
        .await
        .map_err(AppError::internal)
}

#[derive(Deserialize)]
struct UpdateQuery {
    #[serde(default)]
    check: bool,
}

async fn update_view(
    State(state): State<AppState>,
    _: Admin,
    Query(query): Query<UpdateQuery>,
) -> Result<Json<update::View>> {
    Ok(Json(state.updater.view(query.check).await?))
}

#[derive(Deserialize)]
struct StartUpdate {
    version: String,
}

async fn start_update(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<StartUpdate>,
) -> Result<StatusCode> {
    state.updater.start(&body.version).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn dismiss_update(State(state): State<AppState>, _: Admin) -> Result<StatusCode> {
    state.updater.dismiss()?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Channel {
    beta: Option<bool>,
    channel: Option<update::Channel>,
}

async fn machine_view(
    State(state): State<AppState>,
    _: Admin,
) -> Result<Json<crate::machine::Settings>> {
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || Json(crate::machine::read(&data_dir)))
        .await
        .map_err(AppError::internal)
}

async fn machine_change(
    State(state): State<AppState>,
    Person(user): Person,
    Json(change): Json<crate::machine::Change>,
) -> Result<StatusCode> {
    if user.role != auth::ADMIN {
        return Err(AppError::Api(StatusCode::FORBIDDEN, "forbidden"));
    }
    crate::machine::check(&change)
        .map_err(|why| AppError::Api(StatusCode::BAD_REQUEST, why.code()))?;
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || crate::machine::apply(&change, &data_dir, &user.username))
        .await
        .map_err(AppError::internal)?
        .map_err(AppError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

fn network_error(why: crate::network::Failure) -> AppError {
    use crate::network::Failure;
    match why {
        Failure::Other(detail) => AppError::internal(detail),
        Failure::Unmanaged => AppError::Api(StatusCode::CONFLICT, why.code()),
        _ => AppError::Api(StatusCode::BAD_REQUEST, why.code()),
    }
}

async fn network_blocking(
    work: impl FnOnce() -> std::result::Result<(), crate::network::Failure> + Send + 'static,
) -> Result<StatusCode> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(AppError::internal)?
        .map_err(network_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn network_view(_: SignedIn) -> Result<Json<crate::network::Network>> {
    tokio::task::spawn_blocking(|| Json(crate::network::read()))
        .await
        .map_err(AppError::internal)
}

fn at_desk_or_admin(seat: &Option<Extension<Seat>>, user: &User) -> Result<()> {
    if user.role == auth::ADMIN || matches!(seat, Some(Extension(Seat::User(_)))) {
        Ok(())
    } else {
        Err(forbidden())
    }
}

async fn network_wifi(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<crate::network::Toggle>,
) -> Result<StatusCode> {
    at_desk_or_admin(&seat, &user)?;
    network_blocking(move || crate::network::set_wifi(body.enabled)).await
}

async fn network_join(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<crate::network::Join>,
) -> Result<StatusCode> {
    at_desk_or_admin(&seat, &user)?;
    crate::network::check_join(&body).map_err(network_error)?;
    network_blocking(move || crate::network::join(&body)).await
}

async fn network_forget(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<crate::network::Forget>,
) -> Result<StatusCode> {
    at_desk_or_admin(&seat, &user)?;
    crate::network::check_ssid(&body.ssid).map_err(network_error)?;
    network_blocking(move || crate::network::forget(&body.ssid)).await
}

async fn network_scan(_: Person) -> Result<StatusCode> {
    network_blocking(crate::network::scan).await
}

async fn power_view(_: SignedIn) -> Result<Json<crate::power::Power>> {
    tokio::task::spawn_blocking(|| Json(crate::power::read()))
        .await
        .map_err(AppError::internal)
}

async fn power_action(
    seat: Option<Extension<Seat>>,
    Person(user): Person,
    Json(body): Json<crate::power::Action>,
) -> Result<StatusCode> {
    at_desk_or_admin(&seat, &user)?;
    let verb = crate::power::command(&body.action)
        .ok_or(AppError::Api(StatusCode::BAD_REQUEST, "invalid_action"))?;
    if !crate::power::managed() {
        return Err(AppError::Api(StatusCode::CONFLICT, "unmanaged"));
    }
    tokio::task::spawn_blocking(move || crate::power::act(verb))
        .await
        .map_err(AppError::internal)?
        .map_err(AppError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_update_channel(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Channel>,
) -> Result<StatusCode> {
    let channel = match (body.channel, body.beta) {
        (Some(channel), _) => channel,
        (None, Some(true)) => update::Channel::Beta,
        (None, Some(false)) => update::Channel::Ga,
        (None, None) => return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_body")),
    };
    state.updater.set_channel(channel)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn containers(State(state): State<AppState>, _: Admin) -> Result<Json<Vec<Container>>> {
    Ok(Json(state.docker.containers().await?))
}

async fn store(State(state): State<AppState>, _: SignedIn) -> Result<Response> {
    let apps = state.remote.store().await?;
    let headers = [(header::CONTENT_TYPE, "application/json")];
    Ok((headers, apps).into_response())
}

async fn desktop_user(state: &AppState, token: &str) -> Result<String> {
    let user = state
        .auth
        .user(token)
        .await?
        .ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))?;
    state
        .auth
        .linux_name(&user)
        .await?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "account_not_found"))
}

fn forbidden() -> AppError {
    AppError::Api(StatusCode::FORBIDDEN, "forbidden")
}

async fn start_desktop(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
    Token(token): Token,
) -> Result<StatusCode> {
    if !matches!(seat, Some(Extension(Seat::Greeter))) {
        return Err(forbidden());
    }
    let linux = desktop_user(&state, &token).await?;
    if !crate::seat::available() {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "not_found"));
    }
    let stale = state
        .seats
        .open(Seat::User(linux.clone()))
        .map_err(AppError::internal)?;
    for token in stale {
        state.auth.logout(&token).await?;
    }
    if let Err(error) = crate::seat::start(&linux).await {
        for token in state.seats.revoke(&Seat::User(linux)) {
            state.auth.logout(&token).await?;
        }
        return Err(error);
    }
    Ok(StatusCode::ACCEPTED)
}

async fn end_desktop(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
    Token(token): Token,
) -> Result<StatusCode> {
    let linux = desktop_user(&state, &token).await?;
    match seat {
        Some(Extension(Seat::Greeter)) => {}
        Some(Extension(Seat::User(name))) if name == linux => {}
        _ => return Err(forbidden()),
    }
    state.auth.logout(&token).await?;
    for token in state.seats.revoke(&Seat::User(linux.clone())) {
        state.auth.logout(&token).await?;
    }
    crate::seat::stop(&linux).await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Serialize)]
struct DesktopPerson {
    username: String,
    name: String,
    look: Option<Value>,
}

async fn desktop_people(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
) -> Result<Json<Vec<DesktopPerson>>> {
    if !matches!(seat, Some(Extension(Seat::Greeter))) {
        return Err(forbidden());
    }
    if state.auth.mode().await? != Mode::Local {
        return Ok(Json(Vec::new()));
    }
    let accounts = state.auth.accounts().list();
    let mut people = Vec::new();
    for local in state.auth.store().locals().await? {
        let Some(account) = accounts.iter().find(|a| a.name == local.username) else {
            continue;
        };
        let name = match account.full_name.trim() {
            "" => local.username.clone(),
            name => name.to_owned(),
        };
        let look = state
            .auth
            .look(&local.id)
            .await?
            .and_then(|saved| serde_json::from_str::<Value>(&saved).ok())
            .map(|saved| {
                let shown = ["accent", "wallpaper", "icons", "mode"]
                    .into_iter()
                    .filter_map(|key| Some((key.to_owned(), Value::String(saved[key].as_str()?.to_owned()))))
                    .collect::<serde_json::Map<_, _>>();
                Value::Object(shown)
            });
        people.push(DesktopPerson {
            username: local.username,
            name,
            look,
        });
    }
    Ok(Json(people))
}

async fn desktop_token(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
) -> Result<Json<SignedInResponse>> {
    let Some(Extension(seat)) = seat else {
        return Err(forbidden());
    };
    let Seat::User(linux) = &seat else {
        return Err(forbidden());
    };
    let user = state
        .auth
        .user_for_linux(linux)
        .await?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "account_not_found"))?;
    let token = state.auth.seat_session(&user).await?;
    if !state.seats.remember(&seat, &token) {
        state.auth.logout(&token).await?;
        return Err(forbidden());
    }
    Ok(Json(SignedInResponse { token }))
}

async fn seat_guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let Some(Seat::User(linux)) = request.extensions().get::<Seat>().cloned() else {
        return next.run(request).await;
    };
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_owned);
    let key = files::query_values(request.uri().query().unwrap_or_default(), "key")
        .and_then(|keys| keys.into_iter().next());
    for (credential, media) in [(token, false), (key, true)] {
        let Some(credential) = credential else {
            continue;
        };
        let user = if media {
            state.auth.media_user(&credential).await
        } else {
            state.auth.user(&credential).await
        };
        let owner = match user {
            Ok(Some(user)) => state.auth.linux_name(&user).await.ok().flatten(),
            Ok(None) => continue,
            Err(error) => return error.into_response(),
        };
        if owner.as_deref() != Some(linux.as_str()) {
            return forbidden().into_response();
        }
    }
    next.run(request).await
}

async fn linux_status(State(state): State<AppState>, _: SignedIn) -> Json<crate::linux::Status> {
    Json(state.linux.status().await)
}

#[derive(Deserialize)]
struct LinuxSearch {
    #[serde(default)]
    q: String,
}

async fn linux_search(
    State(state): State<AppState>,
    _: SignedIn,
    Query(search): Query<LinuxSearch>,
) -> Result<Response> {
    let found = state.remote.linux_search(&search.q).await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], found).into_response())
}

async fn linux_install(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<StatusCode> {
    let meta = if body.iter().all(u8::is_ascii_whitespace) {
        crate::linux::Meta::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| AppError::Api(StatusCode::BAD_REQUEST, "invalid_body"))?
    };
    state.linux.start(&id, crate::linux::Action::Install, meta)?;
    Ok(StatusCode::ACCEPTED)
}

async fn linux_remove(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state
        .linux
        .start(&id, crate::linux::Action::Remove, crate::linux::Meta::default())?;
    Ok(StatusCode::ACCEPTED)
}

async fn linux_update(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state
        .linux
        .start(&id, crate::linux::Action::Update, crate::linux::Meta::default())?;
    Ok(StatusCode::ACCEPTED)
}

async fn linux_check(State(state): State<AppState>, _: Admin) -> StatusCode {
    state.linux.check();
    StatusCode::ACCEPTED
}

async fn linux_app(
    State(state): State<AppState>,
    _: SignedIn,
    Path(id): Path<String>,
) -> Result<Response> {
    if !crate::linux::valid_id(&id) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    let found = state.remote.linux_app(&id).await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], found).into_response())
}

async fn linux_dismiss(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> StatusCode {
    state.linux.dismiss(&id);
    StatusCode::NO_CONTENT
}

async fn linux_pause(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.linux.pause(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn linux_resume(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.linux.resume(&id)?;
    Ok(StatusCode::ACCEPTED)
}

async fn linux_cancel(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.linux.cancel(&id).await?;
    Ok(StatusCode::NO_CONTENT)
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
    Ok(Json(state.apps.list().await?))
}

async fn to_completion<T: Send + 'static>(
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    tokio::spawn(work).await.map_err(AppError::internal)?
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

fn pinned(version: &str, digest: Option<String>) -> Result<String> {
    if !template::valid_version(version) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_version"));
    }
    match digest.filter(|d| template::valid_digest(d)) {
        Some(digest) => Ok(template::pinned(version, &digest)),
        None => Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_digest")),
    }
}

fn from_store(body: &mut Install) -> Result<Option<FromStore>> {
    let Some(version) = body.version.take() else {
        return Ok(None);
    };
    let version = pinned(&version, body.digest.take())?;
    Ok(Some(FromStore {
        version,
        timezone: body.timezone.take().unwrap_or_default(),
        web_port: body.web_port.filter(|port| *port > 0),
        settings: checked(std::mem::take(&mut body.settings))?,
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
        version: pinned(&body.version, body.digest)?,
        timezone: body.timezone.unwrap_or_default(),
        web_port: None,
        settings: checked(body.settings)?,
    };
    let job = state.apps.begin(&name, "update")?;
    let work = async move { state.apps.update(job, &name, &body.compose, to).await };
    respond(&headers, StatusCode::NO_CONTENT, work).await
}

#[derive(Deserialize)]
struct RepoRef {
    repo: crate::deploy::git::Repo,
    commit: String,
    compose: String,
}

#[derive(Deserialize)]
struct DeployInstall {
    #[serde(default)]
    service: bool,
    revision: Option<String>,
    repo: Option<RepoRef>,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

fn with_env(compose: &str, env: &BTreeMap<String, String>) -> Result<String> {
    if env.is_empty() {
        return Ok(compose.to_owned());
    }
    let mut config: Value = serde_json::from_str(compose).map_err(AppError::internal)?;
    for service in config["services"]
        .as_object_mut()
        .into_iter()
        .flat_map(|services| services.values_mut())
    {
        if !service["environment"].is_object() {
            service["environment"] = json!({});
        }
        let environment = service["environment"].as_object_mut().expect("an object");
        for (name, value) in env {
            environment
                .entry(name.clone())
                .or_insert_with(|| json!(value.replace('$', "$$")));
        }
    }
    serde_json::to_string(&config).map_err(AppError::internal)
}

fn render_vars(
    secrets: &BTreeMap<String, String>,
    env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut vars = env.clone();
    vars.extend(secrets.clone());
    vars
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

async fn rendered(
    state: &Server,
    name: &str,
    repo: &RepoRef,
    secrets: &BTreeMap<String, String>,
) -> Result<String> {
    checked_secrets(secrets)?;
    if !crate::deploy::git::valid_path(&repo.compose) {
        return Err(files::invalid());
    }
    let git = crate::deploy::git::Git::new(&state.apps, &state.data_dir);
    let checkout = git.checkout(&repo.repo, &repo.commit).await?;
    let file = checkout.join(&repo.compose);
    if !tokio::fs::try_exists(&file).await? {
        return Err(AppError::Git(format!(
            "there's no {} in the repository",
            repo.compose
        )));
    }
    state.apps.render(name, &file, secrets).await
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
    if let Some(deploy) = &deploy {
        let vars = render_vars(&deploy.secrets, &deploy.env);
        if let Some(repo) = &deploy.repo {
            body.compose = rendered(&state, &body.name, repo, &vars).await?;
        } else if !vars.is_empty() {
            body.compose = rendered_inline(&state, &body.name, &body.compose, &vars).await?;
        }
        body.compose = with_env(&body.compose, &deploy.env)?;
    }
    let from = from_store(&mut body)?;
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
    compose: Option<String>,
    repo: Option<RepoRef>,
    #[serde(default)]
    service: bool,
    revision: Option<String>,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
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
    let vars = render_vars(&body.secrets, &body.env);
    let compose = match (&body.repo, body.compose) {
        (Some(repo), _) => Some(rendered(&state, &name, repo, &vars).await?),
        (None, Some(compose)) if !vars.is_empty() => {
            Some(rendered_inline(&state, &name, &compose, &vars).await?)
        }
        (None, compose) => compose,
    };
    let compose = compose
        .map(|compose| with_env(&compose, &body.env))
        .transpose()?;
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
    let work = async move { state.apps.remove(job, &name, body.delete_volumes).await };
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

async fn list_native(State(state): State<AppState>, _: SignedIn) -> Json<Vec<native::Listing>> {
    Json(state.native.list())
}

const MAX_HOME: usize = 64 * 1024;

async fn home(State(state): State<AppState>, Person(person): Person) -> Result<Json<Value>> {
    let saved = state.auth.home(&person.id).await?;
    Ok(Json(
        saved
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({})),
    ))
}

async fn set_home(
    State(state): State<AppState>,
    Person(person): Person,
    Json(body): Json<Value>,
) -> Result<StatusCode> {
    if !body.is_object() {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_layout"));
    }
    let layout = body.to_string();
    if layout.len() > MAX_HOME {
        return Err(AppError::Api(
            StatusCode::PAYLOAD_TOO_LARGE,
            "layout_too_large",
        ));
    }
    state.auth.set_home(&person.id, &layout).await?;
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

async fn look(State(state): State<AppState>, Person(person): Person) -> Result<Json<Value>> {
    let saved = state.auth.look(&person.id).await?;
    Ok(Json(
        saved
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({})),
    ))
}

async fn set_look(
    State(state): State<AppState>,
    Person(person): Person,
    Json(body): Json<Value>,
) -> Result<StatusCode> {
    let look = body.to_string();
    if !body.is_object() || look.len() > 4096 {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_look"));
    }
    state.auth.set_look(&person.id, &look).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn windows(State(state): State<AppState>, Person(person): Person) -> Result<Json<Value>> {
    let saved = state.auth.windows(&person.id).await?;
    Ok(Json(
        saved
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({})),
    ))
}

async fn set_windows(
    State(state): State<AppState>,
    Person(person): Person,
    Json(body): Json<Value>,
) -> Result<StatusCode> {
    if !body.is_object() {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_windows"));
    }
    let session = body.to_string();
    if session.len() > MAX_HOME {
        return Err(AppError::Api(
            StatusCode::PAYLOAD_TOO_LARGE,
            "windows_too_large",
        ));
    }
    state.auth.set_windows(&person.id, &session).await?;
    Ok(StatusCode::NO_CONTENT)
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

async fn list_dev_tokens(State(state): State<AppState>, _: Admin) -> Result<Json<Vec<DevToken>>> {
    Ok(Json(state.auth.dev_tokens().await?))
}

#[derive(Deserialize)]
struct NewDevToken {
    name: String,
}

async fn create_dev_token(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<NewDevToken>,
) -> Result<(StatusCode, Json<Value>)> {
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
    }
    let (token, secret) = state.auth.create_dev_token(name).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "token": token, "secret": secret })),
    ))
}

async fn delete_dev_token(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    if !state.auth.delete_dev_token(&id).await? {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "not_found"));
    }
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
                Source::Compose(_) => "compose".to_owned(),
                Source::ComposeFile(path) => path.clone(),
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
                    })
                })
                .collect();
            let database = app.database.as_ref().map(|db| {
                let used_by: Vec<&String> = now
                    .spec
                    .apps
                    .iter()
                    .filter(|(_, other)| other.databases.contains(name))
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
                "databases": app.databases,
                "group": now.spec.group(name),
                "from": from,
                "on": on,
                "copies": app.running(),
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
    activity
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
    let domains: Vec<Value> = spec
        .routes()
        .into_iter()
        .map(|(domain, app)| {
            let certificate = traffic
                .certificates
                .get(&domain)
                .map(|c| json!({ "expires_at": c.expires_at, "issued_at": c.issued_at }));
            json!({
                "domain": domain,
                "app": app,
                "ports": deploy.ports.get(&app).cloned().unwrap_or_default(),
                "certificate": certificate,
            })
        })
        .collect();
    json!({
        "entries": entries,
        "domains": domains,
        "tunnel": traffic.tunnel.map(|t| json!({ "set_at": t.set_at, "by": t.by })),
        "internal_port": crate::entry::INTERNAL,
    })
}

async fn deploy_view(state: &Server) -> Result<Value> {
    use crate::cluster::Origin;
    let deploy = state
        .cluster
        .deploy_state()
        .await
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
    let (plan, items) = match crate::deploy::run::current(state).await? {
        Some(now) => (plan_json(&now.world, &now.plan), items_json(&now)),
        None => (json!({ "steps": [], "notes": [] }), Vec::new()),
    };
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
        "activity": leader_activity(state).await,
        "key": deploy.key.map(|k| k.public),
        "history": history,
        "waiting": waiting,
        "held": deploy.held,
        "approve": deploy.approve,
        "vaults": vaults,
        "traffic": traffic,
    }))
}

fn uploadable(spec: &crate::deploy::Spec) -> Option<Response> {
    let files = spec.files();
    if files.is_empty() {
        return None;
    }
    Some(invalid_deploy(
        files
            .into_iter()
            .map(|(app, _)| crate::deploy::Problem {
                app: Some(app.to_owned()),
                message: "Compose files from a repository only work when deploying from git. Put the compose file inline instead.".into(),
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

#[derive(Deserialize)]
struct StatsQuery {
    range: Option<String>,
}

async fn stats(
    State(state): State<AppState>,
    _: Admin,
    Query(query): Query<StatsQuery>,
) -> Result<Json<crate::stats::Stats>> {
    let range = match query.range.as_deref() {
        Some("day") => crate::stats::Range::Day,
        _ => crate::stats::Range::Hour,
    };
    crate::stats::start(&state.data_dir)
        .stats(range)
        .map(Json)
        .ok_or(AppError::Api(
            StatusCode::SERVICE_UNAVAILABLE,
            "stats_warming_up",
        ))
}

async fn stats_processes(
    State(state): State<AppState>,
    _: Admin,
) -> Result<Json<crate::stats::Processes>> {
    let mut found = crate::stats::start(&state.data_dir).processes();
    let apps: BTreeMap<String, String> = state
        .docker
        .containers()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| {
            let project = c.labels.get("com.docker.compose.project")?;
            Some((
                c.id,
                project.strip_prefix("innos-").unwrap_or(project).to_owned(),
            ))
        })
        .collect();
    for process in &mut found.processes {
        process.app = process
            .container
            .as_ref()
            .and_then(|id| apps.get(id).cloned());
    }
    Ok(Json(found))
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
    let window = state.apps.rewind_window(&name).await?;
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
    let work = async move { state.apps.rewind(job, &name, body.at).await };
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
    let env = crate::databases::env_for(&[(name.clone(), engine, password)]);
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
                set_at: crate::cluster::now(),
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

async fn dev_check(_: Developer) -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn dev_install(
    State(state): State<AppState>,
    _: Developer,
    body: axum::body::Bytes,
) -> Result<(StatusCode, Json<native::Listing>)> {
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

#[derive(Deserialize)]
struct RemoveNative {
    #[serde(default)]
    delete_data: bool,
}

async fn install_native(
    State(state): State<AppState>,
    _: Admin,
    body: axum::body::Bytes,
) -> Result<(StatusCode, Json<native::Listing>)> {
    let work = async move { state.native.install(body.to_vec()).await };
    Ok((StatusCode::CREATED, Json(to_completion(work).await?)))
}

async fn uninstall_native(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
    Json(body): Json<RemoveNative>,
) -> Result<StatusCode> {
    state.native.uninstall(&id, body.delete_data).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NativeView {
    #[serde(default = "root")]
    route: String,
    state: Option<String>,
    event: Option<native::Event>,
    locale: Option<native::Viewer>,
}

fn root() -> String {
    "/".into()
}

async fn native_view(
    State(state): State<AppState>,
    Person(person): Person,
    Path(id): Path<String>,
    Json(body): Json<NativeView>,
) -> Result<Json<Value>> {
    let work = async move {
        state
            .native
            .view(
                &id,
                caller(&state, person, body.locale).await,
                body.route,
                body.state,
                body.event,
            )
            .await
    };
    to_completion(work).await.map(Json)
}

#[derive(Deserialize)]
struct NativeSearch {
    query: String,
    locale: Option<native::Viewer>,
}

async fn native_search(
    State(state): State<AppState>,
    Person(person): Person,
    Path(id): Path<String>,
    Json(body): Json<NativeSearch>,
) -> Result<Json<Value>> {
    let query: String = body.query.chars().take(200).collect();
    let work = async move {
        let caller = caller(&state, person, body.locale).await;
        state.native.search(&id, caller, &query).await
    };
    to_completion(work).await.map(Json)
}

#[derive(Deserialize)]
struct NativeWidget {
    size: String,
    locale: Option<native::Viewer>,
}

#[derive(Deserialize)]
struct NativeWidgetEvent {
    #[serde(flatten)]
    event: native::Event,
    locale: Option<native::Viewer>,
}

async fn native_widget(
    State(state): State<AppState>,
    Person(person): Person,
    Path((id, name)): Path<(String, String)>,
    Json(body): Json<NativeWidget>,
) -> Result<Json<Value>> {
    let work = async move {
        let caller = caller(&state, person, body.locale).await;
        state.native.widget(&id, caller, &name, &body.size).await
    };
    to_completion(work).await.map(Json)
}

async fn native_widget_event(
    State(state): State<AppState>,
    Person(person): Person,
    Path((id, name)): Path<(String, String)>,
    Json(body): Json<NativeWidgetEvent>,
) -> Result<Json<Value>> {
    let work = async move {
        let caller = caller(&state, person, body.locale).await;
        state
            .native
            .widget_event(&id, caller, &name, body.event)
            .await
    };
    to_completion(work).await.map(Json)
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
struct At {
    #[serde(default)]
    path: String,
}

async fn list_files(Drive(files, _): Drive, Query(at): Query<At>) -> Result<Json<Value>> {
    let entries = files.list(at.path.clone()).await?;
    let path = files::parts(&at.path)?.join("/");
    Ok(Json(json!({ "path": path, "entries": entries })))
}

#[derive(Deserialize)]
struct Download {
    path: String,
    #[serde(default)]
    download: bool,
}

async fn download_file(
    Reader(files): Reader,
    method: axum::http::Method,
    headers: HeaderMap,
    Query(query): Query<Download>,
) -> Result<Response> {
    let head = method == axum::http::Method::HEAD;
    files
        .respond_as(query.path, &headers, head, query.download)
        .await
}

#[derive(Deserialize)]
struct Upload {
    path: String,
    #[serde(default)]
    replace: bool,
}

async fn upload_file(
    Drive(files, _): Drive,
    headers: HeaderMap,
    Query(query): Query<Upload>,
    body: Body,
) -> Result<StatusCode> {
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let replace = if query.replace {
        Replace::Delete
    } else {
        Replace::Never
    };
    let created = files.upload(query.path, body, replace, length).await?;
    Ok(if created {
        StatusCode::CREATED
    } else {
        StatusCode::NO_CONTENT
    })
}

async fn archive_files(Reader(files): Reader, RawQuery(query): RawQuery) -> Result<Response> {
    let paths =
        files::query_values(query.as_deref().unwrap_or(""), "path").ok_or_else(files::invalid)?;
    if paths.len() > 1000 {
        return Err(files::invalid());
    }
    let (name, body) = files.archive(paths).await?;
    let headers = [
        (header::CONTENT_TYPE, "application/x-tar".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            files::disposition(false, &name),
        ),
    ];
    Ok((headers, body).into_response())
}

#[derive(Deserialize)]
struct NewFolder {
    path: String,
}

async fn create_folder(Drive(files, _): Drive, Json(body): Json<NewFolder>) -> Result<StatusCode> {
    files.create_folder(body.path).await?;
    Ok(StatusCode::CREATED)
}

#[derive(Deserialize)]
struct Transfer {
    from: String,
    to: String,
    #[serde(default)]
    replace: bool,
}

fn replacing(replace: bool) -> Replace {
    if replace {
        Replace::ToTrash
    } else {
        Replace::Never
    }
}

async fn move_files(Drive(files, _): Drive, Json(body): Json<Transfer>) -> Result<StatusCode> {
    let replace = replacing(body.replace);
    files.move_to(body.from, body.to, replace).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn copy_files(Drive(files, _): Drive, Json(body): Json<Transfer>) -> Result<StatusCode> {
    let replace = replacing(body.replace);
    files.copy_to(body.from, body.to, replace).await?;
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

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    path: String,
    q: String,
}

async fn search_files(
    Drive(files, _): Drive,
    Query(query): Query<Search>,
) -> Result<Json<Vec<files::Found>>> {
    Ok(Json(files.search(query.path, query.q).await?))
}

async fn files_usage(Drive(files, _): Drive, Query(at): Query<At>) -> Result<Json<Value>> {
    Ok(Json(json!(files.usage(at.path).await?)))
}

async fn caller(state: &Server, person: User, viewer: Option<native::Viewer>) -> native::Caller {
    native::Caller {
        home: native_home(state, &person).await,
        person,
        viewer,
    }
}

async fn native_home(state: &Server, user: &User) -> Option<native::Home> {
    let account = linux_account(state, user).await.ok()??;
    let files = drive(state, user, false).await.ok()?;
    let base = files.path_of(&account.home)?;
    Some(native::Home { files, base })
}

async fn linux_account(state: &Server, user: &User) -> Result<Option<Account>> {
    Ok(state
        .auth
        .linux_name(user)
        .await?
        .and_then(|name| state.auth.accounts().find(&name)))
}

async fn file_places(
    State(state): State<AppState>,
    Drive(files, user): Drive,
) -> Result<Json<files::Places>> {
    let home = linux_account(&state, &user)
        .await?
        .map(|account| account.home);
    Ok(Json(files.places(home).await?))
}

#[derive(Serialize)]
struct AccountView {
    user: Option<String>,
    accounts: Vec<Account>,
    suggested: String,
    has_password: bool,
}

async fn cloud_owner(state: &Server, user: &User) -> Result<bool> {
    let link = state.auth.store().link().await?;
    Ok(link.is_some_and(|link| link.account_id == user.id))
}

async fn account(State(state): State<AppState>, Person(user): Person) -> Result<Json<AccountView>> {
    let cloud = state.auth.mode().await? == Mode::Cloud;
    let chooses = cloud && cloud_owner(&state, &user).await?;
    let name = if cloud && !chooses {
        state.auth.linux_name(&user).await?
    } else {
        linux_account(&state, &user)
            .await?
            .map(|account| account.name)
    };
    Ok(Json(AccountView {
        user: name,
        accounts: if chooses {
            state.auth.accounts().list()
        } else {
            Vec::new()
        },
        suggested: accounts::suggest(&user.username),
        has_password: state.auth.has_password(&user).await?,
    }))
}

#[derive(Deserialize)]
struct ChooseAccount {
    name: String,
    #[serde(default)]
    create: bool,
    password: Option<String>,
}

async fn set_account(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Person(user): Person,
    Json(body): Json<ChooseAccount>,
) -> Result<StatusCode> {
    if linux_account(&state, &user).await?.is_some() {
        return Err(AppError::Api(StatusCode::CONFLICT, "account_chosen"));
    }
    let cloud = state.auth.mode().await? == Mode::Cloud;
    if cloud && !cloud_owner(&state, &user).await? {
        return Err(AppError::Api(StatusCode::FORBIDDEN, "forbidden"));
    }
    let name = if cloud {
        body.name.trim().to_ascii_lowercase()
    } else {
        user.username.clone()
    };
    if !accounts::valid_name(&name) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
    }
    let list = state.auth.accounts();
    if cloud {
        if body.create {
            list.create(&name, &name, None).await?;
        } else if list.find(&name).is_none() {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "account_not_found"));
        }
        list.allow_admin(&name, true)?;
    } else {
        let password = body.password.unwrap_or_default();
        if state.auth.has_password(&user).await? {
            state.limiter.check(format!("login:{}", address.ip()), 20)?;
            if !state.auth.confirm(&user, &password).await? {
                return Err(AppError::Api(
                    StatusCode::UNAUTHORIZED,
                    "invalid_credentials",
                ));
            }
        } else {
            check_new_password(&password)?;
        }
        if list.find(&name).is_none() {
            list.create(&name, &name, Some(&password)).await?;
            if user.role == auth::ADMIN {
                list.allow_admin(&name, false)?;
            }
        }
        if !state.auth.has_password(&user).await? {
            state.auth.set_password(&user, &password).await?;
        }
    }
    if cloud {
        state.auth.set_linux_user(&name).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct PersonView {
    id: String,
    name: String,
    role: String,
    account: Option<String>,
    owner: bool,
    pending: bool,
    me: bool,
}

#[derive(Serialize)]
struct PeopleView {
    cloud: bool,
    people: Vec<PersonView>,
}

async fn people(
    State(state): State<AppState>,
    _: Admin,
    Person(me): Person,
) -> Result<Json<PeopleView>> {
    let store = state.auth.store();
    let mut people = Vec::new();
    let cloud = state.auth.mode().await? == Mode::Cloud;
    if cloud {
        if let Some(link) = store.link().await? {
            people.push(PersonView {
                me: me.id == link.account_id,
                id: link.account_id,
                name: link.account_email,
                role: auth::ADMIN.into(),
                account: store.linux_user().await?,
                owner: true,
                pending: false,
            });
        }
        for member in store.members().await? {
            people.push(PersonView {
                me: member.account_id.as_deref() == Some(me.id.as_str()),
                id: member.email.clone(),
                name: member.email,
                role: member.role,
                account: Some(member.linux_user),
                owner: false,
                pending: member.account_id.is_none(),
            });
        }
    } else {
        for local in store.locals().await? {
            people.push(PersonView {
                me: local.id == me.id,
                account: Some(local.username.clone()),
                id: local.id,
                name: local.username,
                role: local.role,
                owner: false,
                pending: false,
            });
        }
    }
    Ok(Json(PeopleView { cloud, people }))
}

const CONFIRM_FOR: i64 = 5 * 60;

async fn confirm_it(
    state: &Server,
    cloud: Option<&CloudUser>,
    me: &User,
    password: Option<&str>,
    address: SocketAddr,
) -> Result<()> {
    if let Some(CloudUser(_, auth_at)) = cloud {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs().cast_signed());
        if auth_at.is_some_and(|at| at >= now - CONFIRM_FOR) {
            return Ok(());
        }
        return Err(AppError::Api(
            StatusCode::FORBIDDEN,
            "reauthentication_required",
        ));
    }
    state.limiter.check(format!("login:{}", address.ip()), 20)?;
    let password = password.unwrap_or_default();
    if password.chars().count() <= 256 && state.auth.confirm(me, password).await? {
        return Ok(());
    }
    Err(AppError::Api(
        StatusCode::UNAUTHORIZED,
        "invalid_credentials",
    ))
}

#[derive(Deserialize)]
struct NewPerson {
    confirm: Option<String>,
    role: String,
    username: Option<String>,
    password: Option<String>,
    email: Option<String>,
    account: Option<String>,
}

fn invalid(code: &'static str) -> AppError {
    AppError::Api(StatusCode::BAD_REQUEST, code)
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

async fn add_person(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    cloud: Option<Extension<CloudUser>>,
    _: Admin,
    Person(me): Person,
    Json(body): Json<NewPerson>,
) -> Result<StatusCode> {
    if !people::valid_role(&body.role) {
        return Err(invalid("invalid_role"));
    }
    let cloud = cloud.map(|Extension(user)| user);
    confirm_it(
        &state,
        cloud.as_ref(),
        &me,
        body.confirm.as_deref(),
        address,
    )
    .await?;
    let admin = body.role == auth::ADMIN;
    if state.auth.mode().await? != Mode::Cloud {
        let username = body
            .username
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !accounts::valid_name(&username) {
            return Err(invalid("invalid_username"));
        }
        let password = body.password.unwrap_or_default();
        check_new_password(&password)?;
        state
            .auth
            .add_local(&username, &password, &body.role)
            .await?;
        return Ok(StatusCode::CREATED);
    }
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

#[derive(Deserialize)]
struct ChangeRole {
    role: String,
    confirm: Option<String>,
}

async fn change_person(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    cloud: Option<Extension<CloudUser>>,
    _: Admin,
    Person(me): Person,
    Path(id): Path<String>,
    Json(body): Json<ChangeRole>,
) -> Result<StatusCode> {
    if !people::valid_role(&body.role) {
        return Err(invalid("invalid_role"));
    }
    let admin = body.role == auth::ADMIN;
    let (name, nopass) = person_account(&state, &me, &id).await?;
    if admin {
        let cloud = cloud.map(|Extension(user)| user);
        confirm_it(
            &state,
            cloud.as_ref(),
            &me,
            body.confirm.as_deref(),
            address,
        )
        .await?;
    }
    let store = state.auth.store();
    let changed = if state.auth.mode().await? == Mode::Cloud {
        store.set_member_role(&id, &body.role).await?
    } else {
        store.set_role(&id, &body.role).await?
    };
    if !changed {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "not_found"));
    }
    let list = state.auth.accounts();
    if admin && list.find(&name).is_some() {
        list.allow_admin(&name, nopass)?;
    } else if !admin {
        list.revoke_admin(&name)?;
    }
    state.vaults.nudge();
    Ok(StatusCode::NO_CONTENT)
}

async fn person_account(state: &Server, me: &User, id: &str) -> Result<(String, bool)> {
    let refused = |code| AppError::Api(StatusCode::CONFLICT, code);
    let store = state.auth.store();
    if state.auth.mode().await? == Mode::Cloud {
        if store
            .link()
            .await?
            .is_some_and(|link| link.account_id == id)
        {
            return Err(refused("owner"));
        }
        let member = store
            .members()
            .await?
            .into_iter()
            .find(|m| m.email.eq_ignore_ascii_case(id))
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_found"))?;
        if member.account_id.as_deref() == Some(me.id.as_str()) {
            return Err(refused("yourself"));
        }
        return Ok((member.linux_user, true));
    }
    if id == me.id {
        return Err(refused("yourself"));
    }
    let user = store
        .user(id)
        .await?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_found"))?;
    Ok((user.username, false))
}

async fn remove_person(
    State(state): State<AppState>,
    _: Admin,
    Person(me): Person,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    let (name, _) = person_account(&state, &me, &id).await?;
    let store = state.auth.store();
    if state.auth.mode().await? == Mode::Cloud {
        match state.remote.uninvite(&id).await {
            Ok(()) => {}
            Err(AppError::Api(StatusCode::NOT_FOUND, _)) => {}
            Err(error) => return Err(error),
        }
        store.remove_member(&id).await?;
    } else {
        store.delete_user(&id).await?;
    }
    state.auth.accounts().revoke_admin(&name)?;
    state.vaults.nudge();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ToTrash {
    paths: Vec<String>,
}

async fn trash_files(Drive(files, _): Drive, Json(body): Json<ToTrash>) -> Result<StatusCode> {
    if body.paths.len() > 1000 {
        return Err(files::invalid());
    }
    for path in body.paths {
        files.trash(path).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn trashed_files(Drive(files, _): Drive) -> Result<Json<Vec<files::Trashed>>> {
    Ok(Json(files.trashed().await?))
}

async fn restore_trashed(Drive(files, _): Drive, Path(id): Path<String>) -> Result<Json<Value>> {
    let path = files.restore(id).await?;
    Ok(Json(json!({ "path": path })))
}

async fn delete_trashed(Drive(files, _): Drive, Path(id): Path<String>) -> Result<StatusCode> {
    files.delete_trashed(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn empty_trash(Drive(files, _): Drive) -> Result<StatusCode> {
    files.empty_trash(None).await?;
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

async fn secrets_status(
    State(state): State<AppState>,
    Person(person): Person,
) -> Result<Json<crate::vault::Status>> {
    Ok(Json(state.vaults.status(&person).await?))
}

async fn list_secrets(
    State(state): State<AppState>,
    Person(person): Person,
    Path(vault): Path<crate::vault::Which>,
) -> Result<Json<Vec<crate::vault::Listed>>> {
    Ok(Json(state.vaults.list(vault, &person).await?))
}

async fn read_secret(
    State(state): State<AppState>,
    Person(person): Person,
    Path((vault, id)): Path<(crate::vault::Which, String)>,
) -> Result<Json<crate::vault::Item>> {
    Ok(Json(state.vaults.get(vault, &person, &id).await?))
}

async fn create_secret(
    State(state): State<AppState>,
    Person(person): Person,
    Path(vault): Path<crate::vault::Which>,
    Json(item): Json<crate::vault::Item>,
) -> Result<(StatusCode, Json<Value>)> {
    let id = state.vaults.save(vault, &person, None, item).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

async fn change_secret(
    State(state): State<AppState>,
    Person(person): Person,
    Path((vault, id)): Path<(crate::vault::Which, String)>,
    Json(item): Json<crate::vault::Item>,
) -> Result<StatusCode> {
    state.vaults.save(vault, &person, Some(&id), item).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_secret(
    State(state): State<AppState>,
    Person(person): Person,
    Path((vault, id)): Path<(crate::vault::Which, String)>,
) -> Result<StatusCode> {
    if !state.vaults.delete(vault, &person, &id).await? {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "not_found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn unlock_vault(
    State(state): State<AppState>,
    Person(person): Person,
    Path(vault): Path<crate::vault::Which>,
) -> Result<Json<Value>> {
    let url = state.vaults.recover(vault, &person).await?;
    Ok(Json(json!({ "url": url })))
}
