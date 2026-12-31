use std::{
    future::Future,
    io::Cursor,
    net::SocketAddr,
    sync::{Arc, Weak},
    time::Duration,
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode, body::Bytes, client::conn::http1::SendRequest, header,
    server::conn::http1, service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use openraft::{
    OptionalSend, Snapshot,
    errors::{NetworkError, RPCError, RaftError, ReplicationClosed, StreamingError, Unreachable},
    network::{RPCOption, RaftNetworkFactory, v2::RaftNetworkV2},
    raft::{
        AppendEntriesRequest, AppendError, AppendResult, ConflictHint, SnapshotResponse,
        TransferLeaderRequest, TransferLeaderResponse, VoteRequest, VoteResponse,
    },
    type_config::alias::{LogIdOf, SnapshotMetaOf, SnapshotOf, VoteOf},
};
use rustls::{ClientConfig, ServerConfig};
use rustls_pki_types::ServerName;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use super::{Cluster, Member, Types, identity};
use crate::handover::Records;
use innos::error::{AppError, Result};

pub(super) const CONNECT: Duration = Duration::from_secs(3);
const SILENT_FOR: Duration = Duration::from_secs(10);
const REQUEST: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_SNAPSHOT: usize = 1024 * 1024 * 1024;

pub struct Link {
    address: String,
    name: String,
    tls: Arc<ClientConfig>,
    sender: Option<SendRequest<Full<Bytes>>>,
}

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("can't reach {0}")]
    Unreachable(String),
    #[error("{0}")]
    Failed(String),
    #[error("refused with {0}")]
    Status(StatusCode, Bytes),
}

impl From<CallError> for AppError {
    fn from(error: CallError) -> Self {
        match error {
            CallError::Status(status, body) => {
                let code = serde_json::from_slice::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v["error"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                const PASSED_ON: [&str; 7] = [
                    "invalid_token",
                    "no_leader",
                    "primary_online",
                    "cannot_remove_self",
                    "server_not_found",
                    "membership_changing",
                    "no_one_to_hand_over",
                ];
                match PASSED_ON.iter().find(|known| **known == code) {
                    Some(known) => AppError::Api(status, known),
                    None => AppError::Internal(format!("cluster request refused with {status}")),
                }
            }
            CallError::Unreachable(address) => {
                tracing::warn!(address, "cluster server unreachable");
                AppError::Api(StatusCode::BAD_GATEWAY, "server_unreachable")
            }
            CallError::Failed(reason) => AppError::Internal(reason),
        }
    }
}

impl Link {
    pub fn new(address: &str, name: &str, tls: Arc<ClientConfig>) -> Self {
        Self {
            address: address.to_owned(),
            name: name.to_owned(),
            tls,
            sender: None,
        }
    }

    pub async fn connect(&mut self) -> Result<SocketAddr, CallError> {
        let unreachable = || CallError::Unreachable(self.address.clone());
        let tcp = timeout(CONNECT, TcpStream::connect(&self.address))
            .await
            .map_err(|_| unreachable())?
            .map_err(|_| unreachable())?;
        notice_silence(&tcp);
        let local = tcp.local_addr().map_err(|_| unreachable())?;
        let name = ServerName::try_from(self.name.clone())
            .map_err(|e| CallError::Failed(e.to_string()))?;
        let tls = timeout(
            CONNECT,
            TlsConnector::from(self.tls.clone()).connect(name, tcp),
        )
        .await
        .map_err(|_| unreachable())?
        .map_err(|e| CallError::Failed(format!("{}: {e}", self.address)))?;
        let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .map_err(|e| CallError::Failed(e.to_string()))?;
        tokio::spawn(connection);
        self.sender = Some(sender);
        Ok(local)
    }

    pub async fn call<B: Serialize, T: DeserializeOwned>(
        &mut self,
        path: &str,
        body: &B,
        wait: Duration,
    ) -> Result<T, CallError> {
        let json = serde_json::to_vec(body).map_err(|e| CallError::Failed(e.to_string()))?;
        self.send(path, "application/json", Bytes::from(json), wait)
            .await
    }

    async fn send<T: DeserializeOwned>(
        &mut self,
        path: &str,
        kind: &'static str,
        body: Bytes,
        wait: Duration,
    ) -> Result<T, CallError> {
        if self.sender.as_ref().is_none_or(|s| s.is_closed()) {
            self.connect().await?;
        }
        let request = Request::post(path)
            .header(header::HOST, &self.name)
            .header(header::CONTENT_TYPE, kind)
            .body(Full::new(body))
            .map_err(|e| CallError::Failed(e.to_string()))?;
        let sender = self.sender.as_mut().expect("connected");
        let sent = async {
            sender.ready().await?;
            let response = sender.send_request(request).await?;
            let status = response.status();
            let body = Limited::new(response.into_body(), MAX_BODY)
                .collect()
                .await
                .map_err(|e| CallError::Failed(e.to_string()))?
                .to_bytes();
            Ok::<_, CallError>((status, body))
        };
        let result = timeout(wait, sent).await;
        let (status, body) = match result {
            Ok(Ok(reply)) => reply,
            Ok(Err(error)) => {
                self.sender = None;
                return Err(error);
            }
            Err(_) => {
                self.sender = None;
                return Err(CallError::Unreachable(self.address.clone()));
            }
        };
        if !status.is_success() {
            return Err(CallError::Status(status, body));
        }
        serde_json::from_slice(&body).map_err(|e| CallError::Failed(e.to_string()))
    }
}

impl From<hyper::Error> for CallError {
    fn from(error: hyper::Error) -> Self {
        CallError::Failed(error.to_string())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
enum AppendReply {
    Accepted(Option<LogIdOf<Types>>),
    Conflict {
        log_id: LogIdOf<Types>,
        hint: Option<Vec<LogIdOf<Types>>>,
    },
    HigherVote(VoteOf<Types>),
}

impl From<AppendResult<Types>> for AppendReply {
    fn from(result: AppendResult<Types>) -> Self {
        match result {
            Ok(log_id) => Self::Accepted(log_id),
            Err(AppendError::Conflict { log_id, hint }) => Self::Conflict {
                log_id,
                hint: hint.map(|hint| hint.log_ids),
            },
            Err(AppendError::HigherVote(vote)) => Self::HigherVote(vote),
        }
    }
}

impl From<AppendReply> for AppendResult<Types> {
    fn from(reply: AppendReply) -> Self {
        match reply {
            AppendReply::Accepted(log_id) => Ok(log_id),
            AppendReply::Conflict { log_id, hint } => Err(AppendError::Conflict {
                log_id,
                hint: hint.map(ConflictHint::new),
            }),
            AppendReply::HigherVote(vote) => Err(AppendError::HigherVote(vote)),
        }
    }
}

pub type Addresses = Arc<std::sync::RwLock<std::collections::HashMap<u64, String>>>;

pub struct Network {
    pub tls: Arc<ClientConfig>,
    pub addresses: Addresses,
}

impl RaftNetworkFactory<Types> for Network {
    type Network = Peer;

    async fn new_client(&mut self, target: u64, node: &Member) -> Peer {
        Peer {
            target,
            link: Link::new(
                &node.address,
                &identity::node_name(target),
                self.tls.clone(),
            ),
            tls: self.tls.clone(),
            addresses: self.addresses.clone(),
        }
    }
}

pub struct Peer {
    target: u64,
    link: Link,
    tls: Arc<ClientConfig>,
    addresses: Addresses,
}

impl Peer {
    fn follow_address(&mut self) {
        let current = self
            .addresses
            .read()
            .ok()
            .and_then(|addresses| addresses.get(&self.target).cloned());
        if let Some(address) = current.filter(|address| *address != self.link.address) {
            self.link = Link::new(
                &address,
                &identity::node_name(self.target),
                self.tls.clone(),
            );
        }
    }

    async fn rpc<B: Serialize, T: DeserializeOwned>(
        &mut self,
        path: &str,
        body: &B,
        option: &RPCOption,
    ) -> Result<T, RPCError<Types>> {
        self.follow_address();
        let reply: Result<Result<T, RaftError<Types>>, _> =
            self.link.call(path, body, option.soft_ttl()).await;
        settle(reply)
    }

    async fn snapshot(
        &mut self,
        vote: VoteOf<Types>,
        meta: SnapshotMetaOf<Types>,
        data: Vec<u8>,
        option: &RPCOption,
    ) -> Result<SnapshotResponse<Types>, RPCError<Types>> {
        self.follow_address();
        let body =
            pack(&vote, &meta, &data).map_err(|e| RPCError::Network(NetworkError::new(&e)))?;
        let reply: Result<Result<SnapshotResponse<Types>, RaftError<Types>>, _> = self
            .link
            .send(
                SNAPSHOT,
                "application/octet-stream",
                body,
                option.soft_ttl(),
            )
            .await;
        settle(reply)
    }
}

const SNAPSHOT: &str = "/raft/snapshot";

type Received = (VoteOf<Types>, SnapshotMetaOf<Types>, Vec<u8>);

fn settle<T>(reply: Result<Result<T, RaftError<Types>>, CallError>) -> Result<T, RPCError<Types>> {
    let reply = reply.map_err(|error| match error {
        CallError::Unreachable(_) => RPCError::Unreachable(Unreachable::new(&error)),
        _ => RPCError::Network(NetworkError::new(&error)),
    })?;
    reply.map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))
}

pub(super) fn pack(
    vote: &VoteOf<Types>,
    meta: &SnapshotMetaOf<Types>,
    data: &[u8],
) -> Result<Bytes, serde_json::Error> {
    let head = serde_json::to_vec(&(vote, meta))?;
    let mut body = Vec::with_capacity(4 + head.len() + data.len());
    body.extend_from_slice(&(head.len() as u32).to_be_bytes());
    body.extend_from_slice(&head);
    body.extend_from_slice(data);
    Ok(Bytes::from(body))
}

pub(super) fn unpack(body: &[u8]) -> Option<Received> {
    let size = u32::from_be_bytes(body.get(..4)?.try_into().ok()?) as usize;
    let head = body.get(4..4usize.checked_add(size)?)?;
    let (vote, meta) = serde_json::from_slice(head).ok()?;
    Some((vote, meta, body[4 + size..].to_vec()))
}

impl RaftNetworkV2<Types> for Peer {
    type SnapshotData = Cursor<Vec<u8>>;

    async fn append_entries(
        &mut self,
        request: AppendEntriesRequest<Types>,
        option: RPCOption,
    ) -> Result<AppendResult<Types>, RPCError<Types>> {
        let reply: AppendReply = self.rpc("/raft/append", &request, &option).await?;
        Ok(reply.into())
    }

    async fn vote(
        &mut self,
        request: VoteRequest<Types>,
        option: RPCOption,
    ) -> Result<VoteResponse<Types>, RPCError<Types>> {
        self.rpc("/raft/vote", &request, &option).await
    }

    async fn pre_vote(
        &mut self,
        request: VoteRequest<Types>,
        option: RPCOption,
    ) -> Result<VoteResponse<Types>, RPCError<Types>> {
        self.rpc("/raft/pre-vote", &request, &option).await
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<Types>,
        snapshot: SnapshotOf<Types, Cursor<Vec<u8>>>,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<Types>, StreamingError<Types>> {
        let data = snapshot.snapshot.into_inner();
        tokio::select! {
            closed = cancel => Err(StreamingError::Closed(closed)),
            reply = self.snapshot(vote, snapshot.meta, data, &option) => Ok(reply?),
        }
    }

    async fn transfer_leader(
        &mut self,
        request: TransferLeaderRequest<Types>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<Types>, RPCError<Types>> {
        self.rpc("/raft/transfer-leader", &request, &option).await
    }
}

fn json(status: StatusCode, body: &impl Serialize) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(
        serde_json::to_vec(body).unwrap_or_default(),
    )));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

fn refuse(status: StatusCode, code: &str) -> Response<Full<Bytes>> {
    json(status, &serde_json::json!({ "error": code }))
}

fn failed(error: AppError) -> Response<Full<Bytes>> {
    match error {
        AppError::Api(status, code) => refuse(status, code),
        error => {
            tracing::warn!(%error, "cluster request failed");
            refuse(StatusCode::INTERNAL_SERVER_ERROR, "server_error")
        }
    }
}

pub async fn serve(cluster: Weak<Cluster>, listener: TcpListener, tls: Arc<ServerConfig>) {
    let acceptor = TlsAcceptor::from(tls);
    loop {
        let Ok((socket, address)) = listener.accept().await else {
            continue;
        };
        let acceptor = acceptor.clone();
        let cluster = cluster.clone();
        tokio::spawn(async move {
            let Ok(Ok(stream)) = timeout(CONNECT, acceptor.accept(Records::new(socket))).await else {
                return;
            };
            let peer = stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|chain| chain.first())
                .map(|cert| identity::fingerprint(cert));
            let service = service_fn(move |request: Request<hyper::body::Incoming>| {
                let cluster = cluster.clone();
                let peer = peer.clone();
                async move {
                    let Some(cluster) = cluster.upgrade() else {
                        return Ok::<_, hyper::Error>(
                            refuse(StatusCode::GONE, "stopped").map(axum::body::Body::new),
                        );
                    };
                    if request.uri().path().starts_with("/api/") {
                        return Ok(forwarded(cluster, peer, address, request).await);
                    }
                    if request.uri().path().starts_with("/service/") {
                        return Ok(cluster.service_request(peer, address, request).await);
                    }
                    if request.uri().path().starts_with("/mesh/") {
                        return Ok(cluster.mesh_request(peer, request).await);
                    }
                    Ok(handle(cluster, peer, request)
                        .await
                        .map(axum::body::Body::new))
                }
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(REQUEST)
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}

pub const PERSON: &str = "x-innos-person";
pub const CLIENT: &str = "x-innos-client";

async fn forwarded(
    cluster: Arc<Cluster>,
    peer: Option<String>,
    address: SocketAddr,
    request: Request<hyper::body::Incoming>,
) -> Response<axum::body::Body> {
    let refused = |status, code| refuse(status, code).map(axum::body::Body::new);
    let Some(peer) = peer else {
        return refused(StatusCode::UNAUTHORIZED, "certificate_required");
    };
    if !cluster.is_member(&peer).await {
        return refused(StatusCode::FORBIDDEN, "not_a_member");
    }
    let (mut parts, body) = request.into_parts();
    let person = parts
        .headers
        .get(PERSON)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
        .and_then(|value| {
            Some(innos::store::User {
                id: value["id"].as_str()?.to_owned(),
                username: value["username"].as_str()?.to_owned(),
                role: value["role"].as_str()?.to_owned(),
            })
        });
    let Some(person) = person else {
        return refused(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let client = parts
        .headers
        .get(CLIENT)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<SocketAddr>().ok())
        .unwrap_or(address);
    parts.headers.remove(PERSON);
    parts.headers.remove(CLIENT);
    let request = Request::from_parts(parts, axum::body::Body::new(body));
    cluster.serve_locally(person, client, request).await
}

const IDLE: Duration = Duration::from_secs(5);
const KEEP: usize = 8;

type Idle = (SendRequest<axum::body::Body>, std::time::Instant);

#[derive(Default)]
pub struct Pool(std::sync::Mutex<std::collections::HashMap<(String, String), Vec<Idle>>>);

impl Pool {
    fn take(&self, key: &(String, String)) -> Option<SendRequest<axum::body::Body>> {
        let mut idle = self.0.lock().unwrap();
        let senders = idle.get_mut(key)?;
        while let Some((sender, since)) = senders.pop() {
            if since.elapsed() < IDLE && sender.is_ready() {
                return Some(sender);
            }
        }
        None
    }

    fn put(&self, key: (String, String), sender: SendRequest<axum::body::Body>) {
        let mut idle = self.0.lock().unwrap();
        let senders = idle.entry(key).or_default();
        senders.retain(|(sender, since)| since.elapsed() < IDLE && !sender.is_closed());
        if senders.len() < KEEP {
            senders.push((sender, std::time::Instant::now()));
        }
    }

    pub async fn send(
        self: &Arc<Self>,
        address: &str,
        name: &str,
        tls: Arc<ClientConfig>,
        request: Request<axum::body::Body>,
    ) -> Result<Response<hyper::body::Incoming>, CallError> {
        let key = (address.to_owned(), name.to_owned());
        let mut sender = match self.take(&key) {
            Some(sender) => sender,
            None => connect(address, name, tls).await?,
        };
        let response = sender.send_request(request).await?;
        let pool = self.clone();
        tokio::spawn(async move {
            if sender.ready().await.is_ok() {
                pool.put(key, sender);
            }
        });
        Ok(response)
    }
}

/// A server that loses power never closes its connections, so a request to it would wait forever.
fn notice_silence(tcp: &TcpStream) {
    let socket = socket2::SockRef::from(tcp);
    let probes = socket2::TcpKeepalive::new()
        .with_time(SILENT_FOR)
        .with_interval(SILENT_FOR / 2)
        .with_retries(3);
    if let Err(error) = socket.set_tcp_keepalive(&probes) {
        tracing::debug!(%error, "watching a connection for silence");
    }
    #[cfg(target_os = "linux")]
    if let Err(error) = socket.set_tcp_user_timeout(Some(SILENT_FOR * 3)) {
        tracing::debug!(%error, "watching a connection for silence");
    }
}

pub(super) async fn connect(
    address: &str,
    name: &str,
    tls: Arc<ClientConfig>,
) -> Result<SendRequest<axum::body::Body>, CallError> {
    let unreachable = || CallError::Unreachable(address.to_owned());
    let tcp = timeout(CONNECT, TcpStream::connect(address))
        .await
        .map_err(|_| unreachable())?
        .map_err(|_| unreachable())?;
    notice_silence(&tcp);
    let server =
        ServerName::try_from(name.to_owned()).map_err(|e| CallError::Failed(e.to_string()))?;
    let stream = timeout(CONNECT, TlsConnector::from(tls).connect(server, Records::new(tcp)))
        .await
        .map_err(|_| unreachable())?
        .map_err(|e| CallError::Failed(format!("{address}: {e}")))?;
    let (sender, connection) =
        hyper::client::conn::http1::handshake::<_, axum::body::Body>(TokioIo::new(stream)).await?;
    tokio::spawn(connection.with_upgrades());
    Ok(sender)
}

async fn handle(
    cluster: Arc<Cluster>,
    peer: Option<String>,
    request: Request<hyper::body::Incoming>,
) -> Response<Full<Bytes>> {
    if request.method() != Method::POST {
        return refuse(StatusCode::NOT_FOUND, "not_found");
    }
    let path = request.uri().path().to_owned();
    let limit = match &peer {
        Some(peer)
            if path == SNAPSHOT
                && (cluster.is_member(peer).await || !cluster.knows_members().await) =>
        {
            MAX_SNAPSHOT
        }
        _ => MAX_BODY,
    };
    let Ok(body) = Limited::new(request.into_body(), limit).collect().await else {
        return refuse(StatusCode::PAYLOAD_TOO_LARGE, "too_large");
    };
    let body = body.to_bytes();
    if path == "/join" {
        return match parse(&body) {
            Ok(join) => match cluster.accept_join(join).await {
                Ok(reply) => json(StatusCode::OK, &reply),
                Err(error) => failed(error),
            },
            Err(response) => *response,
        };
    }
    let Some(peer) = peer else {
        return refuse(StatusCode::UNAUTHORIZED, "certificate_required");
    };
    let Some(raft) = cluster.raft().await else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "not_running");
    };
    if !cluster.is_member(&peer).await {
        if path == "/hello" {
            return json(StatusCode::FORBIDDEN, &cluster.refusal().await);
        }
        if path.starts_with("/raft/") && cluster.knows_members().await {
            return refuse(StatusCode::FORBIDDEN, "not_a_member");
        }
    }
    let result = match path.as_str() {
        "/raft/append" => match parse::<AppendEntriesRequest<Types>>(&body) {
            Ok(request) => {
                let reply = raft.append_entries(request).await.map(AppendReply::from);
                return json(StatusCode::OK, &reply);
            }
            Err(response) => return *response,
        },
        "/raft/vote" => match parse(&body) {
            Ok(request) => return json(StatusCode::OK, &raft.vote(request).await),
            Err(response) => return *response,
        },
        "/raft/pre-vote" => match parse(&body) {
            Ok(request) => return json(StatusCode::OK, &raft.pre_vote(request).await),
            Err(response) => return *response,
        },
        SNAPSHOT => match unpack(&body) {
            Some((vote, meta, data)) => {
                let snapshot = Snapshot {
                    meta,
                    snapshot: Cursor::new(data),
                };
                let reply: Result<SnapshotResponse<Types>, RaftError<Types>> = raft
                    .install_full_snapshot(vote, snapshot)
                    .await
                    .map_err(RaftError::Fatal);
                return json(StatusCode::OK, &reply);
            }
            None => return refuse(StatusCode::BAD_REQUEST, "invalid_request"),
        },
        "/raft/transfer-leader" => match parse(&body) {
            Ok(request) => {
                let reply: Result<TransferLeaderResponse<Types>, RaftError<Types>> = raft
                    .handle_transfer_leader(request)
                    .await
                    .map_err(RaftError::Fatal);
                return json(StatusCode::OK, &reply);
            }
            Err(response) => return *response,
        },
        _ if !cluster.is_member(&peer).await => {
            return refuse(StatusCode::FORBIDDEN, "not_a_member");
        }
        "/forward/write" => match parse(&body) {
            Ok(command) => cluster
                .write_once(command)
                .await
                .map(|index| json(StatusCode::OK, &index)),
            Err(response) => return *response,
        },
        "/forward/remove" => match parse(&body) {
            Ok(id) => cluster
                .remove_once(id)
                .await
                .map(|()| json(StatusCode::OK, &())),
            Err(response) => return *response,
        },
        "/hello" => cluster
            .hello()
            .await
            .map(|hello| json(StatusCode::OK, &hello)),
        "/services/target" => match parse::<String>(&body) {
            Ok(name) => Ok(json(StatusCode::OK, &cluster.local_target(&name).await)),
            Err(response) => return *response,
        },
        "/forward/address" => match parse(&body) {
            Ok(update) => cluster
                .set_address(&peer, update)
                .await
                .map(|()| json(StatusCode::OK, &())),
            Err(response) => return *response,
        },
        "/forward/health" => cluster
            .health()
            .await
            .map(|health| json(StatusCode::OK, &health)),
        "/logs/append" => match parse(&body) {
            Ok(sent) => cluster
                .log_append(sent)
                .await
                .map(|length| json(StatusCode::OK, &length)),
            Err(response) => return *response,
        },
        "/logs/have" => match parse(&body) {
            Ok(asked) => cluster
                .log_have(asked)
                .await
                .map(|have| json(StatusCode::OK, &have)),
            Err(response) => return *response,
        },
        "/logs/read" => match parse(&body) {
            Ok(asked) => cluster
                .log_read(asked)
                .await
                .map(|lines| json(StatusCode::OK, &lines)),
            Err(response) => return *response,
        },
        _ => return refuse(StatusCode::NOT_FOUND, "not_found"),
    };
    result.unwrap_or_else(failed)
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, Box<Response<Full<Bytes>>>> {
    serde_json::from_slice(body)
        .map_err(|_| Box::new(refuse(StatusCode::BAD_REQUEST, "invalid_request")))
}
