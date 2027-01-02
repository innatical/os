use crate::store::Hosting as _;
mod about;
mod autoscale;
mod bootstrap;
mod cloud;
mod deploy;
mod happened;
pub mod identity;
mod lease;
mod leave;
mod logbook;
#[cfg(test)]
mod live_tests;
mod maintenance;
mod net;
mod peers;
mod primary;
mod reach;
pub use about::{
    AboutChange, Facts, TAKEN, Traits, arch, declare, valid as valid_label, valid_labels,
};
pub use autoscale::{AutoscaleChange, AutoscaleState, Made};
pub use deploy::{
    ProjectFile,
    About, Commit, DeployChange, DeployKey, DeployState, Deployed, Origin, Release, ReleaseStatus,
    Repository, Waiting, Writer,
};
pub use lease::{LEASE, LEASE_MARGIN};
pub use maintenance::{MaintenanceChange, MaintenanceState, ReleaseChange, ReleaseUpdate, Rollout, Stage};
#[cfg(test)]
pub(crate) use peers::ALIVE as PEER_SILENCE;
pub use logbook::LogMember;
pub use reach::Elsewhere;
pub use traffic::{
    Certificate, EntryRole, Keys, Site, TRAFFIC_KEY, TrafficChange, TrafficState, Tunnel,
    certificate_context,
};
pub mod rows;
#[cfg(test)]
pub(crate) use storage::open as open_state;
pub mod saved;
mod storage;
mod traffic;

use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use axum::http::StatusCode;
use openraft::{
    ChangeMembers, Instant, RaftTypeConfig, ServerState,
    async_runtime::WatchReceiver,
    errors::{ClientWriteError, RaftError},
};
use rustls::ClientConfig;
use serde::{Deserialize, Serialize};
use sqlx::{Sqlite, Transaction};
use tokio::{
    net::TcpListener,
    sync::{Mutex, RwLock, watch},
    task::JoinHandle,
    time::{interval, sleep},
};

use identity::{Identity, Pinned, Token};
use innos::{
    edition::{self, Edition},
    error::{AppError, Result},
};
use net::Link;
use storage::{LogStore, StateMachine};

openraft::declare_raft_types!(
    pub Types:
        D = Command,
        R = Reply,
        Node = Member,
);

pub type Entry = <Types as RaftTypeConfig>::Entry;
type Raft = openraft::Raft<Types, StateMachine>;

const DOWN_AFTER: Duration = Duration::from_secs(5);
const LOST_AFTER: Duration = if cfg!(test) {
    Duration::from_secs(3)
} else {
    Duration::from_secs(300)
};
const TICK: Duration = Duration::from_secs(2);
const MAX_VOTERS: usize = 5;
const TICKET_LIFE: Duration = Duration::from_secs(600);
const SETUP_PORT: u16 = 8090;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub address: String,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Command {
    SetSecret(String),
    SetName(String),
    AddTicket {
        hash: String,
        expires: u64,
        #[serde(default)]
        issued: Option<u64>,
    },
    UseTicket(String),
    SetHome(String),
    Rows(Vec<rows::Change>),
    Seed(rows::Rows),
    RowsFrom {
        changes: Vec<rows::Change>,
        node: u64,
        generation: u64,
    },
    AddFirst(Vec<rows::Change>),
    SeedFrom {
        tables: rows::Rows,
        node: u64,
    },
    SetMode(String),
    Restore(Box<Shared>),
    SetCloud(Option<cloud::Secrets>),
    SetSyncDevice {
        node: u64,
        device: String,
    },
    SetFolder {
        id: String,
        folder: Option<SharedFolder>,
    },
    SetPrimary(Option<u64>),
    SetWitness {
        node: u64,
        witness: bool,
    },
    Deploy(deploy::DeployChange),
    Traffic(traffic::TrafficChange),
    Autoscale(autoscale::AutoscaleChange),
    Maintenance(maintenance::MaintenanceChange),
    SetTailscale(crate::tailscale::Settings),
    Lease {
        service: String,
        server: u64,
    },
    About {
        node: u64,
        change: AboutChange,
    },
    // Only written once every server knows the events feature.
    Noted(crate::events::Note),
    // Only written once every server knows the recovery feature.
    Brought(Box<saved::State>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedFolder {
    pub path: String,
    pub label: String,
    pub servers: Vec<u64>,
    pub owner: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FolderView {
    pub me: u64,
    pub folders: BTreeMap<String, SharedFolder>,
    pub devices: BTreeMap<u64, String>,
    pub members: BTreeMap<u64, (String, String)>,
}

impl std::fmt::Display for Member {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} at {}", self.name, self.address)
    }
}

impl std::fmt::Display for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Command::SetSecret(_) => write!(f, "set join secret"),
            Command::SetName(name) => write!(f, "rename to {name}"),
            Command::AddTicket { .. } => write!(f, "add a join ticket"),
            Command::UseTicket(_) => write!(f, "use a join ticket"),
            Command::SetHome(home) => write!(f, "manage from {home}"),
            Command::Rows(changes) => write!(f, "change {} rows", changes.len()),
            Command::Seed(tables) => write!(f, "share {} tables", tables.len()),
            Command::AddFirst(changes) => write!(f, "add {} new rows", changes.len()),
            Command::RowsFrom { changes, .. } => write!(f, "change {} rows", changes.len()),
            Command::SeedFrom { tables, .. } => write!(f, "share {} tables", tables.len()),
            Command::SetMode(mode) => write!(f, "run in {mode} mode"),
            Command::Restore(_) => write!(f, "restore the cluster's state"),
            Command::SetCloud(Some(_)) => write!(f, "share the innaticalCloud link"),
            Command::SetCloud(None) => write!(f, "forget the innaticalCloud link"),
            Command::SetSyncDevice { node, .. } => write!(f, "note {node}'s sync device"),
            Command::SetFolder {
                id,
                folder: Some(_),
            } => write!(f, "replicate folder {id}"),
            Command::SetFolder { id, folder: None } => write!(f, "stop replicating folder {id}"),
            Command::SetPrimary(Some(id)) => write!(f, "prefer {id} as the primary"),
            Command::SetPrimary(None) => write!(f, "stop preferring a primary"),
            Command::SetWitness {
                node,
                witness: true,
            } => write!(f, "make {node} a witness"),
            Command::SetWitness {
                node,
                witness: false,
            } => write!(f, "stop {node} being a witness"),
            Command::Deploy(change) => write!(f, "{change}"),
            Command::Traffic(change) => write!(f, "{change}"),
            Command::Autoscale(change) => write!(f, "{change}"),
            Command::Maintenance(change) => write!(f, "{change}"),
            Command::SetTailscale(_) => write!(f, "change the Tailscale settings"),
            Command::Lease { service, server } => write!(f, "renew {server}'s lease on {service}"),
            Command::About { node, .. } => write!(f, "describe {node}"),
            Command::Noted(note) => write!(f, "note a {} event", note.kind),
            Command::Brought(_) => write!(f, "go on with a saved cluster's deploys"),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Reply {}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Shared {
    pub name: String,
    pub secret: String,
    #[serde(default)]
    pub tickets: BTreeMap<String, u64>,
    #[serde(default)]
    pub home: Option<String>,
    #[serde(default)]
    pub rows: rows::Rows,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub cloud: Option<cloud::Secrets>,
    #[serde(default)]
    pub sync_devices: BTreeMap<u64, String>,
    #[serde(default)]
    pub folders: BTreeMap<String, SharedFolder>,
    #[serde(default)]
    pub epoch: String,
    #[serde(default)]
    pub primary: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub witnesses: BTreeSet<u64>,
    #[serde(default)]
    pub deploy: deploy::DeployState,
    #[serde(default)]
    pub traffic: traffic::TrafficState,
    #[serde(default)]
    pub autoscale: autoscale::AutoscaleState,
    #[serde(default)]
    pub maintenance: maintenance::MaintenanceState,
    #[serde(default)]
    pub tailscale: Option<crate::tailscale::Settings>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub about: BTreeMap<u64, Facts>,
}

impl Shared {
    /// Returns the rows this replaced, or nothing if `command` came too late.
    fn apply(&mut self, command: &Command) -> Option<Vec<rows::Change>> {
        match command {
            Command::SetSecret(secret) => self.secret = secret.clone(),
            Command::SetName(name) => self.name = name.clone(),
            Command::AddTicket {
                hash,
                expires,
                issued,
            } => {
                let now = issued.unwrap_or(expires.saturating_sub(TICKET_LIFE.as_secs()));
                self.tickets.retain(|_, until| *until > now);
                self.tickets.insert(hash.clone(), *expires);
            }
            Command::UseTicket(hash) => {
                self.tickets.remove(hash);
            }
            Command::SetHome(home) => self.home = Some(home.clone()),
            Command::Rows(changes) | Command::RowsFrom { changes, .. } => {
                let replaced = rows::replaced(&self.rows, changes);
                rows::apply_to(&mut self.rows, changes);
                rows::apply_to(&mut self.rows, &replaced);
                return Some(replaced);
            }
            Command::Seed(tables) | Command::SeedFrom { tables, .. } => {
                for (table, rows) in tables {
                    self.rows
                        .entry(table.clone())
                        .or_insert_with(|| rows.clone());
                }
            }
            Command::AddFirst(changes) => {
                if rows::taken(&self.rows, changes) {
                    return None;
                }
                rows::apply_to(&mut self.rows, changes);
            }
            Command::SetMode(mode) => self.mode = Some(mode.clone()),
            Command::Restore(shared) => *self = (**shared).clone(),
            Command::SetCloud(secrets) => self.cloud = secrets.clone(),
            Command::SetSyncDevice { node, device } => {
                self.sync_devices.insert(*node, device.clone());
            }
            Command::SetFolder { id, folder } => match folder {
                Some(folder) => {
                    self.folders.insert(id.clone(), folder.clone());
                }
                None => {
                    self.folders.remove(id);
                }
            },
            Command::SetPrimary(primary) => self.primary = *primary,
            Command::SetWitness {
                node,
                witness: true,
            } => {
                self.witnesses.insert(*node);
            }
            Command::SetWitness {
                node,
                witness: false,
            } => {
                self.witnesses.remove(node);
            }
            Command::Deploy(change) => self.deploy.apply(change),
            Command::Traffic(change) => self.traffic.apply(change),
            Command::Autoscale(change) => self.autoscale.apply(change),
            Command::Maintenance(change) => self.maintenance.apply(change),
            Command::SetTailscale(settings) => self.tailscale = Some(settings.clone()),
            Command::Lease { .. } | Command::Noted(_) => {}
            Command::Brought(state) => {
                if self.deploy.deployed.is_none() {
                    self.deploy = state.deploy.clone();
                    self.traffic.certificates.extend(state.certificates.clone());
                    self.traffic.acme = self.traffic.acme.take().or(state.acme.clone());
                }
            }
            Command::About { node, change } => about::apply(&mut self.about, *node, change),
        }
        Some(Vec::new())
    }
}

impl Command {
    /// The API areas a client should refetch once this is applied.
    pub fn areas(&self) -> Vec<&'static str> {
        match self {
            Command::SetSecret(_)
            | Command::AddTicket { .. }
            | Command::UseTicket(_)
            | Command::Lease { .. }
            | Command::Noted(_) => Vec::new(),
            Command::SetName(_) | Command::SetPrimary(_) | Command::SetWitness { .. } => vec!["cluster", "servers"],
            Command::SetHome(_) | Command::SetMode(_) | Command::SetCloud(_) => {
                vec!["cloud", "remote", "account", "people"]
            }
            Command::Rows(changes) | Command::RowsFrom { changes, .. } | Command::AddFirst(changes) => {
                let mut areas = Vec::new();
                for change in changes {
                    for area in rows::areas(&change.table) {
                        if !areas.contains(area) {
                            areas.push(*area);
                        }
                    }
                }
                areas
            }
            Command::Seed(_) | Command::SeedFrom { .. } | Command::Restore(_) => vec![innos::changes::EVERYTHING],
            Command::SetSyncDevice { .. } | Command::SetFolder { .. } => vec!["folders", "files"],
            Command::Deploy(_) | Command::Traffic(_) | Command::Brought(_) => vec!["deploy", "services"],
            Command::Autoscale(_) | Command::About { .. } => vec!["cluster", "servers", "deploy"],
            Command::Maintenance(_) => vec!["cluster", "servers", "system"],
            Command::SetTailscale(_) => vec!["tailscale", "services"],
        }
    }
}

pub use innos::now;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn setup_address(input: &str) -> Option<String> {
    let address = input.trim();
    let address = address
        .strip_prefix("http://")
        .or_else(|| address.strip_prefix("https://"))
        .unwrap_or(address)
        .trim_end_matches('/');
    let valid = !address.is_empty()
        && address
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
    if !valid {
        return None;
    }
    let has_port = match address.rsplit_once(':') {
        Some((host, port)) => {
            !host.ends_with(':')
                && port.parse::<u16>().is_ok()
                && (!host.contains(':') || host.ends_with(']'))
        }
        None => false,
    };
    Some(if has_port {
        address.to_owned()
    } else if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]:{SETUP_PORT}")
    } else {
        format!("{address}:{SETUP_PORT}")
    })
}

#[derive(Serialize, Deserialize)]
pub struct JoinRequest {
    secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proof: Option<String>,
    id: u64,
    name: String,
    address: String,
}

#[derive(Serialize, Deserialize)]
pub struct JoinReply {
    identity: Identity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proof: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Up,
    Down,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Voter,
    Learner,
}

#[derive(Debug, Serialize)]
pub struct ServerView {
    pub id: String,
    pub name: String,
    pub address: String,
    pub role: Role,
    pub health: Health,
    pub leader: bool,
    pub me: bool,
    pub primary: bool,
    pub witness: bool,
    #[serde(flatten)]
    pub about: Traits,
    /// The part of `about` that people chose, which is what they can change.
    pub set: Traits,
    /// Whether everything that can run elsewhere should.
    pub empty: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<crate::space::Space>,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub name: String,
    pub home: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct View {
    pub id: String,
    pub name: String,
    pub servers: Vec<ServerView>,
}

struct Running {
    raft: Raft,
    pool: sqlx::SqlitePool,
    identity: Identity,
    tls: Arc<ClientConfig>,
    shared: watch::Receiver<Shared>,
    server: tokio::task::AbortHandle,
    tasks: Vec<JoinHandle<()>>,
}

impl Running {
    /// Closing the database matters: a connection still open could break one made later in its place.
    async fn halt(&self) {
        self.server.abort();
        let _ = self.raft.shutdown().await;
        self.pool.close().await;
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

pub struct Cluster {
    data_dir: PathBuf,
    dir: PathBuf,
    listen: SocketAddr,
    advertise: Option<String>,
    running: RwLock<Option<Arc<Running>>>,
    busy: Mutex<()>,
    watching: AtomicBool,
    mirror: std::sync::OnceLock<rows::Mirror>,
    sent: std::sync::atomic::AtomicU64,
    store: std::sync::OnceLock<innos::store::Store>,
    api: std::sync::OnceLock<axum::Router>,
    services: std::sync::OnceLock<Arc<crate::services::Services>>,
    found: reach::Found,
    pool: Arc<net::Pool>,
    primary_ready: std::sync::Mutex<Option<std::time::Instant>>,
    outage_since: std::sync::Mutex<Option<std::time::Instant>>,
    leases: Arc<lease::LeaseBook>,
    heard: peers::Heard,
    specs: crate::deploy::reading::Book,
    lost: std::sync::Mutex<BTreeMap<u64, std::time::Instant>>,
    standby: std::sync::Mutex<peers::Standby>,
    remote: std::sync::OnceLock<Arc<crate::remote::Remote>>,
    gate: watch::Sender<bool>,
    gating: AtomicBool,
    witness: AtomicBool,
}

pub fn host_name() -> String {
    let name: String = sysinfo::System::host_name()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let name = name.trim();
    if name.is_empty() { "Server" } else { name }.to_owned()
}

async fn follow_addresses(
    mut metrics: openraft::type_config::alias::WatchReceiverOf<Types, openraft::RaftMetrics<Types>>,
    addresses: net::Addresses,
) {
    let mut seen = None;
    loop {
        let membership = metrics.borrow_watched().membership_config.clone();
        if seen.as_ref() != Some(membership.log_id()) {
            seen = Some(membership.log_id().clone());
            let nodes = membership
                .membership()
                .nodes()
                .map(|(id, member)| (*id, member.address.clone()))
                .collect();
            if let Ok(mut addresses) = addresses.write() {
                *addresses = nodes;
            }
        }
        if metrics.changed().await.is_err() {
            return;
        }
    }
}

fn outward_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

fn raft_config(cluster: &str) -> Result<Arc<openraft::Config>> {
    let config = openraft::Config {
        cluster_name: cluster.to_owned(),
        heartbeat_interval: 250,
        election_timeout_min: 1000,
        election_timeout_max: 2000,
        enable_pre_vote: Some(true),
        snapshot_policy: openraft::SnapshotPolicy::LogsSinceLast(1000),
        install_snapshot_timeout: 300_000,
        ..Default::default()
    };
    Ok(Arc::new(config.validate().map_err(AppError::internal)?))
}

fn write_error(error: RaftError<Types, ClientWriteError<Types>>) -> AppError {
    match error {
        RaftError::APIError(ClientWriteError::ForwardToLeader(_)) => {
            AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader")
        }
        RaftError::APIError(ClientWriteError::ChangeMembershipError(_)) => {
            AppError::Api(StatusCode::CONFLICT, "membership_changing")
        }
        error => AppError::internal(error),
    }
}

fn reshape(
    voters: &BTreeSet<u64>,
    up: &BTreeSet<u64>,
    lost: &BTreeSet<u64>,
    ready: &[u64],
) -> Option<BTreeSet<u64>> {
    let out = *lost
        .iter()
        .find(|id| voters.contains(id) && !up.contains(id))?;
    let alive = voters.iter().filter(|id| up.contains(id)).count();
    if alive * 2 <= voters.len() {
        return None;
    }
    let mut next = voters.clone();
    next.remove(&out);
    if let Some(into) = ready.first() {
        next.insert(*into);
        return Some(next);
    }
    let target = voter_target(up.len());
    (voters.len() > target && alive >= target && alive % 2 == 1).then_some(next)
}

fn trimmed(
    voters: &BTreeSet<u64>,
    up: &BTreeSet<u64>,
    keep: &[Option<u64>],
    witnesses: &BTreeSet<u64>,
    target: usize,
) -> Option<BTreeSet<u64>> {
    if voters.len() <= target || !voters.is_subset(up) {
        return None;
    }
    let mut order: Vec<u64> = voters.iter().copied().collect();
    order.sort_by_key(|id| {
        let kept = keep.iter().position(|k| *k == Some(*id));
        (kept.unwrap_or(keep.len()), !witnesses.contains(id))
    });
    Some(order.into_iter().take(target).collect())
}

fn voter_target(servers: usize) -> usize {
    match servers {
        0..3 => 1,
        3..5 => 3,
        _ => MAX_VOTERS,
    }
}

impl Cluster {
    pub fn new(data_dir: &Path, listen: SocketAddr, advertise: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            data_dir: data_dir.to_owned(),
            dir: data_dir.join("cluster"),
            listen,
            advertise,
            running: RwLock::default(),
            busy: Mutex::default(),
            watching: AtomicBool::new(false),
            mirror: std::sync::OnceLock::new(),
            sent: std::sync::atomic::AtomicU64::new(0),
            store: std::sync::OnceLock::new(),
            api: std::sync::OnceLock::new(),
            services: std::sync::OnceLock::new(),
            found: reach::Found::default(),
            pool: Arc::default(),
            primary_ready: std::sync::Mutex::default(),
            outage_since: std::sync::Mutex::default(),
            leases: Arc::default(),
            heard: peers::Heard::default(),
            specs: Default::default(),
            lost: std::sync::Mutex::default(),
            standby: std::sync::Mutex::default(),
            remote: std::sync::OnceLock::new(),
            gate: watch::Sender::new(true),
            gating: AtomicBool::new(false),
            witness: AtomicBool::new(false),
        })
    }

    pub fn be_witness(&self) {
        self.witness.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    async fn claim_witness(&self) -> Result<()> {
        if !self.witness.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        let Some(running) = self.running.read().await.clone() else {
            return Ok(());
        };
        let me = running.identity.node;
        if running.shared.borrow().witnesses.contains(&me) {
            return Ok(());
        }
        self.set_witness(me, true).await
    }

    pub fn enabled(&self) -> bool {
        self.edition() == Edition::Pro
    }

    pub fn edition(&self) -> Edition {
        if self.dir.join("identity.json").exists() {
            Edition::Pro
        } else {
            edition::load(&self.data_dir)
        }
    }

    pub async fn resume(self: &Arc<Self>) {
        if !self.enabled() {
            return;
        }
        if let Err(error) = self.start().await {
            tracing::warn!(%error, "starting the cluster");
        }
        self.watch();
    }

    fn watch(self: &Arc<Self>) {
        if !self.watching.swap(true, Ordering::SeqCst) {
            tokio::spawn(self.clone().keep_watching());
        }
    }

    pub async fn set_edition(self: &Arc<Self>, chosen: Edition) -> Result<()> {
        let _busy = self.busy.lock().await;
        if chosen != Edition::Pro
            && (self.running.read().await.is_some() || Identity::load(&self.dir)?.is_some())
        {
            return Err(AppError::Api(StatusCode::CONFLICT, "in_cluster"));
        }
        edition::save(&self.data_dir, chosen)?;
        if chosen == Edition::Pro {
            self.watch();
        }
        Ok(())
    }

    fn require_enabled(&self) -> Result<()> {
        if self.enabled() {
            Ok(())
        } else {
            Err(AppError::Api(StatusCode::FORBIDDEN, "clustering_off"))
        }
    }

    pub async fn start(self: &Arc<Self>) -> Result<()> {
        let _busy = self.busy.lock().await;
        if self.running.read().await.is_some() {
            return Ok(());
        }
        if let Some(identity) = Identity::load(&self.dir)?
            && self.enabled()
        {
            self.boot(identity).await?;
        }
        Ok(())
    }

    async fn keep_watching(self: Arc<Self>) {
        let mut tick = interval(TICK);
        loop {
            tick.tick().await;
            if !self.enabled() {
                self.watching.store(false, Ordering::SeqCst);
                return;
            }
            let stopped = self.running.read().await.clone().filter(|running| {
                running.raft.metrics().borrow_watched().state == ServerState::Shutdown
            });
            if let Some(stopped) = stopped {
                self.revive(stopped).await;
            }
            if self.running.read().await.is_none()
                && self.dir.join("identity.json").exists()
                && let Err(error) = self.start().await
            {
                tracing::warn!(%error, "starting the cluster");
            }
        }
    }

    async fn revive(&self, stopped: Arc<Running>) {
        let _busy = self.busy.lock().await;
        let mut running = self.running.write().await;
        if !running
            .as_ref()
            .is_some_and(|now| Arc::ptr_eq(now, &stopped))
        {
            return;
        }
        running.take();
        drop(running);
        let reason = match &stopped.raft.metrics().borrow_watched().running_state {
            Err(fatal) => fatal.to_string(),
            Ok(()) => "stopped".to_owned(),
        };
        tracing::error!(reason, "the cluster stopped on its own, so restarting it");
        stopped.halt().await;
    }

    fn advertised(&self, ip: Option<IpAddr>) -> String {
        if let Some(address) = &self.advertise {
            return address.clone();
        }
        let ip = ip
            .filter(|ip| !ip.is_unspecified() && !ip.is_loopback())
            .or_else(outward_ip)
            .unwrap_or(self.listen.ip());
        SocketAddr::new(ip, self.listen.port()).to_string()
    }

    async fn boot(self: &Arc<Self>, identity: Identity) -> Result<Arc<Running>> {
        let pool = storage::open(&self.dir.join("cluster.db")).await?;
        let state = StateMachine::load(
            pool.clone(),
            self.mirror.get().cloned(),
            identity.node,
            self.leases.clone(),
        )
        .await?;
        let shared = state.shared();
        let tls = identity.client_config()?;
        let addresses = net::Addresses::default();
        let network = net::Network {
            tls: tls.clone(),
            addresses: addresses.clone(),
        };
        let raft = Raft::new(
            identity.node,
            raft_config(&identity.cluster)?,
            network,
            LogStore::new(pool.clone()),
            state,
        )
        .await
        .map_err(AppError::internal)?;
        tokio::spawn(follow_addresses(raft.metrics(), addresses));
        let mut tries = 0;
        let listener = loop {
            match TcpListener::bind(self.listen).await {
                Ok(listener) => break listener,
                Err(error) if tries < 20 && error.kind() == std::io::ErrorKind::AddrInUse => {
                    tries += 1;
                    sleep(Duration::from_millis(100)).await;
                }
                Err(error) => return Err(error.into()),
            }
        };
        tracing::info!(address = %self.listen, "cluster listening");
        let server = tokio::spawn(net::serve(
            Arc::downgrade(self),
            listener,
            identity.server_config()?,
        ));
        let promoter = tokio::spawn(keep_promoting(Arc::downgrade(self)));
        let listener = tokio::spawn(peers::keep_listening(Arc::downgrade(self)));
        let serving = server.abort_handle();
        let mut tasks = vec![server, promoter, listener];
        if let Some(store) = self.store.get() {
            tasks.push(tokio::spawn(keep_adopting(
                store.clone(),
                self.data_dir.clone(),
                shared.clone(),
            )));
            tasks.push(tokio::spawn(keep_cloud(
                Arc::downgrade(self),
                shared.clone(),
            )));
        }
        let running = Arc::new(Running {
            raft,
            pool,
            identity,
            tls,
            shared,
            server: serving,
            tasks,
        });
        *self.running.write().await = Some(running.clone());
        Ok(running)
    }

    async fn current(&self) -> Result<Arc<Running>> {
        self.running
            .read()
            .await
            .clone()
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))
    }

    async fn raft(&self) -> Option<Raft> {
        self.running.read().await.as_ref().map(|r| r.raft.clone())
    }

    pub async fn create(self: &Arc<Self>, name: &str) -> Result<()> {
        self.create_with(name, None).await
    }

    async fn create_with(self: &Arc<Self>, name: &str, secret: Option<&str>) -> Result<()> {
        self.require_enabled()?;
        let _busy = self.busy.lock().await;
        if self.running.read().await.is_some() || Identity::load(&self.dir)?.is_some() {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_in_cluster"));
        }
        let identity = Identity::create(identity::random_id()?)?;
        let me = Member {
            name: host_name(),
            address: self.advertised(None),
            fingerprint: identity.own_fingerprint()?,
        };
        identity.save(&self.dir)?;
        let running = self.boot(identity).await?;
        let members = BTreeMap::from([(running.identity.node, me)]);
        running
            .raft
            .initialize(members)
            .await
            .map_err(AppError::internal)?;
        let mut metrics = running.raft.metrics();
        while metrics.borrow_watched().current_leader != Some(running.identity.node) {
            metrics.changed().await.map_err(AppError::internal)?;
        }
        let name = name.trim();
        let name = if name.is_empty() { "Cluster" } else { name };
        for command in [
            Command::SetName(name.to_owned()),
            Command::SetSecret(match secret {
                Some(secret) => secret.to_owned(),
                None => identity::random_secret()?,
            }),
        ] {
            running
                .raft
                .client_write(command)
                .await
                .map_err(write_error)?;
        }
        if let Some(mirror) = self.mirror.get() {
            running
                .raft
                .client_write(Command::SeedFrom {
                    tables: rows::everything(&mirror.pool).await?,
                    node: running.identity.node,
                })
                .await
                .map_err(write_error)?;
        }
        Ok(())
    }

    async fn seed_missing(&self) -> Result<()> {
        let (Some(mirror), Some(running)) = (self.mirror.get(), self.running.read().await.clone())
        else {
            return Ok(());
        };
        if !Self::is_leader(&running) {
            return Ok(());
        }
        let mut missing: BTreeSet<&str> = {
            let shared = running.shared.borrow();
            let tables = rows::TABLES.iter().map(|(table, _)| *table);
            tables.filter(|table| !shared.rows.contains_key(*table)).collect()
        };
        let features: BTreeSet<&'static str> =
            missing.iter().filter_map(|table| rows::feature_for(table)).collect();
        for feature in features {
            if !self.lacking(&[feature].into()).await.is_empty() {
                missing.retain(|table| rows::feature_for(table) != Some(feature));
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        let mut tables = rows::everything(&mirror.pool).await?;
        tables.retain(|table, _| missing.contains(table.as_str()));
        self.write(Command::SeedFrom {
            tables,
            node: running.identity.node,
        })
        .await
    }

    pub fn replicate(
        self: &Arc<Self>,
        store: &innos::store::Store,
        accounts: Option<innos::accounts::Accounts>,
    ) {
        let mirror = rows::Mirror {
            pool: store.pool(),
            accounts,
            generation: store.generation(),
        };
        if self.mirror.set(mirror).is_err() {
            return;
        }
        let _ = self.store.set(store.clone());
        store.share_through(Box::new(Offers(Arc::downgrade(self))));
        if let Some(changes) = store.watch_changes() {
            tokio::spawn(keep_replicating(Arc::downgrade(self), changes));
        }
    }

    /// Shares `touched`, the last of the first `seen` changes made here.
    async fn send_changes(&self, touched: &[rows::Touched], seen: u64) -> Result<()> {
        let (Some(mirror), Some(running)) = (self.mirror.get(), self.running.read().await.clone())
        else {
            if self.mirror.get().is_some() && Identity::load(&self.dir)?.is_some() {
                return Err(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader"));
            }
            return Ok(());
        };
        let generation = mirror.now();
        let shared = running.shared.borrow().rows.clone();
        let (touched, unshared): (Vec<_>, Vec<_>) =
            touched.iter().partition(|t| shared.contains_key(t.table));
        if unshared.iter().any(|t| rows::feature_for(t.table).is_none()) {
            return Err(not_shared_yet());
        }
        let mut changes: Vec<rows::Change> = Vec::new();
        for touched in touched {
            let local = rows::matching(&mirror.pool, touched).await?;
            for change in rows::diff(touched, local, &shared) {
                changes.retain(|c| c.table != change.table || c.key != change.key);
                changes.push(change);
            }
        }
        if !changes.is_empty() {
            self.write(Command::RowsFrom {
                changes,
                node: running.identity.node,
                generation,
            })
            .await?;
        }
        self.sent.store(seen, Ordering::SeqCst);
        Ok(())
    }

    async fn offer(
        &self,
        mut tx: Transaction<'static, Sqlite>,
        touched: &[rows::Touched],
    ) -> Result<Option<Transaction<'static, Sqlite>>> {
        if self.running.read().await.is_none() && Identity::load(&self.dir)?.is_none() {
            return Ok(Some(tx));
        }
        let mut changes = Vec::new();
        for touched in touched {
            let rows = rows::matching(&mut *tx, touched).await?;
            changes.extend(rows.into_iter().map(|(key, row)| rows::Change {
                table: touched.table.to_owned(),
                key,
                row: Some(row),
            }));
        }
        tx.rollback().await?;
        retry(|| async {
            let running = self.current().await?;
            let shared = running.shared.borrow().rows.clone();
            if touched.iter().any(|t| !shared.contains_key(t.table)) {
                return Err(not_shared_yet());
            }
            self.write_once(Command::AddFirst(changes.clone()))
                .await
                .map(drop)
        })
        .await?;
        Ok(None)
    }

    async fn drift(&self) -> Result<Vec<rows::Drift>> {
        let (Some(mirror), Some(running)) = (self.mirror.get(), self.running.read().await.clone())
        else {
            return Ok(Vec::new());
        };
        if mirror.now() != self.sent.load(Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        let local = rows::everything(&mirror.pool).await?;
        let shared = running.shared.borrow().rows.clone();
        let drift = rows::drift(&shared, &local);
        if mirror.now() != self.sent.load(Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        Ok(drift)
    }

    async fn reconcile(&self) -> Result<()> {
        let first = self.drift().await?;
        if first.is_empty() {
            return Ok(());
        }
        // A fresh local write looks like drift until it's been shared, so only lasting differences count.
        sleep(DRIFT_LASTS).await;
        let mut lasting = self.drift().await?;
        lasting.retain(|drift| first.contains(drift));
        let Some(mirror) = self.mirror.get().filter(|_| !lasting.is_empty()) else {
            return Ok(());
        };
        let tables: BTreeSet<&str> = lasting.iter().map(|d| d.change.table.as_str()).collect();
        tracing::info!(?tables, rows = lasting.len(), "bringing this server's copy back in step with the cluster");
        mirror.mend(lasting).await
    }

    pub async fn join(self: &Arc<Self>, token: &str) -> Result<()> {
        self.join_by(Joining::Token(token)).await
    }

    async fn join_by(self: &Arc<Self>, how: Joining<'_>) -> Result<()> {
        self.require_enabled()?;
        let _busy = self.busy.lock().await;
        if self.running.read().await.is_some() || Identity::load(&self.dir)?.is_some() {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_in_cluster"));
        }
        let identity = match how {
            Joining::Token(token) => request_join(token, |ip| self.advertised(ip)).await?,
            Joining::Secret { address, secret } => {
                request_join_with_secret(address, secret, |ip| self.advertised(ip)).await?
            }
        };
        if let Some(mirror) = self.mirror.get() {
            mirror.clear().await?;
        }
        identity.save(&self.dir)?;
        let running = self.boot(identity).await?;
        let mut metrics = running.raft.metrics();
        let me = running.identity.node;
        let _ = tokio::time::timeout(Duration::from_secs(15), async {
            while metrics
                .borrow_watched()
                .membership_config
                .membership()
                .get_node(&me)
                .is_none()
            {
                if metrics.changed().await.is_err() {
                    return;
                }
            }
        })
        .await;
        Ok(())
    }

    async fn leader(&self, running: &Running) -> Result<(u64, Member)> {
        let metrics = running.raft.metrics().borrow_watched().clone();
        let leader = metrics
            .current_leader
            .ok_or(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader"))?;
        let member = metrics
            .membership_config
            .membership()
            .get_node(&leader)
            .cloned()
            .ok_or(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader"))?;
        Ok((leader, member))
    }

    async fn forward<B: Serialize, T: serde::de::DeserializeOwned>(
        &self,
        running: &Running,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let (leader, member) = self.leader(running).await?;
        let mut link = Link::new(
            &member.address,
            &identity::node_name(leader),
            running.tls.clone(),
        );
        Ok(link.call(path, body, Duration::from_secs(15)).await?)
    }

    fn is_leader(running: &Running) -> bool {
        running.raft.metrics().borrow_watched().current_leader == Some(running.identity.node)
    }

    async fn write(&self, command: Command) -> Result<()> {
        retry(|| async { self.write_once(command.clone()).await.map(drop) }).await
    }

    async fn write_once(&self, command: Command) -> Result<Option<u64>> {
        let running = self.current().await?;
        if !Self::is_leader(&running) {
            let index: Option<u64> = self.forward(&running, "/forward/write", &command).await?;
            if let Some(index) = index {
                let _ = running
                    .raft
                    .wait(Some(Duration::from_secs(2)))
                    .applied_index_at_least(Some(index), "a forwarded write")
                    .await;
            }
            return Ok(index);
        }
        if !self.leading().await {
            return Err(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader"));
        }
        let written = running
            .raft
            .client_write(command)
            .await
            .map_err(write_error)?;
        Ok(Some(written.log_id.index))
    }

    async fn accept_join(&self, request: JoinRequest) -> Result<JoinReply> {
        let running = self.current().await?;
        if !Self::is_leader(&running) {
            return self.forward(&running, "/join", &request).await;
        }
        let (secret, ticket) = {
            let shared = running.shared.borrow();
            let hash = identity::fingerprint(request.secret.as_bytes());
            let ticket = shared
                .tickets
                .get(&hash)
                .is_some_and(|until| *until > unix_now())
                .then_some(hash);
            (shared.secret.clone(), ticket)
        };
        let ca = running.identity.ca_fingerprint()?;
        let main = !secret.is_empty()
            && match &request.proof {
                Some(proof) => identity::proven(&secret, "join", &ca, request.id, proof),
                None => verify_slices_are_equal(secret.as_bytes(), request.secret.as_bytes()).is_ok(),
            };
        if !main && ticket.is_none() {
            return Err(AppError::Api(StatusCode::FORBIDDEN, "invalid_token"));
        }
        let made = ticket
            .clone()
            .filter(|hash| running.shared.borrow().autoscale.made_with(hash));
        if let Some(hash) = ticket {
            running
                .raft
                .client_write(Command::UseTicket(hash))
                .await
                .map_err(write_error)?;
        }
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        if membership.membership().get_node(&request.id).is_some() {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_in_cluster"));
        }
        let credentials = running.identity.issue(request.id)?;
        let member = Member {
            name: request.name.chars().take(64).collect(),
            address: request.address,
            fingerprint: credentials.fingerprint,
        };
        retry(|| async {
            running
                .raft
                .add_learner(request.id, member.clone(), false)
                .await
                .map(drop)
                .map_err(write_error)
        })
        .await?;
        if let Some(ticket) = made {
            running
                .raft
                .client_write(Command::Autoscale(autoscale::AutoscaleChange::Joined {
                    ticket,
                    node: request.id,
                }))
                .await
                .map_err(write_error)?;
        }
        Ok(JoinReply {
            identity: Identity {
                node: request.id,
                cert_pem: credentials.cert_pem,
                key_pem: credentials.key_pem,
                ..running.identity.clone()
            },
            proof: request
                .proof
                .is_some()
                .then(|| identity::proof(&secret, "joined", &ca, request.id)),
        })
    }

    async fn may_hold_tunnel(&self) -> bool {
        if !self.in_cluster() {
            return true;
        }
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        let me = running.identity.node;
        let leader = running.raft.metrics().borrow_watched().current_leader;
        if leader == Some(me) || leader.is_some_and(|leader| !self.down(leader)) {
            *self.standby.lock().unwrap() = peers::Standby::default();
            return leader == Some(me);
        }
        let since = *self
            .standby
            .lock()
            .unwrap()
            .leaderless
            .get_or_insert_with(std::time::Instant::now);
        if since.elapsed() < peers::STANDBY_AFTER {
            return false;
        }
        let holding = *self.gate.borrow();
        let may = self.standby_may_hold(me, holding).await;
        if may && !holding {
            tracing::info!(
                "no leader can be reached, so this server answers the Cloud address until the cluster recovers"
            );
        }
        may
    }

    pub fn tunnel_gate(self: &Arc<Self>) -> watch::Receiver<bool> {
        if !self.gating.swap(true, Ordering::SeqCst) {
            tokio::spawn(keep_gating(Arc::downgrade(self)));
        }
        self.gate.subscribe()
    }

    async fn sync_cloud(&self) -> Result<()> {
        let (Some(store), Some(running)) = (self.store.get(), self.running.read().await.clone())
        else {
            return Ok(());
        };
        let shared = running.shared.borrow().clone();
        let me = running.identity.node;
        let leader = Self::is_leader(&running);
        let linked_here = store.link().await?.is_some();
        let link_known = shared.rows.contains_key("link");
        let linked_there = shared.rows.get("link").is_some_and(|rows| !rows.is_empty());
        let unlinked = link_known && !linked_there;
        let mine = cloud::local(&self.data_dir, store)
            .await?
            .map(|secrets| cloud::Secrets {
                origin: me,
                ..secrets
            });
        let accounts = self.mirror.get().and_then(|m| m.accounts.as_ref());
        let same = |a: &cloud::Secrets, b: &cloud::Secrets| {
            a.key == b.key && a.tls == b.tls && a.linux_user == b.linux_user
        };
        match (&shared.cloud, &mine) {
            (Some(_), _) if unlinked && leader => self.write(Command::SetCloud(None)).await,
            (None, Some(mine)) if linked_here && !unlinked => {
                self.write(Command::SetCloud(Some(mine.clone()))).await
            }
            (Some(theirs), Some(mine)) if same(theirs, mine) => Ok(()),
            (Some(theirs), Some(mine))
                if linked_here && theirs.origin == me && theirs.key != mine.key =>
            {
                self.write(Command::SetCloud(Some(mine.clone()))).await
            }
            (Some(theirs), Some(mine))
                if theirs.key == mine.key
                    && let Some(better) =
                        mine.better(theirs, leader, linked_here && theirs.origin == me) =>
            {
                self.write(Command::SetCloud(Some(better))).await
            }
            (Some(theirs), _)
                if linked_there
                    && theirs.origin != 0
                    && (theirs.origin != me
                        || mine.as_ref().is_none_or(|mine| mine.key == theirs.key)) =>
            {
                let local = shared.mode.as_deref() == Some("local");
                cloud::adopt(&self.data_dir, store, accounts, theirs, local).await
            }
            (None, Some(_)) if unlinked && !linked_here => {
                cloud::forget(&self.data_dir, store).await
            }
            _ => Ok(()),
        }
    }

    pub fn serve_api(&self, router: axum::Router) {
        let _ = self.api.set(router);
    }

    pub async fn me(&self) -> Option<u64> {
        self.running.read().await.as_ref().map(|r| r.identity.node)
    }

    async fn serve_locally(
        &self,
        person: innos::store::User,
        client: SocketAddr,
        mut request: axum::extract::Request,
    ) -> axum::response::Response {
        request
            .headers_mut()
            .remove(axum::http::header::AUTHORIZATION);
        request.headers_mut().remove(axum::http::header::COOKIE);
        request
            .extensions_mut()
            .insert(innos::api::Forwarded(person));
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(client));
        self.answer(request).await
    }

    /// Answers a request on this server. Whoever sent it has to be known already.
    pub async fn answer(&self, request: axum::extract::Request) -> axum::response::Response {
        use axum::response::IntoResponse;
        use tower::ServiceExt;
        let Some(router) = self.api.get().cloned() else {
            return AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "not_ready").into_response();
        };
        match router.oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }

    pub async fn relay(
        &self,
        server: u64,
        person: innos::store::User,
        client: SocketAddr,
        mut request: axum::extract::Request,
    ) -> Result<axum::response::Response> {
        let running = self.current().await?;
        if server == running.identity.node {
            return Ok(self.serve_locally(person, client, request).await);
        }
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        let member = membership
            .membership()
            .get_node(&server)
            .cloned()
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
        let host = member
            .address
            .rsplit_once(':')
            .map_or(member.address.as_str(), |(host, _)| host)
            .to_owned();
        let headers = request.headers_mut();
        headers.remove(axum::http::header::AUTHORIZATION);
        headers.remove(axum::http::header::COOKIE);
        if let Ok(host) = host.parse() {
            headers.insert(axum::http::header::HOST, host);
        }
        let who = serde_json::json!({
            "id": person.id,
            "username": person.username,
            "role": person.role,
        })
        .to_string();
        headers.insert(net::PERSON, who.parse().map_err(AppError::internal)?);
        headers.insert(
            net::CLIENT,
            client.to_string().parse().map_err(AppError::internal)?,
        );
        let upgrade = request
            .headers()
            .contains_key(axum::http::header::UPGRADE)
            .then(|| request.extensions_mut().remove::<hyper::upgrade::OnUpgrade>())
            .flatten();
        let mut response = self
            .pool
            .send(
                &member.address,
                &identity::node_name(server),
                running.tls.clone(),
                request,
            )
            .await?;
        if let Some(near) = upgrade
            && response.status() == StatusCode::SWITCHING_PROTOCOLS
        {
            let far = hyper::upgrade::on(&mut response);
            tokio::spawn(async move {
                if let (Ok(near), Ok(far)) = (near.await, far.await) {
                    let (mut near, mut far) = (hyper_util::rt::TokioIo::new(near), hyper_util::rt::TokioIo::new(far));
                    let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                }
            });
        }
        Ok(response.map(axum::body::Body::new))
    }

    async fn is_member(&self, fingerprint: &str) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        membership
            .membership()
            .nodes()
            .any(|(_, member)| member.fingerprint == fingerprint)
    }

    async fn health(&self) -> Result<BTreeMap<u64, Health>> {
        let running = self.current().await?;
        if !Self::is_leader(&running) {
            let leader = running.raft.metrics().borrow_watched().current_leader;
            if leader.is_some_and(|leader| !self.down(leader))
                && let Ok(health) = self.forward(&running, "/forward/health", &()).await
            {
                return Ok(health);
            }
            let membership = running
                .raft
                .metrics()
                .borrow_watched()
                .membership_config
                .clone();
            return Ok(membership
                .membership()
                .nodes()
                .map(|(id, _)| {
                    let health = if *id == running.identity.node || self.alive(*id) {
                        Health::Up
                    } else if self.down(*id) {
                        Health::Down
                    } else {
                        Health::Unknown
                    };
                    (*id, health)
                })
                .collect());
        }
        let metrics = running.raft.metrics().borrow_watched().clone();
        let heartbeats = metrics.heartbeat.clone().unwrap_or_default();
        Ok(metrics
            .membership_config
            .membership()
            .nodes()
            .map(|(id, _)| {
                let health = if *id == running.identity.node {
                    Health::Up
                } else {
                    match heartbeats.get(id) {
                        Some(Some(at)) if at.elapsed() < DOWN_AFTER => Health::Up,
                        _ => Health::Down,
                    }
                };
                (*id, health)
            })
            .collect())
    }

    /// Tells clients when the leader, the members or a server's health changes, none of which are log entries.
    pub async fn keep_telling_health(&self) {
        let mut seen = None;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(running) = self.running.read().await.clone() else {
                continue;
            };
            let metrics = running.raft.metrics().borrow_watched().clone();
            let membership = metrics.membership_config.membership();
            let health = match Self::is_leader(&running) {
                true => self.health().await.ok(),
                false => None,
            };
            let now = (
                metrics.current_leader,
                membership.nodes().map(|(id, _)| *id).collect::<Vec<_>>(),
                membership.voter_ids().collect::<Vec<_>>(),
                health,
            );
            if seen.as_ref() != Some(&now) {
                if seen.is_some() {
                    innos::changes::emit(&["servers", "cluster"]);
                }
                seen = Some(now);
            }
        }
    }

    pub async fn view(&self) -> Result<Option<View>> {
        let Some(running) = self.running.read().await.clone() else {
            return Ok(None);
        };
        let metrics = running.raft.metrics().borrow_watched().clone();
        let health = self.health().await.unwrap_or_default();
        let membership = metrics.membership_config.membership();
        let configs = membership.get_joint_config();
        let voters: BTreeSet<u64> = membership
            .voter_ids()
            .filter(|id| configs.iter().all(|voters| voters.contains(id)))
            .collect();
        let (primary, witnesses) = {
            let shared = running.shared.borrow();
            (shared.primary, shared.witnesses.clone())
        };
        let mut about = self.about().await;
        let disks = self.disks(running.identity.node);
        let mut servers: Vec<ServerView> = membership
            .nodes()
            .map(|(id, member)| (id, member, about.remove(id).unwrap_or_default()))
            .map(|(id, member, facts)| ServerView {
                about: facts.all(),
                empty: facts.empty,
                disk: disks.get(id).copied(),
                set: facts.set,
                id: id.to_string(),
                name: member.name.clone(),
                address: member.address.clone(),
                role: if voters.contains(id) {
                    Role::Voter
                } else {
                    Role::Learner
                },
                health: health.get(id).copied().unwrap_or(Health::Unknown),
                leader: metrics.current_leader == Some(*id) && !self.down(*id),
                me: *id == running.identity.node,
                primary: primary == Some(*id),
                witness: witnesses.contains(id),
            })
            .collect();
        servers.sort_by(|a, b| b.me.cmp(&a.me).then_with(|| a.name.cmp(&b.name)));
        Ok(Some(View {
            id: running.identity.cluster.clone(),
            name: running.shared.borrow().name.clone(),
            servers,
        }))
    }

    pub async fn token(&self) -> Result<String> {
        let running = self.current().await?;
        let secret = running.shared.borrow().secret.clone();
        if secret.is_empty() {
            return Err(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader"));
        }
        self.token_with(&running, secret)
    }

    pub async fn ticket(&self) -> Result<String> {
        let secret = identity::random_secret()?;
        self.write(Command::AddTicket {
            hash: identity::fingerprint(secret.as_bytes()),
            expires: unix_now() + TICKET_LIFE.as_secs(),
            issued: None,
        })
        .await?;
        let running = self.current().await?;
        self.token_with(&running, secret)
    }

    pub async fn add_server(&self, address: &str, code: &str) -> Result<()> {
        let address = setup_address(address)
            .ok_or(AppError::Api(StatusCode::BAD_REQUEST, "invalid_address"))?;
        let token = self.ticket().await?;
        let http = innos::cloud::http_client(None).map_err(AppError::internal)?;
        let request = hyper::Request::post(format!("http://{address}/api/setup/cluster/join"))
            .header(
                hyper::header::AUTHORIZATION,
                format!("Setup {}", code.trim()),
            )
            .header(hyper::header::CONTENT_TYPE, "application/json")
            .body(http_body_util::Full::new(hyper::body::Bytes::from(
                serde_json::json!({ "token": token }).to_string(),
            )))
            .map_err(AppError::internal)?;
        let host = address
            .rsplit_once(':')
            .map_or(address.as_str(), |(host, _)| host)
            .trim_matches(['[', ']']);
        let loopback = host.eq_ignore_ascii_case("localhost")
            || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        let unreachable = || {
            AppError::Api(
                StatusCode::BAD_GATEWAY,
                if loopback {
                    "loopback_address"
                } else {
                    "setup_unreachable"
                },
            )
        };
        let response = tokio::time::timeout(Duration::from_secs(60), http.request(request))
            .await
            .map_err(|_| unreachable())?
            .map_err(|_| unreachable())?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let body = http_body_util::BodyExt::collect(http_body_util::Limited::new(
            response.into_body(),
            64 * 1024,
        ))
        .await
        .map(|b| b.to_bytes())
        .unwrap_or_default();
        let code = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_default();
        Err(match (status, code.as_str()) {
            (_, "wrong_setup_code") => AppError::Api(StatusCode::FORBIDDEN, "wrong_setup_code"),
            (_, "rate_limited") => AppError::Api(StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            (_, "already_in_cluster") => AppError::Api(StatusCode::CONFLICT, "already_in_cluster"),
            (_, "server_unreachable") => {
                AppError::Api(StatusCode::BAD_GATEWAY, "cluster_unreachable")
            }
            (
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::UNAUTHORIZED,
                _,
            ) => AppError::Api(StatusCode::CONFLICT, "already_set_up"),
            _ => AppError::internal(format!("the new server refused with {status} {code}")),
        })
    }

    fn token_with(&self, running: &Running, secret: String) -> Result<String> {
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        let mut addresses: Vec<String> = membership
            .membership()
            .nodes()
            .map(|(_, member)| member.address.clone())
            .collect();
        addresses.dedup();
        Ok(Token {
            ca: running.identity.ca_fingerprint()?,
            secret,
            addresses,
        }
        .encode())
    }

    pub async fn rotate_token(&self) -> Result<String> {
        self.write(Command::SetSecret(identity::random_secret()?))
            .await?;
        let running = self.current().await?;
        let mut shared = running.shared.clone();
        let _ = tokio::time::timeout(Duration::from_secs(5), shared.changed()).await;
        self.token().await
    }

    pub fn in_cluster(&self) -> bool {
        self.dir.join("identity.json").exists()
    }

    pub async fn settled(&self) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        let shared = running.shared.borrow();
        let people = shared
            .rows
            .get("users")
            .is_some_and(|rows| !rows.is_empty());
        shared.cloud.is_some() || (shared.mode.as_deref() == Some("local") && people)
    }

    pub async fn summary(&self) -> Option<Summary> {
        if !self.settled().await {
            return None;
        }
        let running = self.running.read().await.clone()?;
        let shared = running.shared.borrow();
        Some(Summary {
            name: shared.name.clone(),
            home: shared.home.clone(),
        })
    }

    pub async fn folder_view(&self) -> Option<FolderView> {
        let running = self.running.read().await.clone()?;
        let shared = running.shared.borrow().clone();
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        let members = membership
            .membership()
            .nodes()
            .map(|(id, member)| {
                let host = member
                    .address
                    .rsplit_once(':')
                    .map_or(member.address.as_str(), |(host, _)| host)
                    .to_owned();
                (*id, (member.name.clone(), host))
            })
            .collect();
        Some(FolderView {
            me: running.identity.node,
            folders: shared.folders,
            devices: shared.sync_devices,
            members,
        })
    }

    pub async fn set_sync_device(&self, node: u64, device: &str) -> Result<()> {
        self.write(Command::SetSyncDevice {
            node,
            device: device.to_owned(),
        })
        .await
    }

    pub async fn set_folder(&self, id: &str, folder: Option<SharedFolder>) -> Result<()> {
        self.write(Command::SetFolder {
            id: id.to_owned(),
            folder,
        })
        .await
    }

    pub async fn tailscale(&self) -> Option<Option<crate::tailscale::Settings>> {
        let running = self.running.read().await.clone()?;
        let settings = running.shared.borrow().tailscale.clone();
        Some(settings)
    }

    pub async fn tailscale_changed(&self) {
        let Some(running) = self.running.read().await.clone() else {
            return std::future::pending().await;
        };
        let mut shared = running.shared.clone();
        let held = shared.borrow_and_update().tailscale.clone();
        loop {
            if shared.changed().await.is_err() {
                return std::future::pending().await;
            }
            if shared.borrow_and_update().tailscale != held {
                return;
            }
        }
    }

    pub async fn name(&self) -> Option<String> {
        let running = self.running.read().await.clone()?;
        let name = running.shared.borrow().name.clone();
        Some(name).filter(|name| !name.trim().is_empty())
    }

    pub async fn set_tailscale(&self, settings: crate::tailscale::Settings) -> Result<()> {
        self.write(Command::SetTailscale(settings)).await
    }

    pub async fn set_mode(&self, mode: &str) -> Result<()> {
        let running = self.current().await?;
        if running.shared.borrow().mode.as_deref() == Some(mode) {
            return Ok(());
        }
        self.write(Command::SetMode(mode.to_owned())).await
    }

    pub async fn set_home(&self, home: &str) -> Result<()> {
        let running = self.current().await?;
        if running.shared.borrow().home.as_deref() == Some(home) {
            return Ok(());
        }
        self.write(Command::SetHome(home.to_owned())).await
    }

    pub async fn rename(&self, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
        }
        self.write(Command::SetName(name.to_owned())).await
    }

    pub async fn remove(&self, id: u64) -> Result<()> {
        retry(|| self.remove_once(id)).await
    }

    async fn remove_once(&self, id: u64) -> Result<()> {
        let running = self.current().await?;
        if id == running.identity.node {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "cannot_remove_self"));
        }
        self.refuse_if_primary_online(id).await?;
        if !Self::is_leader(&running) {
            return self.forward(&running, "/forward/remove", &id).await;
        }
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        let membership = membership.membership();
        if membership.get_node(&id).is_none() {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "server_not_found"));
        }
        if membership.voter_ids().any(|voter| voter == id) {
            running
                .raft
                .change_membership(ChangeMembers::RemoveVoters(BTreeSet::from([id])), true)
                .await
                .map_err(write_error)?;
        }
        running
            .raft
            .change_membership(ChangeMembers::RemoveNodes(BTreeSet::from([id])), false)
            .await
            .map_err(write_error)?;
        running
            .raft
            .client_write(Command::SetSecret(identity::random_secret()?))
            .await
            .map_err(write_error)?;
        if running.shared.borrow().primary == Some(id) {
            running
                .raft
                .client_write(Command::SetPrimary(None))
                .await
                .map_err(write_error)?;
        }
        if running.shared.borrow().witnesses.contains(&id) {
            running
                .raft
                .client_write(Command::SetWitness {
                    node: id,
                    witness: false,
                })
                .await
                .map_err(write_error)?;
        }
        Ok(())
    }

    async fn promote(&self) -> Result<()> {
        let Some(running) = self.running.read().await.clone() else {
            return Ok(());
        };
        let metrics = running.raft.metrics().borrow_watched().clone();
        if metrics.state != ServerState::Leader {
            self.lost.lock().unwrap().clear();
            return Ok(());
        }
        self.keep_about(&running).await?;
        if self.steer_toward_primary(&running).await? {
            return Ok(());
        }
        let membership = metrics.membership_config.membership();
        let temporary = running.shared.borrow().autoscale.temporary();
        let voters: BTreeSet<u64> = membership.voter_ids().collect();
        let learners: Vec<u64> = membership
            .non_write_voter_ids()
            .filter(|id| !temporary.contains(id))
            .collect();
        let health = self.health().await?;
        let lost = self.note_lost(&voters, &health);
        let last = metrics.last_log_index.unwrap_or_default();
        let replication = metrics.replication.clone().unwrap_or_default();
        let up: BTreeSet<u64> = membership
            .nodes()
            .map(|(id, _)| *id)
            .filter(|id| !temporary.contains(id) && health.get(id) == Some(&Health::Up))
            .collect();
        let witnesses = running.shared.borrow().witnesses.clone();
        let mut ready: Vec<u64> = learners
            .iter()
            .copied()
            .filter(|id| up.contains(id))
            .filter(|id| {
                replication
                    .get(id)
                    .and_then(|matched| matched.as_ref())
                    .is_some_and(|matched| matched.index() + 10 >= last)
            })
            .collect();
        ready.sort_by_key(|id| !witnesses.contains(id));
        if membership.get_joint_config().len() == 1
            && let Some(next) = reshape(&voters, &up, &lost, &ready)
        {
            tracing::warn!(
                lost = ?lost,
                voters = ?next,
                "a voting server has been unreachable too long, so changing who votes"
            );
            running
                .raft
                .change_membership(ChangeMembers::ReplaceAllVoters(next), true)
                .await
                .map_err(write_error)?;
            return Ok(());
        }
        let wanted = voter_target(voters.len() + learners.len());
        let keep = [metrics.current_leader, running.shared.borrow().primary];
        if membership.get_joint_config().len() == 1
            && let Some(next) = trimmed(&voters, &up, &keep, &witnesses, wanted)
        {
            tracing::info!(voters = ?next, "fewer servers are left, so fewer vote");
            running
                .raft
                .change_membership(ChangeMembers::ReplaceAllVoters(next), true)
                .await
                .map_err(write_error)?;
            return Ok(());
        }
        if voters.len() >= wanted || voters.len() + ready.len() < wanted {
            return Ok(());
        }
        let ready: BTreeSet<u64> = ready.into_iter().take(wanted - voters.len()).collect();
        running
            .raft
            .change_membership(ChangeMembers::AddVoterIds(ready), true)
            .await
            .map_err(write_error)?;
        Ok(())
    }

    fn note_lost(&self, voters: &BTreeSet<u64>, health: &BTreeMap<u64, Health>) -> BTreeSet<u64> {
        let mut lost = self.lost.lock().unwrap();
        lost.retain(|id, _| voters.contains(id) && health.get(id) != Some(&Health::Up));
        for id in voters {
            if health.get(id) != Some(&Health::Up) {
                lost.entry(*id).or_insert_with(std::time::Instant::now);
            }
        }
        lost.iter()
            .filter(|(_, since)| since.elapsed() >= LOST_AFTER)
            .map(|(id, _)| *id)
            .collect()
    }

    pub async fn stop(&self) {
        if let Some(running) = self.running.write().await.take() {
            running.halt().await;
        }
    }

    pub async fn recover(self: &Arc<Self>, force: bool) -> Result<()> {
        let _busy = self.busy.lock().await;
        let running = self.current().await?;
        if !force && self.others_answer(&running).await {
            return Err(AppError::Api(StatusCode::CONFLICT, "others_online"));
        }
        drop(running);
        let running = self
            .running
            .write()
            .await
            .take()
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_cluster"))?;
        let mut shared = running.shared.borrow().clone();
        shared.epoch = identity::random_secret()?;
        shared.secret = identity::random_secret()?;
        shared.tickets.clear();
        if shared.primary != Some(running.identity.node) {
            shared.primary = None;
        }
        let identity = running.identity.clone();
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        let me = membership
            .membership()
            .get_node(&identity.node)
            .cloned()
            .unwrap_or_else(|| Member {
                name: host_name(),
                address: self.advertised(None),
                fingerprint: identity.own_fingerprint().unwrap_or_default(),
            });
        running.halt().await;
        drop(running);
        self.set_aside(&["cluster.db", "cluster.db-wal", "cluster.db-shm"])?;
        let running = self.boot(identity).await?;
        running
            .raft
            .initialize(BTreeMap::from([(running.identity.node, me)]))
            .await
            .map_err(AppError::internal)?;
        let mut metrics = running.raft.metrics();
        while metrics.borrow_watched().current_leader != Some(running.identity.node) {
            metrics.changed().await.map_err(AppError::internal)?;
        }
        running
            .raft
            .client_write(Command::Restore(Box::new(shared)))
            .await
            .map_err(write_error)?;
        tracing::warn!("recovered the cluster with only this server");
        Ok(())
    }
}

struct Offers(std::sync::Weak<Cluster>);

impl innos::store::Sharer for Offers {
    fn offer<'a>(
        &'a self,
        tx: Transaction<'static, Sqlite>,
        touched: &'a [rows::Touched],
    ) -> innos::vault::Boxed<'a, Result<Option<Transaction<'static, Sqlite>>>> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(cluster) => cluster.offer(tx, touched).await,
                None => Ok(Some(tx)),
            }
        })
    }
}

fn not_shared_yet() -> AppError {
    AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader")
}

const PATIENCE: Duration = Duration::from_secs(10);

async fn retry<F, Fut>(mut attempt: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let started = std::time::Instant::now();
    loop {
        match attempt().await {
            Err(AppError::Api(_, "no_leader" | "membership_changing" | "server_unreachable"))
                if started.elapsed() < PATIENCE =>
            {
                sleep(Duration::from_millis(300)).await;
            }
            result => return result,
        }
    }
}

async fn keep_cloud(cluster: std::sync::Weak<Cluster>, mut shared: watch::Receiver<Shared>) {
    loop {
        shared.mark_unchanged();
        let Some(strong) = cluster.upgrade() else {
            return;
        };
        if let Err(error) = strong.reconcile().await {
            tracing::warn!(%error, "checking this server's copy of the cluster");
        }
        if let Err(error) = strong.seed_missing().await {
            tracing::warn!(%error, "sharing newly shared tables");
        }
        if let Err(error) = strong.sync_cloud().await {
            tracing::warn!(%error, "keeping the innaticalCloud link in step");
        }
        drop(strong);
        tokio::select! {
            changed = shared.changed() => if changed.is_err() { return },
            () = sleep(Duration::from_secs(5)) => {}
        }
    }
}

async fn keep_gating(cluster: std::sync::Weak<Cluster>) {
    let mut tick = interval(Duration::from_millis(250));
    loop {
        tick.tick().await;
        let Some(cluster) = cluster.upgrade() else {
            return;
        };
        let allowed = cluster.may_hold_tunnel().await;
        cluster.gate.send_if_modified(|now| {
            let changed = *now != allowed;
            *now = allowed;
            changed
        });
    }
}

async fn keep_adopting(
    store: innos::store::Store,
    data_dir: PathBuf,
    mut shared: watch::Receiver<Shared>,
) {
    loop {
        let local = shared.borrow_and_update().mode.as_deref() == Some("local");
        if local && let Ok(innos::store::Mode::Setup) = store.mode().await {
            match store.set_mode(innos::store::Mode::Local).await {
                Ok(()) => {
                    let _ = innos::auth::remove(&data_dir.join("setup-code"));
                    tracing::info!("using the cluster's people, so this server is set up");
                }
                Err(error) => tracing::warn!(%error, "adopting the cluster's mode"),
            }
        }
        if shared.changed().await.is_err() {
            return;
        }
    }
}

const RESEND: Duration = Duration::from_secs(1);
const DRIFT_LASTS: Duration = Duration::from_secs(2);

async fn keep_replicating(
    cluster: std::sync::Weak<Cluster>,
    mut changes: tokio::sync::mpsc::UnboundedReceiver<rows::Touched>,
) {
    let mut pending: Vec<rows::Touched> = Vec::new();
    let mut seen = 0;
    let mut failing = false;
    loop {
        let next = if pending.is_empty() {
            changes.recv().await
        } else {
            tokio::select! {
                next = changes.recv() => next,
                () = sleep(RESEND) => None,
            }
        };
        if next.is_none() && changes.is_closed() {
            return;
        }
        let mut next = next;
        while let Some(touched) = next {
            seen += 1;
            if !pending.contains(&touched) {
                pending.push(touched);
            }
            next = changes.try_recv().ok();
        }
        let Some(cluster) = cluster.upgrade() else {
            return;
        };
        match cluster.send_changes(&pending, seen).await {
            Ok(()) => {
                pending.clear();
                failing = false;
            }
            Err(error) => {
                if !failing {
                    tracing::warn!(%error, "sharing changes with the cluster; trying again until it works");
                }
                failing = true;
            }
        }
    }
}

async fn keep_promoting(cluster: std::sync::Weak<Cluster>) {
    let mut tick = interval(TICK);
    loop {
        tick.tick().await;
        let Some(cluster) = cluster.upgrade() else {
            return;
        };
        if let Err(error) = cluster.claim_witness().await {
            tracing::debug!(%error, "marking this server as a witness");
        }
        if let Err(error) = cluster.promote().await {
            tracing::debug!(%error, "promoting servers");
        }
    }
}

enum Joining<'a> {
    Token(&'a str),
    Secret { address: &'a str, secret: &'a str },
}

async fn request_join_with_secret(
    address: &str,
    secret: &str,
    advertised: impl Fn(Option<IpAddr>) -> String,
) -> Result<Identity> {
    let (tls, verifier) = Pinned::first_seen()?;
    let mut link = Link::new(address, identity::JOIN_NAME, tls);
    let local = link.connect().await?;
    let ca = verifier
        .seen()
        .ok_or_else(|| AppError::internal("the cluster didn't show its certificate"))?;
    let id = identity::random_id()?;
    let request = JoinRequest {
        secret: String::new(),
        proof: Some(identity::proof(secret, "join", &ca, id)),
        id,
        name: host_name(),
        address: advertised(Some(local.ip())),
    };
    let reply: JoinReply = link
        .call("/join", &request, Duration::from_secs(20))
        .await?;
    let proven = reply
        .proof
        .as_deref()
        .is_some_and(|proof| identity::proven(secret, "joined", &ca, id, proof));
    if !proven || reply.identity.ca_fingerprint()? != ca || reply.identity.node != id {
        return Err(AppError::internal("the cluster sent the wrong identity"));
    }
    Ok(reply.identity)
}

pub async fn request_join(
    token: &str,
    advertised: impl Fn(Option<IpAddr>) -> String,
) -> Result<Identity> {
    let token =
        Token::decode(token).ok_or(AppError::Api(StatusCode::BAD_REQUEST, "invalid_token"))?;
    let tls = Pinned::client_config(&token.ca)?;
    let id = identity::random_id()?;
    let mut last = AppError::Api(StatusCode::BAD_GATEWAY, "server_unreachable");
    for address in &token.addresses {
        let mut link = Link::new(address, identity::JOIN_NAME, tls.clone());
        let local = match link.connect().await {
            Ok(local) => local,
            Err(error) => {
                last = error.into();
                continue;
            }
        };
        let request = JoinRequest {
            secret: token.secret.clone(),
            proof: None,
            id,
            name: host_name(),
            address: advertised(Some(local.ip())),
        };
        match link
            .call::<_, JoinReply>("/join", &request, Duration::from_secs(20))
            .await
        {
            Ok(reply)
                if reply.identity.ca_fingerprint()? == token.ca && reply.identity.node == id =>
            {
                return Ok(reply.identity);
            }
            Ok(_) => return Err(AppError::internal("the cluster sent the wrong identity")),
            Err(error) => {
                last = error.into();
                if matches!(last, AppError::Api(StatusCode::FORBIDDEN, _)) {
                    return Err(last);
                }
            }
        }
        sleep(Duration::from_millis(200)).await;
    }
    Err(last)
}

#[cfg(test)]
mod tests {

    #[test]
    fn columns_the_cluster_lacks_are_in_step() {
        use rows::Cell;
        let row = |cells: &[(&str, Cell)]| {
            Arc::new(
                cells
                    .iter()
                    .map(|(c, v)| (c.to_string(), v.clone()))
                    .collect::<rows::Row>(),
            )
        };
        let table = |rows: Vec<(String, Arc<rows::Row>)>| {
            rows::Rows::from([("t".to_owned(), Arc::new(rows.into_iter().collect()))])
        };
        let shared = table(vec![("1".to_owned(), row(&[("hour", Cell::Int(3))]))]);
        let newer = table(vec![(
            "1".to_owned(),
            row(&[("hour", Cell::Int(3)), ("copies", Cell::Int(2))]),
        )]);
        let changed = table(vec![("1".to_owned(), row(&[("hour", Cell::Int(4))]))]);
        assert!(rows::drift(&shared, &newer).is_empty());
        assert_eq!(rows::drift(&shared, &changed).len(), 1);
        assert_eq!(rows::drift(&shared, &table(Vec::new())).len(), 1);
        assert_eq!(rows::drift(&table(Vec::new()), &shared)[0].change.row, None);
    }
    use super::*;

    #[test]
    fn setup_addresses_get_the_setup_port() {
        let cases = [
            ("192.168.1.20", Some("192.168.1.20:8090")),
            (" http://tower.local:8091/ ", Some("tower.local:8091")),
            ("server-2", Some("server-2:8090")),
            ("fd00::2", Some("[fd00::2]:8090")),
            ("[fd00::2]:9000", Some("[fd00::2]:9000")),
            ("", None),
            ("evil.com/path", None),
            ("a b", None),
        ];
        for (input, want) in cases {
            assert_eq!(setup_address(input).as_deref(), want, "{input}");
        }
    }

    #[test]
    fn lost_voters_give_way_only_while_a_majority_is_up() {
        let set = |ids: &[u64]| ids.iter().copied().collect::<BTreeSet<u64>>();
        assert_eq!(
            reshape(&set(&[1, 2, 3]), &set(&[1, 2, 4]), &set(&[3]), &[4]),
            Some(set(&[1, 2, 4])),
            "a caught-up learner takes the lost voter's place"
        );
        assert_eq!(
            reshape(&set(&[1, 2, 3]), &set(&[1, 2, 4]), &set(&[]), &[4]),
            None,
            "nothing changes before a voter counts as lost"
        );
        assert_eq!(
            reshape(&set(&[1, 2, 3]), &set(&[1, 4]), &set(&[2, 3]), &[4]),
            None,
            "a minority can't change who votes"
        );
        assert_eq!(
            reshape(&set(&[1, 2, 3]), &set(&[1, 2]), &set(&[3]), &[]),
            None,
            "three servers with one gone keep three voters"
        );
        assert_eq!(
            reshape(&set(&[1, 2, 3, 4, 5]), &set(&[1, 2, 3]), &set(&[4, 5]), &[]),
            Some(set(&[1, 2, 3, 5]))
        );
        assert_eq!(
            reshape(&set(&[1, 2, 3, 5]), &set(&[1, 2, 3]), &set(&[5]), &[]),
            Some(set(&[1, 2, 3]))
        );
        assert_eq!(
            reshape(&set(&[1, 2, 3, 4, 5]), &set(&[1, 2, 3, 4]), &set(&[5]), &[]),
            None,
            "five voters with one gone still survive another loss"
        );
    }

    #[test]
    fn a_smaller_cluster_keeps_fewer_voters() {
        let set = |ids: &[u64]| ids.iter().copied().collect::<BTreeSet<u64>>();
        let keep = [Some(2), Some(3)];
        assert_eq!(
            trimmed(&set(&[1, 2]), &set(&[1, 2]), &keep, &set(&[1]), 1),
            Some(set(&[2])),
            "with two voters, losing either would stop the cluster"
        );
        assert_eq!(
            trimmed(&set(&[1, 2, 3, 4]), &set(&[1, 2, 3, 4]), &keep, &set(&[4]), 3),
            Some(set(&[2, 3, 4]))
        );
        assert_eq!(trimmed(&set(&[1, 2]), &set(&[2]), &keep, &set(&[]), 1), None);
        assert_eq!(trimmed(&set(&[1, 2, 3]), &set(&[1, 2, 3]), &keep, &set(&[]), 3), None);
    }

    #[test]
    fn leaving_needs_most_peers_to_refuse() {
        assert!(peers::removed(2, 0, 2));
        assert!(peers::removed(1, 0, 1));
        assert!(!peers::removed(1, 0, 2), "one stale peer isn't enough");
        assert!(!peers::removed(2, 1, 3), "someone still counts this server");
        assert!(!peers::removed(0, 0, 2));
    }

    #[test]
    fn snapshots_survive_the_trip() {
        let vote = openraft::type_config::alias::VoteOf::<Types>::new(3, 7);
        let meta = openraft::type_config::alias::SnapshotMetaOf::<Types>::default();
        let data = vec![0u8, 1, 2, 255];
        let body = net::pack(&vote, &meta, &data).unwrap();
        let (_, back, same) = net::unpack(&body).unwrap();
        assert_eq!(same, data);
        assert_eq!(back, meta);
        assert!(net::unpack(&body[..3]).is_none());
        assert!(net::unpack(&[0, 0, 0xff, 0xff, b'{']).is_none());
    }

    #[test]
    fn voter_counts_stay_odd() {
        assert_eq!(
            (1..=7).map(voter_target).collect::<Vec<_>>(),
            [1, 1, 3, 3, 5, 5, 5]
        );
    }
}
