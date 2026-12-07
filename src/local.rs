use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    sync::Arc,
    time::Duration,
};

use tokio::{io::BufReader, net::TcpListener, sync::watch, time::sleep};

use crate::{
    front::private,
    gate::{Gate, Via},
    remote::Remote,
    tls::Tls,
    tunnel::serve_tls,
};

const CHECK: Duration = Duration::from_secs(5 * 60);

pub struct Local {
    pub remote: Arc<Remote>,
    pub tls: Arc<Tls>,
    pub gate: Arc<Gate>,
    pub listen: SocketAddr,
    pub lan_ip: Option<Ipv4Addr>,
    pub ready: watch::Sender<bool>,
    pub problem: watch::Sender<Option<&'static str>>,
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
        loop {
            access.mark_unchanged();
            local.mark_unchanged();
            let link = self.remote.accessible().await;
            let wanted = link.as_ref().is_some_and(|link| link.local);
            if wanted && self.tls.ready() {
                tokio::select! {
                    error = self.serve() => tracing::warn!(error, "local address"),
                    _ = access.changed() => {}
                    _ = local.changed() => {}
                }
                self.ready.send_replace(false);
            } else {
                self.problem.send_replace(None);
            }
            if link.is_some()
                && !wanted
                && let Err(error) = self.remote.set_local_ip(None).await
            {
                tracing::debug!(%error, "removing the local address");
            }
            let wait = if wanted {
                Duration::from_secs(10)
            } else {
                CHECK
            };
            tokio::select! {
                () = sleep(wait) => {}
                _ = access.changed() => {}
                _ = local.changed() => {}
            }
        }
    }

    async fn serve(&self) -> String {
        let listener = match TcpListener::bind(self.listen).await {
            Ok(listener) => listener,
            Err(error) => {
                self.problem.send_replace(Some(match error.kind() {
                    io::ErrorKind::AddrInUse => "port_in_use",
                    io::ErrorKind::PermissionDenied => "port_denied",
                    _ => "port_failed",
                }));
                return format!("{}: {error}", self.listen);
            }
        };
        let announce = async {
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
                let (config, gate) = (self.tls.server_config(), self.gate.clone());
                tokio::spawn(async move {
                    let socket = BufReader::new(socket);
                    if let Err(error) = serve_tls(socket, client, config, gate, Via::Local).await {
                        tracing::debug!(error, "local visitor");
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
