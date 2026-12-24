use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use http::{HeaderValue, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo},
};
use innos_ui_client::{Reply, Transport, message};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{handshake::derive_accept_key, protocol::Role},
};

use crate::{
    cloud,
    saved::{Access, Saved, Servers, Visit},
    tls,
};

const CONNECT: Duration = Duration::from_secs(10);
const LIMIT: Duration = Duration::from_secs(15 * 60);
const OPEN: Duration = Duration::from_secs(30);

pub type Socket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

/// An HTTPS client for one server, or for innatical without a pinned certificate.
#[derive(Clone)]
pub struct Web {
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    refused: tls::Refused,
    pinned: bool,
}

/// The server's certificate isn't from a public authority.
#[derive(Debug)]
pub struct Untrusted(pub String);

impl std::fmt::Display for Untrusted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the server's certificate isn't trusted. Its fingerprint is {}",
            self.0
        )
    }
}

impl std::error::Error for Untrusted {}

impl Web {
    pub fn new(fingerprint: Option<String>) -> Result<Self> {
        let pinned = fingerprint.is_some();
        let (config, refused) = tls::config(fingerprint)?;
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(CONNECT));
        let connector = HttpsConnectorBuilder::new()
            .with_tls_config(config)
            .https_or_http()
            .enable_http1()
            .wrap_connector(http);
        Ok(Self {
            client: Client::builder(TokioExecutor::new()).build(connector),
            refused,
            pinned,
        })
    }

    pub async fn send(&self, mut request: Request<Vec<u8>>) -> Result<Response<Vec<u8>>> {
        let host = request.uri().host().unwrap_or_default().to_owned();
        request.headers_mut().insert(
            header::USER_AGENT,
            HeaderValue::from_static(concat!("innos-cli/", env!("CARGO_PKG_VERSION"))),
        );
        let work = async {
            let sent = self
                .client
                .request(request.map(|body| Full::new(Bytes::from(body))))
                .await;
            let (parts, body) = sent?.into_parts();
            let bytes = body.collect().await?.to_bytes().to_vec();
            anyhow::Ok(Response::from_parts(parts, bytes))
        };
        let result = tokio::time::timeout(LIMIT, work)
            .await
            .map_err(|_| anyhow!("{host} took too long to answer"))?;
        result.map_err(|error| match self.refused.lock().unwrap().take() {
            Some(_) if self.pinned => anyhow!(
                "{host}'s certificate changed. If you expected that, connect to it again with: inn os connect {host}"
            ),
            Some(found) => Untrusted(found).into(),
            None => anyhow!("couldn't reach {host}: {}", root(&error)),
        })
    }
}

fn root(error: &anyhow::Error) -> String {
    error.root_cause().to_string()
}

/// Sends the API client's requests with a saved server's access.
pub struct Line {
    web: Web,
    saved: Arc<Mutex<Saved>>,
    renewed: Arc<AtomicBool>,
    keep: bool,
}

impl Line {
    pub fn new(saved: Saved, keep: bool) -> Result<Self> {
        Ok(Self {
            web: Web::new(saved.fingerprint.clone())?,
            saved: Arc::new(Mutex::new(saved)),
            renewed: Arc::default(),
            keep,
        })
    }

    /// Opens a WebSocket at an address with a ticket in it, which a request just before this got.
    pub async fn socket(&self, url: &str) -> Result<Socket> {
        let now = self.saved.lock().unwrap().clone();
        let mut random = [0u8; 16];
        aws_lc_rs::rand::fill(&mut random).map_err(|_| anyhow!("no randomness"))?;
        let key = STANDARD.encode(random);
        let request = Request::get(url)
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, &key)
            .body(Vec::new())?;
        let request = match &now.access {
            Access::Cloud {
                visit: Some(visit), ..
            } => through(&request, &now.address, &visit.cookie)?,
            _ => request,
        };
        let request = request.map(|body| Full::new(Bytes::from(body)));
        let work = async {
            let reply = self.web.client.request(request).await?;
            let status = reply.status();
            if status != StatusCode::SWITCHING_PROTOCOLS {
                let body = reply.into_body().collect().await?.to_bytes().to_vec();
                let code = code(&Response::new(body));
                if let Some(text) = code.as_deref().and_then(message) {
                    bail!("{text}");
                }
                if matches!(
                    status,
                    StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                ) {
                    bail!("that server can't do this yet. Update it first, with: inn os updates");
                }
                bail!("{} answered {status}", now.name);
            }
            let accepted = reply
                .headers()
                .get(header::SEC_WEBSOCKET_ACCEPT)
                .is_some_and(|found| found.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes());
            if !accepted {
                bail!("{} didn't open the connection properly", now.name);
            }
            Ok(TokioIo::new(hyper::upgrade::on(reply).await?))
        };
        let io = tokio::time::timeout(OPEN, work)
            .await
            .map_err(|_| anyhow!("{} took too long to answer", now.name))??;
        Ok(WebSocketStream::from_raw_socket(io, Role::Client, None).await)
    }
}

impl Transport for Line {
    fn send(&self, request: Request<Vec<u8>>) -> Reply {
        let (web, saved, renewed, keep) = (
            self.web.clone(),
            self.saved.clone(),
            self.renewed.clone(),
            self.keep,
        );
        Box::pin(async move {
            let now = saved.lock().unwrap().clone();
            let reply = match &now.access {
                Access::Cloud { id, visit } => {
                    let cookie = match visit {
                        Some(visit) => visit.cookie.clone(),
                        None => renew(&web, &saved, id, &renewed, keep).await?,
                    };
                    let reply = web.send(through(&request, &now.address, &cookie)?).await?;
                    if again(&reply) && !renewed.load(Relaxed) {
                        let cookie = renew(&web, &saved, id, &renewed, keep).await?;
                        web.send(through(&request, &now.address, &cookie)?).await?
                    } else {
                        reply
                    }
                }
                _ => web.send(request).await?,
            };
            if reply.status().is_redirection() {
                bail!(
                    "{} wants a secure connection. Connect to its https:// address",
                    now.name
                );
            }
            if reply.status() == StatusCode::UNAUTHORIZED
                && code(&reply).as_deref() != Some("invalid_credentials")
            {
                match &now.access {
                    Access::Developer { .. } => bail!(
                        "{} didn't accept the developer token for this. They only deploy, read logs and install apps, \
                         so sign in for the rest with: inn os connect {}",
                        now.name,
                        now.address
                    ),
                    Access::Session { token, .. } if !token.is_empty() => {
                        bail!(
                            "{} signed you out. Sign in again with: inn os connect {}",
                            now.name,
                            now.address
                        )
                    }
                    Access::Session { .. } => {}
                    Access::Cloud { .. } => bail!("{} didn't accept your innaticalID", now.name),
                }
            }
            Ok(reply)
        })
    }
}

fn code(reply: &Response<Vec<u8>>) -> Option<String> {
    let body: serde_json::Value = serde_json::from_slice(reply.body()).ok()?;
    body["error"].as_str().map(str::to_owned)
}

/// Whether a newer visit may get past this, because the old one ended or the sign-in behind it is too old.
fn again(reply: &Response<Vec<u8>>) -> bool {
    match reply.status() {
        StatusCode::UNAUTHORIZED => true,
        StatusCode::FORBIDDEN => code(reply).as_deref() == Some("reauthentication_required"),
        _ => false,
    }
}

fn through(request: &Request<Vec<u8>>, address: &str, cookie: &str) -> Result<Request<Vec<u8>>> {
    let mut request = request.clone();
    let headers = request.headers_mut();
    headers.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("{}={cookie}", cloud::VISIT))?,
    );
    headers.insert(header::ORIGIN, HeaderValue::from_str(address)?);
    Ok(request)
}

async fn renew(
    web: &Web,
    saved: &Mutex<Saved>,
    id: &str,
    renewed: &AtomicBool,
    keep: bool,
) -> Result<String> {
    renewed.store(true, Relaxed);
    let address = saved.lock().unwrap().address.clone();
    let visit: Visit = cloud::Account::open()
        .await?
        .visit(web, id, &address)
        .await?;
    let cookie = visit.cookie.clone();
    let access = Access::Cloud {
        id: id.to_owned(),
        visit: Some(visit),
    };
    saved.lock().unwrap().access = access.clone();
    if keep {
        Servers::change(|servers| {
            if let Some(kept) = servers.servers.iter_mut().find(|s| s.address == address) {
                kept.access = access;
            }
        })?;
    }
    Ok(cookie)
}
