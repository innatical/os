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
    handover::{Carrying, Link, Local},
    services::{Services, Target},
};
use innos::error::{AppError, Result};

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
    service: String,
    address: String,
    name: String,
    tls: Arc<ClientConfig>,
    pool: Arc<net::Pool>,
}

impl Cluster {
    pub fn serve_services(&self, services: Arc<Services>) {
        let _ = self.services.set(services);
    }

    pub(super) async fn local_target(&self, name: &str) -> Option<Target> {
        self.services.get()?.target(name).await.ok().flatten()
    }

    pub async fn find_service(&self, name: &str) -> Option<(Target, Elsewhere)> {
        if !crate::services::valid_name(name) {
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
                            link.call("/services/target", &name, ASK).await.ok()?;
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
                service: name.to_owned(),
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

    pub fn forget_service(&self, name: &str) {
        self.found.0.lock().unwrap().remove(name);
    }

    pub(super) async fn service_request(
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
        let Some((service, rest)) = parts
            .uri
            .path_and_query()
            .map(PathAndQuery::as_str)
            .and_then(|path| path.strip_prefix("/service/"))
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
        let Some(target) = self.local_target(&service).await else {
            return (StatusCode::NOT_FOUND, "That service isn't on this server").into_response();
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
                tracing::warn!(%error, service, "service for another server");
                (StatusCode::BAD_GATEWAY, "The service isn't answering").into_response()
            }
        }
    }
}

impl Cluster {
    pub(super) async fn mesh_request(
        self: &Arc<Self>,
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
            .and_then(|(service, port)| Some((service.to_owned(), port.parse::<u16>().ok()?)));
        let Some((service, port)) = wanted else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Some(services) = self.services.get() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let reads = request.uri().query() == Some(READS);
        let round = match reads {
            true => services.round(&crate::services::reads(&service)),
            false => services.round(&service),
        };
        let open = match reads {
            true => crate::mesh::may_read(self, services, &service).await,
            false => {
                services.leases.ready().await;
                services.leases.open(&service)
            }
        };
        if !open {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        if request.uri().query() == Some(DATAGRAMS) {
            let Ok(Some(here)) = crate::public::Here::open(services, &service, port).await else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let upgrade = hyper::upgrade::on(&mut request);
            tokio::spawn(async move {
                if let Ok(upgraded) = upgrade.await {
                    here.relay(hyper_util::rt::TokioIo::new(upgraded)).await;
                }
            });
            return switching();
        }
        let copy = request.uri().query().and_then(|query| query.strip_prefix(COPY));
        let wanted = copy.filter(|copy| !copy.is_empty());
        let Ok(Some((found, address))) = services.mesh_copy(&service, port, wanted).await else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let named = copy.and_then(|_| HeaderValue::from_str(&found).ok());
        let Ok(Ok(socket)) =
            tokio::time::timeout(net::CONNECT, tokio::net::TcpStream::connect(address)).await
        else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let upgrade = hyper::upgrade::on(&mut request);
        let services = services.clone();
        let cluster = self.clone();
        tokio::spawn(async move {
            let Ok(upgraded) = upgrade.await else {
                return;
            };
            let caller = Link::over(upgraded, None);
            let _ = if reads {
                let carrying = Carrying::new(caller, Box::new(socket));
                crate::mesh::carry_reads(&cluster, &services, &service, round, carrying).await
            } else {
                let Ok(upstream) = Local::new(&services.leases, &service, socket) else {
                    return;
                };
                services.carry(&service, false, round, Carrying::new(caller, Box::new(upstream))).await
            };
        });
        let mut response = switching();
        if let Some(named) = named {
            response.headers_mut().insert(COPY_FOUND, named);
        }
        response
    }

    /// Dials one copy, or any when there's none to prefer, and says which one answered.
    pub async fn mesh_dial_copy(
        &self,
        server: u64,
        service: &str,
        port: u16,
        wanted: Option<&str>,
    ) -> Result<(hyper::upgrade::Upgraded, Option<String>)> {
        let wanted = wanted.unwrap_or_default();
        let response = self.ask_mesh(server, service, format!("/mesh/{service}/{port}?{COPY}{wanted}")).await?;
        let found = response.headers().get(COPY_FOUND).and_then(|v| v.to_str().ok()).map(str::to_owned);
        Ok((hyper::upgrade::on(response).await.map_err(AppError::internal)?, found))
    }

    pub async fn mesh_dial_datagrams(
        &self,
        server: u64,
        service: &str,
        port: u16,
    ) -> Result<hyper::upgrade::Upgraded> {
        self.dial(server, service, format!("/mesh/{service}/{port}?{DATAGRAMS}")).await
    }

    pub async fn mesh_dial(
        &self,
        server: u64,
        service: &str,
        port: u16,
    ) -> Result<hyper::upgrade::Upgraded> {
        self.dial(server, service, format!("/mesh/{service}/{port}")).await
    }

    pub async fn mesh_dial_reads(
        &self,
        server: u64,
        service: &str,
        port: u16,
    ) -> Result<hyper::upgrade::Upgraded> {
        self.dial(server, service, format!("/mesh/{service}/{port}?{READS}")).await
    }

    async fn dial(&self, server: u64, service: &str, path: String) -> Result<hyper::upgrade::Upgraded> {
        let response = self.ask_mesh(server, service, path).await?;
        hyper::upgrade::on(response).await.map_err(AppError::internal)
    }

    async fn ask_mesh(&self, server: u64, service: &str, path: String) -> Result<Response<Incoming>> {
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
            .uri(path)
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
                "{service} on {server} answered {}",
                response.status()
            )));
        }
        Ok(response)
    }
}

const COPY: &str = "copy=";
const COPY_FOUND: &str = "x-innos-copy";
const MESH: &str = "innos-mesh";
const READS: &str = "reads";
const DATAGRAMS: &str = "datagrams";

fn switching() -> Response {
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, MESH)
        .body(Body::empty())
        .unwrap_or_default()
}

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
        let uri = format!("/service/{}{path}", self.service)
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
