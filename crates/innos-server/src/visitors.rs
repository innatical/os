//! What the entry does with visitors before their service sees them.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use aws_lc_rs::{constant_time::verify_slices_are_equal, hmac};
use axum::body::Body;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::{BodyExt, Limited};
use hyper::{HeaderMap, Method, Request, Response, StatusCode, body::Body as HttpBody, header, header::{HeaderName, HeaderValue}};
use serde::{Deserialize, Serialize};

use crate::{
    deploy::{
        Spec,
        address,
        visitors::{Limit, SignIn, Visitors},
    },
    gate::{OURS, cookie, redirect, safe_path, set_cookie},
    mesh::Copy,
    node::Hosted,
    roles, visits,
};
use innos::{auth::ADMIN, error::Result, store::User};

pub const KEY: &str = "INNOS_SIGN_IN_KEY";
/// Who's signed in, for services with `sign_in`. Nobody else can send it.
pub const USER: &str = "x-innos-user";
const COOKIE: &str = "__Host-innos_in";
const COPY: &str = "innos_copy_";
const SIGN_IN: &str = "/_innos/sign-in";
const SIGN_OUT: &str = "/_innos/sign-out";
const ENTER: &str = "/_innos/enter";
const STAYS: u64 = 7 * 24 * 60 * 60;
const PASS: u64 = 60;
const KNOWN_FOR: Duration = Duration::from_secs(10);
const MAX_FORM: usize = 4 * 1024;
const MOST_BUCKETS: usize = 100_000;
const TRIES: u32 = 20;
const NOT_ALLOWED: &str = "Your account isn't allowed in here.";

#[derive(Default)]
pub struct Door {
    rules: RwLock<HashMap<String, Arc<Rules>>>,
    key: RwLock<Option<String>>,
    buckets: Mutex<HashMap<(String, IpAddr), Bucket>>,
    known: Mutex<HashMap<String, (Instant, Option<String>)>>,
}

#[derive(Debug, PartialEq)]
pub struct Rules {
    wanted: Visitors,
    project: Option<String>,
}

struct Bucket {
    left: f64,
    at: Instant,
}

impl Bucket {
    /// Takes one request, or says how long until there's one again.
    fn take(&mut self, limit: Limit, now: Instant) -> std::result::Result<(), Duration> {
        let most = f64::from(limit.requests);
        let rate = most / limit.per.as_secs_f64();
        self.left = (self.left + now.duration_since(self.at).as_secs_f64() * rate).min(most);
        self.at = now;
        if self.left < 1.0 {
            return Err(Duration::from_secs_f64((1.0 - self.left) / rate));
        }
        self.left -= 1.0;
        Ok(())
    }
}

/// People often have a whole /64 of IPv6 addresses to themselves.
fn one_visitor(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from(u128::from(ip) & (u128::MAX << 64))),
        ip => ip,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Proof {
    host: String,
    user: String,
    until: u64,
    /// Changes with the password, so a new one signs everyone out.
    print: String,
    #[serde(default)]
    pass: bool,
}

fn signed(key: &str, proof: &Proof) -> String {
    let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(proof).unwrap_or_default());
    format!("{body}.{}", seal(key, &body))
}

fn seal(key: &str, body: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes());
    URL_SAFE_NO_PAD.encode(hmac::sign(&key, format!("visitor {body}").as_bytes()))
}

fn opened(key: &str, sent: &str, host: &str, pass: bool, now: u64) -> Option<Proof> {
    let (body, seal_sent) = sent.split_once('.')?;
    verify_slices_are_equal(seal(key, body).as_bytes(), seal_sent.as_bytes()).ok()?;
    let proof: Proof = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).ok()?).ok()?;
    (proof.host == host && proof.pass == pass && proof.until > now).then_some(proof)
}

async fn print_of(server: &Hosted, user: &str) -> Result<String> {
    let hash = server.core.auth.store().password_of(user).await?.unwrap_or_default();
    Ok(URL_SAFE_NO_PAD.encode(&visits::sha256(&format!("visitor {hash}"))[..9]))
}

/// The leader makes the key that sign-ins at the entry are proved with. Deleting it signs everyone out.
pub async fn set_up(server: &Hosted) -> Result<()> {
    if server.vaults.server_secret(KEY).await?.is_none() {
        crate::offsite::set_secret(server, KEY, &visits::random()?).await?;
    }
    Ok(())
}

async fn may_enter(server: &Hosted, user: &User, wanted: &SignIn, project: Option<&str>) -> Result<bool> {
    let anyone = wanted.people.is_empty() && wanted.roles.is_empty();
    if anyone || user.role == ADMIN || wanted.people.contains(&user.username.to_lowercase()) {
        return Ok(true);
    }
    let held = roles::held(server.core.auth.store(), user).await?;
    Ok(held.iter().any(|grant| {
        let here = grant.project.as_deref().is_none_or(|in_project| Some(in_project) == project);
        here && wanted.roles.contains(&grant.role)
    }))
}

fn plain(status: StatusCode, text: &str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(text.to_owned()))
        .unwrap_or_default()
}

fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const STYLE: &str = "body{font:16px system-ui,sans-serif;margin:0;min-height:100vh;display:grid;place-items:center;\
background:#f5f5f7;color:#1d1d1f}main{width:min(320px,90vw)}h1{font-size:22px;margin:0 0 4px}p{margin:0 0 20px;color:#6e6e73}\
input,button,a.b{box-sizing:border-box;width:100%;font:inherit;padding:12px 14px;border-radius:12px;border:0;margin:0 0 10px}\
input{background:#fff;color:inherit}button{background:#1d1d1f;color:#fff}a.b{display:block;text-align:center;\
text-decoration:none;color:inherit;background:#e8e8ed}.e{color:#c4001a}\
@media(prefers-color-scheme:dark){body{background:#111;color:#f5f5f7}p{color:#98989d}input,a.b{background:#222}\
button{background:#f5f5f7;color:#111}}";

fn sign_in_page(host: &str, path: &str, cloud: Option<&str>, problem: Option<&str>) -> Response<Body> {
    let (host, path) = (escaped(host), escaped(path));
    let problem = problem.map(|text| format!("<p class=e>{}</p>", escaped(text))).unwrap_or_default();
    let cloud = cloud
        .map(|url| format!("<a class=b href=\"{}\">Sign in with innatical</a>", escaped(url)))
        .unwrap_or_default();
    let body = format!(
        "<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content=\"width=device-width\">\
<title>Sign in</title><style>{STYLE}</style><main><h1>Sign in</h1><p>{host} is only for people with an account.</p>{problem}\
<form method=post action=\"{SIGN_IN}\"><input type=hidden name=to value=\"{path}\">\
<input name=username placeholder=Username autocomplete=username autocapitalize=none autofocus required>\
<input name=password type=password placeholder=Password autocomplete=current-password required>\
<button>Sign in</button></form>{cloud}</main></html>"
    );
    Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::REFERRER_POLICY, "same-origin")
        .header(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        )
        .body(Body::from(body))
        .unwrap_or_default()
}

fn query(text: &str, name: &str) -> Option<String> {
    let found = form_urlencoded::parse(text.as_bytes()).find(|(key, _)| key == name);
    found.map(|(_, value)| value.into_owned())
}

fn safe(path: Option<String>) -> String {
    path.filter(|path| safe_path(path)).unwrap_or_else(|| "/".into())
}

pub fn copy_in(headers: &HeaderMap, service: &str) -> Option<Copy> {
    Copy::read(&cookie(headers, &format!("{COPY}{service}"))?)
}

pub fn copy_cookie(service: &str, copy: &Copy, secure: bool) -> Option<HeaderValue> {
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{COPY}{service}={copy}; Path=/; HttpOnly; SameSite=Lax{secure}")).ok()
}

/// Services never see the entry's own cookies.
pub fn drop_ours(headers: &mut HeaderMap) {
    let cookies: Vec<&str> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .map(str::trim)
        .collect();
    let ours = |pair: &str| pair.starts_with(OURS) || pair.starts_with(COPY);
    if !cookies.iter().any(|pair| ours(pair)) {
        return;
    }
    let left: Vec<&str> = cookies.into_iter().filter(|pair| !ours(pair)).collect();
    let left = HeaderValue::from_str(&left.join("; ")).ok().filter(|value| !value.is_empty());
    headers.remove(header::COOKIE);
    if let Some(left) = left {
        headers.insert(header::COOKIE, left);
    }
}

pub struct Visit<'a> {
    pub service: &'a str,
    pub host: &'a str,
    pub ip: IpAddr,
    pub secure: bool,
}

impl Rules {
    fn redirect(&self, host: &str, path: &str, query: Option<&str>) -> Option<Response<Body>> {
        let (to, rest) = match self.wanted.redirects.get(host) {
            Some(to) => {
                let whole = to.split_once("://").is_some_and(|(_, rest)| !rest.trim_end_matches('/').contains('/'));
                let kept = if whole { path } else { "" };
                (to.trim_end_matches('/').to_owned(), kept)
            }
            None => self.wanted.redirects.iter().find_map(|(from, to)| match from.strip_suffix("/*") {
                Some(under) => {
                    let rest = path.strip_prefix(under)?;
                    (rest.starts_with('/') || rest.is_empty()).then(|| match to.strip_suffix("/*") {
                        Some(to) => (to.to_owned(), rest),
                        None => (to.clone(), ""),
                    })
                }
                None => (from == path).then(|| (to.clone(), "")),
            })?,
        };
        let mut to = format!("{to}{rest}");
        if to.is_empty() || to.starts_with("//") {
            to = format!("/{}", to.trim_start_matches('/'));
        }
        if let Some(query) = query.filter(|_| !to.contains('?')) {
            to = format!("{to}?{query}");
        }
        Response::builder()
            .status(StatusCode::PERMANENT_REDIRECT)
            .header(header::LOCATION, to)
            .header(header::CACHE_CONTROL, "max-age=3600")
            .body(Body::empty())
            .ok()
    }

    pub fn sticky(&self) -> bool {
        self.wanted.sticky
    }

    pub fn finish(&self, headers: &mut HeaderMap) {
        for (name, value) in &self.wanted.headers {
            let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else {
                continue;
            };
            headers.remove(&name);
            if let Some(value) = HeaderValue::from_str(value).ok().filter(|value| !value.is_empty()) {
                headers.insert(name, value);
            }
        }
    }

    fn lets_in(&self, ip: IpAddr) -> bool {
        let listed = |nets: &[crate::cloudflare::Net]| nets.iter().any(|net| net.contains(ip));
        !listed(&self.wanted.block) && (self.wanted.allow.is_empty() || listed(&self.wanted.allow))
    }
}

impl Door {
    pub fn forget(&self, spec: &Spec) {
        let mut rules = self.rules.write().unwrap();
        rules.retain(|name, _| spec.services.get(name).is_some_and(|s| s.visitors.is_some()));
    }

    pub fn set(&self, spec: &Spec, key: Option<String>) {
        let mut rules = self.rules.write().unwrap();
        for (name, service) in &spec.services {
            let Some(wanted) = &service.visitors else {
                continue;
            };
            let project = spec.project_of(name).map(str::to_owned);
            let next = Rules { wanted: wanted.clone(), project };
            if rules.get(name).is_none_or(|now| **now != next) {
                rules.insert(name.clone(), Arc::new(next));
            }
        }
        *self.key.write().unwrap() = key;
    }

    pub fn rules(&self, service: &str) -> Option<Arc<Rules>> {
        self.rules.read().unwrap().get(service).cloned()
    }

    pub fn lets_in(&self, service: &str, ip: IpAddr) -> bool {
        self.rules(service).is_none_or(|rules| rules.lets_in(ip))
    }

    pub fn only_cloudflare(&self, service: &str) -> bool {
        self.rules(service).is_some_and(|rules| rules.wanted.cloudflare)
    }

    pub fn sends_proxy(&self, service: &str) -> bool {
        self.rules(service).is_some_and(|rules| rules.wanted.proxy)
    }

    fn within(&self, service: &str, ip: IpAddr, limit: Limit, now: Instant) -> std::result::Result<(), Duration> {
        let mut buckets = self.buckets.lock().unwrap();
        if buckets.len() >= MOST_BUCKETS {
            buckets.retain(|_, bucket| now.duration_since(bucket.at) < Duration::from_secs(60));
            if buckets.len() >= MOST_BUCKETS {
                buckets.clear();
            }
        }
        let full = Bucket { left: f64::from(limit.requests), at: now };
        buckets.entry((service.to_owned(), one_visitor(ip))).or_insert(full).take(limit, now)
    }

    /// Answers a visitor who doesn't get to the service. Whoever does is named in the request.
    pub async fn meet<B>(&self, server: &Hosted, rules: &Rules, visit: &Visit<'_>, request: &mut Request<B>) -> Option<Response<Body>>
    where
        B: HttpBody + Unpin,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        if !rules.lets_in(visit.ip) {
            return Some(plain(StatusCode::FORBIDDEN, "You can't open this from here."));
        }
        if let Some(limit) = rules.wanted.limit
            && let Err(wait) = self.within(visit.service, visit.ip, limit, Instant::now())
        {
            let mut response = plain(StatusCode::TOO_MANY_REQUESTS, "That's too many requests. Try again in a moment.");
            response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(wait.as_secs() + 1));
            return Some(response);
        }
        let path = request.uri().path().to_owned();
        if let Some(to) = rules.redirect(visit.host, &path, request.uri().query()) {
            return Some(to);
        }
        let wanted = rules.wanted.sign_in.as_ref()?;
        if !visit.secure {
            return Some(plain(StatusCode::FORBIDDEN, "This needs HTTPS, and its certificate isn't ready yet."));
        }
        let key = self.key.read().unwrap().clone();
        let Some(key) = key else {
            return Some(plain(StatusCode::SERVICE_UNAVAILABLE, "Signing in isn't ready yet. Try again in a moment."));
        };
        let found = async {
            match path.as_str() {
                SIGN_IN if request.method() == Method::POST => {
                    self.sign_in(server, rules, wanted, visit, &key, request).await.map(Some)
                }
                ENTER => {
                    let asked = request.uri().query().unwrap_or_default();
                    let pass = query(asked, "pass").and_then(|pass| opened(&key, &pass, visit.host, true, innos::now()));
                    let Some(proof) = pass else {
                        return Ok(Some(plain(StatusCode::FORBIDDEN, "This link has expired. Open the page again.")));
                    };
                    let stays = Proof { until: innos::now() + STAYS, pass: false, ..proof };
                    let to = safe(query(asked, "to"));
                    Ok(Some(redirect(&to, &[set_cookie(COOKIE, &signed(&key, &stays), STAYS)])))
                }
                SIGN_OUT => Ok(Some(redirect("/", &[set_cookie(COOKIE, "", 0)]))),
                _ => {
                    let sent = cookie(request.headers(), COOKIE);
                    let known = match &sent {
                        Some(sent) => self.known(server, rules, wanted, visit, &key, sent).await?,
                        None => None,
                    };
                    let Some(Some(name)) = known else {
                        let problem = known.map(|_| NOT_ALLOWED);
                        return Ok(Some(self.ask(server, visit, request, problem).await));
                    };
                    if let Ok(name) = HeaderValue::from_bytes(name.as_bytes()) {
                        request.headers_mut().insert(HeaderName::from_static(USER), name);
                    }
                    Ok::<_, innos::error::AppError>(None)
                }
            }
        };
        match found.await {
            Ok(answer) => answer,
            Err(error) => {
                tracing::warn!(%error, service = visit.service, "signing a visitor in");
                Some(plain(StatusCode::BAD_GATEWAY, "Signing in isn't working right now."))
            }
        }
    }

    /// Who sent a sign-in that still counts, without a name if they aren't allowed in.
    async fn known(&self, server: &Hosted, rules: &Rules, wanted: &SignIn, visit: &Visit<'_>, key: &str, sent: &str) -> Result<Option<Option<String>>> {
        let remembered = format!("{}\n{}\n{sent}", visit.service, visit.host);
        if let Some((at, name)) = self.known.lock().unwrap().get(&remembered)
            && at.elapsed() < KNOWN_FOR
        {
            return Ok(Some(name.clone()));
        }
        let Some(proof) = opened(key, sent, visit.host, false, innos::now()) else {
            return Ok(None);
        };
        let Some(user) = server.core.auth.store().user(&proof.user).await? else {
            return Ok(None);
        };
        if print_of(server, &user.id).await? != proof.print {
            return Ok(None);
        }
        let allowed = may_enter(server, &user, wanted, rules.project.as_deref()).await?;
        let name = allowed.then_some(user.username);
        let mut known = self.known.lock().unwrap();
        known.retain(|_, (at, _)| at.elapsed() < KNOWN_FOR);
        known.insert(remembered, (Instant::now(), name.clone()));
        Ok(Some(name))
    }

    async fn sign_in<B>(&self, server: &Hosted, rules: &Rules, wanted: &SignIn, visit: &Visit<'_>, key: &str, request: &mut Request<B>) -> Result<Response<Body>>
    where
        B: HttpBody + Unpin,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let sent = |name| request.headers().get(name).and_then(|value: &HeaderValue| value.to_str().ok());
        let ours = sent(header::HOST).map(|host| format!("https://{host}"));
        if ours.is_none() || sent(header::ORIGIN) != ours.as_deref() {
            return Ok(plain(StatusCode::FORBIDDEN, "Cross-site request refused"));
        }
        let Ok(body) = Limited::new(request.body_mut(), MAX_FORM).collect().await else {
            return Ok(plain(StatusCode::PAYLOAD_TOO_LARGE, "That's too long."));
        };
        let body = body.to_bytes();
        let form = String::from_utf8_lossy(&body);
        let to = safe(query(&form, "to"));
        let username = query(&form, "username").unwrap_or_default().trim().to_lowercase();
        let password = query(&form, "password").unwrap_or_default();
        let again = async |text: &str| {
            let cloud = cloud_way(server, visit.host, &to).await;
            sign_in_page(visit.host, &to, cloud.as_deref(), Some(text))
        };
        if server.core.limiter.check(format!("login:{}", one_visitor(visit.ip)), TRIES).is_err() {
            return Ok(again("That's too many tries. Wait a few minutes.").await);
        }
        let session = match username.chars().count() <= 64 && password.chars().count() <= 256 {
            true => server.core.auth.login(&username, password, None).await.ok(),
            false => None,
        };
        let user = match session {
            Some(session) => {
                let user = server.core.auth.user(&session).await?;
                server.core.auth.logout(&session).await?;
                user
            }
            None => None,
        };
        let Some(user) = user else {
            return Ok(again("That username or password isn't right.").await);
        };
        if !may_enter(server, &user, wanted, rules.project.as_deref()).await? {
            return Ok(again(NOT_ALLOWED).await);
        }
        let proof = Proof {
            host: visit.host.to_owned(),
            print: print_of(server, &user.id).await?,
            user: user.id,
            until: innos::now() + STAYS,
            pass: false,
        };
        Ok(redirect(&to, &[set_cookie(COOKIE, &signed(key, &proof), STAYS)]))
    }

    async fn ask<B>(&self, server: &Hosted, visit: &Visit<'_>, request: &Request<B>, problem: Option<&str>) -> Response<Body> {
        let accepts = request.headers().get(header::ACCEPT).and_then(|value| value.to_str().ok());
        let page = request.method() == Method::GET && accepts.is_some_and(|value| value.contains("text/html"));
        if !page {
            return plain(StatusCode::UNAUTHORIZED, "Sign in first");
        }
        let path = safe(request.uri().path_and_query().map(|path| path.as_str().to_owned()));
        let cloud = cloud_way(server, visit.host, &path).await;
        sign_in_page(visit.host, &path, cloud.as_deref(), problem)
    }
}

async fn cloud_way(server: &Hosted, host: &str, path: &str) -> Option<String> {
    let link = server.remote.accessible().await?;
    let to: String = form_urlencoded::byte_serialize(format!("{host}{path}").as_bytes()).collect();
    Some(format!("https://{}/api/visit?to={to}", link.address))
}

/// Sends someone who's signed in to the control panel on to a service that asked who they are.
pub async fn send_on(server: &Hosted, user: &User, to: &str) -> Result<Option<String>> {
    let (host, path) = address::split(to);
    let spec = server.cluster.deploy_reading().await.or_default();
    let asks = address::valid_host(host) && !host.contains('*') && spec.services.values().any(|service| {
        service.signs_in() && service.domains.iter().any(|domain| address::covers(address::host(domain), host))
    });
    let Some(key) = server.vaults.server_secret(KEY).await?.filter(|_| asks) else {
        return Ok(None);
    };
    let proof = Proof {
        host: host.to_owned(),
        print: print_of(server, &user.id).await?,
        user: user.id.clone(),
        until: innos::now() + PASS,
        pass: true,
    };
    let path = safe(Some(path.to_owned()));
    let path: String = form_urlencoded::byte_serialize(path.as_bytes()).collect();
    Ok(Some(format!("https://{host}{ENTER}?pass={}&to={path}", signed(&key, &proof))))
}

/// Version 2 of the PROXY protocol: who's connecting, before anything they send. Every datagram has its own.
pub fn proxy_header(from: SocketAddr, to: SocketAddr, udp: bool) -> Vec<u8> {
    let mut header = b"\r\n\r\n\0\r\nQUIT\n\x21".to_vec();
    let (source, target) = (from.ip().to_canonical(), to.ip().to_canonical());
    let kind = if udp { 2 } else { 1 };
    match (source, target) {
        (IpAddr::V4(source), IpAddr::V4(target)) => {
            header.extend([0x10 | kind, 0, 12]);
            header.extend(source.octets());
            header.extend(target.octets());
        }
        (source, target) => {
            let six = |ip| match ip {
                IpAddr::V4(ip) => ip.to_ipv6_mapped(),
                IpAddr::V6(ip) => ip,
            };
            header.extend([0x20 | kind, 0, 36]);
            header.extend(six(source).octets());
            header.extend(six(target).octets());
        }
    }
    header.extend(from.port().to_be_bytes());
    header.extend(to.port().to_be_bytes());
    header
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn rules(redirects: &[(&str, &str)]) -> Rules {
        let redirects = redirects.iter().map(|(a, b)| ((*a).into(), (*b).into())).collect();
        Rules { wanted: Visitors { redirects, ..Visitors::default() }, project: None }
    }

    #[test]
    fn redirects_keep_the_rest_of_the_address() {
        let rules = rules(&[
            ("/old", "/new"),
            ("/docs/*", "https://docs.example.com/*"),
            ("/gone/*", "/"),
            ("/up/*", "/*"),
            ("www.example.com", "https://example.com"),
        ]);
        let to = |host: &str, path: &str, query: Option<&str>| {
            let found = rules.redirect(host, path, query)?;
            Some(found.headers()[header::LOCATION].to_str().unwrap().to_owned())
        };
        let on = |path: &str| to("example.com", path, None);
        assert_eq!(on("/old").as_deref(), Some("/new"));
        assert_eq!(on("/older"), None);
        assert_eq!(on("/docs/a/b").as_deref(), Some("https://docs.example.com/a/b"));
        assert_eq!(on("/docs").as_deref(), Some("https://docs.example.com"));
        assert_eq!(on("/docsy"), None);
        assert_eq!(on("/gone/x").as_deref(), Some("/"));
        assert_eq!(on("/up//evil.com").as_deref(), Some("/evil.com"), "it can't be sent to another site");
        assert_eq!(to("example.com", "/old", Some("a=1")).as_deref(), Some("/new?a=1"));
        assert_eq!(to("www.example.com", "/x", Some("a=1")).as_deref(), Some("https://example.com/x?a=1"));
    }

    #[test]
    fn each_visitor_has_their_own_limit() {
        let door = Door::default();
        let limit = Limit { requests: 2, per: Duration::from_secs(10) };
        let now = Instant::now();
        let ask = |ip: &str, after: u64| {
            door.within("web", ip.parse().unwrap(), limit, now + Duration::from_secs(after)).map_err(|wait| wait.as_secs())
        };
        assert_eq!((ask("1.1.1.1", 0), ask("1.1.1.1", 0)), (Ok(()), Ok(())));
        assert_eq!(ask("1.1.1.1", 0), Err(5));
        assert_eq!(ask("1.1.1.2", 0), Ok(()));
        assert_eq!(ask("1.1.1.1", 5), Ok(()));
        assert_eq!(ask("1.1.1.1", 5), Err(5));
        assert_eq!((ask("2001:db8::1", 0), ask("2001:db8::2", 0)), (Ok(()), Ok(())));
        assert!(ask("2001:db8::3", 0).is_err(), "one /64 is one visitor");
    }

    #[test]
    fn a_proof_only_works_where_and_how_it_was_made() {
        let proof = Proof { host: "a.com".into(), user: "u".into(), until: 100, print: "p".into(), pass: false };
        let sent = signed("key", &proof);
        assert_eq!(opened("key", &sent, "a.com", false, 99).unwrap().user, "u");
        assert!(opened("key", &sent, "a.com", false, 100).is_none());
        assert!(opened("key", &sent, "b.com", false, 99).is_none());
        assert!(opened("key", &sent, "a.com", true, 99).is_none());
        assert!(opened("other", &sent, "a.com", false, 99).is_none());
        let (body, seal) = sent.split_once('.').unwrap();
        let other = signed("key", &Proof { user: "admin".into(), ..proof });
        assert!(opened("key", &format!("{}.{seal}", other.split_once('.').unwrap().0), "a.com", false, 99).is_none());
        assert!(!body.is_empty());
    }

    #[test]
    fn services_dont_see_our_cookies() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_static("a=1; __Host-innos_in=secret; b=2"));
        drop_ours(&mut headers);
        assert_eq!(headers[header::COOKIE], "a=1; b=2");
        headers.insert(header::COOKIE, HeaderValue::from_static("a=1; innos_copy_web=1f-0123456789ab"));
        let copy = copy_in(&headers, "web").unwrap();
        assert!(copy_in(&headers, "api").is_none());
        let sent = copy_cookie("web", &copy, true).unwrap();
        assert_eq!(sent, "innos_copy_web=1f-0123456789ab; Path=/; HttpOnly; SameSite=Lax; Secure");
        drop_ours(&mut headers);
        assert_eq!(headers[header::COOKIE], "a=1");
        headers.insert(header::COOKIE, HeaderValue::from_static("__Host-innos_in=secret"));
        drop_ours(&mut headers);
        assert!(!headers.contains_key(header::COOKIE));
    }

    #[test]
    fn headers_are_set_and_taken_off() {
        let headers = BTreeMap::from([("server".to_owned(), String::new()), ("x-frame-options".to_owned(), "DENY".to_owned())]);
        let rules = Rules { wanted: Visitors { headers, ..Visitors::default() }, project: None };
        let mut answer = HeaderMap::new();
        answer.insert(header::SERVER, HeaderValue::from_static("acme"));
        rules.finish(&mut answer);
        assert_eq!(answer.len(), 1);
        assert_eq!(answer["x-frame-options"], "DENY");
    }

    #[test]
    fn says_who_connects() {
        let told = |udp| proxy_header("203.0.113.7:4000".parse().unwrap(), "[::ffff:10.0.0.1]:25565".parse().unwrap(), udp);
        let header = told(false);
        assert_eq!(told(true)[12..16], [0x21, 0x12, 0, 12]);
        assert_eq!(&header[12..16], [0x21, 0x11, 0, 12]);
        assert_eq!(&header[16..24], [203, 0, 113, 7, 10, 0, 0, 1]);
        assert_eq!(&header[24..], [4000_u16.to_be_bytes(), 25565_u16.to_be_bytes()].concat());
        assert_eq!(proxy_header("[2001:db8::1]:1".parse().unwrap(), "[2001:db8::2]:2".parse().unwrap(), false).len(), 52);
        assert!(sign_in_page("a.com", "/\"><script>", None, None).status() == StatusCode::UNAUTHORIZED);
    }
}
