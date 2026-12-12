use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{Request, header},
};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::{ClientConfig, RootCertStore, ServerConfig, crypto::aws_lc_rs};
use rustls_pki_types::{CertificateDer, ServerName, pem::PemObject};
use serde::Serialize;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::watch,
    time::{sleep, timeout},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use yamux::Mode;

use crate::{
    error::{AppError, Result},
    gate::{Gate, Via},
    mux,
    remote::Remote,
    tls::Tls,
};

const ALPN: &[u8] = b"innatical-tunnel/1";
const CONNECT: Duration = Duration::from_secs(20);
const PING: Duration = Duration::from_secs(30);
const PINGS_PER_TICKET: u32 = 8;
const MAX_STREAMS: usize = 520;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Off,
    Certificate,
    Connecting,
    Online,
}

pub struct Tunnel {
    pub remote: Arc<Remote>,
    pub tls: Arc<Tls>,
    pub gate: Arc<Gate>,
    pub state: watch::Sender<State>,
    pub relay_ca: Option<Vec<u8>>,
    pub relay_connect: Option<String>,
    pub allowed: watch::Receiver<bool>,
}

fn failed(error: impl std::fmt::Display) -> AppError {
    AppError::Innatical(error.to_string())
}

impl Tunnel {
    pub async fn run(self) {
        let mut wait = Duration::from_secs(1);
        let mut changed = self.remote.access_changed();
        let mut allowed = self.allowed.clone();
        loop {
            changed.mark_unchanged();
            if !*allowed.borrow_and_update() {
                self.state.send_replace(State::Off);
                tokio::select! {
                    _ = allowed.changed() => {}
                    _ = changed.changed() => {}
                }
                continue;
            }
            let link = self.remote.accessible().await;
            let Some(link) = link else {
                self.state.send_replace(State::Off);
                if self.remote.unlinked().await
                    && let Err(error) = self.tls.forget()
                {
                    tracing::error!(%error, "removing the certificate");
                }
                let _ = timeout(Duration::from_secs(60), changed.changed()).await;
                continue;
            };
            let online = self.state.subscribe();
            let attempt = self.connect(&link.address);
            let result = tokio::select! {
                result = attempt => result,
                _ = changed.changed() => Ok(()),
                _ = allowed.wait_for(|allowed| !*allowed) => Ok(()),
            };
            if *online.borrow() == State::Online {
                wait = Duration::from_secs(1);
            }
            if let Err(error) = result {
                tracing::warn!(%error, "remote access");
            }
            self.state.send_replace(State::Connecting);
            tokio::select! {
                () = sleep(wait) => {}
                _ = changed.changed() => {}
            }
            wait = (wait * 2).min(Duration::from_secs(60));
        }
    }

    async fn certificate(&self, address: &str) -> Result<()> {
        if self.tls.load(address) && !self.tls.due() {
            return Ok(());
        }
        let usable = self.tls.load(address);
        if !usable {
            self.state.send_replace(State::Certificate);
        }
        let result = self.renew(address).await;
        match result {
            Err(error) if usable => {
                tracing::warn!(%error, "renewing the certificate");
                Ok(())
            }
            result => result,
        }
    }

    async fn renew(&self, address: &str) -> Result<()> {
        let request = Tls::request(address)?;
        for _ in 0..60 {
            if let Some(chain) = self.remote.certificate(&request.csr).await? {
                return self.tls.save(address, &request, &chain);
            }
            sleep(Duration::from_secs(5)).await;
        }
        Err(failed("the certificate is taking too long"))
    }

    fn connector(&self, dev_ca: Option<&str>) -> Result<TlsConnector> {
        let mut roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.into(),
        };
        let extra = dev_ca.map(str::as_bytes).or(self.relay_ca.as_deref());
        if let Some(pem) = extra {
            for cert in CertificateDer::pem_slice_iter(pem) {
                roots.add(cert.map_err(failed)?).map_err(failed)?;
            }
        }
        let provider = Arc::new(aws_lc_rs::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(failed)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![ALPN.to_vec()];
        Ok(TlsConnector::from(Arc::new(config)))
    }

    async fn connect(&self, address: &str) -> Result<()> {
        self.certificate(address).await?;
        self.state.send_replace(State::Connecting);
        let ticket = self.remote.ticket().await?;
        let target = self
            .relay_connect
            .clone()
            .or_else(|| self.remote.dev_relay())
            .unwrap_or_else(|| format!("{}:443", ticket.relay));
        let dev_ca = self.remote.dev_relay_ca(&ticket);
        let name = ServerName::try_from(ticket.relay.clone()).map_err(failed)?;
        let dial = async {
            let socket = TcpStream::connect(target).await.map_err(failed)?;
            socket.set_nodelay(true).map_err(failed)?;
            let tls = self
                .connector(dev_ca)?
                .connect(name, socket)
                .await
                .map_err(failed)?;
            let mut tls = BufReader::new(tls);
            tls.write_all(format!("{}\n", ticket.ticket).as_bytes())
                .await
                .map_err(failed)?;
            tls.flush().await.map_err(failed)?;
            let mut line = String::new();
            (&mut tls)
                .take(16)
                .read_line(&mut line)
                .await
                .map_err(failed)?;
            if line != "ok\n" {
                return Err(failed("the relay refused the connection"));
            }
            Ok(tls.into_inner())
        };
        let tls = timeout(CONNECT, dial).await.map_err(failed)??;
        let (opener, mut inbound, drive) = mux::start(tls, Mode::Server, MAX_STREAMS);
        let config = self.tls.server_config();
        let serve = async {
            while let Some(stream) = inbound.recv().await {
                let gate = self.gate.clone();
                let config = config.clone();
                tokio::spawn(async move {
                    if let Err(error) = visitor(stream, config, gate).await {
                        tracing::debug!(error, "visitor");
                    }
                });
            }
        };
        let control = async {
            let stream = opener.open().await.ok_or_else(|| failed("closed"))?;
            self.remote.finish_setup().await?;
            self.state.send_replace(State::Online);
            tracing::info!(address, "remote access is on");
            self.control(stream).await
        };
        tokio::select! {
            () = drive => Err(failed("the relay closed the connection")),
            () = serve => Err(failed("the relay closed the connection")),
            result = control => result,
        }
    }

    async fn control(&self, stream: mux::Stream) -> Result<()> {
        let mut stream = BufReader::new(stream);
        let mut pings = 0;
        loop {
            let line = if pings == PINGS_PER_TICKET {
                pings = 0;
                if self.tls.due() {
                    return Err(failed("reconnecting to renew the certificate"));
                }
                self.remote.ticket().await?.ticket
            } else {
                pings += 1;
                "ping".to_owned()
            };
            let exchange = async {
                stream.write_all(format!("{line}\n").as_bytes()).await?;
                stream.flush().await?;
                let mut reply = String::new();
                stream.read_line(&mut reply).await?;
                Ok::<_, std::io::Error>(reply)
            };
            let reply = timeout(CONNECT, exchange)
                .await
                .map_err(failed)?
                .map_err(failed)?;
            if reply != "ok\n" {
                return Err(failed("the relay stopped answering"));
            }
            sleep(PING).await;
        }
    }
}

async fn visitor(
    stream: mux::Stream,
    config: Arc<ServerConfig>,
    gate: Arc<Gate>,
) -> Result<(), String> {
    let mut stream = BufReader::new(stream);
    let mut client = String::new();
    let read = async {
        let mut limited = (&mut stream).take(64);
        limited.read_line(&mut client).await
    };
    timeout(CONNECT, read)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let client: SocketAddr = client.trim().parse().map_err(|_| "no client address")?;
    serve_tls(stream, client, config, gate, Via::Relay).await
}

pub async fn serve_tls(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    client: SocketAddr,
    config: Arc<ServerConfig>,
    gate: Arc<Gate>,
    via: Via,
) -> Result<(), String> {
    let tls = timeout(CONNECT, TlsAcceptor::from(config).accept(stream))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let name = tls.get_ref().1.server_name().map(str::to_ascii_lowercase);
    let Some(name) = name else {
        return Err("no server name".into());
    };
    let service = service_fn(move |request: Request<Incoming>| {
        let (gate, name) = (gate.clone(), name.clone());
        async move {
            let host = request
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(|h| h.trim_end_matches(":443").to_ascii_lowercase());
            let reply = if host.as_deref() == Some(&name) {
                gate.handle(request.map(Body::new), &name, client, via)
                    .await
            } else {
                Gate::misdirected()
            };
            Ok::<_, std::convert::Infallible>(reply)
        }
    });
    http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(60))
        .serve_connection(TokioIo::new(tls), service)
        .with_upgrades()
        .await
        .map_err(|e| e.to_string())
}
