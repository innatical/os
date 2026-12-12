use std::{
    fs, io,
    net::{IpAddr, SocketAddr},
    os::fd::AsRawFd,
    path::Path,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use aws_lc_rs::digest;
use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{HeaderValue, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use rcgen::{CertificateParams, DistinguishedName, KeyPair};
use rustls::{ServerConfig, crypto::aws_lc_rs as provider};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    sync::{Semaphore, mpsc, watch},
    time::{sleep, timeout},
};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

use crate::{
    desktop::Desktop,
    error::{AppError, Result},
    seats::{self, Opened, Seat},
    store::{Mode, Store},
    tls::write_private,
};

const PATIENCE: Duration = Duration::from_secs(10);
const TLS_HANDSHAKE: u8 = 0x16;
pub const ADMIN_SOCKET: &str = "/run/innos/admin.sock";

fn from_root(socket: &UnixStream) -> bool {
    socket.peer_cred().is_ok_and(|cred| cred.uid() == 0)
}

async fn revocation(revoked: Option<watch::Receiver<bool>>) {
    match revoked {
        Some(mut revoked) => {
            let _ = revoked.wait_for(|revoked| *revoked).await;
        }
        None => std::future::pending().await,
    }
}

pub struct Front {
    pub store: Store,
    pub setup: Router,
    pub dashboard: Router,
    pub desktop: Arc<Desktop>,
    pub tls: Arc<ServerConfig>,
}

pub fn private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let shared = ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]);
            ip.is_private() || ip.is_loopback() || ip.is_link_local() || shared
        }
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

pub fn local_certificate(data_dir: &Path) -> Result<(Vec<u8>, String)> {
    let dir = data_dir.join("local-tls");
    let (cert_path, key_path) = (dir.join("cert.pem"), dir.join("key.pem"));
    let load = || -> io::Result<_> {
        Ok((
            fs::read_to_string(&cert_path)?,
            fs::read_to_string(&key_path)?,
        ))
    };
    let (cert, key) = match load() {
        Ok(pair) => pair,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384)
                .map_err(AppError::internal)?;
            let host = sysinfo::System::host_name().unwrap_or_default();
            let names = [host.as_str(), "localhost"];
            let names: Vec<_> = names
                .into_iter()
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect();
            let mut params = CertificateParams::new(names).map_err(AppError::internal)?;
            params.distinguished_name = DistinguishedName::new();
            let cert = params.self_signed(&key).map_err(AppError::internal)?;
            fs::create_dir_all(&dir)?;
            write_private(&key_path, &key.serialize_pem())?;
            write_private(&cert_path, &cert.pem())?;
            (cert.pem(), key.serialize_pem())
        }
        Err(e) => return Err(e.into()),
    };
    let der = CertificateDer::from_pem_slice(cert.as_bytes()).map_err(AppError::internal)?;
    Ok((der.to_vec(), key))
}

pub fn fingerprint(cert: &[u8]) -> String {
    let hash = digest::digest(&digest::SHA256, cert);
    let bytes: Vec<_> = hash.as_ref().iter().map(|b| format!("{b:02X}")).collect();
    bytes.join(":")
}

pub fn local_tls(data_dir: &Path) -> Result<Arc<ServerConfig>> {
    let (cert, key) = local_certificate(data_dir)?;
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).map_err(AppError::internal)?;
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(AppError::internal)?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert)], key)
        .map_err(AppError::internal)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn redirect(url: &str) -> Response {
    match HeaderValue::from_str(url) {
        Ok(url) => {
            let headers = [
                (header::LOCATION, url),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ];
            (StatusCode::TEMPORARY_REDIRECT, headers).into_response()
        }
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

impl Front {
    pub async fn serve(self: Arc<Self>, listener: TcpListener) {
        let slots = Arc::new(Semaphore::new(1024));
        loop {
            let Ok((socket, client)) = listener.accept().await else {
                sleep(Duration::from_millis(100)).await;
                continue;
            };
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let front = self.clone();
            tokio::spawn(async move {
                let _slot = slot;
                if let Err(error) = front.handle(socket, client).await {
                    tracing::debug!(error, "connection");
                }
            });
        }
    }

    async fn handle(self: Arc<Self>, socket: TcpStream, client: SocketAddr) -> Result<(), String> {
        let mut first = [0];
        let peeked = timeout(PATIENCE, socket.peek(&mut first))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        if peeked == 0 {
            return Ok(());
        }
        if first[0] != TLS_HANDSHAKE {
            return self.http(socket, client, false).await;
        }
        let tls = TlsAcceptor::from(self.tls.clone()).accept(socket);
        let tls = timeout(PATIENCE, tls)
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        self.http(tls, client, true).await
    }

    async fn http(
        self: Arc<Self>,
        socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        client: SocketAddr,
        encrypted: bool,
    ) -> Result<(), String> {
        let service = service_fn(move |request: Request<Incoming>| {
            let front = self.clone();
            async move {
                let reply = front
                    .answer(request.map(Body::new), client, encrypted)
                    .await;
                Ok::<_, std::convert::Infallible>(reply)
            }
        });
        http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(60))
            .serve_connection(TokioIo::new(socket), service)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn answer(
        &self,
        mut request: Request<Body>,
        client: SocketAddr,
        encrypted: bool,
    ) -> Response {
        let mode = match self.store.mode().await {
            Ok(mode) => mode,
            Err(error) => return error.into_response(),
        };
        let router = match (mode, encrypted) {
            (Mode::Setup, false) if private(client.ip()) => &self.setup,
            (Mode::Local, true) => {
                let get = request.method() == axum::http::Method::GET;
                let path = request.uri().path().to_owned();
                let host = request
                    .headers()
                    .get(header::HOST)
                    .and_then(|v| v.to_str().ok())
                    .and_then(crate::embeds::host_name);
                if let Some(response) = self.desktop(get, &path, host.as_deref()).await {
                    return response;
                }
                &self.dashboard
            }
            (Mode::Local, false) => {
                let host = request
                    .headers()
                    .get(header::HOST)
                    .and_then(|v| v.to_str().ok());
                return match host {
                    Some(host) => redirect(&format!("https://{host}/")),
                    None => StatusCode::BAD_REQUEST.into_response(),
                };
            }
            (Mode::Cloud, _) => {
                return match self.store.link().await {
                    Ok(Some(link)) => redirect(&format!("https://{}/", link.address)),
                    _ => StatusCode::FORBIDDEN.into_response(),
                };
            }
            (Mode::Setup, _) => return StatusCode::FORBIDDEN.into_response(),
        };
        request.extensions_mut().insert(ConnectInfo(client));
        match router.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }
}

impl Front {
    pub async fn serve_admin(self: Arc<Self>, listener: UnixListener) {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                sleep(Duration::from_millis(100)).await;
                continue;
            };
            if !from_root(&socket) {
                continue;
            }
            tokio::spawn(self.clone().serve_unix(socket, None, None));
        }
    }

    pub async fn serve_seats(self: Arc<Self>, mut opened: mpsc::UnboundedReceiver<Opened>) {
        while let Some(opened) = opened.recv().await {
            let once = opened.once();
            let Opened {
                seat,
                listener,
                revoked,
                socket: path,
            } = opened;
            let front = self.clone();
            tokio::spawn(async move {
                let mut closed = revoked.clone();
                loop {
                    let accepted = tokio::select! {
                        accepted = listener.accept() => accepted,
                        _ = closed.wait_for(|revoked| *revoked) => return,
                    };
                    let Ok((socket, _)) = accepted else {
                        sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    if !from_root(&socket) {
                        tracing::warn!("refused a seat connection that didn't come from systemd");
                        continue;
                    }
                    tokio::spawn(front.clone().channel(socket, seat.clone(), revoked.clone()));
                    if once {
                        path.remove();
                        return;
                    }
                }
            });
        }
    }

    fn channel(
        self: Arc<Self>,
        socket: UnixStream,
        seat: Seat,
        revoked: watch::Receiver<bool>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(self.serve_channel(socket, seat, revoked))
    }

    async fn serve_channel(
        self: Arc<Self>,
        socket: UnixStream,
        seat: Seat,
        revoked: watch::Receiver<bool>,
    ) {
        let mut closed = revoked.clone();
        let mut socket = socket;
        loop {
            let op = tokio::select! {
                op = socket.read_u8() => op,
                _ = closed.wait_for(|revoked| *revoked) => return,
            };
            let Ok(op) = op else { return };
            let Ok((kept, given)) = seats::pair() else {
                return;
            };
            if seats::send_fd(&socket, given.as_raw_fd()).await.is_err() {
                return;
            }
            drop(given);
            match op {
                seats::NEW_CHANNEL => {
                    tokio::spawn(self.clone().channel(kept, seat.clone(), revoked.clone()));
                }
                seats::NEW_HTTP => {
                    tokio::spawn(self.clone().serve_unix(
                        kept,
                        Some(seat.clone()),
                        Some(revoked.clone()),
                    ));
                }
                _ => return,
            }
        }
    }

    async fn serve_unix(
        self: Arc<Self>,
        socket: UnixStream,
        seat: Option<Seat>,
        revoked: Option<watch::Receiver<bool>>,
    ) {
        let front = self.clone();
        let service = service_fn(move |request: Request<Incoming>| {
            let front = front.clone();
            let seat = seat.clone();
            async move {
                let reply = front.answer_local(request.map(Body::new), seat).await;
                Ok::<_, std::convert::Infallible>(reply)
            }
        });
        let connection = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(60))
            .serve_connection(TokioIo::new(socket), service);
        let mut connection = std::pin::pin!(connection);
        tokio::select! {
            served = connection.as_mut() => {
                if let Err(error) = served {
                    tracing::debug!(%error, "local connection");
                }
                return;
            }
            () = revocation(revoked) => {}
        }
        connection.as_mut().graceful_shutdown();
        let _ = timeout(PATIENCE, connection).await;
    }

    async fn answer_local(&self, mut request: Request<Body>, seat: Option<Seat>) -> Response {
        let router = match self.store.mode().await {
            Ok(Mode::Setup) => &self.setup,
            Ok(_) => {
                let get = request.method() == axum::http::Method::GET;
                let path = request.uri().path().to_owned();
                if get
                    && path == "/"
                    && let Some(page) = self.desktop.shell("'none'")
                {
                    return page;
                }
                if let Some(response) = self.desktop(get, &path, None).await {
                    return response;
                }
                &self.dashboard
            }
            Err(error) => return error.into_response(),
        };
        let loopback = SocketAddr::from(([127, 0, 0, 1], 0));
        request.extensions_mut().insert(ConnectInfo(loopback));
        if let Some(seat) = seat {
            request.extensions_mut().insert(seat);
        }
        match router.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }

    async fn desktop(&self, get: bool, path: &str, host: Option<&str>) -> Option<Response> {
        if !get || !self.desktop.ready() {
            return None;
        }
        match path {
            "/welcome" => self.desktop.shell("'none'"),
            "/" if self.store.has_users().await.unwrap_or(false) => {
                let frames = host.map_or("'none'".to_owned(), |host| format!("https://{host}:*"));
                self.desktop.shell(&frames)
            }
            path => path
                .strip_prefix("/desktop/")
                .map(|file| self.desktop.file(file).unwrap_or_else(not_found)),
        }
    }
}

fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_is_for_the_home_network() {
        for home in [
            "192.168.1.4",
            "10.0.0.2",
            "172.17.0.1",
            "127.0.0.1",
            "100.100.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.1.4",
        ] {
            assert!(private(home.parse().unwrap()), "{home}");
        }
        for public in [
            "203.0.113.9",
            "100.128.0.1",
            "172.32.0.1",
            "2001:db8::1",
            "::ffff:8.8.8.8",
        ] {
            assert!(!private(public.parse().unwrap()), "{public}");
        }
    }
}
