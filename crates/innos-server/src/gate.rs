use crate::store::Hosting as _;
use crate::store::Screen;
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{
        HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, Uri, header,
        uri::PathAndQuery,
    },
    response::{IntoResponse, Json, Response},
};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::json;
use tokio::{net::TcpStream, sync::watch, time::timeout};
use tower::ServiceExt;

use crate::{
    cluster::Cluster,
    dav,
    direct::{self, Direct},
    inject, jar,
    remote::Remote,
    services::{Services, Target},
};
use innos::{
    accounts::Accounts,
    api::CloudUser,
    auth::LIMITED,
    error::{AppError, Result},
    store::{Mode, Store, User},
};

use crate::{people, store::Link, tailscale::Snapshot, visits, web_app};

const VISIT: &str = "__Host-innos_visit";
const LOGIN: &str = "__Host-innos_login";
pub(crate) const OURS: &str = "__Host-innos_";
const SERVICE_VISIT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const DASHBOARD_VISIT: Duration = Duration::from_secs(12 * 60 * 60);
const CONNECT: Duration = Duration::from_secs(10);
const CALLBACK: &str = "/_innos/callback";
const LOGOUT: &str = "/_innos/logout";
const SIGN_IN: &str = "/_innos/sign-in";
const CONFIRM: &str = "/_innos/confirm";
const CONFIRMED: &str = "/_innos/confirmed";
const CLOSE: &str = "/_innos/close.js";
const EMBED: &str = "/_innos/embed/";
pub(crate) const ENTER: &str = "/_innos/enter";
pub(crate) const SOCKET: &str = "/_innos/socket";
pub(crate) const HOLDER: &str = "/_innos/holder";
const TICKET: Duration = Duration::from_secs(60);
const MAX_OFFER: usize = 64 * 1024;
const CONFIRMED_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Confirmed</title>\
<p>Confirmed. You can close this window.</p><script src=\"/_innos/close.js\"></script>";
const CLOSE_SCRIPT: &str = "new BroadcastChannel(\"innos-confirm\").postMessage(\"innos-confirmed\");\
window.opener?.postMessage(\"innos-confirmed\", location.origin);\
window.close();";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Relay,
    Direct,
    Local,
    Tailnet,
}

struct Ask {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
}

pub type Published = Arc<dyn Fn() -> Option<String> + Send + Sync>;

pub struct Gate {
    pub store: Store,
    pub accounts: Accounts,
    pub remote: Arc<Remote>,
    pub services: Arc<Services>,
    pub cluster: Arc<Cluster>,
    pub dashboard: Router,
    pub desktop_local: bool,
    /// Where the server UI release this server runs is published, for pages loaded through the relay.
    pub published: Published,
    pub data_dir: PathBuf,
    pub tickets: Tickets,
    pub tailnet: watch::Receiver<Snapshot>,
    pub direct: Option<Arc<Direct>>,
}

struct Ticket {
    host: String,
    account_id: String,
    auth_at: Option<i64>,
    expires: Instant,
}

#[derive(Default)]
pub struct Tickets(Mutex<HashMap<Vec<u8>, Ticket>>);

impl Tickets {
    fn issue(&self, ticket: Ticket) -> Result<String> {
        let secret = visits::random()?;
        let mut held = self.0.lock().unwrap();
        held.retain(|_, t| t.expires > Instant::now());
        held.insert(visits::sha256(&secret), ticket);
        Ok(secret)
    }

    fn redeem(&self, secret: &str, host: &str) -> Option<Ticket> {
        let ticket = self.0.lock().unwrap().remove(&visits::sha256(secret))?;
        (ticket.host == host && ticket.expires > Instant::now()).then_some(ticket)
    }
}

fn page(status: StatusCode, text: &'static str) -> Response {
    (status, text).into_response()
}

pub(crate) fn cookies(headers: &HeaderMap) -> impl Iterator<Item = (&str, &str)> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
}

pub(crate) fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    cookies(headers)
        .find(|(n, _)| *n == name)
        .map(|(_, value)| value.to_owned())
}

pub(crate) fn set_cookie(name: &str, value: &str, max_age: u64) -> String {
    format!("{name}={value}; Path=/; Max-Age={max_age}; Secure; HttpOnly; SameSite=Lax")
}

fn served(kind: &'static str, body: &'static str) -> Response {
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CACHE_CONTROL, "no-store"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'self'",
        ),
    ];
    (headers, body).into_response()
}

pub(crate) fn redirect(url: &str, cookies: &[String]) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let Ok(url) = HeaderValue::from_str(url) {
        headers.insert(header::LOCATION, url);
    }
    for cookie in cookies {
        if let Ok(cookie) = HeaderValue::from_str(cookie) {
            headers.append(header::SET_COOKIE, cookie);
        }
    }
    response
}

pub(crate) fn safe_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && path.len() <= 1024
        && path
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'\\' && b != b';' && b != b'"')
}

fn same_origin(request: &Ask, host: &str) -> bool {
    let upgrade = request.headers.contains_key(header::UPGRADE);
    if request.method.is_safe() && !upgrade {
        return true;
    }
    match request.headers.get(header::ORIGIN) {
        Some(origin) => origin.as_bytes() == format!("https://{host}").as_bytes(),
        None => true,
    }
}

fn ours(host: &str, address: &str) -> bool {
    host == address
        || host
            .strip_suffix(address)
            .is_some_and(|rest| rest.ends_with('.'))
}

fn from_another_server(headers: &HeaderMap, address: &str) -> bool {
    let site = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok());
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if site != Some("same-site") {
        return false;
    }
    let host = origin
        .strip_prefix("https://")
        .and_then(|rest| rest.split(':').next());
    !host.is_some_and(|host| ours(&host.to_ascii_lowercase(), address))
}

fn framed_only_by_us(headers: &mut HeaderMap, address: &str) {
    let policy = format!("frame-ancestors https://{address} https://*.{address}");
    if let Ok(value) = HeaderValue::from_str(&policy) {
        headers.append(header::CONTENT_SECURITY_POLICY, value);
    }
}

fn answered(result: Result<Response>, host: &str) -> Response {
    match result {
        Ok(response) => response,
        Err(AppError::Api(status, code)) => page(status, code),
        Err(error) => {
            tracing::warn!(%error, host, "remote request");
            page(
                StatusCode::BAD_GATEWAY,
                "Something went wrong on the server",
            )
        }
    }
}

fn direct_script(body: &'static str) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/javascript"),
        (header::CACHE_CONTROL, "no-store"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'self'; connect-src 'self'",
        ),
        (
            HeaderName::from_static("cross-origin-embedder-policy"),
            "require-corp",
        ),
        (HeaderName::from_static("service-worker-allowed"), "/"),
    ];
    (headers, body).into_response()
}

impl Gate {
    pub fn misdirected() -> Response {
        page(StatusCode::MISDIRECTED_REQUEST, "Wrong address")
    }

    pub async fn handle(
        &self,
        request: Request<Body>,
        host: &str,
        client: SocketAddr,
        via: Via,
    ) -> Response {
        answered(self.route(request, host, client, via).await, host)
    }

    /// Like `handle`, and also lets browsers on the relay set up a direct connection.
    pub async fn serve(
        self: &Arc<Self>,
        request: Request<Body>,
        host: &str,
        client: SocketAddr,
        via: Via,
    ) -> Response {
        match &self.direct {
            Some(direct)
                if via == Via::Relay && request.uri().path().starts_with(direct::OFFER) =>
            {
                answered(self.connect(direct, request, host, client).await, host)
            }
            _ => self.handle(request, host, client, via).await,
        }
    }

    async fn connect(
        self: &Arc<Self>,
        direct: &Direct,
        request: Request<Body>,
        host: &str,
        client: SocketAddr,
    ) -> Result<Response> {
        let Some(link) = self.remote.accessible().await else {
            return Ok(Self::misdirected());
        };
        let Some((_, service)) = self.place(host, Via::Relay, &link) else {
            return Ok(Self::misdirected());
        };
        let (parts, body) = request.into_parts();
        match (&parts.method, parts.uri.path()) {
            (&Method::GET, direct::SCRIPT) => return Ok(direct_script(direct::SCRIPT_BODY)),
            (&Method::GET, direct::WORKER) => return Ok(direct_script(direct::WORKER_BODY)),
            (&Method::GET | &Method::POST, direct::OFFER) => {}
            _ => return Ok(page(StatusCode::NOT_FOUND, "Not found")),
        }
        let Some((user, _)) = self.visitor(&parts.headers, host, &link).await? else {
            return Ok(page(StatusCode::UNAUTHORIZED, "Sign in first"));
        };
        if service.is_some() && user.role == LIMITED {
            return Ok(page(StatusCode::FORBIDDEN, "Limited accounts can't open services"));
        }
        let visit = cookie(&parts.headers, VISIT).unwrap_or_default();
        let Some(stun) = direct.stun.clone().or_else(|| self.remote.stun()) else {
            return Ok(page(StatusCode::SERVICE_UNAVAILABLE, "Try again soon"));
        };
        if parts.method == Method::GET {
            return Ok(Json(json!({ "stun": stun })).into_response());
        }
        let origin = HeaderValue::from_str(&format!("https://{host}")).map_err(AppError::internal)?;
        if parts.headers.get(header::ORIGIN) != Some(&origin) {
            return Ok(page(StatusCode::FORBIDDEN, "Cross-site request refused"));
        }
        let invalid = || AppError::Api(StatusCode::BAD_REQUEST, "invalid_offer");
        let offer = axum::body::to_bytes(body, MAX_OFFER)
            .await
            .map_err(|_| invalid())?;
        let offer = std::str::from_utf8(&offer).map_err(|_| invalid())?;
        let named = HeaderValue::from_str(host).map_err(AppError::internal)?;
        let service = service.is_some();
        let (gate, host) = (self.clone(), host.to_owned());
        let handler: direct::Handler = Arc::new(move |mut request: Request<Body>| {
            let (gate, host) = (gate.clone(), host.clone());
            let path = request.uri().path();
            let allowed = match service {
                true => !path.starts_with("/_innos/"),
                false => path.starts_with("/api/"),
            };
            let changes =
                !request.method().is_safe() || request.headers().contains_key(header::UPGRADE);
            let headers = request.headers_mut();
            let mut cookies = format!("{VISIT}={visit}");
            if service {
                cookies.push_str(&jar::from_page(headers));
            }
            headers.insert(header::HOST, named.clone());
            if !service || changes {
                headers.insert(header::ORIGIN, origin.clone());
            }
            let cookies = HeaderValue::from_str(&cookies);
            Box::pin(async move {
                let Ok(cookies) = cookies else {
                    return page(StatusCode::BAD_REQUEST, "Unreadable cookies");
                };
                if !allowed {
                    return page(StatusCode::NOT_FOUND, "Not found");
                }
                request.headers_mut().insert(header::COOKIE, cookies);
                let mut response = gate.handle(request, &host, client, Via::Direct).await;
                jar::for_page(response.headers_mut());
                response
            })
        });
        let answer = direct.answer(&stun, offer, handler).await?;
        Ok(([(header::CONTENT_TYPE, "application/sdp")], answer).into_response())
    }

    async fn route(
        &self,
        request: Request<Body>,
        host: &str,
        client: SocketAddr,
        via: Via,
    ) -> Result<Response> {
        let ask = Ask {
            method: request.method().clone(),
            uri: request.uri().clone(),
            headers: request.headers().clone(),
        };
        let Some(link) = self.link(via).await? else {
            return Ok(Self::misdirected());
        };
        let Some((base, service)) = self.place(host, via, &link) else {
            return Ok(Self::misdirected());
        };
        let service = service.as_deref();
        if ask.uri.path() == CALLBACK {
            return self.callback(&ask, host, &link).await;
        }
        if service.is_none() && ask.method == Method::GET && ask.uri.path() == HOLDER {
            return Ok(match self.cluster.me().await {
                Some(node) => node.to_string().into_response(),
                None => page(StatusCode::NOT_FOUND, "Not in a cluster"),
            });
        }
        if service.is_some() && ask.uri.path() == ENTER {
            return self.enter(&ask, host).await;
        }
        if service.is_none() && ask.method == Method::GET {
            if let Some(icon) = web_app::icon(&ask.method, ask.uri.path()) {
                return Ok(icon);
            }
            match ask.uri.path() {
                CONFIRM => return self.sign_in(&ask, host, &link, None, via).await,
                CONFIRMED => return Ok(served("text/html; charset=utf-8", CONFIRMED_PAGE)),
                CLOSE => return Ok(served("text/javascript", CLOSE_SCRIPT)),
                _ => {}
            }
        }
        if service.is_some() && ask.method == Method::GET && ask.uri.path() == SIGN_IN {
            return match self.visitor(&ask.headers, host, &link).await? {
                Some(_) => Ok(redirect("/", &[])),
                None => self.sign_in(&ask, host, &link, service, via).await,
            };
        }
        let port = match service {
            None => None,
            Some(name) => {
                let Some((target, upstream)) = locate(&self.services, &self.cluster, name).await?
                else {
                    return self.unknown(&ask, host, &link, service, via).await;
                };
                if target.screen.is_some()
                    && via == Via::Relay
                    && (self.direct.is_none() || ask.uri.path() == SOCKET)
                {
                    return Ok(self.direct_only(SCREEN));
                }
                if ask.uri.path() == SOCKET {
                    return self.socket(request, &target, &upstream, host, client).await;
                }
                if target.public && target.screen.is_none() {
                    let visitor = self.visitor(&ask.headers, host, &link).await?;
                    let known = visitor.is_some_and(|(user, _)| user.role != LIMITED);
                    return self
                        .proxy(request, &upstream, &target, host, client, via, known)
                        .await;
                }
                Some((upstream, target))
            }
        };
        if service.is_none()
            && (developer(&ask) || scraper(&ask) || dav::relative(ask.uri.path()).is_some())
        {
            let mut request = request;
            request.extensions_mut().insert(ConnectInfo(client));
            let response = self
                .dashboard
                .clone()
                .oneshot(request)
                .await
                .map_err(AppError::internal)?;
            return Ok(self.no_video(response, via));
        }
        let Some(user) = self.visitor(&ask.headers, host, &link).await? else {
            return self.sign_in(&ask, host, &link, service, via).await;
        };
        let strict = port.is_none() && !ask.method.is_safe();
        if !same_origin(&ask, host)
            || (strict && !ask.headers.contains_key(header::ORIGIN))
            || from_another_server(&ask.headers, &link.address)
        {
            return Ok(page(StatusCode::FORBIDDEN, "Cross-site request refused"));
        }
        if user.0.role == LIMITED && (service.is_some() || ask.uri.path().starts_with(EMBED)) {
            return Ok(page(
                StatusCode::FORBIDDEN,
                "Limited accounts can't open services",
            ));
        }
        if let Some(name) = ask.uri.path().strip_prefix(EMBED)
            && service.is_none()
            && ask.method == Method::POST
        {
            return self.embed(&ask, name, host, &base, via).await;
        }
        if ask.uri.path() == LOGOUT && ask.method == Method::POST {
            if let Some(token) = cookie(&ask.headers, VISIT) {
                self.store.delete_visit(&visits::sha256(&token)).await?;
            }
            return Ok(redirect("/", &[set_cookie(VISIT, "", 0)]));
        }
        match port {
            Some((upstream, target)) => {
                let mut response = self
                    .proxy(request, &upstream, &target, host, client, via, true)
                    .await?;
                if !target.embed {
                    framed_only_by_us(response.headers_mut(), &link.address);
                }
                Ok(response)
            }
            None if ask.method == Method::GET && ask.uri.path() == web_app::MANIFEST => Ok(web_app::manifest()),
            None if via != Via::Relay
                || ask.uri.path().starts_with("/api/")
                || (self.desktop_local && ask.uri.path().starts_with("/desktop/")) =>
            {
                let response = self.dashboard(request, client, user).await?;
                Ok(self.no_video(response, via))
            }
            None if ask.method == Method::GET && ask.uri.path() == "/" => {
                let frames = format!("https://*.{}", link.address);
                let direct = self.direct.is_some();
                if self.desktop_local {
                    return Ok(crate::server_ui::page("/desktop", "'self'", &frames, direct));
                }
                Ok((self.published)().map_or_else(
                    || page(StatusCode::SERVICE_UNAVAILABLE, "Try again soon"),
                    |base| crate::server_ui::page(&base, "'self'", &frames, direct),
                ))
            }
            None => Ok(page(StatusCode::NOT_FOUND, "Not found")),
        }
    }

    async fn unknown(
        &self,
        request: &Ask,
        host: &str,
        link: &Link,
        service: Option<&str>,
        via: Via,
    ) -> Result<Response> {
        if self.visitor(&request.headers, host, link).await?.is_some() {
            return Ok(page(StatusCode::NOT_FOUND, "That service isn't running"));
        }
        self.sign_in(request, host, link, service, via).await
    }

    fn place(&self, host: &str, via: Via, link: &Link) -> Option<(String, Option<String>)> {
        let base = match via {
            Via::Relay | Via::Direct => link.address.clone(),
            Via::Local if link.local => format!("local.{}", link.address),
            Via::Local => return None,
            Via::Tailnet => {
                let panel = self.tailnet.borrow().is_panel(host);
                return panel.then(|| (host.to_owned(), None));
            }
        };
        if host == base {
            return Some((base, None));
        }
        let label = host.strip_suffix(&base)?.strip_suffix('.')?;
        let fine = !label.contains('.') && label != "local";
        fine.then(|| (base.clone(), Some(label.to_owned())))
    }

    #[allow(clippy::too_many_arguments)]
    async fn proxy(
        &self,
        request: Request<Body>,
        upstream: &Upstream,
        target: &Target,
        host: &str,
        client: SocketAddr,
        via: Via,
        signed_in: bool,
    ) -> Result<Response> {
        let screen = target.screen.is_some();
        if screen && via == Via::Relay && request.headers().contains_key(header::UPGRADE) {
            return Ok(self.direct_only(SCREEN));
        }
        let direct = self.direct.is_some() && signed_in && via == Via::Relay;
        let load = signed_in && inject::is_load(&request);
        let visit = cookie(request.headers(), VISIT)
            .filter(|_| signed_in)
            .map(|token| visits::sha256(&token));
        let path = request.uri().path().to_owned();
        let mut request = request;
        if load {
            inject::ask_plainly(request.headers_mut());
        }
        if let Some(visit) = &visit {
            jar::send(&self.store, visit, request.headers_mut(), &path).await?;
        }
        let mut response = relay(request, upstream, host, client).await?;
        if let Some(visit) = &visit {
            jar::keep(&self.store, visit, response.headers_mut(), &path).await?;
        }
        response = self.no_video(response, via);
        // Players fetch films in pieces small enough to look like short clips.
        if direct && kind_of(response.headers()).starts_with("video/") {
            return Ok(self.direct_only("Video"));
        }
        let sent = response.status().is_success();
        if screen && via == Via::Relay && sent && is_stream(response.headers()) {
            return Ok(self.direct_only(SCREEN));
        }
        if load && direct {
            response = inject::with_scripts(response, &direct::tag(screen)).await;
        }
        if load {
            response = jar::shim(response).await;
        }
        if target.embed
            && let Some(link) = self.remote.accessible().await
        {
            framed_by(response.headers_mut(), &format!("https://{}", link.address));
        }
        Ok(response)
    }

    fn direct_only(&self, what: &str) -> Response {
        if self.direct.is_none() {
            let text = format!("{what} can't go through innaticalCloud.\n");
            return (StatusCode::FORBIDDEN, text).into_response();
        }
        let text = format!(
            "{what} needs a direct connection to your server, and this browser doesn't have one.\n\n\
             Sign in with your innaticalID first. If you already have, this network may be blocking \
             direct connections, so try another one.\n"
        );
        (StatusCode::FORBIDDEN, [(direct::ONLY, "1")], text).into_response()
    }

    fn no_video(&self, response: Response, via: Via) -> Response {
        if via == Via::Relay && is_video(response.headers()) {
            return self.direct_only("Video");
        }
        response
    }

    async fn embed(
        &self,
        request: &Ask,
        name: &str,
        host: &str,
        base: &str,
        via: Via,
    ) -> Result<Response> {
        let Some((target, _)) = locate(&self.services, &self.cluster, name).await? else {
            return Ok(page(StatusCode::NOT_FOUND, "That service isn't running"));
        };
        let windows = target.screen == Some(Screen::Windows);
        if !target.embed && !windows {
            return Ok(page(
                StatusCode::FORBIDDEN,
                "That service opens in its own tab",
            ));
        }
        let direct = self.direct.is_some() && matches!(via, Via::Relay | Via::Direct);
        if target.screen.is_some() && via != Via::Local && (windows || !direct) {
            return Ok(page(
                StatusCode::FORBIDDEN,
                "That service only opens at home",
            ));
        }
        let Some((account_id, auth_at)) = self.account(&request.headers, host).await? else {
            return Ok(page(StatusCode::UNAUTHORIZED, "Sign in first"));
        };
        if via == Via::Tailnet {
            let held = self.tailnet.borrow().host_of(name).map(str::to_owned);
            let Some(host) = held else {
                return Ok(page(
                    StatusCode::NOT_FOUND,
                    "That service doesn't have a tailnet name yet",
                ));
            };
            return Ok((
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({ "url": format!("https://{host}/") })),
            )
                .into_response());
        }
        let service_host = format!("{name}.{base}");
        let ticket = self.tickets.issue(Ticket {
            host: service_host.clone(),
            account_id,
            auth_at,
            expires: Instant::now() + TICKET,
        })?;
        let url = if windows {
            format!("wss://{service_host}{SOCKET}?ticket={ticket}")
        } else {
            format!("https://{service_host}{ENTER}?ticket={ticket}")
        };
        Ok((
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "url": url })),
        )
            .into_response())
    }

    async fn socket(
        &self,
        request: Request<Body>,
        target: &Target,
        upstream: &Upstream,
        host: &str,
        client: SocketAddr,
    ) -> Result<Response> {
        let redeemed = ticket(request.uri()).and_then(|secret| self.tickets.redeem(secret, host));
        let upgrade = request.headers().contains_key(header::UPGRADE);
        if redeemed.is_none() || !upgrade || target.screen != Some(Screen::Windows) {
            return Ok(page(StatusCode::FORBIDDEN, "Open the service again"));
        }
        relay(request, upstream, host, client).await
    }

    async fn enter(&self, request: &Ask, host: &str) -> Result<Response> {
        let ticket = ticket(&request.uri).and_then(|secret| self.tickets.redeem(secret, host));
        let current = self.account(&request.headers, host).await?;
        let Some(ticket) = ticket else {
            return Ok(match current {
                Some(_) => redirect("/", &[]),
                None => page(
                    StatusCode::FORBIDDEN,
                    "This link has expired. Open the service again.",
                ),
            });
        };
        if current.is_some_and(|(account, _)| account == ticket.account_id) {
            return Ok(redirect("/", &[]));
        }
        let visit = visits::random()?;
        self.store
            .save_visit(
                &visits::sha256(&visit),
                host,
                SERVICE_VISIT,
                &ticket.account_id,
                ticket.auth_at,
            )
            .await?;
        Ok(redirect(
            "/",
            &[set_cookie(VISIT, &visit, SERVICE_VISIT.as_secs())],
        ))
    }

    async fn dashboard(
        &self,
        mut request: Request<Body>,
        client: SocketAddr,
        (user, auth_at): (User, Option<i64>),
    ) -> Result<Response> {
        request.extensions_mut().insert(CloudUser(user, auth_at));
        request.extensions_mut().insert(ConnectInfo(client));
        self.dashboard
            .clone()
            .oneshot(request)
            .await
            .map_err(AppError::internal)
    }

    async fn visitor(
        &self,
        headers: &HeaderMap,
        host: &str,
        link: &Link,
    ) -> Result<Option<(User, Option<i64>)>> {
        let Some((account, auth_at)) = self.account(headers, host).await? else {
            return Ok(None);
        };
        Ok(people::cloud_user(&self.store, link, &account)
            .await?
            .map(|user| (user, auth_at)))
    }

    async fn account(
        &self,
        headers: &HeaderMap,
        host: &str,
    ) -> Result<Option<(String, Option<i64>)>> {
        let Some(token) = cookie(headers, VISIT) else {
            return Ok(None);
        };
        self.store.visit(&visits::sha256(&token), host).await
    }

    async fn link(&self, via: Via) -> Result<Option<Link>> {
        let link = self.store.link().await?;
        Ok(link.filter(|link| link.access || via == Via::Tailnet))
    }

    async fn sign_in(
        &self,
        request: &Ask,
        host: &str,
        link: &Link,
        service: Option<&str>,
        via: Via,
    ) -> Result<Response> {
        let wants_page = request.method == Method::GET
            && request
                .headers
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("text/html"));
        let cloud_url = if wants_page { self.remote.sign_in_url().await } else { None };
        let Some(cloud_url) = cloud_url else {
            return Ok(page(StatusCode::UNAUTHORIZED, "Sign in first"));
        };
        let secret = visits::random()?;
        let path = request
            .uri
            .path_and_query()
            .map_or("/", PathAndQuery::as_str);
        let again = service.is_none() && request.uri.path() == CONFIRM;
        let path = if again {
            CONFIRMED
        } else if safe_path(path) {
            path
        } else {
            "/"
        };
        let nonce = visits::nonce(&secret);
        let mut url = format!("{cloud_url}/open?server={}&nonce={nonce}", link.server_id);
        if let Some(service) = service {
            url.push_str("&app=");
            url.push_str(service);
        }
        match via {
            Via::Relay | Via::Direct => {}
            Via::Local => url.push_str("&local=1"),
            Via::Tailnet => {
                let (at, signature) = self.remote.vouch_for_host(link, host, &nonce)?;
                url.push_str(&format!("&host={host}&host_at={at}&host_sig={signature}"));
            }
        }
        if again {
            url.push_str("&reauth=1");
        }
        let login = set_cookie(LOGIN, &format!("{secret}.{path}"), 600);
        Ok(redirect(&url, &[login]))
    }

    async fn callback(&self, request: &Ask, host: &str, link: &Link) -> Result<Response> {
        let refused = || page(StatusCode::FORBIDDEN, "Sign-in didn't finish. Try again.");
        let token = request
            .uri
            .query()
            .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("token=")));
        let login = cookie(&request.headers, LOGIN);
        let Some((token, login)) = token.zip(login) else {
            return Ok(refused());
        };
        let Some((secret, path)) = login.split_once('.') else {
            return Ok(refused());
        };
        if !safe_path(path) {
            return Ok(refused());
        }
        let Some(visitor) = self.remote.visitor(token, host, link, secret).await else {
            return Ok(refused());
        };
        if visitor.purpose.is_some() {
            return Ok(refused());
        }
        let admitted = if self.store.mode().await? == Mode::Local {
            people::account_for(&self.store, &self.accounts, link, &visitor)
                .await?
                .is_some()
        } else {
            people::admit(&self.store, &self.accounts, link, &visitor).await?
        };
        if !admitted {
            return Ok(page(
                StatusCode::FORBIDDEN,
                "You don't have access to this server. Ask its owner to invite you.",
            ));
        }
        self.remote.learn_roles(&visitor).await?;
        let visit = visits::random()?;
        let dashboard = host == link.address
            || host == format!("local.{}", link.address)
            || self.tailnet.borrow().is_panel(host);
        let ttl = if dashboard {
            DASHBOARD_VISIT
        } else {
            SERVICE_VISIT
        };
        self.store
            .save_visit(
                &visits::sha256(&visit),
                host,
                ttl,
                &visitor.account_id,
                visitor.auth_at,
            )
            .await?;
        let cookies = [
            set_cookie(VISIT, &visit, ttl.as_secs()),
            set_cookie(LOGIN, "", 0),
        ];
        Ok(redirect(path, &cookies))
    }
}

pub(crate) fn ticket(uri: &Uri) -> Option<&str> {
    uri.query()?
        .split('&')
        .find_map(|p| p.strip_prefix("ticket="))
}

pub(crate) fn framed_by(headers: &mut HeaderMap, parent: &str) {
    headers.remove(header::X_FRAME_OPTIONS);
    let kept: Vec<HeaderValue> = headers
        .get_all(header::CONTENT_SECURITY_POLICY)
        .iter()
        .filter_map(|value| {
            let Ok(text) = value.to_str() else {
                return Some(value.clone());
            };
            let rest = text
                .split(';')
                .map(str::trim)
                .filter(|directive| {
                    !directive.is_empty()
                        && !directive
                            .split_whitespace()
                            .next()
                            .is_some_and(|name| name.eq_ignore_ascii_case("frame-ancestors"))
                })
                .collect::<Vec<_>>()
                .join("; ");
            (!rest.is_empty())
                .then(|| HeaderValue::from_str(&rest).ok())
                .flatten()
        })
        .collect();
    headers.remove(header::CONTENT_SECURITY_POLICY);
    for value in kept {
        headers.append(header::CONTENT_SECURITY_POLICY, value);
    }
    if let Ok(value) = HeaderValue::from_str(&format!("frame-ancestors {parent}")) {
        headers.append(header::CONTENT_SECURITY_POLICY, value);
    }
}

fn developer(ask: &Ask) -> bool {
    ask.uri.path().starts_with("/api/dev/")
        && ask
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|token| token.starts_with(crate::access::DEV_TOKEN_PREFIX))
}

fn scraper(ask: &Ask) -> bool {
    ask.method == Method::GET
        && matches!(ask.uri.path(), "/metrics" | "/metrics/cluster")
        && crate::metrics::scrape_token(
            ask.headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok()),
        )
        .is_some()
}

const SHORT_CLIP: u64 = 16 * 1024 * 1024;
const SCREEN: &str = "This service streams its screen, which";

fn kind_of(headers: &HeaderMap) -> String {
    let kind = headers.get(header::CONTENT_TYPE);
    let kind = kind.and_then(|v| v.to_str().ok()).unwrap_or_default();
    kind.to_ascii_lowercase()
}

fn is_stream(headers: &HeaderMap) -> bool {
    let kind = kind_of(headers);
    let endless = !headers.contains_key(header::CONTENT_LENGTH);
    kind.starts_with("multipart/")
        || (endless && (kind.is_empty() || kind.starts_with("application/octet-stream")))
}

fn is_video(headers: &HeaderMap) -> bool {
    let text = |name: HeaderName| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let kind = text(header::CONTENT_TYPE);
    let kind = kind.split(';').next().unwrap_or_default().trim();
    match kind {
        "application/vnd.apple.mpegurl"
        | "application/x-mpegurl"
        | "audio/mpegurl"
        | "audio/x-mpegurl"
        | "application/dash+xml"
        | "application/vnd.ms-sstr+xml"
        | "video/mp2t"
        | "video/iso.segment" => true,
        kind if kind.starts_with("video/") => {
            let range = text(header::CONTENT_RANGE);
            let total = match range.rsplit_once('/') {
                Some((_, total)) => total.parse().ok(),
                None => text(header::CONTENT_LENGTH).parse().ok(),
            };
            total.is_none_or(|total: u64| total > SHORT_CLIP)
        }
        _ => false,
    }
}

const HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
];

fn strip_hop(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|n| n.trim().parse().ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in HOP {
        headers.remove(name);
    }
    headers.remove(header::UPGRADE);
}

fn strip_our_cookies(headers: &mut HeaderMap) {
    let kept: Vec<_> = cookies(headers)
        .filter(|(name, _)| !name.starts_with(OURS))
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    headers.remove(header::COOKIE);
    if !kept.is_empty()
        && let Ok(value) = HeaderValue::from_str(&kept.join("; "))
    {
        headers.insert(header::COOKIE, value);
    }
}

pub enum Upstream {
    Here(u16),
    There(crate::cluster::Elsewhere),
}

pub async fn locate(
    services: &Services,
    cluster: &Cluster,
    name: &str,
) -> Result<Option<(Target, Upstream)>> {
    static TURN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let local = services.target(name).await?;
    if let Some(target) = local.clone().filter(|t| t.up) {
        let others = cluster.copies_elsewhere(name);
        let turn = TURN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if (others == 0 && !turn.is_multiple_of(8))
            || (others > 0 && turn.is_multiple_of(others + 1))
        {
            let here = Upstream::Here(target.port);
            return Ok(Some((target, here)));
        }
        if let Some((remote, elsewhere)) = cluster.find_service(name).await
            && remote.up
        {
            return Ok(Some((remote, Upstream::There(elsewhere))));
        }
        let here = Upstream::Here(target.port);
        return Ok(Some((target, here)));
    }
    if let Some((target, elsewhere)) = cluster.find_service(name).await
        && (target.up || local.is_none())
    {
        return Ok(Some((target, Upstream::There(elsewhere))));
    }
    Ok(local.map(|target| {
        let here = Upstream::Here(target.port);
        (target, here)
    }))
}

pub(crate) async fn proxy(
    request: Request<Body>,
    port: u16,
    host: &str,
    client: SocketAddr,
) -> Result<Response> {
    relay(request, &Upstream::Here(port), host, client).await
}

pub(crate) async fn relay(
    mut request: Request<Body>,
    upstream: &Upstream,
    host: &str,
    client: SocketAddr,
) -> Result<Response> {
    let failed = |e: &dyn std::fmt::Display| AppError::Internal(format!("service: {e}"));
    let upgrade = request.headers().get(header::UPGRADE).cloned();
    let upgrading = upgrade.is_some().then(|| hyper::upgrade::on(&mut request));

    let (mut parts, body) = request.into_parts();
    strip_hop(&mut parts.headers);
    strip_our_cookies(&mut parts.headers);
    crate::cloudflare::strip(&mut parts.headers);
    for name in [
        "forwarded",
        "x-real-ip",
        "x-forwarded-server",
        "x-forwarded-port",
    ] {
        parts.headers.remove(name);
    }
    for (name, value) in [
        ("x-forwarded-for", client.ip().to_string()),
        ("x-forwarded-host", host.to_owned()),
        ("x-forwarded-proto", "https".to_owned()),
    ] {
        let value = HeaderValue::from_str(&value).map_err(|e| failed(&e))?;
        parts.headers.insert(HeaderName::from_static(name), value);
    }
    if let Some(upgrade) = upgrade {
        parts.headers.insert(header::UPGRADE, upgrade);
        parts
            .headers
            .insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    }
    let path = parts.uri.path_and_query().map_or("/", PathAndQuery::as_str);
    parts.uri = path.parse::<Uri>().map_err(|e| failed(&e))?;

    let request = Request::from_parts(parts, body);
    let mut response = match upstream {
        Upstream::Here(port) => {
            let socket = timeout(CONNECT, TcpStream::connect(("127.0.0.1", *port)))
                .await
                .map_err(|e| failed(&e))?
                .map_err(|e| failed(&e))?;
            let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
                .await
                .map_err(|e| failed(&e))?;
            tokio::spawn(connection.with_upgrades());
            sender.send_request(request).await.map_err(|e| failed(&e))?
        }
        Upstream::There(elsewhere) => elsewhere.send(request, host, client).await?,
    };

    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let service = hyper::upgrade::on(&mut response);
        if let Some(visitor) = upgrading {
            tokio::spawn(async move {
                if let (Ok(service), Ok(visitor)) = tokio::join!(service, visitor) {
                    let mut service = TokioIo::new(service);
                    let mut visitor = TokioIo::new(visitor);
                    let _ = tokio::io::copy_bidirectional(&mut service, &mut visitor).await;
                }
            });
        }
        return Ok(response.map(Body::new));
    }
    strip_hop(response.headers_mut());
    let set: Vec<_> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter(|v| !v.as_bytes().starts_with(OURS.as_bytes()))
        .cloned()
        .collect();
    response.headers_mut().remove(header::SET_COOKIE);
    for value in set {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    Ok(response.map(Body::new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_cookies_never_reach_services() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("a=1; __Host-innos_visit=secret; b=2"),
        );
        strip_our_cookies(&mut headers);
        assert_eq!(headers[header::COOKIE], "a=1; b=2");
    }

    #[test]
    fn refuses_requests_from_other_servers_on_the_same_domain() {
        let address = "adam.innatical.cloud";
        let asked = |site: &str, origin: Option<&str>| {
            let mut headers = HeaderMap::new();
            headers.insert("sec-fetch-site", HeaderValue::from_str(site).unwrap());
            if let Some(origin) = origin {
                headers.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
            }
            from_another_server(&headers, address)
        };
        assert!(asked("same-site", Some("https://eve.innatical.cloud")));
        assert!(asked(
            "same-site",
            Some("https://evil-adam.innatical.cloud")
        ));
        assert!(asked("same-site", Some("null")));
        assert!(!asked("same-site", Some("https://adam.innatical.cloud")));
        assert!(!asked(
            "same-site",
            Some("https://jellyfin.adam.innatical.cloud")
        ));
        assert!(!asked("same-site", None));
        assert!(!asked("cross-site", Some("https://example.com")));
        assert!(!asked("same-origin", Some("https://adam.innatical.cloud")));
    }

    #[test]
    fn services_are_only_framed_by_their_own_server() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors *"),
        );
        framed_only_by_us(&mut headers, "adam.innatical.cloud");
        let policies: Vec<_> = headers
            .get_all(header::CONTENT_SECURITY_POLICY)
            .iter()
            .collect();
        assert_eq!(
            policies,
            [
                "frame-ancestors *",
                "frame-ancestors https://adam.innatical.cloud https://*.adam.innatical.cloud"
            ]
        );
    }

    #[test]
    fn finds_video_but_allows_short_clips() {
        let video = |pairs: &[(&'static str, &str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.insert(*name, HeaderValue::from_str(value).unwrap());
            }
            is_video(&headers)
        };
        assert!(video(&[("content-type", "video/mp4")]));
        assert!(video(&[
            ("content-type", "Video/MP4; codecs=x"),
            ("content-length", "900000000")
        ]));
        assert!(video(&[
            ("content-type", "video/mp4"),
            ("content-length", "1000"),
            ("content-range", "bytes 0-999/900000000"),
        ]));
        assert!(video(&[("content-type", "application/vnd.apple.mpegurl")]));
        assert!(video(&[
            ("content-type", "video/mp2t"),
            ("content-length", "1000")
        ]));
        assert!(!video(&[
            ("content-type", "video/mp4"),
            ("content-length", "2000000")
        ]));
        assert!(!video(&[("content-type", "text/html")]));
    }

    #[test]
    fn embedded_services_can_only_be_framed_by_the_desktop() {
        let mut headers = HeaderMap::new();
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        headers.append(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'self'; Frame-Ancestors 'none'"),
        );
        headers.append(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors 'self'"),
        );
        framed_by(&mut headers, "https://a.example");
        assert!(!headers.contains_key(header::X_FRAME_OPTIONS));
        let policies: Vec<_> = headers
            .get_all(header::CONTENT_SECURITY_POLICY)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(
            policies,
            ["default-src 'self'", "frame-ancestors https://a.example"]
        );
    }

    #[test]
    fn tickets_work_once_and_only_for_their_service() {
        let tickets = Tickets::default();
        let issue = || {
            tickets
                .issue(Ticket {
                    host: "web.a.example".into(),
                    account_id: "acct".into(),
                    auth_at: None,
                    expires: Instant::now() + TICKET,
                })
                .unwrap()
        };
        let secret = issue();
        assert!(tickets.redeem(&secret, "other.a.example").is_none());
        assert!(tickets.redeem(&secret, "web.a.example").is_none());
        let secret = issue();
        assert!(tickets.redeem(&secret, "web.a.example").is_some());
        assert!(tickets.redeem(&secret, "web.a.example").is_none());
    }

    #[test]
    fn returns_only_to_safe_paths() {
        assert!(safe_path("/web/index.html?x=1&y=%20"));
        for bad in ["", "x", "//evil.example", "/\\evil", "/a;b", "/a b"] {
            assert!(!safe_path(bad), "{bad}");
        }
    }
}
