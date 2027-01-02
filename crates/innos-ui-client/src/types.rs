use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct User {
    pub id: String,
    pub username: String,
    pub role: String,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Status {
    pub mode: String,
    #[serde(default)]
    pub cloud_url: Option<String>,
    #[serde(default)]
    pub setup_required: bool,
    #[serde(default)]
    pub cloud: bool,
    pub user: Option<User>,
    /// What the person may do. Servers from before there were roles don't say.
    #[serde(default)]
    pub reach: Option<Reach>,
    #[serde(default)]
    pub media_key: Option<String>,
    #[serde(default = "yes")]
    pub server: bool,
    #[serde(default)]
    pub edition: Option<String>,
    #[serde(default)]
    pub cluster: Option<ClusterSummary>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct ClusterSummary {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub home: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, Default)]
pub struct Usage {
    pub used: u64,
    pub total: u64,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct System {
    pub version: String,
    pub hostname: Option<String>,
    pub os: Option<String>,
    pub arch: String,
    pub uptime: u64,
    pub cpu_cores: u32,
    pub cpu_percent: f32,
    pub memory: Usage,
    pub disk: Option<Usage>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct SpikeCause {
    pub name: String,
    pub cpu: f32,
    pub app: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Spike {
    pub at: i64,
    pub seconds: u64,
    pub peak: f32,
    pub average: f32,
    pub stolen: f32,
    pub causes: Vec<SpikeCause>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum StatsRange {
    #[default]
    Hour,
    Day,
}

impl StatsRange {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day => "day",
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug)]
pub struct StatsSample {
    pub t: f64,
    pub cpu: f32,
    pub mem: f32,
    #[serde(default)]
    pub swap: f32,
    pub rx: f64,
    pub tx: f64,
    #[serde(default)]
    pub read: f64,
    #[serde(default)]
    pub write: f64,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Cpu {
    pub brand: String,
    pub cores: Vec<f32>,
    pub physical: Option<u32>,
    pub frequency: u64,
    pub load: [f32; 3],
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug)]
pub struct Memory {
    pub used: u64,
    pub available: u64,
    pub total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Disk {
    pub name: String,
    pub mount: String,
    pub fs: String,
    pub kind: String,
    pub used: u64,
    pub total: u64,
    pub read: f64,
    pub write: f64,
    #[serde(default)]
    pub data: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Network {
    pub name: String,
    pub rx: f64,
    pub tx: f64,
    pub total_rx: u64,
    pub total_tx: u64,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Stats {
    pub hostname: Option<String>,
    pub os: Option<String>,
    pub arch: String,
    pub version: String,
    pub uptime: u64,
    pub step: u64,
    pub cpu: Cpu,
    pub memory: Memory,
    pub disks: Vec<Disk>,
    pub networks: Vec<Network>,
    pub history: Vec<StatsSample>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub cpu: f64,
    pub memory: u64,
    pub read: f64,
    pub write: f64,
    pub runtime: u64,
    pub app: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Processes {
    pub processes: Vec<ProcessInfo>,
    pub total: u64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
pub struct LookPrefs {
    #[serde(default)]
    pub accent: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub match_wallpaper: bool,
    #[serde(default)]
    pub wallpaper: String,
    #[serde(default)]
    pub icons: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_pack: Option<WallpaperImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<WallpaperImage>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clock24: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "GreetingPrefs::is_default")]
    pub greeting: GreetingPrefs,
    /// Folders in the Files sidebar, or none for the usual ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favorites: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
pub struct GreetingPrefs {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub custom: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub font: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub size: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub color: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub align: String,
}

impl GreetingPrefs {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
pub struct WallpaperImage {
    #[serde(default)]
    pub server: Option<String>,
    pub path: String,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Update {
    pub version: String,
    pub supported: bool,
    #[serde(default)]
    pub beta: bool,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub dev: bool,
    #[serde(default)]
    pub revoked: bool,
    pub available: Option<String>,
    #[serde(default)]
    pub unreachable: bool,
    pub state: String,
    pub target: Option<String>,
    pub detail: Option<String>,
    #[serde(default)]
    pub progress: Option<f32>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct FleetUpdate {
    pub version: String,
    pub supported: bool,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub dev: bool,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub unreachable: bool,
    #[serde(default)]
    pub available: Option<String>,
    pub servers: Vec<FleetServer>,
    #[serde(default)]
    pub update: Option<FleetProgress>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct FleetServer {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub me: bool,
    #[serde(default)]
    pub witness: bool,
    #[serde(default)]
    pub version: Option<String>,
    pub status: String,
    #[serde(default)]
    pub updated_at: Option<i64>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct FleetProgress {
    pub version: String,
    pub started: u64,
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default)]
    pub problem: Option<String>,
    #[serde(default)]
    pub finished: Option<u64>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct EditionState {
    pub edition: String,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug)]
pub struct DiskEncryption {
    pub encrypted: bool,
    pub replaceable: bool,
    #[serde(default)]
    pub password: bool,
    /// Someone unlocked the disk with the recovery key, and it hasn't been replaced since.
    #[serde(default)]
    pub used: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct NextRecoveryKey {
    pub id: String,
    pub key: String,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Cluster {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub servers: Vec<ClusterServer>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct ClusterServer {
    pub id: String,
    pub name: String,
    pub address: String,
    pub role: String,
    pub health: String,
    #[serde(default)]
    pub leader: bool,
    #[serde(default)]
    pub me: bool,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub witness: bool,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(flatten)]
    pub about: ServerLabels,
    /// The part of `about` that people chose. The server says the rest itself.
    #[serde(default)]
    pub set: ServerLabels,
    /// Whether its services are moved to the other servers.
    #[serde(default)]
    pub empty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<DiskSpace>,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq)]
pub struct DiskSpace {
    pub free: u64,
    pub total: u64,
}

impl DiskSpace {
    pub fn used_percent(&self) -> u64 {
        match self.total {
            0 => 0,
            total => ((total.saturating_sub(self.free)) as f64 / total as f64 * 100.).round() as u64,
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Emptying {
    pub empty: bool,
    pub staying: Vec<Staying>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Staying {
    pub service: String,
    pub moving: bool,
    pub why: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct ServerLabels {
    #[serde(default)]
    pub zone: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct ClusterToken {
    pub token: String,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct ClusterState {
    pub cluster: Option<Cluster>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Link {
    pub account_email: String,
    pub address: String,
    pub linked_at: i64,
    #[serde(default)]
    pub access: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct InnaticalIdLink {
    pub linked: bool,
    pub cloud: bool,
    #[serde(default)]
    pub email: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct SignedInDevice {
    pub id: String,
    pub device: Option<String>,
    pub created_at: Option<i64>,
    pub seen_at: Option<i64>,
    pub current: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct Tailscale {
    #[serde(default)]
    pub on: bool,
    #[serde(default)]
    pub phase: String,
    pub login_url: Option<String>,
    pub ip: Option<String>,
    pub name: Option<String>,
    #[serde(default)]
    pub https: bool,
    #[serde(default)]
    pub services: Vec<TailnetService>,
    #[serde(default)]
    pub panel: Option<TailnetService>,
    pub problem: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct TailnetService {
    pub service: String,
    pub port: Option<u16>,
    pub host: Option<String>,
    pub login_url: Option<String>,
    pub state: String,
    pub problem: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Remote {
    #[serde(default)]
    pub tunnel: Option<String>,
    pub link: Option<Link>,
    #[serde(default)]
    pub pairing: Option<Pairing>,
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub cluster: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct PairingAccount {
    pub id: String,
    pub email: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Pairing {
    pub code: String,
    pub url: String,
    pub status: String,
    #[serde(default)]
    pub account: Option<PairingAccount>,
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct InnaticalAccount {
    pub name: String,
    pub email: String,
    #[serde(default)]
    pub picture: Option<String>,
    pub signed_in_at: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct CloudSignIn {
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub expires_at: i64,
    pub status: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct CloudAccount {
    #[serde(default)]
    pub account: Option<InnaticalAccount>,
    #[serde(default)]
    pub sign_in: Option<CloudSignIn>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub role: String,
    pub account: Option<String>,
    #[serde(default)]
    pub owner: bool,
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub me: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct People {
    #[serde(default)]
    pub cloud: bool,
    pub people: Vec<Person>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(untagged)]
pub enum NewPerson {
    Local {
        role: String,
        username: String,
        password: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        confirm: Option<String>,
    },
    Cloud {
        role: String,
        email: String,
        account: String,
    },
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Server {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub me: bool,
    #[serde(default)]
    pub health: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub witness: bool,
}

impl Server {
    pub fn label(&self) -> String {
        match (self.primary, self.witness) {
            (true, _) => format!("{} · Primary", self.name),
            (_, true) => format!("{} · Witness", self.name),
            _ => self.name.clone(),
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Progress {
    pub done: u64,
    pub total: Option<u64>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Job {
    pub name: String,
    pub action: String,
    pub step: String,
    pub done: bool,
    pub error: Option<String>,
    pub detail: Option<String>,
    #[serde(default)]
    pub progress: Option<Progress>,
    #[serde(default)]
    pub started_at: i64,
    #[serde(skip_deserializing)]
    pub server: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Port {
    pub public: Option<u32>,
    pub private: u32,
    pub protocol: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Container {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub ports: Vec<Port>,
    /// Whether it passes its own check for traffic, if it has one.
    #[serde(default)]
    pub ready: Option<bool>,
    /// The part it runs next to, when it isn't a copy of the service itself.
    #[serde(default)]
    pub beside: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Service {
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub containers: Vec<Container>,
    pub port: Option<u32>,
    #[serde(default)]
    pub public: bool,
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub embed: bool,
    #[serde(default)]
    pub screen: Option<String>,
    pub version: Option<String>,
    #[serde(default)]
    pub settings: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub background: bool,
    #[serde(default)]
    pub deployed: bool,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(skip_deserializing)]
    pub server: Option<String>,
    #[serde(skip_deserializing)]
    pub server_name: Option<String>,
}

impl Service {
    pub fn up(&self) -> bool {
        self.status == "running" || self.status == "partial"
    }

    /// Whether it's something people open, rather than part of a stack that Deploy looks after.
    /// Only services from the store have a version.
    pub fn on_home(&self) -> bool {
        !self.background && (!self.deployed || self.version.is_some())
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Named {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Backup {
    pub id: String,
    pub service: String,
    pub kind: String,
    pub created_at: i64,
    pub version: Option<String>,
    pub size: u64,
    #[serde(skip_deserializing)]
    pub servers: Vec<Named>,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq)]
pub struct Schedule {
    pub enabled: bool,
    pub hour: u32,
    #[serde(default, skip_serializing)]
    pub chosen: bool,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq)]
pub struct UpdateSchedule {
    pub enabled: bool,
    #[serde(default = "tuesday")]
    pub days: u8,
    pub hour: u8,
    #[serde(default)]
    pub wait_days: u8,
    #[serde(default = "a_week")]
    pub rolling_wait_days: u8,
    pub security_only: bool,
    #[serde(default)]
    pub security_daily: bool,
    pub reboot: bool,
}

fn tuesday() -> u8 {
    1 << 1
}

fn a_week() -> u8 {
    7
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct SystemUpdates {
    pub schedule: UpdateSchedule,
    #[serde(default)]
    pub cluster: bool,
    #[serde(default)]
    pub servers: Vec<SystemServer>,
    pub rollout: Option<SystemRollout>,
    pub paused: Option<SystemPaused>,
    #[serde(default)]
    pub now: bool,
    #[serde(default)]
    pub in_window: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct SystemServer {
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub me: bool,
    #[serde(default)]
    pub up: bool,
    #[serde(default)]
    pub witness: bool,
    pub report: Option<PackagesReport>,
    #[serde(default)]
    pub outcome: Option<PackagesOutcome>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct PackagesReport {
    pub supported: bool,
    pub distro: Option<String>,
    pub state: String,
    pub pending: Option<PendingPackages>,
    pub result: Option<PackagesOutcome>,
    pub error: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct PendingPackages {
    #[serde(default)]
    pub packages: Vec<PackageUpdate>,
    #[serde(default)]
    pub security_known: bool,
    #[serde(default)]
    pub reboot: bool,
    pub checked_at: i64,
    #[serde(default)]
    pub rolling: bool,
    #[serde(default)]
    pub flagged: Vec<FlaggedPackage>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct FlaggedPackage {
    pub name: String,
    pub version: String,
    pub id: String,
    pub about: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct PackageUpdate {
    pub name: String,
    pub from: Option<String>,
    pub to: String,
    #[serde(default)]
    pub security: bool,
    #[serde(default)]
    pub blocked: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct PackagesOutcome {
    pub at: i64,
    pub ok: bool,
    pub text: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct SystemRollout {
    pub server: String,
    pub stage: String,
    pub since: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct SystemPaused {
    pub reason: String,
    pub at: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Copies {
    pub copies: u32,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct NativeAction {
    pub title: String,
    pub route: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct NativeWidgetDef {
    pub name: String,
    pub title: String,
    #[serde(default)]
    pub sizes: Vec<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct NativeApp {
    #[serde(default)]
    pub actions: Vec<NativeAction>,
    #[serde(default)]
    pub widgets: Vec<NativeWidgetDef>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub icon: Option<String>,
    #[serde(default)]
    pub icon_style: String,
    pub hue: Option<String>,
    #[serde(default)]
    pub builtin: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DevToken {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<Grant>,
}

/// What someone may do, for the whole cluster and for single projects.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct Reach {
    #[serde(default)]
    pub everywhere: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub projects: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
}

impl Reach {
    pub fn may(&self, permission: &str) -> bool {
        self.everywhere.contains(permission)
    }

    pub fn may_in(&self, permission: &str, project: Option<&str>) -> bool {
        self.may(permission)
            || project
                .and_then(|project| self.projects.get(project))
                .is_some_and(|given| given.contains(permission))
    }

    pub fn may_somewhere(&self, permission: &str) -> bool {
        self.may(permission) || self.projects.values().any(|given| given.contains(permission))
    }
}

/// A role someone has, for the whole cluster or one project.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Grant {
    pub role: String,
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Role {
    pub name: String,
    pub permissions: Vec<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub built_in: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Permission {
    pub name: String,
    pub per_project: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Roles {
    pub roles: Vec<Role>,
    pub permissions: Vec<Permission>,
    /// The roles people have, by the name they're listed with, in lowercase.
    #[serde(default)]
    pub people: std::collections::BTreeMap<String, Vec<Grant>>,
    #[serde(default)]
    pub organization: Option<Organization>,
}

/// The innaticalCloud organization a server belongs to.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Organization {
    pub name: String,
    pub roles: Vec<OrganizationRole>,
    /// The ids of the organization roles people have, by the name they're listed with, in lowercase.
    #[serde(default)]
    pub people: std::collections::BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct OrganizationRole {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub everyone: bool,
    #[serde(default)]
    pub grants: Vec<Grant>,
}

impl Roles {
    /// The organization roles that give someone something here.
    pub fn through(&self, person: &str) -> Vec<&OrganizationRole> {
        let Some(organization) = &self.organization else {
            return Vec::new();
        };
        let held = organization.people.get(&person.to_lowercase());
        organization
            .roles
            .iter()
            .filter(|role| !role.grants.is_empty())
            .filter(|role| held.is_some_and(|held| held.contains(&role.id)))
            .collect()
    }

    pub fn of(&self, person: &str) -> &[Grant] {
        self.people
            .get(&person.to_lowercase())
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct AuditEntry {
    pub at: i64,
    pub who: String,
    #[serde(default)]
    pub token: bool,
    pub action: String,
    pub target: String,
    pub result: String,
    pub address: Option<String>,
    #[serde(default)]
    pub server: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct AuditLog {
    pub entries: Vec<AuditEntry>,
    #[serde(default)]
    pub unreachable: Vec<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct NewToken {
    pub token: DevToken,
    pub secret: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Access {
    pub port: Option<u32>,
    pub public: bool,
    pub local: bool,
    pub embed: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct FoundContainer {
    #[serde(default)]
    pub names: Vec<String>,
    pub image: String,
    pub state: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct FoundService {
    pub project: String,
    pub from: String,
    pub name: Option<String>,
    pub problem: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub containers: Vec<FoundContainer>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Found {
    #[serde(default)]
    pub found: Vec<FoundService>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct VaultView {
    pub which: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub members: Option<Vec<String>>,
    #[serde(default)]
    pub deploys: bool,
    pub exists: bool,
    pub unlocked: bool,
    #[serde(default)]
    pub secrets: u64,
    pub recovering: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct NamedVault {
    pub name: String,
    pub title: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct VaultPerson {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub me: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct SecretsStatus {
    pub protection: Option<String>,
    pub holder: Option<String>,
    #[serde(default)]
    pub vaults: Vec<VaultView>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct SecretSummary {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub note: String,
    pub updated_at: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
pub struct Secret {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Url {
    pub url: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct StoreVersion {
    pub version: String,
    pub digest: String,
    pub channel: String,
    pub released: String,
    #[serde(default)]
    pub fresh: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Setting {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub kind: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub choices: Vec<Choice>,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
    #[serde(default)]
    pub once: bool,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct SiteEntries {
    pub cluster: bool,
    pub entry: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct StoreService {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub tagline: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    pub website: Option<String>,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub icon_style: Option<String>,
    pub hue: Option<String>,
    pub compose: String,
    #[serde(default)]
    pub home_network: bool,
    pub web_port: Option<u32>,
    #[serde(default)]
    pub embed: bool,
    #[serde(default)]
    pub screen: Option<String>,
    #[serde(default)]
    pub settings: Vec<Setting>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub open_ports: Vec<u16>,
    #[serde(default)]
    pub versions: Vec<StoreVersion>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Store {
    #[serde(default)]
    pub services: Vec<StoreService>,
    #[serde(default)]
    pub linux: Vec<LinuxApp>,
    #[serde(default)]
    pub linux_discover: Option<LinuxDiscover>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxDiscover {
    pub feature: Option<LinuxFeature>,
    pub categories: std::collections::HashMap<String, LinuxFeature>,
    pub spotlights: Vec<LinuxSpotlight>,
    pub collections: Vec<LinuxCollection>,
    pub start: Vec<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxFeature {
    pub flatpak: String,
    pub kicker: String,
    pub headline: String,
    pub blurb: String,
    pub screenshot: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxSpotlight {
    pub flatpak: String,
    pub kicker: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxCollection {
    pub title: String,
    pub flatpaks: Vec<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxApp {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub category: String,
    pub developer: Option<String>,
    pub icon: Option<String>,
    pub art: Option<LinuxArt>,
    /// The colors behind its icon, top and bottom.
    pub background: Option<[String; 2]>,
    pub verified: bool,
    pub arches: Vec<String>,
    pub download: Option<LinuxDownload>,
}

/// Set for an app that comes straight from its developer instead of Flathub.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxDownload {
    pub version: String,
    pub publisher: String,
}

/// Our own drawing of an app's icon: the whole tile, and just its symbol for the accent color.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxArt {
    pub tile: String,
    pub glyph: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxFound {
    pub apps: Vec<LinuxApp>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxInstalled {
    pub id: String,
    pub name: String,
    pub version: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxBusy {
    pub id: String,
    pub action: String,
    pub error: Option<String>,
    pub progress: Option<f32>,
    pub paused: bool,
    pub name: Option<String>,
    pub icon: Option<String>,
    pub download: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxStatus {
    pub available: bool,
    pub arch: Option<String>,
    pub installed: Vec<LinuxInstalled>,
    pub busy: Vec<LinuxBusy>,
    pub updates: Vec<LinuxUpdate>,
    pub checking: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxUpdate {
    pub id: String,
    pub version: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinuxDetail {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub description: String,
    pub developer: Option<String>,
    pub website: Option<String>,
    pub help: Option<String>,
    pub license: Option<String>,
    pub icon: Option<String>,
    pub verified: bool,
    pub download_size: Option<u64>,
    pub installed_size: Option<u64>,
    pub screenshots: Vec<String>,
    pub download: Option<LinuxDownload>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct FileEntry {
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub modified: i64,
    #[serde(default, rename = "type")]
    pub mime: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub locked: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Listing {
    pub path: String,
    pub entries: Vec<FileEntry>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Trashed {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: String,
    #[serde(default)]
    pub size: u64,
    pub deleted_at: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct FilesUsage {
    pub used: u64,
    pub total: u64,
    pub free: u64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct PlaceDisk {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub used: u64,
    #[serde(default)]
    pub total: u64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Places {
    pub home: Option<String>,
    #[serde(default)]
    pub disks: Vec<PlaceDisk>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
pub struct DeployProblem {
    pub service: Option<String>,
    pub message: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct CloudDisk {
    pub name: String,
    pub service: String,
    pub volume: String,
    pub cloud: String,
    pub zone: String,
    /// In gigabytes.
    pub size: u64,
    #[serde(default)]
    pub server: Option<String>,
    pub used: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tried {
    pub steps: Vec<TriedStep>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TriedStep {
    pub what: String,
    pub problem: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DeployStep {
    pub kind: String,
    pub service: String,
    pub text: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DeployNote {
    pub service: String,
    pub text: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
pub struct DeployPlan {
    #[serde(default)]
    pub steps: Vec<DeployStep>,
    #[serde(default)]
    pub notes: Vec<DeployNote>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct PlanReply {
    pub plan: DeployPlan,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DeploySource {
    Git {
        url: String,
        branch: String,
        path: String,
        access: String,
        commit: Option<String>,
        applied_at: Option<i64>,
    },
    Upload {
        name: String,
        applied_at: Option<i64>,
        by: Option<String>,
    },
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DeployedServer {
    pub id: String,
    pub name: String,
    pub up: bool,
    pub status: Option<String>,
    pub version: Option<String>,
    pub revision: Option<String>,
    #[serde(default)]
    pub temporary: bool,
    #[serde(default)]
    pub running: Option<u32>,
}

impl DeployedServer {
    pub fn copies_running(&self) -> u32 {
        match self.up {
            true => self
                .running
                .unwrap_or_else(|| u32::from(self.status.as_deref() == Some("running"))),
            false => 0,
        }
    }
}

impl DeployedItem {
    /// `shop/api` for a project with names of its own, and the plain name for everything else.
    pub fn label(&self) -> String {
        match (&self.project, &self.short) {
            (Some(project), Some(short)) if *short != self.name => format!("{project}/{short}"),
            _ => self.name.clone(),
        }
    }

    pub fn copies_running(&self) -> u32 {
        let running: u32 = self.servers.iter().map(DeployedServer::copies_running).sum();
        running.min(self.copies)
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Writer {
    pub server: String,
    pub since: i64,
    pub took_over_from: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DeployedDatabase {
    pub engine: String,
    pub version: String,
    pub port: u32,
    pub address: String,
    #[serde(default)]
    pub pool: Option<String>,
    #[serde(default)]
    pub reads: Option<String>,
    #[serde(default)]
    pub used_by: Vec<String>,
    pub writer: Option<Writer>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Inside {
    pub name: String,
    pub size: u64,
    pub owner: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DatabaseStats {
    pub size: u64,
    pub connections: u64,
    pub max_connections: Option<u64>,
    pub operations: u64,
    pub hits: u64,
    pub misses: u64,
    pub memory: Option<u64>,
    pub max_memory: Option<u64>,
    pub keys: Option<u64>,
    #[serde(default)]
    pub inside: Vec<Inside>,
    #[serde(default)]
    pub standby: bool,
    #[serde(default)]
    pub following: bool,
    pub lag: Option<f64>,
    #[serde(default)]
    pub standbys: u64,
    #[serde(default)]
    pub fenced: bool,
    #[serde(default)]
    pub archive_failing: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DatabaseReading {
    pub engine: String,
    pub version: String,
    pub stats: DatabaseStats,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DatabaseAnswer {
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub rows: Vec<Vec<Option<String>>>,
    #[serde(default)]
    pub truncated: bool,
    pub error: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DatabaseTable {
    pub name: String,
    pub rows: Option<u64>,
    pub size: Option<u64>,
    pub kind: Option<String>,
    pub expires_in: Option<i64>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct RewindWindow {
    pub from: i64,
    pub to: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Connection {
    pub url: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DeployedItem {
    pub name: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub short: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub database: Option<DeployedDatabase>,
    #[serde(default)]
    pub databases: Vec<String>,
    /// The other services it connects to.
    #[serde(default)]
    pub uses: Vec<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub on: String,
    #[serde(default)]
    pub copies: u32,
    #[serde(default)]
    pub every: bool,
    #[serde(default)]
    pub scale: Option<Scale>,
    #[serde(default)]
    pub priority: String,
    #[serde(default)]
    pub secrets: Vec<String>,
    #[serde(default)]
    pub heal_after: Option<i64>,
    #[serde(default)]
    pub moving_now: bool,
    #[serde(default)]
    pub ports: Vec<u32>,
    #[serde(default)]
    pub udp: Vec<u32>,
    #[serde(default)]
    pub servers: Vec<DeployedServer>,
    #[serde(default)]
    pub tunnel: Option<DeployedTunnel>,
    #[serde(default)]
    pub rollout: Option<Rollout>,
    #[serde(default)]
    pub next_of: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Rollout {
    pub phase: String,
    pub step: u32,
    pub steps: u32,
    #[serde(default)]
    pub share: Option<u32>,
    #[serde(default)]
    pub since: Option<i64>,
    pub wait: i64,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DeployedTunnel {
    pub secret: String,
    #[serde(default)]
    pub problem: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Scale {
    pub min: u32,
    pub max: u32,
    pub cpu: Option<u32>,
    pub memory: Option<u32>,
    #[serde(default)]
    pub requests: Option<u32>,
    #[serde(default)]
    pub metric: Option<ScaleMetric>,
    #[serde(default)]
    pub idle: Option<u64>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct ScaleMetric {
    pub name: String,
    pub target: u32,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq)]
pub struct Scaled {
    pub from: u32,
    pub to: u32,
    pub at: i64,
    pub usage: ScaledUsage,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq)]
pub struct ScaledUsage {
    pub cpu: f64,
    pub memory: f64,
    #[serde(default)]
    pub requests: Option<f64>,
    #[serde(default)]
    pub metric: Option<f64>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Autoscale {
    pub cloud: Option<String>,
    #[serde(default)]
    pub secrets: Option<Vec<String>>,
    pub min: Option<u32>,
    pub max: Option<u32>,
    pub idle_after: Option<i64>,
    #[serde(default)]
    pub servers: Vec<MadeServer>,
    pub problem: Option<String>,
    pub retry_at: Option<i64>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct MadeServer {
    pub name: String,
    pub cloud: String,
    pub node: Option<String>,
    pub created_at: i64,
    pub draining: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DeployOrigin {
    Upload { name: String },
    Git { commit: String },
    Editor,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DeployRelease {
    pub id: i64,
    pub at: i64,
    pub by: String,
    pub origin: DeployOrigin,
    pub title: String,
    pub author: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub changes: Vec<String>,
    pub status: String,
    pub finished_at: Option<i64>,
    pub error: Option<String>,
    pub rollback_of: Option<i64>,
    #[serde(default)]
    pub commit: Option<DeployCommit>,
}

/// The commit in a project's own repository on GitHub that a deploy came from.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DeployCommit {
    pub id: String,
    pub repository: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct VaultedSecret {
    pub name: String,
    pub updated_at: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Need {
    pub name: String,
    pub from: Option<String>,
    #[serde(default)]
    pub vault: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct ServiceVault {
    pub service: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub needs: Vec<Need>,
    #[serde(default)]
    pub own: Vec<VaultedSecret>,
    #[serde(default)]
    pub removed: bool,
    #[serde(default)]
    pub locked: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
pub struct DeployVaults {
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub shared: Vec<VaultedSecret>,
    #[serde(default)]
    pub services: Vec<ServiceVault>,
    #[serde(default)]
    pub projects: Vec<ProjectVault>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct ProjectVault {
    pub project: String,
    #[serde(default)]
    pub own: Vec<VaultedSecret>,
    #[serde(default)]
    pub removed: bool,
    #[serde(default)]
    pub locked: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct TrafficEntry {
    pub id: String,
    pub name: String,
    pub address: String,
    pub up: bool,
    pub entry: bool,
    pub ports: bool,
    pub only: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Certificate {
    pub expires_at: i64,
    pub issued_at: i64,
    /// Whether people brought it themselves, so nothing renews it.
    #[serde(default)]
    pub own: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct TrafficDomain {
    pub domain: String,
    pub service: String,
    #[serde(default)]
    pub ports: Vec<u32>,
    pub certificate: Option<Certificate>,
    #[serde(default)]
    pub through: Option<String>,
    /// Whether the service does its own encryption.
    #[serde(default)]
    pub sealed: bool,
    #[serde(default)]
    pub problem: Option<String>,
    #[serde(default)]
    pub rules: Vec<String>,
}

impl TrafficDomain {
    pub fn host(&self) -> &str {
        self.domain.split('/').next().unwrap_or_default()
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Tunnel {
    pub set_at: i64,
    pub by: String,
}

fn internal_port() -> u32 {
    7180
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Traffic {
    #[serde(default)]
    pub entries: Vec<TrafficEntry>,
    #[serde(default)]
    pub domains: Vec<TrafficDomain>,
    #[serde(default)]
    pub public: Vec<PublicPort>,
    pub tunnel: Option<Tunnel>,
    #[serde(default = "internal_port")]
    pub internal_port: u32,
}

impl Default for Traffic {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            domains: Vec::new(),
            public: Vec::new(),
            tunnel: None,
            internal_port: 7180,
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct PublicPort {
    pub port: u32,
    pub to: u32,
    #[serde(default)]
    pub udp: bool,
    pub service: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Issuing {
    pub state: String,
    pub error: Option<String>,
    pub at: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct GitCheck {
    pub checked_at: i64,
    pub commit: Option<String>,
    pub error: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Activity {
    pub working_on: Option<String>,
    #[serde(default)]
    pub rolling: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub failures: std::collections::BTreeMap<String, String>,
    pub checked_at: Option<i64>,
    pub git: Option<GitCheck>,
    #[serde(default)]
    pub issuing: std::collections::BTreeMap<String, Issuing>,
    #[serde(default)]
    pub scaled: std::collections::BTreeMap<String, Scaled>,
    #[serde(default)]
    pub databases: std::collections::BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Waiting {
    pub commit: String,
    pub title: String,
    pub author: Option<String>,
    pub at: i64,
    #[serde(default)]
    pub plan: DeployPlan,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Deployment {
    pub source: Option<DeploySource>,
    pub file: Option<String>,
    #[serde(default)]
    pub items: Vec<DeployedItem>,
    #[serde(default)]
    pub plan: DeployPlan,
    pub key: Option<String>,
    #[serde(default)]
    pub history: Vec<DeployRelease>,
    #[serde(default)]
    pub waiting: Option<Waiting>,
    #[serde(default)]
    pub held: bool,
    #[serde(default)]
    pub approve: bool,
    #[serde(default)]
    pub vaults: DeployVaults,
    #[serde(default)]
    pub traffic: Traffic,
    #[serde(default)]
    pub activity: Option<Activity>,
    #[serde(default)]
    pub autoscale: Option<Autoscale>,
    #[serde(default)]
    pub logs: Option<KeptLogs>,
    #[serde(default)]
    pub projects: std::collections::BTreeMap<String, DeployedProject>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct DeployedProject {
    #[serde(default)]
    pub names: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub limits: Vec<String>,
}

impl Deployment {
    /// The full name of `shop/api`, which is how people write a project's own service.
    pub fn meant(&self, written: &str) -> Option<String> {
        let (project, name) = written.split_once('/')?;
        let names = &self.projects.get(project)?.names;
        let full = format!("{project}-{name}");
        [full.as_str(), name].into_iter().find(|name| names.contains(*name)).map(str::to_owned)
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct KeptLogs {
    pub hours: u32,
    #[serde(default)]
    pub to: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct EntryStatus {
    pub entry: bool,
    pub listening: bool,
    pub problem: Option<String>,
    pub tunnel: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct LogLine {
    pub container: String,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub server_name: String,
    pub at: String,
    pub text: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct ContainerStats {
    pub service: String,
    pub state: String,
    pub status: String,
    pub cpu_percent: Option<f64>,
    pub memory_bytes: Option<u64>,
    pub memory_limit: Option<u64>,
    pub restarts: Option<u64>,
}

/// Requests a second that went through one server to a service, and how many of them failed.
#[derive(Deserialize, Serialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct ServiceLoad {
    pub requests: f64,
    #[serde(default)]
    pub failed: f64,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct DeployedJobs {
    #[serde(default)]
    pub jobs: Vec<DeployedJob>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DeployedJob {
    pub name: String,
    #[serde(default)]
    pub deployed: bool,
    #[serde(default)]
    pub schedule: Option<String>,
    #[serde(default)]
    pub next: Option<i64>,
    #[serde(default)]
    pub before: Option<Vec<String>>,
    /// The latest first.
    #[serde(default)]
    pub runs: Vec<JobRun>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct JobRun {
    pub id: String,
    pub fired_at: i64,
    #[serde(default)]
    pub finished_at: Option<i64>,
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct DeployKey {
    pub key: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
pub enum UiIcon {
    Symbol { symbol: String },
    Image { image: String },
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct UiMenuItem {
    pub label: String,
    pub icon: Option<UiIcon>,
    pub action: String,
    #[serde(default)]
    pub tone: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct UiChoice {
    pub value: String,
    pub label: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum FieldKind {
    Text,
    Multiline,
    Email,
    Url,
    Password,
    Switch,
    Number { min: Option<f64>, max: Option<f64> },
    Choice { choices: Vec<UiChoice> },
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum UiNode {
    Stack {
        horizontal: bool,
        gap: String,
        children: Vec<usize>,
    },
    Heading {
        text: String,
    },
    Text {
        text: String,
        tone: String,
        size: String,
        strong: bool,
    },
    Markdown {
        text: String,
    },
    Button {
        label: String,
        icon: Option<UiIcon>,
        icon_only: bool,
        action: String,
        tone: String,
        disabled: bool,
        shortcut: Option<String>,
        #[serde(default)]
        menu: Vec<UiMenuItem>,
    },
    Row {
        title: String,
        detail: Option<String>,
        icon: Option<UiIcon>,
        action: Option<String>,
        selected: bool,
        #[serde(default)]
        trailing: Vec<usize>,
        #[serde(default)]
        menu: Vec<UiMenuItem>,
    },
    Stat {
        label: String,
        value: String,
        fraction: Option<f64>,
    },
    Gauge {
        label: String,
        detail: Option<String>,
        fraction: f64,
    },
    Sparkline {
        points: Vec<f64>,
    },
    Image {
        source: String,
        alt: String,
    },
    Empty {
        title: String,
        detail: Option<String>,
        action: Option<usize>,
    },
    Field {
        name: String,
        label: String,
        description: Option<String>,
        kind: FieldKind,
        value: String,
        required: bool,
    },
    Form {
        fields: Vec<usize>,
        submit: usize,
    },
    Editor {
        name: String,
        value: String,
        placeholder: Option<String>,
        action: String,
    },
    Section {
        title: String,
        children: Vec<usize>,
    },
    Search {
        name: String,
        value: String,
        placeholder: Option<String>,
        action: String,
    },
    Split {
        items: usize,
        detail: usize,
        focus: String,
        back: Option<String>,
    },
    Divider,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct UiTree {
    pub title: Option<String>,
    pub nodes: Vec<UiNode>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct SidebarEntry {
    pub label: String,
    pub icon: Option<UiIcon>,
    pub action: String,
    pub current: bool,
    pub count: Option<u64>,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum UiLayout {
    #[default]
    Page,
    Fixed,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
pub struct UiChrome {
    #[serde(default)]
    pub layout: UiLayout,
    pub title_style: Option<String>,
    pub tint: Option<String>,
    pub accent: Option<String>,
    #[serde(default)]
    pub toolbar_start: Vec<usize>,
    #[serde(default)]
    pub toolbar_end: Vec<usize>,
    #[serde(default)]
    pub sidebar: Vec<SidebarEntry>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct NativeWidgetView {
    pub tree: UiTree,
    #[serde(default)]
    pub refresh_seconds: Option<u64>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Default)]
pub struct NativeWidgetReply {
    #[serde(default)]
    pub route: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct NativeScreen {
    pub tree: UiTree,
    #[serde(default)]
    pub chrome: UiChrome,
    pub state: Option<String>,
    pub route: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct MachineTerms {
    pub version: String,
    pub accepted_at: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct Machine {
    #[serde(default)]
    pub timezone: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub keyboard: String,
    #[serde(default)]
    pub timezones: Vec<String>,
    #[serde(default)]
    pub terms: Option<MachineTerms>,
    #[serde(default)]
    pub managed: bool,
}

#[derive(serde::Serialize, Clone, Debug, Default)]
pub struct MachineChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyboard: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terms: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct NetworkStatus {
    #[serde(default)]
    pub managed: bool,
    #[serde(default)]
    pub wifi: Wifi,
    #[serde(default)]
    pub connection: Option<NetworkConnection>,
    #[serde(default)]
    pub wired: Vec<WiredDevice>,
    #[serde(default)]
    pub networks: Vec<WifiNetwork>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct Wifi {
    #[serde(default)]
    pub present: bool,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct NetworkConnection {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct WiredDevice {
    #[serde(default)]
    pub device: String,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct WifiNetwork {
    #[serde(default)]
    pub ssid: String,
    #[serde(default)]
    pub signal: u8,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub known: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct Power {
    #[serde(default)]
    pub batteries: Vec<Battery>,
    #[serde(default)]
    pub on_ac: Option<bool>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct Battery {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub percent: u8,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub seconds_left: Option<u64>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct DesktopPerson {
    pub username: String,
    pub name: String,
    #[serde(default)]
    pub look: Option<LookPrefs>,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupKeep {
    pub hourly: u16,
    pub daily: u16,
    pub weekly: u16,
    pub monthly: u16,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupPolicy {
    pub enabled: bool,
    pub every_hours: u16,
    pub days: u8,
    pub start: u8,
    pub hours: u8,
    pub keep: BackupKeep,
    pub rewind_days: u8,
    pub offsite: bool,
    pub offsite_keep: BackupKeep,
    pub offsite_rewind_days: u8,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct BackupPolicies {
    pub policy: BackupPolicy,
    #[serde(default)]
    pub services: std::collections::BTreeMap<String, BackupPolicy>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct BackupTarget {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub path_style: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct OffsiteStatus {
    #[serde(default)]
    pub uploading: bool,
    pub last_upload: Option<i64>,
    pub last_log: Option<i64>,
    pub last_prune: Option<i64>,
    pub problem: Option<String>,
    #[serde(default)]
    pub waiting: usize,
    #[serde(default)]
    pub recovery: Option<Recovery>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Offsite {
    pub target: Option<BackupTarget>,
    #[serde(default)]
    pub has_access_keys: bool,
    #[serde(default)]
    pub has_backup_key: bool,
    #[serde(default)]
    pub status: OffsiteStatus,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct ConnectBucket {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub access_key: Option<String>,
    pub secret_key: Option<String>,
    pub recovery_key: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Connected {
    pub recovery_key: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct RemoteBackup {
    pub service: String,
    pub id: String,
    pub kind: String,
    pub created_at: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct RemoteService {
    pub service: String,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub backups: Vec<RemoteBackup>,
    pub rewind: Option<RewindWindow>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct RemoteServices {
    #[serde(default)]
    pub services: Vec<RemoteService>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct SavedCluster {
    pub id: String,
    pub at: i64,
    pub name: String,
    #[serde(default)]
    pub servers: Vec<String>,
    #[serde(default)]
    pub services: Vec<String>,
    #[serde(default)]
    pub projects: Vec<String>,
    #[serde(default)]
    pub people: usize,
    #[serde(default)]
    pub mine: bool,
    #[serde(default)]
    pub earlier: Vec<EarlierCopy>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct EarlierCopy {
    pub id: String,
    pub at: i64,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct SavedClusters {
    #[serde(default)]
    pub clusters: Vec<SavedCluster>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct Recovery {
    pub name: String,
    /// `people`, `data`, `deploys`, `stopped` or `done`
    pub step: String,
    pub service: Option<String>,
    #[serde(default)]
    pub done: usize,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub failed: std::collections::BTreeMap<String, String>,
    pub problem: Option<String>,
}

impl Recovery {
    pub fn going(&self) -> bool {
        !matches!(self.step.as_str(), "stopped" | "done")
    }

    pub fn about(&self) -> String {
        match self.step.as_str() {
            "people" => "Bringing back people, roles and secrets.".into(),
            "data" => match &self.service {
                Some(service) => format!("Restoring {service}, {} of {}.", self.done + 1, self.total),
                None => "Restoring data.".into(),
            },
            "deploys" => "Starting its services.".into(),
            "done" => format!("{} is back.", self.name),
            _ => format!("Bringing {} back stopped before anything was deployed.", self.name),
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct LinuxAccount {
    pub name: String,
    #[serde(default)]
    pub full_name: String,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct AccountView {
    pub user: Option<String>,
    #[serde(default)]
    pub accounts: Vec<LinuxAccount>,
    #[serde(default)]
    pub suggested: String,
    #[serde(default)]
    pub has_password: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Alert {
    pub id: String,
    pub key: String,
    pub kind: String,
    pub severity: String,
    pub title: String,
    #[serde(default)]
    pub text: String,
    pub service: Option<String>,
    pub server: Option<String>,
    pub raised_at: i64,
    pub resolved_at: Option<i64>,
    pub dismissed_at: Option<i64>,
    #[serde(default)]
    pub server_id: String,
    #[serde(default)]
    pub server_name: String,
}

impl Alert {
    pub fn active(&self) -> bool {
        self.resolved_at.is_none()
    }

    pub fn event(&self) -> bool {
        self.resolved_at == Some(self.raised_at)
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct Alerts {
    #[serde(default)]
    pub alerts: Vec<Alert>,
    #[serde(default)]
    pub unreachable: Vec<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct AlertWebhook {
    pub url: Option<String>,
    #[serde(default)]
    pub signed: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct WebhookSecret {
    #[serde(default)]
    pub secret: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct Bluetooth {
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub powered: bool,
    #[serde(default)]
    pub devices: Vec<BluetoothDevice>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct BluetoothDevice {
    pub address: String,
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub paired: bool,
    #[serde(default)]
    pub connected: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct TerminalSession {
    pub id: String,
    pub account: String,
    pub started: u64,
    #[serde(default)]
    pub attached: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
pub struct Changes {
    pub epoch: String,
    pub seq: u64,
    #[serde(default)]
    pub areas: Vec<String>,
    #[serde(default)]
    pub reset: bool,
}
