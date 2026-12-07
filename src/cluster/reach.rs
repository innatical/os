use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    http::{HeaderValue, Request, StatusCode, Uri, header, uri::PathAndQuery},
    response::{IntoResponse, Response},
};
use futures_util::future::join_all;
use hyper::body::Incoming;
use openraft::async_runtime::WatchReceiver;
use rustls::ClientConfig;

use super::{Cluster, identity, net};
use crate::{
    apps::{Apps, Target},
    error::{AppError, Result},
};

const FRESH: Duration = Duration::from_secs(5);
const MISSING: Duration = Duration::from_secs(3);
const ASK: Duration = Duration::from_secs(3);
pub const HOST: &str = "x-innos-host";

type Places = Vec<(u64, Target)>;

#[derive(Default)]
pub(super) struct Found(
    pub(super) std::sync::Mutex<HashMap<String, (Places, Instant)>>,
    std::sync::atomic::AtomicUsize,
);

#[derive(Clone)]
pub struct Elsewhere {
    pub server: u64,
    app: String,
    address: String,
    name: String,
    tls: Arc<ClientConfig>,
    pool: Arc<net::Pool>,
}

impl Cluster {
    pub fn serve_apps(&self, apps: Arc<Apps>) {
        let _ = self.apps.set(apps);
    }

    pub(super) async fn local_target(&self, name: &str) -> Option<Target> {
        self.apps.get()?.target(name).await.ok().flatten()
    }

    pub async fn find_app(&self, name: &str) -> Option<(Target, Elsewhere)> {
        if !crate::apps::valid_name(name) {
            return None;
        }
        let running = self.running.read().await.clone()?;
        let me = running.identity.node;
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        let members: Vec<(u64, super::Member)> = membership
            .membership()
            .nodes()
            .filter(|(id, _)| **id != me)
            .map(|(id, member)| (*id, member.clone()))
            .collect();
        let remembered = {
            let found = self.found.0.lock().unwrap();
            found.get(name).cloned()
        };
        let places = match remembered {
            Some((places, until)) if until > Instant::now() => places,
            _ => {
                let asked = join_all(members.iter().map(|(id, member)| {
                    let tls = running.tls.clone();
                    async move {
                        let mut link =
                            net::Link::new(&member.address, &identity::node_name(*id), tls);
                        let target: Option<Target> =
                            link.call("/apps/target", &name, ASK).await.ok()?;
                        Some((*id, target?))
                    }
                }))
                .await;
                let mut places: Places = asked.into_iter().flatten().collect();
                places.sort_by_key(|(id, _)| *id);
                let lasts = if places.is_empty() { MISSING } else { FRESH };
                let mut found = self.found.0.lock().unwrap();
                found.retain(|_, (_, until)| *until > Instant::now());
                found.insert(name.to_owned(), (places.clone(), Instant::now() + lasts));
                places
            }
        };
        let up: Places = places
            .iter()
            .filter(|(id, t)| t.up && !self.down(*id))
            .cloned()
            .collect();
        let choices = if up.is_empty() { places } else { up };
        if choices.is_empty() {
            return None;
        }
        let turn = self
            .found
            .1
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (server, target) = choices[turn % choices.len()].clone();
        let (_, member) = members.into_iter().find(|(id, _)| *id == server)?;
        Some((
            target,
            Elsewhere {
                server,
                app: name.to_owned(),
                address: member.address,
                name: identity::node_name(server),
                tls: running.tls.clone(),
                pool: self.pool.clone(),
            },
        ))
    }

    pub fn copies_elsewhere(&self, name: &str) -> usize {
        self.found
            .0
            .lock()
            .unwrap()
            .get(name)
            .filter(|(_, until)| *until > Instant::now())
            .map_or(0, |(places, _)| places.iter().filter(|(_, t)| t.up).count())
    }

    pub fn forget_app(&self, name: &str) {
        self.found.0.lock().unwrap().remove(name);
    }

    pub(super) async fn app_request(
        &self,
        peer: Option<String>,
        address: SocketAddr,
        request: Request<Incoming>,
    ) -> Response {
        let Some(peer) = peer else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        if !self.is_member(&peer).await {
            return StatusCode::FORBIDDEN.into_response();
        }
        let (mut parts, body) = request.into_parts();
        let Some((app, rest)) = parts
            .uri
            .path_and_query()
            .map(PathAndQuery::as_str)
            .and_then(|path| path.strip_prefix("/app/"))
            .map(|path| match path.find(['/', '?']) {
                Some(at) => (path[..at].to_owned(), path[at..].to_owned()),
                None => (path.to_owned(), String::new()),
            })
        else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let rest = if rest.starts_with('/') {
            rest
        } else {
            format!("/{rest}")
        };
        let Ok(uri) = rest.parse::<Uri>() else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Some(target) = self.local_target(&app).await else {
            return (StatusCode::NOT_FOUND, "That app isn't on this server").into_response();
        };
        let host = parts
            .headers
            .remove(HOST)
            .and_then(|value| value.to_str().ok().map(str::to_owned))
            .unwrap_or_default();
        let client = parts
            .headers
            .remove(net::CLIENT)
            .and_then(|value| value.to_str().ok()?.parse().ok())
            .unwrap_or(address);
        if let Ok(value) = HeaderValue::from_str(&host) {
            parts.headers.insert(header::HOST, value);
        }
        parts.uri = uri;
        let request = Request::from_parts(parts, Body::new(body));
        match crate::gate::proxy(request, target.port, &host, client).await {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(%error, app, "app for another server");
                (StatusCode::BAD_GATEWAY, "The app isn't answering").into_response()
            }
        }
    }
}

impl Cluster {
    pub(super) async fn mesh_request(
        &self,
        peer: Option<String>,
        mut request: Request<Incoming>,
    ) -> Response {
        let Some(peer) = peer else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        if !self.is_member(&peer).await {
            return StatusCode::FORBIDDEN.into_response();
        }
        let wanted = request
            .uri()
            .path()
            .strip_prefix("/mesh/")
            .and_then(|rest| rest.split_once('/'))
            .and_then(|(app, port)| Some((app.to_owned(), port.parse::<u16>().ok()?)));
        let Some((app, port)) = wanted else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Some(apps) = self.apps.get() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Ok(Some(address)) = apps.mesh_address(&app, port).await else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Ok(Ok(mut socket)) =
            tokio::time::timeout(net::CONNECT, tokio::net::TcpStream::connect(address)).await
        else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let upgrade = hyper::upgrade::on(&mut request);
        tokio::spawn(async move {
            if let Ok(upgraded) = upgrade.await {
                let mut upgraded = hyper_util::rt::TokioIo::new(upgraded);
                let _ = tokio::io::copy_bidirectional(&mut upgraded, &mut socket).await;
            }
        });
        Response::builder()
            .status(StatusCode::SWITCHING_PROTOCOLS)
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, MESH)
            .body(Body::empty())
            .unwrap_or_default()
    }

    pub async fn mesh_dial(
        &self,
        server: u64,
        app: &str,
        port: u16,
    ) -> Result<hyper::upgrade::Upgraded> {
        let running = self
            .running
            .read()
            .await
            .clone()
            .ok_or_else(|| AppError::internal("no cluster"))?;
        let member = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .nodes()
            .find(|(id, _)| **id == server)
            .map(|(_, member)| member.clone())
            .ok_or_else(|| AppError::internal("not a member"))?;
        let name = identity::node_name(server);
        let mut sender = net::connect(&member.address, &name, running.tls.clone()).await?;
        let request = Request::builder()
            .uri(format!("/mesh/{app}/{port}"))
            .header(header::HOST, &name)
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, MESH)
            .body(Body::empty())
            .map_err(AppError::internal)?;
        let response = sender
            .send_request(request)
            .await
            .map_err(AppError::internal)?;
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            return Err(AppError::internal(format!(
                "{app} on {server} answered {}",
                response.status()
            )));
        }
        hyper::upgrade::on(response)
            .await
            .map_err(AppError::internal)
    }
}

const MESH: &str = "innos-mesh";

impl Elsewhere {
    pub async fn send(
        &self,
        mut request: Request<Body>,
        host: &str,
        client: SocketAddr,
    ) -> Result<Response<Incoming>> {
        let path = request
            .uri()
            .path_and_query()
            .map_or("/", PathAndQuery::as_str);
        let uri = format!("/app/{}{path}", self.app)
            .parse::<Uri>()
            .map_err(AppError::internal)?;
        *request.uri_mut() = uri;
        let headers = request.headers_mut();
        headers.insert(
            header::HOST,
            HeaderValue::from_str(&self.name).map_err(AppError::internal)?,
        );
        headers.insert(
            HOST,
            HeaderValue::from_str(host).map_err(AppError::internal)?,
        );
        headers.insert(
            net::CLIENT,
            HeaderValue::from_str(&client.to_string()).map_err(AppError::internal)?,
        );
        Ok(self
            .pool
            .send(&self.address, &self.name, self.tls.clone(), request)
            .await?)
    }
}
