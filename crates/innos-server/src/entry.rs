use std::{
    collections::{BTreeMap, HashMap},
    convert::Infallible,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use crate::node::{Hosted, Node};
use axum::body::Body;
use hyper::{
    Request, Response, StatusCode,
    body::Incoming,
    client::conn::http1::SendRequest,
    header::{self, HeaderName, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use instant_acme::{
    Account, AuthorizationStatus, ChallengeType, Identifier, LetsEncrypt, NewAccount, NewOrder,
    OrderStatus, RetryPolicy,
};
use rustls::{
    ServerConfig,
    crypto::aws_lc_rs,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde::Serialize;
use tokio::{net::TcpListener, task::JoinHandle, time::sleep};
use tokio_rustls::TlsAcceptor;

use crate::{cluster::{Certificate, TrafficChange, TrafficState}, mesh};
use innos::error::{AppError, Result};

pub const INTERNAL: u16 = 7180;
pub const CLOUDFLARED: &str = "cloudflare/cloudflared:2025.11.1@sha256:89ee50efb1e9cb2ae30281a8a404fed95eb8f02f0a972617526f8c5b417acae2";
const TUNNEL: &str = "innos-cloudflared";
pub(crate) const TUNNEL_LABEL: &str = "innos.tunnel";
const EVERY: Duration = Duration::from_secs(5);
const CHALLENGE: &str = "/.well-known/acme-challenge/";
const RENEW_WITHIN: u64 = 30 * 24 * 60 * 60;
const RETRY_AFTER: Duration = Duration::from_secs(60 * 60);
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
}

#[derive(Default)]
pub struct Front {
    routes: RwLock<BTreeMap<String, Route>>,
    certs: RwLock<HashMap<String, (u64, Arc<CertifiedKey>)>>,
    turns: Mutex<HashMap<String, Arc<AtomicUsize>>>,
    problem: RwLock<Option<String>>,
    listening: AtomicBool,
    issuing: Mutex<BTreeMap<String, Issuing>>,
    failed: Mutex<HashMap<String, Instant>>,
    busy: AtomicBool,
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

    fn note(&self, domain: &str, state: &'static str, error: Option<String>) {
        self.issuing.lock().unwrap().insert(
            domain.to_owned(),
            Issuing {
                state,
                error,
                at: innos::now(),
            },
        );
    }

    fn turn(&self, service: &str) -> Arc<AtomicUsize> {
        self.turns
            .lock()
            .unwrap()
            .entry(service.to_owned())
            .or_default()
            .clone()
    }

    fn has_cert(&self, host: &str) -> bool {
        self.certs.read().unwrap().contains_key(host)
    }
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
        let name = hello.server_name()?.to_ascii_lowercase();
        self.0
            .certs
            .read()
            .unwrap()
            .get(&name)
            .map(|(_, key)| key.clone())
    }
}

pub fn tls_config(front: Arc<Front>) -> Arc<ServerConfig> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS is available")
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Resolver(front)));
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

fn certified(certificate: &Certificate) -> Option<Arc<CertifiedKey>> {
    let chain = CertificateDer::pem_slice_iter(certificate.chain.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    let key = PrivateKeyDer::from_pem_slice(certificate.key.as_bytes()).ok()?;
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
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let spec = state
        .deployed
        .as_ref()
        .and_then(|d| crate::deploy::parse_toml(&d.source).ok())
        .unwrap_or_default();
    let mut routes: BTreeMap<String, Route> = traffic
        .sites
        .iter()
        .map(|(domain, site)| {
            let route = Route {
                service: site.service.clone(),
                port: Some(site.port),
                server: Some(site.server),
            };
            (domain.clone(), route)
        })
        .collect();
    routes.extend(spec.routes().into_iter().map(|(domain, service)| {
        let declared = spec.services.get(&service).and_then(|a| a.port());
        let port = declared.or_else(|| port_for(state.ports.get(&service)));
        let route = Route {
            service,
            port,
            server: None,
        };
        (domain, route)
    }));
    *front.routes.write().unwrap() = routes.clone();
    refresh_certs(front, &traffic);

    let me = server.cluster.me().await;
    let role = me.and_then(|me| traffic.entries.get(&me).copied());
    let public = role.is_some_and(|r| r.ports);
    if public && listeners.public.is_empty() {
        let (http, https) = ports();
        match (
            TcpListener::bind(("0.0.0.0", http)).await,
            TcpListener::bind(("0.0.0.0", https)).await,
        ) {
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
                *front.problem.write().unwrap() = None;
            }
            (plain, secure) => {
                let error = plain.err().or(secure.err()).map(|e| e.kind());
                *front.problem.write().unwrap() = Some(
                    match error {
                        Some(std::io::ErrorKind::AddrInUse) => "port_in_use",
                        Some(std::io::ErrorKind::PermissionDenied) => "port_denied",
                        _ => "port_failed",
                    }
                    .to_owned(),
                );
            }
        }
    } else if !public && !listeners.public.is_empty() {
        for task in listeners.public.drain(..) {
            task.abort();
        }
        front.listening.store(false, Ordering::Relaxed);
    }
    if !public {
        *front.problem.write().unwrap() = None;
    }

    let tunnel = role.and(traffic.tunnel.clone());
    if tunnel.is_some() && listeners.internal.is_none() {
        let listener = TcpListener::bind(("127.0.0.1", INTERNAL)).await?;
        listeners.internal = Some(tokio::spawn(accept(
            server.clone(),
            front.clone(),
            listener,
            Kind::Tunnel,
        )));
    } else if tunnel.is_none()
        && let Some(task) = listeners.internal.take()
    {
        task.abort();
    }
    keep_tunnel(server, tunnel.as_ref().map(|t| t.token.as_str())).await;

    if server.cluster.leading().await
        && traffic.entries.values().any(|e| e.ports)
        && !front.busy.swap(true, Ordering::SeqCst)
    {
        let server = server.clone();
        let front = front.clone();
        let domains: Vec<String> = routes.keys().cloned().collect();
        tokio::spawn(async move {
            certify(&server, &front, &domains).await;
            front.busy.store(false, Ordering::SeqCst);
        });
    }
    Ok(())
}

fn refresh_certs(front: &Front, traffic: &TrafficState) {
    let mut certs = front.certs.write().unwrap();
    certs.retain(|domain, _| traffic.certificates.contains_key(domain));
    for (domain, certificate) in &traffic.certificates {
        if certs
            .get(domain)
            .is_some_and(|(issued, _)| *issued == certificate.issued_at)
        {
            continue;
        }
        if let Some(key) = certified(certificate) {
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
                let Ok(Ok(stream)) =
                    tokio::time::timeout(Duration::from_secs(10), acceptor.accept(socket)).await
                else {
                    return;
                };
                serve(server, front, stream, client, kind).await;
            } else {
                serve(server, front, socket, client, kind).await;
            }
        });
    }
}

type Upstreams = Arc<tokio::sync::Mutex<HashMap<String, SendRequest<Body>>>>;

async fn serve<S>(server: Node, front: Arc<Front>, stream: S, client: SocketAddr, kind: Kind)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let upstreams: Upstreams = Arc::default();
    let service = service_fn(move |request: Request<Incoming>| {
        let (server, front, upstreams) = (server.clone(), front.clone(), upstreams.clone());
        async move {
            Ok::<_, Infallible>(handle(&server, &front, request, client, kind, &upstreams).await)
        }
    });
    let _ = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(30))
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await;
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

async fn handle(
    server: &Hosted,
    front: &Front,
    request: Request<Incoming>,
    client: SocketAddr,
    kind: Kind,
    upstreams: &Upstreams,
) -> Response<Body> {
    let path = request.uri().path().to_owned();
    if kind == Kind::Plain
        && let Some(token) = path.strip_prefix(CHALLENGE)
    {
        let traffic = server.cluster.traffic_state().await.unwrap_or_default();
        return match traffic.challenges.get(token) {
            Some(value) => page(StatusCode::OK, value),
            None => page(StatusCode::NOT_FOUND, "Unknown challenge"),
        };
    }
    let Some(host) = host_of(&request) else {
        return page(StatusCode::BAD_REQUEST, "No host");
    };
    let route = front.routes.read().unwrap().get(&host).cloned();
    let Some(Route {
        service,
        port,
        server: on,
    }) = route
    else {
        return page(
            StatusCode::NOT_FOUND,
            &format!("There's no service at {host}."),
        );
    };
    if kind == Kind::Plain && front.has_cert(&host) {
        let target = request
            .uri()
            .path_and_query()
            .map_or("/", |p| p.as_str())
            .to_owned();
        return Response::builder()
            .status(StatusCode::PERMANENT_REDIRECT)
            .header(header::LOCATION, format!("https://{host}{target}"))
            .body(Body::empty())
            .unwrap_or_default();
    }
    let Some(port) = port else {
        return page(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!("{service} isn't running yet."),
        );
    };
    let visitor = match kind {
        Kind::Tunnel => request
            .headers()
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok()?.parse::<IpAddr>().ok())
            .unwrap_or(client.ip()),
        _ => client.ip(),
    };
    let secure = kind != Kind::Plain;
    match forward(
        server, front, request, &service, port, on, visitor, &host, secure, upstreams,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            tracing::debug!(%error, service, "an entry request");
            page(
                StatusCode::BAD_GATEWAY,
                &format!("{service} isn't answering right now."),
            )
        }
    }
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

#[allow(clippy::too_many_arguments)]
async fn forward(
    server: &Hosted,
    front: &Front,
    mut request: Request<Incoming>,
    service: &str,
    port: u16,
    on: Option<u64>,
    visitor: IpAddr,
    host: &str,
    secure: bool,
    upstreams: &Upstreams,
) -> Result<Response<Body>> {
    let upgrade = request.headers().get(header::UPGRADE).cloned();
    let visitor_side = upgrade.is_some().then(|| hyper::upgrade::on(&mut request));
    let (mut parts, body) = request.into_parts();
    for name in HOP {
        parts.headers.remove(name);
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
        ("x-forwarded-host", host.to_owned()),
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
    let request = Request::from_parts(parts, Body::new(body));

    let reused = if upgrade.is_none() {
        let mut cached = upstreams.lock().await;
        cached.remove(host).filter(|sender| !sender.is_closed())
    } else {
        None
    };
    let mut sender = match reused {
        Some(sender) => sender,
        None => {
            let io = match on {
                Some(server_id) => mesh::open_on_server(server, service, port, server_id).await?,
                None => mesh::open(server, service, port, &front.turn(service), false).await?,
            };
            let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
                .await
                .map_err(AppError::internal)?;
            tokio::spawn(connection.with_upgrades());
            sender
        }
    };
    sender.ready().await.map_err(AppError::internal)?;
    let mut response = sender
        .send_request(request)
        .await
        .map_err(AppError::internal)?;
    if upgrade.is_none() {
        upstreams.lock().await.insert(host.to_owned(), sender);
    }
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
    Ok(response.map(Body::new))
}

async fn tunnel_running(server: &Hosted) -> bool {
    tunnel_container(server)
        .await
        .is_some_and(|(_, running)| running)
}

async fn tunnel_container(server: &Hosted) -> Option<(String, bool)> {
    let listed = server
        .services
        .docker(&[
            "ps",
            "--all",
            "--filter",
            &format!("name=^{TUNNEL}$"),
            "--format",
            "{{.Label \"innos.tunnel\"}}\t{{.State}}",
        ])
        .await
        .ok()?;
    let listed = String::from_utf8_lossy(&listed);
    let (spec, state) = listed.lines().next()?.split_once('\t')?;
    Some((spec.to_owned(), state == "running"))
}

async fn keep_tunnel(server: &Hosted, token: Option<&str>) {
    let have = tunnel_container(server).await;
    let Some(token) = token else {
        if have.is_some() {
            let _ = server.services.docker(&["rm", "--force", TUNNEL]).await;
        }
        return;
    };
    let spec: String = crate::visits::sha256(&format!("{CLOUDFLARED}\n{token}"))
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    match &have {
        Some((current, running)) if *current == spec && *running => return,
        Some(_) => {
            let _ = server.services.docker(&["rm", "--force", TUNNEL]).await;
        }
        None => {}
    }
    let started = server
        .services
        .docker(&[
            "run",
            "--detach",
            "--name",
            TUNNEL,
            "--network",
            "host",
            "--restart",
            "unless-stopped",
            "--label",
            &format!("{TUNNEL_LABEL}={spec}"),
            "--env",
            &format!("TUNNEL_TOKEN={token}"),
            CLOUDFLARED,
            "tunnel",
            "run",
        ])
        .await;
    if let Err(error) = started {
        tracing::warn!(%error, "starting the Cloudflare Tunnel connector");
    }
}

fn directory() -> String {
    std::env::var("INNOS_ACME_DIRECTORY")
        .unwrap_or_else(|_| LetsEncrypt::Production.url().to_owned())
}

async fn certify(server: &Hosted, front: &Front, domains: &[String]) {
    let traffic = server.cluster.traffic_state().await.unwrap_or_default();
    let now = innos::now();
    for domain in domains {
        let fresh = traffic
            .certificates
            .get(domain)
            .is_some_and(|c| c.expires_at > now + RENEW_WITHIN);
        if fresh {
            front.note(domain, "issued", None);
            continue;
        }
        let waiting = front
            .failed
            .lock()
            .unwrap()
            .get(domain)
            .is_some_and(|at| at.elapsed() < RETRY_AFTER);
        if waiting {
            continue;
        }
        front.note(domain, "issuing", None);
        match issue(server, domain).await {
            Ok(certificate) => {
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
                front
                    .failed
                    .lock()
                    .unwrap()
                    .insert(domain.clone(), Instant::now());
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

fn acme(error: instant_acme::Error) -> AppError {
    AppError::internal(format!("Let's Encrypt: {error}"))
}

async fn account(server: &Hosted) -> Result<Account> {
    let traffic = server.cluster.traffic_state().await.unwrap_or_default();
    if let Some(credentials) = traffic.acme {
        let credentials = serde_json::from_str(&credentials).map_err(AppError::internal)?;
        return Account::builder()
            .map_err(acme)?
            .from_credentials(credentials)
            .await
            .map_err(acme);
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
    server
        .cluster
        .traffic_change(TrafficChange::Acme(Some(credentials)))
        .await?;
    Ok(account)
}

async fn issue(server: &Hosted, domain: &str) -> Result<Certificate> {
    let account = account(server).await?;
    let identifiers = [Identifier::Dns(domain.to_owned())];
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
            return Err(AppError::internal(format!(
                "Let's Encrypt couldn't reach {domain} on port 80. Point it at an entry server with ports 80 and 443 open."
            )));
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
        refresh_certs(&front, &traffic);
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
        refresh_certs(&front, &traffic);
        assert!(!front.has_cert("app.example.com"));
    }
}
