use std::{collections::BTreeMap, future::Future, net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{
        ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, Query, RawQuery, Request, State,
    },
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header, request::Parts},
    middleware::map_response,
    response::{IntoResponse, Response},
    routing::{any, delete, get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower_http::{set_header::SetResponseHeaderLayer, trace::TraceLayer};

use crate::{
    accounts::{self, Account},
    apps::{App, Apps, Backup, BackupKind, FromStore, Others},
    auth::{self, Auth},
    dav,
    docker::{Container, Docker},
    error::{AppError, Result},
    files::{self, Files, Replace},
    jobs::Job,
    native::{self, Native},
    ratelimit::Limiter,
    remote::{Remote, View},
    store::{AppAccess, DevToken, FilePassword, Link, Mode, Schedule, User},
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
}

type AppState = Arc<Server>;

#[derive(Clone)]
pub struct Owner(pub Link);

pub fn setup_router(server: Arc<Server>) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/setup/check", post(setup_check))
        .route("/setup/local", post(setup_local))
        .route("/setup/cloud", get(setup_view).post(setup_pair))
        .route("/setup/cloud/confirm", post(setup_confirm))
        .route("/setup/cloud/cancel", post(setup_cancel));
    finish(api, server, false)
}

pub fn router(server: Arc<Server>) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/setup", post(setup))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/system", get(system_info))
        .route(
            "/update",
            get(update_view).post(start_update).delete(dismiss_update),
        )
        .route("/update/channel", put(set_update_channel))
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
        .route("/apps/{name}/access", put(set_app_access))
        .route("/apps/{name}/version", put(change_version))
        .route("/apps/{name}/settings", put(change_settings))
        .route(
            "/native",
            get(list_native)
                .post(install_native)
                .layer(DefaultBodyLimit::max(native::MAX_BUNDLE)),
        )
        .route("/native/{id}", delete(uninstall_native))
        .route("/home", get(home).put(set_home))
        .route("/account", get(account).put(set_account))
        .route("/dev/tokens", get(list_dev_tokens).post(create_dev_token))
        .route("/dev/tokens/{id}", delete(delete_dev_token))
        .route("/dev/check", get(dev_check))
        .route(
            "/dev/apps",
            post(dev_install).layer(DefaultBodyLimit::max(native::MAX_BUNDLE)),
        )
        .route("/dev/apps/{id}", delete(dev_uninstall))
        .route("/native/{id}/view", post(native_view))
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
        .route("/files/passwords/{id}", delete(delete_file_password));
    finish(api, server, true)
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

fn owner(link: &Link) -> User {
    User {
        id: link.account_id.clone(),
        username: link.account_email.clone(),
        role: auth::ADMIN.into(),
    }
}

async fn current_user(parts: &mut Parts, state: &AppState) -> Result<User> {
    if let Some(Owner(link)) = parts.extensions.get::<Owner>() {
        return Ok(owner(link));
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

struct Reader;

impl FromRequestParts<AppState> for Reader {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        let key = files::query_values(parts.uri.query().unwrap_or_default(), "key")
            .and_then(|keys| keys.into_iter().next());
        let user = match key {
            Some(key) => state.auth.media_user(&key).await?,
            None => Some(current_user(parts, state).await?),
        };
        match user {
            Some(user) if user.role == auth::ADMIN => Ok(Self),
            Some(_) => Err(AppError::Api(StatusCode::FORBIDDEN, "forbidden")),
            None => Err(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated")),
        }
    }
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
    cloud: Option<Extension<Owner>>,
    token: Result<Token>,
) -> Result<Json<Value>> {
    let (user, media_key) = match (&cloud, token) {
        (Some(Extension(Owner(link))), _) => (Some(owner(link)), None),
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

#[derive(Serialize)]
struct SignedInResponse {
    token: String,
}

#[derive(Deserialize)]
struct Setup {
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
    state.limiter.check(format!("setup:{}", address.ip()), 10)?;
    let token = state
        .auth
        .setup(&body.code, &username, &body.password)
        .await?;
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
    beta: bool,
}

async fn set_update_channel(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Channel>,
) -> Result<StatusCode> {
    state.updater.set_beta(body.beta)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn containers(State(state): State<AppState>, _: SignedIn) -> Result<Json<Vec<Container>>> {
    Ok(Json(state.docker.containers().await?))
}

async fn store(State(state): State<AppState>, _: SignedIn) -> Result<Response> {
    let apps = state.remote.store().await?;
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
    };
    to_completion(async move { state.apps.set_access(access).await }).await?;
    Ok(StatusCode::NO_CONTENT)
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
    compose: String,
    #[serde(default)]
    local: bool,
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

async fn install_app(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Json(mut body): Json<Install>,
) -> Result<StatusCode> {
    let from = from_store(&mut body)?;
    let job = state.apps.begin(&body.name, "install")?;
    let work = async move {
        state
            .apps
            .install(job, &body.name, &body.compose, body.local, from)
            .await
    };
    respond(&headers, StatusCode::CREATED, work).await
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

async fn list_found(State(state): State<AppState>, _: SignedIn) -> Result<Json<Others>> {
    Ok(Json(state.apps.others().await?))
}

#[derive(Deserialize)]
struct Import {
    name: String,
}

async fn import_found(
    State(state): State<AppState>,
    _: Admin,
    headers: HeaderMap,
    Path(project): Path<String>,
    Json(body): Json<Import>,
) -> Result<StatusCode> {
    let job = state.apps.begin(&body.name, "install")?;
    let work = async move { state.apps.import(job, &project, &body.name).await };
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
            .view(&id, person, body.route, body.state, body.event)
            .await
    };
    to_completion(work).await.map(Json)
}

#[derive(Deserialize)]
struct NativeWidget {
    size: String,
}

async fn native_widget(
    State(state): State<AppState>,
    Person(person): Person,
    Path((id, name)): Path<(String, String)>,
    Json(body): Json<NativeWidget>,
) -> Result<Json<Value>> {
    let work = async move { state.native.widget(&id, person, &name, &body.size).await };
    to_completion(work).await.map(Json)
}

async fn native_widget_event(
    State(state): State<AppState>,
    Person(person): Person,
    Path((id, name)): Path<(String, String)>,
    Json(event): Json<native::Event>,
) -> Result<Json<Value>> {
    let work = async move { state.native.widget_event(&id, person, &name, event).await };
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

async fn list_files(
    State(state): State<AppState>,
    _: Admin,
    Query(at): Query<At>,
) -> Result<Json<Value>> {
    let entries = state.files.list(at.path.clone()).await?;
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
    State(state): State<AppState>,
    _: Reader,
    method: axum::http::Method,
    headers: HeaderMap,
    Query(query): Query<Download>,
) -> Result<Response> {
    let head = method == axum::http::Method::HEAD;
    state
        .files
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
    State(state): State<AppState>,
    _: Admin,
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
    let created = state
        .files
        .upload(query.path, body, replace, length)
        .await?;
    Ok(if created {
        StatusCode::CREATED
    } else {
        StatusCode::NO_CONTENT
    })
}

async fn archive_files(
    State(state): State<AppState>,
    _: Reader,
    RawQuery(query): RawQuery,
) -> Result<Response> {
    let paths =
        files::query_values(query.as_deref().unwrap_or(""), "path").ok_or_else(files::invalid)?;
    if paths.len() > 1000 {
        return Err(files::invalid());
    }
    let (name, body) = state.files.archive(paths).await?;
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

async fn create_folder(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<NewFolder>,
) -> Result<StatusCode> {
    state.files.create_folder(body.path).await?;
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

async fn move_files(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Transfer>,
) -> Result<StatusCode> {
    let replace = replacing(body.replace);
    state.files.move_to(body.from, body.to, replace).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn copy_files(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<Transfer>,
) -> Result<StatusCode> {
    let replace = replacing(body.replace);
    state.files.copy_to(body.from, body.to, replace).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    path: String,
    q: String,
}

async fn search_files(
    State(state): State<AppState>,
    _: Admin,
    Query(query): Query<Search>,
) -> Result<Json<Vec<files::Found>>> {
    Ok(Json(state.files.search(query.path, query.q).await?))
}

async fn files_usage(
    State(state): State<AppState>,
    _: Admin,
    Query(at): Query<At>,
) -> Result<Json<Value>> {
    Ok(Json(json!(state.files.usage(at.path).await?)))
}

async fn linux_account(state: &AppState, user: &User) -> Result<Option<Account>> {
    let accounts = state.auth.accounts();
    if let Some(name) = state.auth.linux_user().await? {
        return Ok(accounts.find(&name));
    }
    if state.auth.mode().await? == Mode::Cloud {
        return Ok(None);
    }
    Ok(accounts.find(&user.username))
}

async fn file_places(
    State(state): State<AppState>,
    _: Admin,
    Person(user): Person,
) -> Result<Json<files::Places>> {
    let home = linux_account(&state, &user)
        .await?
        .map(|account| account.home);
    Ok(Json(state.files.places(home).await?))
}

#[derive(Serialize)]
struct AccountView {
    user: Option<String>,
    accounts: Vec<Account>,
    suggested: String,
    has_password: bool,
}

async fn account(State(state): State<AppState>, Person(user): Person) -> Result<Json<AccountView>> {
    Ok(Json(AccountView {
        user: linux_account(&state, &user)
            .await?
            .map(|account| account.name),
        accounts: state.auth.accounts().list(),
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
    _: Admin,
    Person(user): Person,
    Json(body): Json<ChooseAccount>,
) -> Result<StatusCode> {
    if linux_account(&state, &user).await?.is_some() {
        return Err(AppError::Api(StatusCode::CONFLICT, "account_chosen"));
    }
    let cloud = state.auth.mode().await? == Mode::Cloud;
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
        list.allow_admin(&name)?;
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
        }
        if !state.auth.has_password(&user).await? {
            state.auth.set_password(&user, &password).await?;
        }
    }
    state.auth.set_linux_user(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ToTrash {
    paths: Vec<String>,
}

async fn trash_files(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<ToTrash>,
) -> Result<StatusCode> {
    if body.paths.len() > 1000 {
        return Err(files::invalid());
    }
    for path in body.paths {
        state.files.trash(path).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn trashed_files(
    State(state): State<AppState>,
    _: Admin,
) -> Result<Json<Vec<files::Trashed>>> {
    Ok(Json(state.files.trashed().await?))
}

async fn restore_trashed(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let path = state.files.restore(id).await?;
    Ok(Json(json!({ "path": path })))
}

async fn delete_trashed(
    State(state): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.files.delete_trashed(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn empty_trash(State(state): State<AppState>, _: Admin) -> Result<StatusCode> {
    state.files.empty_trash(None).await?;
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
