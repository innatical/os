pub mod address;
pub mod api;
mod backups;
pub mod container;
pub mod disks;
mod dns;
pub mod environments;
pub mod gauge;
pub mod git;
pub mod hooks;
pub mod identity;
pub mod jobs;
mod kept;
pub mod limits;
pub mod names;
pub mod outlet;
pub mod plan;
pub mod platforms;
pub mod previews;
pub mod providers;
pub mod reading;
pub mod rollout;
pub mod room;
pub mod run;
pub mod scale;
pub mod shared;
pub mod traces;
pub mod visitors;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    databases::{Database, Engine},
    template,
};

pub use crate::databases::accounts::{Access, Rules};
pub use container::{Container, Copies};
pub use jobs::JobSpec;
pub use reading::Reading;

pub const MAX_COPIES: u16 = 50;
pub const MAX_SCALE: u16 = 500;
/// The limits before, which servers that haven't updated yet still go by.
const OLD_COPIES: u16 = 5;
const OLD_SCALE: u16 = 20;
const DEFAULT_TARGET: u8 = 70;
const SLEEPS_AFTER: Duration = Duration::from_secs(15 * 60);
const SLEEPS_SOONEST: Duration = Duration::from_secs(60);
const SLEEPS_LATEST: Duration = Duration::from_secs(24 * 60 * 60);
const DEFAULT_HEAL: Duration = Duration::from_secs(10 * 60);
const STATELESS_HEAL: Duration = Duration::from_secs(60);
const DATABASE_TAKEOVER: Duration = run::TAKEOVER_MARGIN;
const POSTGRES_DISK: u64 = 10;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spec {
    pub services: BTreeMap<String, ServiceSpec>,
    pub servers: Option<crate::autoscale::Servers>,
    #[serde(default)]
    pub jobs: BTreeMap<String, JobSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub own: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shares: BTreeMap<String, BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub environments: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<crate::logbook::settings::Settings>,
    /// The domain where clouds check the tokens of services.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, providers::Provider>,
    /// What the services of each project may use the API for.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub api: BTreeMap<String, BTreeSet<innos::roles::Permission>>,
    /// The folders on file servers that each project may use.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub storage: BTreeMap<String, BTreeSet<shared::Folder>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub most: BTreeMap<String, limits::Most>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previews: Option<previews::Previews>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traces: Option<traces::Traces>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub webhooks: BTreeMap<String, hooks::Webhook>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub checks: BTreeMap<String, hooks::Check>,
    #[serde(skip)]
    pub rollouts: rollout::Applied,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServiceSpec {
    pub kind: Kind,
    pub source: Source,
    pub version: Option<String>,
    pub on: Placement,
    pub copies: u16,
    pub scale: Option<Scale>,
    pub local: bool,
    pub embed: bool,
    pub settings: BTreeMap<String, String>,
    pub heal_after: Option<Duration>,
    pub group: Option<String>,
    pub secrets: Vec<String>,
    pub domains: Vec<String>,
    pub database: Option<Database>,
    pub databases: BTreeMap<String, Grant>,
    #[serde(default)]
    pub synchronous: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backups: Option<crate::services::policy::Policy>,
    #[serde(default, skip_serializing_if = "crate::databases::Limits::is_empty")]
    pub limits: crate::databases::Limits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached_by: Option<BTreeSet<String>>,
    #[serde(default)]
    pub tls: bool,
    #[serde(default)]
    pub numbered: bool,
    #[serde(default)]
    pub surge: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub logins: BTreeMap<String, Grant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns: Option<String>,
    /// Where its DNS records are, if that isn't Cloudflare.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_at: Option<crate::zones::At>,
    /// The secret with its own certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<room::Needs>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub disks: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default)]
    pub h2c: bool,
    /// Whether it does its own encryption, so entries pass its connections on as they are.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sealed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public: Vec<crate::public::PublicPort>,
    #[serde(default)]
    pub every: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reaches: Option<crate::outside::Reaches>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout: Option<rollout::Rollout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<api::ApiAccess>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visitors: Option<visitors::Visitors>,
    #[serde(default, skip_serializing_if = "room::Priority::is_normal")]
    pub priority: room::Priority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reload: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scale {
    pub min: u16,
    pub max: u16,
    pub cpu: Option<u8>,
    pub memory: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<gauge::Gauge>,
    /// Seconds without any use until the last copy stops, when min is 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub database: String,
    pub access: Access,
    #[serde(default, skip_serializing_if = "Rules::is_empty")]
    pub rules: Rules,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Shown,
    Background,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Source {
    Store(String),
    Container(Box<Container>),
    Database,
}

impl ServiceSpec {
    pub fn running(&self) -> usize {
        usize::from(self.copies)
    }

    pub fn stacks(&self) -> bool {
        !self.every && (self.stateless() || self.stacked_before())
    }

    pub fn allowed_on(&self, server: &plan::Server) -> bool {
        match (&self.on, self.every) {
            (Placement::Any, true) => !server.witness,
            (Placement::Labels(wanted), true) => !server.witness && server.about.matches(wanted),
            _ => self.on.allows(server),
        }
    }

    pub fn stacked_before(&self) -> bool {
        self.numbered
            && self
                .container()
                .is_some_and(|c| c.port.is_none() && c.ports.is_empty())
    }

    pub fn needs_stacking(&self) -> bool {
        let crowded = match &self.on {
            Placement::Servers(names) => names.len() < self.running(),
            _ => false,
        };
        let many = !self.numbered && self.scale.is_none() && self.copies > OLD_COPIES;
        self.stacks() && !self.stacked_before() && (many || crowded)
    }

    pub fn past_old_limits(&self) -> bool {
        let most = if self.stacks() || self.numbered { OLD_SCALE } else { OLD_COPIES };
        self.scale.as_ref().map_or(self.copies, |scale| scale.max) > most
    }

    pub fn room(&self) -> room::Room {
        let container = self.container();
        let room = self.needs.unwrap_or_default().or(
            container.and_then(Container::memory_for_all).or(self.limits.memory),
            container.and_then(Container::cpus_for_all).or(self.limits.cpus),
        );
        room::Room { gpus: container.map_or(0, |c| c.gpus), ..room }
    }

    pub fn stateless(&self) -> bool {
        self.container().is_some_and(|c| c.volumes.is_empty())
    }

    pub fn container(&self) -> Option<&Container> {
        match &self.source {
            Source::Container(container) => Some(container),
            _ => None,
        }
    }

    pub fn from_repo(&self) -> bool {
        self.container().is_some_and(Container::from_repo)
    }

    pub fn port(&self) -> Option<u16> {
        self.container().and_then(|c| c.port)
    }
}

impl Spec {
    pub fn project_of(&self, name: &str) -> Option<&str> {
        self.projects
            .iter()
            .find(|(_, members)| members.contains(name))
            .map(|(project, _)| project.as_str())
    }

    pub fn lookup<'a>(&'a self, name: &'a str) -> crate::vaults::Lookup<'a> {
        let database = self
            .services
            .get(name)
            .is_some_and(|s| s.database.is_some());
        let project = (!database).then(|| self.project_of(name)).flatten();
        crate::vaults::Lookup {
            service: name,
            project,
            preview: project.and_then(|project| Some(self.preview_of(project)?.vault)),
            from: match self.rollouts.from.get(name) {
                Some(service) => Some(service),
                None => self.jobs.get(name).and_then(|job| job.from.as_deref()),
            },
        }
    }

    pub fn users(&self) -> impl Iterator<Item = (&String, &[String], &BTreeMap<String, Grant>)> {
        self.services
            .iter()
            .map(|(name, s)| (name, s.secrets.as_slice(), &s.databases))
            .chain(
                self.jobs
                    .iter()
                    .map(|(name, j)| (name, j.secrets.as_slice(), &j.databases)),
            )
    }

    pub fn reachers(&self, target: &str) -> Option<BTreeSet<String>> {
        let service = self.services.get(target)?;
        if service.database.is_some() {
            return Some(
                self.users()
                    .filter(|(_, _, databases)| databases.contains_key(target))
                    .map(|(name, _, _)| name.clone())
                    .collect(),
            );
        }
        service.reached_by.clone()
    }

    pub fn may_reach(&self, from: &str, target: &str) -> bool {
        let (reaches, databases) = match (self.services.get(from), self.jobs.get(from)) {
            (Some(service), _) => (&service.reaches, &service.databases),
            (None, Some(job)) => (&job.reaches, &job.databases),
            (None, None) => return true,
        };
        from == target
            || databases.contains_key(target)
            || reaches.as_ref().is_none_or(|r| r.services.contains(target))
    }

    pub fn networked(&self) -> impl Iterator<Item = (&String, bool)> {
        let services = self
            .services
            .iter()
            .map(|(name, s)| (name, s.container().is_some_and(|c| c.cut)));
        services.chain(self.jobs.iter().map(|(name, job)| (name, job.container.cut)))
    }

    pub fn scaled(mut self, counts: &BTreeMap<String, u16>) -> Self {
        for (name, service) in &mut self.services {
            if let Some(scale) = &service.scale {
                let count = counts.get(name).copied().unwrap_or(scale.min.max(1));
                service.copies = count.clamp(scale.min, scale.max);
            }
        }
        self
    }

    pub fn group(&self, name: &str) -> Option<String> {
        self.services.get(name)?.group.clone()
    }

    pub fn logins(&self, server: &str) -> BTreeMap<String, Grant> {
        let sql = self
            .services
            .get(server)
            .and_then(|db| db.database.as_ref())
            .is_some_and(|db| db.engine != Engine::Redis);
        let own = self
            .services
            .get(server)
            .into_iter()
            .flat_map(|db| db.logins.clone());
        self.users()
            .filter(|_| sql)
            .filter_map(|(name, _, databases)| Some((name.clone(), databases.get(server)?.clone())))
            .chain(own.filter(|_| sql))
            .collect()
    }

    pub fn routes(&self) -> BTreeMap<String, String> {
        self.services
            .iter()
            .flat_map(|(name, service)| service.domains.iter().map(|d| (d.clone(), name.clone())))
            .collect()
    }

    pub fn uses_host(&self, host: &str) -> bool {
        self.on_host(host).next().is_some()
    }

    fn on_host<'a>(&'a self, host: &'a str) -> impl Iterator<Item = (&'a String, &'a ServiceSpec)> {
        self.services
            .iter()
            .filter(move |(_, s)| s.domains.iter().any(|d| address::host(d) == host))
    }

    pub fn dns_for<'a>(&'a self, host: &'a str) -> Option<(&'a str, &'a str)> {
        self.on_host(host)
            .find_map(|(name, service)| Some((name.as_str(), service.dns.as_deref()?)))
    }

    pub fn brings_certificate(&self, host: &str) -> bool {
        self.on_host(host).any(|(_, service)| service.certificate.is_some())
    }

    pub fn is_sealed(&self, host: &str) -> bool {
        self.on_host(host).any(|(_, service)| service.sealed)
    }

    pub fn tunnel_for<'a>(&'a self, host: &'a str) -> Option<&'a str> {
        self.on_host(host)
            .find(|(_, service)| service.tunnel.is_some())
            .map(|(name, _)| name.as_str())
    }

    pub fn read_clashes(&self, deployed: &BTreeSet<String>) -> Vec<Problem> {
        self.services
            .iter()
            .filter(|(_, service)| {
                service.database.as_ref().is_some_and(|db| db.engine == Engine::Postgres)
            })
            .map(|(name, _)| (name, crate::databases::read_name(name)))
            .filter(|(name, read)| {
                self.services.contains_key(read)
                    && !(deployed.contains(*name) && deployed.contains(read))
            })
            .map(|(name, read)| {
                Problem::service(
                    &read,
                    format!("{read} is the address for reading from {name}'s standby. Use another name."),
                )
            })
            .collect()
    }

    fn may_share(&self, project: &str, host: &str) -> bool {
        self.shares
            .get(project)
            .is_some_and(|hosts| hosts.iter().any(|shared| address::covers(shared, host)))
    }

    fn domain_problems(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        let used: Vec<(&str, Option<&str>, &str)> = self
            .services
            .iter()
            .flat_map(|(name, service)| {
                let project = self.project_of(name);
                service
                    .domains
                    .iter()
                    .map(move |domain| (address::host(domain), project, name.as_str()))
            })
            .collect();
        for (host, project, name) in &used {
            let Some(project) = project else {
                continue;
            };
            let covers = |name: &str, pattern: &str, host: &str| match self.services[name].sealed {
                true => address::covers_below(pattern, host),
                false => address::covers(pattern, host),
            };
            let clash = used.iter().find(|(other, owner, by)| {
                *owner != Some(*project) && (covers(by, other, host) || covers(name, host, other))
            });
            if let Some((other, owner, _)) = clash
                && !self.may_share(project, host)
            {
                let owner = owner.map_or("the cluster file".to_owned(), |o| format!("the {o} project"));
                problems.push(Problem::service(
                    name,
                    format!(
                        "{host} overlaps with {other} in {owner}. To let them share it, add shares = [\"{host}\"] to [projects.{project}] in the cluster file."
                    ),
                ));
            }
        }
        let mut published: BTreeMap<&str, (Option<&str>, bool, &str)> = BTreeMap::new();
        for (host, project, name) in &used {
            let service = &self.services[*name];
            for (tunnel, secret) in [(true, &service.tunnel), (false, &service.dns)] {
                let Some(secret) = secret else {
                    continue;
                };
                let way = (*project, tunnel, secret.as_str());
                if *published.entry(*host).or_insert(way) != way {
                    problems.push(Problem::service(
                        name,
                        format!(
                            "{host} can only be published in one way. Set either tunnel or dns for it, in one project."
                        ),
                    ));
                }
            }
        }
        problems
    }

    pub fn from_repo(&self) -> Vec<&str> {
        self.services
            .iter()
            .filter(|(_, service)| service.from_repo())
            .map(|(name, _)| name.as_str())
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Placement {
    Any,
    Primary,
    Servers(Vec<String>),
    Labels(BTreeMap<String, Vec<String>>),
}

impl Placement {
    pub fn describe(&self) -> String {
        match self {
            Placement::Any => "any".to_owned(),
            Placement::Primary => "primary".to_owned(),
            Placement::Servers(names) => names.join(", "),
            Placement::Labels(wanted) => {
                let each = wanted.iter().map(|(key, any)| format!("{key} = {}", any.join(" or ")));
                each.collect::<Vec<_>>().join(", ")
            }
        }
    }

    pub fn allows(&self, server: &plan::Server) -> bool {
        if server.witness {
            return false;
        }
        match self {
            Placement::Any => !server.entry_only && !server.draining,
            Placement::Primary => server.primary,
            Placement::Servers(names) => names
                .iter()
                .any(|n| *n == server.name || *n == server.id.to_string()),
            Placement::Labels(wanted) => {
                !server.entry_only && !server.draining && server.about.matches(wanted)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Problem {
    pub service: Option<String>,
    pub message: String,
}

impl Problem {
    pub(crate) fn file(message: impl Into<String>) -> Self {
        Self {
            service: None,
            message: message.into(),
        }
    }

    fn service(service: &str, message: impl Into<String>) -> Self {
        Self {
            service: Some(service.to_owned()),
            message: message.into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    services: BTreeMap<String, RawService>,
    #[serde(default)]
    databases: BTreeMap<String, RawDatabase>,
    #[serde(default)]
    jobs: BTreeMap<String, jobs::RawJob>,
    servers: Option<crate::autoscale::RawServers>,
    logs: Option<crate::logbook::settings::RawSettings>,
    identity: Option<identity::RawIssuer>,
    previews: Option<previews::RawPreviews>,
    traces: Option<traces::RawTraces>,
    #[serde(default)]
    disks: BTreeMap<String, providers::RawProvider>,
    #[serde(default)]
    webhooks: BTreeMap<String, hooks::RawWebhook>,
    #[serde(default)]
    checks: BTreeMap<String, hooks::RawCheck>,
    #[serde(default)]
    projects: BTreeMap<String, RawProject>,
    deploy: Option<RawTrust>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTrust {
    github: Option<GithubTrust>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GithubTrust {
    pub owners: BTreeMap<String, u64>,
    #[serde(default = "default_audience")]
    pub audience: String,
    #[serde(default = "default_branches")]
    pub branches: Vec<String>,
    #[serde(default)]
    pub environments: BTreeMap<String, Vec<String>>,
}

impl GithubTrust {
    pub fn branches_for(&self, environment: Option<&str>) -> &[String] {
        environment
            .and_then(|name| self.environments.get(name))
            .unwrap_or(&self.branches)
    }
}

fn default_audience() -> String {
    "innos".into()
}

fn default_branches() -> Vec<String> {
    vec!["main".into()]
}

pub fn github_trust(root: &str) -> Option<GithubTrust> {
    let file: toml::Table = toml::from_str(root).ok()?;
    let trust = file.get("deploy")?.get("github")?.clone();
    trust.try_into().ok()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProject {
    #[serde(default)]
    members: BTreeSet<String>,
    #[serde(default)]
    own: bool,
    #[serde(default)]
    shares: Vec<String>,
    #[serde(default)]
    environments: BTreeSet<String>,
    #[serde(default)]
    api: Vec<String>,
    #[serde(default)]
    storage: Vec<String>,
    most: Option<limits::RawMost>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDatabase {
    engine: String,
    version: Option<toml::Value>,
    on: Option<RawPlacement>,
    copies: Option<u16>,
    heal_after: Option<String>,
    group: Option<String>,
    synchronous: Option<bool>,
    #[serde(default)]
    settings: BTreeMap<String, toml::Value>,
    tls: Option<bool>,
    #[serde(default)]
    logins: BTreeMap<String, RawGrant>,
    backups: Option<backups::RawBackups>,
    memory: Option<toml::Value>,
    cpus: Option<toml::Value>,
    needs: Option<room::RawNeeds>,
    pool: Option<RawPool>,
    #[serde(default)]
    postgis: bool,
    priority: Option<String>,
    disk: Option<RawDatabaseDisk>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum RawDatabaseDisk {
    From {
        size: toml::Value,
        provider: Option<String>,
    },
    Size(toml::Value),
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum RawPool {
    On(bool),
    Sized { size: u16 },
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawService {
    from: Option<String>,
    #[serde(default)]
    background: bool,
    version: Option<String>,
    on: Option<RawPlacement>,
    copies: Option<RawCopies>,
    #[serde(default)]
    local: bool,
    #[serde(default)]
    embed: bool,
    #[serde(default)]
    settings: BTreeMap<String, toml::Value>,
    heal_after: Option<String>,
    group: Option<String>,
    #[serde(default)]
    secrets: Vec<kept::RawSecret>,
    reload: Option<String>,
    #[serde(default)]
    domains: Vec<String>,
    tunnel: Option<String>,
    dns: Option<dns::RawDns>,
    certificate: Option<String>,
    #[serde(default)]
    databases: RawUses,
    image: Option<String>,
    build: Option<container::RawBuild>,
    command: Option<container::Command>,
    entrypoint: Option<container::Command>,
    workdir: Option<String>,
    user: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, toml::Value>,
    port: Option<u16>,
    #[serde(default)]
    ports: Vec<container::RawPort>,
    #[serde(default)]
    volumes: BTreeMap<String, RawVolume>,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    tmpfs: Vec<String>,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    init: bool,
    health: Option<container::RawHealth>,
    ready: Option<container::RawHealth>,
    stop_signal: Option<String>,
    stop_timeout: Option<String>,
    memory: Option<toml::Value>,
    cpus: Option<toml::Value>,
    shm: Option<toml::Value>,
    gpus: Option<u64>,
    registry: Option<container::Registry>,
    capabilities: Option<Vec<String>>,
    #[serde(default)]
    scratch: BTreeMap<String, String>,
    #[serde(default)]
    with: BTreeMap<String, container::Raw>,
    reached_by: Option<Vec<String>>,
    #[serde(default)]
    numbered: bool,
    surge: Option<bool>,
    backups: Option<backups::RawBackups>,
    needs: Option<room::RawNeeds>,
    protocol: Option<String>,
    #[serde(default)]
    public: Vec<String>,
    reaches: Option<Vec<String>>,
    rollout: Option<rollout::RawRollout>,
    api: Option<api::RawApi>,
    identity: Option<identity::Identity>,
    #[serde(default)]
    traces: bool,
    visitors: Option<visitors::RawVisitors>,
    priority: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawVolume {
    Path(String),
    Disk(RawDisk),
    Shared(shared::RawShared),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDisk {
    path: String,
    disk: toml::Value,
    provider: Option<String>,
}

impl RawVolume {
    fn own_path(&self) -> Option<String> {
        match self {
            Self::Path(path) => Some(path.clone()),
            Self::Disk(disk) => Some(disk.path.clone()),
            Self::Shared(_) => None,
        }
    }
}

impl RawService {
    fn split(self) -> (Self, container::Raw) {
        let container = container::Raw {
            image: self.image,
            build: self.build,
            command: self.command,
            entrypoint: self.entrypoint,
            workdir: self.workdir,
            user: self.user,
            env: self.env,
            port: self.port,
            ports: self.ports,
            volumes: self.volumes.iter().filter_map(|(name, v)| Some((name.clone(), v.own_path()?))).collect(),
            shared: BTreeMap::new(),
            kept: BTreeMap::new(),
            identity: self.identity,
            traces: self.traces,
            files: self.files,
            tmpfs: self.tmpfs,
            read_only: self.read_only,
            init: self.init,
            health: self.health,
            ready: self.ready,
            stop_signal: self.stop_signal,
            stop_timeout: self.stop_timeout,
            memory: self.memory,
            cpus: self.cpus,
            shm: self.shm,
            gpus: self.gpus,
            registry: self.registry,
            capabilities: self.capabilities,
            first: false,
            scratch: self.scratch,
            with: self.with,
        };
        let rest = Self {
            from: self.from,
            background: self.background,
            version: self.version,
            on: self.on,
            copies: self.copies,
            local: self.local,
            embed: self.embed,
            settings: self.settings,
            heal_after: self.heal_after,
            backups: self.backups,
            group: self.group,
            secrets: self.secrets,
            reload: self.reload,
            domains: self.domains,
            public: self.public,
            reaches: self.reaches,
            rollout: self.rollout,
            tunnel: self.tunnel,
            dns: self.dns,
            certificate: self.certificate,
            databases: self.databases,
            reached_by: self.reached_by,
            numbered: self.numbered,
            surge: self.surge,
            needs: self.needs,
            protocol: self.protocol,
            volumes: self.volumes,
            api: self.api,
            visitors: self.visitors,
            priority: self.priority,
            ..Self::default()
        };
        (rest, container)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RawUses {
    List(Vec<String>),
    Named(BTreeMap<String, RawGrant>),
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RawGrant {
    Name(String),
    Full(RawGrantFull),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawGrantFull {
    name: Option<String>,
    access: Option<String>,
    #[serde(default)]
    hide: Vec<String>,
    #[serde(default)]
    hide_columns: BTreeMap<String, Vec<String>>,
    connections: Option<i64>,
    statement_timeout: Option<String>,
}

impl Default for RawUses {
    fn default() -> Self {
        Self::List(Vec::new())
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawCopies {
    Fixed(u16),
    Word(String),
    Range(RawScale),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScale {
    min: Option<u16>,
    max: u16,
    cpu: Option<toml::Value>,
    memory: Option<toml::Value>,
    requests: Option<u32>,
    metric: Option<gauge::RawGauge>,
    idle: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RawPlacement {
    One(String),
    Many(Vec<String>),
    Labels(BTreeMap<String, toml::Value>),
}

const PROJECT_SECTIONS: [&str; 3] = ["services", "databases", "jobs"];

pub fn declared_projects(root: &str) -> BTreeSet<String> {
    toml::from_str::<toml::Table>(root)
        .ok()
        .and_then(|file| file.get("projects")?.as_table().cloned())
        .map(|projects| projects.keys().cloned().collect())
        .unwrap_or_default()
}

pub fn known_projects(root: &str, stored: impl IntoIterator<Item = String>) -> BTreeSet<String> {
    let mut known = declared_projects(root);
    known.extend(stored);
    known
}

#[cfg(test)]
pub fn merge(root: &str, projects: &BTreeMap<String, String>) -> Result<String, Vec<Problem>> {
    merge_as(root, projects, &BTreeMap::new())
}

pub fn merge_as(
    root: &str,
    projects: &BTreeMap<String, String>,
    naming: &BTreeMap<String, bool>,
) -> Result<String, Vec<Problem>> {
    if projects.is_empty() && declared_projects(root).is_empty() {
        return Ok(root.to_owned());
    }
    let mut merged: toml::Table =
        toml::from_str(root).map_err(|error| vec![Problem::file(error.message())])?;
    let known = names::Names::of(projects, naming);
    known.rename(None, &mut merged);
    let cluster_databases: BTreeSet<String> = merged
        .get("databases")
        .and_then(|d| d.as_table())
        .map(|d| d.keys().cloned().collect())
        .unwrap_or_default();
    let mut members: BTreeMap<String, toml::value::Array> = BTreeMap::new();
    let mut environments: BTreeMap<String, toml::value::Array> = BTreeMap::new();
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    for section in PROJECT_SECTIONS {
        for name in merged
            .get(section)
            .and_then(|s| s.as_table())
            .into_iter()
            .flatten()
            .map(|(name, _)| name)
        {
            owners.insert(name.clone(), "the cluster file".into());
        }
    }
    let mut problems = Vec::new();
    for (project, source) in projects {
        let mut file: toml::Table = match toml::from_str(source) {
            Ok(file) => file,
            Err(error) => {
                problems.push(Problem::file(format!(
                    "The {project} project: {}",
                    error.message()
                )));
                continue;
            }
        };
        known.rename(Some(project), &mut file);
        for (section, entries) in file {
            if section == environments::SECTION {
                let names = environments::listed(source);
                if !names.is_empty() {
                    let names = names.into_iter().map(toml::Value::String).collect();
                    environments.insert(project.clone(), names);
                }
                continue;
            }
            if section == "logins" {
                add_logins(
                    &mut merged,
                    &cluster_databases,
                    project,
                    &entries,
                    &mut problems,
                );
                continue;
            }
            let Some(entries) = entries
                .as_table()
                .filter(|_| PROJECT_SECTIONS.contains(&section.as_str()))
            else {
                problems.push(Problem::file(format!(
                    "The {project} project can only have services, databases, jobs and logins, not {section}."
                )));
                continue;
            };
            for (name, entry) in entries {
                if let Some(other) = owners.get(name) {
                    problems.push(Problem::service(
                        name,
                        format!("{name} is already in {other}."),
                    ));
                    continue;
                }
                owners.insert(name.clone(), format!("the {project} project"));
                members
                    .entry(project.clone())
                    .or_default()
                    .push(toml::Value::String(name.clone()));
                if let Some(table) = merged
                    .entry(section.clone())
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                    .as_table_mut()
                {
                    table.insert(name.clone(), entry.clone());
                }
            }
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    if !projects.is_empty() {
        let table = merged
            .entry("projects")
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if let Some(table) = table.as_table_mut() {
            for project in projects.keys() {
                table
                    .entry(project.clone())
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            }
        }
    }
    if let Some(declared) = merged.get_mut("projects").and_then(|p| p.as_table_mut()) {
        for (project, entry) in declared.iter_mut() {
            if let Some(entry) = entry.as_table_mut() {
                for (key, found) in [
                    ("members", &mut members),
                    (environments::SECTION, &mut environments),
                ] {
                    match found.remove(project) {
                        Some(names) => entry.insert(key.into(), toml::Value::Array(names)),
                        None => entry.remove(key),
                    };
                }
                match projects.contains_key(project) && known.own(project) {
                    true => entry.insert("own".into(), toml::Value::Boolean(true)),
                    false => entry.remove("own"),
                };
            }
        }
    }
    toml::to_string(&merged).map_err(|error| vec![Problem::file(error.to_string())])
}

fn add_logins(
    merged: &mut toml::Table,
    cluster_databases: &BTreeSet<String>,
    project: &str,
    entries: &toml::Value,
    problems: &mut Vec<Problem>,
) {
    let Some(entries) = entries.as_table() else {
        problems.push(Problem::file(format!(
            "The {project} project's logins go under the database they're for, like [logins.main]."
        )));
        return;
    };
    for (database, logins) in entries {
        if !cluster_databases.contains(database) {
            problems.push(Problem::file(format!(
                "The {project} project can only add logins to the cluster file's databases, and {database} isn't one."
            )));
            continue;
        }
        let Some(logins) = logins.as_table() else {
            problems.push(Problem::file(format!(
                "The {project} project's logins for {database} need names, like [logins.{database}] reports = \"shop\"."
            )));
            continue;
        };
        let target = merged
            .get_mut("databases")
            .and_then(|d| d.get_mut(database))
            .and_then(|d| d.as_table_mut())
            .map(|d| {
                d.entry("logins")
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            })
            .and_then(|l| l.as_table_mut());
        let Some(target) = target else {
            continue;
        };
        for (login, grant) in logins {
            if target.contains_key(login) {
                problems.push(Problem::service(
                    database,
                    format!("{database} already has a login called {login}."),
                ));
                continue;
            }
            target.insert(login.clone(), grant.clone());
        }
    }
}

pub fn claims(
    spec: &Spec,
    sources: &BTreeMap<String, String>,
    held: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, Vec<Problem>> {
    let mut wanted: Vec<(&str, String, String, String)> = Vec::new();
    for (name, service) in &spec.services {
        if let Some(project) = spec.project_of(name) {
            for (database, grant) in &service.databases {
                wanted.push((
                    project,
                    database.clone(),
                    grant.database.clone(),
                    name.clone(),
                ));
            }
        }
    }
    for (name, job) in &spec.jobs {
        if let Some(project) = spec.project_of(name) {
            for (database, grant) in &job.databases {
                wanted.push((
                    project,
                    database.clone(),
                    grant.database.clone(),
                    name.clone(),
                ));
            }
        }
    }
    for (project, source) in sources {
        for (database, name) in project_logins(source) {
            wanted.push((project, database.clone(), name, database));
        }
    }
    let mut claims = held.clone();
    let mut problems = Vec::new();
    for (project, database, name, who) in wanted {
        if spec.project_of(&database) == Some(project) {
            continue;
        }
        let key = format!("{database}/{name}");
        match claims.get(&key) {
            Some(owner) if owner != project => problems.push(Problem::service(
                &who,
                format!("{name} in {database} belongs to the {owner} project."),
            )),
            Some(_) => {}
            None => {
                claims.insert(key, project.to_owned());
            }
        }
    }
    if problems.is_empty() {
        Ok(claims)
    } else {
        Err(problems)
    }
}

pub fn project_logins(source: &str) -> Vec<(String, String)> {
    let Ok(file) = toml::from_str::<toml::Table>(source) else {
        return Vec::new();
    };
    file.get("logins")
        .and_then(|l| l.as_table())
        .into_iter()
        .flatten()
        .filter_map(|(database, logins)| Some((database, logins.as_table()?)))
        .flat_map(|(database, logins)| {
            logins.values().filter_map(move |grant| {
                let name = match grant {
                    toml::Value::String(name) => name.clone(),
                    toml::Value::Table(full) => full.get("name")?.as_str()?.to_owned(),
                    _ => return None,
                };
                Some((database.clone(), name))
            })
        })
        .collect()
}

pub fn project_names(source: &str) -> BTreeSet<String> {
    toml::from_str::<toml::Table>(source)
        .map(|file| {
            PROJECT_SECTIONS
                .iter()
                .filter_map(|section| file.get(*section)?.as_table())
                .flat_map(|entries| entries.keys().cloned())
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_toml(text: &str) -> Result<Spec, Vec<Problem>> {
    let file: File = toml::from_str(text).map_err(|error| vec![Problem::file(error.message())])?;
    let mut problems = Vec::new();
    let mut services = BTreeMap::new();
    for (name, raw) in file.services {
        match check(&name, raw) {
            Ok(service) => {
                services.insert(name, service);
            }
            Err(mut found) => problems.append(&mut found),
        }
    }
    for (name, raw) in file.databases {
        if services.contains_key(&name) {
            problems.push(Problem::service(
                &name,
                "A database can't share a name with a service.",
            ));
            continue;
        }
        match check_database(&name, raw) {
            Ok(service) => {
                services.insert(name, service);
            }
            Err(mut found) => problems.append(&mut found),
        }
    }
    let mut jobs = BTreeMap::new();
    for (name, raw) in file.jobs {
        if services.contains_key(&name) {
            problems.push(Problem::service(
                &name,
                "A job can't share a name with a service or database.",
            ));
            continue;
        }
        match jobs::check(&name, raw, &services) {
            Ok(job) => {
                jobs.insert(name, job);
            }
            Err(mut found) => problems.append(&mut found),
        }
    }
    for (db, service) in &services {
        for login in service.logins.keys() {
            let user = services
                .iter()
                .any(|(name, s)| s.databases.contains_key(db) && name == login)
                || jobs
                    .iter()
                    .any(|(name, j)| j.databases.contains_key(db) && name == login);
            if user {
                problems.push(Problem::service(
                    db,
                    format!("{login} already uses this database, so give the login another name."),
                ));
            }
        }
    }
    let users = services
        .iter()
        .map(|(name, s)| (name, s.database.is_some(), &s.databases, None))
        .chain(
            jobs.iter()
                .map(|(name, j)| (name, false, &j.databases, j.from.as_ref())),
        );
    for (name, is_database, databases, from) in users {
        for (used, grant) in databases {
            match services.get(used) {
                Some(other) if !is_database && let Some(db) = &other.database => {
                    if let Some(message) = grant_problem(db.engine, name, grant)
                        && from.is_none_or(|from| grant_problem(db.engine, from, grant).is_some())
                    {
                        problems.push(Problem::service(name, message));
                    }
                    let owner = services
                        .get(&grant.database)
                        .and_then(|o| o.databases.get(used))
                        .filter(|_| grant.database != *name);
                    if db.engine != Engine::Redis
                        && let Some(theirs) = owner
                        && (theirs.database != grant.database || theirs.access != Access::Full)
                    {
                        problems.push(Problem::service(
                            &grant.database,
                            format!(
                                "{name} uses a database called {db} in {used}, which shares this service's name. Use it with full access, or give the database another name.",
                                db = grant.database
                            ),
                        ));
                    }
                }
                Some(_) if is_database => problems.push(Problem::service(
                    name,
                    "A database can't use other databases.",
                )),
                Some(_) => problems.push(Problem::service(
                    name,
                    format!("{used} isn't a database. List databases from [databases]."),
                )),
                None => problems.push(Problem::service(
                    name,
                    format!("There's no database called {used} in the deploy file."),
                )),
            }
        }
    }
    for (name, service) in &services {
        for reacher in service.reached_by.iter().flatten() {
            if !services.contains_key(reacher) && !jobs.contains_key(reacher) {
                problems.push(Problem::service(
                    name,
                    format!("There's no service called {reacher} in the deploy file."),
                ));
            }
        }
    }
    for (name, _) in services.iter().filter(|(_, s)| s.rollout.is_some()) {
        let next = rollout::next_name(name);
        if services.contains_key(&next) || jobs.contains_key(&next) {
            problems.push(Problem::service(
                name,
                format!("{next} is what a new version of {name} is called while it's tried out. Rename the other one, or drop rollout."),
            ));
        }
    }
    let limits = services.iter().map(|(name, s)| (name, &s.reaches));
    for (name, reaches) in limits.chain(jobs.iter().map(|(name, j)| (name, &j.reaches))) {
        for target in reaches.iter().flat_map(|r| &r.services) {
            if !services.contains_key(target) {
                problems.push(Problem::service(
                    name,
                    format!("There's no service or database called {target} in the deploy file."),
                ));
            }
        }
    }
    let mut claimed: BTreeMap<&String, &String> = BTreeMap::new();
    for (name, service) in &services {
        for domain in &service.domains {
            if let Some(other) = claimed.insert(domain, name) {
                problems.push(Problem::service(
                    name,
                    format!("{domain} is already used by {other}."),
                ));
            }
        }
    }
    for (name, service) in services.iter().filter(|(_, service)| service.sealed) {
        for domain in &service.domains {
            let shares = |other: &&String| address::host(other) == domain && *other != domain;
            let other = services.iter().find(|(_, other)| other.domains.iter().any(|d| shares(&d)));
            if let Some((other, _)) = other {
                problems.push(Problem::service(
                    name,
                    format!("{other} has a path on {domain}, but with protocol = \"tls\" one service gets the whole domain."),
                ));
            }
        }
    }
    let servers = file
        .servers
        .and_then(|raw| match crate::autoscale::check(raw) {
            Ok(servers) => Some(servers),
            Err(found) => {
                problems.extend(found.into_iter().map(Problem::file));
                None
            }
        });
    for (name, text) in crate::public::clashes(&services) {
        problems.push(Problem::service(&name, text));
    }
    let logs = file
        .logs
        .and_then(|raw| match crate::logbook::settings::check(raw) {
            Ok(logs) => Some(logs),
            Err(found) => {
                problems.extend(found.into_iter().map(Problem::file));
                None
            }
        });
    let identity = file.identity.and_then(|raw| match raw.check() {
        Ok(domain) => Some(domain),
        Err(message) => {
            problems.push(Problem::file(message));
            None
        }
    });
    let traces = file.traces.and_then(|raw| match traces::check(raw, &services) {
        Ok(traces) => Some(traces),
        Err(found) => {
            problems.extend(found);
            None
        }
    });
    let previews = file.previews.and_then(|raw| match raw.check() {
        Ok(previews) => Some(previews),
        Err(message) => {
            problems.push(Problem::file(message));
            None
        }
    });
    let providers = providers::check(file.disks, &services).unwrap_or_else(|found| {
        problems.extend(found);
        BTreeMap::new()
    });
    let webhooks = hooks::webhooks(file.webhooks, &services).unwrap_or_else(|found| {
        problems.extend(found);
        BTreeMap::new()
    });
    let checks = hooks::checks(file.checks, &services).unwrap_or_else(|found| {
        problems.extend(found);
        BTreeMap::new()
    });
    if let Some(RawTrust {
        github: Some(github),
    }) = &file.deploy
        && (github.owners.is_empty()
            || github.branches.is_empty()
            || github.audience.is_empty()
            || github.environments.values().any(Vec::is_empty))
    {
        problems.push(Problem::file(
            "[deploy.github] needs at least one owner and branch, and an audience that isn't empty. List owners with their GitHub ID, like owners = { acme = 1234 }.",
        ));
    }
    let mut environments: BTreeSet<String> = file
        .deploy
        .iter()
        .filter_map(|trust| trust.github.as_ref())
        .flat_map(|github| github.environments.keys().cloned())
        .collect();
    let mut projects = BTreeMap::new();
    let mut shares: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut own = BTreeSet::new();
    let mut api = BTreeMap::new();
    let mut storage = BTreeMap::new();
    let mut most = BTreeMap::new();
    for (name, project) in file.projects {
        environments.extend(project.environments);
        match project.most.map(limits::RawMost::check) {
            None => {}
            Some(Ok(limits)) => {
                most.insert(name.clone(), limits);
            }
            Some(Err(message)) => problems.push(Problem::file(format!("In [projects.{name}], {message}"))),
        }
        match shared::allowed(project.storage) {
            Ok(folders) if folders.is_empty() => {}
            Ok(folders) => {
                storage.insert(name.clone(), folders);
            }
            Err(message) => problems.push(Problem::file(format!("In [projects.{name}], {message}"))),
        }
        match api::permissions(project.api) {
            Ok(allowed) if allowed.is_empty() => {}
            Ok(allowed) => {
                api.insert(name.clone(), allowed);
            }
            Err(message) => problems.push(Problem::file(format!("In [projects.{name}], {message}"))),
        }
        if project.own {
            own.insert(name.clone());
        }
        for host in project.shares {
            let host = host.trim().to_lowercase();
            if address::valid_host(&host) {
                shares.entry(name.clone()).or_default().insert(host);
            } else {
                problems.push(Problem::file(format!(
                    "{host} in the shares of {name} isn't a domain. List domains without a path, like example.com or *.example.com."
                )));
            }
        }
        if crate::services::valid_name(&name) {
            projects.insert(name, project.members);
        } else {
            problems.push(Problem::file(format!(
                "{name} isn't a valid project name. Use lowercase letters, numbers and dashes."
            )));
        }
    }
    let mut spec = Spec {
        services,
        servers,
        jobs,
        projects,
        own,
        shares,
        environments,
        logs,
        identity,
        providers,
        api,
        storage,
        most,
        previews,
        traces,
        webhooks,
        checks,
        rollouts: Default::default(),
    };
    problems.extend(spec.api_problems());
    problems.extend(spec.storage_problems());
    problems.extend(spec.limit_problems());
    problems.extend(spec.identity_problems());
    problems.extend(spec.preview_problems());
    problems.extend(spec.point_at_traces());
    problems.extend(spec.dns_problems());
    let mut tokens: BTreeMap<(Option<&str>, &str), &str> = BTreeMap::new();
    for (name, service) in &spec.services {
        let mut differs = |kind, secret| {
            tokens
                .insert((spec.project_of(name), kind), secret)
                .is_some_and(|other| other != secret)
        };
        if let Some(secret) = &service.tunnel
            && differs("tunnel", secret.as_str())
        {
            problems.push(Problem::service(
                name,
                "Each project has one tunnel, so its services must use the same secret for it.",
            ));
        }
        if let Some(secret) = &service.dns
            && differs("dns", secret.as_str())
        {
            problems.push(Problem::service(
                name,
                "Each project has one DNS token, so its services must use the same secret for dns.",
            ));
        }
    }
    problems.extend(spec.domain_problems());
    if problems.is_empty() {
        Ok(spec)
    } else {
        Err(problems)
    }
}

fn check(name: &str, raw: RawService) -> Result<ServiceSpec, Vec<Problem>> {
    let kind = if raw.background {
        Kind::Background
    } else {
        Kind::Shown
    };
    let mut problems = Vec::new();
    let mut problem = |message: &str| problems.push(Problem::service(name, message));
    if !crate::services::valid_name(name) {
        problem("Use lowercase letters, numbers and hyphens for the service's name.");
    }
    let (mut raw, mut container) = raw.split();
    container.shared = shared::check(&raw.volumes, &mut problem);
    let fixed_count = match container.gpus {
        Some(_) => "A service with GPUs needs a fixed number of copies, since each copy keeps its own GPUs.",
        None => "Numbered copies need a fixed count, since each copy keeps its number.",
    };
    raw.numbered |= container.gpus.is_some();
    let container_portless = container.port.is_none() && container.ports.is_empty();
    let (secrets, kept) = kept::split(raw.secrets, &mut problem);
    let reload = kept::reload(raw.reload, !kept.is_empty(), &mut problem);
    container.kept = kept;
    let mut source = match raw.from {
        Some(_) if !container.is_empty() => {
            problem(
                "Store services are set up by the store. Use settings to change them, or drop from to run your own image.",
            );
            None
        }
        Some(from) => match from.strip_prefix("store:") {
            Some(id) if crate::services::valid_name(id) => Some(Source::Store(id.to_owned())),
            _ => {
                problem("Set from to a store service, like \"store:immich\".");
                None
            }
        },
        None => container
            .check(&secrets, &mut problem)
            .map(|c| Source::Container(Box::new(c))),
    };
    if let Some(version) = &raw.version
        && !template::valid_version(version)
    {
        problem("That version isn't valid.");
    }
    if raw.version.is_some() && !matches!(source, Some(Source::Store(_))) {
        problem(
            "Versions only apply to store services. Put the tag in image, like \"nginx:1.27\".",
        );
    }
    if !raw.settings.is_empty() && !matches!(source, Some(Source::Store(_))) {
        problem("Settings only apply to store services. Use env for your own services.");
    }
    let public = crate::public::check(&raw.public, &mut problem);
    match &mut source {
        Some(Source::Container(c)) => {
            let missing = |c: &Container, to| c.port != Some(to) && !c.ports.contains(&to);
            for port in public.iter().filter(|port| !port.udp) {
                if missing(c, port.to) {
                    c.ports.push(port.to);
                }
            }
            c.ports.sort_unstable();
        }
        _ if !public.is_empty() => problem("Only your own services can open public ports."),
        _ => {}
    }
    let reaches = raw
        .reaches
        .map(|raw| crate::outside::Reaches::check(raw, &mut problem));
    if let Some(reaches) = &reaches {
        match &mut source {
            Some(Source::Container(c)) => c.cut = reaches.cut(),
            _ => problem("Only your own services can say what they reach."),
        }
        if reaches.cut() && kind == Kind::Shown {
            problem(
                "A service without \"internet\" in reaches can't be opened in the control panel. Set background = true, and give it a domain if people should reach it.",
            );
        }
    }
    let on = placement(raw.on, &mut problem);
    let stateless = matches!(&source, Some(Source::Container(c)) if c.volumes.is_empty());
    let stacks = stateless || (raw.numbered && container_portless);
    let every = matches!(&raw.copies, Some(RawCopies::Word(word)) if word == "every");
    let (copies, scale) = match raw.copies {
        None => (1, None),
        Some(RawCopies::Word(_)) => {
            if !every {
                problem("Set copies to a number, a range or \"every\".");
            } else if !matches!(source, Some(Source::Container(_))) {
                problem("Only your own services can run on every server.");
            } else if raw.numbered {
                problem(fixed_count);
            } else if on == Placement::Primary {
                problem("A service on the primary runs one copy. Leave out on to run it on every server.");
            }
            (1, None)
        }
        Some(RawCopies::Fixed(copies)) => {
            let most = if stacks { MAX_SCALE } else { MAX_COPIES };
            if !(1..=most).contains(&copies) {
                problem(&format!("Run between 1 and {most} copies."));
            }
            (copies, None)
        }
        Some(RawCopies::Range(_)) if raw.numbered => {
            problem(fixed_count);
            (1, None)
        }
        Some(RawCopies::Range(range)) => {
            let port = match &source {
                Some(Source::Container(c)) => c.port,
                _ => None,
            };
            let scale = scale(range, port, &mut problem);
            if !matches!(source, Some(Source::Container(_))) {
                problem("Only your own services can change their copies on their own.");
            }
            if scale.requests.is_some() && raw.domains.is_empty() {
                problem(
                    "requests counts what comes in through the service's domains, so list them in domains. Use metric for a service without one.",
                );
            }
            if scale.min == 0 {
                let udp = matches!(&source, Some(Source::Container(c)) if !c.udp.is_empty());
                if port.is_none() || udp || raw.public.iter().any(|port| port.ends_with("/udp")) {
                    problem("A service with min = 0 wakes up when something connects to it, so give it a port, and no UDP ports in ports or public.");
                }
                if !stateless {
                    problem("A service with min = 0 can't have volumes, since its last copy is removed when it's quiet.");
                }
                if kind != Kind::Background {
                    problem("The control panel can't open a service with min = 0, so set background = true. Its domains still work.");
                }
                if raw.rollout.is_some() {
                    problem("A service with min = 0 can't use rollout, since there may be nobody to try a new version on.");
                }
            }
            (scale.min.max(1), Some(scale))
        }
    };
    if raw.numbered && !matches!(source, Some(Source::Container(_))) {
        problem("Only your own services can number their copies.");
    }
    if !raw.numbered
        && let Some(Source::Container(c)) = &source
        && (c.uses(container::COPY) || c.uses(container::COPIES))
    {
        problem("Set numbered = true to use INNOS_COPY or INNOS_COPIES.");
    }
    if raw.surge == Some(true) && !stateless {
        problem(
            "Only your own services without volumes can start a new copy before stopping the old one.",
        );
    }
    if raw.surge == Some(true) && raw.numbered {
        problem("Numbered copies stop before they start again, so a number never runs twice.");
    }
    if let Placement::Servers(servers) = &on
        && !stacks
        && servers.len() < usize::from(copies)
    {
        problem("List at least as many servers in on as copies.");
    }
    let mut settings = BTreeMap::new();
    for (key, value) in raw.settings {
        let value = match value {
            toml::Value::String(text) => text,
            toml::Value::Integer(n) => n.to_string(),
            toml::Value::Float(n) => n.to_string(),
            toml::Value::Boolean(b) => b.to_string(),
            _ => {
                problem("Settings are plain values, like text, numbers or true and false.");
                continue;
            }
        };
        if !template::valid_setting(&key, &value) {
            problem(&format!("The setting {key} isn't valid."));
        }
        settings.insert(key, value);
    }
    let plain = raw.volumes.values().filter(|v| matches!(v, RawVolume::Path(_))).count();
    let on_disks = raw.volumes.values().filter(|v| matches!(v, RawVolume::Disk(_))).count();
    let mut disks = BTreeMap::new();
    let mut from = BTreeSet::new();
    for (volume, wanted) in &raw.volumes {
        let RawVolume::Disk(wanted) = wanted else {
            continue;
        };
        from.insert(wanted.provider.clone());
        match disks::gigabytes(&wanted.disk) {
            Some(size) => {
                disks.insert(volume.clone(), size);
            }
            None => problem(&format!(
                "Set the disk of {volume} to a size in whole gigabytes, like \"10g\"."
            )),
        }
    }
    if from.len() > 1 {
        problem("Use the same provider for all of its disks. They have to move to another server together.");
    }
    let provider = from.pop_first().flatten();
    if plain > 0 && on_disks > 0 {
        problem("Put all of its volumes on cloud disks, or none of them. They have to move to another server together.");
    }
    if on_disks > 0 && (copies > 1 || scale.is_some() || every) {
        problem("A service with a cloud disk runs one copy, since a disk is only attached to one server at a time.");
    }
    if every && raw.heal_after.is_some() {
        problem("Leave out heal_after, since a service on every server has nowhere else to go.");
    }
    let heal_after = match raw.heal_after.as_deref() {
        _ if every => None,
        None if !disks.is_empty() => Some(disks::HEAL),
        None if matches!(&source, Some(Source::Container(c)) if c.volumes.is_empty()) => {
            Some(STATELESS_HEAL)
        }
        None => Some(DEFAULT_HEAL),
        Some("never") => None,
        Some(text) => match duration(text) {
            Some(after) if after >= Duration::from_secs(60) => Some(after),
            _ => {
                problem(
                    "Set heal_after to a time like \"10m\" or \"1h\" (at least a minute), or \"never\".",
                );
                None
            }
        },
    };
    if let Some(group) = &raw.group
        && !crate::services::valid_name(group)
    {
        problem("Use lowercase letters, numbers and hyphens for the group.");
    }
    if !secrets.is_empty() && matches!(source, Some(Source::Store(_))) {
        problem("Secrets only apply to your own services. Store services take settings instead.");
    }
    for message in secret_problems(&secrets) {
        problem(&message);
    }
    let mut domains = Vec::new();
    for domain in &raw.domains {
        match address::read(domain) {
            Ok(address) => domains.push(address),
            Err(message) => problem(&message),
        }
    }
    domains.sort();
    domains.dedup();
    let (dns, dns_at) = match raw.dns.map(|raw| raw.check(&mut problem)) {
        Some((key, at)) => (Some(key), at),
        None => (None, None),
    };
    let mut token = |key: &str, holds: &str, value: Option<String>| {
        let value = value?;
        let secret = value.strip_prefix("${").and_then(|v| v.strip_suffix('}'));
        let Some(secret) = secret.filter(|secret| valid_secret(secret)) else {
            problem(&format!(
                "Set {key} to the secret holding {holds}."
            ));
            return None;
        };
        if raw.domains.is_empty() {
            problem(&format!(
                "{key} publishes the service's domains, so list them in domains."
            ));
        }
        Some(secret.to_owned())
    };
    let cloudflare = "a Cloudflare API token, like \"${CLOUDFLARE_TOKEN}\"";
    let tunnel = token("tunnel", cloudflare, raw.tunnel);
    let dns = match &dns_at {
        None => token("dns", cloudflare, dns),
        Some(at) => token("key in dns", &format!("{}, like \"${{DNS_KEY}}\"", at.key()), dns),
    };
    let certificate = token("certificate", "its certificate and private key, like \"${SHOP_CERTIFICATE}\"", raw.certificate);
    if certificate.is_some() && tunnel.is_some() {
        problem("Cloudflare brings the certificate for a tunnel, so leave out certificate.");
    }
    let (h2c, sealed) = match raw.protocol.as_deref() {
        None | Some("http") => (false, false),
        Some(protocol @ ("h2c" | "tls")) => {
            if !matches!(source, Some(Source::Container(_))) {
                problem("Only your own services can set a protocol.");
            }
            (protocol == "h2c", protocol == "tls")
        }
        Some(_) => {
            problem("Set protocol to \"h2c\" for gRPC and other HTTP/2 services, \"tls\" for a service that does its own encryption, or leave it out.");
            (false, false)
        }
    };
    if sealed {
        if domains.is_empty() {
            problem("protocol = \"tls\" is for a service with a domain, so list one in domains. Public ports are always passed on as they are.");
        }
        if domains.iter().any(|domain| domain.contains('/')) {
            problem("With protocol = \"tls\" the entry can't see paths, so list whole domains.");
        }
        if tunnel.is_some() || certificate.is_some() {
            problem("With protocol = \"tls\" the service brings its own encryption, so leave out tunnel and certificate.");
        }
        if raw.rollout.is_some() {
            problem("With protocol = \"tls\" the entry can't see how requests go, so leave out rollout.");
        }
    }
    let visitors = raw
        .visitors
        .map(|raw| raw.check(&domains, !public.is_empty(), sealed, &mut problem));
    if visitors.as_ref().is_some_and(|v| v.sticky) && scale.as_ref().is_some_and(|scale| scale.min == 0) {
        problem("A service with min = 0 can't be sticky, since the copy a visitor had is gone after a quiet spell.");
    }
    let databases = uses(name, raw.databases, &mut problem);
    if !databases.is_empty() && matches!(source, Some(Source::Store(_))) {
        problem("Only your own services can use databases.");
    }
    let api = raw.api.and_then(|raw| raw.check(&mut problem));
    if api.is_some() && !matches!(source, Some(Source::Container(_))) {
        problem("Only your own services can use the API.");
    }
    let backups = raw.backups.map(|raw| backups::policy(raw, &mut problem));
    let limits = match &source {
        Some(Source::Container(c)) => (c.memory_for_all(), c.cpus_for_all()),
        _ => (None, None),
    };
    let needs = raw.needs.map(|raw| raw.check(limits.0, limits.1, &mut problem));
    let priority = room::Priority::check(raw.priority.as_deref(), &mut problem);
    let rollout = raw.rollout.map(|raw| raw.check(&mut problem));
    if rollout.is_some() {
        if !stateless || raw.numbered || every {
            problem("Only your own services without volumes, numbered copies, GPUs or a copy on every server can use rollout.");
        }
        if domains.is_empty() {
            problem("rollout shares out the visitors that come in through a domain, so list one in domains.");
        }
        if !crate::services::valid_name(&rollout::next_name(name)) {
            problem("The name is too long for a service with rollout. Take off at least 5 letters.");
        }
    }
    match source {
        Some(source) if problems.is_empty() => Ok(ServiceSpec {
            kind,
            source,
            version: raw.version,
            on,
            copies,
            scale,
            local: raw.local,
            embed: raw.embed,
            settings,
            heal_after,
            group: raw.group,
            secrets,
            domains,
            database: None,
            databases,
            synchronous: false,
            backups,
            limits: Default::default(),
            reached_by: raw.reached_by.map(|names| names.into_iter().collect()),
            tls: false,
            numbered: raw.numbered,
            surge: stateless && !raw.numbered && raw.surge != Some(false),
            logins: BTreeMap::new(),
            tunnel,
            dns,
            dns_at,
            certificate,
            needs,
            disks,
            provider,
            h2c,
            sealed,
            public,
            every,
            reaches,
            rollout,
            api,
            visitors,
            priority,
            reload,
        }),
        _ => Err(problems),
    }
}

pub(super) fn placement(raw: Option<RawPlacement>, problem: &mut impl FnMut(&str)) -> Placement {
    match raw {
        None => Placement::Any,
        Some(RawPlacement::One(one)) if one == "any" => Placement::Any,
        Some(RawPlacement::One(one)) if one == "primary" => Placement::Primary,
        Some(RawPlacement::One(one)) => Placement::Servers(vec![one]),
        Some(RawPlacement::Many(many)) if many.is_empty() => {
            problem("List at least one server in on.");
            Placement::Any
        }
        Some(RawPlacement::Many(many)) => Placement::Servers(many),
        Some(RawPlacement::Labels(wanted)) if wanted.is_empty() => {
            problem("List at least one label in on.");
            Placement::Any
        }
        Some(RawPlacement::Labels(wanted)) => {
            let mut labels = BTreeMap::new();
            for (key, any) in wanted {
                match label_values(&key, any) {
                    Some(any) => {
                        labels.insert(key, any);
                    }
                    None if key == "arch" => problem("Set arch in on to \"amd64\" or \"arm64\"."),
                    None => problem(&format!(
                        "Set {key} in on to a label's value or a list of them, like {key} = \"a\" or {key} = [\"a\", \"b\"]."
                    )),
                }
            }
            Placement::Labels(labels)
        }
    }
}

fn label_values(key: &str, any: toml::Value) -> Option<Vec<String>> {
    let any = match any {
        toml::Value::Array(any) => any,
        one => vec![one],
    };
    let plain = |value: toml::Value| {
        let value = label_text(value)?;
        match (key, value.as_str()) {
            ("arch", "amd64" | "x86_64") => Some("amd64".to_owned()),
            ("arch", "arm64" | "aarch64") => Some("arm64".to_owned()),
            ("arch", _) => None,
            _ => Some(value).filter(|value| crate::cluster::valid_label(value)),
        }
    };
    let any: Vec<String> = any.into_iter().map(plain).collect::<Option<_>>()?;
    (!any.is_empty() && crate::cluster::valid_label(key)).then_some(any)
}

/// Labels are text, so `ssd = true` is the same as `ssd = "true"`.
pub(crate) fn label_text(value: toml::Value) -> Option<String> {
    match value {
        toml::Value::String(text) => Some(text),
        toml::Value::Integer(n) => Some(n.to_string()),
        toml::Value::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

pub(super) fn uses(
    name: &str,
    raw: RawUses,
    problem: &mut impl FnMut(&str),
) -> BTreeMap<String, Grant> {
    let own = |database: Option<String>, access| Grant {
        database: database.unwrap_or_else(|| name.to_owned()),
        access,
        rules: Rules::default(),
    };
    let databases: BTreeMap<String, Grant> = match raw {
        RawUses::List(list) => list
            .into_iter()
            .map(|db| (db, own(None, Access::Full)))
            .collect(),
        RawUses::Named(named) => named
            .into_iter()
            .map(|(db, grant)| {
                let grant = match grant {
                    RawGrant::Name(database) => own(Some(database), Access::Full),
                    RawGrant::Full(full) => {
                        let access = match full.access.as_deref() {
                            None | Some("full") => Access::Full,
                            Some("read") => Access::Read,
                            Some(_) => {
                                problem("Set access to \"full\" or \"read\".");
                                Access::Full
                            }
                        };
                        let rules = grant_rules(
                            full.hide,
                            full.hide_columns,
                            full.connections,
                            full.statement_timeout,
                            problem,
                        );
                        Grant {
                            rules,
                            ..own(full.name, access)
                        }
                    }
                };
                (db, grant)
            })
            .collect(),
    };
    for used in databases.keys() {
        if !crate::services::valid_name(used) {
            problem(&format!("{used} isn't a valid database name."));
        }
    }
    databases
}

fn grant_rules(
    hide: Vec<String>,
    hide_columns: BTreeMap<String, Vec<String>>,
    connections: Option<i64>,
    statement_timeout: Option<String>,
    problem: &mut impl FnMut(&str),
) -> Rules {
    use crate::databases::accounts::{
        LONGEST_STATEMENT, MOST_CONNECTIONS, valid_identifier, valid_table,
    };
    for table in hide.iter().chain(hide_columns.keys()) {
        if !valid_table(table) {
            problem(&format!(
                "{table} isn't a table name. Use a name like \"sessions\" or \"billing.invoices\" with letters, numbers and underscores."
            ));
        }
    }
    for (table, columns) in &hide_columns {
        if columns.is_empty() {
            problem(&format!(
                "List the columns to hide in {table}, or take it out of hide_columns."
            ));
        }
        if hide.iter().any(|t| {
            crate::databases::accounts::qualified(t) == crate::databases::accounts::qualified(table)
        }) {
            problem(&format!(
                "{table} is already hidden, so take it out of hide_columns."
            ));
        }
        for column in columns {
            if !valid_identifier(column) {
                problem(&format!(
                    "{column} isn't a column name. Use letters, numbers and underscores."
                ));
            }
        }
    }
    let connections = connections.and_then(|n| match u32::try_from(n) {
        Ok(n) if (1..=MOST_CONNECTIONS).contains(&n) => Some(n),
        _ => {
            problem(&format!(
                "Set connections between 1 and {MOST_CONNECTIONS}."
            ));
            None
        }
    });
    let statement_timeout = statement_timeout.and_then(|text| {
        match duration(&text)
            .map(|d| d.as_secs())
            .filter(|s| (1..=LONGEST_STATEMENT).contains(s))
        {
            Some(seconds) => Some(seconds),
            None => {
                problem("Set statement_timeout to a time like \"30s\" or \"5m\", up to a day.");
                None
            }
        }
    });
    Rules {
        hide: hide.into_iter().collect(),
        hide_columns: hide_columns
            .into_iter()
            .map(|(table, columns)| (table, columns.into_iter().collect()))
            .collect(),
        connections,
        statement_timeout,
    }
}

fn scale(raw: RawScale, port: Option<u16>, problem: &mut impl FnMut(&str)) -> Scale {
    let min = raw.min.unwrap_or(1);
    if raw.max > MAX_SCALE || min >= raw.max {
        problem(&format!(
            "Set copies to a range like {{ min = 1, max = 5 }}, with max above min and at most {MAX_SCALE}."
        ));
    }
    let idle = match (min, raw.idle.as_deref().map(duration)) {
        (0, None) => Some(SLEEPS_AFTER),
        (0, Some(Some(idle))) if (SLEEPS_SOONEST..=SLEEPS_LATEST).contains(&idle) => Some(idle),
        (0, Some(_)) => {
            problem("Set idle to a time between 1m and 24h, like \"15m\".");
            None
        }
        (_, None) => None,
        (_, Some(_)) => {
            problem("idle says when the last copy stops, so it only goes with min = 0.");
            None
        }
    };
    let mut target = |value: Option<toml::Value>, what: &str| {
        let value = value?;
        let percent = match &value {
            toml::Value::Integer(n) => u8::try_from(*n).ok(),
            toml::Value::String(text) => text
                .trim()
                .strip_suffix('%')
                .and_then(|n| n.trim().parse().ok()),
            _ => None,
        };
        match percent {
            Some(percent @ 10..=95) => Some(percent),
            _ => {
                problem(&format!(
                    "Set {what} to a percentage between 10% and 95%, like \"70%\"."
                ));
                None
            }
        }
    };
    let cpu = target(raw.cpu, "cpu");
    let memory = target(raw.memory, "memory");
    if raw.requests == Some(0) {
        problem("Set requests to how many each copy should handle in a second, like 100.");
    }
    let plain = memory.is_none() && raw.requests.is_none() && raw.metric.is_none();
    Scale {
        min,
        max: raw.max.max(min.max(1)),
        idle: idle.map(|idle| idle.as_secs()),
        cpu: cpu.or(plain.then_some(DEFAULT_TARGET)),
        memory,
        requests: raw.requests,
        metric: raw.metric.and_then(|metric| metric.check(port, problem)),
    }
}

fn check_database(name: &str, raw: RawDatabase) -> Result<ServiceSpec, Vec<Problem>> {
    let mut problems = Vec::new();
    let Some(engine) = Engine::parse(&raw.engine) else {
        return Err(vec![Problem::service(
            name,
            "Set engine to \"postgres\", \"mysql\" or \"redis\".",
        )]);
    };
    let version = match raw.version {
        None => engine.default_version().to_owned(),
        Some(toml::Value::String(text)) => text,
        Some(toml::Value::Integer(n)) => n.to_string(),
        Some(toml::Value::Float(n)) => n.to_string(),
        Some(_) => String::new(),
    };
    let database = Database { engine, version };
    if database.image().is_none() {
        problems.push(Problem::service(
            name,
            format!(
                "{} {} isn't available. Use {}.",
                engine.name(),
                database.version,
                engine.versions().join(" or ")
            ),
        ));
    }
    let copies = raw.copies.unwrap_or(1);
    if engine == Engine::Postgres && !(1..=3).contains(&copies) {
        problems.push(Problem::service(
            name,
            "Run 1 copy, 2 for a standby that takes over, or 3 for two standbys.",
        ));
    } else if engine != Engine::Postgres && !(1..=2).contains(&copies) {
        problems.push(Problem::service(
            name,
            "Run 1 copy, or 2 for a standby that takes over. Only Postgres can have two standbys.",
        ));
    }
    let mut disks = BTreeMap::new();
    let mut provider = None;
    if let Some(disk) = raw.disk {
        let size = match disk {
            RawDatabaseDisk::Size(size) => size,
            RawDatabaseDisk::From { size, provider: from } => {
                provider = from;
                size
            }
        };
        match disks::gigabytes(&size) {
            Some(size) if engine == Engine::Postgres && size < POSTGRES_DISK => problems.push(Problem::service(
                name,
                format!(
                    "Give Postgres a disk of at least {POSTGRES_DISK} GB. It keeps several gigabytes of recent changes next to its data."
                ),
            )),
            Some(size) => {
                disks.insert(crate::databases::DATA.to_owned(), size);
            }
            None => problems.push(Problem::service(
                name,
                "Set disk to a size in whole gigabytes, like \"10g\".",
            )),
        }
    }
    let heal_after = match raw.heal_after.as_deref() {
        None if copies > 1 => Some(DATABASE_TAKEOVER),
        None if !disks.is_empty() => Some(disks::HEAL),
        None | Some("never") => None,
        Some(text) => match duration(text) {
            Some(after) if after >= Duration::from_secs(10) => Some(after),
            _ => {
                problems.push(Problem::service(
                    name,
                    "Set heal_after to a time like \"30s\" or \"5m\" (at least 10 seconds), or \"never\".",
                ));
                None
            }
        },
    };
    let mut tuned = BTreeMap::new();
    for (key, value) in raw.settings {
        if engine != Engine::Postgres {
            problems.push(Problem::service(name, "Only Postgres takes settings."));
            break;
        }
        let value = match value {
            toml::Value::String(text) => text,
            toml::Value::Integer(n) => n.to_string(),
            toml::Value::Float(n) => n.to_string(),
            toml::Value::Boolean(b) => if b { "on" } else { "off" }.to_owned(),
            _ => String::new(),
        };
        match crate::databases::setting_problem(&key, &value) {
            Some(problem) => problems.push(Problem::service(name, problem)),
            None => {
                tuned.insert(key, value);
            }
        }
    }
    let mut limits = crate::databases::Limits::default();
    if let Some(value) = &raw.memory {
        limits.memory = container::size(value);
        if limits.memory.is_none() {
            problems.push(Problem::service(name, "Set memory to a size like \"1g\"."));
        }
    }
    if let Some(value) = &raw.cpus {
        limits.cpus = value.as_float().or(value.as_integer().map(|n| n as f64));
        if limits.cpus.is_none() {
            problems.push(Problem::service(
                name,
                "Set cpus to a number like 0.5 or 2.",
            ));
        }
    }
    limits.pool = match raw.pool {
        None | Some(RawPool::On(false)) => None,
        Some(RawPool::On(true)) => Some(crate::databases::POOL_SIZE),
        Some(RawPool::Sized { size }) => Some(size),
    };
    if limits.pool.is_some() && engine != Engine::Postgres {
        problems.push(Problem::service(name, "Only Postgres has a connection pool. Remove pool."));
    }
    limits.postgis = raw.postgis;
    if raw.postgis && engine != Engine::Postgres {
        problems.push(Problem::service(name, "PostGIS only works with Postgres. Remove postgis."));
    } else if raw.postgis && database.image().is_some() && database.image_with(true).is_none() {
        problems.push(Problem::service(
            name,
            format!("PostGIS isn't available for Postgres {} yet. Remove postgis.", database.version),
        ));
    }
    if let Some(problem) = limits.problem() {
        problems.push(Problem::service(name, problem));
    }
    let allowed = tuned
        .get("max_connections")
        .and_then(|n| n.parse::<u16>().ok())
        .unwrap_or(100);
    if limits.pool.is_some_and(|size| size >= allowed) {
        problems.push(Problem::service(
            name,
            format!(
                "The pool's size has to be lower than max_connections, which is {allowed}. Lower size, or raise max_connections in settings."
            ),
        ));
    }
    let needs = raw.needs.map(|raw| {
        raw.check(limits.memory, limits.cpus, &mut |message: &str| {
            problems.push(Problem::service(name, message));
        })
    });
    let buffers = tuned
        .get("shared_buffers")
        .filter(|text| text.ends_with(['B', 'b']))
        .and_then(|text| container::size(&toml::Value::String(text.clone())));
    if let (Some(buffers), Some(memory)) = (buffers, limits.memory)
        && buffers >= memory
    {
        problems.push(Problem::service(
            name,
            "Set memory higher than shared_buffers, or Postgres can't start.",
        ));
    }
    let tls = raw.tls.unwrap_or(engine == Engine::Postgres);
    let mut secrets = engine.secrets();
    if tls {
        secrets.extend([
            crate::databases::tls::CERT.to_owned(),
            crate::databases::tls::KEY.to_owned(),
        ]);
    }
    let synchronous = raw.synchronous.unwrap_or(false);
    if synchronous && engine != Engine::Postgres {
        problems.push(Problem::service(
            name,
            "Only Postgres can wait for its standby. Remove synchronous.",
        ));
    }
    if synchronous && copies < 2 {
        problems.push(Problem::service(
            name,
            "Set copies = 2 so there's a standby to wait for.",
        ));
    }
    if !raw.logins.is_empty() && engine == Engine::Redis {
        problems.push(Problem::service(
            name,
            "Redis has one shared password, so it can't have its own logins. Remove logins.",
        ));
    }
    let mut logins = BTreeMap::new();
    for (login, grant) in raw.logins {
        let mut problem = |message: &str| {
            problems.push(Problem::service(
                name,
                format!("The login {login}: {message}"),
            ))
        };
        let named = match &grant {
            RawGrant::Name(_) => true,
            RawGrant::Full(full) => full.name.is_some(),
        };
        if !named {
            problem("Say which database it opens, like { name = \"shop\", access = \"read\" }.");
            continue;
        }
        if !crate::services::valid_name(&login) {
            problem("Use lowercase letters, numbers and hyphens for its name.");
            continue;
        }
        let granted = uses(
            &login,
            RawUses::Named(BTreeMap::from([(name.to_owned(), grant)])),
            &mut problem,
        );
        if let Some(grant) = granted.into_values().next() {
            if let Some(message) = grant_problem(engine, &login, &grant) {
                problem(&message);
            }
            logins.insert(login, grant);
        }
    }
    let service = RawService {
        image: Some(database.image().unwrap_or("none").to_owned()),
        on: raw.on,
        copies: Some(RawCopies::Fixed(copies.clamp(1, MAX_COPIES))),
        heal_after: Some("never".into()),
        group: raw.group,
        secrets: secrets.into_iter().map(kept::RawSecret::Name).collect(),
        background: true,
        backups: raw.backups,
        priority: raw.priority,
        ..RawService::default()
    };
    match check(name, service) {
        Ok(service) if problems.is_empty() => Ok(ServiceSpec {
            source: Source::Database,
            heal_after,
            database: Some(database),
            synchronous,
            settings: tuned,
            limits,
            needs,
            tls,
            surge: false,
            logins,
            disks,
            provider,
            ..service
        }),
        Ok(_) => Err(problems),
        Err(mut found) => {
            problems.append(&mut found);
            Err(problems)
        }
    }
}

fn grant_problem(engine: Engine, service: &str, grant: &Grant) -> Option<String> {
    let database = &grant.database;
    if engine == Engine::Redis {
        return (database != service || grant.access != Access::Full || !grant.rules.is_empty())
            .then(|| {
                "Redis is shared by every service that uses it, so list it without a name, access or limits."
                    .into()
            });
    }
    if engine != Engine::Postgres
        && (grant.rules.hides() || grant.rules.statement_timeout.is_some())
    {
        return Some("hide, hide_columns and statement_timeout only work with Postgres.".into());
    }
    if grant.rules.hides() && grant.access != Access::Read {
        return Some("hide and hide_columns only go with access = \"read\", since full access can change what it reads.".into());
    }
    let longest = if engine == Engine::Mysql { 32 } else { 63 };
    if !crate::services::valid_name(database) || database.len() > longest {
        return Some(format!(
            "{database} can't name a database. Use lowercase letters, numbers and hyphens, up to {longest}."
        ));
    }
    if service.len() > longest {
        return Some(format!(
            "{} logins can be at most {longest} letters, so give this service a shorter name.",
            engine.name()
        ));
    }
    if crate::databases::RESERVED.contains(&service) {
        return Some(format!(
            "{} keeps the name {service} for itself, so rename this service to use it.",
            engine.name()
        ));
    }
    crate::databases::RESERVED.contains(&database.as_str()).then(|| {
        format!(
            "{} can't have a database called {database}. Pick another name, like databases = {{ db = \"{service}-data\" }}.",
            engine.name()
        )
    })
}

pub fn valid_domain(domain: &str) -> bool {
    let labels: Vec<&str> = domain.split('.').collect();
    (4..=253).contains(&domain.len())
        && labels.len() >= 2
        && domain.parse::<std::net::IpAddr>().is_err()
        && labels.iter().all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && labels
            .last()
            .is_some_and(|tld| tld.bytes().any(|b| b.is_ascii_lowercase()))
}

pub fn env_name(secret: &str) -> &str {
    secret.split_once('/').map_or(secret, |(_, name)| name)
}

pub fn valid_secret_ref(secret: &str) -> bool {
    match secret.split_once('/') {
        Some((vault, name)) => crate::services::valid_name(vault) && valid_secret(name),
        None => valid_secret(secret),
    }
}

pub fn secret_problems(secrets: &[String]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    let unique: BTreeSet<&String> = secrets.iter().collect();
    for secret in unique {
        if !valid_secret_ref(secret) {
            problems.push(format!(
                "The secret {secret} isn't a valid name. Use capital letters, numbers and underscores, and a vault's name before a slash to take it from that vault, like shop/API_KEY."
            ));
        } else if !seen.insert(env_name(secret)) {
            problems.push(format!(
                "Two secrets would both be called {}. Keep one of them.",
                env_name(secret)
            ));
        }
    }
    problems
}

pub fn valid_secret(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

pub(crate) fn duration(text: &str) -> Option<Duration> {
    let split = text.find(|c: char| !c.is_ascii_digit())?;
    let (number, unit) = text.split_at(split);
    let number: u64 = number.parse().ok()?;
    let seconds = match unit {
        "s" => number,
        "m" => number.checked_mul(60)?,
        "h" => number.checked_mul(60 * 60)?,
        "d" => number.checked_mul(24 * 60 * 60)?,
        _ => return None,
    };
    Some(Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn databases_take_memory_and_processor_limits() {
        let file =
            |rest: &str| parse_toml(&format!("[databases.main]\nengine = 'postgres'\n{rest}\n"));
        let limits = file("memory = '1280m'\ncpus = 2").unwrap().services["main"].limits;
        assert_eq!((limits.memory, limits.cpus), (Some(1280 << 20), Some(2.0)));
        assert!(file("").unwrap().services["main"].limits.is_empty());
        assert!(file("memory = '1g'\nsettings = { shared_buffers = '256MB' }").is_ok());
        for bad in [
            "memory = '64m'",
            "memory = 'lots'",
            "cpus = 0",
            "cpus = 'two'",
            "memory = '1g'\nsettings = { shared_buffers = '1GB' }",
        ] {
            assert!(file(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn databases_and_services_set_their_own_backups() {
        let spec = parse_toml(
            "[databases.main]\nengine = 'postgres'\n[databases.main.backups]\nevery = '7d'\ndays = ['sunday']\nstart = 1\nkeep = { weekly = 2 }\nrewind = '7d'\n\n\
             [databases.cache]\nengine = 'redis'\nbackups = { every = '1h', hours = 24, bucket = { rewind = '30d' } }\n\n\
             [databases.plain]\nengine = 'postgres'\n",
        )
        .unwrap();
        let main = spec.services["main"].backups.unwrap();
        assert!(main.valid() && main.deployed);
        assert_eq!((main.every_hours, main.days, main.start), (168, 1 << 6, 1));
        assert_eq!(
            (main.keep.weekly, main.keep.daily, main.offsite_keep.weekly),
            (2, 0, 2)
        );
        assert_eq!((main.rewind_days, main.offsite_rewind_days), (7, 7));
        let cache = spec.services["cache"].backups.unwrap();
        assert_eq!(
            (
                cache.every_hours,
                cache.rewind_days,
                cache.offsite_rewind_days
            ),
            (1, 7, 30)
        );
        assert!(spec.services["plain"].backups.is_none());
        for bad in [
            "every = '3h'",
            "days = ['sun']",
            "days = []",
            "start = 24",
            "hours = 0",
            "rewind = '40d'",
            "keep = {}",
            "often = true",
        ] {
            let file =
                format!("[databases.main]\nengine = 'postgres'\n[databases.main.backups]\n{bad}\n");
            assert!(parse_toml(&file).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_files_written_by_terraform() {
        let spec = parse_toml(
            "[databases]\n[databases.main]\ncopies = 2\nengine = 'postgres'\nsynchronous = true\nversion = '18'\n\n\
             [jobs]\n[jobs.migrate]\nbefore = ['api']\ncommand = ['bin/migrate']\nfrom = 'api'\n\n\
             [services]\n[services.api]\ncopies = 2\nimage = 'ghcr.io/acme/api:3'\nport = 8080\nsecrets = ['API_KEY']\n\n\
             [services.api.databases]\nmain = 'shop'\n",
        )
        .unwrap();
        assert_eq!(spec.services["api"].copies, 2);
        assert!(spec.services["main"].synchronous);
        assert!(spec.jobs["migrate"].before.contains("api"));
    }

    #[test]
    fn jobs_from_a_service_share_its_redis() {
        let spec = parse_toml(
            "[databases.cache]\nengine = 'redis'\n\n\
             [services.api]\nimage = 'api'\nport = 3000\ndatabases = ['cache']\n\n\
             [jobs.migrate]\nfrom = 'api'\ncommand = ['migrate']\nbefore = ['api']\n",
        )
        .unwrap();
        assert!(spec.jobs["migrate"].databases.contains_key("cache"));
    }

    #[test]
    fn undeclared_projects_add_logins_and_own_the_names_they_use() {
        let root =
            "[deploy.github]\nowners = { acme = 7 }\n\n[databases.main]\nengine = 'postgres'\n";
        assert_eq!(
            github_trust(root).unwrap(),
            GithubTrust {
                owners: BTreeMap::from([("acme".to_owned(), 7)]),
                audience: "innos".into(),
                branches: vec!["main".into()],
                environments: BTreeMap::new(),
            }
        );
        let shop = "[services.api]\nbackground = true\nimage = 'api'\ndatabases = { main = 'shop' }\n\n\
                    [logins.main]\nshop-reader = { name = 'shop', access = 'read' }\n";
        let projects = BTreeMap::from([("shop".to_owned(), shop.to_owned())]);
        let spec = parse_toml(&merge(root, &projects).unwrap()).unwrap();
        assert_eq!(spec.project_of("api"), Some("shop"));
        assert_eq!(spec.logins("main")["shop-reader"].database, "shop");
        let claims = claims(&spec, &projects, &BTreeMap::new()).unwrap();
        assert_eq!(claims["main/shop"], "shop");

        let thief =
            "[services.peek]\nbackground = true\nimage = 'peek'\ndatabases = { main = 'shop' }\n";
        let both = BTreeMap::from([
            ("shop".to_owned(), shop.to_owned()),
            ("thief".to_owned(), thief.to_owned()),
        ]);
        let spec = parse_toml(&merge(root, &both).unwrap()).unwrap();
        let refused = super::claims(&spec, &both, &claims).unwrap_err();
        assert!(
            refused[0].message.contains("belongs to the shop project"),
            "{refused:?}"
        );
        let alone = BTreeMap::from([("thief".to_owned(), thief.to_owned())]);
        let spec = parse_toml(&merge(root, &alone).unwrap()).unwrap();
        assert!(
            super::claims(&spec, &alone, &claims).is_err(),
            "names stay owned after the owner leaves"
        );

        let doubled = BTreeMap::from([
            ("shop".to_owned(), shop.to_owned()),
            (
                "other".to_owned(),
                "[logins.main]\nshop-reader = 'other'\n".to_owned(),
            ),
        ]);
        assert!(merge(root, &doubled).is_err());
        let elsewhere = BTreeMap::from([("x".to_owned(), "[logins.nope]\nr = 'x'\n".to_owned())]);
        assert!(merge(root, &elsewhere).is_err());
        assert!(parse_toml("[deploy.github]\nowners = []\n").is_err());
    }

    #[test]
    fn merges_project_files_into_the_cluster_file() {
        let root = "[projects.shop]\n\n[databases.main]\nengine = 'postgres'\n";
        assert_eq!(declared_projects(root), BTreeSet::from(["shop".to_owned()]));
        assert!(parse_toml(root).unwrap().projects.contains_key("shop"));

        let shop = "[services.api]\nimage = 'ghcr.io/acme/api:1'\nport = 8080\ndatabases = { main = 'shop' }\n\n\
                    [jobs.migrate]\nfrom = 'api'\ncommand = ['migrate']\nbefore = ['api']\n";
        assert_eq!(
            project_names(shop),
            BTreeSet::from(["api".to_owned(), "migrate".to_owned()])
        );
        let merged = merge(
            root,
            &BTreeMap::from([("shop".to_owned(), shop.to_owned())]),
        )
        .unwrap();
        let spec = parse_toml(&merged).unwrap();
        assert_eq!(spec.project_of("api"), Some("shop"));
        assert_eq!(spec.project_of("main"), None);
        let job = spec.lookup("migrate");
        assert_eq!((job.from, job.project), (Some("api"), Some("shop")));
        assert!(spec.services.contains_key("main"));
        assert!(spec.services.contains_key("api"));
        assert!(spec.jobs.contains_key("migrate"));

        let clash = merge(
            root,
            &BTreeMap::from([(
                "shop".to_owned(),
                "[databases.main]\nengine = 'redis'\n".to_owned(),
            )]),
        )
        .unwrap_err();
        assert_eq!(clash[0].message, "main is already in the cluster file.");

        let both = merge(
            "[projects.a]\n[projects.b]\n",
            &BTreeMap::from([
                ("a".to_owned(), "[services.web]\nimage = 'a'\n".to_owned()),
                ("b".to_owned(), "[services.web]\nimage = 'b'\n".to_owned()),
            ]),
        )
        .unwrap_err();
        assert_eq!(both[0].message, "web is already in the a project.");

        let servers = merge(
            root,
            &BTreeMap::from([("shop".to_owned(), "[servers]\nmax = 3\n".to_owned())]),
        )
        .unwrap_err();
        assert!(servers[0].message.contains("not servers"));
        assert!(parse_toml("[projects.Bad]\n").is_err());
        assert!(parse_toml("[projects.shop]\nimage = 'x'\n").is_err());
    }

    #[test]
    fn databases_have_their_own_logins() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"
            logins = { analyst = { name = "shop", access = "read", hide = ["sessions"], connections = 3 }, admin = "shop" }

            [services.api]
            background = true
            image = "ghcr.io/acme/api:1"
            databases = { main = "shop" }
            "#,
        )
        .unwrap();
        let logins = spec.logins("main");
        assert_eq!(logins.len(), 3);
        assert_eq!(logins["analyst"].access, Access::Read);
        assert_eq!(logins["analyst"].database, "shop");
        assert_eq!(logins["analyst"].rules.connections, Some(3));
        assert_eq!(logins["admin"].access, Access::Full);
        assert!(!spec.users().any(|(name, _, _)| name == "analyst"));

        let about = |text: &str| -> Vec<String> {
            parse_toml(text)
                .err()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.message)
                .collect()
        };
        assert!(
            about("[databases.c]\nengine = \"redis\"\nlogins = { a = \"x\" }")[0]
                .contains("can't have its own logins")
        );
        assert!(
            about("[databases.m]\nengine = \"postgres\"\nlogins = { a = { access = \"read\" } }")
                [0]
            .contains("Say which database")
        );
        assert!(about("[databases.m]\nengine = \"postgres\"\nlogins = { a = { name = \"shop\", hide = [\"x\"] } }")[0].contains("only go with access"));
        assert!(
            about("[databases.m]\nengine = \"postgres\"\nlogins = { Bad = \"shop\" }")[0]
                .contains("lowercase letters")
        );
        assert!(
            about("[databases.m]\nengine = \"postgres\"\nlogins = { api = \"shop\" }\n[services.api]\nbackground = true\nimage = \"a\"\ndatabases = [\"m\"]")
                .iter()
                .any(|p| p.contains("api already uses this database"))
        );
    }

    #[test]
    fn reads_limits_on_a_database_login() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"

            [services.reports]
            background = true
            image = "ghcr.io/acme/reports:1"
            databases = { main = { name = "shop", access = "read", hide = ["sessions", "billing.cards"], hide_columns = { settings = ["api_key", "token"] }, connections = 5, statement_timeout = "30s" } }
            "#,
        )
        .unwrap();
        let rules = &spec.services["reports"].databases["main"].rules;
        assert_eq!(
            rules.hide,
            BTreeSet::from(["sessions".to_owned(), "billing.cards".to_owned()])
        );
        assert_eq!(rules.hide_columns["settings"].len(), 2);
        assert_eq!(rules.connections, Some(5));
        assert_eq!(rules.statement_timeout, Some(30));

        let about = |grant: &str, engine: &str| -> Vec<String> {
            parse_toml(&format!(
                "[databases.main]\nengine = \"{engine}\"\n[services.r]\nbackground = true\nimage = \"r\"\ndatabases = {{ main = {grant} }}"
            ))
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.message)
            .collect()
        };
        assert!(
            about(
                r#"{ access = "read", connections = 5, statement_timeout = "1m" }"#,
                "postgres"
            )
            .is_empty()
        );
        assert!(about(r#"{ connections = 5 }"#, "mysql").is_empty());
        assert!(
            about(r#"{ hide = ["sessions"] }"#, "postgres")[0]
                .contains("only go with access = \"read\"")
        );
        assert!(
            about(r#"{ access = "read", hide = ["sessions"] }"#, "mysql")[0]
                .contains("only work with Postgres")
        );
        assert!(
            about(
                r#"{ access = "read", hide = ["drop table x"] }"#,
                "postgres"
            )[0]
            .contains("isn't a table name")
        );
        assert!(
            about(
                r#"{ access = "read", hide_columns = { t = ["a-b"] } }"#,
                "postgres"
            )[0]
            .contains("isn't a column name")
        );
        assert!(
            about(
                r#"{ access = "read", hide = ["t"], hide_columns = { t = ["a"] } }"#,
                "postgres"
            )[0]
            .contains("already hidden")
        );
        assert!(about(r#"{ connections = 0 }"#, "postgres")[0].contains("Set connections"));
        assert!(
            about(r#"{ statement_timeout = "2d" }"#, "postgres")[0]
                .contains("Set statement_timeout")
        );
        assert!(about(r#"{ connections = 5 }"#, "redis")[0].contains("Redis is shared"));
    }

    #[test]
    fn databases_are_services_the_os_writes_itself() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"
            copies = 2

            [databases.cache]
            engine = "redis"

            [services.api]
            background = true
            image = "ghcr.io/acme/api:1"
            databases = ["main", "cache"]
            "#,
        )
        .unwrap();
        let main = &spec.services["main"];
        let db = main.database.as_ref().unwrap();
        assert_eq!((db.engine, db.version.as_str()), (Engine::Postgres, "18"));
        assert_eq!(
            main.secrets,
            ["PASSWORD", "TLS_CERT", "TLS_KEY"].map(str::to_owned)
        );
        assert!(main.tls);
        assert!(!spec.services["cache"].tls);
        assert_eq!(main.heal_after, Some(DATABASE_TAKEOVER));
        assert_eq!(main.source, Source::Database);
        assert!(main.container().is_none());
        assert_eq!(spec.services["cache"].heal_after, None);
        let own = Grant {
            database: "api".into(),
            access: Access::Full,
            rules: Rules::default(),
        };
        assert_eq!(
            spec.services["api"].databases,
            BTreeMap::from([
                ("cache".to_owned(), own.clone()),
                ("main".to_owned(), own.clone())
            ])
        );
        assert_eq!(
            spec.logins("main"),
            BTreeMap::from([("api".to_owned(), own)])
        );
        assert!(spec.logins("cache").is_empty());
    }

    #[test]
    fn services_share_a_database_server_with_their_own_accounts() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"

            [databases.cache]
            engine = "redis"

            [services.api]
            background = true
            image = "api"
            databases = ["main", "cache"]

            [services.worker]
            background = true
            image = "worker"
            databases = { main = "shop" }

            [services.reports]
            background = true
            image = "reports"
            databases = { main = { name = "shop", access = "read" } }

            [services.shop]
            background = true
            image = "shop"
            databases = ["main"]

            [services.billing]
            background = true
            image = "billing"
            databases = ["main"]
            "#,
        )
        .unwrap();
        let logins = spec.logins("main");
        assert_eq!(logins.len(), 5);
        assert_eq!(logins["worker"].database, "shop");
        assert_eq!(logins["worker"].access, Access::Full);
        assert_eq!(logins["reports"].access, Access::Read);
        assert_eq!(logins["billing"].database, "billing");

        let clash = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"

            [services.api]
            background = true
            image = "api"
            databases = { main = "billing" }

            [services.billing]
            background = true
            image = "billing"
            databases = { main = { name = "billing", access = "read" } }
            "#,
        )
        .unwrap_err();
        assert!(
            clash[0].message.contains("shares this service's name"),
            "{clash:?}"
        );
        assert!(parse_toml(
            "[databases.main]\nengine = \"postgres\"\n[services.a]\nbackground = true\nimage = \"a\"\ndatabases = { main = { access = \"write\" } }"
        )
        .is_err());

        let problems = parse_toml(
            r#"
            [databases.main]
            engine = "mysql"

            [databases.cache]
            engine = "redis"

            [services.app]
            background = true
            image = "x"
            databases = ["main"]

            [services.long]
            background = true
            image = "x"
            databases = { main = "a-name-that-is-far-too-long-for-mysql" }

            [services.named]
            background = true
            image = "x"
            databases = { cache = "mine" }
            "#,
        )
        .unwrap_err();
        let text: Vec<&str> = problems.iter().map(|p| p.message.as_str()).collect();
        assert!(
            text.iter()
                .any(|t| t.starts_with("mysql keeps the name app for itself"))
        );
        assert!(text.iter().any(|t| t.contains("up to 32")));
        assert!(text.iter().any(|t| t.starts_with("Redis is shared")));
    }

    #[test]
    fn databases_are_reached_only_by_services_that_use_them() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"

            [services.api]
            background = true
            image = "api"
            databases = ["main"]

            [services.admin]
            background = true
            image = "admin"
            reached_by = ["api"]

            [services.web]
            background = true
            image = "web"
            "#,
        )
        .unwrap();
        assert_eq!(
            spec.reachers("main"),
            Some(BTreeSet::from(["api".to_owned()]))
        );
        assert_eq!(
            spec.reachers("admin"),
            Some(BTreeSet::from(["api".to_owned()]))
        );
        assert_eq!(spec.reachers("web"), None);
        let problems =
            parse_toml("[services.a]\nbackground = true\nimage = \"a\"\nreached_by = [\"ghost\"]")
                .unwrap_err();
        assert_eq!(
            problems[0].message,
            "There's no service called ghost in the deploy file."
        );
    }

    #[test]
    fn numbered_copies_are_fixed_and_belong_to_own_services() {
        let spec = parse_toml(
            "[services.gateway]\nbackground = true\nimage = \"gateway\"\ncopies = 16\nnumbered = true",
        )
        .unwrap();
        let gateway = &spec.services["gateway"];
        assert!(gateway.numbered && gateway.stacks());
        assert_eq!(gateway.copies, 16);
        assert!(!gateway.needs_stacking());
        let problems = |text: &str| -> Vec<String> {
            parse_toml(text)
                .unwrap_err()
                .into_iter()
                .map(|p| p.message)
                .collect()
        };
        assert!(
            problems("[services.a]\nimage = \"a\"\nnumbered = true\ncopies = { max = 3 }")
                .contains(
                    &"Numbered copies need a fixed count, since each copy keeps its number."
                        .to_owned()
                )
        );
        assert!(
            problems("[services.a]\nfrom = \"store:memos\"\nnumbered = true")
                .contains(&"Only your own services can number their copies.".to_owned())
        );
        let web =
            parse_toml("[services.web]\nimage = \"web\"\nport = 80\ncopies = 2\nnumbered = true")
                .unwrap();
        assert!(web.services["web"].stacks() && !web.services["web"].stacked_before());
    }

    #[test]
    fn services_without_volumes_can_share_a_server() {
        let read = |extra: &str| {
            parse_toml(&format!("[services.web]\nimage = \"web\"\nport = 80\n{extra}"))
                .map(|spec| spec.services["web"].clone())
        };
        let web = read("copies = 5").unwrap();
        assert!(web.stacks() && !web.needs_stacking());
        assert!(read("copies = 20").unwrap().needs_stacking());
        assert!(!read("copies = 20").unwrap().past_old_limits());
        assert!(read("copies = 500").unwrap().past_old_limits());
        assert!(read("copies = { max = 21 }").unwrap().past_old_limits());
        assert!(read("copies = 501").is_err());
        assert!(read("copies = 50\nvolumes = { data = \"/data\" }").unwrap().past_old_limits());
        assert!(!read("copies = 5\nvolumes = { data = \"/data\" }").unwrap().past_old_limits());
        assert!(read("copies = 51\nvolumes = { data = \"/data\" }").is_err());
        assert!(read("copies = 3\non = [\"tower\", \"nas\"]").unwrap().needs_stacking());
        assert!(!read("copies = 2\non = [\"tower\", \"nas\"]").unwrap().needs_stacking());
        assert!(!read("copies = { max = 10 }").unwrap().needs_stacking());

        let volumes = "volumes = { data = \"/data\" }";
        assert!(!read(volumes).unwrap().stacks());
        assert!(read(&format!("{volumes}\ncopies = 3\non = [\"tower\", \"nas\"]")).is_err());
    }

    #[test]
    fn databases_can_be_on_cloud_disks() {
        let read = |more: &str| {
            parse_toml(&format!("[databases.main]\nengine = \"postgres\"\n{more}"))
                .map(|spec| (reading::needs(&spec), spec.services["main"].clone()))
        };
        let (needs, main) = read("disk = \"10g\"").unwrap();
        assert_eq!(main.disks, BTreeMap::from([("data".to_owned(), 10)]));
        assert_eq!((main.provider, main.heal_after), (None, Some(disks::HEAL)));
        assert!(needs.contains("cloud-disks") && needs.contains("database-disks"));
        let (_, pair) = read("disk = \"10g\"\ncopies = 2").unwrap();
        assert_eq!(pair.heal_after, Some(DATABASE_TAKEOVER));
        let from = "disk = { size = \"10g\", provider = \"acme\" }";
        let (_, provided) = read(&format!("{from}\n[disks.acme]\nurl = \"http://10.0.0.9\"")).unwrap();
        assert_eq!(provided.provider.as_deref(), Some("acme"));
        assert!(read(from).is_err());
        for bad in ["disk = \"9g\"", "disk = \"1500m\"", "disk = \"lots\"", "disk = { provider = \"acme\" }", "disk = true"] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn services_can_speak_http2() {
        let read = |text: &str| {
            parse_toml(&format!("[services.web]\n{text}")).map(|spec| spec.services["web"].h2c)
        };
        assert_eq!(read("image = \"web\"").ok(), Some(false));
        assert_eq!(read("image = \"web\"\nprotocol = \"http\"").ok(), Some(false));
        assert_eq!(read("image = \"web\"\nprotocol = \"h2c\"").ok(), Some(true));
        assert!(read("image = \"web\"\nprotocol = \"grpc\"").is_err());
        assert!(read("from = \"store:wiki\"\nprotocol = \"h2c\"").is_err());
    }

    #[test]
    fn services_can_do_their_own_encryption() {
        let read = |more: &str| {
            parse_toml(&format!(
                "[services.mail]\nimage = \"mail\"\nport = 8443\nprotocol = \"tls\"\n{more}\n\
                 [services.web]\nimage = \"web\"\nport = 80\ndomains = [\"example.com/api\"]"
            ))
        };
        let spec = read("domains = [\"*.mail.example.com\"]\nvisitors = { proxy = true, block = [\"203.0.113.7\"] }").unwrap();
        assert!(spec.services["mail"].sealed && !spec.services["web"].sealed);
        assert!(spec.is_sealed("*.mail.example.com") && !spec.is_sealed("example.com"));
        assert!(reading::needs(&spec).contains("own-encryption"));
        for (more, says) in [
            ("", "list one in domains"),
            ("domains = [\"example.com\"]", "web has a path"),
            ("domains = [\"a.example.com/x\"]", "can't see paths"),
            ("domains = [\"a.example.com\"]\ntunnel = \"${TOKEN}\"", "leave out tunnel"),
            ("domains = [\"a.example.com\"]\ncertificate = \"${CERTIFICATE}\"", "leave out tunnel and certificate"),
            ("domains = [\"a.example.com\"]\nvisitors = { limit = \"5/s\" }", "can't read requests"),
        ] {
            let problems = read(more).unwrap_err();
            assert!(problems.iter().any(|p| p.message.contains(says)), "{more}: {problems:?}");
        }
        assert!(address::covers_below("*.example.com", "a.b.example.com"));
        assert!(address::covers_below("*.example.com", "a.example.com"));
        assert!(!address::covers_below("*.example.com", "example.com"));
        assert!(!address::covers_below("*.example.com", "a.badexample.com"));
    }

    #[test]
    fn volumes_can_be_on_cloud_disks() {
        let read = |text: &str| {
            parse_toml(&format!("[services.web]\nimage = \"web\"\n{text}"))
                .map(|spec| spec.services["web"].clone())
        };
        let web = read("volumes = { data = { path = \"/data\", disk = \"10g\" } }").unwrap();
        assert_eq!(web.disks, BTreeMap::from([("data".to_owned(), 10)]));
        assert_eq!(web.container().unwrap().volumes["data"], "/data");
        assert_eq!(web.heal_after, Some(disks::HEAL));
        let plain = read("volumes = { data = \"/data\" }").unwrap();
        assert!(plain.disks.is_empty());
        assert_eq!(plain.container(), web.container());
        for bad in [
            "volumes = { data = { path = \"/data\", disk = \"1.5g\" } }",
            "volumes = { data = { path = \"/data\" } }",
            "volumes = { a = \"/a\", b = { path = \"/b\", disk = \"1g\" } }",
            "copies = 2\nvolumes = { data = { path = \"/data\", disk = \"10g\" } }",
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn services_say_what_they_need() {
        let read = |text: &str| parse_toml(text).map(|spec| spec.services["web"].room());
        let web = |extra: &str| format!("[services.web]\nimage = \"web\"\n{extra}");
        let room = |memory: u64, millis: u64| room::Room { memory: memory << 20, millis, gpus: 0 };
        assert!(read(&web("")).unwrap().is_nothing());
        assert_eq!(read(&web("memory = \"1g\"\ncpus = 0.5")).unwrap(), room(1024, 500));
        let both = "memory = \"1g\"\nneeds = { memory = \"256m\", cpus = 2 }";
        assert_eq!(read(&web(both)).unwrap(), room(256, 2000));
        assert!(read(&web("memory = \"1g\"\nneeds = { memory = \"2g\" }")).is_err());
        assert!(read(&web("needs = { memory = \"lots\" }")).is_err());
        assert!(read(&web("needs = { disk = \"1g\" }")).is_err());
        let store = "[services.web]\nfrom = \"store:memos\"\nneeds = { memory = \"1g\" }";
        assert_eq!(read(store).unwrap(), room(1024, 0));
        let database = "[databases.web]\nengine = \"redis\"\nneeds = { memory = \"1g\" }";
        assert_eq!(read(database).unwrap(), room(1024, 0));
    }

    #[test]
    fn stateless_services_start_their_new_copy_first() {
        let spec = parse_toml(
            r#"
            [services.api]
            image = "api"
            [services.files]
            image = "files"
            volumes = { data = "/data" }
            [services.worker]
            image = "worker"
            surge = false
            [services.gateway]
            image = "gateway"
            numbered = true
            [databases.main]
            engine = "postgres"
            "#,
        )
        .unwrap();
        let surges = |name: &str| spec.services[name].surge;
        assert!(surges("api"));
        assert!(!surges("files") && !surges("worker") && !surges("gateway") && !surges("main"));
        assert!(
            parse_toml(
                "[services.files]\nimage = \"files\"\nvolumes = { data = \"/data\" }\nsurge = true"
            )
            .is_err()
        );
    }

    #[test]
    fn only_postgres_with_a_standby_can_wait_for_it() {
        let spec =
            parse_toml("[databases.main]\nengine = \"postgres\"\ncopies = 2\nsynchronous = true")
                .unwrap();
        assert!(spec.services["main"].synchronous);
        let problems = parse_toml(
            "[databases.main]\nengine = \"postgres\"\nsynchronous = true\n[databases.cache]\nengine = \"redis\"\ncopies = 2\nsynchronous = true",
        )
        .unwrap_err();
        let text: Vec<&str> = problems.iter().map(|p| p.message.as_str()).collect();
        assert!(text.contains(&"Set copies = 2 so there's a standby to wait for."));
        assert!(text.contains(&"Only Postgres can wait for its standby. Remove synchronous."));
    }

    #[test]
    fn postgres_can_pool_its_connections() {
        let pool = |line: &str| {
            parse_toml(&format!("[databases.main]\nengine = \"postgres\"\n{line}"))
                .map(|spec| spec.services["main"].limits.pool)
                .map_err(|problems| problems[0].message.clone())
        };
        assert_eq!(pool(""), Ok(None));
        assert_eq!(pool("pool = false"), Ok(None));
        assert_eq!(pool("pool = true"), Ok(Some(20)));
        assert_eq!(pool("pool = { size = 60 }"), Ok(Some(60)));
        assert_eq!(pool("pool = { size = 100 }\nsettings = { max_connections = 300 }"), Ok(Some(100)));
        assert!(pool("pool = { size = 100 }").unwrap_err().contains("max_connections, which is 100"));
        assert!(pool("pool = { size = 0 }").is_err());
        assert!(pool("pool = { sise = 5 }").is_err());
        let redis = parse_toml("[databases.cache]\nengine = \"redis\"\npool = true").unwrap_err();
        assert!(redis[0].message.contains("Only Postgres has a connection pool"));
        let needs = |source: &str| reading::needs(&parse_toml(source).unwrap());
        assert!(needs("[databases.main]\nengine = \"postgres\"\npool = true").contains("pool"));
        assert!(!needs("[databases.main]\nengine = \"postgres\"").contains("pool"));
    }

    #[test]
    fn databases_must_exist_and_have_a_known_engine() {
        let problems = parse_toml(
            r#"
            [databases.old]
            engine = "mysql"
            version = "5.7"

            [databases.weird]
            engine = "mongo"

            [services.api]
            background = true
            image = "api"
            databases = ["missing", "web"]

            [services.web]
            background = true
            image = "web"
            "#,
        )
        .unwrap_err();
        let text: Vec<&str> = problems.iter().map(|p| p.message.as_str()).collect();
        assert!(text.contains(&"mysql 5.7 isn't available. Use 8.4 or 9.7."));
        assert!(text.contains(&"Set engine to \"postgres\", \"mysql\" or \"redis\"."));
        assert!(text.contains(&"There's no database called missing in the deploy file."));
        assert!(text.contains(&"web isn't a database. List databases from [databases]."));
    }

    #[test]
    fn reads_a_deploy_file() {
        let spec = parse_toml(
            r#"
            [services.immich]
            from = "store:immich"
            version = "1.122.0"
            on = "primary"
            embed = true
            settings = { TZ = "Europe/London", WORKERS = 2, FAST = true }

            [services.whoami]
            image = "traefik/whoami"
            port = 80
            on = ["tower", "nas"]
            copies = 2
            heal_after = "never"
            "#,
        )
        .unwrap();
        let immich = &spec.services["immich"];
        assert_eq!(immich.source, Source::Store("immich".into()));
        assert_eq!(immich.on, Placement::Primary);
        assert_eq!(immich.settings["WORKERS"], "2");
        assert_eq!(immich.settings["FAST"], "true");
        assert_eq!(immich.heal_after, Some(Duration::from_secs(600)));
        let whoami = &spec.services["whoami"];
        assert_eq!(whoami.port(), Some(80));
        assert!(!whoami.from_repo());
        assert_eq!(whoami.copies, 2);
        assert_eq!(whoami.heal_after, None);
        assert_eq!(
            whoami.on,
            Placement::Servers(vec!["tower".into(), "nas".into()])
        );
    }

    #[test]
    fn on_can_ask_for_labels() {
        let read = |on: &str| {
            parse_toml(&format!("[services.api]\nimage = \"api\"\non = {on}")).map(|spec| spec.services["api"].on.clone())
        };
        let on = read("{ ssd = true, rack = [1, \"2\"], arch = \"x86_64\" }").unwrap();
        let wanted = [("arch", vec!["amd64"]), ("rack", vec!["1", "2"]), ("ssd", vec!["true"])];
        let wanted = wanted.map(|(key, any)| (key.to_owned(), any.into_iter().map(str::to_owned).collect()));
        assert_eq!(on, Placement::Labels(wanted.into()));
        assert_eq!(on.describe(), "arch = amd64, rack = 1 or 2, ssd = true");
        for wrong in ["{}", "{ arch = \"mips\" }", "{ ssd = [] }", "{ ssd = 1.5 }", "{ zone = \"a b\" }"] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
        let labels = "[services.api]\nimage = \"api\"\non = { ssd = true }";
        assert!(reading::needs(&parse_toml(labels).unwrap()).contains(reading::LABELS));
        let servers = "[servers]\nmax = 2\nlabels = { pool = \"extra\" }\n[servers.digitalocean]\nregion = \"nyc3\"\nsize = \"s-2vcpu-4gb\"";
        let spec = parse_toml(servers).unwrap();
        assert!(reading::needs(&spec).contains(reading::LABELS));
        let new = spec.servers.unwrap().new_about(None);
        assert_eq!((new.arch.as_deref(), new.zone.as_deref()), (Some("amd64"), Some("nyc3")));
        assert!(parse_toml(&servers.replace("pool", "zone")).is_err());
    }

    #[test]
    fn services_built_from_the_repository() {
        let spec = parse_toml(
            r#"
            [services.immich]
            from = "store:immich"

            [services.backend]
            background = true
            build = { context = "backend", dockerfile = "Dockerfile.prod" }
            files = { "/etc/backend.toml" = "deploy/backend.toml" }
            on = "primary"
            copies = 2
            "#,
        )
        .unwrap();
        assert_eq!(spec.services["immich"].kind, Kind::Shown);
        let backend = &spec.services["backend"];
        assert_eq!(backend.kind, Kind::Background);
        assert_eq!(
            backend.container().unwrap().repo_paths(),
            ["backend/Dockerfile.prod", "deploy/backend.toml"]
        );
        assert_eq!(spec.from_repo(), vec!["backend"]);

        let clash =
            parse_toml("[services.x]\nfrom = \"store:x\"\n[databases.x]\nengine = \"redis\"");
        assert!(clash.is_err());
        assert!(parse_toml("[services.x]\nbuild = \"../outside\"").is_err());
        assert!(parse_toml("[services.x]\ncompose = \"a.yaml\"").is_err());
    }

    #[test]
    fn groups_and_secrets() {
        let spec = parse_toml(
            r#"
            [services.gateway]
            background = true
            image = "gateway"
            secrets = ["DB_PASSWORD", "API_KEY", "DB_PASSWORD"]
            env = { DSN = "postgres://app:${DB_PASSWORD}@main.innos/app" }

            [services.backend]
            background = true
            image = "backend"

            [services.mailer]
            background = true
            image = "mailer"
            group = "workers"
            "#,
        )
        .unwrap();
        assert_eq!(spec.group("gateway"), None);
        assert_eq!(spec.group("backend"), None);
        assert_eq!(spec.group("mailer").as_deref(), Some("workers"));
        assert_eq!(spec.services["gateway"].secrets, ["API_KEY", "DB_PASSWORD"]);
        assert!(parse_toml("[services.x]\nfrom = \"store:x\"\nsecrets = [\"A\"]").is_err());
        assert!(parse_toml("[services.x]\nimage = \"a\"\nsecrets = [\"lower\"]").is_err());
        assert!(parse_toml("[services.x]\nimage = \"a\"\ngroup = \"Bad Group\"").is_err());
        assert!(parse_toml("[services.x]\nimage = \"a\"\nenv = { A = \"${NOPE}\" }").is_err());
        assert!(parse_toml("[services.x]\nfrom = \"store:x\"\nimage = \"a\"").is_err());
        assert!(parse_toml("[services.x]\nimage = \"a\"\nsettings = { A = 1 }").is_err());
    }

    #[test]
    fn domains_are_checked_and_unique() {
        let spec = parse_toml(
            "[services.web]\nimage = \"a\"\ndomains = [\"App.Example.com\", \"www.example.com\"]",
        )
        .unwrap();
        assert_eq!(
            spec.services["web"].domains,
            ["app.example.com", "www.example.com"]
        );
        assert_eq!(spec.routes()["www.example.com"], "web");
        assert!(parse_toml("[services.web]\nimage = \"a\"\ndomains = [\"localhost\"]").is_err());
        assert!(parse_toml("[services.web]\nimage = \"a\"\ndomains = [\"10.0.0.1\"]").is_err());
        assert!(
            parse_toml(
                "[services.a]\nimage = \"a\"\ndomains = [\"x.example.com\"]\n[services.b]\nimage = \"b\"\ndomains = [\"x.example.com\"]"
            )
            .is_err()
        );
    }

    fn on(name: &str, domain: &str, more: &str) -> String {
        format!("[services.{name}]\nimage = 'a'\nport = 80\ndomains = ['{domain}']\n{more}\n")
    }

    #[test]
    fn nothing_new_takes_the_address_for_reads() {
        let source = |engine: &str| {
            format!("[databases.main]\nengine = '{engine}'\n[services.main-read]\nimage = 'a'\n")
        };
        let spec = parse_toml(&source("postgres")).unwrap();
        let clashes = spec.read_clashes(&BTreeSet::new());
        assert_eq!(clashes[0].service.as_deref(), Some("main-read"));
        let before = ["main".to_owned(), "main-read".to_owned()].into();
        assert!(spec.read_clashes(&before).is_empty());
        let spec = parse_toml(&source("redis")).unwrap();
        assert!(spec.read_clashes(&BTreeSet::new()).is_empty());
    }

    #[test]
    fn services_split_a_domain_by_path() {
        let spec = parse_toml(&(on("web", "Example.com", "") + &on("api", "example.com/api/", "")))
            .unwrap();
        assert_eq!(spec.routes()["example.com"], "web");
        assert_eq!(spec.routes()["example.com/api"], "api");
        assert!(spec.uses_host("example.com") && !spec.uses_host("example.com/api"));
        let same = on("web", "example.com/api", "") + &on("api", "example.com/api/", "");
        let problems = parse_toml(&same).unwrap_err();
        assert_eq!(problems[0].message, "example.com/api is already used by api.");
        assert!(reading::needs(&spec).contains("paths"));
        assert!(!reading::needs(&parse_toml(&on("web", "example.com", "")).unwrap()).contains("paths"));
    }

    #[test]
    fn projects_share_a_domain_only_when_the_cluster_file_says_so() {
        let file = |root: &str, shop: &str, blog: &str| {
            let projects = BTreeMap::from([
                ("shop".to_owned(), on("web", shop, "")),
                ("blog".to_owned(), on("posts", blog, "")),
            ]);
            parse_toml(&merge(root, &projects).unwrap())
        };
        for (shop, blog) in [
            ("example.com", "example.com/blog"),
            ("app.example.com", "*.example.com"),
            ("*.example.com/a", "*.example.com/b"),
        ] {
            assert_eq!(file("", shop, blog).unwrap_err().len(), 2, "{shop} {blog}");
        }
        assert!(file("", "example.com", "*.example.com").is_ok());
        assert!(file("", "example.com", "blog.example.com").is_ok());

        let one = "[projects.blog]\nshares = ['example.com']\n";
        let problems = file(one, "example.com", "example.com/blog").unwrap_err();
        assert_eq!(
            problems[0].message,
            "example.com overlaps with example.com in the blog project. To let them share it, add shares = [\"example.com\"] to [projects.shop] in the cluster file."
        );
        let both = format!("{one}[projects.shop]\nshares = ['Example.com']\n");
        let spec = file(&both, "example.com", "example.com/blog").unwrap();
        assert!(reading::needs(&spec).contains("shared-domains"));

        let cluster = on("main", "example.com", "");
        assert!(file(&cluster, "shop.com", "example.com/blog").is_err());
        assert!(file(&format!("{one}{cluster}"), "shop.com", "example.com/blog").is_ok());
        assert!(parse_toml("[projects.blog]\nshares = ['example.com/blog']\n").is_err());
        let own = BTreeMap::from([("shop".to_owned(), "[projects.shop]\nshares = ['a.com']\n".to_owned())]);
        assert!(merge("", &own).is_err());
    }

    #[test]
    fn a_domain_is_published_in_one_way() {
        let spec = parse_toml(&on("web", "*.example.com", "dns = '${CF}'")).unwrap();
        assert_eq!(spec.services["web"].dns.as_deref(), Some("CF"));
        let needs = reading::needs(&spec);
        assert!(needs.contains("dns") && needs.contains("wildcards"));
        for bad in [
            on("web", "example.com", "dns = 'plain'"),
            on("web", "example.com", "dns = '${CF}'\ntunnel = '${CF}'"),
            on("web", "example.com", "dns = '${CF}'") + &on("api", "example.com/api", "tunnel = '${CF}'"),
            on("web", "example.com", "dns = '${ONE}'") + &on("api", "other.com", "dns = '${TWO}'"),
            "[services.web]\nimage = 'a'\ndns = '${CF}'\n".to_owned(),
        ] {
            assert!(parse_toml(&bad).is_err(), "{bad}");
        }
        for good in [
            on("web", "example.com", "dns = '${CF}'") + &on("api", "example.com/api", "dns = '${CF}'"),
            on("web", "example.com", "dns = '${CF}'") + &on("api", "example.com/api", ""),
            on("web", "example.com", "dns = '${CF}'") + &on("api", "other.com", "tunnel = '${CF}'"),
        ] {
            assert!(parse_toml(&good).is_ok(), "{good}");
        }
    }

    #[test]
    fn explains_what_is_wrong() {
        let problems = parse_toml(
            r#"
            [services.Bad_Name]
            from = "store:x"

            [services.both]
            from = "store:a"
            image = "nginx"

            [services.many]
            from = "store:many"
            copies = 3
            on = ["tower"]
            heal_after = "soon"
            "#,
        )
        .unwrap_err();
        let about = |service: &str| {
            problems
                .iter()
                .filter(|p| p.service.as_deref() == Some(service))
                .count()
        };
        assert_eq!(about("Bad_Name"), 1);
        assert_eq!(about("both"), 1);
        assert_eq!(about("many"), 2);
        assert!(parse_toml("[services.x]\nfrom = \"store:x\"\ncolor = \"red\"").is_err());
        assert!(parse_toml("not toml at all [").is_err());
    }

    #[test]
    fn copies_can_be_a_range_that_follows_load() {
        let spec = parse_toml(
            r#"
            [services.web]
            background = true
            image = "nginx"
            copies = { min = 2, max = 8, cpu = "60%" }

            [services.worker]
            background = true
            image = "worker"
            copies = { max = 4, memory = 80 }

            [services.fixed]
            background = true
            image = "nginx"
            copies = 3
            "#,
        )
        .unwrap();
        let web = &spec.services["web"];
        assert_eq!(web.copies, 2);
        assert_eq!(
            web.scale,
            Some(Scale {
                min: 2,
                max: 8,
                cpu: Some(60),
                ..Default::default()
            })
        );
        let worker = spec.services["worker"].scale.clone().unwrap();
        assert_eq!((worker.min, worker.cpu, worker.memory), (1, None, Some(80)));
        assert_eq!(spec.services["fixed"].scale, None);
        let scaled = spec.scaled(&BTreeMap::from([("web".into(), 12), ("worker".into(), 3)]));
        assert_eq!(scaled.services["web"].copies, 8);
        assert_eq!(scaled.services["worker"].copies, 3);
        assert_eq!(scaled.services["fixed"].copies, 3);
    }

    #[test]
    fn copies_can_follow_requests_or_a_number_the_service_reports() {
        let spec = parse_toml(
            r#"
            [services.web]
            image = "web"
            port = 3000
            domains = ["acme.com"]
            copies = { max = 8, requests = 100 }

            [services.worker]
            background = true
            image = "worker"
            copies = { max = 4, metric = { port = 9100, name = "queue_depth", target = 50, shared = true } }
            "#,
        )
        .unwrap();
        let web = spec.services["web"].scale.clone().unwrap();
        assert_eq!((web.cpu, web.requests), (None, Some(100)));
        let metric = spec.services["worker"].scale.clone().unwrap().metric.unwrap();
        assert_eq!((metric.path.as_str(), metric.port, metric.shared), ("/metrics", 9100, true));
        assert!(reading::needs(&spec).contains("scale-on-load"));

        for (copies, says) in [
            ("requests = 100", "domains"),
            ("requests = 0", "in a second"),
            ("metric = { name = \"busy\", target = 5 }", "port of metric"),
            ("metric = { port = 80, name = \"not ok\", target = 5 }", "name of metric"),
            ("metric = { port = 80, name = \"busy\", target = 0 }", "target of metric"),
            ("metric = { port = 80, path = \"x\", name = \"busy\", target = 5 }", "path of metric"),
        ] {
            let source = format!(
                "[services.worker]\nbackground = true\nimage = \"worker\"\ncopies = {{ max = 4, {copies} }}"
            );
            let problems = parse_toml(&source).unwrap_err();
            assert!(problems.iter().any(|p| p.message.contains(says)), "{copies}: {problems:?}");
        }
    }

    #[test]
    fn only_your_own_services_scale_and_ranges_must_make_sense() {
        let problems = parse_toml(
            r#"
            [services.photos]
            from = "store:immich"
            copies = { max = 3 }

            [services.upside]
            background = true
            image = "nginx"
            copies = { min = 4, max = 2 }

            [services.greedy]
            background = true
            image = "nginx"
            copies = { max = 501, cpu = "100%" }
            "#,
        )
        .unwrap_err();
        let about = |service: &str| {
            problems
                .iter()
                .filter(|p| p.service.as_deref() == Some(service))
                .count()
        };
        assert_eq!(about("photos"), 1);
        assert_eq!(about("upside"), 1);
        assert_eq!(about("greedy"), 2);
    }

    #[test]
    fn a_service_can_sleep_when_nobody_uses_it() {
        let spec = parse_toml(
            r#"
            [services.web]
            background = true
            image = "nginx"
            port = 80
            copies = { min = 0, max = 5, idle = "30m" }

            [services.api]
            background = true
            image = "nginx"
            port = 80
            copies = { min = 0, max = 2 }
            "#,
        )
        .unwrap();
        let idle = |name: &str| spec.services[name].scale.as_ref().unwrap().idle;
        assert_eq!((idle("web"), idle("api")), (Some(1800), Some(900)));
        assert_eq!(spec.services["web"].copies, 1);
        let count = |scaled: &[(String, u16)]| spec.clone().scaled(&scaled.iter().cloned().collect()).services["web"].copies;
        assert_eq!((count(&[]), count(&[("web".into(), 0)])), (1, 0));

        let problems = parse_toml(
            r#"
            [services.open]
            image = "nginx"
            port = 80
            copies = { min = 0, max = 5 }

            [services.portless]
            background = true
            image = "nginx"
            copies = { min = 0, max = 5 }

            [services.hasty]
            background = true
            image = "nginx"
            port = 80
            copies = { min = 0, max = 5, idle = "5s" }

            [services.awake]
            background = true
            image = "nginx"
            port = 80
            copies = { min = 1, max = 5, idle = "15m" }
            "#,
        )
        .unwrap_err();
        let mut services: Vec<_> = problems.iter().filter_map(|p| p.service.as_deref()).collect();
        services.sort();
        assert_eq!(services, ["awake", "hasty", "open", "portless"], "{problems:?}");
    }

    #[test]
    fn a_deploy_file_can_say_where_to_make_servers() {
        let spec = parse_toml(
            r#"
            [services.web]
            background = true
            image = "nginx"
            copies = { max = 10 }

            [servers]
            max = 5
            [servers.digitalocean]
            region = "nyc3"
            size = "s-2vcpu-4gb"
            "#,
        )
        .unwrap();
        assert_eq!(spec.servers.unwrap().max, 5);
        let problems = parse_toml("[servers]\nmax = 5\n").unwrap_err();
        assert_eq!(problems[0].service, None);
    }
}
