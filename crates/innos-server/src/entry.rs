use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use crate::node::{Hosted, Node};
use axum::body::Body;
use http_body_util::{BodyExt, Limited};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode, Uri, Version,
    body::Incoming,
    client,
    header::{self, HeaderName, HeaderValue},
    server::conn::{http1, http2},
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use instant_acme::{
    Account, AuthorizationStatus, ChallengeType, Identifier, LetsEncrypt, NewAccount, NewOrder,
    OrderStatus, RetryPolicy,
};
use rustls::{
    ServerConfig,
    crypto::aws_lc_rs,
    server::{Acceptor, ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde::Serialize;
use socket2::{Domain, Socket, Type};
use tokio::{net::{TcpListener, TcpStream}, task::JoinHandle, time::sleep};
use tokio_rustls::TlsAcceptor;

use crate::{
    cluster::{Certificate, Keys, TRAFFIC_KEY, TrafficChange, TrafficState, certificate_context},
    certificates,
    deploy::{Spec, address, rollout::Split},
    dns,
    identity::Published,
    mesh,
    traces::{Asked, Tracer},
    visitors::{self, Door, Visit},
};
use innos::error::{AppError, Result};

pub const INTERNAL: u16 = 7180;
pub const CLOUDFLARED: &str = "cloudflare/cloudflared:2025.11.1@sha256:89ee50efb1e9cb2ae30281a8a404fed95eb8f02f0a972617526f8c5b417acae2";
const TUNNEL: &str = "innos-cloudflared";
const TOKEN_PATH: &str = "/etc/cloudflared/token";
const NONROOT: u32 = 65532;
pub(crate) const TUNNEL_LABEL: &str = "innos.tunnel";
pub(crate) const PROJECT_TUNNEL_LABEL: &str = "innos.tunnel.project";
const EVERY: Duration = Duration::from_secs(5);
const CHALLENGE: &str = "/.well-known/acme-challenge/";
const RENEW_WITHIN: u64 = 30 * 24 * 60 * 60;
const RETRY_AFTER: Duration = Duration::from_secs(60 * 60);
const RETRY_UNASKED: Duration = Duration::from_secs(60);
const ARRIVED: &str = "innos";
const LOOK_EVERY: Duration = Duration::from_secs(30);
const LOOK_FOR: Duration = Duration::from_secs(3);
const RECORDS_SETTLE: Duration = Duration::from_secs(60);
const ISSUE_TIMEOUT: Duration = Duration::from_secs(3 * 60);
const FIRST_WORDS: Duration = Duration::from_secs(10);
const FIRST_REQUEST: Duration = Duration::from_secs(30);
const MAX_HELLO: usize = 32 * 1024;
const PING_EVERY: Duration = Duration::from_secs(20);
const MAX_STREAMS: u32 = 128;
const MAX_RESETS: usize = 20;
const MAX_HEADERS: u32 = 64 * 1024;
const KEPT_OPEN: usize = 16;
const RATE_OVER: Duration = Duration::from_secs(60);
const PREFERRED: [u16; 6] = [80, 8080, 3000, 8000, 5000, 443];

#[derive(Clone, Debug, Default, Serialize)]
pub struct Issuing {
    pub state: &'static str,
    pub error: Option<String>,
    pub at: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct Route {
    service: String,
    port: Option<u16>,
    server: Option<u64>,
    h2c: bool,
    sealed: bool,
    next: Option<(Split, Option<u16>)>,
}

impl Route {
    fn for_visitor(mut self, visitor: IpAddr) -> Self {
        if let Some((split, port)) = self.next.take()
            && split.takes(&self.service, visitor)
        {
            self.service = split.next;
            self.port = port;
        }
        self
    }
}

type Paths = BTreeMap<String, Route>;

type Hits = Mutex<HashMap<String, VecDeque<(Instant, u32)>>>;

#[derive(Clone, Copy, Debug)]
struct Failed {
    again: Instant,
    look: Instant,
    arrives: bool,
}

#[derive(Default)]
pub struct Front {
    routes: RwLock<BTreeMap<String, Paths>>,
    certs: RwLock<HashMap<String, (u64, Arc<CertifiedKey>)>>,
    turns: Mutex<HashMap<String, Arc<AtomicUsize>>>,
    hits: Hits,
    failures: Hits,
    problem: RwLock<Option<String>>,
    listening: AtomicBool,
    issuing: Mutex<BTreeMap<String, Issuing>>,
    failed: Mutex<HashMap<String, Failed>>,
    pointed: Mutex<HashMap<String, Instant>>,
    busy: AtomicBool,
    cloudflare: Arc<crate::cloudflare::Ranges>,
    pub door: Door,
    pub own: RwLock<BTreeMap<String, certificates::Own>>,
    identity: RwLock<Option<Published>>,
    pub traces: Tracer,
}

impl std::fmt::Debug for Front {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Front")
    }
}

#[derive(Serialize)]
pub struct Status {
    pub entry: bool,
    pub listening: bool,
    pub problem: Option<String>,
    pub tunnel: bool,
}

impl Front {
    pub fn issuing(&self) -> BTreeMap<String, Issuing> {
        self.issuing.lock().unwrap().clone()
    }

    pub fn retry(&self) {
        self.failed.lock().unwrap().clear();
    }

    fn due_a_look(&self, domains: &[String], now: Instant) -> Vec<String> {
        let mut failed = self.failed.lock().unwrap();
        failed.retain(|domain, _| domains.contains(domain));
        failed
            .iter()
            .filter(|(domain, f)| !domain.starts_with("*.") && now >= f.look && now < f.again)
            .map(|(domain, _)| domain.clone())
            .collect()
    }

    fn looked<'a>(&self, found: impl Iterator<Item = (&'a String, bool)>, now: Instant) {
        let mut failed = self.failed.lock().unwrap();
        for (domain, arrives) in found {
            let Some(last) = failed.get_mut(domain) else { continue };
            if arrives && !last.arrives {
                last.again = now;
            }
            last.arrives |= arrives;
            last.look = now + LOOK_EVERY;
        }
    }

    fn gave_up(&self, domain: &str, arrived: bool, wait: Duration, now: Instant) {
        let mut failed = self.failed.lock().unwrap();
        let arrives = arrived || failed.get(domain).is_some_and(|last| last.arrives);
        let next = Failed { again: now + wait, look: now + LOOK_EVERY, arrives };
        failed.insert(domain.to_owned(), next);
    }

    fn note(&self, domain: &str, state: &'static str, error: Option<String>) {
        let old = self.issuing.lock().unwrap().insert(
            domain.to_owned(),
            Issuing {
                state,
                error: error.clone(),
                at: innos::now(),
            },
        );
        if old.is_none_or(|old| old.state != state || old.error != error) {
            innos::changes::emit(&["deploy", "sites", "entry"]);
        }
    }

    fn set_problem(&self, problem: Option<String>) {
        let mut held = self.problem.write().unwrap();
        if *held != problem {
            *held = problem;
            innos::changes::emit(&["deploy", "sites", "entry"]);
        }
    }

    fn turn(&self, service: &str) -> Arc<AtomicUsize> {
        self.turns
            .lock()
            .unwrap()
            .entry(service.to_owned())
            .or_default()
            .clone()
    }

    fn hit(&self, service: &str, now: Instant) {
        count(&self.hits, service, now);
    }

    fn fail(&self, service: &str, now: Instant) {
        count(&self.failures, service, now);
    }

    /// Requests and failures from the last `within`, still as a rate over the usual time.
    pub fn answers(&self, service: &str, within: Duration) -> (f64, f64) {
        let now = Instant::now();
        let over = within.min(RATE_OVER);
        (rate_at(&self.hits, service, over, now), rate_at(&self.failures, service, over, now))
    }

    fn cert(&self, host: &str) -> Option<Arc<CertifiedKey>> {
        let own = self.own.read().unwrap();
        if let Some(key) = by_host(host, |name| own.get(name)).and_then(|own| own.key.clone()) {
            return Some(key);
        }
        let certs = self.certs.read().unwrap();
        by_host(host, |name| certs.get(name)).map(|(_, key)| key.clone())
    }

    fn has_cert(&self, host: &str) -> bool {
        self.cert(host).is_some()
    }

    fn route(&self, host: &str, path: &str) -> std::result::Result<Route, StatusCode> {
        let routes = self.routes.read().unwrap();
        let paths = by_host(host, |name| routes.get(name)).ok_or(StatusCode::NOT_FOUND)?;
        if paths.len() == 1
            && let Some(only) = paths.get("")
        {
            return Ok(only.clone());
        }
        let clean = address::clean(path).ok_or(StatusCode::BAD_REQUEST)?;
        address::longest(paths, &clean)
            .cloned()
            .ok_or(StatusCode::NOT_FOUND)
    }

    /// The service that does the encryption for a host itself. Its wildcards go as deep as they need to.
    fn sealed(&self, host: &str) -> Option<Route> {
        let routes = self.routes.read().unwrap();
        let whole = |paths: &Paths| paths.get("").filter(|route| route.sealed).cloned();
        if let Some(paths) = by_host(host, |name| routes.get(name)) {
            return whole(paths);
        }
        let above = std::iter::successors(Some(host), |name| name.split_once('.').map(|(_, rest)| rest));
        above.skip(1).find_map(|name| routes.get(&format!("*.{name}")).and_then(whole))
    }

    fn knows(&self, host: &str) -> bool {
        let routed = by_host(host, |name| self.routes.read().unwrap().contains_key(name).then_some(&())).is_some();
        routed
            || self.sealed(host).is_some()
            || self.identity.read().unwrap().as_ref().is_some_and(|identity| identity.domain == host)
    }

    /// Whether someone gets an answer at all. Anyone who only has the address of the server doesn't.
    fn meets(&self, kind: Kind, peer: IpAddr, host: Option<&str>, path: &str) -> bool {
        if kind == Kind::Tunnel {
            return true;
        }
        let Some(host) = host.filter(|host| self.knows(host)) else {
            return false;
        };
        match self.route(host, path) {
            Ok(route) => !self.door.only_cloudflare(&route.service) || self.cloudflare.contains(peer),
            Err(_) => true,
        }
    }

    pub(crate) fn point(&self, hosts: &BTreeSet<String>) {
        let mut pointed = self.pointed.lock().unwrap();
        pointed.retain(|host, _| hosts.contains(host));
        for host in hosts {
            pointed.entry(host.clone()).or_insert_with(Instant::now);
        }
    }

    fn has_settled(&self, host: &str) -> bool {
        let pointed = self.pointed.lock().unwrap();
        pointed
            .get(host)
            .is_some_and(|since| since.elapsed() >= RECORDS_SETTLE)
    }
}

fn count(hits: &Hits, service: &str, now: Instant) {
    let mut hits = hits.lock().unwrap();
    if !hits.contains_key(service) {
        hits.insert(service.to_owned(), VecDeque::new());
    }
    let seen = hits.get_mut(service).unwrap();
    match seen.back_mut() {
        Some((since, count)) if now.duration_since(*since) < Duration::from_secs(1) => {
            *count = count.saturating_add(1);
        }
        _ => seen.push_back((now, 1)),
    }
    while seen.front().is_some_and(|(at, _)| now.duration_since(*at) > RATE_OVER) {
        seen.pop_front();
    }
}

fn rate_at(hits: &Hits, service: &str, within: Duration, now: Instant) -> f64 {
    let hits = hits.lock().unwrap();
    let recent = hits.get(service).into_iter().flatten();
    let count: u32 = recent
        .filter(|(at, _)| now.duration_since(*at) <= within)
        .map(|(_, count)| *count)
        .fold(0, u32::saturating_add);
    f64::from(count) / RATE_OVER.as_secs_f64()
}

fn by_host<'a, T>(host: &str, get: impl Fn(&str) -> Option<&'a T>) -> Option<&'a T> {
    get(host).or_else(|| get(&address::wildcard_for(host)?))
}

pub async fn status(server: &Hosted) -> Status {
    let me = server.cluster.me().await;
    let traffic = server.cluster.traffic_state().await.unwrap_or_default();
    let entry = me.is_some_and(|me| traffic.entries.contains_key(&me));
    let front = &server.deployer.front;
    let problem = front.problem.read().unwrap().clone();
    let tunnel = entry && tunnel_running(server).await;
    Status {
        entry,
        listening: front.listening.load(Ordering::Relaxed),
        problem,
        tunnel,
    }
}

struct Resolver(Arc<Front>);

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Resolver")
    }
}

impl ResolvesServerCert for Resolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.0.cert(&hello.server_name()?.to_ascii_lowercase())
    }
}

pub fn tls_config(front: Arc<Front>) -> Arc<ServerConfig> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS is available")
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Resolver(front)));
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Arc::new(config)
}

pub(crate) fn certified(chain: &str, key: &str) -> Option<Arc<CertifiedKey>> {
    let chain = CertificateDer::pem_slice_iter(chain.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).ok()?;
    CertifiedKey::from_der(chain, key, &aws_lc_rs::default_provider())
        .ok()
        .map(Arc::new)
}

fn port_for(ports: Option<&Vec<u16>>) -> Option<u16> {
    let ports = ports?;
    PREFERRED
        .iter()
        .find(|p| ports.contains(p))
        .copied()
        .or_else(|| ports.first().copied())
}

#[derive(Default)]
struct Listeners {
    public: Vec<JoinHandle<()>>,
    internal: Option<JoinHandle<()>>,
    ports: crate::public::Ports,
}

impl Drop for Listeners {
    fn drop(&mut self) {
        for task in self.public.drain(..) {
            task.abort();
        }
        if let Some(task) = self.internal.take() {
            task.abort();
        }
    }
}

fn ports() -> (u16, u16) {
    let read = |name: &str, default: u16| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    (read("INNOS_ENTRY_HTTP", 80), read("INNOS_ENTRY_HTTPS", 443))
}

pub async fn keep_entry(server: Node) {
    let front = server.deployer.front.clone();
    let watched = front.clone();
    tokio::spawn(crate::cloudflare::keep_fresh(
        front.cloudflare.clone(),
        server.cloud.http().clone(),
        server.data_dir.join("cloudflare-ips.json"),
        move || watched.listening.load(Ordering::Relaxed),
    ));
    tokio::spawn(crate::project_tunnels::keep(server.clone()));
    tokio::spawn(dns::keep(server.clone()));
    let mut listeners = Listeners::default();
    loop {
        if let Err(error) = tick(&server, &front, &mut listeners).await {
            tracing::warn!(%error, "keeping the entry");
        }
        sleep(EVERY).await;
    }
}

async fn tick(server: &Node, front: &Arc<Front>, listeners: &mut Listeners) -> Result<()> {
    let Some(traffic) = server.cluster.traffic_state().await else {
        return Ok(());
    };
    let keys = traffic_keys(server).await.unwrap_or_default();
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let reading = server.cluster.read_deploy(&state);
    let spec = reading.or_default();
    let mut routes: BTreeMap<String, Paths> = BTreeMap::new();
    for (domain, site) in &traffic.sites {
        let route = Route {
            service: site.service.clone(),
            port: Some(site.port),
            server: Some(site.server),
            h2c: false,
            sealed: false,
            next: None,
        };
        let paths = routes.entry(domain.clone()).or_default();
        paths.insert(String::new(), route);
    }
    for (domain, service) in spec.routes() {
        let port_of = |service: &str| {
            let declared = spec.services.get(service).and_then(|a| a.port());
            declared.or_else(|| port_for(state.ports.get(service)))
        };
        let h2c = spec.services.get(&service).is_some_and(|a| a.h2c);
        let sealed = spec.services.get(&service).is_some_and(|a| a.sealed);
        let split = spec.rollouts.splits.get(&service).cloned();
        let route = Route {
            port: port_of(&service),
            next: split.map(|split| (split.clone(), port_of(&split.next))),
            service,
            server: None,
            h2c,
            sealed,
        };
        let (host, path) = address::split(&domain);
        let paths = routes.entry(host.to_owned()).or_default();
        paths.insert(path.to_owned(), route);
    }
    let domains: Vec<String> = routes
        .keys()
        .filter(|host| spec.tunnel_for(host).is_none() && !spec.brings_certificate(host) && !spec.is_sealed(host))
        .chain(&spec.identity)
        .cloned()
        .collect();
    let readable = !matches!(reading, crate::deploy::Reading::Unreadable);
    if readable {
        let key = match spec.signs_in() {
            true => server.vaults.server_secret(visitors::KEY).await.ok().flatten(),
            false => None,
        };
        front.door.set(&spec, key);
        front.traces.set(spec.traces.as_ref());
        let had = front.identity.read().unwrap().clone();
        let identity = crate::identity::published(server, &spec, had.as_ref()).await;
        *front.identity.write().unwrap() = identity;
        let before = front.own.read().unwrap().clone();
        let own = certificates::load(server, &spec, &before).await;
        *front.own.write().unwrap() = own.clone();
        let warned = !own.is_empty() || !before.is_empty();
        if warned && server.cluster.leading().await {
            certificates::warn(server, &own).await;
        }
    }
    *front.routes.write().unwrap() = routes;
    refresh_certs(front, &traffic, &keys);

    let me = server.cluster.me().await;
    let role = me.and_then(|me| traffic.entries.get(&me).copied());
    let public = role.is_some_and(|r| r.ports);
    if public && listeners.public.is_empty() {
        let (http, https) = ports();
        match (listen(http), listen_with(https, true)) {
            (Ok(plain), Ok(secure)) => {
                listeners.public.push(tokio::spawn(accept(
                    server.clone(),
                    front.clone(),
                    plain,
                    Kind::Plain,
                )));
                listeners.public.push(tokio::spawn(accept(
                    server.clone(),
                    front.clone(),
                    secure,
                    Kind::Secure,
                )));
                front.listening.store(true, Ordering::Relaxed);
                front.set_problem(None);
            }
            (plain, secure) => {
                let error = plain.err().or(secure.err()).map(|e| e.kind());
                front.set_problem(Some(
                    match error {
                        Some(std::io::ErrorKind::AddrInUse) => "port_in_use",
                        Some(std::io::ErrorKind::PermissionDenied) => "port_denied",
                        _ => "port_failed",
                    }
                    .to_owned(),
                ));
            }
        }
    } else if !public && !listeners.public.is_empty() {
        for task in listeners.public.drain(..) {
            task.abort();
        }
        front.listening.store(false, Ordering::Relaxed);
    }
    if !public {
        front.set_problem(None);
    }
    if readable {
        listeners.ports.tick(server, &spec, public).await;
        front.door.forget(&spec);
    }

    let tunnel = role.and(traffic.tunnel.clone());
    let tunneled =
        tunnel.is_some() || (role.is_some() && spec.services.values().any(|s| s.tunnel.is_some()));
    if tunneled && listeners.internal.is_none() {
        let listener = TcpListener::bind(("127.0.0.1", INTERNAL)).await?;
        listeners.internal = Some(tokio::spawn(accept(
            server.clone(),
            front.clone(),
            listener,
            Kind::Tunnel,
        )));
    } else if !tunneled && let Some(task) = listeners.internal.take() {
        task.abort();
    }
    match &tunnel {
        None => keep_tunnel(server, None).await,
        Some(tunnel) => match keys.open("tunnel", &tunnel.token) {
            Some(token) => keep_tunnel(server, Some(&token)).await,
            None => tracing::debug!("waiting for the server vault to open the tunnel token"),
        },
    }

    if server.cluster.leading().await && !front.busy.swap(true, Ordering::SeqCst) {
        let server = server.clone();
        let front = front.clone();
        let certifying = traffic.entries.values().any(|e| e.ports);
        tokio::spawn(async move {
            let _busy = Busy(front.clone());
            if let Err(error) = reseal(&server).await {
                tracing::warn!(%error, "sealing the cluster's traffic secrets");
            }
            if certifying {
                certify(&server, &front, &spec, &domains).await;
            }
        });
    }
    Ok(())
}

struct Busy(Arc<Front>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::SeqCst);
    }
}

pub(crate) async fn traffic_keys(server: &Hosted) -> Option<Keys> {
    match server.vaults.server_secrets(TRAFFIC_KEY).await {
        Ok(found) => {
            let mut values = Vec::new();
            for (id, value) in found {
                if server.cluster.committed("secrets", &id).await {
                    values.push(value);
                }
            }
            Some(Keys::new(&values))
        }
        Err(error) => {
            tracing::debug!(%error, "the traffic key isn't available yet");
            None
        }
    }
}

pub(crate) async fn seal_tunnel(server: &Hosted, token: String) -> String {
    let keys = traffic_keys(server).await.unwrap_or_default();
    keys.seal_if(server.cluster.seal_traffic().await, "tunnel", token)
}

async fn reseal(server: &Hosted) -> Result<()> {
    let Some(keys) = traffic_keys(server).await else {
        return Ok(());
    };
    let seal = server.cluster.seal_traffic().await;
    let traffic = server.cluster.traffic_state().await.unwrap_or_default();
    let missing = server.vaults.server_secrets(TRAFFIC_KEY).await?.is_empty();
    if seal && missing && traffic.has_secrets() && !traffic.is_sealed() {
        server
            .vaults
            .set_secret_in(innos::vault::SERVER, "", TRAFFIC_KEY, &Keys::random())
            .await?;
        return Ok(());
    }
    for change in traffic.resealed(&keys, seal) {
        server.cluster.traffic_change(change).await?;
    }
    Ok(())
}

fn refresh_certs(front: &Front, traffic: &TrafficState, keys: &Keys) {
    let mut certs = front.certs.write().unwrap();
    certs.retain(|domain, _| traffic.certificates.contains_key(domain));
    for (domain, certificate) in &traffic.certificates {
        if certs
            .get(domain)
            .is_some_and(|(issued, _)| *issued == certificate.issued_at)
        {
            continue;
        }
        let opened = keys.open(&certificate_context(domain), &certificate.key);
        if let Some(key) = opened.and_then(|key| certified(&certificate.chain, &key)) {
            certs.insert(domain.clone(), (certificate.issued_at, key));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plain,
    Secure,
    Tunnel,
}

pub(crate) fn listen(port: u16) -> std::io::Result<TcpListener> {
    listen_with(port, false)
}

/// With `shared`, the control panel can have the same port on the tailnet address.
pub(crate) fn listen_with(port: u16, shared: bool) -> std::io::Result<TcpListener> {
    let bind = |domain, address: SocketAddr| {
        let socket = Socket::new(domain, Type::STREAM, None)?;
        if domain == Domain::IPV6 {
            socket.set_only_v6(false)?;
        }
        socket.set_reuse_address(true)?;
        socket.set_reuse_port(shared)?;
        socket.set_nonblocking(true)?;
        socket.bind(&address.into())?;
        socket.listen(1024)?;
        TcpListener::from_std(socket.into())
    };
    match bind(Domain::IPV6, (Ipv6Addr::UNSPECIFIED, port).into()) {
        Err(error) if !matches!(error.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied) => {
            bind(Domain::IPV4, (Ipv4Addr::UNSPECIFIED, port).into())
        }
        bound => bound,
    }
}

async fn accept(server: Node, front: Arc<Front>, listener: TcpListener, kind: Kind) {
    let acceptor = TlsAcceptor::from(tls_config(front.clone()));
    loop {
        let Ok((socket, client)) = listener.accept().await else {
            sleep(Duration::from_millis(50)).await;
            continue;
        };
        let (server, front, acceptor) = (server.clone(), front.clone(), acceptor.clone());
        tokio::spawn(async move {
            if kind == Kind::Secure {
                let Ok(Some(name)) = tokio::time::timeout(FIRST_WORDS, asked_for(&socket)).await else {
                    return;
                };
                if let Some(route) = front.sealed(&name) {
                    pass_on(&server, &front, &route, socket, client).await;
                    return;
                }
                if !front.knows(&name) {
                    return;
                }
                let Ok(Ok(stream)) =
                    tokio::time::timeout(FIRST_WORDS, acceptor.accept(socket)).await
                else {
                    return;
                };
                if stream.get_ref().1.alpn_protocol() == Some(&b"h2"[..]) {
                    serve_http2(server, front, stream, client, kind).await;
                } else {
                    serve(server, front, stream, client, kind).await;
                }
            } else {
                serve(server, front, socket, client, kind).await;
            }
        });
    }
}

/// The host a visitor names before the encryption starts, without taking anything off the connection.
async fn asked_for(socket: &TcpStream) -> Option<String> {
    let mut seen = vec![0; MAX_HELLO];
    let mut had = 0;
    loop {
        let length = socket.peek(&mut seen).await.ok()?;
        if length == 0 {
            return None;
        }
        if length > had {
            had = length;
            let mut acceptor = Acceptor::default();
            let mut rest = &seen[..length];
            while !rest.is_empty() {
                acceptor.read_tls(&mut rest).ok()?;
                if let Some(accepted) = acceptor.accept().ok()? {
                    return accepted.client_hello().server_name().map(str::to_ascii_lowercase);
                }
            }
        }
        if length == seen.len() {
            return None;
        }
        sleep(Duration::from_millis(5)).await;
    }
}

async fn pass_on(server: &Hosted, front: &Front, route: &Route, mut socket: TcpStream, client: SocketAddr) {
    let service = &route.service;
    let (Some(port), true) = (route.port, front.door.lets_in(service, client.ip())) else {
        return;
    };
    let first = match (front.door.sends_proxy(service), socket.local_addr()) {
        (true, Ok(here)) => visitors::proxy_header(client, here, false),
        _ => Vec::new(),
    };
    crate::public::keep_open(&socket);
    front.hit(service, Instant::now());
    let turn = front.turn(service);
    if let Err(error) = mesh::pass(server, service, port, &mut socket, &turn, &first).await {
        tracing::debug!(%error, service, "a connection with its own encryption");
    }
}

/// One visitor's open connections to services.
#[derive(Default)]
struct Upstreams {
    http1: Mutex<HashMap<String, Vec<client::conn::http1::SendRequest<Body>>>>,
    http2: Mutex<HashMap<String, client::conn::http2::SendRequest<Body>>>,
}

impl Upstreams {
    fn idle(&self, service: &str) -> Option<client::conn::http1::SendRequest<Body>> {
        let mut held = self.http1.lock().unwrap();
        let open = held.get_mut(service)?;
        open.retain(|sender| !sender.is_closed());
        let at = open.iter().position(|sender| sender.is_ready())?;
        Some(open.swap_remove(at))
    }

    fn keep(&self, service: &str, sender: client::conn::http1::SendRequest<Body>) {
        let mut held = self.http1.lock().unwrap();
        let open = held.entry(service.to_owned()).or_default();
        if open.len() < KEPT_OPEN {
            open.push(sender);
        }
    }

    fn shared(&self, service: &str) -> Option<client::conn::http2::SendRequest<Body>> {
        let held = self.http2.lock().unwrap();
        held.get(service).filter(|sender| !sender.is_closed()).cloned()
    }

    fn share(&self, service: &str, sender: client::conn::http2::SendRequest<Body>) {
        self.http2.lock().unwrap().insert(service.to_owned(), sender);
    }
}

async fn serve<S>(server: Node, front: Arc<Front>, stream: S, client: SocketAddr, kind: Kind)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let upstreams: Arc<Upstreams> = Arc::default();
    let service = service_fn(move |request: Request<Incoming>| {
        let (server, front, upstreams) = (server.clone(), front.clone(), upstreams.clone());
        async move { answer(&server, &front, request, client, kind, &upstreams).await }
    });
    let _ = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(30))
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await;
}

async fn serve_http2<S>(server: Node, front: Arc<Front>, stream: S, client: SocketAddr, kind: Kind)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let upstreams: Arc<Upstreams> = Arc::default();
    let asked = Arc::new(AtomicBool::new(false));
    let first = asked.clone();
    let service = service_fn(move |request: Request<Incoming>| {
        first.store(true, Ordering::Relaxed);
        let (server, front, upstreams) = (server.clone(), front.clone(), upstreams.clone());
        async move { answer(&server, &front, request, client, kind, &upstreams).await }
    });
    let connection = http2_server().serve_connection(TokioIo::new(stream), service);
    tokio::pin!(connection);
    tokio::select! {
        _ = &mut connection => return,
        () = sleep(FIRST_REQUEST) => {}
    }
    if asked.load(Ordering::Relaxed) {
        let _ = connection.await;
    }
}

fn http2_server() -> http2::Builder<TokioExecutor> {
    let mut builder = http2::Builder::new(TokioExecutor::new());
    builder
        .timer(TokioTimer::new())
        .keep_alive_interval(PING_EVERY)
        .keep_alive_timeout(PING_EVERY)
        .max_concurrent_streams(MAX_STREAMS)
        .max_pending_accept_reset_streams(MAX_RESETS)
        .max_header_list_size(MAX_HEADERS);
    builder
}

/// HTTP/2 names the host in its own field and may split cookies over several headers. Services expect neither.
fn as_http1<B>(request: &mut Request<B>) {
    if request.version() != Version::HTTP_2 {
        return;
    }
    *request.version_mut() = Version::HTTP_11;
    let named = request
        .uri()
        .authority()
        .and_then(|a| HeaderValue::from_str(a.as_str()).ok());
    if let Some(host) = named {
        request.headers_mut().insert(header::HOST, host);
    }
    join_cookies(request.headers_mut());
}

fn join_cookies(headers: &mut HeaderMap) {
    let parts: Vec<&[u8]> = headers
        .get_all(header::COOKIE)
        .iter()
        .map(HeaderValue::as_bytes)
        .collect();
    if parts.len() > 1
        && let Ok(joined) = HeaderValue::from_bytes(&parts.join(&b"; "[..]))
    {
        headers.insert(header::COOKIE, joined);
    }
}

fn page(status: StatusCode, text: &str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from(text.to_owned()))
        .unwrap_or_default()
}

fn host_of(request: &Request<Incoming>) -> Option<String> {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| request.uri().host())?;
    let host = host.rsplit_once(':').map_or(host, |(name, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) {
            name
        } else {
            host
        }
    });
    Some(host.trim_end_matches('.').to_ascii_lowercase())
}

fn to_https(host: &str, uri: &Uri) -> Response<Body> {
    let target = uri.path_and_query().map_or("/", |p| p.as_str());
    Response::builder()
        .status(StatusCode::PERMANENT_REDIRECT)
        .header(header::LOCATION, format!("https://{host}{target}"))
        .body(Body::empty())
        .unwrap_or_default()
}

/// Closes the connection without a word.
#[derive(Debug)]
struct HungUp;

impl std::fmt::Display for HungUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("nobody here goes by that name")
    }
}

impl std::error::Error for HungUp {}

async fn answer(
    server: &Hosted,
    front: &Front,
    mut request: Request<Incoming>,
    client: SocketAddr,
    kind: Kind,
    upstreams: &Upstreams,
) -> std::result::Result<Response<Body>, HungUp> {
    as_http1(&mut request);
    let host = host_of(&request);
    let path = request.uri().path();
    let checked = match path.strip_prefix(CHALLENGE).filter(|_| kind == Kind::Plain) {
        Some(ARRIVED) => host.as_deref().is_some_and(|host| front.knows(host)),
        Some(token) => server.cluster.traffic_state().await.is_some_and(|traffic| traffic.challenges.contains_key(token)),
        None => false,
    };
    if !checked && !front.meets(kind, client.ip().to_canonical(), host.as_deref(), path) {
        return Err(HungUp);
    }
    Ok(handle(server, front, request, client, kind, upstreams).await)
}

async fn handle(
    server: &Hosted,
    front: &Front,
    mut request: Request<Incoming>,
    client: SocketAddr,
    kind: Kind,
    upstreams: &Upstreams,
) -> Response<Body> {
    if request.method() == Method::CONNECT {
        return page(StatusCode::METHOD_NOT_ALLOWED, "This isn't a proxy.");
    }
    let path = request.uri().path().to_owned();
    if kind == Kind::Plain
        && let Some(token) = path.strip_prefix(CHALLENGE)
    {
        if token == ARRIVED
            && let Some(host) = host_of(&request)
            && let Ok(mark) = dns::mark(server, &host).await
        {
            return page(StatusCode::OK, &mark);
        }
        let traffic = server.cluster.traffic_state().await.unwrap_or_default();
        if let Some(value) = traffic.challenges.get(token) {
            return page(StatusCode::OK, value);
        }
        if host_of(&request).is_none_or(|host| front.sealed(&host).is_none()) {
            return page(StatusCode::NOT_FOUND, "Unknown challenge");
        }
    }
    let Some(host) = host_of(&request) else {
        return page(StatusCode::BAD_REQUEST, "No host");
    };
    if front.sealed(&host).is_some() {
        return match kind {
            Kind::Plain => to_https(&host, request.uri()),
            _ => page(StatusCode::MISDIRECTED_REQUEST, &format!("{host} needs a connection of its own.")),
        };
    }
    if kind != Kind::Plain
        && let Some(identity) = front.identity.read().unwrap().as_ref().filter(|identity| identity.domain == host)
    {
        return match identity.answer(&path) {
            Some(text) => Response::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CACHE_CONTROL, "public, max-age=3600")
                .body(Body::from(text.to_owned()))
                .unwrap_or_default(),
            None => page(StatusCode::NOT_FOUND, "There's nothing here."),
        };
    }
    let route = match front.route(&host, &path) {
        Ok(route) => route,
        Err(StatusCode::BAD_REQUEST) => {
            return page(StatusCode::BAD_REQUEST, "That address can't have . or .. in its path.");
        }
        Err(status) => return page(status, &format!("There's no service at {host}.")),
    };
    if kind == Kind::Plain && front.has_cert(&host) {
        return to_https(&host, request.uri());
    }
    let peer = client.ip().to_canonical();
    let (visitor, cloudflare) = visitor(kind, &front.cloudflare, peer, request.headers());
    let secure = kind != Kind::Plain;
    let rules = front.door.rules(&route.service);
    request.headers_mut().remove(visitors::USER);
    if let Some(rules) = &rules {
        let visit = Visit { service: &route.service, host: &host, ip: visitor, secure };
        if let Some(answer) = front.door.meet(server, rules, &visit, &mut request).await {
            return answer;
        }
    }
    let route = route.for_visitor(visitor);
    let service = &route.service;
    let sticky = route.server.is_none() && rules.as_ref().is_some_and(|rules| rules.sticky());
    let had = sticky.then(|| visitors::copy_in(request.headers(), service)).flatten();
    visitors::drop_ours(request.headers_mut());
    front.hit(service, Instant::now());
    let Some(port) = route.port else {
        return page(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!("{service} isn't running yet."),
        );
    };
    let to = To {
        server,
        front,
        route: &route,
        port,
        host: &host,
        sticky,
        copy: Mutex::new(had.clone()),
        upstreams,
    };
    let method = request.method().clone();
    let asked = Asked { method: &method, path: &path, host: &host, service, secure };
    let span = front.traces.start(request.headers_mut(), asked);
    let forwarded = to.forward(request, visitor, secure, cloudflare).await;
    let status = forwarded.as_ref().map_or(StatusCode::BAD_GATEWAY, Response::status);
    front.traces.finish(span, status.as_u16());
    match forwarded {
        Ok(mut response) => {
            if response.status().is_server_error() {
                front.fail(service, Instant::now());
            }
            if let Some(rules) = &rules {
                rules.finish(response.headers_mut());
            }
            let copy = to.copy.into_inner().unwrap();
            if let Some(copy) = copy.filter(|copy| Some(copy) != had.as_ref())
                && let Some(cookie) = visitors::copy_cookie(service, &copy, secure)
            {
                response.headers_mut().append(header::SET_COOKIE, cookie);
            }
            response
        }
        Err(error) => {
            front.fail(service, Instant::now());
            tracing::debug!(%error, service, "an entry request");
            page(
                StatusCode::BAD_GATEWAY,
                &format!("{service} isn't answering right now."),
            )
        }
    }
}

fn visitor(
    kind: Kind,
    cloudflare: &crate::cloudflare::Ranges,
    peer: IpAddr,
    headers: &HeaderMap,
) -> (IpAddr, bool) {
    if kind != Kind::Tunnel && !cloudflare.contains(peer) {
        return (peer, false);
    }
    let named = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok()?.trim().parse::<IpAddr>().ok());
    (named.unwrap_or(peer), true)
}

const HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

struct To<'a> {
    server: &'a Hosted,
    front: &'a Front,
    route: &'a Route,
    port: u16,
    host: &'a str,
    sticky: bool,
    /// The copy a sticky visitor had, and then the one that answered.
    copy: Mutex<Option<mesh::Copy>>,
    upstreams: &'a Upstreams,
}

impl To<'_> {
    /// Which connections can be shared, if that's known before opening one.
    fn pool(&self) -> Option<String> {
        let (service, port) = (&self.route.service, self.port);
        if !self.sticky {
            return Some(format!("{service}:{port}:{:?}", self.route.server));
        }
        let copy = self.copy.lock().unwrap();
        copy.as_ref().map(|copy| format!("{service}:{port}:{copy}"))
    }

    async fn forward(
        &self,
        mut request: Request<Incoming>,
        visitor: IpAddr,
        secure: bool,
        cloudflare: bool,
    ) -> Result<Response<Body>> {
        let upgrade = request.headers().get(header::UPGRADE).cloned();
        let visitor_side = upgrade.is_some().then(|| hyper::upgrade::on(&mut request));
        let (mut parts, body) = request.into_parts();
        let trailers = wants_trailers(&parts.headers);
        for name in HOP {
            parts.headers.remove(name);
        }
        if !cloudflare {
            crate::cloudflare::strip(&mut parts.headers);
        }
        if let Some(upgrade) = &upgrade {
            parts.headers.insert(header::UPGRADE, upgrade.clone());
            parts
                .headers
                .insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        }
        let forwarded_for = match parts
            .headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
        {
            Some(before) => format!("{before}, {visitor}"),
            None => visitor.to_string(),
        };
        for (name, value) in [
            ("x-forwarded-for", forwarded_for),
            ("x-forwarded-host", self.host.to_owned()),
            (
                "x-forwarded-proto",
                if secure { "https" } else { "http" }.to_owned(),
            ),
        ] {
            parts.headers.insert(
                HeaderName::from_static(name),
                HeaderValue::from_str(&value).map_err(AppError::internal)?,
            );
        }
        let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
        parts.uri = path.parse().map_err(AppError::internal)?;

        let mut response = if self.route.h2c && upgrade.is_none() {
            if trailers {
                parts
                    .headers
                    .insert(header::TE, HeaderValue::from_static("trailers"));
            }
            parts.uri = self.full_uri(&mut parts.headers, &parts.uri)?;
            parts.version = Version::HTTP_2;
            self.send_http2(Request::from_parts(parts, Body::new(body)))
                .await?
        } else {
            self.send(Request::from_parts(parts, Body::new(body)), upgrade.is_some())
                .await?
        };
        if response.status() == StatusCode::SWITCHING_PROTOCOLS
            && let Some(visitor_side) = visitor_side
        {
            let service_side = hyper::upgrade::on(&mut response);
            tokio::spawn(async move {
                if let (Ok(service), Ok(visitor)) = tokio::join!(service_side, visitor_side) {
                    let mut service = TokioIo::new(service);
                    let mut visitor = TokioIo::new(visitor);
                    let _ = tokio::io::copy_bidirectional(&mut service, &mut visitor).await;
                }
            });
        }
        if response.version() == Version::HTTP_2 {
            *response.version_mut() = Version::HTTP_11;
        }
        Ok(response.map(Body::new))
    }

    fn full_uri(&self, headers: &mut HeaderMap, path: &Uri) -> Result<Uri> {
        let host = headers.remove(header::HOST);
        let host = host.as_ref().map_or(self.host.as_bytes(), HeaderValue::as_bytes);
        Uri::builder()
            .scheme("http")
            .authority(host)
            .path_and_query(path.path_and_query().map_or("/", |p| p.as_str()))
            .build()
            .map_err(AppError::internal)
    }

    async fn open(&self) -> Result<Box<dyn mesh::Io>> {
        let (service, port) = (&self.route.service, self.port);
        match self.route.server {
            Some(id) => mesh::open_on_server(self.server, service, port, id).await,
            None if self.sticky => {
                let turn = self.front.turn(service);
                let had = self.copy.lock().unwrap().take();
                let (io, copy) = mesh::open_copy(self.server, service, port, &turn, had.as_ref()).await?;
                *self.copy.lock().unwrap() = copy;
                Ok(io)
            }
            None => {
                let turn = self.front.turn(service);
                mesh::open(self.server, service, port, &turn, false).await
            }
        }
    }

    async fn send(&self, mut request: Request<Body>, upgrade: bool) -> Result<Response<Incoming>> {
        while !upgrade
            && let Some(pool) = self.pool()
            && let Some(mut sender) = self.upstreams.idle(&pool)
        {
            let sent = sender.try_send_request(request).await;
            match sent {
                Ok(response) => {
                    self.upstreams.keep(&pool, sender);
                    return Ok(response);
                }
                Err(mut error) => match error.take_message() {
                    Some(unsent) => request = unsent,
                    None => return Err(AppError::internal(error.into_error())),
                },
            }
        }
        let io = TokioIo::new(self.open().await?);
        let (mut sender, connection) = client::conn::http1::handshake(io)
            .await
            .map_err(AppError::internal)?;
        tokio::spawn(connection.with_upgrades());
        sender.ready().await.map_err(AppError::internal)?;
        let response = sender
            .send_request(request)
            .await
            .map_err(AppError::internal)?;
        if let Some(pool) = self.pool().filter(|_| !upgrade) {
            self.upstreams.keep(&pool, sender);
        }
        Ok(response)
    }

    async fn send_http2(&self, mut request: Request<Body>) -> Result<Response<Incoming>> {
        if let Some(mut sender) = self.pool().and_then(|pool| self.upstreams.shared(&pool)) {
            let sent = sender.try_send_request(request).await;
            match sent {
                Ok(response) => return Ok(response),
                Err(mut error) => match error.take_message() {
                    Some(unsent) => request = unsent,
                    None => return Err(AppError::internal(error.into_error())),
                },
            }
        }
        let io = TokioIo::new(self.open().await?);
        let (mut sender, connection) = client::conn::http2::Builder::new(TokioExecutor::new())
            .timer(TokioTimer::new())
            .keep_alive_interval(PING_EVERY)
            .keep_alive_timeout(PING_EVERY)
            .handshake(io)
            .await
            .map_err(AppError::internal)?;
        tokio::spawn(connection);
        if let Some(pool) = self.pool() {
            self.upstreams.share(&pool, sender.clone());
        }
        sender.ready().await.map_err(AppError::internal)?;
        sender
            .send_request(request)
            .await
            .map_err(AppError::internal)
    }
}

fn wants_trailers(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::TE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| part.trim().eq_ignore_ascii_case("trailers"))
}

async fn tunnel_running(server: &Hosted) -> bool {
    tunnel_container(server, TUNNEL)
        .await
        .is_some_and(|(_, running)| running)
}

async fn tunnel_container(server: &Hosted, name: &str) -> Option<(String, bool)> {
    let listed = server
        .services
        .docker(&[
            "ps",
            "--all",
            "--filter",
            &format!("name=^{name}$"),
            "--format",
            "{{.Label \"innos.tunnel\"}}\t{{.State}}",
        ])
        .await
        .ok()?;
    let listed = String::from_utf8_lossy(&listed);
    let (spec, state) = listed.lines().next()?.split_once('\t')?;
    Some((spec.to_owned(), state == "running"))
}

fn write_token(file: &std::path::Path, token: &str) -> std::io::Result<()> {
    use std::{
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };
    if std::fs::read_to_string(file).is_ok_and(|have| have == token) {
        return Ok(());
    }
    if let Some(dir) = file.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let part = file.with_extension("part");
    let _ = std::fs::remove_file(&part);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&part)?
        .write_all(token.as_bytes())?;
    if let Err(error) = std::os::unix::fs::chown(&part, Some(NONROOT), Some(NONROOT)) {
        tracing::warn!(%error, "handing the tunnel token to cloudflared's user");
    }
    std::fs::rename(part, file)
}

async fn keep_tunnel(server: &Hosted, token: Option<&str>) {
    let file = server.data_dir.join("cloudflared").join("token");
    keep_connector(server, TUNNEL, &file, token, None).await;
}

pub(crate) async fn keep_connector(
    server: &Hosted,
    name: &str,
    file: &std::path::Path,
    token: Option<&str>,
    project: Option<&str>,
) {
    let have = tunnel_container(server, name).await;
    let Some(token) = token else {
        if have.is_some() {
            let _ = server.services.docker(&["rm", "--force", name]).await;
        }
        let _ = std::fs::remove_file(file);
        return;
    };
    if let Err(error) = write_token(file, token) {
        tracing::warn!(%error, "saving the Cloudflare Tunnel token");
        return;
    }
    let spec: String = crate::visits::sha256(&format!("{CLOUDFLARED}\nfile\n{token}"))
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    match &have {
        Some((current, running)) if *current == spec && *running => return,
        Some(_) => {
            let _ = server.services.docker(&["rm", "--force", name]).await;
        }
        None => {}
    }
    let label = format!("{TUNNEL_LABEL}={spec}");
    let volume = format!("{}:{TOKEN_PATH}:ro", file.display());
    let env = format!("TUNNEL_TOKEN_FILE={TOKEN_PATH}");
    let owner = project.map(|p| format!("{PROJECT_TUNNEL_LABEL}={p}"));
    let mut args = vec![
        "run",
        "--detach",
        "--name",
        name,
        "--network",
        "host",
        "--restart",
        "unless-stopped",
        "--label",
        &label,
        "--volume",
        &volume,
        "--env",
        &env,
    ];
    if let Some(owner) = &owner {
        args.extend(["--label", owner]);
    }
    args.extend([CLOUDFLARED, "tunnel", "run"]);
    let started = server.services.docker(&args).await;
    if let Err(error) = started {
        tracing::warn!(%error, "starting the Cloudflare Tunnel connector");
    }
}

fn directory() -> String {
    std::env::var("INNOS_ACME_DIRECTORY")
        .unwrap_or_else(|_| LetsEncrypt::Production.url().to_owned())
}

async fn arrives(server: &Hosted, domain: &str) -> bool {
    if domain.starts_with("*.") {
        return false;
    }
    let look = async {
        let ours = dns::mark(server, domain).await.ok()?;
        let stream = tokio::net::TcpStream::connect((domain, 80)).await.ok()?;
        let (mut sender, connection) = client::conn::http1::handshake(TokioIo::new(stream)).await.ok()?;
        tokio::spawn(connection);
        let request = Request::get(format!("{CHALLENGE}{ARRIVED}"))
            .header(header::HOST, domain)
            .body(Body::empty())
            .ok()?;
        let answer = sender.send_request(request).await.ok()?.into_body();
        let answer = Limited::new(answer, 1024).collect().await.ok()?.to_bytes();
        Some(answer.trim_ascii() == ours.as_bytes())
    };
    matches!(tokio::time::timeout(LOOK_FOR, look).await, Ok(Some(true)))
}

async fn certify(server: &Hosted, front: &Front, spec: &Spec, domains: &[String]) {
    let traffic = server.cluster.traffic_state().await.unwrap_or_default();
    let keys = traffic_keys(server).await;
    let seal = server.cluster.seal_traffic().await;
    let now = innos::now();
    let due = front.due_a_look(domains, Instant::now());
    let looks = due.iter().map(|domain| arrives(server, domain));
    let found = futures_util::future::join_all(looks).await;
    front.looked(due.iter().zip(found), Instant::now());
    for domain in domains {
        let fresh = traffic.certificates.get(domain).is_some_and(|c| {
            let lost = keys.as_ref().is_some_and(|keys| {
                !keys.is_empty() && keys.open(&certificate_context(domain), &c.key).is_none()
            });
            c.expires_at > now + RENEW_WITHIN && !lost
        });
        if fresh {
            front.note(domain, "issued", None);
            continue;
        }
        let waiting = front
            .failed
            .lock()
            .unwrap()
            .get(domain)
            .is_some_and(|failed| Instant::now() < failed.again);
        if waiting {
            continue;
        }
        let by_dns = domain.starts_with("*.")
            || (spec.dns_for(domain).is_some() && !front.has_settled(domain));
        front.note(domain, "issuing", None);
        let arrived = arrives(server, domain).await;
        let mut asked = false;
        let issue = issue(server, spec, domain, by_dns, &mut asked);
        let issued = tokio::time::timeout(ISSUE_TIMEOUT, issue)
            .await
            .unwrap_or_else(|_| Err(AppError::internal("Let's Encrypt took too long to answer.")));
        match issued {
            Ok(mut certificate) => {
                front.failed.lock().unwrap().remove(domain);
                if let Some(keys) = &keys {
                    let context = certificate_context(domain);
                    certificate.key = keys.seal_if(seal, &context, certificate.key);
                }
                let written = server
                    .cluster
                    .traffic_change(TrafficChange::Certificate {
                        domain: domain.clone(),
                        certificate: Some(certificate),
                    })
                    .await;
                match written {
                    Ok(()) => front.note(domain, "issued", None),
                    Err(error) => front.note(domain, "failed", Some(error.to_string())),
                }
            }
            Err(error) => {
                tracing::warn!(%error, domain, "getting a certificate");
                let wait = retry_in(asked, &error.to_string());
                front.gave_up(domain, arrived, wait, Instant::now());
                front.note(domain, "failed", Some(error.to_string()));
            }
        }
    }
    front
        .issuing
        .lock()
        .unwrap()
        .retain(|domain, _| domains.contains(domain));
}

fn retry_in(asked: bool, error: &str) -> Duration {
    let refused = asked && !error.contains("urn:ietf:params:acme:error:badNonce");
    if refused { RETRY_AFTER } else { RETRY_UNASKED }
}

fn acme(error: instant_acme::Error) -> AppError {
    AppError::internal(format!("Let's Encrypt: {error}"))
}

async fn account(server: &Hosted) -> Result<Account> {
    let traffic = server.cluster.traffic_state().await.unwrap_or_default();
    let keys = traffic_keys(server).await;
    if let Some(credentials) = traffic.acme {
        match keys.clone().unwrap_or_default().open("acme", &credentials) {
            Some(credentials) => {
                let credentials =
                    serde_json::from_str(&credentials).map_err(AppError::internal)?;
                return Account::builder()
                    .map_err(acme)?
                    .from_credentials(credentials)
                    .await
                    .map_err(acme);
            }
            None if keys.as_ref().is_none_or(Keys::is_empty) => {
                return Err(AppError::internal(
                    "The traffic key isn't open here yet, so the certificate account can't be used.",
                ));
            }
            None => tracing::warn!("the certificate account's key is gone; making a new account"),
        }
    }
    let (account, credentials) = Account::builder()
        .map_err(acme)?
        .create(
            &NewAccount {
                contact: &[],
                terms_of_service_agreed: true,
                only_return_existing: false,
            },
            directory(),
            None,
        )
        .await
        .map_err(acme)?;
    let credentials = serde_json::to_string(&credentials).map_err(AppError::internal)?;
    let seal = server.cluster.seal_traffic().await;
    let credentials = keys.unwrap_or_default().seal_if(seal, "acme", credentials);
    server
        .cluster
        .traffic_change(TrafficChange::Acme(Some(credentials)))
        .await?;
    Ok(account)
}

async fn issue(server: &Hosted, spec: &Spec, domain: &str, by_dns: bool, asked: &mut bool) -> Result<Certificate> {
    let by_dns = match by_dns {
        true => Some(dns::Check::new(server, spec, domain).await.map_err(AppError::internal)?),
        false => None,
    };
    let account = account(server).await?;
    let identifiers = [Identifier::Dns(domain.to_owned())];
    *asked = true;
    let mut order = account
        .new_order(&NewOrder::new(&identifiers))
        .await
        .map_err(acme)?;
    let mut tokens = Vec::new();
    let result = async {
        {
            let mut authorizations = order.authorizations();
            while let Some(authorization) = authorizations.next().await {
                let mut authorization = authorization.map_err(acme)?;
                match authorization.status {
                    AuthorizationStatus::Pending => {}
                    AuthorizationStatus::Valid => continue,
                    other => {
                        return Err(AppError::internal(format!(
                            "Let's Encrypt won't check {domain} ({other:?})"
                        )));
                    }
                }
                if let Some(check) = &by_dns {
                    let mut challenge = authorization
                        .challenge(ChallengeType::Dns01)
                        .ok_or_else(|| AppError::internal("Let's Encrypt didn't offer a DNS check"))?;
                    let value = challenge.key_authorization().dns_value();
                    check.answer(&value).await.map_err(AppError::internal)?;
                    challenge.set_ready().await.map_err(acme)?;
                    continue;
                }
                let mut challenge = authorization
                    .challenge(ChallengeType::Http01)
                    .ok_or_else(|| AppError::internal("Let's Encrypt didn't offer an HTTP check"))?;
                let token = challenge.token.clone();
                server
                    .cluster
                    .traffic_change(TrafficChange::Challenge {
                        token: token.clone(),
                        value: Some(challenge.key_authorization().as_str().to_owned()),
                    })
                    .await?;
                tokens.push(token);
                sleep(Duration::from_secs(2)).await;
                challenge.set_ready().await.map_err(acme)?;
            }
        }
        let status = order
            .poll_ready(&RetryPolicy::default())
            .await
            .map_err(acme)?;
        if status != OrderStatus::Ready {
            return Err(AppError::internal(if by_dns.is_some() {
                format!("Let's Encrypt couldn't find the DNS record that innaticalOS made to prove {domain} is yours.")
            } else {
                format!("Let's Encrypt couldn't reach {domain} on port 80. Point it at an entry server with ports 80 and 443 open.")
            }));
        }
        let key = order.finalize().await.map_err(acme)?;
        let chain = order
            .poll_certificate(&RetryPolicy::default())
            .await
            .map_err(acme)?;
        Ok((chain, key))
    }
    .await;
    for token in tokens {
        let _ = server
            .cluster
            .traffic_change(TrafficChange::Challenge { token, value: None })
            .await;
    }
    if let Some(check) = &by_dns
        && let Err(error) = check.clean_up().await
    {
        tracing::warn!(%error, domain, "removing a certificate check from DNS");
    }
    let (chain, key) = result?;
    let expires_at = CertificateDer::pem_slice_iter(chain.as_bytes())
        .next()
        .and_then(|first| first.ok())
        .and_then(|der| not_after(&der))
        .unwrap_or(innos::now() + 45 * 24 * 60 * 60);
    Ok(Certificate {
        chain,
        key,
        expires_at,
        issued_at: innos::now(),
    })
}

fn der(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first & 0x80 == 0 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 || rest.len() < count {
            return None;
        }
        let length = rest[..count]
            .iter()
            .fold(0usize, |n, b| (n << 8) | usize::from(*b));
        (length, &rest[count..])
    };
    if rest.len() < length {
        return None;
    }
    Some((tag, &rest[..length], &rest[length..]))
}

pub fn not_after(certificate: &[u8]) -> Option<u64> {
    let (_, outer, _) = der(certificate)?;
    let (_, mut tbs, _) = der(outer)?;
    let (tag, _, rest) = der(tbs)?;
    if tag == 0xa0 {
        tbs = rest;
    }
    for _ in 0..3 {
        let (_, _, rest) = der(tbs)?;
        tbs = rest;
    }
    let (_, validity, _) = der(tbs)?;
    let (_, _, rest) = der(validity)?;
    let (tag, time, _) = der(rest)?;
    let text = std::str::from_utf8(time).ok()?.strip_suffix('Z')?;
    let (year, rest) = match tag {
        0x17 => {
            let short: i64 = text.get(..2)?.parse().ok()?;
            (
                if short < 50 {
                    2000 + short
                } else {
                    1900 + short
                },
                &text[2..],
            )
        }
        0x18 => (text.get(..4)?.parse().ok()?, &text[4..]),
        _ => return None,
    };
    let field = |at: usize| -> Option<i64> { rest.get(at..at + 2)?.parse().ok() };
    let (month, day, hour, minute, second) =
        (field(0)?, field(2)?, field(4)?, field(6)?, field(8)?);
    let days = days_from_civil(year, month, day);
    u64::try_from(days * 86_400 + hour * 3_600 + minute * 60 + second).ok()
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let of_cycle = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + of_cycle - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_requests_over_the_last_minute() {
        let front = Front::default();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        for second in 0..60 {
            for _ in 0..5 {
                front.hit("web", at(second));
            }
        }
        let rate = |hits, service, second| rate_at(hits, service, RATE_OVER, at(second));
        assert_eq!(rate(&front.hits, "web", 59), 5.0);
        assert_eq!(rate(&front.hits, "web", 89), 31.0 * 5.0 / 60.0);
        assert_eq!(rate(&front.hits, "web", 200), 0.0);
        assert_eq!(rate(&front.hits, "other", 59), 0.0);
        assert!(rate(&front.failures, "web", 59).is_sign_positive());
        let just_now = rate_at(&front.hits, "web", Duration::from_secs(9), at(59));
        assert_eq!(just_now, 10.0 * 5.0 / 60.0, "a new version isn't judged on what came before it");
    }

    #[test]
    fn a_rollout_sends_its_share_of_visitors_to_the_new_version() {
        let split = Split { next: "web-next".into(), share: 50, live: true };
        let route = Route {
            service: "web".into(),
            port: Some(80),
            server: None,
            h2c: false,
            sealed: false,
            next: Some((split, Some(8080))),
        };
        let sent: Vec<Route> = (0..=255u8).map(|n| route.clone().for_visitor([10, 0, 0, n].into())).collect();
        let new = sent.iter().filter(|r| r.service == "web-next" && r.port == Some(8080)).count();
        let old = sent.iter().filter(|r| r.service == "web" && r.port == Some(80)).count();
        assert!(new + old == 256 && (90..166).contains(&new), "{new} went to the new version");
    }

    #[test]
    fn trusts_cloudflare_headers_only_from_cloudflare() {
        let ranges = crate::cloudflare::Ranges::default();
        let mut headers = hyper::HeaderMap::new();
        headers.insert("cf-connecting-ip", HeaderValue::from_static("198.51.100.7"));
        let visitor_ip: IpAddr = "198.51.100.7".parse().unwrap();
        let edge: IpAddr = "172.68.1.1".parse().unwrap();
        let stranger: IpAddr = "203.0.113.9".parse().unwrap();
        let local: IpAddr = "127.0.0.1".parse().unwrap();

        assert_eq!(visitor(Kind::Secure, &ranges, edge, &headers), (visitor_ip, true));
        assert_eq!(visitor(Kind::Plain, &ranges, edge, &headers), (visitor_ip, true));
        assert_eq!(visitor(Kind::Tunnel, &ranges, local, &headers), (visitor_ip, true));
        assert_eq!(visitor(Kind::Secure, &ranges, stranger, &headers), (stranger, false));
        assert_eq!(visitor(Kind::Plain, &ranges, stranger, &headers), (stranger, false));
        let bare = hyper::HeaderMap::new();
        assert_eq!(visitor(Kind::Secure, &ranges, edge, &bare), (edge, true));
    }

    #[test]
    fn only_answers_to_names_it_knows() {
        let front = Front::default();
        let text = "[services.web]\nimage = \"web\"\nport = 80\ndomains = [\"example.com\"]\n\
            [services.api]\nimage = \"api\"\nport = 80\ndomains = [\"*.example.net\"]\nvisitors = { cloudflare = true }";
        let spec = crate::deploy::parse_toml(text).unwrap();
        front.door.set(&spec, None);
        let route = |service: &str| Route {
            service: service.into(),
            port: Some(80),
            server: None,
            h2c: false,
            sealed: false,
            next: None,
        };
        *front.routes.write().unwrap() = BTreeMap::from([
            ("example.com".to_owned(), Paths::from([(String::new(), route("web"))])),
            ("*.example.net".to_owned(), Paths::from([(String::new(), route("api"))])),
        ]);
        let edge: IpAddr = "172.68.1.1".parse().unwrap();
        let stranger: IpAddr = "203.0.113.9".parse().unwrap();
        for kind in [Kind::Plain, Kind::Secure] {
            for unknown in [None, Some("203.0.113.1"), Some("[2001:db8::1]"), Some("other.com"), Some("example.net")] {
                assert!(!front.meets(kind, edge, unknown, "/"), "{unknown:?}");
            }
            assert!(front.meets(kind, stranger, Some("example.com"), "/"));
            assert!(front.meets(kind, edge, Some("api.example.net"), "/"));
            assert!(!front.meets(kind, stranger, Some("api.example.net"), "/"));
        }
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        assert!(front.meets(Kind::Tunnel, local, Some("api.example.net"), "/"));
        assert!(front.meets(Kind::Tunnel, local, None, "/"));
    }

    fn self_signed(name: &str) -> Certificate {
        let mut params = rcgen::CertificateParams::new(vec![name.to_owned()]).unwrap();
        params.not_after = rcgen::date_time_ymd(2031, 3, 14);
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        Certificate {
            chain: cert.pem(),
            key: key.serialize_pem(),
            expires_at: 0,
            issued_at: 1,
        }
    }

    #[test]
    fn exact_domains_and_long_paths_win() {
        let front = Front::default();
        let route = |service: &str| Route {
            service: service.into(),
            port: Some(80),
            server: None,
            h2c: false,
            sealed: service == "vault",
            next: None,
        };
        let paths = |services: &[(&str, &str)]| -> Paths {
            services
                .iter()
                .map(|(path, service)| ((*path).to_owned(), route(service)))
                .collect()
        };
        *front.routes.write().unwrap() = BTreeMap::from([
            ("example.com".to_owned(), paths(&[("", "web"), ("/api", "api")])),
            ("*.example.com".to_owned(), paths(&[("", "tenants")])),
            ("app.example.com".to_owned(), paths(&[("/api", "api")])),
        ]);
        let at = |host, path| front.route(host, path).map(|r| r.service);
        assert_eq!(at("example.com", "/apis").as_deref(), Ok("web"));
        assert_eq!(at("example.com", "/api/users").as_deref(), Ok("api"));
        assert_eq!(at("example.com", "/api/../admin"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(at("acme.example.com", "/a/../b").as_deref(), Ok("tenants"));
        assert_eq!(at("app.example.com", "/api").as_deref(), Ok("api"));
        assert_eq!(at("app.example.com", "/"), Err(StatusCode::NOT_FOUND));
        assert_eq!(at("a.b.example.com", "/"), Err(StatusCode::NOT_FOUND));

        let sealed = |host| front.sealed(host).map(|route| route.service);
        assert!(sealed("example.com").is_none());
        let vault = [("*.vault.test".to_owned(), paths(&[("", "vault")])), ("web.vault.test".to_owned(), paths(&[("", "web")]))];
        front.routes.write().unwrap().extend(vault);
        for host in ["a.vault.test", "a.b.vault.test", "a.b.c.vault.test", "x.web.vault.test"] {
            assert_eq!(sealed(host).as_deref(), Some("vault"), "{host}");
            assert!(front.knows(host), "{host}");
        }
        for host in ["vault.test", "web.vault.test", "a.example.com", "a.b.example.com", "badvault.test"] {
            assert_eq!(sealed(host), None, "{host}");
        }
    }

    #[tokio::test]
    async fn reads_the_host_and_leaves_the_connection_alone() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let provider = Arc::new(aws_lc_rs::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        let mut hello = Vec::new();
        let name = "Mail.Example.com".try_into().unwrap();
        rustls::ClientConnection::new(Arc::new(config), name).unwrap().write_tls(&mut hello).unwrap();
        let listener = listen(0).unwrap();
        let port = listener.local_addr().unwrap().port();
        let open = || TcpStream::connect((Ipv4Addr::LOCALHOST, port));

        let mut visitor = open().await.unwrap();
        let (mut socket, _) = listener.accept().await.unwrap();
        let (start, rest) = hello.split_at(60);
        visitor.write_all(start).await.unwrap();
        let (found, ()) = tokio::join!(asked_for(&socket), async {
            sleep(Duration::from_millis(50)).await;
            visitor.write_all(rest).await.unwrap();
        });
        assert_eq!(found.as_deref(), Some("mail.example.com"));
        let mut left = vec![0; hello.len()];
        socket.read_exact(&mut left).await.unwrap();
        assert_eq!(left, hello);

        let mut visitor = open().await.unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        visitor.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        assert_eq!(asked_for(&socket).await, None);
        drop(open().await.unwrap());
        let (socket, _) = listener.accept().await.unwrap();
        assert_eq!(asked_for(&socket).await, None);
    }

    #[test]
    fn a_wildcard_certificate_covers_one_level() {
        let front = Front::default();
        let mut traffic = TrafficState::default();
        traffic
            .certificates
            .insert("*.example.com".into(), self_signed("*.example.com"));
        refresh_certs(&front, &traffic, &Keys::default());
        assert!(front.has_cert("app.example.com"));
        assert!(!front.has_cert("example.com"));
        assert!(!front.has_cert("a.b.example.com"));
    }

    #[test]
    fn keeps_serving_while_the_traffic_key_is_locked() {
        let front = Front::default();
        let keys = Keys::new(&[Keys::random()]);
        let mut traffic = TrafficState::default();
        traffic
            .certificates
            .insert("app.example.com".into(), self_signed("app.example.com"));
        refresh_certs(&front, &traffic, &Keys::default());
        assert!(front.has_cert("app.example.com"));
        let certificate = traffic.certificates.get_mut("app.example.com").unwrap();
        let context = certificate_context("app.example.com");
        certificate.key = keys.seal(&context, &certificate.key).unwrap();
        certificate.issued_at = 2;
        refresh_certs(&front, &traffic, &Keys::default());
        let issued = |front: &Front| front.certs.read().unwrap()["app.example.com"].0;
        assert_eq!(issued(&front), 1);
        refresh_certs(&front, &traffic, &keys);
        assert_eq!(issued(&front), 2);
        let restarted = Front::default();
        refresh_certs(&restarted, &traffic, &Keys::default());
        assert!(!restarted.has_cert("app.example.com"));
        refresh_certs(&restarted, &traffic, &keys);
        assert!(restarted.has_cert("app.example.com"));
    }

    #[test]
    fn reads_when_a_certificate_expires() {
        let certificate = self_signed("app.example.com");
        let der = CertificateDer::pem_slice_iter(certificate.chain.as_bytes())
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(not_after(&der), Some(1_931_212_800));
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }

    #[test]
    fn turns_http2_requests_into_what_services_expect() {
        let mut request = Request::builder()
            .version(Version::HTTP_2)
            .uri("https://app.example.com/a?b=c")
            .header(header::HOST, "other.example.com")
            .header(header::COOKIE, "a=1")
            .header(header::COOKIE, "b=2")
            .body(())
            .unwrap();
        as_http1(&mut request);
        assert_eq!(request.version(), Version::HTTP_11);
        assert_eq!(request.headers()[header::HOST], "app.example.com");
        let cookies: Vec<_> = request.headers().get_all(header::COOKIE).iter().collect();
        assert_eq!(cookies, ["a=1; b=2"]);
    }

    #[test]
    fn notices_who_wants_trailers() {
        let asking = |value| HeaderMap::from_iter([(header::TE, HeaderValue::from_static(value))]);
        assert!(wants_trailers(&asking("trailers")));
        assert!(wants_trailers(&asking("gzip, Trailers")));
        assert!(!wants_trailers(&asking("gzip")));
        assert!(!wants_trailers(&HeaderMap::new()));
    }

    #[tokio::test]
    async fn listens_for_both_kinds_of_address() {
        let listener = listen(0).unwrap();
        let port = listener.local_addr().unwrap().port();
        let _visitor = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        let (_, client) = listener.accept().await.unwrap();
        assert_eq!(client.ip().to_canonical(), Ipv4Addr::LOCALHOST);
        if listener.local_addr().unwrap().is_ipv6() {
            let _visitor = tokio::net::TcpStream::connect((Ipv6Addr::LOCALHOST, port))
                .await
                .unwrap();
            let (_, client) = listener.accept().await.unwrap();
            assert_eq!(client.ip(), Ipv6Addr::LOCALHOST);
        }
    }

    #[test]
    fn only_a_real_refusal_waits_an_hour() {
        let nonce = "Let's Encrypt: API error: JWS has an invalid anti-replay nonce: x (urn:ietf:params:acme:error:badNonce)";
        assert_eq!(retry_in(true, nonce), RETRY_UNASKED);
        assert_eq!(retry_in(false, "no connection"), RETRY_UNASKED);
        assert_eq!(retry_in(true, "Let's Encrypt: API error: (urn:ietf:params:acme:error:rateLimited)"), RETRY_AFTER);
    }

    #[test]
    fn a_domain_that_starts_arriving_is_tried_again_once() {
        let front = Front::default();
        let domains = ["app.example.com".to_owned()];
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let waits = |at| front.failed.lock().unwrap()["app.example.com"].again > at;
        front.gave_up(&domains[0], false, RETRY_AFTER, start);
        assert!(front.due_a_look(&domains, after(1)).is_empty());
        assert_eq!(front.due_a_look(&domains, after(40)), domains);
        front.looked(domains.iter().zip([false]), after(40));
        assert!(waits(after(40)));
        front.looked(domains.iter().zip([true]), after(80));
        assert!(!waits(after(80)));

        front.gave_up(&domains[0], false, RETRY_AFTER, after(90));
        front.looked(domains.iter().zip([true]), after(130));
        assert!(waits(after(130)));
        assert!(front.due_a_look(&[], after(200)).is_empty());
    }

    #[test]
    fn picks_a_web_port() {
        assert_eq!(port_for(Some(&vec![5432, 8080])), Some(8080));
        assert_eq!(port_for(Some(&vec![9000])), Some(9000));
        assert_eq!(port_for(Some(&vec![])), None);
        assert_eq!(port_for(None), None);
    }

    #[tokio::test]
    async fn serves_each_domain_its_own_certificate() {
        let front = Arc::new(Front::default());
        let mut traffic = TrafficState::default();
        traffic
            .certificates
            .insert("app.example.com".into(), self_signed("app.example.com"));
        refresh_certs(&front, &traffic, &Keys::default());
        let acceptor = TlsAcceptor::from(tls_config(front.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let _ = acceptor.accept(socket).await;
                });
            }
        });
        let mut roots = rustls::RootCertStore::empty();
        let der = CertificateDer::pem_slice_iter(
            traffic.certificates["app.example.com"].chain.as_bytes(),
        )
        .next()
        .unwrap()
        .unwrap();
        roots.add(der).unwrap();
        let client =
            rustls::ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
        let connect = |name: &'static str| {
            let connector = connector.clone();
            async move {
                let socket = tokio::net::TcpStream::connect(address).await.unwrap();
                let name = rustls_pki_types::ServerName::try_from(name).unwrap();
                connector.connect(name, socket).await
            }
        };
        assert!(connect("app.example.com").await.is_ok());
        assert!(connect("other.example.com").await.is_err());
        traffic.certificates.clear();
        refresh_certs(&front, &traffic, &Keys::default());
        assert!(!front.has_cert("app.example.com"));
    }
}
