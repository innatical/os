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
    routing::{delete, get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower_http::{set_header::SetResponseHeaderLayer, trace::TraceLayer};

use crate::{
    accounts::{self, Account},
    auth::{self, Auth},
    cloud::Cloud,
    error::{AppError, Result},
    files::{self, Files, Replace},
    native::{self, Native},
    people,
    ratelimit::Limiter,
    seats::Seat,
    store::{DevToken, Mode, User},
    system,
    update::{self, Updater},
    web,
};
#[cfg(feature = "server")]
use crate::{
    apps::{App, Apps, Backup, BackupKind, FromStore, Opens, Others},
    dav,
    docker::{Container, Docker},
    jobs::Job,
    remote::{Remote, View},
    store::{AppAccess, FilePassword, Schedule, Screen},
    template,
};

#[cfg(feature = "server")]
mod backups;
#[cfg(feature = "server")]
mod packages;
#[cfg(feature = "server")]
mod server;

#[cfg(feature = "server")]
pub use server::{relayed, relayed_json};

const CSP: &str = "default-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; \
                   frame-ancestors 'none'; object-src 'none'";

pub struct Server {
    pub auth: Auth,
    #[cfg(feature = "server")]
    pub apps: Arc<Apps>,
    #[cfg(feature = "server")]
    pub docker: Arc<Docker>,
    pub limiter: Limiter,
    pub cloud: Arc<Cloud>,
    #[cfg(feature = "server")]
    pub remote: Arc<Remote>,
    pub native: Arc<Native>,
    pub files: Files,
    pub updater: Updater,
    pub data_dir: PathBuf,
    #[cfg(feature = "server")]
    pub embeds: Arc<crate::embeds::Embeds>,
    #[cfg(feature = "server")]
    pub cluster: Arc<crate::cluster::Cluster>,
    #[cfg(feature = "server")]
    pub sync: Arc<crate::sync::Syncer>,
    #[cfg(feature = "server")]
    pub deployer: crate::deploy::run::Deployer,
    #[cfg(feature = "server")]
    pub packages: Arc<crate::packages::Packages>,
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
        .route("/setup/check", post(setup_check));
    #[cfg(feature = "server")]
    let api = server::setup_routes(api);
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
        .route(
            "/native",
            get(list_native)
                .post(install_native)
                .layer(DefaultBodyLimit::max(native::MAX_BUNDLE)),
        )
        .route("/native/{id}", delete(uninstall_native))
        .route("/home", get(home).put(set_home))
        .route("/windows", get(windows).put(set_windows))
        .route("/look", get(look).put(set_look))
        .route("/account", get(account).put(set_account))
        .route("/cloud/account", get(cloud_account).delete(cloud_sign_out))
        .route(
            "/cloud/sign-in",
            post(cloud_sign_in).delete(cloud_cancel_sign_in),
        )
        .route("/people", get(people).post(add_person))
        .route("/people/{id}", put(change_person).delete(remove_person))
        .route("/dev/tokens", get(list_dev_tokens).post(create_dev_token))
        .route("/dev/tokens/{id}", delete(delete_dev_token))
        .route("/dev/check", get(dev_check))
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
        .route("/secrets", get(secrets_status))
        .route("/secrets/{vault}", get(list_secrets).post(create_secret))
        .route("/secrets/{vault}/unlock", post(unlock_vault))
        .route(
            "/secrets/{vault}/{id}",
            get(read_secret).put(change_secret).delete(delete_secret),
        );
    #[cfg(feature = "server")]
    let api = backups::routes(packages::routes(server::routes(api)));
    #[cfg(not(feature = "server"))]
    let api = api.route("/edition", get(edition).put(set_edition));
    finish(api, server.clone(), true).layer(from_fn_with_state(server, seat_guard))
}

fn finish(api: Router<AppState>, server: Arc<Server>, files: bool) -> Router {
    let api = api
        .fallback(async || AppError::Api(StatusCode::NOT_FOUND, "not_found"))
        .layer(map_response(no_store));
    let header = |name: HeaderName, value: &'static str| {
        SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
    };
    let router = Router::new().nest("/api", api);
    #[cfg(not(feature = "server"))]
    let _ = files;
    #[cfg(feature = "server")]
    let router = if files { server::dav(router) } else { router };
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
    #[cfg(feature = "server")]
    let (cloud_url, edition, cluster) = (
        cloud.as_ref().and_then(|_| state.remote.cloud_url()),
        state.cluster.edition(),
        state.cluster.summary().await,
    );
    #[cfg(not(feature = "server"))]
    let (cloud_url, edition, cluster) = (
        None::<String>,
        crate::edition::load(&state.data_dir),
        None::<Value>,
    );
    Ok(Json(json!({
        "mode": state.auth.mode().await?,
        "setup_required": state.auth.setup_required().await?,
        "cloud": cloud.is_some(),
        "cloud_url": cloud_url,
        "user": user,
        "media_key": media_key,
        "edition": edition,
        "cluster": cluster,
        "server": cfg!(feature = "server"),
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
        #[cfg(feature = "server")]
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
    let found = state.cloud.linux_search(&search.q).await?;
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
    let found = state.cloud.linux_app(&id).await?;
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
    #[cfg(not(feature = "server"))]
    let apps = BTreeMap::<String, String>::new();
    #[cfg(feature = "server")]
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
    #[cfg(feature = "server")]
    email: Option<String>,
    #[cfg(feature = "server")]
    account: Option<String>,
}

fn invalid(code: &'static str) -> AppError {
    AppError::Api(StatusCode::BAD_REQUEST, code)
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
    #[cfg(feature = "server")]
    return server::invite_person(&state, body).await;
    #[cfg(not(feature = "server"))]
    Err(AppError::Api(StatusCode::CONFLICT, "not_linked"))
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
        #[cfg(feature = "server")]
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

async fn to_completion<T: Send + 'static>(
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    tokio::spawn(work).await.map_err(AppError::internal)?
}

#[cfg(not(feature = "server"))]
async fn edition(State(state): State<AppState>, _: Admin) -> Json<Value> {
    Json(json!({ "edition": crate::edition::load(&state.data_dir) }))
}

#[cfg(not(feature = "server"))]
#[derive(Deserialize)]
struct ChooseEdition {
    edition: crate::edition::Edition,
}

#[cfg(not(feature = "server"))]
async fn set_edition(
    State(state): State<AppState>,
    _: Admin,
    Json(body): Json<ChooseEdition>,
) -> Result<StatusCode> {
    crate::edition::save(&state.data_dir, body.edition)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cloud_account(
    State(state): State<AppState>,
    Person(user): Person,
) -> Result<Json<crate::cloud::AccountView>> {
    state.cloud.account(&user.id).await.map(Json)
}

async fn cloud_sign_in(
    State(state): State<AppState>,
    Person(user): Person,
) -> Result<Json<crate::cloud::AccountView>> {
    state.limiter.check(format!("cloud-sign-in:{}", user.id), 10)?;
    state.cloud.start_sign_in(&user.id).await.map(Json)
}

async fn cloud_cancel_sign_in(State(state): State<AppState>, Person(user): Person) -> StatusCode {
    state.cloud.cancel_sign_in(&user.id);
    StatusCode::NO_CONTENT
}

async fn cloud_sign_out(State(state): State<AppState>, Person(user): Person) -> Result<StatusCode> {
    #[cfg(not(feature = "server"))]
    state.vaults.forget_account(&user.id).await?;
    state.cloud.sign_out(&user.id).await?;
    Ok(StatusCode::NO_CONTENT)
}
