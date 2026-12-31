use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    sync::Arc,
    time::Duration,
};

use axum::{body::Body, http::header};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::{
    io::BufReader,
    net::{TcpListener, TcpSocket},
    sync::watch,
    time::sleep,
};

use crate::port::{Port, private};
use crate::{
    cluster::Cluster,
    gate::{self, Gate, Via},
    remote::Remote,
    services::Services,
    tailscale::Snapshot,
    tls::Tls,
    tunnel::serve_tls,
};
use innos::store::{Mode, Store};

const CHECK: Duration = Duration::from_secs(5 * 60);

pub struct Local {
    pub remote: Arc<Remote>,
    pub tls: Arc<Tls>,
    pub gate: Arc<Gate>,
    pub port: Arc<Port>,
    pub store: Store,
    pub listen: SocketAddr,
    pub lan_ip: Option<Ipv4Addr>,
    pub ready: watch::Sender<bool>,
    pub problem: watch::Sender<Option<&'static str>>,
    pub tailnet: watch::Receiver<Snapshot>,
    pub tailnet_problem: watch::Sender<Option<&'static str>>,
}

fn tailnet_ip(tailnet: &watch::Receiver<Snapshot>) -> Option<Ipv4Addr> {
    let snapshot = tailnet.borrow();
    snapshot.ip.filter(|_| snapshot.connected())
}

fn bind(listen: SocketAddr) -> io::Result<TcpListener> {
    let socket = match listen {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    socket.set_reuseaddr(true)?;
    #[cfg(target_os = "linux")]
    if !listen.ip().is_unspecified() {
        use std::os::fd::AsRawFd;
        // Lets the entry have the port on every other address. Linux prefers the listener with the exact one.
        socket.set_reuseport(true)?;
        let on: libc::c_int = 1;
        // Lets us bind the tailnet address before tailscaled puts it on tailscale0.
        let set = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_FREEBIND,
                (&raw const on).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if set != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    socket.bind(listen)?;
    socket.listen(1024)
}

fn lan_ip() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if private(ip.into()) && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

impl Local {
    pub async fn run(self) {
        let mut access = self.remote.access_changed();
        let mut local = self.remote.local_changed();
        let mut tailnet = self.tailnet.clone();
        loop {
            access.mark_unchanged();
            local.mark_unchanged();
            let link = self.remote.accessible().await;
            let wanted = link.as_ref().is_some_and(|link| link.local);
            let on_tailnet = tailnet_ip(&tailnet);
            let serving_home = wanted && self.tls.ready();
            let serving_tailnet = on_tailnet.filter(|_| self.tls.has_magic());
            let mut watching = tailnet.clone();
            let moved = async move {
                while watching.changed().await.is_ok() {
                    if tailnet_ip(&watching) != on_tailnet {
                        return;
                    }
                }
                std::future::pending::<()>().await;
            };
            if serving_home || serving_tailnet.is_some() {
                tokio::select! {
                    error = self.serve(serving_home, serving_tailnet) => tracing::warn!(error, "direct address"),
                    _ = access.changed() => {}
                    _ = local.changed() => {}
                    () = moved => {}
                }
                self.ready.send_replace(false);
            }
            if !wanted {
                self.problem.send_replace(None);
            }
            if serving_tailnet.is_none() {
                self.tailnet_problem.send_replace(None);
            }
            if link.is_some()
                && !wanted
                && let Err(error) = self.remote.set_local_ip(None).await
            {
                tracing::debug!(%error, "removing the local address");
            }
            let wait = if wanted || serving_tailnet.is_some() {
                Duration::from_secs(10)
            } else {
                CHECK
            };
            tokio::select! {
                () = sleep(wait) => {}
                _ = access.changed() => {}
                _ = local.changed() => {}
                _ = tailnet.changed() => {}
            }
        }
    }

    async fn serve(&self, local: bool, tailnet: Option<Ipv4Addr>) -> String {
        let listen = match tailnet {
            Some(ip) if !local => SocketAddr::new(ip.into(), self.listen.port()),
            _ => self.listen,
        };
        let listener = match bind(listen) {
            Ok(listener) => {
                self.tailnet_problem.send_replace(None);
                listener
            }
            Err(error) => {
                let code = match error.kind() {
                    io::ErrorKind::AddrInUse => "port_in_use",
                    io::ErrorKind::PermissionDenied => "port_denied",
                    _ => "port_failed",
                };
                if local {
                    self.problem.send_replace(Some(code));
                }
                if tailnet.is_some() {
                    self.tailnet_problem.send_replace(Some(code));
                }
                return format!("{listen}: {error}");
            }
        };
        let announce = async {
            if !local {
                return std::future::pending().await;
            }
            loop {
                match self.lan_ip.or_else(lan_ip) {
                    Some(ip) => match self.remote.set_local_ip(Some(ip)).await {
                        Ok(()) => {
                            self.problem.send_replace(None);
                            self.ready.send_replace(true);
                        }
                        Err(error) => {
                            self.problem.send_replace(Some("publish_failed"));
                            tracing::warn!(%error, "publishing the local address");
                        }
                    },
                    None => {
                        self.problem.send_replace(Some("no_home_address"));
                        tracing::warn!("no home network address found");
                    }
                }
                sleep(CHECK).await;
            }
        };
        let accept = async {
            loop {
                let Ok((socket, client)) = listener.accept().await else {
                    sleep(Duration::from_millis(100)).await;
                    continue;
                };
                if !private(client.ip()) {
                    continue;
                }
                let to = socket.local_addr().ok().map(|to| to.ip().to_canonical());
                let via = match to {
                    Some(IpAddr::V4(to)) if Some(to) == tailnet => Via::Tailnet,
                    _ if local => Via::Local,
                    _ => continue,
                };
                let config = self.tls.server_config();
                let cloud = matches!(self.store.mode().await, Ok(Mode::Cloud));
                let (gate, port) = (self.gate.clone(), self.port.clone());
                tokio::spawn(async move {
                    let socket = BufReader::new(socket);
                    let served = if via == Via::Tailnet && !cloud {
                        port.serve_tls(socket, client, config).await
                    } else {
                        serve_tls(socket, client, config, gate, via).await
                    };
                    if let Err(error) = served {
                        tracing::debug!(error, "direct visitor");
                    }
                });
            }
        };
        tokio::select! {
            () = announce => {}
            () = accept => {}
        }
        "stopped".into()
    }
}

pub struct TailnetServices {
    pub listen: SocketAddr,
    pub services: Arc<Services>,
    pub cluster: Arc<Cluster>,
    pub tailnet: watch::Receiver<Snapshot>,
    pub gate: Arc<Gate>,
    pub port: Arc<Port>,
    pub store: Store,
}

async fn open_service(
    services: &Services,
    cluster: &Cluster,
    service: &str,
    request: hyper::Request<Body>,
    host: &str,
    client: SocketAddr,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let missing = || (hyper::StatusCode::NOT_FOUND, "That service isn't running").into_response();
    let (target, upstream) = match gate::locate(services, cluster, service).await {
        Ok(Some(found)) => found,
        Ok(None) => return missing(),
        Err(error) => return error.into_response(),
    };
    if target.screen.is_some() {
        let text = "That service only opens from the control panel at home";
        return (hyper::StatusCode::FORBIDDEN, text).into_response();
    }
    match gate::relay(request, &upstream, host, client).await {
        Ok(response) => response,
        Err(error) => {
            tracing::debug!(%error, service, "tailnet service");
            (hyper::StatusCode::BAD_GATEWAY, "That service didn't answer").into_response()
        }
    }
}

pub async fn serve_tailnet_services(served: TailnetServices) {
    let TailnetServices {
        listen,
        services,
        cluster,
        tailnet,
        gate,
        port,
        store,
    } = served;
    let listener = loop {
        match TcpListener::bind(listen).await {
            Ok(listener) => break listener,
            Err(error) => {
                tracing::warn!(%error, %listen, "listening for tailnet services");
                sleep(CHECK).await;
            }
        }
    };
    loop {
        let Ok((socket, peer)) = listener.accept().await else {
            sleep(Duration::from_millis(100)).await;
            continue;
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let (services, cluster, tailnet) = (services.clone(), cluster.clone(), tailnet.clone());
        let (gate, port, store) = (gate.clone(), port.clone(), store.clone());
        tokio::spawn(async move {
            let service = service_fn(move |request: hyper::Request<Incoming>| {
                let (services, cluster) = (services.clone(), cluster.clone());
                let (gate, port, store) = (gate.clone(), port.clone(), store.clone());
                let snapshot = tailnet.borrow().clone();
                async move {
                    let header = |name| {
                        request
                            .headers()
                            .get(name)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned)
                    };
                    let host = header(header::HOST)
                        .map(|h| h.trim_end_matches(":443").to_ascii_lowercase());
                    let client = header(header::HeaderName::from_static("x-forwarded-for"))
                        .and_then(|list| list.split(',').next()?.trim().parse::<IpAddr>().ok())
                        .map_or(peer, |ip| SocketAddr::new(ip, 0));
                    let name = host.as_deref().and_then(|host| snapshot.service_at(host));
                    let reply = match (name, &host) {
                        (_, Some(host)) if snapshot.shared_panel() == Some(host) => {
                            let request = request.map(Body::new);
                            match store.mode().await {
                                Ok(Mode::Cloud) => gate.serve(request, host, client, Via::Tailnet).await,
                                _ => port.answer(request, client, true).await,
                            }
                        }
                        (Some(name), Some(host)) => {
                            let request = request.map(Body::new);
                            open_service(&services, &cluster, name, request, host, client).await
                        }
                        _ => Gate::misdirected(),
                    };
                    Ok::<_, std::convert::Infallible>(reply)
                }
            });
            let served = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(60))
                .serve_connection(TokioIo::new(socket), service)
                .with_upgrades()
                .await;
            if let Err(error) = served {
                tracing::debug!(%error, "tailnet service visitor");
            }
        });
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    #[tokio::test]
    async fn the_entry_and_the_tailnet_address_share_a_port() {
        for tailnet_first in [false, true] {
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let ours = || bind(SocketAddr::from(([127, 0, 0, 2], port))).unwrap();
            let entry = || crate::entry::listen_with(port, true).unwrap();
            let (ours, entry) = if tailnet_first {
                let ours = ours();
                (ours, entry())
            } else {
                let entry = entry();
                (ours(), entry)
            };
            for _ in 0..20 {
                for (ip, listener) in [("127.0.0.2", &ours), ("127.0.0.1", &entry)] {
                    let _visitor = TcpStream::connect((ip, port)).await.unwrap();
                    let accepted = tokio::time::timeout(Duration::from_secs(1), listener.accept()).await;
                    let (socket, _) = accepted.expect("the other one got the visitor").unwrap();
                    assert_eq!(socket.local_addr().unwrap().ip().to_canonical().to_string(), ip);
                }
            }
            assert!(crate::entry::listen(port).is_err(), "nothing else shares it by accident");
        }
    }
}
