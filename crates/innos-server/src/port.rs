use crate::{store::Hosting as _, tailscale::Snapshot};
use std::{
    fs, io,
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::Arc,
    time::Duration,
};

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
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, watch},
    time::{sleep, timeout},
};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

use innos::{
    error::{AppError, Result},
    store::{Mode, Store},
};

const PATIENCE: Duration = Duration::from_secs(10);
const TLS_HANDSHAKE: u8 = 0x16;

pub struct Port {
    pub store: Store,
    pub setup: Router,
    pub dashboard: Router,
    pub tls: Arc<ServerConfig>,
    pub tailnet: watch::Receiver<Snapshot>,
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
            innos::write_private(&key_path, &key.serialize_pem())?;
            innos::write_private(&cert_path, &cert.pem())?;
            (cert.pem(), key.serialize_pem())
        }
        Err(e) => return Err(e.into()),
    };
    let der = CertificateDer::from_pem_slice(cert.as_bytes()).map_err(AppError::internal)?;
    Ok((der.to_vec(), key))
}

pub use innos::fingerprint;

pub fn host_name(authority: &str) -> Option<String> {
    let authority: axum::http::uri::Authority = authority.parse().ok()?;
    Some(authority.host().to_owned())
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

impl Port {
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

    pub async fn serve_tls(
        self: Arc<Self>,
        stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        client: SocketAddr,
        config: Arc<ServerConfig>,
    ) -> Result<(), String> {
        let tls = timeout(PATIENCE, TlsAcceptor::from(config).accept(stream))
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
            .with_upgrades()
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
            (Mode::Local, true) => &self.dashboard,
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
                    Ok(Some(link)) if link.access => redirect(&format!("https://{}/", link.address)),
                    Ok(Some(_)) => match self.tailnet.borrow().panel_host() {
                        Some(host) => redirect(&format!("https://{host}/")),
                        None => StatusCode::FORBIDDEN.into_response(),
                    },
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
