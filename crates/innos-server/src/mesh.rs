use std::{
    any::Any,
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
    databases::{Engine, READS, read_name},
    deploy::Reading,
    handover::{Carrying, Link, Local},
    node::{Hosted, Node},
};
use hyper_util::rt::TokioIo;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream, UdpSocket},
    task::JoinHandle,
    time::{sleep, timeout},
};

use crate::services::{MESH_NETWORK, network_of, network_owner};
use innos::error::{AppError, Result};

pub const IMAGE: &str =
    "alpine/socat:1.8.0.3@sha256:beb4a68d9e4fe6b0f21ea774a0fde6c31f580dde6368939ed70100c5385b015e";
const EVERY: Duration = Duration::from_secs(5);
const CONNECT: Duration = Duration::from_secs(3);
const HELD_RETRY: Duration = Duration::from_millis(250);
const READS_CHECKED: Duration = Duration::from_secs(2);
const READS_OPEN: Duration = Duration::from_secs(8);
const UNREADABLE: &str = "deploy-file";
const UNREADABLE_FOR: Duration = Duration::from_secs(30);
const UDP_QUIET: u64 = 60;
const UDP_CALLERS: usize = 512;
const STUB_KNOWN: Duration = Duration::from_secs(10);
const STUB: &str = "innos-mesh-";
const API: &str = crate::deploy::api::HOST;
const API_PORT: u16 = 80;
pub(crate) const LOCKED: [&str; 4] = [
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges=true",
    "--read-only",
    "--log-opt=max-size=1m",
];
pub(crate) const SPEC_LABEL: &str = "innos.mesh";
const SERVICE_LABEL: &str = "innos.mesh.service";

pub(crate) fn is_stub(container: &str) -> bool {
    container.starts_with(STUB) || container.starts_with(crate::outside::STUB)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Route {
    name: String,
    service: String,
    api: bool,
}

impl Route {
    fn reads(&self) -> bool {
        self.name != self.service
    }
}

fn read_addresses(
    reading: &Reading,
    ports: &BTreeMap<String, Vec<u16>>,
    stubs: &HashMap<String, (String, bool)>,
) -> BTreeMap<String, String> {
    let found: Vec<&String> = match reading.spec() {
        Some(spec) => ports
            .iter()
            .filter(|(_, ports)| ports.contains(&Engine::Postgres.port()))
            .map(|(service, _)| service)
            .filter(|service| {
                spec.services
                    .get(*service)
                    .and_then(|wanted| wanted.database.as_ref())
                    .is_some_and(|db| db.engine == Engine::Postgres)
                    && !spec.services.contains_key(&read_name(service))
            })
            .collect(),
        None => stubs
            .keys()
            .filter_map(|name| ports.get_key_value(name.strip_suffix(READS)?))
            .map(|(service, _)| service)
            .collect(),
    };
    found
        .into_iter()
        .map(|service| (read_name(service), service.clone()))
        .filter(|(name, _)| !ports.contains_key(name))
        .collect()
}

struct Listening {
    service: String,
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
    listening: HashMap<(String, u16, bool), Listening>,
    udp: BTreeMap<String, Vec<u16>>,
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

/// Some versions of Docker add names of their own, so only the full ones are compared.
fn same_names(have: &BTreeSet<String>, wanted: &BTreeSet<String>) -> bool {
    let full = |names: &BTreeSet<String>| -> BTreeSet<String> {
        names.iter().filter(|name| name.ends_with(".innos")).cloned().collect()
    };
    full(have) == full(wanted)
}

pub async fn keep_meshed(server: Node) {
    let mut mesh = Mesh::default();
    loop {
        match mesh.tick(&server).await {
            Ok(()) => server.services.handover.forget_listeners(),
            Err(error) => tracing::warn!(%error, "keeping the service network"),
        }
        server.services.meshed.send_modify(|rounds| *rounds += 1);
        sleep(EVERY).await;
    }
}

pub fn script(gateway: IpAddr, forwards: &[(u16, u16)], datagrams: &[(u16, u16)]) -> String {
    let tcp = forwards
        .iter()
        .map(|(port, local)| format!("socat TCP-LISTEN:{port},fork,reuseaddr TCP:{gateway}:{local} &"));
    let udp = datagrams.iter().map(|(port, local)| {
        format!("socat -T {UDP_QUIET} UDP-LISTEN:{port},fork,reuseaddr,max-children={UDP_CALLERS} UDP:{gateway}:{local} &")
    });
    let mut lines: Vec<String> = tcp.chain(udp).collect();
    lines.push("wait".into());
    lines.join("\n")
}

/// The ports a stub already forwards to. Listening on them again lets it stay when innos restarts.
pub(crate) async fn forwarded(services: &crate::services::Services, stub: &str) -> HashMap<(u16, bool), u16> {
    let command = services.command_of(stub).await.unwrap_or_default();
    command.iter().flat_map(|part| read_script(part)).collect()
}

fn read_script(script: &str) -> HashMap<(u16, bool), u16> {
    let read = |line: &str| {
        let (kind, rest) = line.split_once("-LISTEN:")?;
        let port = rest.split_once(',')?.0.parse().ok()?;
        let local = line.strip_suffix(" &")?.rsplit_once(':')?.1.parse().ok()?;
        Some(((port, kind.ends_with("UDP")), local))
    };
    script.lines().filter_map(read).collect()
}

pub(crate) async fn listen(gateway: IpAddr, before: Option<&u16>) -> std::io::Result<TcpListener> {
    if let Some(port) = before
        && let Ok(listener) = TcpListener::bind((gateway, *port)).await
    {
        return Ok(listener);
    }
    TcpListener::bind((gateway, 0)).await
}

async fn listen_datagrams(gateway: IpAddr, before: Option<&u16>) -> std::io::Result<UdpSocket> {
    if let Some(port) = before
        && let Ok(socket) = UdpSocket::bind((gateway, *port)).await
    {
        return Ok(socket);
    }
    UdpSocket::bind((gateway, 0)).await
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
        let mut wanted: BTreeMap<String, Vec<u16>> = state.ports;
        let stubs = self.stubs(server).await.unwrap_or_default();
        let readers = read_addresses(&reading, &wanted, &stubs);
        for name in readers.keys() {
            wanted.insert(name.clone(), vec![Engine::Postgres.port()]);
        }
        let api_users = reading.spec().map(crate::deploy::Spec::api_users).unwrap_or_default();
        if !api_users.is_empty() {
            wanted.insert(API.into(), vec![API_PORT]);
        }
        if let Some(spec) = reading.spec() {
            let services = spec.services.iter().filter_map(|(name, s)| Some((name, &s.container()?.udp)));
            let udp = services.filter(|(_, ports)| !ports.is_empty());
            self.udp = udp.map(|(name, ports)| (name.clone(), ports.clone())).collect();
        } else if matches!(reading, Reading::Nothing) {
            self.udp.clear();
        }
        for name in self.udp.keys() {
            wanted.entry(name.clone()).or_default();
        }
        let service_of = |name: &String| readers.get(name).unwrap_or(name).clone();
        let route_of = |name: &String| Route {
            name: name.clone(),
            service: service_of(name),
            api: name == API && !api_users.is_empty(),
        };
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

        let udp = &self.udp;
        self.listening.retain(|(service, port, datagrams), listening| {
            let ports = if *datagrams { udp.get(service) } else { wanted.get(service) };
            listening.gateway == gateway
                && listening.service == service_of(service)
                && !listening.task.is_finished()
                && ports.is_some_and(|ports| ports.contains(port))
        });
        if server.services.handover.is_stopping() {
            return Ok(());
        }
        let mut before = HashMap::new();
        for service in wanted.keys().filter(|service| stubs.contains_key(*service)) {
            if !self.listening.keys().any(|(listening, ..)| listening == service) {
                before.insert(service, forwarded(&server.services, &format!("{STUB}{service}")).await);
            }
        }
        let had = |service: &String, port: u16, udp: bool| before.get(service).and_then(|ports| ports.get(&(port, udp)));
        for (service, ports) in udp {
            for port in ports {
                let key = (service.clone(), *port, true);
                if self.listening.contains_key(&key) {
                    continue;
                }
                let socket = listen_datagrams(gateway, had(service, *port, true)).await?;
                let local = socket.local_addr()?.port();
                let (stubs, name) = (self.stub_ips.clone(), service.clone());
                let from_stub = move |from: std::net::SocketAddr, _| {
                    (stubs.lock().unwrap().get(&name) == Some(&from.ip())).then(Vec::new)
                };
                let to = crate::public::Copies { service: service.clone(), port: *port, near: true };
                let task = tokio::spawn(crate::public::datagrams(server.clone(), to, crate::public::Datagrams::new(socket)?, from_stub));
                self.listening.insert(key, Listening { service: service.clone(), gateway, local, task });
            }
        }
        for (service, ports) in &wanted {
            for port in ports {
                let key = (service.clone(), *port, false);
                if self.listening.contains_key(&key) {
                    continue;
                }
                let had = had(service, *port, false);
                let listener = match had.and_then(|had| server.services.handover.listener((gateway, *had).into())) {
                    Some(listener) => listener,
                    None => listen(gateway, had).await?,
                };
                let local = listener.local_addr()?.port();
                let task = tokio::spawn(accept(
                    server.clone(),
                    listener,
                    route_of(service),
                    *port,
                    Arc::new(AtomicUsize::new(0)),
                    self.stub_ips.clone(),
                ));
                self.listening.insert(
                    key,
                    Listening {
                        service: service_of(service),
                        gateway,
                        local,
                        task,
                    },
                );
            }
        }

        for (service, ports) in &wanted {
            let forwards = |ports: &[u16], udp: bool| -> Vec<(u16, u16)> {
                let local = |port: u16| self.listening.get(&(service.clone(), port, udp)).map(|l| (port, l.local));
                ports.iter().filter_map(|port| local(*port)).collect()
            };
            let udp = self.udp.get(service).map(Vec::as_slice).unwrap_or_default();
            let script = script(gateway, &forwards(ports, false), &forwards(udp, true));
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
        for (job, wanted) in current.into_iter().flat_map(|spec| &spec.jobs) {
            let network = network_of(job, wanted.container.cut);
            if networks.contains(&network) {
                continue;
            }
            match server.services.make_network(&network).await {
                Ok(_) => {
                    networks.insert(network);
                }
                Err(error) => tracing::warn!(%error, job, "making a job's network"),
            }
        }
        for (name, cut) in current.into_iter().flat_map(crate::deploy::Spec::networked) {
            let other = network_of(name, !cut);
            if networks.contains(&other) {
                server.services.drop_network(&other, true).await;
            }
        }
        let mut ips = HashMap::new();
        for service in wanted.keys() {
            let route = route_of(service);
            let reachers = match route.api {
                true => Reachers::Only(api_users.clone()),
                false => reachers(&reading, &route.service),
            };
            match self.join(server, &route, &networks, reachers, reading.spec()).await {
                Ok(Some(ip)) => {
                    self.stub_ips.lock().unwrap().insert(service.clone(), ip);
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
        route: &Route,
        networks: &BTreeSet<String>,
        reachers: Reachers,
        spec: Option<&crate::deploy::Spec>,
    ) -> Result<Option<IpAddr>> {
        let service = route.name.as_str();
        let stub = format!("{STUB}{service}");
        let have = server.services.networks_of(&stub).await?;
        let ip = have.get(MESH_NETWORK).and_then(|joined| joined.ip);
        let only = match reachers {
            Reachers::Anyone => None,
            Reachers::Only(only) => Some(only),
            Reachers::Unknown => return Ok(ip),
        };
        let allowed: BTreeSet<String> = networks
            .iter()
            .filter(|network| {
                let Some(name) = network_owner(network) else {
                    return false;
                };
                name == route.service
                    || (only.as_ref().is_none_or(|o| o.contains(name))
                        && (route.api || spec.is_none_or(|spec| spec.may_reach(name, &route.service))))
            })
            .cloned()
            .collect();
        let leave = |network: String| {
            let stub = stub.clone();
            async move {
                let args = ["network", "disconnect", "--force", &network, &stub];
                server.services.docker(&args).await
            }
        };
        for network in have.keys().filter(|n| network_owner(n).is_some() && !allowed.contains(*n)) {
            leave(network.clone()).await?;
        }
        for network in &allowed {
            let caller = network_owner(network).unwrap_or_default();
            let aliases = match spec {
                Some(spec) => spec.aliases(service, &route.service, caller),
                None => [service.to_owned(), format!("{service}.innos")].into(),
            };
            if let Some(joined) = have.get(network) {
                if spec.is_none() || same_names(&joined.aliases, &aliases) {
                    continue;
                }
                leave(network.clone()).await?;
            }
            let mut args = vec!["network", "connect"];
            for alias in &aliases {
                args.extend(["--alias", alias]);
            }
            args.extend([network.as_str(), stub.as_str()]);
            server.services.docker(&args).await?;
        }
        Ok(ip)
    }

    async fn stubs(&self, server: &Hosted) -> Result<HashMap<String, (String, bool)>> {
        let containers = server.docker.known().await?.into_iter();
        let stubs = containers.filter_map(|mut c| {
            let service = c.labels.remove(SERVICE_LABEL)?;
            let spec = c.labels.remove(SPEC_LABEL).unwrap_or_default();
            Some((service, (spec, c.state == "running")))
        });
        Ok(stubs.collect())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Right after a start, the stubs' addresses aren't known yet.
async fn from_stub(stubs: &Stubs, service: &str, from: IpAddr) -> bool {
    let known = async {
        loop {
            let stub = stubs.lock().unwrap().get(service).copied();
            match stub {
                Some(stub) => return stub == from,
                None => sleep(HELD_RETRY).await,
            }
        }
    };
    timeout(STUB_KNOWN, known).await.unwrap_or(false)
}

async fn accept(
    server: Node,
    listener: TcpListener,
    route: Route,
    port: u16,
    turn: Arc<AtomicUsize>,
    stubs: Stubs,
) {
    let mut stopping = server.services.handover.stopping();
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = stopping.wait() => {
                server.services.handover.hold_listener(listener);
                return;
            }
        };
        let Ok((socket, peer)) = accepted else {
            continue;
        };
        let server = server.clone();
        let route = route.clone();
        let turn = turn.clone();
        let stubs = stubs.clone();
        tokio::spawn(async move {
            if !from_stub(&stubs, &route.name, peer.ip()).await {
                tracing::debug!(service = route.name, %peer, "refused a connection that didn't come from the service's stub");
                return;
            }
            let carried = match route.api {
                true => crate::service_api::serve(&server, peer, socket).await,
                false => carry(&server, &route, port, socket, &turn).await,
            };
            if let Err(error) = carried {
                tracing::debug!(%error, service = route.name, port, "a service connection");
            }
        });
    }
}

pub trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send>;
}

impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static> Io for T {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }
}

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
    if me.is_none() {
        return local(services, service, port).await;
    }
    let state = cluster.deploy_state().await.unwrap_or_default();
    if let Some(writer) = state.writers.get(service) {
        return open_on(cluster, services, service, port, writer.server, me).await;
    }
    if crate::wake::sleeps(cluster, &state, service) {
        let connect = |state| async move { open_any(cluster, services, &state, me, service, port, turn, prefer_local).await };
        return crate::wake::open(cluster, &services.uses, service, connect).await;
    }
    open_any(cluster, services, &state, me, service, port, turn, prefer_local).await
}

#[allow(clippy::too_many_arguments)]
async fn open_any(
    cluster: &crate::cluster::Cluster,
    services: &crate::services::Services,
    state: &crate::cluster::DeployState,
    me: Option<u64>,
    service: &str,
    port: u16,
    turn: &AtomicUsize,
    prefer_local: bool,
) -> Result<Box<dyn Io>> {
    for server_id in in_turn(cluster, state, me, service, turn, prefer_local) {
        if Some(server_id) == me {
            if let Ok(local) = local(services, service, port).await {
                return Ok(local);
            }
            continue;
        }
        match cluster.mesh_dial(server_id, service, port).await {
            Ok(upgraded) => return Ok(Link::over(upgraded, Some(server_id))),
            Err(error) => tracing::debug!(%error, service, server = server_id, "trying another copy"),
        }
    }
    Err(AppError::internal(format!("no copy of {service} answered")))
}

/// One copy of a service, which a visitor's cookie can name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copy {
    server: u64,
    container: String,
}

impl std::fmt::Display for Copy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:x}-{}", self.server, self.container)
    }
}

impl Copy {
    pub fn read(text: &str) -> Option<Self> {
        let (server, container) = text.split_once('-')?;
        let hex = (1..=64).contains(&container.len()) && container.bytes().all(|b| b.is_ascii_hexdigit());
        hex.then_some(())?;
        Some(Self { server: u64::from_str_radix(server, 16).ok()?, container: container.to_owned() })
    }
}

/// Opens the copy a visitor had before, or another one if that's gone, and says which one it is.
pub async fn open_copy(
    server: &Hosted,
    service: &str,
    port: u16,
    turn: &AtomicUsize,
    had: Option<&Copy>,
) -> Result<(Box<dyn Io>, Option<Copy>)> {
    let cluster = &server.cluster;
    let me = cluster.me().await;
    let here = me.unwrap_or_default();
    let open = async |id: u64, wanted: Option<&str>| -> Result<(Box<dyn Io>, Option<Copy>)> {
        if id == here {
            let (container, address) = server
                .services
                .mesh_copy(service, port, wanted)
                .await?
                .ok_or_else(|| AppError::internal(format!("{service} isn't running here")))?;
            let socket = timeout(CONNECT, TcpStream::connect(address))
                .await
                .map_err(|_| AppError::internal(format!("{service} didn't answer")))??;
            let io: Box<dyn Io> = Box::new(socket);
            return Ok((io, Some(Copy { server: id, container })));
        }
        let (upgraded, container) = cluster.mesh_dial_copy(id, service, port, wanted).await?;
        let copy = container.map(|container| Copy { server: id, container });
        let io: Box<dyn Io> = Box::new(TokioIo::new(upgraded));
        Ok((io, copy))
    };
    let state = cluster.deploy_state().await.unwrap_or_default();
    let servers = match me {
        Some(_) => in_turn(cluster, &state, me, service, turn, false),
        None => vec![here],
    };
    if let Some(had) = had.filter(|had| servers.contains(&had.server)) {
        match open(had.server, Some(&had.container)).await {
            Ok(found) => return Ok(found),
            Err(error) => tracing::debug!(%error, service, "a visitor's copy is gone"),
        }
    }
    for id in servers {
        match open(id, None).await {
            Ok(found) => return Ok(found),
            Err(error) => tracing::debug!(%error, service, server = id, "trying another copy"),
        }
    }
    Err(AppError::internal(format!("no copy of {service} answered")))
}

pub async fn open_datagrams(
    server: &Hosted,
    service: &str,
    port: u16,
    turn: &AtomicUsize,
    prefer_local: bool,
) -> Result<Box<dyn Io>> {
    let cluster = &server.cluster;
    let me = cluster.me().await;
    let state = cluster.deploy_state().await.unwrap_or_default();
    for server_id in in_turn(cluster, &state, me, service, turn, prefer_local) {
        if Some(server_id) == me {
            if let Ok(Some(here)) = crate::public::Here::open(&server.services, service, port).await {
                return Ok(here.piped());
            }
            continue;
        }
        match cluster.mesh_dial_datagrams(server_id, service, port).await {
            Ok(upgraded) => return Ok(Box::new(TokioIo::new(upgraded))),
            Err(error) => tracing::debug!(%error, service, server = server_id, "trying another copy"),
        }
    }
    Err(AppError::internal(format!("no copy of {service} answered")))
}

pub async fn pass(
    server: &Hosted,
    service: &str,
    port: u16,
    socket: TcpStream,
    turn: &AtomicUsize,
    first: &[u8],
) -> Result<()> {
    let round = server.services.round(service);
    let mut upstream = open(server, service, port, turn, false).await?;
    upstream.write_all(first).await?;
    server.services.carry(service, false, round, Carrying::new(Box::new(socket), upstream)).await
}

fn in_turn(
    cluster: &crate::cluster::Cluster,
    state: &crate::cluster::DeployState,
    me: Option<u64>,
    service: &str,
    turn: &AtomicUsize,
    prefer_local: bool,
) -> Vec<u64> {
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
    placed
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
    Ok(Link::over(upgraded, Some(server_id)))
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
    let local = connect(services, service, port).await?;
    Ok(Box::new(Local::new(&services.leases, service, local)?))
}

async fn connect(
    services: &crate::services::Services,
    service: &str,
    port: u16,
) -> Result<TcpStream> {
    let address = services
        .mesh_address(service, port)
        .await?
        .ok_or_else(|| AppError::internal(format!("{service} isn't running here")))?;
    Ok(timeout(CONNECT, TcpStream::connect(address))
        .await
        .map_err(|_| AppError::internal(format!("{service} didn't answer")))??)
}

pub(crate) async fn may_read(
    cluster: &crate::cluster::Cluster,
    services: &crate::services::Services,
    service: &str,
) -> bool {
    let (Some(me), Some(state)) = (cluster.me().await, cluster.deploy_state().await) else {
        return false;
    };
    let Some(writer) = state.writers.get(service).map(|writer| writer.server) else {
        return false;
    };
    writer != me && !cluster.unreachable(writer) && services.follows(service).await
}

pub(crate) async fn carry_reads(
    cluster: &crate::cluster::Cluster,
    services: &crate::services::Services,
    service: &str,
    round: Option<u64>,
    carrying: Carrying,
) -> Result<()> {
    let stopped = async {
        loop {
            sleep(READS_CHECKED).await;
            if !may_read(cluster, services, service).await {
                return;
            }
        }
    };
    tokio::select! {
        done = services.carry(service, true, round, carrying) => done,
        () = stopped => Ok(()),
    }
}

enum Standby {
    Here(TcpStream),
    Elsewhere(Box<dyn Io>),
}

async fn open_standby(server: &Hosted, service: &str, port: u16, turn: &AtomicUsize) -> Option<Standby> {
    let me = server.cluster.me().await?;
    let state = server.cluster.deploy_state().await?;
    let writer = state.writers.get(service)?.server;
    let mut standbys: Vec<u64> = state
        .placed
        .get(service)?
        .iter()
        .copied()
        .filter(|id| *id != writer && (*id == me || !server.cluster.unreachable(*id)))
        .collect();
    if !standbys.is_empty() {
        let first = turn.fetch_add(1, Ordering::Relaxed) % standbys.len();
        standbys.rotate_left(first);
    }
    for id in standbys {
        if id == me {
            if may_read(&server.cluster, &server.services, service).await
                && let Ok(socket) = connect(&server.services, service, port).await
            {
                return Some(Standby::Here(socket));
            }
            continue;
        }
        let dialed = server.cluster.mesh_dial_reads(id, service, port);
        match timeout(READS_OPEN, dialed).await {
            Ok(Ok(upgraded)) => {
                return Some(Standby::Elsewhere(Link::over(upgraded, Some(id))));
            }
            Ok(Err(error)) => tracing::debug!(%error, service, server = id, "reading from the writer"),
            Err(_) => tracing::debug!(service, server = id, "the standby didn't answer in time"),
        }
    }
    None
}

async fn carry(
    server: &Hosted,
    route: &Route,
    port: u16,
    socket: TcpStream,
    turn: &AtomicUsize,
) -> Result<()> {
    let service = route.service.as_str();
    if route.reads() {
        let round = server.services.round(&crate::services::reads(service));
        match open_standby(server, service, port, turn).await {
            Some(Standby::Here(upstream)) => {
                let carrying = Carrying::new(Box::new(socket), Box::new(upstream));
                return carry_reads(&server.cluster, &server.services, service, round, carrying).await;
            }
            Some(Standby::Elsewhere(upstream)) => {
                return server.services.carry(service, true, round, Carrying::new(Box::new(socket), upstream)).await;
            }
            None => {}
        }
    }
    let round = server.services.round(service);
    let held = std::time::Instant::now() + crate::lease::HOLD;
    let upstream = loop {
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
        .carry(service, false, round, Carrying::new(Box::new(socket), upstream))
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
    fn postgres_gets_an_address_for_reads() {
        let source = "[databases.main]\nengine = \"postgres\"\n[databases.cache]\nengine = \"redis\"\n\
                      [databases.old]\nengine = \"postgres\"\n[services.old-read]\nimage = \"a\"\n";
        let spec = Arc::new(parse_toml(source).unwrap());
        let ports = BTreeMap::from([
            ("main".to_owned(), vec![5432]),
            ("cache".to_owned(), vec![6379]),
            ("old".to_owned(), vec![5432]),
        ]);
        let found = read_addresses(&Reading::Current(spec), &ports, &HashMap::new());
        let main = BTreeMap::from([("main-read".to_owned(), "main".to_owned())]);
        assert_eq!(found, main);
        let stubs = ["main", "main-read", "gone-read"].map(|n| (n.to_owned(), (String::new(), true)));
        assert_eq!(read_addresses(&Reading::Unreadable, &ports, &stubs.into()), main);
    }

    #[test]
    fn a_cookie_names_one_copy() {
        let copy = Copy { server: 0xbeef, container: "0123456789ab".into() };
        assert_eq!(copy.to_string(), "beef-0123456789ab");
        assert_eq!(Copy::read("beef-0123456789ab"), Some(copy));
        for wrong in ["", "beef", "beef-", "x-01", "1-../a", "1-a&b=c", "-ab"] {
            assert_eq!(Copy::read(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn forwards_each_port_to_its_listener() {
        let script = script(
            IpAddr::from([172, 20, 0, 1]),
            &[(5432, 40001), (8080, 40002)],
            &[(8125, 40003)],
        );
        assert_eq!(
            script,
            "socat TCP-LISTEN:5432,fork,reuseaddr TCP:172.20.0.1:40001 &\n\
             socat TCP-LISTEN:8080,fork,reuseaddr TCP:172.20.0.1:40002 &\n\
             socat -T 60 UDP-LISTEN:8125,fork,reuseaddr,max-children=512 UDP:172.20.0.1:40003 &\nwait"
        );
        let before = HashMap::from([((5432, false), 40001), ((8080, false), 40002), ((8125, true), 40003)]);
        assert_eq!(read_script(&script), before);
        assert!(read_script("-c").is_empty());
    }

    #[tokio::test]
    async fn a_restart_listens_on_the_same_port_unless_its_taken() {
        let here = IpAddr::from([127, 0, 0, 1]);
        let first = listen(here, None).await.unwrap();
        let port = first.local_addr().unwrap().port();
        let other = listen(here, Some(&port)).await.unwrap();
        assert_ne!(other.local_addr().unwrap().port(), port);
        drop(first);
        let again = listen(here, Some(&port)).await.unwrap();
        assert_eq!(again.local_addr().unwrap().port(), port);
    }
}
