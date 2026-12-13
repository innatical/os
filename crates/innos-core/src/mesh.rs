use std::{
    collections::{BTreeMap, HashMap},
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use hyper_util::rt::TokioIo;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::{sleep, timeout},
};

use crate::{
    api::Server,
    apps::MESH_NETWORK,
    error::{AppError, Result},
};

pub const IMAGE: &str =
    "alpine/socat:1.8.0.3@sha256:beb4a68d9e4fe6b0f21ea774a0fde6c31f580dde6368939ed70100c5385b015e";
const EVERY: Duration = Duration::from_secs(5);
const CONNECT: Duration = Duration::from_secs(3);
const STUB: &str = "innos-mesh-";
const SPEC_LABEL: &str = "innos.mesh";
const APP_LABEL: &str = "innos.mesh.app";

struct Listening {
    gateway: IpAddr,
    local: u16,
    task: JoinHandle<()>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
struct Mesh {
    listening: HashMap<(String, u16), Listening>,
}

pub async fn keep_meshed(server: Arc<Server>) {
    let mut mesh = Mesh::default();
    loop {
        if let Err(error) = mesh.tick(&server).await {
            tracing::warn!(%error, "keeping the service network");
        }
        sleep(EVERY).await;
    }
}

pub fn script(gateway: IpAddr, forwards: &[(u16, u16)]) -> String {
    let mut lines: Vec<String> = forwards
        .iter()
        .map(|(port, local)| {
            format!("socat TCP-LISTEN:{port},fork,reuseaddr TCP:{gateway}:{local} &")
        })
        .collect();
    lines.push("wait".into());
    lines.join("\n")
}

impl Mesh {
    async fn tick(&mut self, server: &Arc<Server>) -> Result<()> {
        let wanted: BTreeMap<String, Vec<u16>> = server
            .cluster
            .deploy_state()
            .await
            .map(|state| state.ports)
            .unwrap_or_default();
        let stubs = self.stubs(server).await.unwrap_or_default();
        if wanted.is_empty() && stubs.is_empty() && self.listening.is_empty() {
            return Ok(());
        }
        let gateway: IpAddr = if wanted.is_empty() {
            IpAddr::from([127, 0, 0, 1])
        } else {
            server
                .apps
                .mesh_network()
                .await?
                .parse()
                .map_err(|_| AppError::internal("the service network has no gateway"))?
        };

        self.listening.retain(|(app, port), listening| {
            listening.gateway == gateway
                && wanted.get(app).is_some_and(|ports| ports.contains(port))
        });
        for (app, ports) in &wanted {
            for port in ports {
                let key = (app.clone(), *port);
                if self.listening.contains_key(&key) {
                    continue;
                }
                let listener = TcpListener::bind((gateway, 0)).await?;
                let local = listener.local_addr()?.port();
                let task = tokio::spawn(accept(
                    server.clone(),
                    listener,
                    app.clone(),
                    *port,
                    Arc::new(AtomicUsize::new(0)),
                ));
                self.listening.insert(
                    key,
                    Listening {
                        gateway,
                        local,
                        task,
                    },
                );
            }
        }

        for (app, ports) in &wanted {
            let forwards: Vec<(u16, u16)> = ports
                .iter()
                .filter_map(|port| Some((*port, self.listening.get(&(app.clone(), *port))?.local)))
                .collect();
            let script = script(gateway, &forwards);
            let spec = hex(&crate::visits::sha256(&format!("{IMAGE}\n{script}")));
            let name = format!("{STUB}{app}");
            match stubs.get(app) {
                Some((have, running)) if *have == spec && *running => continue,
                Some(_) => {
                    let _ = server.apps.docker(&["rm", "--force", &name]).await;
                }
                None => {}
            }
            server
                .apps
                .docker(&[
                    "run",
                    "--detach",
                    "--name",
                    &name,
                    "--network",
                    MESH_NETWORK,
                    "--network-alias",
                    app,
                    "--network-alias",
                    &format!("{app}.innos"),
                    "--restart",
                    "unless-stopped",
                    "--label",
                    &format!("{SPEC_LABEL}={spec}"),
                    "--label",
                    &format!("{APP_LABEL}={app}"),
                    "--entrypoint",
                    "sh",
                    IMAGE,
                    "-c",
                    &script,
                ])
                .await?;
        }
        for app in stubs.keys().filter(|app| !wanted.contains_key(*app)) {
            let _ = server
                .apps
                .docker(&["rm", "--force", &format!("{STUB}{app}")])
                .await;
        }
        Ok(())
    }

    async fn stubs(&self, server: &Server) -> Result<HashMap<String, (String, bool)>> {
        let listed = server
            .apps
            .docker(&[
                "ps",
                "--all",
                "--filter",
                &format!("label={APP_LABEL}"),
                "--format",
                &format!("{{{{.Label \"{APP_LABEL}\"}}}}\t{{{{.Label \"{SPEC_LABEL}\"}}}}\t{{{{.State}}}}"),
            ])
            .await?;
        Ok(String::from_utf8_lossy(&listed)
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('\t');
                let app = parts.next()?.to_owned();
                let spec = parts.next()?.to_owned();
                let running = parts.next()? == "running";
                Some((app, (spec, running)))
            })
            .collect())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

async fn accept(
    server: Arc<Server>,
    listener: TcpListener,
    app: String,
    port: u16,
    turn: Arc<AtomicUsize>,
) {
    loop {
        let Ok((socket, _)) = listener.accept().await else {
            continue;
        };
        let server = server.clone();
        let app = app.clone();
        let turn = turn.clone();
        tokio::spawn(async move {
            if let Err(error) = carry(&server, &app, port, socket, &turn).await {
                tracing::debug!(%error, app, port, "a service connection");
            }
        });
    }
}

pub trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Io for T {}

pub async fn open(
    server: &Server,
    app: &str,
    port: u16,
    turn: &AtomicUsize,
    prefer_local: bool,
) -> Result<Box<dyn Io>> {
    let me = server.cluster.me().await;
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    if let Some(writer) = state.writers.get(app) {
        return open_on(server, app, port, writer.server, me).await;
    }
    let mut placed: Vec<u64> = state
        .placed
        .get(app)
        .cloned()
        .map(|servers| servers.into_iter().collect())
        .unwrap_or_default();
    if placed.is_empty()
        && let Some(me) = me
    {
        placed.push(me);
    }
    let reachable: Vec<u64> = placed
        .iter()
        .copied()
        .filter(|id| Some(*id) == me || !server.cluster.unreachable(*id))
        .collect();
    if !reachable.is_empty() {
        placed = reachable;
    }
    if prefer_local
        && let Some(me) = me
        && let Some(at) = placed.iter().position(|id| *id == me)
    {
        placed.rotate_left(at);
    } else if !placed.is_empty() {
        let start = turn.fetch_add(1, Ordering::Relaxed) % placed.len();
        placed.rotate_left(start);
    }
    for server_id in placed {
        if Some(server_id) == me {
            if let Ok(Some(address)) = server.apps.mesh_address(app, port).await
                && let Ok(Ok(local)) = timeout(CONNECT, TcpStream::connect(address)).await
            {
                return Ok(Box::new(local));
            }
            continue;
        }
        match server.cluster.mesh_dial(server_id, app, port).await {
            Ok(upgraded) => return Ok(Box::new(TokioIo::new(upgraded))),
            Err(error) => tracing::debug!(%error, app, server = server_id, "trying another copy"),
        }
    }
    Err(AppError::internal(format!("no copy of {app} answered")))
}

pub async fn open_on_server(
    server: &Server,
    app: &str,
    port: u16,
    server_id: u64,
) -> Result<Box<dyn Io>> {
    let me = server.cluster.me().await;
    open_on(server, app, port, server_id, me).await
}

async fn open_on(
    server: &Server,
    app: &str,
    port: u16,
    server_id: u64,
    me: Option<u64>,
) -> Result<Box<dyn Io>> {
    if Some(server_id) == me {
        let address = server
            .apps
            .mesh_address(app, port)
            .await?
            .ok_or_else(|| AppError::internal(format!("{app} isn't running here")))?;
        let local = timeout(CONNECT, TcpStream::connect(address))
            .await
            .map_err(|_| AppError::internal(format!("{app} didn't answer")))??;
        return Ok(Box::new(local));
    }
    let upgraded = server.cluster.mesh_dial(server_id, app, port).await?;
    Ok(Box::new(TokioIo::new(upgraded)))
}

async fn carry(
    server: &Server,
    app: &str,
    port: u16,
    mut socket: TcpStream,
    turn: &AtomicUsize,
) -> Result<()> {
    let mut upstream = open(server, app, port, turn, true).await?;
    tokio::io::copy_bidirectional(&mut socket, &mut upstream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwards_each_port_to_its_listener() {
        let script = script(
            IpAddr::from([172, 20, 0, 1]),
            &[(5432, 40001), (8080, 40002)],
        );
        assert_eq!(
            script,
            "socat TCP-LISTEN:5432,fork,reuseaddr TCP:172.20.0.1:40001 &\n\
             socat TCP-LISTEN:8080,fork,reuseaddr TCP:172.20.0.1:40002 &\nwait"
        );
    }
}
