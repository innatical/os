use std::{collections::BTreeMap, future::Future, net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header, request::Parts},
    middleware::map_response,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower_http::{set_header::SetResponseHeaderLayer, trace::TraceLayer};

use crate::{
    apps::{App, Apps, Backup, BackupKind, FromStore},
    auth::{self, Auth},
    docker::{Container, Docker},
    error::{AppError, Result},
    jobs::Job,
    native::{self, Native},
    ratelimit::Limiter,
    remote::{Remote, View},
    store::{AppAccess, DevToken, Link, Mode, Schedule, User},
    system, template, web,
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
    finish(api, server)
}

pub fn router(server: Arc<Server>) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/setup", post(setup))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/system", get(system_info))
        .route("/containers", get(containers))
        .route("/store", get(store))
        .route("/remote", get(remote).delete(unlink))
        .route("/remote/pair", post(pair))
        .route("/remote/confirm", post(confirm_pairing))
        .route("/remote/access", put(set_remote_access))
        .route("/remote/local", put(set_local))
        .route("/remote/cancel", post(cancel_pairing))
        .route("/apps", get(list_apps).post(install_app))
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
        .route("/apps/{name}/{action}", post(app_action));
    finish(api, server)
}

fn finish(api: Router<AppState>, server: Arc<Server>) -> Router {
    let api = api
        .fallback(async || AppError::Api(StatusCode::NOT_FOUND, "not_found"))
        .layer(map_response(no_store));
    let header = |name: HeaderName, value: &'static str| {
        SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
    };
    Router::new()
        .nest("/api", api)
        .fallback_service(get(web::serve))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(header(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(header(header::X_FRAME_OPTIONS, "DENY"))
        .layer(header(header::REFERRER_POLICY, "no-referrer"))
        .layer(header(header::CONTENT_SECURITY_POLICY, CSP))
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
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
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
    let user = match (&cloud, token) {
        (Some(Extension(Owner(link))), _) => Some(owner(link)),
        (None, Ok(Token(token))) => state.auth.user(&token).await?,
        (None, Err(_)) => None,
    };
    Ok(Json(json!({
        "mode": state.auth.mode().await?,
        "setup_required": state.auth.setup_required().await?,
        "cloud": cloud.is_some(),
        "cloud_url": cloud.and_then(|_| state.remote.cloud_url()),
        "user": user,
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

async fn setup(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Json(body): Json<Setup>,
) -> Result<Json<SignedInResponse>> {
    let username = body.username.trim();
    if username.is_empty() || username.chars().count() > 64 {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
    }
    if !(12..=256).contains(&body.password.chars().count()) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_password"));
    }
    if state.auth.mode().await? != Mode::Local {
        return Err(AppError::Api(StatusCode::CONFLICT, "already_set_up"));
    }
    state.limiter.check(format!("setup:{}", address.ip()), 10)?;
    let token = state
        .auth
        .setup(&body.code, username, body.password)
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
    let username = body.username.trim();
    if username.chars().count() > 64 || body.password.chars().count() > 256 {
        return Err(AppError::Api(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
        ));
    }
    state.limiter.check(format!("login:{}", address.ip()), 20)?;
    let token = state.auth.login(username, body.password).await?;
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
