use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{
        HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, Uri, header,
        uri::PathAndQuery,
    },
    response::{IntoResponse, Response},
};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::{net::TcpStream, time::timeout};
use tower::ServiceExt;

use crate::{
    api::Owner,
    apps::Apps,
    dav,
    error::{AppError, Result},
    remote::Remote,
    store::{Link, Store},
    visits,
};

const VISIT: &str = "__Host-innos_visit";
const LOGIN: &str = "__Host-innos_login";
const OURS: &str = "__Host-innos_";
const APP_VISIT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const DASHBOARD_VISIT: Duration = Duration::from_secs(12 * 60 * 60);
const CONNECT: Duration = Duration::from_secs(10);
const CALLBACK: &str = "/_innatical/callback";
const LOGOUT: &str = "/_innatical/logout";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Relay,
    Local,
}

struct Ask {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
}

pub struct Gate {
    pub store: Store,
    pub remote: Arc<Remote>,
    pub apps: Arc<Apps>,
    pub dashboard: Router,
}

fn page(status: StatusCode, text: &'static str) -> Response {
    (status, text).into_response()
}

fn cookies(headers: &HeaderMap) -> impl Iterator<Item = (&str, &str)> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    cookies(headers)
        .find(|(n, _)| *n == name)
        .map(|(_, value)| value.to_owned())
}

fn set_cookie(name: &str, value: &str, max_age: u64) -> String {
    format!("{name}={value}; Path=/; Max-Age={max_age}; Secure; HttpOnly; SameSite=Lax")
}

fn redirect(url: &str, cookies: &[String]) -> Response {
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

fn safe_path(path: &str) -> bool {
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
        match self.route(request, host, client, via).await {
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
        let Some(link) = self.remote.accessible().await else {
            return Ok(Self::misdirected());
        };
        let base = match via {
            Via::Relay => link.address.clone(),
            Via::Local if link.local => format!("local.{}", link.address),
            Via::Local => return Ok(Self::misdirected()),
        };
        let app = if host == base {
            None
        } else {
            let label = host.strip_suffix(&base).and_then(|h| h.strip_suffix('.'));
            match label {
                Some(label) if !label.contains('.') && label != "local" => Some(label),
                _ => return Ok(Self::misdirected()),
            }
        };
        if ask.uri.path() == CALLBACK {
            return self.callback(&ask, host, &link).await;
        }
        let port = match app {
            None => None,
            Some(name) => {
                let Some(target) = self.apps.target(name).await? else {
                    return self.unknown(&ask, host, &link, app, via).await;
                };
                if target.public {
                    return self
                        .proxy(request, target.port, host, client, via, &link)
                        .await;
                }
                Some(target.port)
            }
        };
        if app.is_none() && (developer(&ask) || dav::relative(ask.uri.path()).is_some()) {
            let mut request = request;
            request.extensions_mut().insert(ConnectInfo(client));
            let response = self
                .dashboard
                .clone()
                .oneshot(request)
                .await
                .map_err(AppError::internal)?;
            return Ok(no_video(response, via, &link));
        }
        if !self.signed_in(&ask.headers, host).await? {
            return self.sign_in(&ask, &link, app, via);
        }
        let strict = port.is_none() && !ask.method.is_safe();
        if !same_origin(&ask, host) || (strict && !ask.headers.contains_key(header::ORIGIN)) {
            return Ok(page(StatusCode::FORBIDDEN, "Cross-site request refused"));
        }
        if ask.uri.path() == LOGOUT && ask.method == Method::POST {
            if let Some(token) = cookie(&ask.headers, VISIT) {
                self.store.delete_visit(&visits::sha256(&token)).await?;
            }
            return Ok(redirect("/", &[set_cookie(VISIT, "", 0)]));
        }
        match port {
            Some(port) => self.proxy(request, port, host, client, via, &link).await,
            None if via == Via::Local || ask.uri.path().starts_with("/api/") => {
                let address = link.clone();
                let response = self.dashboard(request, client, link).await?;
                Ok(no_video(response, via, &address))
            }
            None if ask.method == Method::GET && ask.uri.path() == "/" => {
                Ok(self.remote.desktop().map_or_else(
                    || page(StatusCode::SERVICE_UNAVAILABLE, "Try again soon"),
                    |origin| desktop(&origin),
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
        app: Option<&str>,
        via: Via,
    ) -> Result<Response> {
        if self.signed_in(&request.headers, host).await? {
            return Ok(page(StatusCode::NOT_FOUND, "That app isn't running"));
        }
        self.sign_in(request, link, app, via)
    }

    async fn proxy(
        &self,
        request: Request<Body>,
        port: u16,
        host: &str,
        client: SocketAddr,
        via: Via,
        link: &Link,
    ) -> Result<Response> {
        let response = proxy(request, port, host, client).await?;
        Ok(no_video(response, via, link))
    }

    async fn dashboard(
        &self,
        mut request: Request<Body>,
        client: SocketAddr,
        link: Link,
    ) -> Result<Response> {
        request.extensions_mut().insert(Owner(link));
        request.extensions_mut().insert(ConnectInfo(client));
        self.dashboard
            .clone()
            .oneshot(request)
            .await
            .map_err(AppError::internal)
    }

    async fn signed_in(&self, headers: &HeaderMap, host: &str) -> Result<bool> {
        match cookie(headers, VISIT) {
            Some(token) => self.store.visit(&visits::sha256(&token), host).await,
            None => Ok(false),
        }
    }

    fn sign_in(&self, request: &Ask, link: &Link, app: Option<&str>, via: Via) -> Result<Response> {
        let wants_page = request.method == Method::GET
            && request
                .headers
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("text/html"));
        let Some(cloud_url) = self.remote.cloud_url().filter(|_| wants_page) else {
            return Ok(page(StatusCode::UNAUTHORIZED, "Sign in first"));
        };
        let secret = visits::random()?;
        let path = request
            .uri
            .path_and_query()
            .map_or("/", PathAndQuery::as_str);
        let path = if safe_path(path) { path } else { "/" };
        let mut url = format!(
            "{cloud_url}/open?server={}&nonce={}",
            link.server_id,
            visits::nonce(&secret)
        );
        if let Some(app) = app {
            url.push_str("&app=");
            url.push_str(app);
        }
        if via == Via::Local {
            url.push_str("&local=1");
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
        if !safe_path(path) || !self.remote.allows_visit(token, host, link, secret).await {
            return Ok(refused());
        }
        let visit = visits::random()?;
        let dashboard = host == link.address || host == format!("local.{}", link.address);
        let ttl = if dashboard {
            DASHBOARD_VISIT
        } else {
            APP_VISIT
        };
        self.store
            .save_visit(&visits::sha256(&visit), host, ttl)
            .await?;
        let cookies = [
            set_cookie(VISIT, &visit, ttl.as_secs()),
            set_cookie(LOGIN, "", 0),
        ];
        Ok(redirect(path, &cookies))
    }
}

fn no_video(response: Response, via: Via, link: &Link) -> Response {
    if via != Via::Relay || !is_video(response.headers()) {
        return response;
    }
    let text = format!(
        "Video can't be streamed through innatical Cloud.\n\n\
         At home, use https://local.{}, or allow this app on your home network.\n",
        link.address
    );
    (StatusCode::FORBIDDEN, text).into_response()
}

fn developer(ask: &Ask) -> bool {
    ask.uri.path().starts_with("/api/dev/")
        && ask
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|token| token.starts_with(crate::auth::DEV_TOKEN_PREFIX))
}

fn desktop(origin: &str) -> Response {
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>innatical Cloud</title>
<link rel="icon" href="{origin}/favicon.ico">
<link rel="stylesheet" href="{origin}/desktop/desktop.css" crossorigin>
<script type="module" src="{origin}/desktop/desktop.js"></script>
</head>
<body><div id="app"></div></body>
</html>
"#
    );
    let policy = format!(
        "default-src 'none'; script-src {origin}; style-src {origin}; font-src {origin}; \
         img-src {origin} 'self' data: blob:; media-src 'self' blob:; connect-src 'self'; \
         base-uri 'none'; form-action 'none'; \
         frame-ancestors 'none'"
    );
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8".to_owned()),
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::CACHE_CONTROL, "no-store".to_owned()),
        (header::REFERRER_POLICY, "no-referrer".to_owned()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (header::X_FRAME_OPTIONS, "DENY".to_owned()),
    ];
    (headers, html).into_response()
}

const SHORT_CLIP: u64 = 16 * 1024 * 1024;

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

async fn proxy(
    mut request: Request<Body>,
    port: u16,
    host: &str,
    client: SocketAddr,
) -> Result<Response> {
    let failed = |e: &dyn std::fmt::Display| AppError::Internal(format!("port {port}: {e}"));
    let upgrade = request.headers().get(header::UPGRADE).cloned();
    let upgrading = upgrade.is_some().then(|| hyper::upgrade::on(&mut request));

    let (mut parts, body) = request.into_parts();
    strip_hop(&mut parts.headers);
    strip_our_cookies(&mut parts.headers);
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

    let socket = timeout(CONNECT, TcpStream::connect(("127.0.0.1", port)))
        .await
        .map_err(|e| failed(&e))?
        .map_err(|e| failed(&e))?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
        .await
        .map_err(|e| failed(&e))?;
    tokio::spawn(connection.with_upgrades());
    let mut response = sender
        .send_request(Request::from_parts(parts, body))
        .await
        .map_err(|e| failed(&e))?;

    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let app = hyper::upgrade::on(&mut response);
        if let Some(visitor) = upgrading {
            tokio::spawn(async move {
                if let (Ok(app), Ok(visitor)) = tokio::join!(app, visitor) {
                    let mut app = TokioIo::new(app);
                    let mut visitor = TokioIo::new(visitor);
                    let _ = tokio::io::copy_bidirectional(&mut app, &mut visitor).await;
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
    fn our_cookies_never_reach_apps() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("a=1; __Host-innos_visit=secret; b=2"),
        );
        strip_our_cookies(&mut headers);
        assert_eq!(headers[header::COOKIE], "a=1; b=2");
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
    fn returns_only_to_safe_paths() {
        assert!(safe_path("/web/index.html?x=1&y=%20"));
        for bad in ["", "x", "//evil.example", "/\\evil", "/a;b", "/a b"] {
            assert!(!safe_path(bad), "{bad}");
        }
    }
}
