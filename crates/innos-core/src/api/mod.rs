use std::{collections::BTreeMap, future::Future, net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{
        ConnectInfo, DefaultBodyLimit, FromRef, FromRequestParts, Path, Query, RawQuery, Request, State,
    },
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header, request::Parts},
    middleware::{Next, from_fn_with_state, map_response},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use innos_look::Shape;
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
    roles::{Caller, Needs, Permission, Reach, needs},
    seats::Seat,
    store::{Mode, SignedInDevice, User},
    system,
    update::{self, Updater},
};
pub use crate::vault::Boxed;

const CSP: &str = "default-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; \
                   frame-ancestors 'none'; object-src 'none'";

pub struct Server {
    pub role: Arc<dyn Role>,
    pub auth: Auth,
    pub limiter: Limiter,
    pub cloud: Arc<Cloud>,
    pub native: Arc<Native>,
    pub files: Files,
    pub updater: Updater,
    pub data_dir: PathBuf,
    pub vaults: Arc<crate::vault::Vaults>,
    pub linux: crate::linux::Linux,
    pub seats: Arc<crate::seats::Seats>,
    pub search: crate::search::Search,
}

pub type AppState = Arc<Server>;

pub struct Standing {
    pub cloud_url: Option<String>,
    pub edition: crate::edition::Edition,
    pub cluster: Option<Value>,
}

/// A request that was answered, for the audit log.
#[derive(Clone, Debug)]
pub struct Asked {
    pub who: Option<User>,
    /// The name someone tried to sign in with.
    pub tried: Option<String>,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub from: Option<String>,
}

/// Filled in while a request is handled, so the audit log knows who sent it.
#[derive(Clone, Default)]
pub struct Seen(Arc<std::sync::Mutex<(Option<User>, Option<String>)>>);

impl Seen {
    pub fn person(&self, user: &User) {
        self.0.lock().unwrap().0 = Some(user.clone());
    }

    pub fn tried(&self, name: &str) {
        self.0.lock().unwrap().1 = Some(name.to_owned());
    }
}

pub trait Role: Send + Sync {
    fn server(&self) -> bool;

    fn standing<'a>(&'a self, server: &'a Server, cloud: bool) -> Boxed<'a, Standing>;

    fn containers(&self) -> Boxed<'_, BTreeMap<String, String>> {
        Box::pin(async { BTreeMap::new() })
    }

    fn linked(&self) -> Option<&dyn Linked> {
        None
    }

    /// Whether this machine can have people who only get what their roles allow.
    fn takes_roles(&self) -> Boxed<'_, Result<()>> {
        Box::pin(async { Err(invalid("invalid_role")) })
    }

    fn reach<'a>(&'a self, _: &'a Server, user: &'a User) -> Boxed<'a, Result<Reach>> {
        Box::pin(async {
            Ok(match user.role == auth::ADMIN {
                true => Reach::full(),
                false => Reach::default(),
            })
        })
    }

    /// Who a token that isn't a person's session stands for.
    fn token_caller<'a>(&'a self, _: &'a Server, _token: &'a str) -> Boxed<'a, Result<Option<Caller>>> {
        Box::pin(async { Ok(None) })
    }

    fn person_removed<'a>(&'a self, _: &'a Server, _name: &'a str) -> Boxed<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn audit(&self, _: Asked) -> Boxed<'_, ()> {
        Box::pin(async {})
    }

    /// The password that unlocked the disk at startup, until someone signs in with it.
    fn disk_password(&self) -> Option<String> {
        None
    }

    fn forget_disk_password(&self) {}

    /// Lets a person's password unlock the disk, or stops it when there's no password.
    fn set_disk_password<'a>(&'a self, _user: &'a str, _password: Option<&'a str>) -> Boxed<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn keyboard_changed(&self) -> Boxed<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

/// A machine linked as a whole to one innatical account, whose people are its owner and the members they invite.
pub trait Linked: Send + Sync {
    fn linux_name<'a>(&'a self, user: &'a User) -> Boxed<'a, Result<Option<String>>>;
    fn person_for_linux<'a>(&'a self, name: &'a str) -> Boxed<'a, Result<Option<User>>>;
    fn is_owner<'a>(&'a self, user: &'a User) -> Boxed<'a, Result<bool>>;
    fn set_owner_account<'a>(&'a self, name: &'a str) -> Boxed<'a, Result<()>>;
    fn people<'a>(&'a self, me: &'a User) -> Boxed<'a, Result<Vec<PersonView>>>;
    fn invite<'a>(&'a self, server: &'a Server, person: NewPerson) -> Boxed<'a, Result<StatusCode>>;
    fn person_account<'a>(&'a self, me: &'a User, id: &'a str) -> Boxed<'a, Result<String>>;
    fn set_role<'a>(&'a self, id: &'a str, role: &'a str) -> Boxed<'a, Result<bool>>;
    fn remove<'a>(&'a self, id: &'a str) -> Boxed<'a, Result<()>>;
}

impl Server {
    pub async fn linked(&self) -> Result<Option<&dyn Linked>> {
        Ok(match self.auth.mode().await? {
            Mode::Cloud => self.role.linked(),
            Mode::Local | Mode::Setup => None,
        })
    }

    pub async fn linux_name(&self, user: &User) -> Result<Option<String>> {
        match self.auth.mode().await? {
            Mode::Local => Ok(Some(user.username.clone())),
            Mode::Setup => Ok(None),
            Mode::Cloud => match self.role.linked() {
                Some(linked) => linked.linux_name(user).await,
                None => Ok(None),
            },
        }
    }

    pub async fn person_for_linux(&self, name: &str) -> Result<Option<User>> {
        match self.auth.mode().await? {
            Mode::Local => self.auth.store().user_named(name).await,
            Mode::Setup => Ok(None),
            Mode::Cloud => match self.role.linked() {
                Some(linked) => linked.person_for_linux(name).await,
                None => Ok(None),
            },
        }
    }
}

#[derive(Default)]
pub struct Extra {
    pub api: Router,
    pub root: Router,
}

#[derive(Clone)]
pub struct CloudUser(pub User, pub Option<i64>);

#[derive(Clone)]
pub struct Forwarded(pub User);

pub fn status_router(server: Arc<Server>, extra: Router, root: Router) -> Router {
    let api = Router::new().route("/status", get(status));
    finish(api, server, extra, root)
}

pub fn router(server: Arc<Server>, extra: Extra) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/changes", get(changes))
        .route("/setup", post(setup))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/system", get(system_info))
        .route("/machine", get(machine_view).put(machine_change))
        .route("/stats", get(stats))
        .route("/stats/processes", get(stats_processes))
        .route("/stats/spikes", get(stats_spikes))
        .route(
            "/update",
            get(update_view).post(start_update).delete(dismiss_update),
        )
        .route("/update/channel", put(set_update_channel))
        .route("/desktop/session", post(start_desktop).delete(end_desktop))
        .route("/desktop/token", post(desktop_token))
        .route("/desktop/live", post(live_desktop))
        .route("/desktop/unlock", post(unlock_desktop))
        .route("/desktop/people", get(desktop_people))
        .route("/desktop/disk-password", get(disk_password).post(disk_sign_in))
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
        .route("/linux/services", get(app_services))
        .route(
            "/linux/{id}/service",
            post(allow_app_service).delete(turn_off_app_service),
        )
        .route("/store/desktop", get(desktop_store))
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
        .route("/wallpaper", get(wallpaper))
        .route("/wallpapers", get(wallpapers))
        .route("/account", get(account).put(set_account))
        .route("/account/password", put(change_password))
        .route("/account/sessions", get(sessions).delete(end_other_sessions))
        .route("/account/sessions/{id}", delete(end_session))
        .route("/cloud/account", get(cloud_account).delete(cloud_sign_out))
        .route(
            "/cloud/sign-in",
            post(cloud_sign_in).delete(cloud_cancel_sign_in),
        )
        .route("/people", get(people).post(add_person))
        .route("/people/{id}", put(change_person).delete(remove_person))
        .route("/native/{id}/view", post(native_view))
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
        .route("/files/picture", get(file_picture))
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
        .route("/vaults", post(create_vault))
        .route("/vaults/people", get(vault_people))
        .route("/vaults/{name}", put(change_vault).delete(delete_vault))
        .route("/keyring", get(keyring).post(create_keyring).delete(reset_keyring))
        .route("/keyring/password", put(set_keyring_password).delete(drop_keyring_password))
        .route("/keyring/cloud", get(keyring_cloud_key).put(put_keyring_cloud))
        .route("/keyring/unlock", post(start_keyring_unlock))
        .route("/keyring/session", post(adopt_keyring_session))
        .route("/keyring/open", post(open_keyring))
        .route("/keyring/previous", post(previous_keyring_password))
        .route("/keyring/unlock/{id}", get(keyring_unlock_status))
        .route("/locked", get(locked_vaults))
        .route("/locked/{id}/keys", post(add_locked_keys))
        .route("/locked/{id}/rotate", post(rotate_locked))
        .route("/locked/{id}/items", get(locked_items))
        .route("/locked/{id}/items/{item}", put(put_locked_item).delete(delete_locked_item))
        .route("/secrets/{vault}", get(list_secrets).post(create_secret))
        .route("/secrets/{vault}/unlock", post(unlock_vault))
        .route(
            "/secrets/{vault}/{id}",
            get(read_secret).put(change_secret).delete(delete_secret),
        )
        .merge(crate::search::routes());
    finish(api, server.clone(), extra.api, extra.root)
        .layer(from_fn_with_state(server, seat_guard))
}

fn finish(api: Router<AppState>, server: Arc<Server>, extra: Router, root: Router) -> Router {
    let api = api
        .with_state(server.clone())
        .merge(extra)
        .fallback(async || AppError::Api(StatusCode::NOT_FOUND, "not_found"))
        .layer(map_response(no_store))
        .layer(axum::middleware::from_fn(record_changes))
        .layer(from_fn_with_state(server, audited));
    let header = |name: HeaderName, value: &'static str| {
        SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
    };
    Router::new()
        .nest("/api", api)
        .merge(root)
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
}

async fn record_changes(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    let writes = !matches!(method, axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS);
    if writes && response.status().is_success() {
        crate::changes::hub().record(&path);
    }
    response
}

async fn audited(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    if request.extensions().get::<Forwarded>().is_some() {
        return next.run(request).await;
    }
    let seen = Seen::default();
    request.extensions_mut().insert(seen.clone());
    let method = request.method().to_string();
    let path = request.uri().path().to_owned();
    let from = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| address.ip().to_canonical().to_string());
    let response = next.run(request).await;
    let (who, tried) = seen.0.lock().unwrap().clone();
    let status = response.status().as_u16();
    state.role.audit(Asked { who, tried, method, path, status, from }).await;
    response
}

#[derive(Deserialize)]
struct Since {
    epoch: Option<String>,
    after: Option<u64>,
}

async fn changes(
    _: Anyone,
    Query(since): Query<Since>,
) -> Json<crate::changes::Batch> {
    let wait = std::time::Duration::from_secs(25);
    Json(crate::changes::hub().since(since.epoch.as_deref(), since.after, wait).await)
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

pub struct Token(pub String);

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

/// The device a request came from, by a name its owner would recognize.
pub struct Device(pub Option<String>);

impl<S: Sync> FromRequestParts<S> for Device {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> std::result::Result<Self, Self::Rejection> {
        let agent = parts.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok());
        Ok(Self(agent.and_then(crate::devices::name)))
    }
}

pub struct SignedIn;

pub struct Admin;

/// Refuses limited people, so a route is closed to them until it asks for `Anyone` or a permission.
pub async fn current_user(parts: &mut Parts, state: &AppState) -> Result<User> {
    let user = any_user(parts, state).await?;
    if user.role == auth::LIMITED {
        return Err(forbidden());
    }
    Ok(user)
}

pub async fn any_user(parts: &mut Parts, state: &AppState) -> Result<User> {
    let user = sender(parts, state).await?;
    if auth::is_token(&user) {
        return Err(forbidden());
    }
    Ok(user)
}

async fn sender(parts: &mut Parts, state: &AppState) -> Result<User> {
    let user = if let Some(CloudUser(user, _)) = parts.extensions.get::<CloudUser>() {
        user.clone()
    } else if let Some(Forwarded(user)) = parts.extensions.get::<Forwarded>() {
        user.clone()
    } else {
        let Token(token) = Token::from_request_parts(parts, state).await?;
        let user = state.auth.user(&token).await?;
        user.ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))?
    };
    if let Some(seen) = parts.extensions.get::<Seen>() {
        seen.person(&user);
    }
    Ok(user)
}

/// The person or token that sent a request.
pub async fn caller(parts: &mut Parts, state: &AppState) -> Result<Caller> {
    if let Some(found) = parts.extensions.get::<Caller>() {
        if let Some(seen) = parts.extensions.get::<Seen>() {
            seen.person(&found.user);
        }
        return Ok(found.clone());
    }
    let found = match sender(parts, state).await {
        Ok(user) => Caller {
            reach: state.role.reach(state, &user).await?,
            by: user.username.clone(),
            user,
        },
        Err(error @ AppError::Api(StatusCode::UNAUTHORIZED, _)) => {
            let Token(token) = Token::from_request_parts(parts, state).await?;
            let found = state.role.token_caller(state, &token).await?.ok_or(error)?;
            if let Some(seen) = parts.extensions.get::<Seen>() {
                seen.person(&found.user);
            }
            found
        }
        Err(error) => return Err(error),
    };
    parts.extensions.insert(found.clone());
    Ok(found)
}

impl<S: Send + Sync> FromRequestParts<S> for SignedIn
where
    AppState: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let state = &AppState::from_ref(state);
        current_user(parts, state).await.map(|_| Self)
    }
}

/// Someone signed in, limited people included.
pub struct Anyone(pub User);

impl<S: Send + Sync> FromRequestParts<S> for Anyone
where
    AppState: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        any_user(parts, &AppState::from_ref(state)).await.map(Self)
    }
}

pub fn refused(caller: &Caller, permission: Permission) -> AppError {
    let elsewhere = auth::is_token(&caller.user) && caller.reach.may_somewhere(permission);
    AppError::Api(
        StatusCode::FORBIDDEN,
        if elsewhere { "project_token" } else { "forbidden" },
    )
}

impl<S: Send + Sync> FromRequestParts<S> for Caller
where
    AppState: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        caller(parts, &AppState::from_ref(state)).await
    }
}

/// Someone with the permission for the whole cluster.
pub struct May<N>(pub Caller, pub std::marker::PhantomData<N>);

impl<S: Send + Sync, N: Needs> FromRequestParts<S> for May<N>
where
    AppState: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let caller = caller(parts, &AppState::from_ref(state)).await?;
        if !caller.may(N::PERMISSION) {
            return Err(refused(&caller, N::PERMISSION));
        }
        Ok(Self(caller, std::marker::PhantomData))
    }
}

pub struct Reader(pub Files);

impl<S: Send + Sync> FromRequestParts<S> for Reader
where
    AppState: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let state = &AppState::from_ref(state);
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

pub struct Drive(pub Files, pub User);

impl<S: Send + Sync> FromRequestParts<S> for Drive
where
    AppState: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let state = &AppState::from_ref(state);
        let user = current_user(parts, state).await?;
        Ok(Self(drive(state, &user, system_files(parts)).await?, user))
    }
}

pub fn system_files(parts: &Parts) -> bool {
    files::query_values(parts.uri.query().unwrap_or_default(), "system")
        .is_some_and(|values| values.iter().any(|value| value == "1"))
}

pub async fn drive(state: &Server, user: &User, system: bool) -> Result<Files> {
    if user.role == auth::LIMITED {
        return Err(forbidden());
    }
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

pub struct Person(pub User);

impl<S: Send + Sync> FromRequestParts<S> for Person
where
    AppState: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let state = &AppState::from_ref(state);
        current_user(parts, state).await.map(Self)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Admin
where
    AppState: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let state = &AppState::from_ref(state);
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
    let reach = match &user {
        Some(user) => Some(state.role.reach(&state, user).await?),
        None => None,
    };
    let Standing {
        cloud_url,
        edition,
        cluster,
    } = state.role.standing(&state, cloud.is_some()).await;
    Ok(Json(json!({
        "mode": state.auth.mode().await?,
        "setup_required": state.auth.setup_required().await?,
        "cloud": cloud.is_some(),
        "cloud_url": cloud_url,
        "user": user,
        "reach": reach,
        "media_key": media_key,
        "edition": edition,
        "cluster": cluster,
        "server": state.role.server(),
    })))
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
    #[serde(default)]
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
    Device(device): Device,
    Json(mut body): Json<Setup>,
) -> Result<Json<SignedInResponse>> {
    let greeter = matches!(seat, Some(Extension(Seat::Greeter)));
    if greeter && body.password.is_empty() {
        body.password = state.role.disk_password().unwrap_or_default();
    }
    let username = body.username.trim().to_ascii_lowercase();
    if !accounts::valid_name(&username) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
    }
    check_new_password(&body.password)?;
    if state.auth.mode().await? != Mode::Local {
        return Err(AppError::Api(StatusCode::CONFLICT, "already_set_up"));
    }
    let token = if greeter {
        state
            .auth
            .setup_at_screen(&username, &body.password)
            .await?
    } else {
        state.limiter.check(format!("setup:{}", address.ip()), 10)?;
        state
            .auth
            .setup(&body.code, &username, &body.password, device.as_deref())
            .await?
    };
    state.role.forget_disk_password();
    if let Err(error) = state
        .role
        .set_disk_password(&username, Some(&body.password))
        .await
    {
        tracing::warn!(%error, "the disk still unlocks with the password from the install");
    }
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
    seen: Option<Extension<Seen>>,
    Device(device): Device,
    Json(body): Json<Login>,
) -> Result<Json<SignedInResponse>> {
    let username = body.username.trim().to_ascii_lowercase();
    if let Some(Extension(seen)) = seen {
        seen.tried(&username.chars().take(64).collect::<String>());
    }
    if username.chars().count() > 64 || body.password.chars().count() > 256 {
        return Err(AppError::Api(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
        ));
    }
    state.limiter.check(format!("login:{}", address.ip()), 20)?;
    sign_in(&state, &username, body.password, device.as_deref()).await
}

async fn sign_in(state: &Server, username: &str, password: String, device: Option<&str>) -> Result<Json<SignedInResponse>> {
    let token = state.auth.login(username, password.clone(), device).await?;
    if state.vaults.seals_people()
        && let Some(user) = state.auth.user(&token).await?
    {
        let vaults = state.vaults.clone();
        tokio::spawn(async move {
            if let Err(error) = vaults.sign_in_keyring(&user, &password).await {
                tracing::warn!(%error, "couldn't open the keyring at sign-in");
            }
        });
    }
    Ok(Json(SignedInResponse { token }))
}

async fn logout(State(state): State<AppState>, Token(token): Token) -> Result<StatusCode> {
    if let Ok(Some(user)) = state.auth.user(&token).await {
        state.vaults.close_apps_vault(&user.id).await?;
    }
    state.auth.logout(&token).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn system_info(State(state): State<AppState>, _: Anyone) -> Result<Json<system::Info>> {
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
    _: May<needs::Servers>,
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
    _: May<needs::Servers>,
    Json(body): Json<StartUpdate>,
) -> Result<StatusCode> {
    state.updater.start(&body.version).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn dismiss_update(
    State(state): State<AppState>,
    _: May<needs::Servers>,
) -> Result<StatusCode> {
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
    let keyboard = change.keyboard.is_some();
    tokio::task::spawn_blocking(move || crate::machine::apply(&change, &data_dir, &user.username))
        .await
        .map_err(AppError::internal)?
        .map_err(AppError::internal)?;
    if keyboard && let Err(error) = state.role.keyboard_changed().await {
        tracing::warn!(%error, "the disk password is still typed on the old keyboard layout");
    }
    Ok(StatusCode::NO_CONTENT)
}

pub fn at_desk_or_admin(seat: &Option<Extension<Seat>>, user: &User) -> Result<()> {
    if user.role == auth::ADMIN || matches!(seat, Some(Extension(Seat::User(_)))) {
        Ok(())
    } else {
        Err(forbidden())
    }
}

async fn set_update_channel(
    State(state): State<AppState>,
    _: May<needs::Servers>,
    Json(body): Json<Channel>,
) -> Result<StatusCode> {
    let channel = match (body.channel, body.beta) {
        (Some(channel), _) => channel,
        (None, Some(true)) => update::Channel::Beta,
        (None, Some(false)) => update::Channel::Ga,
        (None, None) => return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_body")),
    };
    if channel == update::Channel::Dev && !update::dev_build() {
        return Err(AppError::Api(StatusCode::CONFLICT, "not_a_dev_build"));
    }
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
        .linux_name(&user)
        .await?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "account_not_found"))
}

pub fn forbidden() -> AppError {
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

#[derive(Serialize)]
struct DiskPassword {
    waiting: bool,
}

async fn disk_password(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
) -> Result<Json<DiskPassword>> {
    if !matches!(seat, Some(Extension(Seat::Greeter))) {
        return Err(forbidden());
    }
    Ok(Json(DiskPassword {
        waiting: state.role.disk_password().is_some(),
    }))
}

/// Signs in whoever unlocked the disk, once. If two people share that password, neither is picked.
async fn disk_sign_in(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
) -> Result<Json<SignedInResponse>> {
    if !matches!(seat, Some(Extension(Seat::Greeter))) {
        return Err(forbidden());
    }
    let nobody = || AppError::Api(StatusCode::NOT_FOUND, "not_found");
    let password = state.role.disk_password().ok_or_else(nobody)?;
    state.role.forget_disk_password();
    if state.auth.mode().await? != Mode::Local {
        return Err(nobody());
    }
    let mut matching = Vec::new();
    for local in state.auth.store().locals().await? {
        if let Some(user) = state.auth.store().user(&local.id).await?
            && state.auth.accounts().find(&user.username).is_some()
            && state.auth.has_password(&user).await?
            && state.auth.confirm(&user, &password).await?
        {
            matching.push(user.username);
        }
    }
    let [username] = matching.as_slice() else {
        return Err(nobody());
    };
    sign_in(&state, username, password, None).await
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

async fn live_desktop(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
) -> Result<Json<SignedInResponse>> {
    let Some(Extension(seat @ Seat::Greeter)) = seat else {
        return Err(forbidden());
    };
    if !crate::auth::live_boot() || state.auth.mode().await? != Mode::Local {
        return Err(forbidden());
    }
    let token = state.auth.live_session().await?;
    if !state.seats.remember(&seat, &token) {
        state.auth.logout(&token).await?;
        return Err(forbidden());
    }
    Ok(Json(SignedInResponse { token }))
}

#[derive(Deserialize)]
struct Unlock {
    password: String,
}

async fn unlock_desktop(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
    Json(body): Json<Unlock>,
) -> Result<StatusCode> {
    let Some(Extension(Seat::User(linux))) = seat else {
        return Err(forbidden());
    };
    let wrong = || AppError::Api(StatusCode::UNAUTHORIZED, "invalid_credentials");
    if body.password.chars().count() > 256 {
        return Err(wrong());
    }
    state.limiter.check(format!("unlock:{linux}"), 20)?;
    let user = state
        .auth
        .user_for_linux(&linux)
        .await?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "account_not_found"))?;
    if !state.auth.confirm(&user, &body.password).await? {
        return Err(wrong());
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn app_services(
    _: SignedIn,
) -> Json<Vec<innos_desktop_protocol::service::ServiceStatus>> {
    Json(crate::app_services::list().await)
}

#[derive(Deserialize)]
struct AllowService {
    /// An administrator's account, for someone who isn't one.
    #[serde(default)]
    username: Option<String>,
    password: String,
    powers: Vec<innos_desktop_protocol::service::Power>,
}

/// Asks for a password every time, and only of someone sitting at this computer.
async fn allow_app_service(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
    Path(id): Path<String>,
    Json(body): Json<AllowService>,
) -> Result<StatusCode> {
    let Some(Extension(Seat::User(linux))) = seat else {
        return Err(forbidden());
    };
    let wrong = || AppError::Api(StatusCode::UNAUTHORIZED, "invalid_credentials");
    if body.password.chars().count() > 256 {
        return Err(wrong());
    }
    state.limiter.check(format!("unlock:{linux}"), 20)?;
    let user = match &body.username {
        Some(name) => state.auth.store().user_named(name.trim()).await?,
        None => state.auth.user_for_linux(&linux).await?,
    };
    let Some(user) = user else {
        return Err(wrong());
    };
    if !state.auth.confirm(&user, &body.password).await? {
        return Err(wrong());
    }
    if user.role != auth::ADMIN {
        return Err(AppError::Api(StatusCode::FORBIDDEN, "not_an_administrator"));
    }
    crate::app_services::allow(&id, &body.powers).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn turn_off_app_service(_: Admin, Path(id): Path<String>) -> Result<StatusCode> {
    crate::app_services::turn_off(&id).await?;
    Ok(StatusCode::NO_CONTENT)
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
            Ok(Some(user)) => state.linux_name(&user).await.ok().flatten(),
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

async fn desktop_store(State(state): State<AppState>, _: SignedIn) -> Result<Response> {
    let listed = state.cloud.desktop().await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], listed).into_response())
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
const MAX_PICTURE: u64 = 25 * 1024 * 1024;

async fn home(State(state): State<AppState>, Anyone(person): Anyone) -> Result<Json<Value>> {
    let saved = state.auth.home(&person.id).await?;
    Ok(Json(
        saved
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({})),
    ))
}

async fn set_home(
    State(state): State<AppState>,
    Anyone(person): Anyone,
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

async fn look(State(state): State<AppState>, Anyone(person): Anyone) -> Result<Json<Value>> {
    let saved = state.auth.look(&person.id).await?;
    Ok(Json(
        saved
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({})),
    ))
}

async fn set_look(
    State(state): State<AppState>,
    Anyone(person): Anyone,
    Json(body): Json<Value>,
) -> Result<StatusCode> {
    let look = body.to_string();
    if !body.is_object() || look.len() > 16 * 1024 {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_look"));
    }
    state.auth.set_look(&person.id, &look).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct WallpaperQuery {
    style: String,
    accent: String,
    dark: bool,
    width: u32,
    across: Option<u32>,
    down: Option<u32>,
}

/// The photos this computer comes with.
async fn wallpapers(_: Anyone) -> Json<Vec<&'static str>> {
    Json(crate::wallpaper::photos())
}

/// The sign-in screen shows people's wallpapers before anyone has signed in.
async fn wallpaper(
    State(state): State<AppState>,
    seat: Option<Extension<Seat>>,
    person: Result<Anyone>,
    Query(query): Query<WallpaperQuery>,
) -> Result<Response> {
    if !matches!(seat, Some(Extension(Seat::Greeter))) {
        person?;
    }
    let shape = query.across.zip(query.down).map(|(across, down)| Shape { across, down });
    let wanted = crate::wallpaper::Wanted::parse(
        &query.style,
        &query.accent,
        query.dark,
        query.width,
        shape,
    )
    .ok_or(AppError::Api(StatusCode::BAD_REQUEST, "invalid_wallpaper"))?;
    let bytes = crate::wallpaper::image(&state.data_dir, wanted).await?;
    let headers = [
        (header::CONTENT_TYPE, "image/jpeg"),
        (header::CACHE_CONTROL, "private, max-age=31536000, immutable"),
    ];
    Ok((headers, bytes).into_response())
}

#[derive(Deserialize)]
struct PictureQuery {
    path: String,
    across: u32,
    down: u32,
}

/// A picture made to fill a screen, for wallpapers. Phones would otherwise download the whole original.
async fn file_picture(
    State(state): State<AppState>,
    Reader(files): Reader,
    headers: HeaderMap,
    Query(query): Query<PictureQuery>,
) -> Result<Response> {
    let shape = Shape { across: query.across, down: query.down };
    if !shape.known() {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_wallpaper"));
    }
    let known = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let (tag, original) = files.read_tagged(query.path, MAX_PICTURE, known).await?;
    let headers = [
        (header::ETAG, tag),
        (header::CACHE_CONTROL, "private, no-cache".to_owned()),
        (header::CONTENT_TYPE, "image/jpeg".to_owned()),
    ];
    let Some(original) = original else {
        return Ok((StatusCode::NOT_MODIFIED, headers).into_response());
    };
    let bytes = crate::wallpaper::picture(&state.data_dir, original, shape).await?;
    Ok((headers, bytes).into_response())
}

async fn windows(State(state): State<AppState>, Anyone(person): Anyone) -> Result<Json<Value>> {
    let saved = state.auth.windows(&person.id).await?;
    Ok(Json(
        saved
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({})),
    ))
}

async fn set_windows(
    State(state): State<AppState>,
    Anyone(person): Anyone,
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
struct StatsQuery {
    range: Option<String>,
}

async fn stats(
    State(state): State<AppState>,
    _: May<needs::See>,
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
    _: May<needs::See>,
) -> Result<Json<crate::stats::Processes>> {
    let mut found = crate::stats::start(&state.data_dir).processes();
    let apps = state.role.containers().await;
    for process in &mut found.processes {
        process.app = process
            .container
            .as_ref()
            .and_then(|id| apps.get(id).cloned());
    }
    Ok(Json(found))
}

async fn stats_spikes(
    State(state): State<AppState>,
    _: May<needs::See>,
) -> Result<Json<Vec<crate::stats::Spike>>> {
    let mut found = crate::stats::start(&state.data_dir).spikes();
    let apps = state.role.containers().await;
    for cause in found.iter_mut().flat_map(|spike| &mut spike.causes) {
        cause.app = cause.container.as_ref().and_then(|id| apps.get(id).cloned());
    }
    Ok(Json(found))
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
    if let Err(error) = state.search.forget_app(&id).await {
        tracing::warn!(%error, "removing an uninstalled app from search");
    }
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
    let acted = body.event.is_some();
    let work = async move {
        state
            .native
            .view(
                &id,
                native_caller(&state, person, body.locale).await,
                body.route,
                body.state,
                body.event,
            )
            .await
    };
    let view = to_completion(work).await?;
    if acted {
        crate::changes::emit(&["native"]);
    }
    Ok(Json(view))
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
        let caller = native_caller(&state, person, body.locale).await;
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
        let caller = native_caller(&state, person, body.locale).await;
        state
            .native
            .widget_event(&id, caller, &name, body.event)
            .await
    };
    let reply = to_completion(work).await?;
    crate::changes::emit(&["native"]);
    Ok(Json(reply))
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
pub struct Upload {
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

pub fn replacing(replace: bool) -> Replace {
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

pub(crate) async fn native_caller(state: &Server, person: User, viewer: Option<native::Viewer>) -> native::Caller {
    native::Caller {
        home: native_home(state, &person).await,
        search: state.search.of(&person.id).await.ok(),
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

pub(crate) async fn linux_account(state: &Server, user: &User) -> Result<Option<Account>> {
    Ok(state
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

async fn account(State(state): State<AppState>, Anyone(user): Anyone) -> Result<Json<AccountView>> {
    let linked = state.linked().await?;
    let chooses = match linked {
        Some(linked) => linked.is_owner(&user).await?,
        None => false,
    };
    let name = if linked.is_some() && !chooses {
        state.linux_name(&user).await?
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
    let linked = state.linked().await?;
    if let Some(linked) = linked
        && !linked.is_owner(&user).await?
    {
        return Err(AppError::Api(StatusCode::FORBIDDEN, "forbidden"));
    }
    let name = if linked.is_some() {
        body.name.trim().to_ascii_lowercase()
    } else {
        user.username.clone()
    };
    if !accounts::valid_name(&name) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
    }
    let list = state.auth.accounts();
    if linked.is_some() {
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
        state.role.set_disk_password(&name, Some(&password)).await?;
    }
    if let Some(linked) = linked {
        linked.set_owner_account(&name).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewPassword {
    current: String,
    password: String,
}

async fn change_password(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Anyone(user): Anyone,
    token: Result<Token>,
    Json(body): Json<NewPassword>,
) -> Result<StatusCode> {
    if !state.auth.has_password(&user).await? {
        return Err(AppError::Api(StatusCode::CONFLICT, "no_password"));
    }
    state.limiter.check(format!("login:{}", address.ip()), 20)?;
    if body.current.chars().count() > 256 || !state.auth.confirm(&user, &body.current).await? {
        return Err(AppError::Api(StatusCode::FORBIDDEN, "wrong_password"));
    }
    check_new_password(&body.password)?;
    let name = &user.username;
    let keep = token.ok().map(|Token(token)| token);
    state.role.set_disk_password(name, Some(&body.password)).await?;
    let changed = async {
        state.auth.accounts().change_password(name, &body.current, &body.password).await?;
        state.auth.change_password(&user, &body.password, keep.as_deref()).await
    };
    if let Err(error) = changed.await {
        if let Err(error) = state.auth.accounts().change_password(name, &body.password, &body.current).await {
            tracing::warn!(%error, "putting back an account's password");
        }
        if let Err(error) = state.role.set_disk_password(name, Some(&body.current)).await {
            tracing::warn!(%error, "putting back the disk's password");
        }
        return Err(error);
    }
    if let Err(error) = state.vaults.change_password(&user, &body.current, &body.password).await {
        tracing::warn!(%error, "the keyring still opens with the previous password");
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn sessions(
    State(state): State<AppState>,
    Anyone(user): Anyone,
    token: Result<Token>,
) -> Result<Json<Vec<SignedInDevice>>> {
    let token = token.ok().map(|Token(token)| token);
    state.auth.sessions(&user, token.as_deref()).await.map(Json)
}

async fn end_session(
    State(state): State<AppState>,
    Anyone(user): Anyone,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    match state.auth.end_session(&user, &id).await? {
        true => Ok(StatusCode::NO_CONTENT),
        false => Err(AppError::Api(StatusCode::NOT_FOUND, "not_found")),
    }
}

async fn end_other_sessions(
    State(state): State<AppState>,
    Anyone(user): Anyone,
    token: Result<Token>,
) -> Result<StatusCode> {
    let token = token.ok().map(|Token(token)| token);
    state.auth.end_other_sessions(&user, token.as_deref()).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
pub struct PersonView {
    pub id: String,
    pub name: String,
    pub role: String,
    pub account: Option<String>,
    pub owner: bool,
    pub pending: bool,
    pub me: bool,
}

#[derive(Serialize)]
struct PeopleView {
    cloud: bool,
    people: Vec<PersonView>,
}

async fn people(
    State(state): State<AppState>,
    May(Caller { user: me, .. }, _): May<needs::People>,
) -> Result<Json<PeopleView>> {
    let store = state.auth.store();
    let mut people = Vec::new();
    let linked = state.linked().await?;
    let cloud = linked.is_some();
    if let Some(linked) = linked {
        people = linked.people(&me).await?;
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
pub struct NewPerson {
    pub confirm: Option<String>,
    pub role: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub email: Option<String>,
    pub account: Option<String>,
}

pub fn invalid(code: &'static str) -> AppError {
    AppError::Api(StatusCode::BAD_REQUEST, code)
}

async fn check_role(state: &Server, role: &str) -> Result<()> {
    match role {
        auth::LIMITED => state.role.takes_roles().await,
        role if people::valid_role(role) => Ok(()),
        _ => Err(invalid("invalid_role")),
    }
}

/// Only admins make admins, and limited people can only add people as limited as they are.
fn may_make(who: &Caller, role: &str) -> Result<()> {
    let allowed = match role {
        auth::LIMITED => true,
        auth::STANDARD => who.user.role != auth::LIMITED,
        _ => false,
    };
    match who.is_admin() || allowed {
        true => Ok(()),
        false => Err(forbidden()),
    }
}

pub async fn person_named(state: &Server, me: &User, id: &str) -> Result<Option<User>> {
    let Some(linked) = state.linked().await? else {
        return state.auth.store().user(id).await;
    };
    Ok(linked
        .people(me)
        .await?
        .into_iter()
        .find(|person| person.id.eq_ignore_ascii_case(id))
        .map(|person| User {
            id: person.id,
            username: person.name,
            role: person.role,
        }))
}

/// Refuses to change someone who can do more than the person asking.
pub async fn may_change(state: &Server, who: &Caller, id: &str) -> Result<User> {
    let person = person_named(state, &who.user, id)
        .await?
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_found"))?;
    if who.is_admin() {
        return Ok(person);
    }
    let theirs = state.role.reach(state, &person).await?;
    if person.role == auth::ADMIN
        || (person.role == auth::STANDARD && who.user.role == auth::LIMITED)
        || !who.reach.covers(&theirs)
    {
        return Err(forbidden());
    }
    Ok(person)
}

async fn add_person(
    State(state): State<AppState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    cloud: Option<Extension<CloudUser>>,
    May(who, _): May<needs::People>,
    Json(body): Json<NewPerson>,
) -> Result<StatusCode> {
    check_role(&state, &body.role).await?;
    may_make(&who, &body.role)?;
    let me = who.user;
    let cloud = cloud.map(|Extension(user)| user);
    confirm_it(
        &state,
        cloud.as_ref(),
        &me,
        body.confirm.as_deref(),
        address,
    )
    .await?;
    if let Some(linked) = state.linked().await? {
        return linked.invite(&state, body).await;
    }
    {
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
        state
            .role
            .set_disk_password(&username, Some(&password))
            .await?;
        Ok(StatusCode::CREATED)
    }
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
    May(who, _): May<needs::People>,
    Path(id): Path<String>,
    Json(body): Json<ChangeRole>,
) -> Result<StatusCode> {
    check_role(&state, &body.role).await?;
    may_make(&who, &body.role)?;
    may_change(&state, &who, &id).await?;
    let me = who.user;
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
    let changed = match state.linked().await? {
        Some(linked) => linked.set_role(&id, &body.role).await?,
        None => state.auth.store().set_role(&id, &body.role).await?,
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
    list.set_login(&name, body.role != auth::LIMITED).await?;
    state.vaults.nudge();
    Ok(StatusCode::NO_CONTENT)
}

async fn person_account(state: &Server, me: &User, id: &str) -> Result<(String, bool)> {
    let refused = |code| AppError::Api(StatusCode::CONFLICT, code);
    let store = state.auth.store();
    if let Some(linked) = state.linked().await? {
        return Ok((linked.person_account(me, id).await?, true));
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
    May(who, _): May<needs::People>,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    may_change(&state, &who, &id).await?;
    let me = who.user;
    let (name, _) = person_account(&state, &me, &id).await?;
    let subject = person_named(&state, &me, &id).await?.map(|person| person.username);
    match state.linked().await? {
        Some(linked) => linked.remove(&id).await?,
        None => {
            state.role.set_disk_password(&name, None).await?;
            state.auth.store().delete_user(&id).await?;
        }
    }
    if let Some(subject) = subject {
        state.role.person_removed(&state, &subject).await?;
    }
    state.auth.accounts().revoke_admin(&name)?;
    if let Err(error) = state.search.forget(&id).await {
        tracing::warn!(%error, "deleting a removed person's search index");
    }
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

#[derive(Deserialize)]
struct NewVault {
    title: String,
    #[serde(default)]
    deploys: bool,
}

async fn create_vault(
    State(state): State<AppState>,
    Person(person): Person,
    Json(body): Json<NewVault>,
) -> Result<(StatusCode, Json<crate::vault::NamedVault>)> {
    let vault = state.vaults.create_named(&person, &body.title, body.deploys).await?;
    Ok((StatusCode::CREATED, Json(vault)))
}

async fn change_vault(
    State(state): State<AppState>,
    Person(person): Person,
    Path(name): Path<String>,
    Json(change): Json<crate::vault::NamedChange>,
) -> Result<Json<crate::vault::NamedVault>> {
    Ok(Json(state.vaults.change_named(&person, &name, change).await?))
}

async fn delete_vault(
    State(state): State<AppState>,
    Person(person): Person,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    state.vaults.delete_named(&person, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn vault_people(
    State(state): State<AppState>,
    Person(me): Person,
) -> Result<Json<Vec<Value>>> {
    let people = state
        .vaults
        .people()
        .await?
        .into_iter()
        .map(|(id, name)| json!({ "me": id == me.id, "id": id, "name": name }))
        .collect();
    Ok(Json(people))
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

pub async fn to_completion<T: Send + 'static>(
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    tokio::spawn(work).await.map_err(AppError::internal)?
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
    state.vaults.forget_account(&user.id).await?;
    state.cloud.sign_out(&user.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn keyring(
    State(state): State<AppState>,
    Person(me): Person,
) -> Result<Json<crate::vault::locked::KeyringView>> {
    state.vaults.keyring(&me).await.map(Json)
}

async fn create_keyring(
    State(state): State<AppState>,
    Person(me): Person,
    Json(body): Json<crate::vault::locked::NewKeyring>,
) -> Result<(StatusCode, Json<Value>)> {
    let cloud_id = state.vaults.create_keyring(&me, body).await?;
    Ok((StatusCode::CREATED, Json(json!({ "cloud_id": cloud_id }))))
}

async fn reset_keyring(State(state): State<AppState>, Person(me): Person) -> Result<StatusCode> {
    state.vaults.reset_keyring(&me).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_keyring_password(
    State(state): State<AppState>,
    Person(me): Person,
    Json(body): Json<crate::vault::locked::PasswordLock>,
) -> Result<StatusCode> {
    state.vaults.set_keyring_password(&me, Some(body)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn drop_keyring_password(
    State(state): State<AppState>,
    Person(me): Person,
) -> Result<StatusCode> {
    state.vaults.set_keyring_password(&me, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn keyring_cloud_key(
    State(state): State<AppState>,
    Person(me): Person,
) -> Result<Json<crate::vault::locked::CloudKey>> {
    state.vaults.cloud_key(&me).await.map(Json)
}

#[derive(Deserialize)]
struct CloudRing {
    sealed: crate::vault::locked::Sealed,
}

async fn put_keyring_cloud(
    State(state): State<AppState>,
    Person(me): Person,
    Json(body): Json<CloudRing>,
) -> Result<StatusCode> {
    state.vaults.put_cloud_ring(&me, body.sealed.0).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct UnlockStart {
    holder: crate::vault::hybrid::Public,
}

async fn start_keyring_unlock(
    State(state): State<AppState>,
    Person(me): Person,
    Json(body): Json<UnlockStart>,
) -> Result<Json<crate::vault::locked::Unlock>> {
    state.limiter.check(format!("keyring-unlock:{}", me.id), 10)?;
    state.vaults.start_unlock(&me, body.holder).await.map(Json)
}

async fn keyring_unlock_status(
    State(state): State<AppState>,
    Person(me): Person,
    Path(id): Path<String>,
) -> Result<Json<crate::vault::locked::UnlockStatus>> {
    state.vaults.unlock_status(&me, &id).await.map(Json)
}

async fn locked_vaults(
    State(state): State<AppState>,
    Person(me): Person,
) -> Result<Json<Vec<crate::vault::locked::LockedView>>> {
    state.vaults.locked_vaults(&me).await.map(Json)
}

async fn add_locked_keys(
    State(state): State<AppState>,
    Person(me): Person,
    Path(id): Path<String>,
    Json(body): Json<crate::vault::locked::Wraps>,
) -> Result<StatusCode> {
    state.vaults.add_locked_keys(&me, &id, body).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rotate_locked(
    State(state): State<AppState>,
    Person(me): Person,
    Path(id): Path<String>,
    Json(body): Json<crate::vault::locked::Rotation>,
) -> Result<StatusCode> {
    state.vaults.rotate_locked(&me, &id, body).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn locked_items(
    State(state): State<AppState>,
    Person(me): Person,
    Path(id): Path<String>,
) -> Result<Json<Vec<crate::vault::locked::SealedItem>>> {
    state.vaults.locked_items(&me, &id).await.map(Json)
}

#[derive(Deserialize)]
struct LockedItemBody {
    sealed: crate::vault::locked::Sealed,
}

async fn put_locked_item(
    State(state): State<AppState>,
    Person(me): Person,
    Path((id, item)): Path<(String, String)>,
    Json(body): Json<LockedItemBody>,
) -> Result<StatusCode> {
    state.vaults.put_locked_item(&me, &id, &item, body.sealed.0).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_locked_item(
    State(state): State<AppState>,
    Person(me): Person,
    Path((id, item)): Path<(String, String)>,
) -> Result<StatusCode> {
    Ok(if state.vaults.delete_locked_item(&me, &id, &item).await? {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    })
}

#[derive(Deserialize, Serialize)]
struct RingKey {
    #[serde(with = "crate::vault::hybrid::b64")]
    ring_key: Vec<u8>,
}

async fn adopt_keyring_session(
    State(state): State<AppState>,
    Person(me): Person,
    Json(body): Json<RingKey>,
) -> Result<StatusCode> {
    let ring = body
        .ring_key
        .try_into()
        .map_err(|_| AppError::Api(StatusCode::BAD_REQUEST, "wrong_keyring_key"))?;
    state.vaults.adopt_ring(&me, ring).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn open_keyring(
    State(state): State<AppState>,
    Person(me): Person,
    Json(body): Json<Unlock>,
) -> Result<Json<RingKey>> {
    state.limiter.check(format!("keyring-open:{}", me.id), 20)?;
    if body.password.chars().count() > 256 || !state.auth.confirm(&me, &body.password).await? {
        return Err(AppError::Api(StatusCode::UNAUTHORIZED, "invalid_credentials"));
    }
    let ring = state.vaults.open_keyring(&me, &body.password).await?;
    Ok(Json(RingKey { ring_key: ring.to_vec() }))
}

async fn previous_keyring_password(
    State(state): State<AppState>,
    Person(me): Person,
    Json(body): Json<Unlock>,
) -> Result<Json<RingKey>> {
    state.limiter.check(format!("keyring-open:{}", me.id), 20)?;
    if body.password.chars().count() > 256 {
        return Err(AppError::Api(StatusCode::UNAUTHORIZED, "invalid_credentials"));
    }
    let ring = state.vaults.previous_password(&me, &body.password).await?;
    Ok(Json(RingKey { ring_key: ring.to_vec() }))
}
