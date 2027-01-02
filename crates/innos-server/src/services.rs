use crate::store::{Hosting as _, Install};
use crate::store::{Screen, ServiceAccess};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io,
    net::{IpAddr, Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    fs,
    process::Command,
    sync::OwnedMutexGuard,
    time::{Instant, timeout},
};

mod asking;
mod backups;
pub mod boot;
pub mod chunks;
pub(crate) mod contain;
pub mod disks;
mod found;
pub(crate) mod gpus;
mod images;
mod logs;
pub mod policies;
pub mod policy;
mod runs;
pub(crate) mod subnets;
pub(crate) mod together;

pub use backups::{Backup, Kind as BackupKind, RemoteBackup};
pub use found::Others;
pub use runs::valid_run;

use crate::{
    docker::{Container, Docker},
    handover::{Carrying, Handover},
    jobs::{Jobs, Running},
    pull::{self, Pull},
    space::MIN_FREE,
    template::{self, Values},
};
use innos::{
    error::{AppError, Result},
    store::{Mode, Store},
};

pub const PREFIX: &str = "innos-";
const COMPOSE_FILE: &str = "compose.yaml";
const CLOSED_FILE: &str = "innos.closed.yaml";
const MESH_FILE: &str = "innos.mesh.yaml";
const SUBNETS_FILE: &str = "innos.subnets.yaml";
pub const MESH_NETWORK: &str = "innos-mesh";
pub const SERVICE_NETWORK: &str = "innos-svc-";
pub const CUT_NETWORK: &str = "innos-cut-";
const FOLDER_FILE: &str = "innos.folder";
const GENERATION_FILE: &str = "innos.generation";
const PREVIOUS_FILE: &str = "innos.previous.yaml";
const REGISTRY_DIR: &str = "innos.docker";
const COPY_ID: usize = 12;
const PORT_HELD_FOR: Duration = Duration::from_secs(10 * 60);
const SETTLE_POLL: Duration = Duration::from_secs(2);
const NAMES_WITHIN: Duration = Duration::from_secs(30);
const PORTS: [std::ops::RangeInclusive<u16>; 2] = [8080..=8099, 20000..=29999];
const PROJECT_LABEL: &str = "com.docker.compose.project";
const TIMEOUT: Duration = Duration::from_secs(15 * 60);
const COPY_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(60);
const PROCESSORS_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Serialize)]
pub struct Service {
    name: String,
    status: &'static str,
    containers: Vec<Container>,
    port: Option<u16>,
    public: bool,
    local: bool,
    embed: bool,
    screen: Option<Screen>,
    version: Option<String>,
    settings: Option<BTreeMap<String, String>>,
    background: bool,
    deployed: bool,
    revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    database: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    on_disk: bool,
    pub domain: Option<String>,
}

pub struct FromStore {
    pub version: String,
    pub timezone: String,
    pub web_port: Option<u16>,
    pub settings: BTreeMap<String, String>,
    pub domain: Option<String>,
}

pub struct Opens {
    pub local: bool,
    pub embed: bool,
    pub screen: Option<Screen>,
}

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct Target {
    pub port: u16,
    pub public: bool,
    pub embed: bool,
    pub screen: Option<Screen>,
    #[serde(default = "up")]
    pub up: bool,
}

fn up() -> bool {
    true
}

pub struct Services {
    dir: PathBuf,
    docker: Arc<Docker>,
    store: Store,
    program: PathBuf,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub jobs: Arc<Jobs>,
    steady_for: Duration,
    settle_within: Duration,
    chunks: chunks::Chunks,
    measured: Mutex<backups::Measured>,
    pub backed_up: tokio::sync::watch::Sender<u64>,
    pub offsite: crate::offsite::Tracker,
    pub alerts: Arc<crate::alerts::Alerts>,
    cuts: tokio::sync::watch::Sender<BTreeMap<String, Cut>>,
    askers: asking::Askers,
    follows: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<Followed>>>>>,
    copied: Mutex<HashMap<String, Copied>>,
    reserved: Mutex<HashMap<u16, (String, Instant)>>,
    making_mesh: tokio::sync::Mutex<()>,
    /// Chosen for networks that Docker hasn't made yet.
    subnets: tokio::sync::Mutex<BTreeMap<String, subnets::Subnet>>,
    pub meshed: tokio::sync::watch::Sender<u64>,
    given_up: Mutex<HashSet<String>>,
    /// Containers that were healthy at some point since they started.
    well: Mutex<HashSet<String>>,
    turns: AtomicUsize,
    seen: Mutex<HashMap<String, (Instant, Vec<(std::net::IpAddr, bool)>)>>,
    pub leases: crate::lease::Leases,
    pub handover: Handover,
    held: Mutex<BTreeSet<String>>,
    runs: runs::Runs,
    used: images::Used,
    pub logbook: Arc<crate::logbook::Logbook>,
    pub uses: crate::wake::Uses,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cut {
    pub round: u64,
    pub off: bool,
}

#[derive(Clone, Copy)]
struct Followed {
    at: Instant,
    round: Option<u64>,
    follows: bool,
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub struct RoleChange {
    pub host: String,
    pub server_id: u64,
    pub standbys: Vec<u64>,
    pub generation: Option<u64>,
    pub writer: Option<u64>,
}

struct Copied {
    at: Instant,
    writer: Option<u64>,
    generation: Option<u64>,
}

impl Copied {
    /// A new leader doesn't know what the last one asked for, so it may ask for the same copy again.
    fn answers(&self, asked: Instant, change: &RoleChange) -> bool {
        self.at >= asked
            && change.writer.is_some()
            && self.writer == change.writer
            && self.generation == change.generation
    }
}

pub(crate) fn reads(name: &str) -> String {
    format!("{name}/reads")
}

const FOLLOWED_FOR: Duration = Duration::from_secs(2);
const SEEN_FOR: Duration = Duration::from_secs(2);
/// How long a copy finishes what it was asked before it's told to stop.
const LEAVES_FOR: Duration = Duration::from_secs(2);
const FOLLOWS_WITHIN: Duration = Duration::from_secs(5);
pub(crate) const FENCE_WITHIN: Duration = Duration::from_secs(5);
const HEALTH_EVERY: Duration = Duration::from_secs(5);
const SICK_FOR: Duration = Duration::from_secs(10);
const NEVER_WELL_FOR: Duration = Duration::from_secs(60);
const RESTART_BACKOFF: Duration = Duration::from_secs(60);
const RESTART_BACKOFF_CAP: Duration = Duration::from_secs(5 * 60);

pub(crate) fn valid_name(name: &str) -> bool {
    name != "local"
        && (1..=63).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn health_of(status: &str) -> &'static str {
    match status {
        s if s.contains("(unhealthy)") => "unhealthy",
        s if s.contains("(healthy)") => "healthy",
        s if s.contains("(health: starting)") => "starting",
        _ => "",
    }
}

fn status(containers: &[Container]) -> &'static str {
    let running = containers.iter().filter(|c| c.state == "running").count();
    let done = containers.iter().filter(|c| together::finished(c)).count();
    match running {
        _ if containers.is_empty() => "not_created",
        0 => "stopped",
        n if n + done == containers.len() => "running",
        _ => "partial",
    }
}

fn closed_ports(config: &Value) -> Result<String> {
    let mut parts = String::from("services:\n");
    for (name, part) in config["services"].as_object().into_iter().flatten() {
        if part["network_mode"] == "host" {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "host_network"));
        }
        let Some(ports) = part["ports"].as_array().filter(|p| !p.is_empty()) else {
            continue;
        };
        let ports: Vec<Value> = ports
            .iter()
            .cloned()
            .map(|mut port| {
                port["host_ip"] = json!("127.0.0.1");
                port
            })
            .collect();
        let name = serde_json::to_string(name).map_err(AppError::internal)?;
        let ports = serde_json::to_string(&ports).map_err(AppError::internal)?;
        parts.push_str(&format!("  {name}:\n    ports: !override {ports}\n"));
    }
    if parts == "services:\n" {
        parts = "services: {}\n".into();
    }
    Ok(parts)
}

enum New {
    Scaled(String, usize),
    Groups(Vec<Vec<String>>),
}

pub struct Joined {
    pub ip: Option<IpAddr>,
    pub aliases: BTreeSet<String>,
}

async fn forget_overlays(dir: &Path) -> Result<()> {
    for file in [CLOSED_FILE, MESH_FILE, SUBNETS_FILE] {
        let file = dir.join(file);
        if fs::try_exists(&file).await? {
            fs::remove_file(&file).await?;
        }
    }
    Ok(())
}

pub fn service_network(name: &str) -> String {
    network_of(name, false)
}

pub fn network_of(name: &str, cut: bool) -> String {
    format!("{}{name}", if cut { CUT_NETWORK } else { SERVICE_NETWORK })
}

pub fn network_owner(network: &str) -> Option<&str> {
    network
        .strip_prefix(SERVICE_NETWORK)
        .or_else(|| network.strip_prefix(CUT_NETWORK))
}

fn mesh_overlay(config: &Value, network: &str) -> Option<String> {
    let mut parts = serde_json::Map::new();
    for (name, part) in config["services"].as_object().into_iter().flatten() {
        if part.get("network_mode").is_some_and(|mode| !mode.is_null()) {
            continue;
        }
        let mut networks: serde_json::Map<String, Value> = part["networks"]
            .as_object()
            .map(|existing| existing.keys().map(|k| (k.clone(), json!({}))).collect())
            .unwrap_or_else(|| [("default".to_owned(), json!({}))].into_iter().collect());
        networks.insert(network.to_owned(), json!({}));
        parts.insert(name.clone(), json!({ "networks": networks }));
    }
    if parts.is_empty() {
        return None;
    }
    let overlay = json!({
        "services": parts,
        "networks": { network: { "external": true, "name": network } },
    });
    serde_json::to_string(&overlay).ok()
}

fn published(containers: &[Container]) -> Vec<u16> {
    let mut ports: Vec<_> = containers
        .iter()
        .flat_map(|c| &c.ports)
        .filter(|p| p.protocol == "tcp")
        .filter_map(|p| p.public)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

fn health(containers: &[Container]) -> bool {
    let running = containers.iter().filter(|c| c.state == "running").count();
    running > 0
        && containers.iter().all(|c| match c.state.as_str() {
            "running" => ready(std::slice::from_ref(c)),
            "exited" => c.status.starts_with("Exited (0)"),
            _ => false,
        })
}

fn checked(containers: &[Container]) -> bool {
    let mut running = containers.iter().filter(|c| c.state == "running").peekable();
    running.peek().is_some()
        && running.all(|c| match health_of(&c.status) {
            "healthy" => c.ready != Some(false),
            "" => c.ready == Some(true),
            _ => false,
        })
}

fn restart_wait(tries: u32) -> Duration {
    (RESTART_BACKOFF * 2u32.pow(tries.clamp(1, 10) - 1)).min(RESTART_BACKOFF_CAP)
}

fn ready(containers: &[Container]) -> bool {
    containers
        .iter()
        .filter(|c| c.state == "running")
        .all(|c| c.ready != Some(false) && !matches!(health_of(&c.status), "starting" | "unhealthy"))
}

fn same_ports(containers: &[Container], port: u16) -> Vec<u16> {
    let part = |c: &Container| c.labels.get(together::COPY).or(c.labels.get(together::PART)).cloned();
    let offered = containers.iter().find_map(|c| {
        let open = c.ports.iter().find(|p| p.public == Some(port))?;
        Some((part(c), open.private))
    });
    let mut ports: Vec<u16> = containers
        .iter()
        .filter(|c| c.state == "running" && ready(std::slice::from_ref(c)))
        .filter_map(|c| {
            let (from, private) = offered.as_ref()?;
            let open = c.ports.iter().filter(|p| p.private == *private && p.protocol == "tcp");
            open.filter_map(|p| p.public).min().filter(|_| part(c) == *from)
        })
        .collect();
    ports.sort_unstable();
    ports
}

fn scale_of(compose: &str) -> Option<(Value, usize)> {
    let mut config: Value = serde_json::from_str(compose).ok()?;
    let parts = config["services"].as_object_mut().filter(|parts| parts.len() == 1)?;
    let part = parts.values_mut().next()?.as_object_mut()?;
    let scale = part.remove("scale").and_then(|n| n.as_u64()).unwrap_or(1);
    Some((config, usize::try_from(scale).ok()?))
}

fn only_scales(previous: &str, compose: &str) -> bool {
    match (scale_of(previous), scale_of(compose)) {
        (Some((had, before)), Some((wanted, after))) => had == wanted && before != after,
        _ => false,
    }
}

impl Service {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    pub fn background(&self) -> bool {
        self.background
    }

    pub(crate) fn is_up(&self) -> bool {
        matches!(self.status, "running" | "partial")
    }
}

fn only_of(name: &str, mut containers: Vec<Container>) -> Vec<Container> {
    let project = format!("{PREFIX}{name}");
    containers.retain(|c| c.labels.get(PROJECT_LABEL) == Some(&project));
    containers
}

impl Services {
    pub fn new(dir: PathBuf, docker: Arc<Docker>, store: Store, program: PathBuf) -> Self {
        let logbook = Arc::new(crate::logbook::Logbook::new(dir.with_file_name("logs")));
        Self {
            chunks: chunks::Chunks::new(chunks::under(&dir.with_file_name("backups"))),
            measured: Mutex::default(),
            backed_up: tokio::sync::watch::Sender::new(0),
            offsite: crate::offsite::Tracker::new(dir.parent().unwrap_or(&dir)),
            alerts: Arc::new(crate::alerts::Alerts::new(store.clone())),
            cuts: tokio::sync::watch::Sender::default(),
            askers: asking::Askers::default(),
            follows: Mutex::default(),
            reserved: Mutex::default(),
            making_mesh: tokio::sync::Mutex::default(),
            subnets: tokio::sync::Mutex::default(),
            meshed: tokio::sync::watch::Sender::new(0),
            given_up: Mutex::default(),
            well: Mutex::default(),
            turns: AtomicUsize::default(),
            uses: crate::wake::Uses::default(),
            seen: Mutex::default(),
            leases: crate::lease::Leases::default(),
            handover: Handover::default(),
            held: Mutex::new(Self::held_in(&dir)),
            dir,
            docker,
            store,
            program,
            locks: Mutex::default(),
            copied: Mutex::default(),
            jobs: Arc::default(),
            runs: runs::Runs::default(),
            used: images::Used::default(),
            logbook,
            steady_for: Duration::from_secs(10),
            settle_within: Duration::from_secs(120),
        }
    }

    pub fn taking_over(mut self, handover: Handover) -> Self {
        self.handover = handover;
        self
    }

    pub fn settle_after(mut self,steady_for: Duration, within: Duration) -> Self {
        self.steady_for = steady_for;
        self.settle_within = within;
        self
    }

    pub fn docker_api(&self) -> &Arc<Docker> {
        &self.docker
    }

    fn service_dir(&self, name: &str) -> Result<PathBuf> {
        if !valid_name(name) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
        }
        Ok(self.dir.join(name))
    }

    async fn lock(&self, name: &str) -> OwnedMutexGuard<()> {
        let lock = self
            .locks
            .lock()
            .unwrap()
            .entry(name.to_owned())
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    /// Tells clients the moment a container starts, stops or changes health.
    pub async fn keep_watching(self: Arc<Self>) {
        loop {
            let watched = self
                .docker
                .watch_containers(|| innos::changes::emit(&["services", "deploy"]))
                .await;
            if let Err(error) = watched {
                tracing::debug!(%error, "following container events");
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    fn note_well(&self, containers: &[Container]) {
        let healthy = containers.iter().filter(|c| c.status.contains("(healthy)"));
        self.well.lock().unwrap().extend(healthy.map(|c| c.id.clone()));
    }

    pub async fn keep_healthy(self: Arc<Self>) {
        let mut sick: HashMap<String, Instant> = HashMap::new();
        let mut restarted: HashMap<String, (u32, Instant)> = HashMap::new();
        let mut seen = Vec::new();
        loop {
            tokio::time::sleep(HEALTH_EVERY).await;
            let Ok(containers) = self.docker.known_containers().await else {
                continue;
            };
            let mut states: Vec<_> = containers
                .iter()
                .map(|c| (c.id.clone(), c.state.clone(), health_of(&c.status), c.ready))
                .collect();
            states.sort();
            if states != seen {
                seen = states;
                innos::changes::emit(&["services", "deploy"]);
            }
            self.rejoin(&containers).await;
            self.well.lock().unwrap().retain(|id| containers.iter().any(|c| &c.id == id && c.state == "running"));
            self.note_well(&containers);
            let unhealthy: Vec<(String, String)> = containers
                .into_iter()
                .filter(|c| c.state == "running" && c.status.contains("(unhealthy)"))
                .filter(|c| {
                    c.labels.get("com.docker.compose.service").map(String::as_str)
                        != Some(crate::databases::SERVICE)
                })
                .filter_map(|c| {
                    let name = c.labels.get(PROJECT_LABEL)?.strip_prefix(PREFIX)?.to_owned();
                    Some((c.id, name))
                })
                .collect();
            sick.retain(|id, _| unhealthy.iter().any(|(sick, _)| sick == id));
            restarted.retain(|_, (_, at)| at.elapsed() < 2 * RESTART_BACKOFF_CAP);
            for (id, name) in unhealthy {
                let since = *sick.entry(id.clone()).or_insert_with(Instant::now);
                let sick_for = if self.well.lock().unwrap().contains(&id) { SICK_FOR } else { NEVER_WELL_FOR };
                let tries = restarted.get(&id).map_or(0, |(tries, _)| *tries);
                let waiting = restarted
                    .get(&id)
                    .is_some_and(|(tries, at)| at.elapsed() < restart_wait(*tries));
                if since.elapsed() < sick_for || waiting {
                    continue;
                }
                let lock = self.locks.lock().unwrap().entry(name.clone()).or_default().clone();
                let Ok(_guard) = lock.try_lock_owned() else {
                    continue;
                };
                tracing::warn!(service = name, container = id, "restarting a copy that failed its health check");
                match self.docker(&["restart", &id]).await {
                    Ok(_) => {
                        self.docker.probes.forget(&id);
                        restarted.insert(id.clone(), (tries + 1, Instant::now()));
                        self.well.lock().unwrap().remove(&id);
                        sick.remove(&id);
                    }
                    Err(error) => tracing::warn!(%error, service = name, "restarting an unhealthy copy"),
                }
            }
        }
    }

    pub async fn list(&self) -> Result<Vec<Service>> {
        self.list_of(self.docker.containers()).await
    }

    /// Like `list`, but only asks docker again once something changed.
    pub async fn known_list(&self) -> Result<Vec<Service>> {
        self.list_of(self.docker.known_containers()).await
    }

    async fn list_of(&self, containers: impl Future<Output = Result<Vec<Container>>>) -> Result<Vec<Service>> {
        let mut names = Vec::new();
        let mut on_disks = BTreeSet::new();
        match fs::read_dir(&self.dir).await {
            Ok(mut entries) => {
                while let Some(entry) = entries.next_entry().await? {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let compose = entry.path().join(COMPOSE_FILE);
                    if valid_name(&name) && fs::try_exists(&compose).await? {
                        if crate::deploy::disks::uses_disks(&fs::read_to_string(&compose).await.unwrap_or_default()) {
                            on_disks.insert(name.clone());
                        }
                        names.push(name);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        names.sort();

        let mut projects: HashMap<String, Vec<Container>> = HashMap::new();
        for container in containers.await? {
            if let Some(project) = container.labels.get(PROJECT_LABEL) {
                projects.entry(project.clone()).or_default().push(container);
            }
        }
        let access = self.store.service_access().await?;
        let installs = self.store.installs().await?;
        let deployed = self.store.deployed().await?;
        Ok(names
            .into_iter()
            .map(|name| {
                let containers = projects
                    .remove(&format!("{PREFIX}{name}"))
                    .unwrap_or_default();
                let chosen = access.iter().find(|a| a.name == name);
                let serving: Vec<Container> = containers
                    .iter()
                    .filter(|c| c.state == "running" && ready(std::slice::from_ref(c)))
                    .cloned()
                    .collect();
                let open = match published(&serving) {
                    open if open.is_empty() => published(&containers),
                    open => open,
                };
                let port = chosen
                    .and_then(|a| a.port)
                    .filter(|port| open.contains(port) || open.is_empty())
                    .or_else(|| open.first().copied());
                let install = installs.iter().find(|i| i.name == name);
                let deploy = deployed.iter().find(|d| d.name == name);
                Service {
                    background: deploy.is_some_and(|d| d.background),
                    deployed: deploy.is_some(),
                    revision: deploy.and_then(|d| d.revision.clone()),
                    port,
                    public: chosen.is_some_and(|a| a.public),
                    local: chosen.is_some_and(|a| a.local),
                    embed: chosen.is_some_and(|a| a.embed),
                    screen: chosen.and_then(|a| a.screen),
                    version: install.map(|i| template::tag(&i.version).to_owned()),
                    settings: install
                        .map(|i| serde_json::from_str(&i.settings).unwrap_or_default()),
                    status: status(&containers),
                    database: containers
                        .iter()
                        .find_map(|c| c.labels.get(crate::databases::LABEL).cloned()),
                    domain: None,
                    on_disk: on_disks.contains(&name),
                    name,
                    containers,
                }
            })
            .collect())
    }

    pub async fn copies(&self) -> Result<Vec<(String, Container)>> {
        Ok(copies_in(self.docker.containers().await?))
    }

    pub(crate) async fn known_copies(&self) -> Result<Vec<(String, Container)>> {
        Ok(copies_in(self.docker.known_containers().await?))
    }

    pub fn is_database(container: &Container) -> bool {
        container.labels.get("com.docker.compose.service").map(String::as_str)
            == Some(crate::databases::SERVICE)
    }

    pub async fn web_target(&self, name: &str) -> Result<Option<u16>> {
        let service = self
            .list()
            .await?
            .into_iter()
            .find(|service| service.name == name);
        Ok(service.and_then(|service| {
            let port = service.port?;
            service
                .containers
                .iter()
                .flat_map(|c| &c.ports)
                .find(|p| p.protocol == "tcp" && p.public == Some(port))
                .map(|p| p.private)
        }))
    }

    pub async fn target(&self, name: &str) -> Result<Option<Target>> {
        let service = self
            .known_list()
            .await?
            .into_iter()
            .find(|service| service.name == name);
        Ok(service.and_then(|service| {
            let port = service.port?;
            let serving = same_ports(&service.containers, port);
            let turn = self.turns.fetch_add(1, Ordering::Relaxed);
            Some(Target {
                up: service.is_up() && (!serving.is_empty() || ready(&service.containers)),
                port: serving.get(turn % serving.len().max(1)).copied().unwrap_or(port),
                public: service.public,
                embed: service.embed,
                screen: service.screen,
            })
        }))
    }

    pub async fn set_access(&self, mut new: ServiceAccess) -> Result<()> {
        self.service_dir(&new.name)?;
        let dir = self.installed(&new.name).await?;
        let services = self.list().await?;
        let service = services.iter().find(|service| service.name == new.name);
        if let Some(port) = new.port {
            let open = service
                .map(|service| published(&service.containers))
                .unwrap_or_default();
            let allowed = if open.is_empty() {
                port > 0 && self.host_network(&new.name).await?
            } else {
                open.contains(&port)
            };
            if !allowed {
                return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_port"));
            }
        }
        let old = self.access(&new.name).await?;
        new.screen = old.screen;
        new.embed &= old.screen != Some(Screen::Windows);
        new.public &= old.screen.is_none();
        new.local &= old.screen.is_none();
        self.store.set_service_access(&new).await?;
        if old.local == new.local {
            return Ok(());
        }
        let _guard = self.lock(&new.name).await;
        let running = service.is_some_and(Service::is_up);
        if let Err(error) = self.apply(&new.name, &dir, running).await {
            self.store.set_service_access(&old).await?;
            if let Err(error) = self.apply(&new.name, &dir, running).await {
                tracing::warn!(%error, service = new.name, "restoring which ports are open");
            }
            return Err(error);
        }
        Ok(())
    }

    async fn config(&self, name: &str) -> Result<Value> {
        let config = self
            .compose_output(name, &["config", "--format", "json"])
            .await?;
        serde_json::from_slice(&config).map_err(AppError::internal)
    }

    pub async fn database(&self, name: &str) -> Option<crate::databases::Database> {
        let compose = fs::read_to_string(self.dir.join(name).join(COMPOSE_FILE)).await.ok()?;
        if !compose.contains(crate::databases::LABEL) {
            return None;
        }
        let config = self.config(name).await.ok()?;
        let label = config["services"][crate::databases::SERVICE]["labels"]
            [crate::databases::LABEL]
            .as_str()?;
        crate::databases::Database::from_label(label)
    }

    pub async fn database_stats(
        &self,
        name: &str,
    ) -> Result<Option<(crate::databases::Database, crate::databases::Stats)>> {
        self.service_dir(name)?;
        let Some(database) = self.running_database(name).await else {
            return Ok(None);
        };
        let mut stats = self.ask_stats(name, &database).await?;
        stats.generation = self.generation(name).await;
        Ok(Some((database, stats)))
    }

    async fn database_container(&self, name: &str) -> Option<Container> {
        let project = format!("{PREFIX}{name}");
        let mut containers = self.docker.known().await.ok()?.into_iter();
        containers.find(|c| c.labels.get(PROJECT_LABEL) == Some(&project) && Self::is_database(c) && c.state == "running")
    }

    async fn running_database(&self, name: &str) -> Option<crate::databases::Database> {
        let container = self.database_container(name).await;
        let label = container.as_ref().and_then(|c| c.labels.get(crate::databases::LABEL));
        match label.and_then(|label| crate::databases::Database::from_label(label)) {
            Some(database) => Some(database),
            None => self.database(name).await,
        }
    }

    async fn database_exec(&self, name: &str, script: &str) -> Result<Vec<u8>> {
        if let Some(container) = self.database_container(name).await {
            let command = ["sh", "-c", script];
            let (code, out, errors) = timeout(TIMEOUT, crate::exec::output(&self.docker.socket, &container.id, &command))
                .await
                .map_err(|_| crate::failed::compose("the database command timed out".into()))??;
            return match code {
                0 => Ok(out),
                _ => Err(crate::failed::compose(String::from_utf8_lossy(&errors).trim().to_owned())),
            };
        }
        self.compose_output(
            name,
            &["exec", "-T", crate::databases::SERVICE, "sh", "-c", script],
        )
        .await
    }

    pub async fn wait_for_database(&self, name: &str, database: &crate::databases::Database) -> bool {
        let ready = database.ready_script();
        let started = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if self.database_exec(name, &ready).await.is_ok() {
                return true;
            }
            if started.elapsed() > Duration::from_secs(300) {
                return false;
            }
        }
    }

    async fn generation(&self, name: &str) -> Option<u64> {
        let path = self.service_dir(name).ok()?.join(GENERATION_FILE);
        fs::read_to_string(path).await.ok()?.trim().parse().ok()
    }

    async fn set_generation(&self, name: &str, generation: Option<u64>) -> Result<()> {
        let path = self.service_dir(name)?.join(GENERATION_FILE);
        match generation {
            Some(generation) => write_private(&path, &generation.to_string()).await?,
            None if fs::try_exists(&path).await? => fs::remove_file(&path).await?,
            None => {}
        }
        Ok(())
    }

    async fn change_admin(
        &self,
        name: &str,
        from: &crate::databases::Admin,
        to: &crate::databases::Admin,
    ) -> Result<()> {
        let (script, input) = from.change(to);
        let (ok, text) = self
            .database_feed_within(name, &["sh", "-c", &script], &input, Duration::from_secs(120))
            .await?;
        if !ok {
            return Err(crate::failed::compose(format!(
                "changing the database's password: {}",
                text.trim()
            )));
        }
        Ok(())
    }

    async fn forget_old_admin(&self, name: &str, admin: &crate::databases::Admin) {
        if let Some(script) = admin.forget_old()
            && let Err(error) = self.database_exec(name, &script).await
        {
            tracing::warn!(%error, service = name, "dropping the database's old password");
        }
    }

    pub async fn database_accounts(
        &self,
        name: &str,
        wanted: &crate::databases::accounts::Wanted,
    ) -> Result<Vec<String>> {
        self.service_dir(name)?;
        let database = self
            .database(name)
            .await
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_a_database"))?;
        let Some(inventory) = database.inventory_script() else {
            return Ok(Vec::new());
        };
        let _guard = self.lock(name).await;
        let failed = |text: String| {
            AppError::internal(format!("setting up database logins: {}", text.trim()))
        };
        let (ok, text) = self
            .database_feed(name, &["sh", "-c", &inventory], "")
            .await?;
        if !ok {
            return Err(failed(text));
        }
        let found = database.parse_inventory(&text);
        if let Some((run, sql)) = database.accounts_script(wanted, &found) {
            let (ok, text) = self.database_feed(name, &["sh", "-c", &run], &sql).await?;
            if !ok {
                return Err(failed(text));
            }
        }
        Ok(wanted.unused(&found))
    }

    pub async fn database_role(
        &self,
        name: &str,
        action: &str,
        change: &RoleChange,
    ) -> Result<()> {
        let asked = Instant::now();
        self.service_dir(name)?;
        let database = self
            .database(name)
            .await
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_a_database"))?;
        let _guard = self.lock(name).await;
        match action {
            "prepare" => {
                if let Some(script) = database.prepare_script(&change.standbys) {
                    self.database_exec(name, &script).await?;
                }
            }
            "promote" => {
                self.copied.lock().unwrap().remove(name);
                // Cut on both sides, so no read connection lives on into a copy that takes writes.
                self.cut(&reads(name));
                let promoted = self.database_exec(name, &database.promote_script()).await;
                self.cut(&reads(name));
                promoted?;
            }
            "sync" | "unsync" => {
                if let Some(script) = database.synchronous_script(action == "sync") {
                    self.database_exec(name, &script).await?;
                }
            }
            "slot" => {
                if let Some(script) = database.use_slot_script(change.server_id) {
                    self.database_exec(name, &script).await?;
                }
            }
            "follow" => {
                if self.copied.lock().unwrap().get(name).is_some_and(|c| c.answers(asked, change)) {
                    return Ok(());
                }
                if self.writing(name, &database).await {
                    let job = self.begin(name, "backup")?;
                    let compose =
                        fs::read_to_string(self.service_dir(name)?.join(COMPOSE_FILE)).await?;
                    let saved = self
                        .back_up_locked(&job, name, &compose, backups::Kind::BeforeRestore, false)
                        .await
                        .map(drop);
                    job.finish(&saved);
                    saved?;
                }
                self.follow_now(name, &database, &change.host, change.server_id).await?;
                self.set_generation(name, change.generation).await?;
                let copied = Copied {
                    at: Instant::now(),
                    writer: change.writer,
                    generation: change.generation,
                };
                self.copied.lock().unwrap().insert(name.to_owned(), copied);
            }
            _ => return Err(AppError::Api(StatusCode::NOT_FOUND, "unknown_action")),
        }
        Ok(())
    }

    pub async fn fence_database(&self, name: &str, first: bool, hard: bool) -> Result<bool> {
        self.cut(name);
        let Some(script) = self.database(name).await.and_then(|d| d.fence_script(first)) else {
            return Ok(false);
        };
        let mut command = self
            .compose_command(
                name,
                &["exec", "-T", crate::databases::SERVICE, "sh", "-c", &script],
            )
            .await?;
        command.kill_on_drop(true);
        let failed = match timeout(FENCE_WITHIN, command.output()).await {
            Ok(Ok(output)) if output.status.success() => return Ok(true),
            Ok(Ok(output)) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "it didn't answer in time".into(),
        };
        if !hard {
            return Err(crate::failed::compose(failed));
        }
        tracing::warn!(service = name, failed, "pausing the database instead");
        self.pause_database(name).await?;
        Ok(true)
    }

    async fn pause_database(&self, name: &str) -> Result<()> {
        let mut command = self
            .compose_command(name, &["pause", crate::databases::SERVICE])
            .await?;
        command.kill_on_drop(true);
        match timeout(FENCE_WITHIN, command.output()).await {
            Ok(Ok(output)) if output.status.success() => Ok(()),
            Ok(Ok(output)) => Err(crate::failed::compose(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            )),
            Ok(Err(error)) => Err(error.into()),
            Err(_) => Err(crate::failed::compose("pausing the database timed out".into())),
        }
    }

    pub async fn unpause_databases(&self) -> Result<Vec<String>> {
        let paused: BTreeSet<String> = self
            .docker
            .containers()
            .await?
            .into_iter()
            .filter(|c| c.state == "paused")
            .filter(|c| {
                c.labels.get("com.docker.compose.service").map(String::as_str)
                    == Some(crate::databases::SERVICE)
            })
            .filter_map(|c| {
                c.labels
                    .get(PROJECT_LABEL)?
                    .strip_prefix(PREFIX)
                    .map(str::to_owned)
            })
            .collect();
        let mut done = Vec::new();
        for name in paused {
            if self.database(&name).await.is_none() {
                continue;
            }
            self.compose_output(&name, &["unpause", crate::databases::SERVICE])
                .await?;
            done.push(name);
        }
        Ok(done)
    }

    pub fn cut(&self, name: &str) {
        self.cuts.send_modify(|cuts| {
            let cut = cuts.entry(name.to_owned()).or_default();
            cut.round += 1;
            cut.off = true;
        });
    }

    pub async fn follows(&self, name: &str) -> bool {
        let round = self.round(&reads(name));
        let held = self
            .follows
            .lock()
            .unwrap()
            .entry(name.to_owned())
            .or_default()
            .clone();
        let mut last = held.lock().await;
        if let Some(seen) = *last
            && seen.round == round
            && seen.at.elapsed() < FOLLOWED_FOR
        {
            return seen.follows;
        }
        let ask = async {
            let database = self.running_database(name).await?;
            let read = |answer: &str| Some(answer.trim() == "t");
            self.ask_database(name, &database, &database.follows_question()?, read).await.ok()
        };
        let answer = tokio::time::timeout(FOLLOWS_WITHIN, ask).await.ok().flatten();
        let follows = answer.unwrap_or(false);
        *last = Some(Followed {
            at: Instant::now(),
            round,
            follows,
        });
        follows
    }

    pub fn reconnect(&self) {
        self.cuts.send_if_modified(|cuts| {
            let mut changed = false;
            for cut in cuts.values_mut().filter(|cut| cut.off) {
                cut.off = false;
                changed = true;
            }
            changed
        });
    }

    pub fn round(&self, name: &str) -> Option<u64> {
        self.cuts.borrow().get(name).map(|cut| cut.round)
    }

    pub async fn carry(&self, service: &str, to_reads: bool, round: Option<u64>, mut carrying: Carrying) -> Result<()> {
        let key = if to_reads { reads(service) } else { service.to_owned() };
        let mut stopping = self.handover.stopping();
        let mut cuts = self.cuts.subscribe();
        let still = |cuts: &BTreeMap<String, Cut>| cuts.get(&key).map(|cut| cut.round) == round;
        if !still(&cuts.borrow_and_update()) {
            return Ok(());
        }
        tokio::select! {
            done = carrying.carry() => return done.map_err(Into::into),
            _ = cuts.wait_for(|cuts| !still(cuts)) => return Ok(()),
            () = stopping.wait() => {}
        }
        self.handover.hold(service, to_reads, carrying).await;
        Ok(())
    }

    async fn database_feed(
        &self,
        name: &str,
        args: &[&str],
        input: &str,
    ) -> Result<(bool, String)> {
        self.database_feed_within(name, args, input, Duration::from_secs(45))
            .await
    }

    async fn database_feed_within(
        &self,
        name: &str,
        args: &[&str],
        input: &str,
        wait: Duration,
    ) -> Result<(bool, String)> {
        use std::process::Stdio;
        use tokio::io::AsyncWriteExt;
        let mut full = vec!["exec", "-T", crate::databases::SERVICE];
        full.extend_from_slice(args);
        let mut command = self.compose_command(name, &full).await?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input.as_bytes()).await?;
        }
        let output = timeout(wait, child.wait_with_output())
            .await
            .map_err(|_| AppError::Api(StatusCode::GATEWAY_TIMEOUT, "query_timed_out"))??;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        if !output.status.success() && text.trim().is_empty() {
            text = String::from_utf8_lossy(&output.stderr).into_owned();
        }
        Ok((output.status.success(), text))
    }

    pub async fn database_query(
        &self,
        name: &str,
        inside: &str,
        query: &str,
        write: bool,
    ) -> Result<crate::databases::Answer> {
        self.service_dir(name)?;
        let database = self
            .database(name)
            .await
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_a_database"))?;
        if query.len() > 100_000 {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "query_too_long"));
        }
        let (ok, text) = if database.engine == crate::databases::Engine::Redis {
            let words = crate::databases::words(query);
            if !database.redis_allowed(&words, write) {
                return Ok(crate::databases::Answer {
                    error: Some(
                        "That command changes data. Turn on Allow changes to run it.".into(),
                    ),
                    ..Default::default()
                });
            }
            let mut args = vec!["redis-cli", "--no-raw"];
            args.extend(words.iter().map(String::as_str));
            self.database_feed(name, &args, "").await?
        } else {
            if !crate::databases::valid_inside(inside) {
                return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
            }
            let script = database.query_script(inside, write);
            self.database_feed(name, &["sh", "-c", &script], query)
                .await?
        };
        Ok(database.parse_answer(&text, !ok))
    }

    pub async fn database_tables(
        &self,
        name: &str,
        inside: &str,
    ) -> Result<Vec<crate::databases::Table>> {
        self.service_dir(name)?;
        let database = self
            .database(name)
            .await
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_a_database"))?;
        let script = database.tables_script(inside);
        let (ok, text) = if database.engine == crate::databases::Engine::Redis {
            let pattern = if inside.is_empty() { "*" } else { inside };
            self.database_feed(name, &["sh", "-c", &script, "sh", pattern], "")
                .await?
        } else {
            if !crate::databases::valid_inside(inside) {
                return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
            }
            self.database_feed(name, &["sh", "-c", &script], "").await?
        };
        if !ok {
            return Err(crate::failed::compose(text.trim().to_owned()));
        }
        Ok(database.parse_tables(&text))
    }

    async fn importing(&self, name: &str, inside: &str) -> Result<()> {
        self.service_dir(name)?;
        let database = self
            .database(name)
            .await
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_a_database"))?;
        if database.engine != crate::databases::Engine::Postgres {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "postgres_only"));
        }
        if !inside.is_empty() && !crate::databases::valid_inside(inside) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
        }
        if !self.writing(name, &database).await {
            return Err(AppError::Api(StatusCode::CONFLICT, "not_the_writer"));
        }
        Ok(())
    }

    async fn run_import(
        &self,
        name: &str,
        script: &str,
        input: &str,
        wait: Duration,
    ) -> Result<String> {
        let (ok, text) = self
            .database_feed_within(name, &["sh", "-c", script], input, wait)
            .await?;
        match crate::databases::import::failure(&text) {
            Some((code, detail)) => Err(crate::databases::import::error(&code, detail)),
            None if !ok => Err(crate::failed::compose(text.trim().to_owned())),
            None => Ok(text),
        }
    }

    pub async fn database_import(
        &self,
        name: &str,
        inside: &str,
        from: &str,
        full_identity: bool,
    ) -> Result<()> {
        self.importing(name, inside).await?;
        let from = from.trim();
        if !(from.starts_with("postgres://") || from.starts_with("postgresql://"))
            || from.contains(['\n', '\r'])
        {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_source"));
        }
        let script = crate::databases::import::start_script(inside, full_identity);
        self.run_import(name, &script, &format!("{from}\n"), Duration::from_secs(30 * 60))
            .await
            .map(drop)
    }

    pub async fn database_imports(&self, name: &str) -> Result<Vec<crate::databases::import::Import>> {
        self.importing(name, "").await?;
        let script = crate::databases::import::status_script();
        let text = self
            .run_import(name, &script, "", Duration::from_secs(60))
            .await?;
        Ok(crate::databases::import::parse_status(&text))
    }

    pub async fn database_cutover(&self, name: &str, inside: &str) -> Result<()> {
        self.importing(name, inside).await?;
        let script = crate::databases::import::cutover_script(inside);
        self.run_import(name, &script, "", Duration::from_secs(10 * 60))
            .await
            .map(drop)
    }

    pub async fn database_import_abort(&self, name: &str, inside: &str) -> Result<()> {
        self.importing(name, inside).await?;
        let script = crate::databases::import::abort_script(inside);
        self.run_import(name, &script, "", Duration::from_secs(2 * 60))
            .await
            .map(drop)
    }

    async fn writing(&self, name: &str, database: &crate::databases::Database) -> bool {
        match self.ask_stats(name, database).await {
            Ok(stats) => !stats.standby || stats.fenced,
            Err(_) => !self.saved_lately(name).await,
        }
    }

    async fn follow_now(
        &self,
        name: &str,
        database: &crate::databases::Database,
        host: &str,
        server_id: u64,
    ) -> Result<()> {
        match database.follow_script(host, server_id) {
            crate::databases::Seed::Running(script) => {
                self.database_exec(name, &script).await?;
            }
            crate::databases::Seed::Restarting { first, then } => {
                let part = crate::databases::SERVICE;
                let copied = self
                    .compose_copy(name, &["exec", "-T", part, "sh", "-c", &first])
                    .await;
                if let Err(AppError::Failed { detail, .. }) = &copied
                    && detail.contains("copying refused")
                {
                    copied?;
                }
                if !self.wait_for_database(name, database).await {
                    return Err(crate::failed::compose(
                        "the database didn't come back after copying".into(),
                    ));
                }
                self.database_exec(name, &then).await?;
            }
            crate::databases::Seed::Stopped(script) => {
                self.compose(name, &["stop", crate::databases::SERVICE])
                    .await?;
                let seeded = self
                    .compose_copy(
                        name,
                        &[
                            "run",
                            "--rm",
                            "--no-deps",
                            "-T",
                            "--entrypoint",
                            "sh",
                            crate::databases::SERVICE,
                            "-c",
                            &script,
                        ],
                    )
                    .await;
                self.compose(name, &["up", "--detach"]).await?;
                seeded?;
            }
        }
        Ok(())
    }

    async fn host_network(&self, name: &str) -> Result<bool> {
        let config = self.config(name).await?;
        Ok(config["services"]
            .as_object()
            .into_iter()
            .flatten()
            .any(|(_, part)| part["network_mode"] == "host"))
    }

    async fn access(&self, name: &str) -> Result<ServiceAccess> {
        let saved = self.store.service_access().await?;
        Ok(saved
            .into_iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| ServiceAccess {
                name: name.to_owned(),
                port: None,
                public: false,
                local: false,
                embed: false,
                screen: None,
            }))
    }

    async fn closed(&self, name: &str) -> Result<bool> {
        let access = self.access(name).await?;
        Ok(access.screen.is_some() || (self.store.mode().await? != Mode::Local && !access.local))
    }

    async fn apply(&self, name: &str, dir: &Path, running: bool) -> Result<()> {
        self.match_mode(name, dir).await?;
        if running {
            self.compose(name, &["up", "--detach"]).await?;
        }
        Ok(())
    }

    fn reserve(&self, port: u16, name: &str) -> bool {
        let mut reserved = self.reserved.lock().unwrap();
        reserved.retain(|_, (_, at)| at.elapsed() < PORT_HELD_FOR);
        if reserved.get(&port).is_some_and(|(holder, _)| holder != name) {
            return false;
        }
        reserved.insert(port, (name.to_owned(), Instant::now()));
        true
    }

    async fn free_port(&self, name: &str) -> Result<u16> {
        let mut used: HashSet<u16> = published(&self.docker.containers().await?)
            .into_iter()
            .collect();
        used.extend(self.store.installs().await?.iter().map(|i| i.port));
        PORTS
            .into_iter()
            .flatten()
            .find(|port| {
                !used.contains(port)
                    && TcpListener::bind((Ipv4Addr::UNSPECIFIED, *port)).is_ok()
                    && self.reserve(*port, name)
            })
            .ok_or(AppError::Api(StatusCode::CONFLICT, "no_free_port"))
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn begin(&self, name: &str, action: &'static str) -> Result<Running> {
        self.service_dir(name)?;
        self.jobs.start(name, action)
    }

    pub async fn install(
        &self,
        job: Running,
        name: &str,
        compose: &str,
        opens: Opens,
        from: Option<FromStore>,
    ) -> Result<()> {
        let result = self.install_now(&job, name, compose, opens, from).await;
        job.finish(&result);
        result
    }

    async fn install_now(
        &self,
        job: &Running,
        name: &str,
        compose: &str,
        Opens {
            local,
            embed,
            screen,
        }: Opens,
        from: Option<FromStore>,
    ) -> Result<()> {
        let dir = self.service_dir(name)?;
        let _guard = self.lock(name).await;
        fs::create_dir_all(&self.dir).await?;
        let leftover = match fs::create_dir(&dir).await {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                for file in [COMPOSE_FILE, PREVIOUS_FILE] {
                    if fs::try_exists(dir.join(file)).await? {
                        return Err(AppError::Api(StatusCode::CONFLICT, "service_exists"));
                    }
                }
                tracing::warn!(service = name, "installing into a folder that lost its compose file");
                true
            }
            result => {
                result?;
                false
            }
        };
        let saved = self.access(name).await?;
        let access = ServiceAccess {
            local: local && screen.is_none(),
            embed: embed && screen != Some(Screen::Windows),
            screen,
            port: from.as_ref().and_then(|f| f.web_port).or(saved.port),
            ..saved
        };
        self.store.set_service_access(&access).await?;
        let from_store = from.is_some();
        let filled = match from {
            None => Ok(compose.to_owned()),
            Some(from) => self.record(name, compose, from).await,
        };
        let installed = match filled {
            Ok(compose) => self.create(job, name, &dir, &compose, from_store).await,
            Err(error) => Err(error),
        };
        if installed.is_err() {
            let compose = dir.join(COMPOSE_FILE);
            if !leftover {
                fs::remove_dir_all(&dir).await?;
            } else if fs::try_exists(&compose).await? {
                fs::remove_file(&compose).await?;
            }
            self.store.forget_service(name).await?;
        }
        installed
    }

    async fn create(
        &self,
        job: &Running,
        name: &str,
        dir: &Path,
        compose: &str,
        from_store: bool,
    ) -> Result<()> {
        write_private(&dir.join(COMPOSE_FILE), compose).await?;
        self.compose(name, &["config", "--quiet"]).await?;
        if from_store {
            self.contained(name).await?;
        }
        self.match_mode(name, dir).await?;
        let started = async {
            self.download(job, name).await?;
            job.step("starting");
            self.compose(name, &["up", "--detach", "--remove-orphans"])
                .await?;
            self.settle(job, name).await
        }
        .await;
        if started.is_err()
            && let Err(error) = self.compose(name, &["down", "--remove-orphans"]).await
        {
            tracing::warn!(name, %error, "cleaning up a failed install");
        }
        started
    }

    async fn download(&self, job: &Running, name: &str) -> Result<()> {
        if crate::space::for_docker(&self.dir).is_some_and(|space| space.free < MIN_FREE) {
            return Err(AppError::Api(StatusCode::INSUFFICIENT_STORAGE, "low_disk"));
        }
        job.step("downloading");
        let pull = Mutex::new(Pull::default());
        let unpacking = Mutex::new(false);
        let report = |pull: &Pull| {
            let mut unpacking = unpacking.lock().unwrap();
            if *unpacking {
                return;
            }
            if pull.downloaded() {
                *unpacking = true;
                job.step("unpacking");
            } else if let Some(progress) = pull.progress() {
                job.progress(progress);
            }
        };
        let pulling = self.compose_lines(
            name,
            &["--progress", "json", "pull", "--ignore-buildable"],
            |line| {
                let mut pull = pull.lock().unwrap();
                pull.line(line);
                report(&pull);
            },
        );
        let sizes = async {
            let sizes = self.layer_sizes(name).await;
            let mut pull = pull.lock().unwrap();
            pull.sizes(sizes);
            report(&pull);
        };
        tokio::pin!(pulling);
        let success = tokio::select! {
            success = &mut pulling => success,
            () = sizes => pulling.await,
        }?;
        if !success {
            return Err(crate::failed::compose(pull.lock().unwrap().problem()));
        }
        let config = self.config(name).await?;
        let builds = config["services"]
            .as_object()
            .into_iter()
            .flatten()
            .any(|(_, part)| part.get("build").is_some());
        if builds {
            job.step("building");
            self.compose(name, &["build", "--pull"]).await?;
        }
        Ok(())
    }

    /// The processors an image was made for, or nothing when its registry doesn't say.
    pub(crate) async fn processors(
        &self,
        image: &str,
        login: Option<(String, String)>,
    ) -> Option<BTreeSet<String>> {
        let lookup = Lookup {
            program: self.program.clone(),
            socket: self.docker.socket.clone(),
        };
        let Some((server, auth)) = login else {
            return lookup.processors(image, None).await;
        };
        let config = std::env::temp_dir().join(format!("innos-docker-{}", uuid::Uuid::new_v4().simple()));
        let auths = json!({ "auths": { server: { "auth": auth } } }).to_string();
        let found = match write_login(&config, &auths).await {
            Ok(()) => lookup.processors(image, Some(&config)).await,
            Err(error) => {
                tracing::debug!(%error, "signing in to a registry");
                None
            }
        };
        let _ = fs::remove_dir_all(&config).await;
        found
    }

    async fn layer_sizes(&self, name: &str) -> HashMap<String, u64> {
        let Ok(arch) = self.docker.arch().await else {
            return HashMap::new();
        };
        let Ok(images) = self.compose_output(name, &["config", "--images"]).await else {
            return HashMap::new();
        };
        let images = String::from_utf8_lossy(&images);
        let mut lookups = tokio::task::JoinSet::new();
        for image in images.lines().map(str::trim).filter(|i| !i.is_empty()) {
            let lookup = Lookup {
                program: self.program.clone(),
                socket: self.docker.socket.clone(),
            };
            let (image, arch) = (image.to_owned(), arch.clone());
            lookups.spawn(async move { lookup.sizes(&image, &arch).await });
        }
        let mut sizes = HashMap::new();
        while let Some(found) = lookups.join_next().await {
            sizes.extend(found.unwrap_or_default());
        }
        sizes
    }

    /// Stops waiting for a version that isn't healthy yet, because a newer one replaces it.
    pub fn give_up(&self, name: &str) {
        self.given_up.lock().unwrap().insert(name.to_owned());
    }

    async fn settle(&self, job: &Running, name: &str) -> Result<()> {
        self.settle_without(job, name, &[]).await
    }

    async fn settle_without(&self, job: &Running, name: &str, old: &[String]) -> Result<()> {
        job.step("checking");
        let project = format!("{PREFIX}{name}");
        let started = Instant::now();
        let mut steady: Option<Instant> = None;
        self.given_up.lock().unwrap().remove(name);
        loop {
            let containers: Vec<_> = self
                .docker
                .containers()
                .await?
                .into_iter()
                .filter(|c| c.labels.get(PROJECT_LABEL) == Some(&project))
                .filter(|c| !old.contains(&c.id))
                .collect();
            self.note_well(&containers);
            if health(&containers) {
                let since = *steady.get_or_insert_with(Instant::now);
                let steady_for = match checked(&containers) {
                    true => self.steady_for.min(SETTLE_POLL),
                    false => self.steady_for,
                };
                if since.elapsed() >= steady_for {
                    return Ok(());
                }
            } else {
                steady = None;
                if self.given_up.lock().unwrap().remove(name) {
                    return Err(crate::failed::compose(format!(
                        "{name} wasn't running well yet when a newer version came."
                    )));
                }
            }
            if started.elapsed() >= self.settle_within {
                let logs = self
                    .compose_output(name, &["logs", "--no-color", "--tail", "30"])
                    .await
                    .map(|out| String::from_utf8_lossy(&out).trim().to_owned())
                    .unwrap_or_default();
                return Err(crate::failed::compose(format!(
                    "{name} didn't stay running.\n\n{logs}"
                )));
            }
            tokio::time::sleep(SETTLE_POLL.min(self.settle_within)).await;
        }
    }

    async fn record(&self, name: &str, template: &str, from: FromStore) -> Result<String> {
        let mut values = Values {
            version: from.version.clone(),
            port: self.free_port(name).await?,
            timezone: from.timezone,
            secrets: BTreeMap::new(),
            settings: from.settings,
            domain: from.domain,
        };
        let compose = template::fill(template, &mut values)?;
        self.save(name, from.version, &values).await?;
        Ok(compose)
    }

    async fn save(&self, name: &str, version: String, values: &Values) -> Result<()> {
        let install = Install {
            name: name.to_owned(),
            version,
            port: values.port,
            secrets: serde_json::to_string(&values.secrets).map_err(AppError::internal)?,
            settings: serde_json::to_string(&values.settings).map_err(AppError::internal)?,
        };
        self.store.save_install(&install).await
    }

    pub async fn stats(&self, name: &str) -> Result<Vec<serde_json::Value>> {
        self.service_dir(name)?;
        let containers = self.known_containers_of(name).await?;
        let measured = futures_util::future::join_all(containers.iter().map(|container| async {
            let running = container.state == "running";
            let stats = if running {
                self.docker.stats(&container.id).await.ok()
            } else {
                None
            };
            let inspected = self.docker.inspect(&container.id).await.ok();
            let part = container
                .labels
                .get("com.docker.compose.service")
                .cloned()
                .unwrap_or_else(|| container.names.first().cloned().unwrap_or_default());
            serde_json::json!({
                "container": part,
                "beside": container.beside,
                "state": container.state,
                "status": container.status,
                "cpu_percent": stats.as_ref().and_then(cpu_percent),
                "memory_bytes": stats.as_ref().and_then(memory_used),
                "memory_limit": stats.as_ref().and_then(|s| s["memory_stats"]["limit"].as_u64()),
                "restarts": inspected.as_ref().and_then(|i| i["RestartCount"].as_u64()),
            })
        }))
        .await;
        Ok(measured)
    }

    pub async fn gauge(
        &self,
        name: &str,
        gauge: &crate::deploy::gauge::Gauge,
    ) -> Result<Vec<Option<f64>>> {
        let mut copies = self.known_containers_of(name).await?;
        copies.retain(|c| c.state == "running" && c.beside.is_none());
        let asked = copies.iter().map(|copy| async {
            let address = std::net::SocketAddr::new(crate::probe::address(copy)?, gauge.port);
            crate::deploy::gauge::ask(address, gauge).await
        });
        Ok(futures_util::future::join_all(asked).await)
    }

    pub async fn exists(&self, name: &str) -> bool {
        match self.service_dir(name) {
            Ok(dir) => fs::try_exists(dir.join(COMPOSE_FILE))
                .await
                .unwrap_or(false),
            Err(_) => false,
        }
    }

    pub async fn is_deployed(&self, name: &str) -> Result<bool> {
        Ok(self.store.deployed().await?.iter().any(|d| d.name == name))
    }

    pub async fn mark_deployed(&self, deployed: &crate::store::DeployedService) -> Result<()> {
        self.service_dir(&deployed.name)?;
        self.store.set_deployed(deployed).await
    }

    pub async fn redeploy(&self, job: Running, name: &str, compose: &str, surge: bool) -> Result<()> {
        let result = self.redeploy_now(&job, name, compose, surge).await;
        job.finish(&result);
        result
    }

    async fn serving(&self, name: &str, compose: &str) -> Result<Option<(New, Vec<together::Copied>)>> {
        let config: Value = serde_json::from_str(compose).unwrap_or_default();
        let groups = together::groups(name, &config);
        let only = config["services"].as_object().filter(|p| p.len() == 1).and_then(|p| p.keys().next());
        let new = match only {
            _ if !groups.is_empty() => New::Groups(groups),
            Some(part) => New::Scaled(part.clone(), scale_of(compose).map_or(1, |(_, copies)| copies)),
            None => return Ok(None),
        };
        if together::keeps_data(name, &config) {
            return Ok(None);
        }
        let part = match &new {
            New::Scaled(part, _) => part.as_str(),
            New::Groups(_) => name,
        };
        let old = self.containers_of(name).await?;
        let copied = together::copied(name, part, &old).filter(|_| old.iter().any(|c| c.state == "running"));
        Ok(copied.map(|old| (new, old)))
    }

    async fn leave(&self, name: &str, ids: Vec<String>) -> crate::docker::Leaving<'_> {
        let leaving = self.docker.leave(ids);
        self.seen.lock().unwrap().remove(name);
        tokio::time::sleep(LEAVES_FOR).await;
        leaving
    }

    async fn retire(&self, name: &str, copies: Vec<together::Copied>) -> Result<()> {
        let ids: Vec<String> = copies.into_iter().flat_map(|copy| copy.ids).collect();
        let _leaving = self.leave(name, ids.clone()).await;
        self.keeping_logs(name, async {
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            self.docker(&[&["stop"], &ids[..]].concat()).await?;
            self.docker(&[&["rm"], &ids[..]].concat()).await.map(drop)
        })
        .await
    }

    async fn scale_groups(&self, name: &str, groups: &[Vec<String>], old: Vec<together::Copied>) -> Result<()> {
        let (stay, go): (Vec<_>, Vec<_>) =
            old.into_iter().partition(|copy| groups.iter().any(|group| group[0] == copy.part));
        if !go.is_empty() {
            self.retire(name, go).await?;
        }
        let new = groups.iter().filter(|group| !stay.iter().any(|copy| copy.part == group[0]));
        let parts: Vec<&str> = new.flatten().map(String::as_str).collect();
        if parts.is_empty() {
            return Ok(());
        }
        self.compose(name, &[&["up", "--detach", "--no-recreate"], &parts[..]].concat()).await
    }

    async fn containers_of(&self, name: &str) -> Result<Vec<Container>> {
        Ok(only_of(name, self.docker.containers().await?))
    }

    async fn known_containers_of(&self, name: &str) -> Result<Vec<Container>> {
        Ok(only_of(name, self.docker.known_containers().await?))
    }

    async fn surge(
        &self,
        job: &Running,
        name: &str,
        new: &New,
        mut old: Vec<together::Copied>,
    ) -> Result<()> {
        let copies = match new {
            New::Scaled(_, copies) => *copies,
            New::Groups(groups) => groups.len(),
        };
        let mut fresh = 0;
        while fresh < copies {
            let more = match old.is_empty() {
                true => copies - fresh,
                false => copies.div_ceil(4).min(copies - fresh),
            };
            let before: Vec<String> =
                self.containers_of(name).await?.into_iter().map(|c| c.id).collect();
            let up = ["up", "--detach", "--no-recreate"];
            let started = match new {
                New::Scaled(part, _) => {
                    let staying = old.iter().filter(|copy| copy.part == *part).count();
                    let scale = format!("{part}={}", staying + fresh + more);
                    self.compose(name, &[&up[..], &["--scale", &scale, part]].concat()).await
                }
                New::Groups(groups) => {
                    let parts = groups[fresh..fresh + more].iter().flatten().map(String::as_str);
                    self.compose(name, &up.into_iter().chain(parts).collect::<Vec<_>>()).await
                }
            };
            let staying: Vec<String> = old.iter().flat_map(|copy| copy.ids.clone()).collect();
            let settled = match started {
                Ok(()) => self.settle_without(job, name, &staying).await,
                Err(error) => Err(error),
            };
            if let Err(error) = settled {
                self.keeping_logs(name, async {
                    for extra in self.containers_of(name).await? {
                        if !before.contains(&extra.id) {
                            let _ = self.docker(&["rm", "--force", &extra.id]).await;
                        }
                    }
                    Ok(())
                })
                .await?;
                return Err(error);
            }
            fresh += more;
            let done = match fresh < copies {
                true => old.split_off(old.len().saturating_sub(more)),
                false => std::mem::take(&mut old),
            };
            if done.is_empty() {
                continue;
            }
            job.step("stopping the old copy");
            self.retire(name, done).await?;
        }
        Ok(())
    }

    async fn redeploy_now(&self, job: &Running, name: &str, compose: &str, surge: bool) -> Result<()> {
        let _guard = self.lock(name).await;
        let dir = self.installed(name).await?;
        let path = dir.join(COMPOSE_FILE);
        let previous = fs::read_to_string(&path).await?;
        if let Some(refused) = crate::databases::Database::change_refused(&previous, compose) {
            return Err(crate::failed::database_change(refused));
        }
        if crate::databases::Database::drops_postgis(&previous, compose) {
            let using = self
                .database_exec(name, &crate::databases::Database::uses_postgis_script())
                .await?;
            let using = String::from_utf8_lossy(&using);
            if let Some(database) = using.lines().find(|line| !line.trim().is_empty()) {
                return Err(crate::failed::database_change(format!(
                    "{} still uses PostGIS. Drop the extension there first, or keep postgis = true.",
                    database.trim()
                )));
            }
        }
        let admin =crate::databases::Admin::of(&previous)
            .zip(crate::databases::Admin::of(compose))
            .filter(|(from, to)| from != to);
        if let Some((from, to)) = &admin
            && from.engine == crate::databases::Engine::Mysql
        {
            self.change_admin(name, from, to).await?;
        }
        let raised = match crate::databases::Database::raise(&previous, compose) {
            Some(raise) => self.upgrade_postgres(job, name, &previous, &raise).await?,
            None => false,
        };
        let fitted = together::fit(name, &previous, compose);
        let scales = fitted.as_ref().map_or_else(|| only_scales(&previous, compose), |fitted| fitted.scales);
        let compose = fitted.as_ref().map_or(compose, |fitted| &fitted.compose);
        write_private(&path, compose).await?;
        let applied = async {
            self.check_compose(name, &dir).await?;
            self.match_mode(name, &dir).await?;
            if scales && let Some((new, mut old)) = self.serving(name, compose).await? {
                job.step("starting");
                match new {
                    New::Groups(groups) => self.scale_groups(name, &groups, old).await?,
                    New::Scaled(_, copies) => {
                        if old.len() > copies {
                            self.retire(name, old.split_off(copies)).await?;
                        }
                        self.compose(name, &["up", "--detach", "--no-recreate"]).await?
                    }
                }
                return self.settle(job, name).await;
            }
            self.download(job, name).await?;
            job.step("starting");
            let old = match surge {
                true => self.serving(name, compose).await?,
                false => None,
            };
            if let Some((new, old)) = old {
                return self.surge(job, name, &new, old).await;
            }
            self.compose(name, &["up", "--detach", "--build", "--remove-orphans"])
                .await?;
            self.settle(job, name).await?;
            match &admin {
                Some((from, to)) if from.engine == crate::databases::Engine::Postgres => {
                    self.change_admin(name, from, to).await
                }
                Some((_, to)) => {
                    self.forget_old_admin(name, to).await;
                    Ok(())
                }
                None => Ok(()),
            }
        }
        .await;
        // An upgraded database may have taken writes by now, so the old version's files are out of date.
        if applied.is_err() && !raised {
            write_private(&path, &previous).await?;
            if let Err(error) = self.restore(name, &dir, true).await {
                tracing::warn!(%error, service = name, "putting the previous version back");
            }
        }
        let kept = if applied.is_ok() || raised { compose } else { &previous };
        let kept: Value = serde_json::from_str(kept).unwrap_or_default();
        self.forget_scratch(name, &kept).await;
        applied
    }

    async fn upgrade_postgres(
        &self,
        job: &Running,
        name: &str,
        previous: &str,
        raise: &crate::databases::Raise,
    ) -> Result<bool> {
        let part = crate::databases::SERVICE;
        let found = match self.database_stats(name).await {
            Ok(found) => found,
            Err(_) => {
                self.compose(name, &["up", "--detach"]).await?;
                self.settle(job, name).await?;
                self.database_stats(name).await?
            }
        };
        let (_, stats) = found.ok_or_else(|| crate::failed::compose("the database didn't answer".into()))?;
        job.step("downloading");
        let (upgrader, script) = match stats.standby {
            true => (raise.image, raise.standby_script()),
            false => (raise.upgrader, raise.script()),
        };
        for image in BTreeSet::from([upgrader, raise.image]) {
            self.docker_copy(&["pull", "--quiet", image]).await?;
        }
        if !stats.standby {
            self.back_up_locked(job, name, previous, backups::Kind::BeforeUpdate, false).await?;
        }
        let mount = format!("{}:/var/lib/postgresql", self.data_volume(name).await?);
        job.step("upgrading");
        tracing::info!(service = name, from = raise.from, to = raise.to, standby = stats.standby, "upgrading a database");
        self.compose(name, &["stop", part]).await?;
        let upgraded = self
            .docker_copy(&[
                "run", "--rm", "--network", "none", "--shm-size", "256m", "--volume", &mount,
                "--entrypoint", "sh", upgrader, "-c", &script,
            ])
            .await;
        if let Err(error) = upgraded {
            tracing::warn!(%error, service = name, "the upgrade failed, so the old version starts again");
            self.compose(name, &["up", "--detach"]).await?;
            return Err(error);
        }
        if !stats.standby {
            self.set_generation(name, Some(backups::now_ms())).await?;
        }
        Ok(true)
    }

    async fn docker_copy(&self, args: &[&str]) -> Result<()> {
        let mut command = Command::new(&self.program);
        command.args(args);
        let done = output_within(self.run(command), COPY_TIMEOUT).await.map(drop);
        self.docker.note_change();
        done
    }

    pub async fn update(
        &self,
        job: Running,
        name: &str,
        template: &str,
        to: FromStore,
    ) -> Result<()> {
        let result = self.update_now(&job, name, template, to).await;
        job.finish(&result);
        result
    }

    async fn update_now(
        &self,
        job: &Running,
        name: &str,
        template: &str,
        to: FromStore,
    ) -> Result<()> {
        let _guard = self.lock(name).await;
        let dir = self.installed(name).await?;
        let saved = self
            .store
            .installs()
            .await?
            .into_iter()
            .find(|i| i.name == name);
        let saved = saved.ok_or(AppError::Api(StatusCode::CONFLICT, "not_from_store"))?;
        let mut settings: BTreeMap<String, String> =
            serde_json::from_str(&saved.settings).unwrap_or_default();
        settings.extend(to.settings);
        let changing_version = !to.version.is_empty() && to.version != saved.version;
        let version = if to.version.is_empty() {
            saved.version
        } else {
            to.version
        };
        let mut values = Values {
            version: version.clone(),
            port: saved.port,
            timezone: to.timezone,
            secrets: serde_json::from_str(&saved.secrets).unwrap_or_default(),
            settings,
            domain: to.domain,
        };
        let compose = template::fill(template, &mut values)?;
        let running = self
            .list()
            .await?
            .iter()
            .any(|a| a.name == name && a.is_up());
        let (current, previous) = (dir.join(COMPOSE_FILE), dir.join(PREVIOUS_FILE));
        if fs::try_exists(&previous).await? {
            fs::remove_file(&previous).await?;
        }
        fs::rename(&current, &previous).await?;
        let switched = async {
            write_private(&current, &compose).await?;
            self.check_compose(name, &dir).await?;
            self.contained(name).await?;
            self.match_mode(name, &dir).await?;
            self.download(job, name).await?;
            if changing_version {
                let before = fs::read_to_string(&previous).await?;
                self.back_up_locked(job, name, &before, BackupKind::BeforeUpdate, true)
                    .await?;
            }
            if running {
                job.step("starting");
                self.compose(name, &["up", "--detach", "--remove-orphans"])
                    .await?;
                self.settle(job, name).await?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = switched {
            job.step("restoring");
            fs::rename(&previous, &current).await?;
            if let Err(error) = self.restore(name, &dir, running).await {
                tracing::warn!(%error, service = name, "going back to the previous version");
            }
            return Err(error);
        }
        fs::remove_file(&previous).await?;
        self.save(name, version, &values).await
    }

    async fn restore(&self, name: &str, dir: &Path, running: bool) -> Result<()> {
        self.match_mode(name, dir).await?;
        if running {
            self.compose(name, &["up", "--detach", "--remove-orphans"])
                .await?;
        }
        Ok(())
    }

    pub async fn recover(&self) -> Result<()> {
        let Ok(mut entries) = fs::read_dir(&self.dir).await else {
            return Ok(());
        };
        let project_names: HashSet<String> = self
            .docker
            .containers()
            .await?
            .into_iter()
            .filter_map(|c| c.labels.get(PROJECT_LABEL).cloned())
            .collect();
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            let previous = entry.path().join(PREVIOUS_FILE);
            if !valid_name(&name) || !fs::try_exists(&previous).await? {
                continue;
            }
            let _guard = self.lock(&name).await;
            tracing::warn!(service = name, "an update didn't finish, going back");
            fs::rename(&previous, entry.path().join(COMPOSE_FILE)).await?;
            let running = project_names.contains(&format!("{PREFIX}{name}"));
            if let Err(error) = self.restore(&name, &entry.path(), running).await {
                tracing::warn!(%error, service = name, "going back to the previous version");
            }
        }
        Ok(())
    }

    async fn installed(&self, name: &str) -> Result<PathBuf> {
        let dir = self.service_dir(name)?;
        if !fs::try_exists(dir.join(COMPOSE_FILE)).await? {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "service_not_found"));
        }
        Ok(dir)
    }

    pub async fn remove(&self, job: Running, name: &str, delete_volumes: bool) -> Result<()> {
        let result = async {
            let _guard = self.lock(name).await;
            let dir = self.installed(name).await?;
            job.step("removing");
            forget_overlays(&dir).await?;
            let mut args = vec!["down", "--remove-orphans"];
            if delete_volumes {
                args.push("--volumes");
            }
            let volumes = match delete_volumes {
                true => self.volumes_to_delete(name).await,
                false => Vec::new(),
            };
            let _leaving = match self.is_deployed(name).await? {
                true => {
                    let mut serving = self.containers_of(name).await.unwrap_or_default();
                    serving.retain(|c| c.state == "running" && !c.labels.contains_key(crate::databases::LABEL));
                    match serving.is_empty() {
                        true => None,
                        false => Some(self.leave(name, serving.into_iter().map(|c| c.id).collect()).await),
                    }
                }
                false => None,
            };
            self.compose(name, &args).await?;
            for volume in volumes {
                if let Err(error) = self.docker(&["volume", "rm", "--force", &volume]).await {
                    tracing::warn!(%error, service = name, volume, "deleting a volume");
                }
            }
            self.forget_scratch(name, &Value::Null).await;
            self.forget_network(name).await;
            fs::remove_dir_all(&dir).await?;
            if delete_volumes {
                self.forget_backups(name).await?;
            }
            self.store.forget_service(name).await
        }
        .await;
        job.finish(&result);
        result
    }

    pub async fn action(&self, job: Running, name: &str, action: &str) -> Result<()> {
        let result = async {
            let args: &[&str] = match action {
                "start" => &["up", "--detach"],
                "stop" => &["stop"],
                "restart" => &["restart"],
                _ => return Err(AppError::Api(StatusCode::BAD_REQUEST, "unknown_action")),
            };
            let _guard = self.lock(name).await;
            let dir = self.installed(name).await?;
            if action == "start" {
                self.match_mode(name, &dir).await?;
                self.unpause(name).await?;
            }
            job.step(if action == "stop" {
                "stopping"
            } else {
                "starting"
            });
            let config = self.config(name).await?;
            if action == "restart" && together::any_first(&config) {
                let parts = together::lasting_parts(&config);
                let parts = parts.iter().map(String::as_str);
                return self.compose(name, &["restart"].into_iter().chain(parts).collect::<Vec<_>>()).await;
            }
            self.compose(name, args).await
        }
        .await;
        job.finish(&result);
        result
    }

    /// Docker can't start a paused container. A paused database is fenced, so it stays paused.
    async fn unpause(&self, name: &str) -> Result<()> {
        let paused = self
            .containers_of(name)
            .await?
            .iter()
            .any(|c| c.state == "paused");
        if paused && self.database(name).await.is_none() {
            self.compose(name, &["unpause"]).await?;
        }
        Ok(())
    }

    /// Starts a service whose containers couldn't start with the server.
    pub async fn start_stopped(&self, name: &str) -> Result<()> {
        let found = self.containers_of(name).await?;
        if found.is_empty() || self.is_held(name) || found.iter().any(|c| c.state == "running") {
            return Ok(());
        }
        let job = self.begin(name, "start")?;
        self.action(job, name, "start").await
    }

    /// Sends a signal to every running copy, but not to the containers beside them.
    pub async fn signal(&self, name: &str, signal: &str) -> Result<()> {
        for copy in self.containers_of(name).await? {
            if copy.state == "running" && !copy.labels.contains_key(together::WITH) {
                self.docker(&["kill", "--signal", signal, &copy.id]).await?;
            }
        }
        Ok(())
    }

    async fn contained(&self, name: &str) -> Result<()> {
        let config = self
            .compose_output(name, &["config", "--format", "json", "--no-env-resolution"])
            .await?;
        let config: Value = serde_json::from_slice(&config).map_err(AppError::internal)?;
        let dir = self.service_dir(name)?;
        let real = fs::canonicalize(&dir).await.unwrap_or_else(|_| dir.clone());
        let dirs = [dir.to_string_lossy(), real.to_string_lossy()];
        let dirs: Vec<&str> = dirs.iter().map(|d| d.trim_end_matches('/')).collect();
        contain::check(&config, &format!("{PREFIX}{name}"), &dirs).map_err(|reason| {
            tracing::warn!(service = name, reason, "refused a store service");
            crate::failed::compose(format!("This service isn't allowed to {reason}"))
        })
    }

    /// The other files can name parts that a new compose file doesn't have any more.
    async fn check_compose(&self, name: &str, dir: &Path) -> Result<()> {
        forget_overlays(dir).await?;
        self.compose(name, &["config", "--quiet"]).await
    }

    async fn match_mode(&self, name: &str, dir: &Path) -> Result<()> {
        self.give_gpus(dir).await?;
        let path = dir.join(CLOSED_FILE);
        let mesh = dir.join(MESH_FILE);
        forget_overlays(dir).await?;
        let meshed = self.store.deployed().await?.iter().any(|d| d.name == name);
        let closed = self.closed(name).await?;
        let config = self
            .compose_output(name, &["config", "--format", "json"])
            .await
            .and_then(|config| serde_json::from_slice::<Value>(&config).map_err(AppError::internal));
        let config = match config {
            Err(_) if !closed && !meshed => return Ok(()),
            config => config?,
        };
        if let Some(subnets) = self.subnet_overlay(&config).await {
            write_private(&dir.join(SUBNETS_FILE), &subnets).await?;
        }
        if closed {
            write_private(&path, &closed_ports(&config)?).await?;
        }
        let cut = network_of(name, true);
        let mut made = false;
        if meshed && !config["networks"][&cut].is_null() {
            self.mesh_network().await?;
            made = self.make_network(&cut).await?;
        } else if meshed && let Some(overlay) = mesh_overlay(&config, &service_network(name)) {
            self.mesh_network().await?;
            made = self.make_network(&service_network(name)).await?;
            write_private(&mesh, &overlay).await?;
        }
        if made && together::any_first(&config) {
            self.wait_for_names().await;
        }
        Ok(())
    }

    /// A container that runs first often needs a database right away, and a new network has no names in it yet.
    async fn wait_for_names(&self) {
        let mut rounds = self.meshed.subscribe();
        let _ = timeout(NAMES_WITHIN, async {
            for _ in 0..2 {
                if rounds.changed().await.is_err() {
                    return;
                }
            }
        })
        .await;
    }

    /// Whether it had to be made. Docker lets nothing out of an internal network, and keeps it that way while innos is stopped.
    pub(crate) async fn make_network(&self, network: &str) -> Result<bool> {
        if self.docker(&["network", "inspect", network]).await.is_ok() {
            return Ok(false);
        }
        let mut args = vec!["network", "create", "--driver", "bridge"];
        if network.starts_with(CUT_NETWORK) {
            args.push("--internal");
        }
        let subnet = self.subnets_for(&[network]).await.remove(network).map(|subnet| subnet.to_string());
        if let Some(subnet) = &subnet {
            let chosen = [&args[..], &["--subnet", subnet, network]].concat();
            match self.docker(&chosen).await {
                Ok(_) => return Ok(true),
                Err(error) => tracing::warn!(%error, network, subnet, "letting Docker choose a network's addresses"),
            }
        }
        args.push(network);
        self.docker(&args).await.map(|_| true)
    }

    pub async fn mesh_network(&self) -> Result<String> {
        if let Some(gateway) = self.mesh_gateway().await? {
            return Ok(gateway);
        }
        let _guard = self.making_mesh.lock().await;
        if let Some(gateway) = self.mesh_gateway().await? {
            return Ok(gateway);
        }
        let made = self.docker(&["network", "create", "--driver", "bridge", MESH_NETWORK]).await;
        match self.mesh_gateway().await? {
            Some(gateway) => Ok(gateway),
            None => Err(made.err().unwrap_or_else(|| AppError::internal("the service network has no gateway"))),
        }
    }

    async fn mesh_gateway(&self) -> Result<Option<String>> {
        let networks = self.docker.known_networks().await?;
        let mesh = networks.iter().find(|network| network.name == MESH_NETWORK);
        Ok(mesh.and_then(|network| network.gateway()).map(str::to_owned))
    }

    pub(crate) async fn command_of(&self, container: &str) -> Result<Vec<String>> {
        let inspected = self.docker.inspect(container).await?;
        let parts = inspected["Config"]["Cmd"].as_array().into_iter().flatten();
        Ok(parts.filter_map(|part| part.as_str().map(str::to_owned)).collect())
    }

    pub async fn networks_of(&self, container: &str) -> Result<BTreeMap<String, Joined>> {
        let inspected = self.docker.inspect(container).await?;
        Ok(inspected["NetworkSettings"]["Networks"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, network)| {
                let aliases = network["Aliases"].as_array().into_iter().flatten();
                let joined = Joined {
                    ip: network["IPAddress"].as_str().and_then(|ip| ip.parse().ok()),
                    aliases: aliases.filter_map(|alias| alias.as_str().map(str::to_owned)).collect(),
                };
                (name.clone(), joined)
            })
            .collect())
    }

    pub async fn service_networks(&self) -> Result<BTreeSet<String>> {
        let names = self.docker.known_networks().await?.into_iter().map(|network| network.name);
        Ok(names.filter(|name| network_owner(name).is_some()).collect())
    }

    async fn forget_network(&self, name: &str) {
        for cut in [false, true] {
            self.drop_network(&network_of(name, cut), false).await;
        }
    }

    pub(crate) async fn drop_network(&self, network: &str, only_unused: bool) {
        let Ok(found) = self
            .docker(&["network", "inspect", "--format", "{{range .Containers}}{{.Name}} {{end}}", network])
            .await
        else {
            return;
        };
        let found = String::from_utf8_lossy(&found).into_owned();
        if only_unused && !found.split_whitespace().all(crate::mesh::is_stub) {
            return;
        }
        for container in found.split_whitespace() {
            let _ = self
                .docker(&["network", "disconnect", "--force", network, container])
                .await;
        }
        let _ = self.docker(&["network", "rm", network]).await;
    }

    pub async fn mesh_ports(&self, name: &str) -> Result<Vec<u16>> {
        self.service_dir(name)?;
        let project = format!("{PREFIX}{name}");
        let mut ports: Vec<u16> = self
            .docker
            .known_containers()
            .await?
            .into_iter()
            .filter(|c| c.labels.get(PROJECT_LABEL) == Some(&project) && c.state == "running")
            .flat_map(|c| c.ports)
            .filter(|p| p.protocol == "tcp")
            .map(|p| p.private)
            .collect();
        ports.sort_unstable();
        ports.dedup();
        Ok(ports)
    }

    async fn copies_here(&self, name: &str) -> Result<Vec<(std::net::IpAddr, bool)>> {
        if let Some((at, copies)) = self.seen.lock().unwrap().get(name)
            && at.elapsed() < SEEN_FOR
        {
            return Ok(copies.clone());
        }
        let copies: Vec<(std::net::IpAddr, bool)> = self
            .known_containers_of(name)
            .await?
            .iter()
            .filter(|c| c.state == "running")
            .filter_map(|c| Some((crate::probe::address(c)?, ready(std::slice::from_ref(c)))))
            .collect();
        let mut seen = self.seen.lock().unwrap();
        seen.retain(|_, (at, _)| at.elapsed() < SEEN_FOR);
        seen.insert(name.to_owned(), (Instant::now(), copies.clone()));
        Ok(copies)
    }

    pub(crate) async fn copy_for(&self, name: &str) -> Result<Option<std::net::IpAddr>> {
        self.service_dir(name)?;
        if self.cuts.borrow().get(name).is_some_and(|cut| cut.off) {
            return Ok(None);
        }
        let mut copies = self.copies_here(name).await?;
        copies.retain(|(_, ready)| *ready);
        let turn = self.turns.fetch_add(1, Ordering::Relaxed);
        Ok(copies.get(turn % copies.len().max(1)).map(|(ip, _)| *ip))
    }

    pub(crate) async fn runs_at(&self, name: &str, ip: std::net::IpAddr) -> bool {
        match self.copies_here(name).await {
            Ok(copies) => copies.iter().any(|(at, _)| *at == ip),
            Err(_) => true,
        }
    }

    pub async fn mesh_address(&self, name: &str, port: u16) -> Result<Option<std::net::SocketAddr>> {
        Ok(self.mesh_copy(name, port, None).await?.map(|(_, address)| address))
    }

    /// A copy that takes connections on a port, by the start of its container's id, or `wanted` if it still does.
    pub(crate) async fn mesh_copy(
        &self,
        name: &str,
        port: u16,
        wanted: Option<&str>,
    ) -> Result<Option<(String, std::net::SocketAddr)>> {
        self.service_dir(name)?;
        if self.cuts.borrow().get(name).is_some_and(|cut| cut.off) {
            return Ok(None);
        }
        let project = format!("{PREFIX}{name}");
        let offering: Vec<Container> = self
            .docker
            .recent_containers()
            .await?
            .into_iter()
            .filter(|c| c.labels.get(PROJECT_LABEL) == Some(&project) && c.state == "running")
            .filter(|c| ready(std::slice::from_ref(c)))
            .filter(|c| wanted.is_none_or(|wanted| c.id.starts_with(wanted)))
            .filter(|c| {
                c.ports
                    .iter()
                    .any(|p| p.private == port && p.protocol == "tcp")
            })
            .collect();
        let turn = self.turns.fetch_add(1, Ordering::Relaxed);
        let start = turn % offering.len().max(1);
        for container in offering[start..].iter().chain(&offering[..start]) {
            let networks = &container.network.networks;
            let address = networks
                .get(MESH_NETWORK)
                .into_iter()
                .chain(networks.values())
                .find_map(|n| n.ip.parse::<std::net::IpAddr>().ok());
            if let Some(ip) = address {
                let id = container.id.chars().take(COPY_ID).collect();
                return Ok(Some((id, std::net::SocketAddr::new(ip, port))));
            }
        }
        Ok(None)
    }

    pub async fn reconcile(&self) -> Result<()> {
        for service in self.list().await? {
            let dir = self.dir.join(&service.name);
            let _guard = self.lock(&service.name).await;
            if !fs::try_exists(dir.join(COMPOSE_FILE)).await? {
                continue;
            }
            let closed = self.closed(&service.name).await?;
            if fs::try_exists(dir.join(CLOSED_FILE)).await? == closed {
                continue;
            }
            if let Err(error) = self.apply(&service.name, &dir, service.is_up()).await {
                if fs::try_exists(dir.join(CLOSED_FILE)).await? == closed {
                    self.undo(&dir, closed).await?;
                }
                tracing::warn!(%error, service = service.name, "changing which ports are open");
            }
        }
        Ok(())
    }

    async fn undo(&self, dir: &Path, closed: bool) -> Result<()> {
        let path = dir.join(CLOSED_FILE);
        if closed {
            fs::remove_file(&path).await?;
        } else {
            write_private(&path, "services: {}\n").await?;
        }
        Ok(())
    }

    pub async fn keep_reconciled(self: Arc<Self>) {
        loop {
            if let Err(error) = self.reconcile().await {
                tracing::debug!(%error, "checking which ports are open");
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    }

    async fn compose(&self, name: &str, args: &[&str]) -> Result<()> {
        if matches!(args.first(), Some(&("up" | "start" | "restart"))) && self.is_held(name) {
            self.start_read_only(name).await?;
        }
        let run = async {
            match self.compose_output(name, args).await {
                Err(error) if error.to_string().contains("didn't complete successfully") => {
                    let logs = self.compose_output(name, &["logs", "--no-color", "--tail", "30"]).await;
                    let logs = logs.map(|out| String::from_utf8_lossy(&out).trim().to_owned()).unwrap_or_default();
                    Err(crate::failed::compose(format!(
                        "A container that runs before {name} failed, so {name} didn't start.\n\n{logs}"
                    )))
                }
                done => done.map(drop),
            }
        };
        match args.first() {
            Some(&("up" | "down")) => self.keeping_logs(name, run).await,
            _ => run.await,
        }
    }

    async fn compose_lines(
        &self,
        name: &str,
        args: &[&str],
        mut each: impl FnMut(&str),
    ) -> Result<bool> {
        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut command = self.compose_command(name, args).await?;
        command.stdout(Stdio::null()).stderr(Stdio::piped());
        let work = async {
            let mut child = command.spawn()?;
            if let Some(stderr) = child.stderr.take() {
                let mut lines = BufReader::new(stderr).lines();
                while let Some(line) = lines.next_line().await? {
                    each(&line);
                }
            }
            Ok::<_, AppError>(child.wait().await?.success())
        };
        let done = timeout(TIMEOUT, work).await;
        self.docker.note_change();
        done.map_err(|_| crate::failed::compose("docker compose timed out".into()))?
    }

    async fn compose_copy(&self, name: &str, args: &[&str]) -> Result<Vec<u8>> {
        let done = output_within(self.compose_command(name, args).await?, COPY_TIMEOUT).await;
        self.docker.note_change();
        done
    }

    async fn compose_output(&self, name: &str, args: &[&str]) -> Result<Vec<u8>> {
        let done = output(self.compose_command(name, args).await?).await;
        if !only_reads(args) {
            self.docker.note_change();
        }
        done
    }

    async fn compose_command(&self, name: &str, args: &[&str]) -> Result<Command> {
        let dir = self.dir.join(name);
        let closed = dir.join(CLOSED_FILE);
        let mut command = Command::new(&self.program);
        command
            .arg("compose")
            .args(["--project-name", &format!("{PREFIX}{name}")])
            .arg("--project-directory")
            .arg(&dir)
            .arg("--file")
            .arg(dir.join(COMPOSE_FILE));
        if fs::try_exists(&closed).await? {
            command.arg("--file").arg(&closed);
        }
        let mesh = dir.join(MESH_FILE);
        if fs::try_exists(&mesh).await? {
            command.arg("--file").arg(&mesh);
        }
        let subnets = dir.join(SUBNETS_FILE);
        if fs::try_exists(&subnets).await? {
            command.arg("--file").arg(&subnets);
        }
        if gpus::matches(&dir).await {
            command.arg("--file").arg(dir.join(gpus::FILE));
        }
        command.args(args);
        let login = registry_login(&dir).await?;
        let mut command = self.run(command);
        if let Some(config) = login {
            command.env("DOCKER_CONFIG", config);
        }
        Ok(command)
    }

    fn run(&self, command: Command) -> Command {
        docker_env(command, &self.docker.socket)
    }
}

fn copies_in(containers: Vec<Container>) -> Vec<(String, Container)> {
    let named = containers.into_iter().filter_map(|c| {
        let name = c.labels.get(PROJECT_LABEL)?.strip_prefix(PREFIX)?.to_owned();
        valid_name(&name).then_some((name, c))
    });
    named.collect()
}

fn only_reads(args: &[&str]) -> bool {
    matches!(args.first(), Some(&("exec" | "config" | "logs" | "ps" | "inspect")))
}

async fn output(command: Command) -> Result<Vec<u8>> {
    output_within(command, TIMEOUT).await
}

async fn output_within(mut command: Command, wait: Duration) -> Result<Vec<u8>> {
    let output = timeout(wait, command.output())
        .await
        .map_err(|_| crate::failed::compose("docker compose timed out".into()))??;
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(crate::failed::compose(
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    ))
}

fn cpu_percent(stats: &serde_json::Value) -> Option<f64> {
    let total = |key: &str| stats[key]["cpu_usage"]["total_usage"].as_f64();
    let system = |key: &str| stats[key]["system_cpu_usage"].as_f64();
    let cpu = total("cpu_stats")? - total("precpu_stats").unwrap_or(0.0);
    let whole = system("cpu_stats")? - system("precpu_stats").unwrap_or(0.0);
    let cores = stats["cpu_stats"]["online_cpus"].as_f64().unwrap_or(1.0);
    (whole > 0.0 && cpu >= 0.0).then(|| cpu / whole * cores * 100.0)
}

fn memory_used(stats: &serde_json::Value) -> Option<u64> {
    let memory = &stats["memory_stats"];
    let usage = memory["usage"].as_u64()?;
    let cache = memory["stats"]["inactive_file"]
        .as_u64()
        .or_else(|| memory["stats"]["total_inactive_file"].as_u64())
        .unwrap_or(0);
    Some(usage.saturating_sub(cache))
}

pub(crate) fn docker_env(mut command: Command, socket: &Path) -> Command {
    command
        .env_clear()
        .env("DOCKER_HOST", format!("unix://{}", socket.display()))
        .kill_on_drop(true);
    for key in ["PATH", "HOME"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

struct Lookup {
    program: PathBuf,
    socket: PathBuf,
}

impl Lookup {
    async fn sizes(&self, image: &str, arch: &str) -> HashMap<String, u64> {
        let Some(manifest) = self.manifest(image).await else {
            return HashMap::new();
        };
        if manifest.get("layers").is_some() {
            return pull::manifest_sizes(&manifest);
        }
        let Some(digest) = pull::platform_digest(&manifest, arch) else {
            return HashMap::new();
        };
        let reference = format!("{}@{digest}", pull::repository(image));
        self.manifest(&reference)
            .await
            .map(|manifest| pull::manifest_sizes(&manifest))
            .unwrap_or_default()
    }

    async fn manifest(&self, reference: &str) -> Option<Value> {
        let mut command = Command::new(&self.program);
        command.args(["manifest", "inspect", reference]);
        self.answer(command, MANIFEST_TIMEOUT).await
    }

    async fn processors(&self, image: &str, config: Option<&Path>) -> Option<BTreeSet<String>> {
        let mut command = Command::new(&self.program);
        if let Some(config) = config {
            command.arg("--config").arg(config);
        }
        command.args(["manifest", "inspect", "--verbose", image]);
        let found = processors_in(&self.answer(command, PROCESSORS_TIMEOUT).await?);
        (!found.is_empty()).then_some(found)
    }

    async fn answer(&self, command: Command, within: Duration) -> Option<Value> {
        let output = timeout(within, docker_env(command, &self.socket).output())
            .await
            .ok()?
            .ok()?;
        output
            .status
            .success()
            .then(|| serde_json::from_slice(&output.stdout).ok())
            .flatten()
    }
}

fn processors_in(found: &Value) -> BTreeSet<String> {
    let each = found.as_array().map_or(std::slice::from_ref(found), Vec::as_slice);
    each.iter()
        .map(|one| &one["Descriptor"]["platform"])
        .filter(|platform| platform["os"] == "linux")
        .filter_map(|platform| platform["architecture"].as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
#[test]
fn reads_the_processors_an_image_is_made_for() {
    let made = |os: &str, arch: &str| json!({ "Descriptor": { "platform": { "os": os, "architecture": arch } } });
    let several = json!([made("linux", "arm64"), made("windows", "amd64"), made("unknown", "unknown")]);
    assert_eq!(processors_in(&several), BTreeSet::from(["arm64".to_owned()]));
    assert_eq!(processors_in(&made("linux", "amd64")), BTreeSet::from(["amd64".to_owned()]));
    assert!(processors_in(&json!({})).is_empty());
}

async fn registry_login(dir: &Path) -> Result<Option<PathBuf>> {
    let config = dir.join(REGISTRY_DIR);
    let compose = fs::read_to_string(dir.join(COMPOSE_FILE))
        .await
        .unwrap_or_default();
    let logins = compose
        .contains(crate::deploy::container::REGISTRY_KEY)
        .then(|| serde_json::from_str::<Value>(&compose).ok())
        .flatten()
        .map(|mut compose| match compose[crate::deploy::container::REGISTRY_KEY].take() {
            Value::Array(logins) => logins,
            login => vec![login],
        })
        .into_iter()
        .flatten()
        .filter_map(|login| {
            let auth = json!({ "auth": login["auth"].as_str()? });
            Some((login["server"].as_str()?.to_owned(), auth))
        })
        .collect::<serde_json::Map<_, _>>();
    if logins.is_empty() {
        if fs::try_exists(&config).await? {
            fs::remove_dir_all(&config).await?;
        }
        return Ok(None);
    }
    let wanted = json!({ "auths": logins }).to_string();
    let file = config.join("config.json");
    if fs::read_to_string(&file).await.ok().as_deref() != Some(wanted.as_str()) {
        write_login(&config, &wanted).await?;
    }
    Ok(Some(config))
}

async fn write_login(config: &Path, auths: &str) -> io::Result<()> {
    let file = config.join("config.json");
    fs::create_dir_all(config).await?;
    fs::set_permissions(config, std::os::unix::fs::PermissionsExt::from_mode(0o700)).await?;
    let _ = fs::remove_file(&file).await;
    write_private(&file, auths).await
}

async fn write_private(path: &Path, content: &str) -> io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    match fs::remove_file(&part).await {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let written = async {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&part)
            .await?;
        file.write_all(content.as_bytes()).await?;
        file.sync_all().await?;
        fs::rename(&part, path).await
    }
    .await;
    if written.is_err() {
        let _ = fs::remove_file(&part).await;
        return written;
    }
    if let Some(dir) = path.parent() {
        fs::File::open(dir).await?.sync_all().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(state: &str, status: &str) -> Container {
        serde_json::from_value(json!({
            "Id": "c", "Names": ["/c"], "Image": "i", "State": state, "Status": status,
        }))
        .unwrap()
    }

    #[test]
    fn a_copy_finished_while_waiting_isnt_made_again() {
        let asked = Instant::now();
        let later = asked + Duration::from_secs(1);
        let change = |writer, generation| RoleChange { writer, generation, ..RoleChange::default() };
        let copied = |at| Copied { at, writer: Some(2), generation: Some(7) };
        assert!(copied(later).answers(asked, &change(Some(2), Some(7))));
        assert!(!copied(asked).answers(later, &change(Some(2), Some(7))));
        assert!(!copied(later).answers(asked, &change(Some(3), Some(7))));
        assert!(!copied(later).answers(asked, &change(Some(2), Some(8))));
        assert!(!copied(later).answers(asked, &change(None, Some(7))));
    }

    #[test]
    fn healthy_means_running_and_not_failing_a_health_check() {
        let up = container("running", "Up 5 seconds");
        assert!(health(std::slice::from_ref(&up)));
        assert!(health(&[
            up.clone(),
            container("running", "Up 1 minute (healthy)")
        ]));
        assert!(health(&[
            up.clone(),
            container("exited", "Exited (0) 3 seconds ago")
        ]));
        assert!(!health(&[]));
        assert!(!health(&[container("exited", "Exited (0) 3 seconds ago")]));
        assert!(!health(&[
            up.clone(),
            container("restarting", "Restarting (1) 2 seconds ago")
        ]));
        assert!(!health(&[
            up.clone(),
            container("exited", "Exited (137) 1 second ago")
        ]));
        assert!(!health(&[container(
            "running",
            "Up 3 seconds (health: starting)"
        )]));
        assert!(!health(&[container("running", "Up 2 minutes (unhealthy)")]));
    }

    #[test]
    fn joins_every_service_to_its_own_network_and_keeps_the_rest() {
        let config = json!({
            "services": {
                "api": { "networks": { "default": null, "backend": null } },
                "db": {},
                "host": { "network_mode": "host" },
            }
        });
        let network = service_network("shop");
        let overlay: Value =
            serde_json::from_str(&mesh_overlay(&config, &network).unwrap()).unwrap();
        assert_eq!(
            overlay["services"]["api"]["networks"],
            json!({ "default": {}, "backend": {}, "innos-svc-shop": {} })
        );
        assert_eq!(
            overlay["services"]["db"]["networks"],
            json!({ "default": {}, "innos-svc-shop": {} })
        );
        assert!(overlay["services"].get("host").is_none());
        assert_eq!(overlay["networks"]["innos-svc-shop"]["external"], true);
        assert!(overlay["networks"].get(MESH_NETWORK).is_none());
        assert!(
            mesh_overlay(&json!({ "services": { "h": { "network_mode": "host" } } }), &network)
                .is_none()
        );
    }

    #[test]
    fn notices_when_only_the_number_of_copies_changes() {
        let web = |image: &str, scale: Value| {
            json!({ "services": { "web": { "image": image, "scale": scale } } }).to_string()
        };
        let one = json!({ "services": { "web": { "image": "a" } } }).to_string();
        assert!(only_scales(&one, &web("a", json!(3))));
        assert!(only_scales(&web("a", json!(3)), &web("a", json!(2))));
        assert!(!only_scales(&web("a", json!(3)), &web("a", json!(3))));
        assert!(!only_scales(&one, &web("b", json!(3))));
        let two = json!({ "services": { "a": {}, "b": {} } }).to_string();
        assert!(!only_scales(&two, &two));
        assert!(!only_scales("services: {}", &one));
    }

    #[test]
    fn takes_turns_between_copies_that_are_ready() {
        let copy = |part: &str, status: &str, ports: Value| -> Container {
            serde_json::from_value(json!({
                "Id": "c", "Names": ["/c"], "Image": "i", "State": "running", "Status": status,
                "Labels": { "com.docker.compose.service": part }, "Ports": ports,
            }))
            .unwrap()
        };
        let port = |private: u16, public: u16| {
            json!({ "PrivatePort": private, "PublicPort": public, "Type": "tcp" })
        };
        let containers = [
            copy("web", "Up 1 minute", json!([port(80, 9001), port(81, 9002)])),
            copy("web", "Up 1 minute", json!([port(80, 9003)])),
            copy("web", "Up 1 second (health: starting)", json!([port(80, 9004)])),
            copy("admin", "Up 1 minute", json!([port(80, 9005)])),
        ];
        assert_eq!(same_ports(&containers, 9001), [9001, 9003]);
        assert_eq!(same_ports(&containers, 9002), [9002]);
        assert_eq!(same_ports(&containers, 9005), [9005]);
        assert!(same_ports(&containers, 1).is_empty());
    }

    #[tokio::test]
    async fn visits_only_list_containers_again_after_a_change() {
        let dir = std::env::temp_dir().join(format!("innos-visits-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("services/web")).unwrap();
        std::fs::write(dir.join("services/web").join(COMPOSE_FILE), "services: {}").unwrap();
        let socket = dir.join("docker.sock");
        let listed = Arc::new(AtomicUsize::new(0));
        let (changes, _) = tokio::sync::broadcast::channel::<&str>(4);
        let (count, events) = (listed.clone(), changes.clone());
        let docker = axum::Router::new().fallback(async move |uri: axum::http::Uri| {
            if uri.path() == "/events" {
                let told = futures_util::stream::unfold(events.subscribe(), async |mut events| {
                    let event = events.recv().await.ok()?;
                    Some((Ok::<_, std::convert::Infallible>(event), events))
                });
                return axum::body::Body::from_stream(told);
            }
            let up = count.fetch_add(1, Ordering::SeqCst) == 0;
            let copy = json!([{
                "Id": "a1", "Names": ["/a1"], "Image": "i", "State": if up { "running" } else { "exited" }, "Status": "Up",
                "Labels": { "com.docker.compose.project": "innos-web", "com.docker.compose.service": "web" },
                "Ports": [{ "PrivatePort": 80, "PublicPort": 8080, "Type": "tcp" }],
            }]);
            axum::body::Body::from(copy.to_string())
        });
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move { axum::serve(listener, docker).await });
        let store = crate::store::open(&dir.join("innos.db")).await.unwrap();
        let api =Arc::new(Docker::new(socket));
        let services = Services::new(dir.join("services"), api.clone(), store, "docker".into());
        let (heard, mut hears) = tokio::sync::mpsc::unbounded_channel();
        let tell = move || {
            let _ = heard.send(());
        };
        tokio::spawn(async move { api.watch_containers(tell).await });
        while changes.receiver_count() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;

        for _ in 0..20 {
            assert!(services.target("web").await.unwrap().unwrap().up);
            services.copies_here("web").await.unwrap();
        }
        assert_eq!(listed.load(Ordering::SeqCst), 1);
        changes.send("{}\n").unwrap();
        hears.recv().await.unwrap();
        assert!(!services.target("web").await.unwrap().is_some_and(|target| target.up));
        assert_eq!(listed.load(Ordering::SeqCst), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_copy_leaves_traffic_before_it_stops() {
        let dir = std::env::temp_dir().join(format!("innos-leaving-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("docker.sock");
        let _ = std::fs::remove_file(&socket);
        let copy = |id: &str, ip: &str| {
            json!({
                "Id": id, "Names": [format!("/{id}")], "Image": "i", "State": "running", "Status": "Up 1 minute",
                "Labels": { "com.docker.compose.project": "innos-web", "com.docker.compose.service": "web" },
                "Ports": [{ "PrivatePort": 80, "Type": "tcp" }],
                "NetworkSettings": { "Networks": { MESH_NETWORK: { "IPAddress": ip } } },
            })
        };
        let copies = json!([copy("a1", "172.20.0.2"), copy("b2", "172.20.0.3")]);
        let docker = axum::Router::new().fallback(async move |uri: axum::http::Uri| {
            axum::Json(match uri.path() {
                "/containers/a1/json" => copies[0].clone(),
                "/containers/b2/json" => copies[1].clone(),
                _ => copies.clone(),
            })
        });
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move { axum::serve(listener, docker).await });
        let store = Store::open(&dir.join("innos.db")).await.unwrap();
        let services =
            Services::new(dir.join("services"), Arc::new(Docker::new(socket)), store, "docker".into());
        let picked = async || {
            let mut found = BTreeSet::new();
            for _ in 0..4 {
                found.extend(services.mesh_copy("web", 80, None).await.unwrap().map(|(id, _)| id));
            }
            found.into_iter().collect::<Vec<_>>()
        };
        assert_eq!(picked().await, ["a1", "b2"]);
        assert_eq!(services.copies_here("web").await.unwrap().iter().filter(|(_, ready)| *ready).count(), 2);
        let leaving = services.leave("web", vec!["a1".into()]).await;
        assert_eq!(picked().await, ["b2"]);
        assert_eq!(services.copies_here("web").await.unwrap().iter().filter(|(_, ready)| *ready).count(), 1);
        assert!(services.mesh_copy("web", 80, Some("a1")).await.unwrap().is_none(), "a cookie still reached it");
        drop(leaving);
        assert_eq!(picked().await, ["a1", "b2"], "a copy that didn't stop after all gets traffic again");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_cannot_leave_the_services_folder() {
        assert!(valid_name("jellyfin-2"));
        for bad in ["", "..", "a/b", "-x", "x-", "A", "a_b", &"a".repeat(64)] {
            assert!(!valid_name(bad));
        }
    }
}
