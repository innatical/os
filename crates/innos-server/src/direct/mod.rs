use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::Response,
};
use futures_util::future::BoxFuture;
use str0m::{Candidate, Rtc, change::SdpOffer, crypto};
use tokio::{
    net::{UdpSocket, lookup_host},
    sync::Semaphore,
    time::timeout,
};

use innos::error::{AppError, Result};

mod session;
mod socket;
pub mod stun;

pub const OFFER: &str = "/_innos/direct";
pub const SCRIPT: &str = "/_innos/direct.js";
pub const WORKER: &str = "/_innos/direct-worker.js";
pub const SCRIPT_BODY: &str = include_str!("page.js");
pub const WORKER_BODY: &str = include_str!("worker.js");

/// Marks what the relay refused to carry, so the browser asks again over a direct connection.
pub const ONLY: &str = "innos-direct-only";

const MAX_SESSIONS: usize = 256;
/// Bursts much larger than this overflow the browser's socket, and each loss can stall for a second.
const SEND_BUFFER: usize = 512 * 1024;
const SOCKET_BUFFER: usize = 4 * 1024 * 1024;
const STUN_WAIT: Duration = Duration::from_millis(400);
const STUN_TRIES: usize = 3;

pub fn tag(screen: bool) -> String {
    let kind = if screen { "service&amp;screen" } else { "service" };
    format!("<script src=\"{SCRIPT}?{kind}\"></script>")
}

/// Answers a request that arrived over a direct connection.
pub type Handler = Arc<dyn Fn(Request<Body>) -> BoxFuture<'static, Response> + Send + Sync>;

pub struct Direct {
    /// Used instead of the relay to find out how a connection looks from outside.
    pub stun: Option<String>,
    lan_ip: Option<Ipv4Addr>,
    crypto: Arc<crypto::CryptoProvider>,
    sessions: Arc<Semaphore>,
}

fn outward(from: &str, to: &str) -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind(from).ok()?;
    socket.connect(to).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

fn bind(ip: IpAddr) -> std::io::Result<UdpSocket> {
    let socket = std::net::UdpSocket::bind((ip, 0))?;
    let sized = socket2::SockRef::from(&socket);
    let _ = sized.set_recv_buffer_size(SOCKET_BUFFER);
    let _ = sized.set_send_buffer_size(SOCKET_BUFFER);
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket)
}

async fn seen_as(socket: &UdpSocket, stun: &str) -> Option<SocketAddr> {
    let here = socket.local_addr().ok()?;
    let server = lookup_host(stun)
        .await
        .ok()?
        .find(|at| at.is_ipv4() == here.is_ipv4())?;
    let id: [u8; 12] = uuid::Uuid::new_v4().as_bytes()[..12].try_into().ok()?;
    let mut buffer = [0; 512];
    for _ in 0..STUN_TRIES {
        socket.send_to(&stun::request(id), server).await.ok()?;
        let reply = async {
            loop {
                let (count, from) = socket.recv_from(&mut buffer).await.ok()?;
                if from == server
                    && let Some(mapped) = stun::mapped(&buffer[..count], id)
                {
                    return Some(mapped);
                }
            }
        };
        if let Ok(found) = timeout(STUN_WAIT, reply).await {
            return found;
        }
    }
    None
}

impl Direct {
    pub fn new(stun: Option<String>, lan_ip: Option<Ipv4Addr>) -> Arc<Self> {
        Arc::new(Self {
            stun,
            lan_ip,
            crypto: Arc::new(crypto::from_feature_flags()),
            sessions: Arc::new(Semaphore::new(MAX_SESSIONS)),
        })
    }

    fn addresses(&self) -> Vec<IpAddr> {
        let v4 = self
            .lan_ip
            .map(IpAddr::from)
            .or_else(|| outward("0.0.0.0:0", "192.0.2.1:9"));
        let v6 = outward("[::]:0", "[2001:db8::1]:9");
        v4.into_iter().chain(v6).collect()
    }

    /// Accepts a browser's offer and serves its requests until it leaves.
    pub async fn answer(&self, stun: &str, offer: &str, handler: Handler) -> Result<String> {
        let refused = || AppError::Api(StatusCode::BAD_REQUEST, "invalid_offer");
        let busy = || AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "too_many_connections");
        let offer = SdpOffer::from_sdp_string(offer).map_err(|_| refused())?;
        let slot = self
            .sessions
            .clone()
            .try_acquire_owned()
            .map_err(|_| busy())?;
        let mut rtc = Rtc::builder()
            .set_crypto_provider(self.crypto.clone())
            .set_sctp_max_buffered_amount(SEND_BUFFER)
            .build(Instant::now());
        let mut sockets = Vec::new();
        for ip in self.addresses() {
            let Ok(socket) = bind(ip) else { continue };
            let here = socket.local_addr()?;
            let candidate = Candidate::host(here, "udp").map_err(AppError::internal)?;
            rtc.add_local_candidate(candidate);
            sockets.push(socket);
        }
        let seen = futures_util::future::join_all(
            sockets.iter().map(|socket| seen_as(socket, stun)),
        )
        .await;
        for (socket, seen) in sockets.iter().zip(seen) {
            let here = socket.local_addr()?;
            if let Some(seen) = seen.filter(|seen| *seen != here) {
                let candidate =
                    Candidate::server_reflexive(seen, here, "udp").map_err(AppError::internal)?;
                rtc.add_local_candidate(candidate);
            }
        }
        if sockets.is_empty() {
            return Err(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_network"));
        }
        let answer = rtc.sdp_api().accept_offer(offer).map_err(|_| refused())?;
        tokio::spawn(async move {
            let _slot = slot;
            match session::run(rtc, sockets, handler).await {
                Ok(()) => tracing::debug!("direct connection closed"),
                Err(error) => tracing::debug!(error, "direct connection"),
            }
        });
        Ok(answer.to_sdp_string())
    }
}
