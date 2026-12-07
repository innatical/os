use std::{
    collections::HashMap,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex as Held},
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    http::{Request, StatusCode, header, uri::Authority},
    response::{IntoResponse, Response},
};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::ServerConfig;
use tokio::{
    net::TcpListener,
    sync::Mutex,
    time::{sleep, timeout},
};
use tokio_rustls::TlsAcceptor;

use crate::{
    apps::Apps,
    cluster::Cluster,
    error::{AppError, Result},
    gate,
    store::{Mode, Screen, Store},
    visits,
};

const PATIENCE: Duration = Duration::from_secs(10);
const TICKET: Duration = Duration::from_secs(60);
const VISIT: Duration = Duration::from_secs(12 * 60 * 60);

#[derive(Default)]
struct Passes(Held<HashMap<Vec<u8>, (String, Instant)>>);

impl Passes {
    fn issue(&self, name: &str, lasts: Duration) -> Result<String> {
        let secret = visits::random()?;
        let mut held = self.0.lock().unwrap();
        held.retain(|_, (_, until)| *until > Instant::now());
        held.insert(
            visits::sha256(&secret),
            (name.to_owned(), Instant::now() + lasts),
        );
        Ok(secret)
    }

    fn redeem(&self, secret: &str, name: &str) -> bool {
        let taken = self.0.lock().unwrap().remove(&visits::sha256(secret));
        taken.is_some_and(|(held, until)| held == name && until > Instant::now())
    }

    fn holds(&self, secret: &str, name: &str) -> bool {
        let held = self.0.lock().unwrap();
        held.get(&visits::sha256(secret))
            .is_some_and(|(held, until)| held == name && *until > Instant::now())
    }
}

pub struct Embeds {
    pub apps: Arc<Apps>,
    pub cluster: Arc<Cluster>,
    pub store: Store,
    pub tls: Arc<ServerConfig>,
    pub listen: SocketAddr,
    open: Mutex<HashMap<String, u16>>,
    tickets: Passes,
    visits: Passes,
}

pub fn host_name(authority: &str) -> Option<String> {
    let authority: Authority = authority.parse().ok()?;
    Some(authority.host().to_owned())
}

impl Embeds {
    pub fn new(
        apps: Arc<Apps>,
        cluster: Arc<Cluster>,
        store: Store,
        tls: Arc<ServerConfig>,
        listen: SocketAddr,
    ) -> Self {
        Self {
            apps,
            cluster,
            store,
            tls,
            listen,
            open: Mutex::default(),
            tickets: Passes::default(),
            visits: Passes::default(),
        }
    }

    pub async fn url(self: &Arc<Self>, name: &str, host: &str) -> Result<String> {
        if self.store.mode().await? != Mode::Local {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "not_found"));
        }
        let target = gate::locate(&self.apps, &self.cluster, name).await?;
        let Some((target, _)) = target.filter(|(target, _)| opens_here(target)) else {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "app_not_found"));
        };
        let host = host_name(host).ok_or(AppError::Api(StatusCode::BAD_REQUEST, "invalid_host"))?;
        let port = self.listen_for(name).await?;
        let base = format!("{host}:{port}");
        Ok(match target.screen {
            None => format!("https://{base}/"),
            Some(screen) => {
                let ticket = self.tickets.issue(name, TICKET)?;
                match screen {
                    Screen::Page => format!("https://{base}{}?ticket={ticket}", gate::ENTER),
                    Screen::Windows => format!("wss://{base}{}?ticket={ticket}", gate::SOCKET),
                }
            }
        })
    }

    async fn listen_for(self: &Arc<Self>, name: &str) -> Result<u16> {
        let mut open = self.open.lock().await;
        if let Some(port) = open.get(name) {
            return Ok(*port);
        }
        let saved = self.store.secure_port(name).await?;
        let listener = match saved {
            Some(port) => match TcpListener::bind((self.listen.ip(), port)).await {
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => None,
                bound => Some(bound?),
            },
            None => None,
        };
        let listener = match listener {
            Some(listener) => listener,
            None => {
                let listener = TcpListener::bind((self.listen.ip(), 0)).await?;
                self.store
                    .set_secure_port(name, listener.local_addr()?.port())
                    .await?;
                listener
            }
        };
        let port = listener.local_addr()?.port();
        tokio::spawn(self.clone().serve(name.to_owned(), listener));
        open.insert(name.to_owned(), port);
        Ok(port)
    }

    async fn serve(self: Arc<Self>, name: String, listener: TcpListener) {
        let name: Arc<str> = name.into();
        loop {
            let Ok((socket, client)) = listener.accept().await else {
                sleep(Duration::from_millis(100)).await;
                continue;
            };
            let (embeds, name) = (self.clone(), name.clone());
            tokio::spawn(async move {
                let accept = TlsAcceptor::from(embeds.tls.clone()).accept(socket);
                let Ok(Ok(tls)) = timeout(PATIENCE, accept).await else {
                    return;
                };
                let service = service_fn(move |request: Request<Incoming>| {
                    let (embeds, name) = (embeds.clone(), name.clone());
                    async move {
                        let reply = embeds.answer(&name, request.map(Body::new), client).await;
                        Ok::<_, std::convert::Infallible>(reply)
                    }
                });
                let served = http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(60))
                    .serve_connection(TokioIo::new(tls), service)
                    .with_upgrades()
                    .await;
                if let Err(error) = served {
                    tracing::debug!(%error, "embedded app visitor");
                }
            });
        }
    }

    async fn answer(&self, name: &str, request: Request<Body>, client: SocketAddr) -> Response {
        let host = request
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let local = matches!(self.store.mode().await, Ok(Mode::Local));
        let (target, upstream) = match gate::locate(&self.apps, &self.cluster, name).await {
            Ok(Some((target, upstream))) if local && opens_here(&target) => (target, upstream),
            _ => return (StatusCode::NOT_FOUND, "That app isn't open here").into_response(),
        };
        let Some(parent) = host_name(&host).map(|h| self.desktop(&h)) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if let Some(screen) = target.screen
            && let Some(refused) = self.refuse(name, screen, &request)
        {
            return refused;
        }
        match gate::relay(request, &upstream, &host, client).await {
            Ok(mut response) => {
                gate::framed_by(response.headers_mut(), &parent);
                response
            }
            Err(error) => {
                tracing::warn!(%error, app = name, "embedded app");
                (StatusCode::BAD_GATEWAY, "The app isn't answering").into_response()
            }
        }
    }

    fn refuse(&self, name: &str, screen: Screen, request: &Request<Body>) -> Option<Response> {
        let cookie_name = format!("{}screen_{name}", gate::OURS);
        let path = request.uri().path();
        let redeemed =
            || gate::ticket(request.uri()).is_some_and(|secret| self.tickets.redeem(secret, name));
        let again =
            || (StatusCode::FORBIDDEN, "Open the app again from the desktop").into_response();
        match (screen, path) {
            (Screen::Windows, gate::SOCKET) if redeemed() => None,
            (Screen::Windows, _) => Some(again()),
            (Screen::Page, gate::ENTER) if redeemed() => {
                Some(match self.visits.issue(name, VISIT) {
                    Ok(visit) => {
                        let cookie = gate::set_cookie(&cookie_name, &visit, VISIT.as_secs());
                        gate::redirect("/", &[cookie])
                    }
                    Err(_) => again(),
                })
            }
            (Screen::Page, _) => match gate::cookie(request.headers(), &cookie_name) {
                Some(visit) if self.visits.holds(&visit, name) => None,
                _ => Some(again()),
            },
        }
    }

    fn desktop(&self, host: &str) -> String {
        match self.listen.port() {
            443 => format!("https://{host}"),
            port => format!("https://{host}:{port}"),
        }
    }
}

fn opens_here(target: &crate::apps::Target) -> bool {
    target.embed || target.screen == Some(Screen::Windows)
}
