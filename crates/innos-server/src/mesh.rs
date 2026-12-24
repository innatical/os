use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use crate::{
    alerts::{Raise, Severity},
    deploy::Reading,
    node::{Hosted, Node},
};
use hyper_util::rt::TokioIo;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::{sleep, timeout},
};

use crate::services::MESH_NETWORK;
use innos::error::{AppError, Result};

pub const IMAGE: &str =
    "alpine/socat:1.8.0.3@sha256:beb4a68d9e4fe6b0f21ea774a0fde6c31f580dde6368939ed70100c5385b015e";
const EVERY: Duration = Duration::from_secs(5);
const CONNECT: Duration = Duration::from_secs(3);
const HELD_RETRY: Duration = Duration::from_millis(250);
const UNREADABLE: &str = "deploy-file";
const UNREADABLE_FOR: Duration = Duration::from_secs(30);
const STUB: &str = "innos-mesh-";
const LOCKED: [&str; 4] = [
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges=true",
    "--read-only",
    "--log-opt=max-size=1m",
];
pub(crate) const SPEC_LABEL: &str = "innos.mesh";
const SERVICE_LABEL: &str = "innos.mesh.service";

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

type Stubs = Arc<std::sync::Mutex<HashMap<String, IpAddr>>>;

#[derive(Default)]
struct Mesh {
    listening: HashMap<(String, u16), Listening>,
    stub_ips: Stubs,
    readable: bool,
}

#[derive(Debug, PartialEq)]
enum Reachers {
    Anyone,
    Only(BTreeSet<String>),
    Unknown,
}

fn reachers(reading: &Reading, service: &str) -> Reachers {
    let spec = match reading {
        Reading::Nothing => return Reachers::Anyone,
        Reading::Current(spec) => spec,
        Reading::Stale(spec) if spec.services.contains_key(service) => spec,
        Reading::Stale(_) | Reading::Unreadable => return Reachers::Unknown,
    };
    match spec.reachers(service) {
        Some(only) => Reachers::Only(only),
        None => Reachers::Anyone,
    }
}

pub async fn keep_meshed(server: Node) {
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
    async fn note_reading(&mut self, server: &Hosted, reading: &Reading) -> Result<()> {
        let alerts = &server.services.alerts;
        if reading.is_current() {
            if !self.readable {
                alerts.resolve(UNREADABLE).await?;
                self.readable = true;
            }
            return Ok(());
        }
        self.readable = false;
        let raise = Raise {
            key: UNREADABLE.into(),
            kind: "server",
            severity: Severity::Warn,
            title: "This server can't read the deploy file".into(),
            text: "A newer version of innaticalOS probably wrote it. Services keep running as they were, but changes won't reach this server until it's updated.".into(),
            service: None,
            server: None,
        };
        alerts.raise_after(raise, UNREADABLE_FOR).await
    }

    async fn tick(&mut self, server: &Node) -> Result<()> {
        let state = server.cluster.deploy_state().await.unwrap_or_default();
        let reading = server.cluster.read_deploy(&state);
        if let Err(error) = self.note_reading(server, &reading).await {
            tracing::warn!(%error, "noting whether the deploy file can be read");
        }
        let wanted: BTreeMap<String, Vec<u16>> = state.ports;
        let stubs = self.stubs(server).await.unwrap_or_default();
        if wanted.is_empty() && stubs.is_empty() && self.listening.is_empty() {
            return Ok(());
        }
        let gateway: IpAddr = if wanted.is_empty() {
            IpAddr::from([127, 0, 0, 1])
        } else {
            server
                .services
                .mesh_network()
                .await?
                .parse()
                .map_err(|_| AppError::internal("the service network has no gateway"))?
        };

        self.listening.retain(|(service, port), listening| {
            listening.gateway == gateway
                && wanted.get(service).is_some_and(|ports| ports.contains(port))
        });
        for (service, ports) in &wanted {
            for port in ports {
                let key = (service.clone(), *port);
                if self.listening.contains_key(&key) {
                    continue;
                }
                let listener = TcpListener::bind((gateway, 0)).await?;
                let local = listener.local_addr()?.port();
                let task = tokio::spawn(accept(
                    server.clone(),
                    listener,
                    service.clone(),
                    *port,
                    Arc::new(AtomicUsize::new(0)),
                    self.stub_ips.clone(),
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

        for (service, ports) in &wanted {
            let forwards: Vec<(u16, u16)> = ports
                .iter()
                .filter_map(|port| Some((*port, self.listening.get(&(service.clone(), *port))?.local)))
                .collect();
            let script = script(gateway, &forwards);
            let spec = hex(&crate::visits::sha256(&format!(
                "{IMAGE}\n{}\n{script}",
                LOCKED.join(" ")
            )));
            let name = format!("{STUB}{service}");
            match stubs.get(service) {
                Some((have, running)) if *have == spec && *running => continue,
                Some(_) => {
                    let _ = server.services.docker(&["rm", "--force", &name]).await;
                }
                None => {}
            }
            server
                .services
                .docker(&[
                    "run",
                    "--detach",
                    "--name",
                    &name,
                    "--network",
                    MESH_NETWORK,
                    "--network-alias",
                    service,
                    "--network-alias",
                    &format!("{service}.innos"),
                    "--restart",
                    "unless-stopped",
                    LOCKED[0],
                    LOCKED[1],
                    LOCKED[2],
                    LOCKED[3],
                    "--label",
                    &format!("{SPEC_LABEL}={spec}"),
                    "--label",
                    &format!("{SERVICE_LABEL}={service}"),
                    "--entrypoint",
                    "sh",
                    IMAGE,
                    "-c",
                    &script,
                ])
                .await?;
        }
        let mut networks = server.services.service_networks().await?;
        let current = reading.spec().filter(|_| reading.is_current());
        for job in current.into_iter().flat_map(|spec| spec.jobs.keys()) {
            let network = crate::services::service_network(job);
            if networks.contains(job) {
                continue;
            }
            match server
                .services
                .docker(&["network", "create", "--driver", "bridge", &network])
                .await
            {
                Ok(_) => {
                    networks.insert(job.clone());
                }
                Err(error) => tracing::warn!(%error, job, "making a job's network"),
            }
        }
        let mut ips = HashMap::new();
        for service in wanted.keys() {
            match self.join(server, service, &networks, reachers(&reading, service)).await {
                Ok(Some(ip)) => {
                    ips.insert(service.clone(), ip);
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, service, "connecting a service to who may reach it"),
            }
        }
        *self.stub_ips.lock().unwrap() = ips;
        for service in stubs.keys().filter(|service| !wanted.contains_key(*service)) {
            let _ = server
                .services
                .docker(&["rm", "--force", &format!("{STUB}{service}")])
                .await;
        }
        Ok(())
    }

    async fn join(
        &self,
        server: &Hosted,
        service: &str,
        networks: &BTreeSet<String>,
        reachers: Reachers,
    ) -> Result<Option<IpAddr>> {
        let stub = format!("{STUB}{service}");
        let have = server.services.networks_of(&stub).await?;
        let ip = have.get(MESH_NETWORK).copied().flatten();
        let only = match reachers {
            Reachers::Anyone => None,
            Reachers::Only(only) => Some(only),
            Reachers::Unknown => return Ok(ip),
        };
        let allowed: BTreeSet<String> = networks
            .iter()
            .filter(|name| *name == service || only.as_ref().is_none_or(|o| o.contains(*name)))
            .map(|name| crate::services::service_network(name))
            .collect();
        for network in allowed.iter().filter(|n| !have.contains_key(*n)) {
            server
                .services
                .docker(&[
                    "network",
                    "connect",
                    "--alias",
                    service,
                    "--alias",
                    &format!("{service}.innos"),
                    network,
                    &stub,
                ])
                .await?;
        }
        for network in have.keys().filter(|n| {
            n.starts_with(crate::services::SERVICE_NETWORK) && !allowed.contains(*n)
        }) {
            server
                .services
                .docker(&["network", "disconnect", "--force", network, &stub])
                .await?;
        }
        Ok(ip)
    }

    async fn stubs(&self, server: &Hosted) -> Result<HashMap<String, (String, bool)>> {
        let listed = server
            .services
            .docker(&[
                "ps",
                "--all",
                "--filter",
                &format!("label={SERVICE_LABEL}"),
                "--format",
                &format!("{{{{.Label \"{SERVICE_LABEL}\"}}}}\t{{{{.Label \"{SPEC_LABEL}\"}}}}\t{{{{.State}}}}"),
            ])
            .await?;
        Ok(String::from_utf8_lossy(&listed)
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('\t');
                let service = parts.next()?.to_owned();
                let spec = parts.next()?.to_owned();
                let running = parts.next()? == "running";
                Some((service, (spec, running)))
            })
            .collect())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

async fn accept(
    server: Node,
    listener: TcpListener,
    service: String,
    port: u16,
    turn: Arc<AtomicUsize>,
    stubs: Stubs,
) {
    loop {
        let Ok((socket, peer)) = listener.accept().await else {
            continue;
        };
        if stubs.lock().unwrap().get(&service) != Some(&peer.ip()) {
            tracing::debug!(service, %peer, "refused a connection that didn't come from the service's stub");
            continue;
        }
        let server = server.clone();
        let service = service.clone();
        let turn = turn.clone();
        tokio::spawn(async move {
            if let Err(error) = carry(&server, &service, port, socket, &turn).await {
                tracing::debug!(%error, service, port, "a service connection");
            }
        });
    }
}

pub trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Io for T {}

pub async fn open(
    server: &Hosted,
    service: &str,
    port: u16,
    turn: &AtomicUsize,
    prefer_local: bool,
) -> Result<Box<dyn Io>> {
    open_with(&server.cluster, &server.services, service, port, turn, prefer_local).await
}

pub async fn open_with(
    cluster: &crate::cluster::Cluster,
    services: &crate::services::Services,
    service: &str,
    port: u16,
    turn: &AtomicUsize,
    prefer_local: bool,
) -> Result<Box<dyn Io>> {
    let me = cluster.me().await;
    let state = cluster.deploy_state().await.unwrap_or_default();
    if let Some(writer) = state.writers.get(service) {
        return open_on(cluster, services, service, port, writer.server, me).await;
    }
    let mut placed: Vec<u64> = state
        .placed
        .get(service)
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
        .filter(|id| Some(*id) == me || !cluster.unreachable(*id))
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
        let copies: Vec<usize> = placed
            .iter()
            .map(|id| crate::deploy::plan::copies_on(state.numbers.get(service), *id))
            .collect();
        placed.rotate_left(starting_at(&copies, turn.fetch_add(1, Ordering::Relaxed)));
    }
    for server_id in placed {
        if Some(server_id) == me {
            if let Ok(local) = local(services, service, port).await {
                return Ok(local);
            }
            continue;
        }
        match cluster.mesh_dial(server_id, service, port).await {
            Ok(upgraded) => return Ok(Box::new(TokioIo::new(upgraded))),
            Err(error) => tracing::debug!(%error, service, server = server_id, "trying another copy"),
        }
    }
    Err(AppError::internal(format!("no copy of {service} answered")))
}

fn starting_at(copies: &[usize], turn: usize) -> usize {
    let mut left = turn % copies.iter().sum::<usize>().max(1);
    copies
        .iter()
        .position(|here| {
            let mine = left < *here;
            left = left.saturating_sub(*here);
            mine
        })
        .unwrap_or(0)
}

pub async fn open_on_server(
    server: &Hosted,
    service: &str,
    port: u16,
    server_id: u64,
) -> Result<Box<dyn Io>> {
    let me = server.cluster.me().await;
    open_on(&server.cluster, &server.services, service, port, server_id, me).await
}

async fn open_on(
    cluster: &crate::cluster::Cluster,
    services: &crate::services::Services,
    service: &str,
    port: u16,
    server_id: u64,
    me: Option<u64>,
) -> Result<Box<dyn Io>> {
    if Some(server_id) == me {
        return local(services, service, port).await;
    }
    let upgraded = cluster.mesh_dial(server_id, service, port).await?;
    Ok(Box::new(TokioIo::new(upgraded)))
}

async fn local(
    services: &crate::services::Services,
    service: &str,
    port: u16,
) -> Result<Box<dyn Io>> {
    services.leases.ready().await;
    if !services.leases.open(service) {
        return Err(AppError::internal(format!(
            "{service} doesn't take writes on this server"
        )));
    }
    let address = services
        .mesh_address(service, port)
        .await?
        .ok_or_else(|| AppError::internal(format!("{service} isn't running here")))?;
    let local = timeout(CONNECT, TcpStream::connect(address))
        .await
        .map_err(|_| AppError::internal(format!("{service} didn't answer")))??;
    Ok(Box::new(services.leases.guard(service, local)))
}

async fn carry(
    server: &Hosted,
    service: &str,
    port: u16,
    mut socket: TcpStream,
    turn: &AtomicUsize,
) -> Result<()> {
    let round = server.services.round(service);
    let held = std::time::Instant::now() + crate::lease::HOLD;
    let mut upstream = loop {
        match open(server, service, port, turn, true).await {
            Ok(upstream) => break upstream,
            Err(error) => {
                let failing_over = server
                    .cluster
                    .deploy_state()
                    .await
                    .is_some_and(|state| state.writers.contains_key(service));
                if !failing_over || std::time::Instant::now() >= held {
                    return Err(error);
                }
                sleep(HELD_RETRY).await;
            }
        }
    };
    server
        .services
        .carry(service, round, &mut socket, &mut upstream)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::parse_toml;

    #[test]
    fn servers_with_more_copies_get_more_connections() {
        let mut seen = [0; 3];
        for turn in 0..60 {
            seen[starting_at(&[3, 1, 2], turn)] += 1;
        }
        assert_eq!(seen, [30, 10, 20]);
        assert_eq!(starting_at(&[], 7), 0);
    }

    #[test]
    fn a_file_it_cant_read_never_opens_a_service_to_more() {
        let spec = Arc::new(
            parse_toml(
                "[services.api]\nimage = \"a\"\nreached_by = [\"web\"]\n\
                 [services.web]\nimage = \"w\"\n",
            )
            .unwrap(),
        );
        let only = || Reachers::Only(["web".to_owned()].into());
        let current = Reading::Current(spec.clone());
        let stale = Reading::Stale(spec);
        assert_eq!(reachers(&current, "api"), only());
        assert_eq!(reachers(&current, "web"), Reachers::Anyone);
        assert_eq!(reachers(&stale, "api"), only());
        assert_eq!(reachers(&stale, "new"), Reachers::Unknown);
        assert_eq!(reachers(&Reading::Unreadable, "api"), Reachers::Unknown);
        assert_eq!(reachers(&Reading::Nothing, "api"), Reachers::Anyone);
    }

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
