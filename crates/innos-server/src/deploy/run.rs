use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::api::{relayed, relayed_json};
use crate::node::{Hosted, Node};
use crate::services::policies::Policies as _;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::{interval, sleep};

use super::{
    Kind, Reading, Source, Spec,
    git::Git,
    parse_toml,
    plan::{Held, Installed, Plan, Server as Member, Step, World, plan},
};
use crate::{
    cluster::{About, Commit, DeployChange, DeployState, Health, Origin, ReleaseStatus, Repository, Waiting},
    copies::robot,
};
use innos::{
    error::{AppError, Result},
};

use crate::{
    vaults::{Place, ServiceVaults as _},
    visits::sha256,
};

const EVERY: Duration = Duration::from_secs(15);
const STEP_RETRY: Duration = Duration::from_secs(15);
const SAME_STEP_AFTER: Duration = Duration::from_secs(10);
const RECENT: Duration = Duration::from_secs(30);
const ROLLOUTS_PER_SERVER: usize = 4;
const RETRIES_PER_SERVER: usize = 2;
const STEP_RETRY_CAP: Duration = Duration::from_secs(10 * 60);
const PLACE_WAIT: u64 = 3 * 60;
const SECRETS_WAIT: u64 = 10;
const VAULT_WAIT: u64 = 3 * 60;
const PULL_EVERY: Duration = Duration::from_secs(5 * 60);
const ACCOUNTS_EVERY: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, Default, Serialize)]
pub struct Activity {
    pub working_on: Option<String>,
    pub rolling: BTreeMap<String, String>,
    pub failures: BTreeMap<String, String>,
    pub unused: BTreeMap<String, Vec<String>>,
    pub checked_at: Option<u64>,
    pub git: Option<Pulled>,
    pub databases: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Pulled {
    pub checked_at: u64,
    pub commit: Option<String>,
    pub error: Option<String>,
}

struct Rollout {
    step: Step,
    text: String,
    servers: BTreeSet<u64>,
    revision: Option<String>,
    database: bool,
}

#[derive(Default)]
struct Rollouts {
    release: Option<u64>,
    running: BTreeMap<String, Rollout>,
    failing: BTreeMap<String, (Step, u32, Instant)>,
    tried: Vec<(Step, Instant)>,
    failed: BTreeSet<String>,
    busy: BTreeSet<String>,
}

impl Rollouts {
    fn start(&mut self, release: Option<u64>, steps: &[Step], now: Instant) {
        let running = &self.running;
        self.failing
            .retain(|service, (step, ..)| running.contains_key(service) || steps.contains(step));
        self.tried.retain(|(_, at)| now.duration_since(*at) < RECENT);
        if self.release != release {
            self.release = release;
            self.failed.clear();
            self.busy.clear();
            self.tried.clear();
            for (_, _, until) in self.failing.values_mut() {
                *until = now;
            }
        }
    }

    fn waits(&self, step: &Step, now: Instant) -> bool {
        self.failing
            .get(step.service())
            .is_some_and(|(failed, _, until)| failed == step && now < *until)
            || self
                .tried
                .iter()
                .any(|(tried, at)| tried == step && now.duration_since(*at) < SAME_STEP_AFTER)
    }

    fn room(&self, service: &str, servers: &BTreeSet<u64>) -> bool {
        let limit = match self.failing.contains_key(service) {
            true => RETRIES_PER_SERVER,
            false => ROLLOUTS_PER_SERVER,
        };
        servers.iter().all(|id| {
            self.running
                .values()
                .filter(|rollout| rollout.servers.contains(id))
                .count()
                < limit
        })
    }

    fn worked(&mut self, step: &Step, now: Instant) {
        self.failing.remove(step.service());
        self.failed.remove(step.service());
        self.busy.remove(step.service());
        self.tried.push((step.clone(), now));
    }

    fn failed(&mut self, step: &Step, error: &AppError, now: Instant) {
        let service = step.service().to_owned();
        self.tried.push((step.clone(), now));
        if matches!(error, AppError::Api(_, "busy")) {
            self.failed.remove(&service);
            self.busy.insert(service);
            return;
        }
        self.busy.remove(&service);
        self.failed.insert(service.clone());
        if !matches!(error, AppError::Failed { shown: true, .. }) {
            return;
        }
        let tries = match self.failing.get(&service) {
            Some((failed, tries, _)) if failed == step => tries + 1,
            _ => 1,
        };
        let wait = (STEP_RETRY * 2u32.pow(tries.min(10) - 1)).min(STEP_RETRY_CAP);
        self.failing.insert(service, (step.clone(), tries, now + wait));
    }
}

type Retries = BTreeMap<(String, u64), (u32, Instant)>;

#[derive(Default)]
pub struct Deployer {
    pub front: Arc<crate::entry::Front>,
    offline: Mutex<(Option<u64>, BTreeMap<u64, Instant>)>,
    seeding: Arc<Mutex<BTreeSet<(String, u64)>>>,
    switching: Mutex<BTreeSet<String>>,
    drifting: Mutex<BTreeMap<(String, u64), Instant>>,
    retry: Arc<Mutex<Retries>>,
    rollouts: Mutex<Rollouts>,
    pub(super) finished: tokio::sync::Notify,
    said: Mutex<BTreeMap<String, (&'static str, Instant)>>,
    activity: Mutex<Activity>,
    accounts: Mutex<BTreeMap<String, (String, Instant)>>,
    generations: Mutex<BTreeMap<String, u64>>,
    versions: Mutex<BTreeMap<String, String>>,
    following: Mutex<BTreeMap<String, BTreeSet<u64>>>,
    positions: Mutex<BTreeMap<String, u64>>,
    seen_in: Mutex<Option<u64>>,
    pub scaler: super::scale::Scaler,
    pub(super) watch: super::rollout::Watch,
    pub autoscaler: crate::autoscale::Autoscaler,
    pub(super) machines: super::providers::Machines,
    pub(super) platforms: super::platforms::Platforms,
}

impl Deployer {
    pub fn activity(&self) -> Activity {
        let mut activity = self.activity.lock().unwrap().clone();
        activity.rolling = self
            .rollouts
            .lock()
            .unwrap()
            .running
            .iter()
            .map(|(service, rollout)| (service.clone(), rollout.text.clone()))
            .collect();
        let mut texts = activity.rolling.values();
        activity.working_on = texts.next().map(|first| match texts.len() {
            0 => first.clone(),
            more => format!("{first} (and {more} more)"),
        });
        activity
    }

    pub(super) fn offline_for(&self, server: u64) -> Duration {
        let offline = self.offline.lock().unwrap();
        offline.1.get(&server).map_or(Duration::ZERO, Instant::elapsed)
    }

    fn rolling(&self) -> BTreeMap<String, BTreeSet<u64>> {
        self.rollouts
            .lock()
            .unwrap()
            .running
            .iter()
            .map(|(service, rollout)| (service.clone(), rollout.servers.clone()))
            .collect()
    }

    /// Another server may have led since, so what was seen in an earlier term can't decide a takeover.
    fn lead_in(&self, term: Option<u64>) {
        let mut seen_in = self.seen_in.lock().unwrap();
        if term.is_some() && *seen_in == term {
            return;
        }
        *seen_in = term;
        self.following.lock().unwrap().clear();
        self.positions.lock().unwrap().clear();
        self.versions.lock().unwrap().clear();
        self.drifting.lock().unwrap().clear();
    }

    fn switching(&self, service: &str) -> bool {
        self.switching.lock().unwrap().contains(service)
    }

    fn joining(&self, service: &str) -> BTreeSet<u64> {
        let seeding = self.seeding.lock().unwrap();
        seeding.iter().filter(|(name, _)| name == service).map(|(_, id)| *id).collect()
    }

    fn worth_saying(&self, service: &str, what: &'static str) -> bool {
        let mut said = self.said.lock().unwrap();
        let again = said
            .get(service)
            .is_none_or(|(last, at)| *last != what || at.elapsed() >= RECENT);
        if again {
            said.insert(service.to_owned(), (what, Instant::now()));
        }
        again
    }

    fn shown(&self) -> String {
        let mut activity = self.activity();
        activity.checked_at = None;
        if let Some(git) = activity.git.as_mut() {
            git.checked_at = 0;
        }
        serde_json::to_string(&activity).unwrap_or_default()
    }

    fn tell_if_changed(&self, before: &str) {
        if self.shown() != before {
            innos::changes::emit(&["deploy", "services"]);
        }
    }
}

fn client() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

const ASK_WAIT: Duration = Duration::from_secs(10);
const GONE_CHECK: Duration = Duration::from_millis(250);

fn unanswered() -> AppError {
    AppError::Api(axum::http::StatusCode::BAD_GATEWAY, "server_unreachable")
}

pub(super) async fn ask(server: &Hosted, on: u64, path: &str) -> Result<Value> {
    let asked = async {
        relayed_json(relayed(server, on, &robot(), client(), "GET", path.to_owned(), None).await?)
            .await
    };
    let gone = async {
        while !server.cluster.unreachable(on) {
            sleep(GONE_CHECK).await;
        }
    };
    tokio::select! {
        answered = tokio::time::timeout(ASK_WAIT, asked) => answered.map_err(|_| unanswered())?,
        () = gone => Err(unanswered()),
    }
}

pub(crate) async fn send(
    server: &Hosted,
    on: u64,
    method: &str,
    path: String,
    body: Value,
) -> Result<()> {
    relayed(server, on, &robot(), client(), method, path, Some(body)).await?;
    Ok(())
}

/// What's installed anywhere in the cluster, or nothing if a server couldn't say.
pub async fn installed(server: &Hosted) -> Result<Option<BTreeSet<String>>> {
    let world = world_seen(server, Look::Services).await?;
    let all = world.servers.iter().filter(|s| !s.witness).all(|s| world.listed.contains(&s.id));
    let names = world.services.into_values().flatten().map(|service| service.name);
    Ok(all.then(|| names.collect()))
}

pub async fn world(server: &Hosted) -> Result<World> {
    world_seen(server, Look::Strict).await
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Look {
    Strict,
    Loose,
    Services,
    Servers,
}

pub(super) async fn world_seen(server: &Hosted, look: Look) -> Result<World> {
    let rolling = server.deployer.rolling();
    let view = server.cluster.view().await?.ok_or(AppError::Api(
        axum::http::StatusCode::NOT_FOUND,
        "no_cluster",
    ))?;
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let making = server
        .cluster
        .read_deploy(&state)
        .spec()
        .and_then(|spec| spec.servers.clone());
    let mut about = server.cluster.about().await;
    let now = Instant::now();
    let mut world = World {
        placed: state.placed,
        numbers: state.numbers,
        disks: state.disks,
        retired: state.retired,
        hurry: state.hurry,
        writers: state
            .writers
            .iter()
            .map(|(service, w)| (service.clone(), w.server))
            .collect(),
        rolling,
        new_server: server.deployer.autoscaler.new_server(),
        stacks: server
            .cluster
            .lacking(&[super::reading::STACKED_COPIES].into())
            .await
            .is_empty(),
        ..World::default()
    };
    let leading = server.cluster.leading().await;
    let term = server.cluster.term().await;
    let traffic = server.cluster.traffic_state().await.unwrap_or_default();
    let made = server.cluster.autoscale_state().await.unwrap_or_default();
    let (temporary, mut draining) = (made.temporary(), made.draining());
    if let Some(node) = server
        .cluster
        .maintenance_state()
        .await
        .and_then(|m| m.draining())
    {
        draining.insert(node);
    }
    let mut hardware = server.cluster.hardware().await;
    for listed in &view.servers {
        let Ok(id) = listed.id.parse::<u64>() else {
            continue;
        };
        let up = listed.health == Health::Up;
        let offline_for = {
            let mut guard = server.deployer.offline.lock().unwrap();
            let (seen_in, offline) = &mut *guard;
            if *seen_in != term {
                *seen_in = term;
                offline.clear();
            }
            if up {
                offline.remove(&id);
                Duration::ZERO
            } else if leading {
                now - *offline.entry(id).or_insert(now)
            } else {
                offline
                    .get(&id)
                    .map_or(Duration::ZERO, |since| now - *since)
            }
        };
        let (room, machine) = hardware.remove(&id).unwrap_or_default();
        let mut about = about.remove(&id).unwrap_or_default().all();
        if let Some(making) = making.as_ref().filter(|_| temporary.contains(&id)) {
            for (key, value) in &making.labels {
                about.labels.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        world.servers.push(Member {
            id,
            name: listed.name.clone(),
            up,
            offline_for,
            primary: listed.primary,
            entry_only: traffic.entries.get(&id).is_some_and(|e| e.only),
            temporary: temporary.contains(&id),
            draining: listed.empty || draining.contains(&id),
            witness: listed.witness,
            room,
            machine,
            machines: BTreeMap::new(),
            about,
            disk: listed.disk.map(crate::space::Space::level).unwrap_or_default(),
        });
    }
    let before = world.servers.iter().find(|s| s.temporary).map(|s| &s.about);
    world.new_about = making.map(|making| making.new_about(before));
    if look == Look::Servers {
        return Ok(world);
    }
    let asked = futures_util::future::join_all(world.servers.iter().filter(|s| s.up).map(|s| {
        let id = s.id;
        async move {
            let services = ask(server, id, "/api/services").await;
            let backups = match look {
                Look::Services => Ok(Value::Null),
                _ => ask(server, id, "/api/backups").await,
            };
            (id, services, backups)
        }
    }))
    .await;
    for (id, services, backups) in asked {
        let services = match services {
            Ok(services) => services,
            Err(error) if look == Look::Strict => {
                tracing::debug!(%error, server = id, "listing services for a deploy");
                return Err(AppError::Api(
                    axum::http::StatusCode::BAD_GATEWAY,
                    "server_unreachable",
                ));
            }
            Err(_) => {
                if let Some(member) = world.servers.iter_mut().find(|s| s.id == id) {
                    member.up = false;
                }
                continue;
            }
        };
        world.listed.insert(id);
        let installed = services
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|service| {
                Some(Installed {
                    name: service["name"].as_str()?.to_owned(),
                    version: service["version"].as_str().map(str::to_owned),
                    settings: serde_json::from_value(service["settings"].clone()).ok(),
                    background: service["background"].as_bool().unwrap_or(false),
                    revision: service["revision"].as_str().map(str::to_owned),
                    status: service["status"].as_str().unwrap_or("unknown").to_owned(),
                    database: service["database"].as_str().map(str::to_owned),
                    on_disk: service["on_disk"].as_bool().unwrap_or(false),
                    running: service["containers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|c| c["state"] == "running" && c["beside"].is_null())
                        .count(),
                })
            })
            .collect();
        world.services.insert(id, installed);
        for backup in backups
            .ok()
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(service), Some(backup_id)) = (backup["service"].as_str(), backup["id"].as_str())
            else {
                continue;
            };
            world.backups.entry(service.to_owned()).or_default().push(Held {
                server: id,
                id: backup_id.to_owned(),
                created_at: backup["created_at"].as_u64().unwrap_or(0),
            });
        }
    }
    Ok(world)
}

pub(crate) fn hex(text: &str) -> String {
    sha256(text)
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn deployed_commit(state: &DeployState) -> Option<&str> {
    match state.deployed.as_ref().map(|d| &d.origin) {
        Some(Origin::Git { commit }) => Some(commit),
        _ => None,
    }
}

#[derive(Clone, Debug, Default)]
pub struct Secrets {
    pub values: BTreeMap<String, BTreeMap<String, (String, Place)>>,
    pub env: BTreeMap<String, BTreeMap<String, String>>,
    pub accounts: BTreeMap<String, BTreeMap<String, String>>,
    // Kept apart from env so adding them didn't restart every service that uses a database.
    pub reads: BTreeMap<String, BTreeMap<String, String>>,
    pub api: BTreeMap<String, BTreeMap<String, String>>,
    pub locked: bool,
}

impl Secrets {
    pub fn env_with_reads(&self, service: &str) -> BTreeMap<String, String> {
        let mut env = self.reads.get(service).cloned().unwrap_or_default();
        env.extend(self.env.get(service).cloned().unwrap_or_default());
        env.extend(self.api.get(service).cloned().unwrap_or_default());
        env
    }

    pub fn for_service(&self, service: &str) -> BTreeMap<String, String> {
        self.values
            .get(service)
            .into_iter()
            .flatten()
            .map(|(name, (value, _))| (super::env_name(name).to_owned(), value.clone()))
            .collect()
    }

    fn fill(&self, world: &mut World) {
        world.locked = self.locked;
        world.api = self.api.keys().cloned().collect();
        world.secrets = self
            .values
            .iter()
            .map(|(service, found)| (service.clone(), found.keys().cloned().collect()))
            .collect();
        world.accounts = self
            .accounts
            .iter()
            .map(|(db, found)| (db.clone(), found.keys().cloned().collect()))
            .collect();
    }
}

pub async fn secrets(server: &Hosted, spec: &Spec) -> Secrets {
    let mut found = Secrets::default();
    let ca = if spec.services.values().any(|s| s.tls) {
        match server
            .vaults
            .server_secret(crate::databases::tls::CA_CERT)
            .await
        {
            Ok(Some(ca)) => Some(ca),
            Ok(None) | Err(_) => {
                found.locked = true;
                None
            }
        }
    } else {
        None
    };
    let api = spec.api_users();
    if !api.is_empty() {
        match server.vaults.server_secret(crate::service_api::KEY).await {
            Ok(Some(key)) => {
                for name in api {
                    let service = spec.rollouts.from.get(&name).unwrap_or(&name);
                    let env = crate::service_api::env(&key, service);
                    found.api.insert(name, env);
                }
            }
            Ok(None) | Err(_) => found.locked = true,
        }
    }
    for (service, wanted, _) in spec.users() {
        if wanted.is_empty() {
            continue;
        }
        match server.vaults.resolve_in(&spec.lookup(service), wanted).await {
            Ok(values) => {
                found.values.insert(service.clone(), values);
            }
            Err(error) => {
                tracing::debug!(%error, service, "reading a service's secrets");
                found.locked = true;
            }
        }
    }
    for db in spec.services.keys() {
        let logins = spec.logins(db);
        if logins.is_empty() {
            continue;
        }
        let names: Vec<String> = logins
            .keys()
            .map(|l| crate::databases::login_secret(l))
            .collect();
        match server.vaults.resolve_for(db, &names).await {
            Ok(values) => {
                let passwords = logins
                    .into_keys()
                    .filter_map(|login| {
                        let secret = crate::databases::login_secret(&login);
                        Some((login, values.get(&secret)?.0.clone()))
                    })
                    .collect();
                found.accounts.insert(db.clone(), passwords);
            }
            Err(error) => {
                tracing::debug!(%error, db, "reading database accounts");
                found.locked = true;
            }
        }
    }
    for (service, _, databases) in spec.users() {
        let uses: Option<Vec<_>> = databases
            .iter()
            .map(|(db, grant)| {
                let engine = spec.services.get(db)?.database.as_ref()?.engine;
                let password = match engine {
                    crate::databases::Engine::Redis => {
                        found.values.get(db)?.get("PASSWORD")?.0.clone()
                    }
                    _ => found.accounts.get(db)?.get(service)?.clone(),
                };
                let tls = spec.services.get(db).is_some_and(|d| d.tls);
                Some(crate::databases::Use {
                    server: db.clone(),
                    called: spec.short_for(service, db).to_owned(),
                    engine,
                    user: service.clone(),
                    database: grant.database.clone(),
                    password,
                    ca: ca.clone().filter(|_| tls),
                    pooled: spec.services.get(db).is_some_and(|d| d.limits.pool.is_some()),
                })
            })
            .collect();
        if let Some(uses) = uses.filter(|u| !u.is_empty()) {
            let taken = |name: &str| spec.services.contains_key(name);
            found
                .reads
                .insert(service.clone(), crate::databases::read_env_for(&uses, taken));
            found
                .env
                .insert(service.clone(), crate::databases::env_for(&uses));
        }
    }
    found
}

pub async fn set_up_databases(server: &Hosted, spec: &Spec) -> Result<()> {
    let ca = match spec.services.values().any(|s| s.tls) {
        true => Some(services_ca(server).await?),
        false => None,
    };
    for (service, wanted) in &spec.services {
        if wanted.database.is_none() {
            continue;
        }
        if wanted.tls
            && let Some((ca, ca_key)) = &ca
        {
            certify(server, service, &spec.other_names(service), ca, ca_key).await?;
        }
        let mut names = wanted.secrets.clone();
        names.extend(
            spec.logins(service)
                .keys()
                .map(|l| crate::databases::login_secret(l)),
        );
        let have = server.vaults.resolve_for(service, &names).await?;
        for name in &names {
            if name == crate::databases::tls::CERT || name == crate::databases::tls::KEY {
                continue;
            }
            if !matches!(have.get(name), Some((_, Place::Service))) {
                server
                    .vaults
                    .set_service_secret(service, name, &crate::databases::password())
                    .await?;
            }
        }
    }
    Ok(())
}

async fn services_ca(server: &Hosted) -> Result<(String, String)> {
    use crate::databases::tls;
    let found = (
        server.vaults.server_secret(tls::CA_CERT).await?,
        server.vaults.server_secret(tls::CA_KEY).await?,
    );
    if let (Some(cert), Some(key)) = found {
        return Ok((cert, key));
    }
    let (cert, key) = tls::new_ca()?;
    crate::offsite::set_secret(server, tls::CA_KEY, &key).await?;
    crate::offsite::set_secret(server, tls::CA_CERT, &cert).await?;
    tracing::info!("made the certificate authority for database connections");
    Ok((cert, key))
}

async fn certify(server: &Hosted, service: &str, others: &[String], ca: &str, ca_key: &str) -> Result<()> {
    use crate::databases::tls;
    let names = [tls::CERT, tls::KEY, tls::ISSUER].map(str::to_owned);
    let have = server.vaults.resolve_for(service, &names).await?;
    let (issuer, older) = (tls::issued_id(ca), tls::issuer_id(ca));
    let held = have.get(tls::ISSUER).map(|(id, _)| id);
    // Servers that haven't updated would keep replacing a newer certificate, so it waits for them.
    let good = held == Some(&issuer)
        || (held == Some(&older)
            && !server
                .cluster
                .lacking(&[super::reading::READ_ADDRESSES].into())
                .await
                .is_empty());
    let current =
        good && names.iter().all(|name| matches!(have.get(name), Some((_, Place::Service))));
    if current {
        return Ok(());
    }
    let (cert, key) = tls::issue(service, others, ca_key)?;
    let vaults = &server.vaults;
    vaults.set_service_secret(service, tls::KEY, &key).await?;
    vaults.set_service_secret(service, tls::CERT, &cert).await?;
    vaults.set_service_secret(service, tls::ISSUER, &issuer).await?;
    tracing::info!(service, "gave the database a certificate");
    Ok(())
}

pub fn revisions(spec: &Spec, state: &DeployState, secrets: &Secrets) -> BTreeMap<String, String> {
    revisions_at(spec, deployed_commit(state), secrets)
}

fn on_disks(service: &super::ServiceSpec) -> String {
    let disks: Vec<&str> = service.disks.keys().map(String::as_str).collect();
    match disks.is_empty() {
        true => String::new(),
        false => format!("\ndisks {}", disks.join(",")),
    }
}

pub fn revisions_at(
    spec: &Spec,
    commit: Option<&str>,
    secrets: &Secrets,
) -> BTreeMap<String, String> {
    spec.services
        .iter()
        .filter_map(|(name, service)| {
            let base = match &service.source {
                Source::Store(_) => return None,
                Source::Database => {
                    let mut text = service.database.as_ref()?.compose_with(
                        &service.settings,
                        service.tls,
                        &service.limits,
                    );
                    text.push_str(&on_disks(service));
                    hex(&text)
                }
                Source::Container(container) => {
                    let mut text = serde_json::to_string(container).ok()?;
                    text.push_str(&on_disks(service));
                    match container.from_repo() {
                        true => {
                            let kept = spec.rollouts.commits.get(name).map(String::as_str);
                            format!("{}-{}", kept.or(commit)?, hex(&text))
                        }
                        false => hex(&text),
                    }
                }
            };
            let env = secrets.env.get(name);
            let api = secrets.api.get(name);
            if service.secrets.is_empty() && env.is_none() && api.is_none() {
                return Some((name.clone(), base));
            }
            let have = secrets.for_service(name);
            let reloads = |key: &&String| {
                service.reload.is_some()
                    && service.container().is_some_and(|c| c.kept.contains_key(super::env_name(key)))
            };
            let values: Vec<String> = service
                .secrets
                .iter()
                .filter(|key| !reloads(key))
                .map(|key| {
                    let value = have.get(super::env_name(key)).map_or("", String::as_str);
                    format!("{key}={value}")
                })
                .chain(
                    env.into_iter()
                        .chain(api)
                        .flatten()
                        .map(|(k, v)| format!("env {k}={v}")),
                )
                .collect();
            Some((name.clone(), format!("{base}-{}", hex(&values.join("\n")))))
        })
        .collect()
}

async fn deployable(server: &Hosted, spec: &Spec, state: &DeployState) -> Result<()> {
    let behind = server.cluster.lacking(&super::reading::needs(spec)).await;
    if !behind.is_empty() {
        return Err(crate::failed::servers_behind(&behind));
    }
    let deployed = state.deployed.as_ref().map(|d| d.services.clone()).unwrap_or_default();
    match spec.read_clashes(&deployed) {
        clashes if clashes.is_empty() => Ok(()),
        clashes => Err(refused(clashes)),
    }
}

pub async fn preview(
    server: &Hosted,
    spec: &Spec,
    commit: Option<&str>,
    state: &DeployState,
) -> Result<(World, super::plan::Plan)> {
    deployable(server, spec, state).await?;
    let spec = &spec.clone().rolled(state, commit);
    let mut world = world(server).await?;
    super::providers::learn(server, spec).await;
    server.deployer.machines.fill(&mut world);
    world.default_backups = Some(server.services.store().backup_policy().await?);
    let found = secrets(server, spec).await;
    found.fill(&mut world);
    world.expect_database_secrets(spec);
    world.retired = state.retiring(&spec.services.keys().cloned().collect());
    world.revisions = revisions_at(spec, commit, &found);
    let plan = plan(&spec.clone().scaled(&state.scaled), &world);
    Ok((world, plan))
}

async fn changes(
    server: &Hosted,
    spec: &Spec,
    commit: Option<&str>,
    state: &DeployState,
) -> Vec<String> {
    match preview(server, spec, commit, state).await {
        Ok((world, plan)) => plan.steps.iter().map(|s| s.describe(&world)).collect(),
        Err(_) => Vec::new(),
    }
}

#[derive(Default)]
struct Files {
    projects: BTreeMap<String, crate::cluster::ProjectFile>,
    repositories: BTreeMap<String, Repository>,
}

pub async fn release(
    server: &Hosted,
    source: String,
    _spec: &Spec,
    by: String,
    origin: Origin,
    about: About,
    unchecked: bool,
) -> Result<()> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let files = state
        .deployed
        .as_ref()
        .map(|deployed| Files {
            projects: deployed.projects.clone(),
            repositories: deployed.repositories.clone(),
        })
        .unwrap_or_default();
    publish(server, &state, source, files, by, origin, about, unchecked).await
}

pub fn effective(
    state: &DeployState,
    root: &str,
    project: Option<(&str, Option<&str>)>,
) -> std::result::Result<(String, Spec), Vec<super::Problem>> {
    let mut projects = state
        .deployed
        .as_ref()
        .map(|deployed| deployed.project_sources())
        .unwrap_or_default();
    match project {
        Some((name, Some(source))) => {
            projects.insert(name.to_owned(), source.to_owned());
        }
        Some((name, None)) => {
            projects.remove(name);
        }
        None => {}
    }
    let naming = super::names::naming(state, project.map(|(name, _)| name));
    let merged = super::merge_as(root, &projects, &naming)?;
    let spec = parse_toml(&merged)?;
    let held = state
        .deployed
        .as_ref()
        .map(|d| d.claims.clone())
        .unwrap_or_default();
    super::claims(&spec, &projects, &held)?;
    Ok((merged, spec))
}

fn refused(problems: Vec<super::Problem>) -> AppError {
    let detail = problems
        .iter()
        .map(|p| match &p.service {
            Some(service) => format!("{service}: {}", p.message),
            None => p.message.clone(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    AppError::Failed {
        status: axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        code: "invalid_deploy",
        detail,
        shown: true,
    }
}

/// What a project's deploy is about, as far as anyone said.
#[derive(Debug, Default, PartialEq)]
pub struct Reason {
    pub title: Option<String>,
    pub author: Option<String>,
    pub commit: Option<Commit>,
    pub rollback_of: Option<u64>,
}

pub async fn release_project(
    server: &Hosted,
    project: &str,
    source: Option<String>,
    by: String,
    reason: Reason,
    repository: Option<&Repository>,
    unchecked: bool,
) -> Result<()> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let (root, mut files, origin) = match &state.deployed {
        Some(deployed) => (
            deployed.cluster_file().to_owned(),
            Files {
                projects: deployed.projects.clone(),
                repositories: deployed.repositories.clone(),
            },
            deployed.origin.clone(),
        ),
        None if source.is_some() => (String::new(), Files::default(), Origin::Editor),
        None => {
            return Err(AppError::Api(
                axum::http::StatusCode::CONFLICT,
                "nothing_deployed",
            ));
        }
    };
    if !crate::services::valid_name(project) {
        return Err(AppError::Api(
            axum::http::StatusCode::BAD_REQUEST,
            "invalid_project",
        ));
    }
    if let Some(repository) = repository {
        crate::github::may_deploy(&files.repositories, project, repository)?;
        files
            .repositories
            .insert(project.to_owned(), repository.clone());
    }
    let rules = super::previews::rules(&root);
    let preview = rules.as_ref().is_some_and(|rules| rules.of(project).is_some());
    let removed = files.projects.get(project).filter(|_| source.is_none() && preview).cloned();
    let title = match &source {
        Some(source) => {
            files.projects.insert(
                project.to_owned(),
                crate::cluster::ProjectFile {
                    source: source.clone(),
                    applied_at: innos::now(),
                    by: by.clone(),
                },
            );
            format!("Deployed {project}")
        }
        None => {
            files.projects.remove(project);
            if preview {
                files.repositories.remove(project);
            }
            format!("Removed {project}")
        }
    };
    let about = About {
        title: reason.title.unwrap_or(title),
        author: reason.author,
        changes: Vec::new(),
        rollback_of: reason.rollback_of,
        hold: false,
        project: Some(project.to_owned()),
        commit: reason.commit,
    };
    publish(server, &state, root, files, by, origin, about, unchecked).await?;
    if let Some(removed) = removed {
        forget_preview(server, project, &removed.source).await?;
    }
    Ok(())
}

async fn forget_preview(server: &Hosted, project: &str, source: &str) -> Result<()> {
    server.vaults.forget_project(project).await?;
    for name in super::project_names(source) {
        server.vaults.forget_service(&super::names::full(project, &name)).await?;
    }
    Ok(())
}

/// Removes a preview when nothing new came for a while. Usually its pull request was closed long before.
async fn remove_quiet_preview(server: &Hosted, spec: &Spec) -> Result<()> {
    let Some(previews) = &spec.previews else {
        return Ok(());
    };
    let deployed = server.cluster.deploy_state().await.and_then(|state| state.deployed);
    let quiet = deployed.iter().flat_map(|deployed| &deployed.projects).find(|(name, file)| {
        previews.of(name).is_some() && file.applied_at.saturating_add(previews.idle) < innos::now()
    });
    match quiet {
        Some((name, _)) => {
            tracing::info!(project = name, "removing a preview that's been quiet");
            release_project(server, name, None, "innaticalOS".into(), Reason::default(), None, true).await
        }
        None => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn publish(
    server: &Hosted,
    state: &DeployState,
    root: String,
    files: Files,
    by: String,
    origin: Origin,
    about: About,
    unchecked: bool,
) -> Result<()> {
    let Files {
        projects,
        repositories,
    } = files;
    let sources = projects
        .iter()
        .map(|(name, file)| (name.clone(), file.source.clone()))
        .collect();
    let naming = super::names::naming(state, about.project.as_deref());
    let merged = super::merge_as(&root, &sources, &naming).map_err(refused)?;
    let spec = parse_toml(&merged).map_err(refused)?;
    deployable(server, &spec, state).await?;
    let held = state
        .deployed
        .as_ref()
        .map(|d| d.claims.clone())
        .unwrap_or_default();
    let claims = super::claims(&spec, &sources, &held).map_err(refused)?;
    let commit = match &origin {
        Origin::Git { commit } => Some(commit.as_str()),
        _ => None,
    };
    let about = About {
        changes: changes(server, &spec, commit, state).await,
        ..about
    };
    if !unchecked {
        super::hooks::ask(server, &by, commit, &about, &merged, &spec).await?;
    }
    let deployed = crate::cluster::Deployed {
        root: (merged != root).then_some(root),
        source: merged,
        format: "toml".into(),
        services: spec.services.keys().cloned().collect(),
        applied_at: innos::now(),
        by,
        origin,
        projects,
        claims,
        naming,
        repositories,
    };
    server.cluster.apply_deploy(deployed, about).await
}

pub struct Current {
    pub secrets: Secrets,
    pub spec: Spec,
    pub state: DeployState,
    pub world: World,
    pub plan: Plan,
}

pub async fn current(server: &Hosted) -> Result<Option<Current>> {
    current_seen(server, Look::Strict).await
}

pub async fn current_view(server: &Hosted) -> Result<Option<Current>> {
    current_seen(server, Look::Loose).await
}

async fn current_seen(server: &Hosted, look: Look) -> Result<Option<Current>> {
    let Some(state) = server.cluster.deploy_state().await else {
        return Ok(None);
    };
    let reading = server.cluster.read_deploy(&state);
    let spec = match &reading {
        Reading::Nothing if state.retired.is_empty() => return Ok(None),
        Reading::Nothing => Spec::default(),
        Reading::Current(spec) => Spec::clone(spec).scaled(&state.scaled),
        Reading::Stale(spec) if look != Look::Strict => Spec::clone(spec).scaled(&state.scaled),
        Reading::Stale(_) | Reading::Unreadable => return Err(crate::failed::unreadable()),
    };
    let look = match look {
        Look::Services if spec.services.values().all(|s| s.database.is_none()) => Look::Servers,
        look => look,
    };
    let mut world = world_seen(server, look).await?;
    server.deployer.machines.fill(&mut world);
    server.deployer.platforms.fill(&spec, &mut world);
    let found = secrets(server, &spec).await;
    found.fill(&mut world);
    world.revisions = revisions(&spec, &state, &found);
    let plan = plan(&spec, &world);
    Ok(Some(Current {
        secrets: found,
        spec,
        state,
        world,
        plan,
    }))
}

struct Catalog(Vec<Value>);

impl Catalog {
    async fn load(server: &Hosted) -> Result<Self> {
        let bytes = server.cloud.services().await?;
        let parsed: Value = serde_json::from_slice(&bytes).map_err(AppError::internal)?;
        Ok(Self(parsed["services"].as_array().cloned().unwrap_or_default()))
    }

    fn service(&self, id: &str) -> Result<&Value> {
        self.0
            .iter()
            .find(|service| service["id"] == id)
            .ok_or(AppError::Api(
                axum::http::StatusCode::NOT_FOUND,
                "service_not_found",
            ))
    }
}

fn newest(service: &Value) -> Option<&Value> {
    let versions = service["versions"].as_array()?;
    versions
        .iter()
        .find(|v| v["channel"] == "stable")
        .or_else(|| versions.first())
}

fn digest_of(service: &Value, version: &str) -> Result<String> {
    service["versions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["version"] == version)
        .and_then(|v| v["digest"].as_str())
        .map(str::to_owned)
        .ok_or(AppError::Api(
            axum::http::StatusCode::BAD_REQUEST,
            "invalid_version",
        ))
}

fn defaults(service: &Value, chosen: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for setting in service["settings"].as_array().into_iter().flatten() {
        let Some(id) = setting["id"].as_str() else {
            continue;
        };
        let value = chosen
            .get(id)
            .cloned()
            .or_else(|| setting["default"].as_str().map(str::to_owned))
            .or_else(|| match setting["kind"].as_str() {
                Some("switch") => Some("false".into()),
                Some("choice") => setting["choices"][0]["value"].as_str().map(str::to_owned),
                _ => Some(String::new()),
            });
        if let Some(value) = value {
            values.insert(id.to_owned(), value);
        }
    }
    values
}

fn timezone() -> String {
    std::env::var("TZ")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/timezone").ok())
        .map(|tz| tz.trim().to_owned())
        .unwrap_or_default()
}

pub(super) fn repo_ref(state: &DeployState) -> Result<Value> {
    let repo = state
        .git
        .as_ref()
        .ok_or_else(|| crate::failed::git("this deploy isn't connected to a repository".into()))?;
    let commit = match state.deployed.as_ref().map(|d| &d.origin) {
        Some(Origin::Git { commit }) => commit.clone(),
        _ => {
            return Err(crate::failed::git(
                "the deploy file didn't come from the repository".into(),
            ));
        }
    };
    Ok(json!({ "repo": repo, "commit": commit }))
}

async fn carry_out(server: &Hosted, now: &Current, step: &Step) -> Result<()> {
    let (spec, world, state) = (&now.spec, &now.world, &now.state);
    let service = step.service();
    let wanted = spec.services.get(service);
    let catalog = match wanted.map(|w| &w.source) {
        Some(Source::Store(_)) => Some(Catalog::load(server).await?),
        _ => None,
    };
    let store_service = match (wanted.map(|w| &w.source), &catalog) {
        (Some(Source::Store(id)), Some(catalog)) => Some(catalog.service(id)?),
        _ => None,
    };
    let deploy_info = |on: u64| -> Result<Value> {
        let wanted = wanted.ok_or_else(|| AppError::internal("not in the deploy"))?;
        let numbers = now.plan.numbers.get(service);
        let revision =
            super::plan::revision_on(world.revisions.get(service), wanted.numbered, numbers, on);
        let repo = match wanted.from_repo() {
            true => {
                let mut repo = repo_ref(state)?;
                if let Some(commit) = spec.rollouts.commits.get(service) {
                    repo["commit"] = json!(commit);
                }
                Some(repo)
            }
            false => None,
        };
        Ok(json!({
            "background": wanted.kind == Kind::Background,
            "revision": revision,
            "repo": repo,
            "container": wanted.container(),
            "database": wanted.database,
            "database_settings": if wanted.database.is_some() {
                json!(wanted.settings)
            } else {
                json!({})
            },
            "database_tls": wanted.database.is_some() && wanted.tls,
            "database_limits": wanted.limits,
            "secrets": now.secrets.for_service(service),
            "env": now.secrets.env_with_reads(service),
            "numbers": numbers
                .filter(|_| wanted.numbered)
                .map(|n| super::plan::numbers_on(Some(n), on)),
            "instances": super::plan::copies_on(numbers, on),
            "copies": wanted.copies,
            "surge": wanted.surge && !now.plan.tight.contains(&(service.to_owned(), on)),
        }))
    };
    let disks = |on: u64, from: Option<u64>| async move {
        let Some(wanted) = wanted.filter(|w| !w.disks.is_empty()) else {
            return Ok(Value::Null);
        };
        let member = world
            .servers
            .iter()
            .find(|s| s.id == on)
            .ok_or_else(|| AppError::internal("the server left the cluster"))?;
        let installed = world
            .services
            .get(&on)
            .is_some_and(|services| services.iter().any(|a| a.name == service));
        super::disks::bring_all(server, service, wanted, member, installed, from)
            .await
            .map_err(crate::failed::disk)
    };
    let deployed_with_disks = |on: u64, from: Option<u64>| async move {
        let mut deploy = deploy_info(on)?;
        deploy["disks"] = disks(on, from).await?;
        Ok::<_, AppError>(deploy)
    };
    let filled = |on: u64| async move {
        match wanted.is_some_and(|w| !w.disks.is_empty()) {
            true => super::disks::filled(server, service, on).await.map_err(crate::failed::disk),
            false => Ok(()),
        }
    };
    let start_on_disk = |on: u64, from: u64| async move {
        let wanted = wanted.ok_or_else(|| AppError::internal("not in the deploy"))?;
        let body = json!({
            "name": service,
            "local": wanted.local,
            "embed": wanted.embed,
            "deploy": deployed_with_disks(on, Some(from)).await?,
        });
        send(server, on, "POST", "/api/services".into(), body).await?;
        filled(on).await
    };
    let prepare = |on: u64| async move {
        if wanted.is_some_and(|w| w.from_repo()) {
            let body = repo_ref(state)?;
            send(server, on, "POST", "/api/deploy/checkout".into(), body).await?;
        }
        Ok::<_, AppError>(())
    };
    match step {
        Step::Install { on, version, .. } => {
            let wanted = wanted.ok_or_else(|| AppError::internal("not in the deploy"))?;
            let deploy = deployed_with_disks(*on, None).await?;
            let body = match (&wanted.source, store_service) {
                (Source::Store(_), Some(store)) => {
                    let version = match version {
                        Some(version) => version.clone(),
                        None => newest(store)
                            .and_then(|v| v["version"].as_str())
                            .ok_or_else(|| AppError::internal("the store service has no versions"))?
                            .to_owned(),
                    };
                    json!({
                        "name": service,
                        "compose": store["compose"],
                        "local": wanted.local || store["home_network"].as_bool().unwrap_or(false),
                        "embed": wanted.embed || store["embed"].as_bool().unwrap_or(false),
                        "screen": store["screen"],
                        "version": version,
                        "digest": digest_of(store, &version)?,
                        "timezone": timezone(),
                        "web_port": store["web_port"],
                        "settings": defaults(store, &wanted.settings),
                        "deploy": deploy,
                    })
                }
                (Source::Container(_) | Source::Database, _) => json!({
                    "name": service,
                    "local": wanted.local,
                    "embed": wanted.embed,
                    "deploy": deploy,
                }),
                _ => return Err(AppError::internal("the store service is missing")),
            };
            send(server, *on, "POST", "/api/services".into(), body).await?;
            filled(*on).await?;
            placed(server, world, service, &[*on], &[]).await
        }
        Step::Update { on, revision, .. } => {
            let mut body = deploy_info(*on)?;
            if revision.is_none() {
                body["repo"] = Value::Null;
                body["container"] = Value::Null;
                body["database"] = Value::Null;
                body["secrets"] = json!({});
                body["env"] = json!({});
            } else {
                body["disks"] = disks(*on, None).await?;
                if let Some(db) = wanted.and_then(|w| w.database.as_ref())
                    && world.writers.get(service) == Some(on)
                {
                    server.deployer.versions.lock().unwrap().insert(service.to_owned(), db.label());
                }
            }
            send(server, *on, "PUT", format!("/api/services/{service}/deploy"), body).await?;
            match revision {
                Some(_) => filled(*on).await,
                None => Ok(()),
            }
        }
        Step::Grow { on, .. } => disks(*on, None).await.map(drop),
        Step::Reattach { on, lost, .. } => {
            start_on_disk(*on, *lost).await?;
            placed(server, world, service, &[*on], &[*lost]).await
        }
        Step::Move { from, to, .. }
            if wanted.is_some_and(|w| !w.disks.is_empty())
                && super::plan::installed(world, *from, service).is_none_or(|here| here.on_disk) =>
        {
            let running = world
                .services
                .get(from)
                .is_some_and(|services| services.iter().any(|a| a.name == service));
            if running {
                let body = json!({ "delete_volumes": false });
                send(server, *from, "DELETE", format!("/api/services/{service}"), body).await?;
            }
            super::disks::let_go(server, service, *from).await?;
            start_on_disk(*to, *from).await?;
            placed(server, world, service, &[*to], &[*from]).await
        }
        Step::Start { on, .. } => {
            send(
                server,
                *on,
                "POST",
                format!("/api/services/{service}/start"),
                json!({}),
            )
            .await
        }
        Step::Upgrade { on, to, .. } => {
            let store = store_service.ok_or_else(|| AppError::internal("not a store service"))?;
            let have = installed_settings(world, *on, service);
            let body = json!({
                "compose": store["compose"],
                "version": to,
                "digest": digest_of(store, to)?,
                "timezone": timezone(),
                "settings": defaults(store, &have),
            });
            send(server, *on, "PUT", format!("/api/services/{service}/version"), body).await
        }
        Step::Configure { on, settings, .. } => {
            let store = store_service.ok_or_else(|| AppError::internal("not a store service"))?;
            let body = json!({
                "compose": store["compose"],
                "timezone": timezone(),
                "settings": defaults(store, settings),
            });
            send(
                server,
                *on,
                "PUT",
                format!("/api/services/{service}/settings"),
                body,
            )
            .await
        }
        Step::Move { from, to, .. } => {
            prepare(*to).await?;
            let body = json!({ "from": from.to_string() });
            send(
                server,
                *to,
                "POST",
                format!("/api/services/{service}/move-here"),
                body,
            )
            .await?;
            placed(server, world, service, &[*to], &[*from]).await
        }
        Step::Restore {
            on, lost, backup, ..
        } => {
            prepare(*on).await?;
            let path = format!("/api/services/{service}/backups/{backup}/restore");
            send(server, *on, "POST", path, json!({})).await?;
            placed(server, world, service, &[*on], &[*lost]).await
        }
        Step::Remove { on, .. } => {
            let preview = wanted.is_none() && spec.previews.as_ref().is_some_and(|previews| previews.owns(service));
            let body = json!({ "delete_volumes": preview });
            send(server, *on, "DELETE", format!("/api/services/{service}"), body).await?;
            placed(server, world, service, &[], &[*on]).await?;
            let elsewhere = world
                .services
                .iter()
                .any(|(server_id, services)| server_id != on && services.iter().any(|a| a.name == service));
            if world.retired.contains(service) && !elsewhere {
                server.cluster.done_retiring(service).await?;
            }
            Ok(())
        }
    }
}

fn installed_settings(world: &World, on: u64, service: &str) -> BTreeMap<String, String> {
    world
        .services
        .get(&on)
        .and_then(|services| services.iter().find(|a| a.name == service))
        .and_then(|a| a.settings.clone())
        .unwrap_or_default()
}

async fn placed(
    server: &Hosted,
    world: &World,
    service: &str,
    add: &[u64],
    drop: &[u64],
) -> Result<()> {
    let fresh = server
        .cluster
        .deploy_state()
        .await
        .and_then(|state| state.placed.get(service).cloned());
    let mut servers: BTreeSet<u64> = fresh.unwrap_or_else(|| {
        world
            .services
            .iter()
            .filter(|(_, services)| services.iter().any(|a| a.name == service))
            .map(|(id, _)| *id)
            .collect()
    });
    servers.extend(add);
    for id in drop {
        servers.remove(id);
    }
    server.cluster.note_placed(service, servers).await
}

async fn read_commit(
    server: &Hosted,
    repo: &crate::deploy::git::Repo,
    head: &str,
) -> Result<(String, Spec)> {
    let git = Git::new(&server.services, &server.data_dir);
    let checkout = git.checkout(repo, head).await?;
    let source = tokio::fs::read_to_string(checkout.join(&repo.path))
        .await
        .map_err(|_| crate::failed::git(format!("there's no {} in the repository", repo.path)))?;
    let spec = parse_toml(&source).map_err(|problems| {
        let first = problems.first().map_or_else(String::new, |p| match &p.service {
            Some(service) => format!("{service}: {}", p.message),
            None => p.message.clone(),
        });
        crate::failed::git(format!("{} has problems. {first}", repo.path))
    })?;
    for (service, wanted) in &spec.services {
        for file in wanted
            .container()
            .map(|c| c.repo_paths())
            .unwrap_or_default()
        {
            if !tokio::fs::try_exists(checkout.join(&file)).await? {
                return Err(crate::failed::git(format!(
                    "{service} uses {file}, which isn't in the repository"
                )));
            }
        }
    }
    Ok((source, spec))
}

pub async fn pull(server: &Hosted, force: bool) -> Result<Option<String>> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let Some(repo) = state.git.clone() else {
        return Ok(None);
    };
    let result = async {
        let git = Git::new(&server.services, &server.data_dir);
        let head = git.head(&repo).await?;
        let current = deployed_commit(&state);
        let known = current == Some(head.as_str())
            || state.skipped.as_deref() == Some(head.as_str())
            || state.waiting.as_ref().is_some_and(|w| w.commit == head);
        if known && !force {
            return Ok(head);
        }
        let (source, spec) = read_commit(server, &repo, &head).await?;
        if current == Some(head.as_str()) {
            return Ok(head);
        }
        let (title, author) = git
            .describe(&repo, &head)
            .await
            .unwrap_or_else(|_| (format!("Commit {}", &head[..7]), None));
        if state.approve || state.held {
            if !state.waiting.as_ref().is_some_and(|w| w.commit == head) {
                server
                    .cluster
                    .deploy_change(DeployChange::Waiting(Some(Waiting {
                        commit: head.clone(),
                        title,
                        author,
                        source,
                        at: innos::now(),
                    })))
                    .await?;
            }
            return Ok(head);
        }
        release(
            server,
            source,
            &spec,
            "git".into(),
            Origin::Git {
                commit: head.clone(),
            },
            About {
                title,
                author,
                changes: Vec::new(),
                rollback_of: None,
                hold: false,
                project: None,
                commit: None,
            },
            false,
        )
        .await?;
        Ok(head)
    }
    .await;
    let mut activity = server.deployer.activity.lock().unwrap();
    activity.git = Some(Pulled {
        checked_at: innos::now(),
        commit: result.as_ref().ok().cloned(),
        error: result.as_ref().err().map(ToString::to_string),
    });
    result.map(Some)
}

pub async fn approve(server: &Hosted, by: String) -> Result<()> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let waiting = state.waiting.clone().ok_or(AppError::Api(
        axum::http::StatusCode::CONFLICT,
        "nothing_waiting",
    ))?;
    let spec = parse_toml(&waiting.source)
        .map_err(|_| crate::failed::git("the deploy file has problems".into()))?;
    release(
        server,
        waiting.source,
        &spec,
        by,
        Origin::Git {
            commit: waiting.commit,
        },
        About {
            title: waiting.title,
            author: waiting.author,
            changes: Vec::new(),
            rollback_of: None,
            hold: false,
            project: None,
            commit: None,
        },
        false,
    )
    .await
}

pub async fn rollback(server: &Hosted, id: u64, by: String, unchecked: bool) -> Result<()> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let target = state
        .history
        .iter()
        .find(|r| r.id == id)
        .cloned()
        .ok_or(AppError::Api(
            axum::http::StatusCode::NOT_FOUND,
            "release_not_found",
        ))?;
    if let Some(project) = &target.project {
        let reason = Reason {
            title: Some(target.title),
            author: target.author,
            commit: target.commit,
            rollback_of: Some(id),
        };
        return release_project(server, project, Some(target.source), by, reason, None, unchecked).await;
    }
    let from_git = matches!(target.origin, Origin::Git { .. });
    if from_git != state.git.is_some() {
        return Err(AppError::Api(
            axum::http::StatusCode::CONFLICT,
            "rollback_other_source",
        ));
    }
    let spec = parse_toml(&target.source)
        .map_err(|_| AppError::internal("an old deploy file has problems"))?;
    release(
        server,
        target.source,
        &spec,
        by,
        target.origin,
        About {
            title: target.title,
            author: target.author,
            changes: Vec::new(),
            rollback_of: Some(id),
            hold: from_git,
            project: None,
            commit: None,
        },
        unchecked,
    )
    .await
}

pub async fn keep_deployed(server: Node) {
    let mut tick = interval(EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pulled: Option<Instant> = None;
    let mut seen = None;
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            () = server.cluster.urgent_change(&seen) => {}
            () = server.deployer.finished.notified() => {}
        }
        seen = server.cluster.urgent().await;
        if !server.cluster.leading().await {
            pulled = None;
            continue;
        }
        let before = server.deployer.shown();
        if pulled.is_none_or(|at| at.elapsed() >= PULL_EVERY) {
            pulled = Some(Instant::now());
            if let Err(error) = pull(&server, false).await {
                tracing::warn!(%error, "checking the deploy repository");
            }
        }
        if let Err(error) = round(&server).await {
            tracing::warn!(%error, "keeping services as deployed");
        }
        server.deployer.tell_if_changed(&before);
    }
}

const UNREACHED_FOR: Duration = Duration::from_secs(2 * 60);
const STOPPED_FOR: Duration = Duration::from_secs(60);
const ALERT_TEXT: usize = 1000;
const OFFLINE_AFTER: Duration = Duration::from_secs(2 * 60);

async fn note_offline(server: &Node) -> Result<()> {
    use crate::alerts::{Raise, Severity};
    let Some(view) = server.cluster.view().await? else {
        return Ok(());
    };
    let mut still = BTreeSet::new();
    for lost in view.servers.iter().filter(|s| s.health == Health::Down) {
        let raise = Raise {
            key: format!("cluster:server:{}", lost.id),
            kind: "server",
            severity: Severity::Bad,
            title: format!("{} is offline", lost.name),
            text: "The other servers can't reach it.".into(),
            service: None,
            server: Some(lost.name.clone()),
        };
        note(server, &mut still, OFFLINE_AFTER, raise).await;
    }
    server.services.alerts.keep_only("cluster:server:", &still).await
}

const WRITERS_EVERY: Duration = Duration::from_secs(1);

pub async fn keep_databases(server: Node) {
    let mut tick = interval(WRITERS_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if !server.cluster.leading().await {
            if let Err(error) = server.services.alerts.forget("cluster:").await {
                tracing::warn!(%error, "handing database alerts to the new leader");
            }
            continue;
        }
        if let Err(error) = note_offline(&server).await {
            tracing::warn!(%error, "noting servers that are offline");
        }
        if matches!(server.cluster.deploy_reading().await, Reading::Unreadable) {
            continue;
        }
        let now = match current_seen(&server, Look::Services).await {
            Ok(Some(now)) => now,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(%error, "reading the cluster for database writers");
                continue;
            }
        };
        let before = server.deployer.shown();
        if let Err(error) = keep_writers(&server, &now).await {
            tracing::warn!(%error, "keeping database writers");
        }
        server.deployer.tell_if_changed(&before);
    }
}

pub async fn keep_backup_policies(store: &innos::store::Store, spec: &Spec) -> Result<()> {
    let saved = store.service_backup_policies().await?;
    for (name, service) in &spec.services {
        if let Some(policy) = &service.backups
            && saved.get(name) != Some(policy)
        {
            store.set_service_backup_policy(name, Some(policy)).await?;
        }
    }
    for (name, _) in saved.iter().filter(|(_, policy)| policy.deployed) {
        if spec.services.get(name).is_none_or(|s| s.backups.is_none()) {
            store.set_service_backup_policy(name, None).await?;
        }
    }
    Ok(())
}

async fn note_services(server: &Node, now: Option<&Current>, quiet: &BTreeSet<String>) {
    use crate::alerts::{Raise, Severity};
    let mut still = BTreeSet::new();
    let failures = server.deployer.activity().failures;
    for (service, error) in failures.iter().filter(|(service, _)| !quiet.contains(*service)) {
        let (starting, sure) = match server.deployer.rollouts.lock().unwrap().failing.get(service) {
            Some((Step::Start { .. }, tries, _)) => (true, *tries > 1),
            Some(_) => (false, true),
            None => (false, false),
        };
        let after = if sure { Duration::ZERO } else { UNREACHED_FOR };
        let raise = Raise {
            key: format!("cluster:service:{service}:deploy"),
            kind: "service",
            severity: Severity::Bad,
            title: match starting {
                true => format!("{service} stopped and couldn't be started again"),
                false => format!("{service} couldn't be deployed"),
            },
            text: error.chars().take(ALERT_TEXT).collect(),
            service: Some(service),
            server: None,
        };
        note(server, &mut still, after, raise).await;
    }
    let starts: Vec<Step> = {
        let rollouts = server.deployer.rollouts.lock().unwrap();
        now.into_iter()
            .flat_map(|now| &now.plan.steps)
            .chain(rollouts.running.values().map(|rollout| &rollout.step))
            .chain(rollouts.tried.iter().map(|(step, _)| step))
            .cloned()
            .collect()
    };
    for step in &starts {
        let (Step::Start { service, on }, Some(now)) = (step, now) else {
            continue;
        };
        if quiet.contains(service) || failures.contains_key(service) {
            continue;
        }
        let name = named(now, *on);
        let raise = Raise {
            key: format!("cluster:service:{service}:stopped:{on}"),
            kind: "service",
            severity: Severity::Bad,
            title: format!("{service} keeps stopping on {name}"),
            text: "It's started again each time, but it doesn't stay running. Its logs may say why.".into(),
            service: Some(service),
            server: Some(name),
        };
        note(server, &mut still, STOPPED_FOR, raise).await;
    }
    if let Err(error) = server.services.alerts.keep_only("cluster:service:", &still).await {
        tracing::warn!(%error, "resolving service alerts");
    }
}

pub(super) fn explained(error: &AppError) -> String {
    match error {
        AppError::Api(_, "busy") => "the server is still working on this service, so this waits".into(),
        error => crate::failed::told(error),
    }
}

/// Starts what's left of the deploy. Each service rolls out on its own, so a slow one doesn't hold up the rest.
pub async fn round(server: &Node) -> Result<()> {
    let reading = server.cluster.deploy_reading().await;
    if !reading.is_current() {
        server.cluster.hand_to_a_reader().await?;
        return Ok(());
    }
    if let Some(spec) = reading.spec() {
        if let Err(error) = set_up_databases(server, spec).await {
            tracing::debug!(%error, "setting up database passwords");
        }
        if !spec.api_users().is_empty()
            && let Err(error) = crate::service_api::set_up(server).await
        {
            tracing::debug!(%error, "setting up the key for services' tokens");
        }
        if spec.identity.is_some()
            && let Err(error) = crate::identity::set_up(server).await
        {
            tracing::debug!(%error, "setting up the keys for services to prove who they are");
        }
        if spec.signs_in()
            && let Err(error) = crate::visitors::set_up(server).await
        {
            tracing::debug!(%error, "setting up the key for signing visitors in");
        }
        if let Err(error) = remove_quiet_preview(server, spec).await {
            tracing::warn!(%error, "removing a quiet preview");
        }
        keep_backup_policies(server.services.store(), spec).await?;
        super::providers::keep_learning(server, spec);
        super::platforms::learn(server, spec).await;
    }
    let Some(mut now) = current(server).await? else {
        server.deployer.activity.lock().unwrap().failures.clear();
        note_services(server, None, &BTreeSet::new()).await;
        return Ok(());
    };
    {
        let mut activity = server.deployer.activity.lock().unwrap();
        activity.checked_at = Some(innos::now());
        activity
            .failures
            .retain(|service, _| {
                now.world.rolling.contains_key(service)
                    || now.plan.steps.iter().any(|s| s.service() == service)
            });
    }
    let watched: Vec<String> = now
        .spec
        .services
        .keys()
        .chain(now.world.retired.iter())
        .filter(|service| !now.world.rolling.contains_key(*service))
        .cloned()
        .collect();
    let mut noted = false;
    for service in watched {
        let seen: BTreeSet<u64> = super::plan::holders(&now.world, &service)
            .iter()
            .map(|s| s.id)
            .collect();
        let before = now.world.placed.get(&service).cloned().unwrap_or_default();
        let mut still: BTreeSet<u64> = before.intersection(&seen).copied().collect();
        let copies = now.spec.services.get(&service).map_or(0, super::ServiceSpec::running);
        for id in &seen {
            if still.len() >= copies {
                break;
            }
            still.insert(*id);
        }
        if let Some(wanted) = now.spec.services.get(&service) {
            super::plan::forget_replaced(&mut still, &service, wanted, &now.world);
        }
        let placed = if still.is_empty() { seen } else { still };
        if placed != before {
            server.cluster.note_placed(&service, placed.clone()).await?;
            now.world.placed.insert(service, placed);
            noted = true;
        }
    }
    if noted {
        now.plan = plan(&now.spec, &now.world);
    }
    for (service, numbers) in now.plan.numbers.clone() {
        if !now.world.rolling.contains_key(&service) && now.world.numbers.get(&service) != Some(&numbers) {
            server
                .cluster
                .deploy_change(DeployChange::Numbers {
                    service: service.clone(),
                    numbers: numbers.clone(),
                })
                .await?;
            now.world.numbers.insert(service, numbers);
        }
    }
    for service in now.state.hurry.clone() {
        if now.world.rolling.contains_key(&service) {
            continue;
        }
        let lost = super::plan::holders(&now.world, &service).iter().any(|s| !s.up);
        if !lost || !now.spec.services.contains_key(&service) {
            server
                .cluster
                .deploy_change(DeployChange::Hurry { service, on: false })
                .await?;
        }
    }
    let world = &now.world;
    let meshes = futures_util::future::join_all(
        now.spec
            .services
            .keys()
            .filter(|service| !world.rolling.contains_key(*service))
            .filter_map(|service| {
                let holder = super::plan::holders(world, service)
                    .into_iter()
                    .find(|s| s.up && world.listed.contains(&s.id))?
                    .id;
                Some(async move {
                    let found = ask(server, holder, &format!("/api/services/{service}/mesh")).await;
                    (service, found)
                })
            }),
    )
    .await;
    for (service, found) in meshes {
        let Ok(found) = found else {
            continue;
        };
        let ports: Vec<u16> = serde_json::from_value(found).unwrap_or_default();
        let known = now.state.ports.get(service).cloned().unwrap_or_default();
        if !ports.is_empty() && ports != known {
            server
                .cluster
                .deploy_change(DeployChange::Ports {
                    service: service.clone(),
                    ports,
                })
                .await?;
        }
    }
    for (service, wanted) in &now.spec.services {
        if wanted.disks.is_empty()
            || now.world.rolling.contains_key(service)
            || now.plan.steps.iter().any(|s| s.service() == service)
        {
            continue;
        }
        let empty = now.world.disks.values().filter(|d| d.service == *service && !d.filled);
        let settled: BTreeSet<u64> = empty
            .filter_map(|d| d.server)
            .filter(|on| {
                super::plan::installed(&now.world, *on, service).is_some_and(|a| {
                    a.revision.is_some() && a.revision.as_ref() == now.world.revisions.get(service)
                })
            })
            .collect();
        for on in settled {
            if let Err(error) = super::disks::filled(server, service, on).await {
                tracing::warn!(error, service, "noting that a disk is in use");
            }
        }
    }
    if let Err(error) = super::scale::adjust(server, &now).await {
        tracing::warn!(%error, "scaling services");
    }
    crate::autoscale::adjust(server, &now).await;
    keep_accounts(server, &now).await;
    let blocked: Vec<String> = now
        .spec
        .services
        .iter()
        .filter_map(|(service, wanted)| {
            let missing: Vec<&str> = wanted
                .secrets
                .iter()
                .filter(|key| {
                    !now.world
                        .secrets
                        .get(service)
                        .is_some_and(|have| have.contains(*key))
                })
                .map(String::as_str)
                .collect();
            (!missing.is_empty()).then(|| format!("{service} needs {}", missing.join(", ")))
        })
        .collect();
    let held = super::jobs::gate(server, &now).await;
    let migration_failed = {
        let mut activity = server.deployer.activity.lock().unwrap();
        let mut any = false;
        for (service, hold) in &held {
            if let super::jobs::Hold::Failed(error) = hold {
                activity.failures.insert(service.clone(), error.clone());
                any = true;
            }
        }
        any
    };
    let release = now.state.live().map(|r| r.id);
    let latest = server.cluster.deploy_state().await;
    if latest.as_ref().and_then(|s| s.live()).map(|r| r.id) != release || !server.cluster.leading().await {
        return Ok(());
    }
    let gone_wrong = {
        let failures = server.deployer.activity.lock().unwrap().failures.clone();
        let rollouts = server.deployer.rollouts.lock().unwrap();
        failures.into_iter().filter(|(service, _)| rollouts.failed.contains(service)).collect()
    };
    if super::rollout::keep(server, &now, &gone_wrong).await? {
        let mut rollouts = server.deployer.rollouts.lock().unwrap();
        rollouts.failed.retain(|service| !gone_wrong.contains_key(service) || !now.spec.rollouts.from.contains_key(service));
        return Ok(());
    }
    let now = Arc::new(now);
    give_up_on_replaced(server, &now.world);
    let started = start_rollouts(server, &now, release, &held);
    let (tried_and_failed, mut quiet) = {
        let rollouts = server.deployer.rollouts.lock().unwrap();
        (rollouts.failed.clone(), rollouts.busy.clone())
    };
    quiet.extend(held.keys().cloned());
    note_services(server, Some(&now), &quiet).await;
    let Some(live) = now.state.live() else {
        return Ok(());
    };
    if started || !now.world.rolling.is_empty() {
        return Ok(());
    }
    let nowhere = super::plan::nowhere(&now.spec, &now.world, &now.plan);
    if nowhere.is_some() && innos::now() < live.at + PLACE_WAIT {
        return Ok(());
    }
    let failures = server.deployer.activity.lock().unwrap().failures.clone();
    let failed = failures.keys().any(|service| tried_and_failed.contains(service));
    let error = failures
        .values()
        .next()
        .cloned()
        .or_else(|| blocked.first().cloned())
        .or(nowhere)
        .or_else(|| super::rollout::stopped(&now.state));
    let settled = now.plan.steps.is_empty();
    let patience = secrets_wait(now.world.locked);
    if !blocked.is_empty() && failures.is_empty() && innos::now() < live.at + patience {
        return Ok(());
    }
    match (live.status, error) {
        (ReleaseStatus::Deploying | ReleaseStatus::Failed, None) if settled => {
            server.cluster.finish_release(live.id, None).await?;
        }
        (ReleaseStatus::Deploying, Some(error)) if failed || migration_failed || settled => {
            server.cluster.finish_release(live.id, Some(error)).await?;
        }
        _ => {}
    }
    Ok(())
}

/// A new leader can't open a vault until another server shares its key, so a secret it can't read may well be there.
fn secrets_wait(locked: bool) -> u64 {
    if locked { VAULT_WAIT } else { SECRETS_WAIT }
}

pub async fn round_to_the_end(server: &Node) -> Result<()> {
    loop {
        round(server).await?;
        if server.deployer.rolling().is_empty() {
            return Ok(());
        }
        while !server.deployer.rolling().is_empty() {
            server.deployer.finished.notified().await;
        }
    }
}

fn start_rollouts(
    server: &Node,
    now: &Arc<Current>,
    release: Option<u64>,
    held: &BTreeMap<String, super::jobs::Hold>,
) -> bool {
    let at = Instant::now();
    let mut queues: BTreeMap<&str, Vec<&Step>> = BTreeMap::new();
    for step in &now.plan.steps {
        queues.entry(step.service()).or_default().push(step);
    }
    let mut rollouts = server.deployer.rollouts.lock().unwrap();
    rollouts.start(release, &now.plan.steps, at);
    let mut queues: Vec<(&str, Vec<&Step>)> = queues.into_iter().collect();
    queues.sort_by_key(|(service, _)| rollouts.failing.contains_key(*service));
    let mut started = false;
    for (service, steps) in queues {
        if rollouts.running.contains_key(service)
            || now.world.rolling.contains_key(service)
            || server.deployer.switching(service)
        {
            continue;
        }
        let early = needs_database_first(now, service, &rollouts);
        let steps: Vec<Step> = steps
            .into_iter()
            .take_while(|step| !rollouts.waits(step, at))
            .filter(|step| !super::jobs::holds(held, step) && !(early && super::jobs::changes_code(step)))
            .cloned()
            .collect();
        let servers: BTreeSet<u64> = steps.iter().flat_map(Step::servers).collect();
        let Some(first) = steps.first() else {
            continue;
        };
        if !rollouts.room(service, &servers) {
            continue;
        }
        let rollout = Rollout {
            step: first.clone(),
            text: first.describe(&now.world),
            servers,
            revision: now.world.revisions.get(service).cloned(),
            database: now.spec.services.get(service).is_some_and(|s| s.database.is_some()),
        };
        rollouts.running.insert(service.to_owned(), rollout);
        started = true;
        tokio::spawn(roll_out(server.clone(), now.clone(), service.to_owned(), steps, release));
    }
    started
}

fn give_up_on_replaced(server: &Node, world: &World) {
    let rollouts = server.deployer.rollouts.lock().unwrap();
    for (service, rollout) in &rollouts.running {
        if rollout.database || world.revisions.get(service) == rollout.revision.as_ref() {
            continue;
        }
        for on in rollout.step.servers() {
            let (server, path) = (server.clone(), format!("/api/services/{service}/give-up"));
            tokio::spawn(async move {
                let sent = tokio::time::timeout(ASK_WAIT, send(&server, on, "POST", path, json!({}))).await;
                if !matches!(sent, Ok(Ok(()))) {
                    tracing::debug!(server = on, "asking to give up on a replaced version");
                }
            });
        }
    }
}

fn needs_database_first(now: &Current, service: &str, rollouts: &Rollouts) -> bool {
    now.spec.services.get(service).is_some_and(|wanted| {
        wanted.databases.keys().any(|db| {
            let moving = now.world.rolling.contains_key(db)
                || now
                    .plan
                    .steps
                    .iter()
                    .any(|s| s.service() == db && !matches!(s, Step::Start { .. } | Step::Remove { .. }));
            !now.state.writers.contains_key(db) || (moving && !rollouts.failed.contains(db) && !rollouts.busy.contains(db))
        })
    })
}

struct Rolling {
    server: Node,
    service: String,
}

impl Drop for Rolling {
    fn drop(&mut self) {
        let deployer = &self.server.deployer;
        deployer.rollouts.lock().unwrap().running.remove(&self.service);
        deployer.finished.notify_one();
        innos::changes::emit(&["deploy", "services"]);
    }
}

async fn roll_out(server: Node, now: Arc<Current>, service: String, steps: Vec<Step>, release: Option<u64>) {
    let _rolling = Rolling {
        server: server.clone(),
        service: service.clone(),
    };
    for (done, step) in steps.iter().enumerate() {
        let text = step.describe(&now.world);
        if done > 0 {
            sleep(Duration::from_millis(200)).await;
            let live = server.cluster.deploy_state().await.and_then(|s| s.live().map(|r| r.id));
            let readable = server.cluster.deploy_reading().await.is_current();
            if live != release || !readable || !server.cluster.leading().await {
                return;
            }
            if let Some(rollout) = server.deployer.rollouts.lock().unwrap().running.get_mut(&service) {
                rollout.step = step.clone();
                rollout.text.clone_from(&text);
            }
        }
        if server.deployer.switching(&service) {
            return;
        }
        innos::changes::emit(&["deploy"]);
        tracing::info!(step = text, "deploying");
        let result = carry_out(&server, &now, step).await;
        let deployer = &server.deployer;
        match result {
            Ok(()) => {
                deployer.rollouts.lock().unwrap().worked(step, Instant::now());
                deployer.activity.lock().unwrap().failures.remove(&service);
            }
            Err(error) => {
                tracing::warn!(%error, step = text, "a deploy step failed");
                let live = server.cluster.deploy_state().await.and_then(|s| s.live().map(|r| r.id));
                if live != release || !server.cluster.leading().await {
                    return;
                }
                deployer.rollouts.lock().unwrap().failed(step, &error, Instant::now());
                deployer
                    .activity
                    .lock()
                    .unwrap()
                    .failures
                    .insert(service, format!("{text}:\n{}", explained(&error)));
                return;
            }
        }
    }
}

const DRIFT: Duration = Duration::from_secs(45);
pub(super) const TAKEOVER_MARGIN: Duration = Duration::from_secs(18);

fn most_caught_up(
    roles: &BTreeMap<u64, crate::databases::Stats>,
    wanted: impl Fn(&crate::databases::Stats) -> bool,
) -> Option<(&u64, &crate::databases::Stats)> {
    roles
        .iter()
        .filter(|(_, stats)| wanted(stats))
        .max_by_key(|(id, stats)| (stats.generation, stats.position, stats.following, std::cmp::Reverse(**id)))
}

/// Copies that may have a synchronous write, or could take one before the next look.
/// One that didn't answer counts when the writer has more standbys than did.
fn followers(
    copies: &[u64],
    writer: u64,
    connected: u64,
    roles: &BTreeMap<u64, crate::databases::Stats>,
    joining: &BTreeSet<u64>,
) -> BTreeSet<u64> {
    let generation = roles.get(&writer).map(|stats| stats.generation);
    let standbys = || roles.iter().filter(|(id, stats)| **id != writer && stats.standby);
    let mut found: BTreeSet<u64> = standbys()
        .filter(|(_, stats)| stats.following || generation == Some(stats.generation))
        .map(|(id, _)| *id)
        .collect();
    found.extend(joining.iter().filter(|id| **id != writer && copies.contains(id)));
    if connected > standbys().filter(|(_, stats)| stats.following).count() as u64 {
        found.extend(copies.iter().filter(|id| **id != writer && !roles.contains_key(id)));
    }
    found
}

fn unheard(
    following: Option<&BTreeSet<u64>>,
    copies: &[u64],
    writer: u64,
    answered: &BTreeMap<u64, crate::databases::Stats>,
) -> Vec<u64> {
    copies
        .iter()
        .copied()
        .filter(|id| *id != writer && !answered.contains_key(id))
        .filter(|id| following.is_none_or(|known| known.contains(id)))
        .collect()
}

async fn keep_slots(server: &Hosted, service: &str, writer: u64, standbys: Vec<u64>) -> Result<()> {
    role(server, writer, service, "prepare", json!({ "standbys": standbys })).await
}
const RETRY_CAP: Duration = Duration::from_secs(30 * 60);

async fn database_roles(
    server: &Hosted,
    world: &World,
    service: &str,
) -> BTreeMap<u64, crate::databases::Stats> {
    let up: Vec<u64> = super::plan::holders(world, service)
        .iter()
        .filter(|s| s.up && world.listed.contains(&s.id))
        .map(|s| s.id)
        .collect();
    let read = futures_util::future::join_all(up.iter().map(|id| async move {
        let found = ask(server, *id, &format!("/api/services/{service}/database"))
            .await
            .ok()?;
        let stats = serde_json::from_value(found["stats"].clone()).ok()?;
        Some((*id, stats))
    }))
    .await;
    read.into_iter().flatten().collect()
}

async fn role(server: &Hosted, on: u64, service: &str, action: &str, body: Value) -> Result<()> {
    let path = format!("/api/services/{service}/database/{action}");
    let wait = match action {
        "follow" => None,
        "promote" => Some(Duration::from_secs(90)),
        _ => Some(Duration::from_secs(30)),
    };
    let sent = send(server, on, "POST", path, body);
    match wait {
        Some(wait) => tokio::time::timeout(wait, sent)
            .await
            .map_err(|_| unanswered())?,
        None => sent.await,
    }
}

async fn set_writer(server: &Hosted, service: &str, to: u64, from: Option<u64>) -> Result<()> {
    server
        .cluster
        .deploy_change(DeployChange::Writer {
            service: service.to_owned(),
            writer: Some(crate::cluster::Writer {
                server: to,
                since: innos::now(),
                took_over_from: from,
            }),
        })
        .await
}

async fn keep_accounts(server: &Hosted, now: &Current) {
    use crate::databases::{
        Engine,
        accounts::{Login, Wanted},
    };
    let empty = BTreeMap::new();
    for (db, spec) in &now.spec.services {
        if spec
            .database
            .as_ref()
            .is_none_or(|d| d.engine == Engine::Redis)
            || now.world.rolling.contains_key(db)
        {
            continue;
        }
        let Some(writer) = now.state.writers.get(db).map(|w| w.server) else {
            continue;
        };
        let up = super::plan::holders(&now.world, db)
            .iter()
            .any(|s| s.id == writer && s.up);
        if !up || now.secrets.locked {
            continue;
        }
        let passwords = now.secrets.accounts.get(db).unwrap_or(&empty);
        let grants = now.spec.logins(db);
        let logins: Option<Vec<Login>> = grants
            .iter()
            .map(|(name, grant)| {
                Some(Login {
                    password: passwords.get(name)?.clone(),
                    name: name.clone(),
                    database: grant.database.clone(),
                    access: grant.access,
                    rules: grant.rules.clone(),
                })
            })
            .collect();
        let Some(logins) = logins else {
            continue;
        };
        if logins.iter().any(|l| !l.rules.is_empty())
            && !server.cluster.applies_login_rules(writer).await
        {
            tracing::info!(db, writer, "waiting for the database's server to update before setting up its logins");
            continue;
        }
        let wanted = Wanted {
            databases: grants.values().map(|g| g.database.clone()).collect(),
            logins,
        };
        let key = format!(
            "{writer}-{}",
            hex(&serde_json::to_string(&wanted).unwrap_or_default())
        );
        let fresh = server
            .deployer
            .accounts
            .lock()
            .unwrap()
            .get(db)
            .is_some_and(|(done, at)| *done == key && at.elapsed() < ACCOUNTS_EVERY);
        if fresh {
            continue;
        }
        let path = format!("/api/services/{db}/database/accounts");
        let body = serde_json::to_value(&wanted).unwrap_or_default();
        let asked = relayed(server, writer, &robot(), client(), "POST", path, Some(body)).await;
        let answer = match asked {
            Ok(response) => relayed_json(response).await,
            Err(error) => Err(error),
        };
        match answer {
            Ok(answer) => {
                let unused: Vec<String> =
                    serde_json::from_value(answer["unused"].clone()).unwrap_or_default();
                server
                    .deployer
                    .accounts
                    .lock()
                    .unwrap()
                    .insert(db.clone(), (key, Instant::now()));
                let mut activity = server.deployer.activity.lock().unwrap();
                if unused.is_empty() {
                    activity.unused.remove(db);
                } else {
                    activity.unused.insert(db.clone(), unused);
                }
            }
            Err(error) => tracing::warn!(%error, db, "setting up database logins"),
        }
    }
    let mut activity = server.deployer.activity.lock().unwrap();
    activity
        .unused
        .retain(|db, _| now.spec.services.contains_key(db));
}

fn named(now: &Current, id: u64) -> String {
    now.world
        .servers
        .iter()
        .find(|s| s.id == id)
        .map_or_else(|| id.to_string(), |s| s.name.clone())
}

async fn note(
    server: &Node,
    still: &mut BTreeSet<String>,
    after: Duration,
    raise: crate::alerts::Raise<'_>,
) {
    still.insert(raise.key.clone());
    if let Err(error) = server.services.alerts.raise_after(raise, after).await {
        tracing::warn!(%error, "keeping an alert");
    }
}

async fn tell(server: &Node, raise: crate::alerts::Raise<'_>) {
    if let Err(error) = server.services.alerts.event(raise).await {
        tracing::warn!(%error, "noting an alert");
    }
}

async fn keep_writers(server: &Node, now: &Current) -> Result<()> {
    server.deployer.lead_in(server.cluster.term().await);
    let mut still = BTreeSet::new();
    let result = keep_writers_noting(server, now, &mut still).await;
    if let Err(error) = server.services.alerts.keep_only("cluster:db:", &still).await {
        tracing::warn!(%error, "resolving database alerts");
    }
    result
}

async fn writer_moved(server: &Node, now: &Current, service: &str) -> bool {
    let on = |state: &DeployState| state.writers.get(service).map(|w| w.server);
    let latest = server.cluster.deploy_state().await;
    latest.is_some_and(|latest| on(&latest) != on(&now.state))
}

async fn keep_writers_noting(
    server: &Node,
    now: &Current,
    still: &mut BTreeSet<String>,
) -> Result<()> {
    use crate::alerts::{Raise, Severity};
    let mut warnings: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (service, wanted) in &now.spec.services {
        if wanted.database.is_none() {
            continue;
        }
        let holders = super::plan::holders(&now.world, service);
        let joining = server.deployer.joining(service);
        let roles = database_roles(server, &now.world, service).await;
        if server.deployer.switching(service) || writer_moved(server, now, service).await {
            continue;
        }
        let current = now
            .state
            .writers
            .get(service)
            .and_then(|w| holders.iter().find(|s| s.id == w.server).map(|s| (w, *s)));
        let Some((writer, at)) = current else {
            let known = now.state.writers.contains_key(service);
            let unheard = now.world.disks.values().any(|disk| {
                disk.service == *service
                    && disk.filled
                    && disk.server.is_none_or(|on| {
                        !roles.contains_key(&on) && (!known || holders.iter().any(|s| s.id == on))
                    })
            });
            if server.deployer.worth_saying(service, "choosing") {
                tracing::info!(
                    service,
                    writer = ?now.state.writers.get(service).map(|w| w.server),
                    holders = ?holders.iter().map(|s| (s.id, s.up)).collect::<Vec<_>>(),
                    roles = ?roles.iter().map(|(id, s)| (*id, s.standby, s.following, s.position)).collect::<Vec<_>>(),
                    "choosing a database writer"
                );
            }
            let pick = most_caught_up(&roles, |s| !s.standby)
                .or_else(|| most_caught_up(&roles, |s| s.standby && !unheard));
            if let Some((id, stats)) = pick {
                if stats.standby || stats.fenced {
                    role(server, *id, service, "promote", json!({})).await?;
                }
                set_writer(server, service, *id, None).await?;
            }
            continue;
        };
        if let Some(when) = roles.get(&at.id).and_then(|s| s.generation)
            && server.deployer.generations.lock().unwrap().insert(service.clone(), when) != Some(when)
        {
            server.deployer.accounts.lock().unwrap().remove(service);
        }
        if !at.up {
            let name = named(now, at.id);
            note(
                server,
                still,
                Duration::from_secs(60),
                Raise {
                    key: format!("cluster:db:{service}:down"),
                    kind: "database",
                    severity: Severity::Bad,
                    title: format!("{service} can't save changes"),
                    text: format!("Server {name}, which takes its writes, is offline."),
                    service: Some(service),
                    server: Some(name),
                },
            )
            .await;
            let leased = server.cluster.lease_proven(service).await;
            let safe = match leased {
                true => server.cluster.lease_lapsed(service).await,
                false => at.offline_for >= TAKEOVER_MARGIN,
            };
            let due = safe
                && (now.state.hurry.contains(service)
                    || wanted.heal_after.is_some_and(|after| {
                        (leased && after <= super::DATABASE_TAKEOVER) || at.offline_for >= after
                    }));
            if !due || wanted.running() < 2 {
                if server.deployer.worth_saying(service, "waiting") {
                    tracing::info!(service, offline = ?at.offline_for, "the database writer is offline; waiting before a standby takes over");
                }
                continue;
            }
            let last_ran = server.deployer.versions.lock().unwrap().get(service).cloned();
            let last_ran = last_ran.or_else(|| wanted.database.as_ref().map(crate::databases::Database::label));
            let outdated = |id: u64| {
                super::plan::postgres_on(&now.world, id, service).is_some_and(|had| Some(had) != last_ran.as_deref())
            };
            let hurry = now.state.hurry.contains(service);
            let known = server.deployer.following.lock().unwrap().get(service).cloned();
            let copies: Vec<u64> = holders.iter().map(|s| s.id).collect();
            let mut quiet = unheard(known.as_ref(), &copies, at.id, &roles);
            quiet.retain(|id| !joining.contains(id) || !holders.iter().any(|s| s.id == *id && s.up));
            if !hurry && wanted.synchronous && !quiet.is_empty() {
                let names: Vec<String> = quiet.iter().map(|id| named(now, *id)).collect();
                note(
                    server,
                    still,
                    Duration::from_secs(30),
                    Raise {
                        key: format!("cluster:db:{service}:unheard"),
                        kind: "database",
                        severity: Severity::Bad,
                        title: format!("{service} is waiting for another copy"),
                        text: format!("The copy on {} may have saved changes that the others don't, so nothing has taken over yet. Bring it back, or move {service} now to go on without them.", names.join(" and ")),
                        service: Some(service),
                        server: names.first().cloned(),
                    },
                )
                .await;
                continue;
            }
            let ready = |id: u64, s: &crate::databases::Stats| s.standby && !s.fenced && (hurry || !outdated(id));
            if !roles.iter().any(|(id, s)| ready(*id, s))
                && let Some((id, _)) = roles.iter().find(|(id, s)| s.standby && !s.fenced && outdated(**id))
            {
                let (from, standby) = (named(now, at.id), named(now, *id));
                note(
                    server,
                    still,
                    Duration::ZERO,
                    Raise {
                        key: format!("cluster:db:{service}:outdated"),
                        kind: "database",
                        severity: Severity::Bad,
                        title: format!("{service}'s standby is from before its upgrade"),
                        text: format!("{from} went offline during the upgrade, so the copy on {standby} may be missing changes. Bring {from} back, or move {service} now to use that copy as it is."),
                        service: Some(service),
                        server: Some(standby),
                    },
                )
                .await;
                continue;
            }
            let mut candidates = roles.clone();
            candidates.retain(|id, s| ready(*id, s));
            let Some((id, stats)) = most_caught_up(&candidates, |_| true) else {
                if server.deployer.worth_saying(service, "no standby") {
                    tracing::warn!(
                        service,
                        roles = ?roles.iter().map(|(id, s)| (*id, s.standby, s.following, s.fenced)).collect::<Vec<_>>(),
                        "the database writer is offline, but no standby is ready to take over"
                    );
                }
                continue;
            };
            let last = server.deployer.positions.lock().unwrap().get(service).copied();
            let behind = match (last, stats.position) {
                (Some(last), Some(position)) => Some(last.saturating_sub(position)),
                _ => None,
            };
            tracing::warn!(service, from = at.id, to = id, ?behind, "a standby is taking over");
            role(server, *id, service, "promote", json!({})).await?;
            set_writer(server, service, *id, Some(writer.server)).await?;
            let (from, to) = (named(now, at.id), named(now, *id));
            let lost = match behind {
                Some(bytes) if bytes > 0 => format!(
                    " At least {} of changes hadn't reached it. They'll be kept in a backup on {from} when it's back.",
                    crate::alerts::size(bytes)
                ),
                _ => format!(" Any changes {from} took after it lost touch will be kept in a backup there when it's back."),
            };
            tell(
                server,
                Raise {
                    key: format!("cluster:db:{service}:takeover"),
                    kind: "database",
                    severity: Severity::Warn,
                    title: format!("{to} took over writes for {service}"),
                    text: format!("{from} went offline, so the copy on {to} now takes writes.{lost}"),
                    service: Some(service),
                    server: Some(to),
                },
            )
            .await;
            let standbys: Vec<u64> = roles.keys().copied().filter(|s| s != id).collect();
            if let Err(error) = keep_slots(server, service, *id, standbys).await {
                tracing::warn!(%error, service, "keeping standby slots after a takeover");
            }
            continue;
        }
        let Some(writing) = roles.get(&at.id) else {
            continue;
        };
        server.deployer.said.lock().unwrap().remove(service);
        if writing.standby || writing.fenced {
            role(server, at.id, service, "promote", json!({})).await?;
            continue;
        }
        if let Some(position) = writing.position {
            server.deployer.positions.lock().unwrap().insert(service.clone(), position);
        }
        let copies: Vec<u64> = holders.iter().map(|s| s.id).collect();
        let known = followers(&copies, at.id, writing.standbys, &roles, &joining);
        server.deployer.following.lock().unwrap().insert(service.clone(), known);
        let runs = super::plan::postgres_on(&now.world, at.id, service);
        if let Some(runs) = runs
            && !now.world.rolling.contains_key(service)
        {
            server.deployer.versions.lock().unwrap().insert(service.clone(), runs.to_owned());
        }
        let notes = warnings.entry(service.clone()).or_default();
        if writing.archive_failing {
            notes.push(format!("Server {} can't save its database change log, so restoring to a point in time may not work.", at.id));
        }
        for (id, stats) in &roles {
            if !stats.archive_failing {
                continue;
            }
            let name = named(now, *id);
            note(
                server,
                still,
                Duration::from_secs(120),
                Raise {
                    key: format!("cluster:db:{service}:archive:{id}"),
                    kind: "database",
                    severity: Severity::Bad,
                    title: format!("{service} can't save its change log on {name}"),
                    text: "Restoring to a point in time may not work until this is fixed. Check that the server has free disk space.".into(),
                    service: Some(service),
                    server: Some(name),
                },
            )
            .await;
        }
        if wanted.running() >= 2 && !roles.iter().any(|(id, s)| *id != at.id && s.standby && s.following) {
            note(
                server,
                still,
                Duration::from_secs(300),
                Raise {
                    key: format!("cluster:db:{service}:nostandby"),
                    kind: "database",
                    severity: Severity::Warn,
                    title: format!("{service} has no up-to-date copy"),
                    text: format!("Only {} has the latest changes, so losing it would lose data.", named(now, at.id)),
                    service: Some(service),
                    server: None,
                },
            )
            .await;
        }
        if wanted.synchronous || writing.synchronous {
            let ready = wanted.synchronous
                && roles
                    .iter()
                    .any(|(id, s)| *id != at.id && s.standby && s.following);
            if !ready && writing.synchronous && !server.cluster.confirm_leading().await {
                tracing::warn!(
                    service,
                    "the standby isn't following, but this server can't confirm it still leads, so writes keep waiting for it"
                );
            } else if writing.synchronous != ready {
                let action = if ready { "sync" } else { "unsync" };
                match role(server, at.id, service, action, json!({})).await {
                    Ok(()) if ready => tracing::info!(service, "writes wait for the standby again"),
                    Ok(()) => tracing::warn!(service, "writes no longer wait for the standby"),
                    Err(error) => tracing::warn!(%error, service, action, "changing whether writes wait for the standby"),
                }
            }
        }
        let standbys: Vec<u64> = holders
            .iter()
            .map(|s| s.id)
            .filter(|id| *id != at.id)
            .collect();
        let mut slots_checked = false;
        for (id, stats) in &roles {
            let another = super::plan::postgres_on(&now.world, *id, service).zip(runs).is_some_and(|(a, b)| a != b);
            if *id == at.id || another {
                continue;
            }
            if stats.archive_failing {
                notes.push(format!("Server {id} can't save its database change log."));
            }
            let key = (service.clone(), *id);
            let generation = roles.get(&at.id).map(|s| s.generation);
            let outdated = generation.is_some_and(|g| g != stats.generation);
            let healthy = stats.standby && stats.following && !outdated;
            let drifted = {
                let mut drifting = server.deployer.drifting.lock().unwrap();
                if healthy {
                    drifting.remove(&key);
                    false
                } else {
                    let since = *drifting.entry(key.clone()).or_insert_with(Instant::now);
                    !stats.standby || outdated || since.elapsed() >= DRIFT
                }
            };
            let postgres = wanted
                .database
                .as_ref()
                .is_some_and(|d| d.engine == crate::databases::Engine::Postgres);
            if healthy && postgres && stats.slot.is_none() {
                let adopted = async {
                    keep_slots(server, service, at.id, standbys.clone()).await?;
                    role(server, *id, service, "slot", json!({ "server_id": id })).await
                }
                .await;
                match adopted {
                    Ok(()) => tracing::info!(service, server = id, "the standby now keeps its place on the writer"),
                    Err(error) => tracing::warn!(%error, service, server = id, "giving the standby a slot"),
                }
            }
            if !healthy {
                notes.push(format!("The standby on server {id} isn't keeping up."));
                let name = named(now, *id);
                note(
                    server,
                    still,
                    Duration::from_secs(180),
                    Raise {
                        key: format!("cluster:db:{service}:standby:{id}"),
                        kind: "database",
                        severity: Severity::Warn,
                        title: format!("The copy of {service} on {name} isn't keeping up"),
                        text: "It's being rebuilt from the copy that takes writes.".into(),
                        service: Some(service),
                        server: Some(name),
                    },
                )
                .await;
                if stats.standby && !slots_checked {
                    slots_checked = true;
                    if let Err(error) = keep_slots(server, service, at.id, standbys.clone()).await {
                        tracing::warn!(%error, service, "keeping standby slots");
                    }
                }
            }
            let waiting = server
                .deployer
                .retry
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|(_, after)| Instant::now() < *after);
            // It may have finished joining after its role was read.
            let just_joined = joining.contains(id);
            if !drifted || waiting || just_joined || !server.deployer.seeding.lock().unwrap().insert(key.clone()) {
                continue;
            }
            let (server, service, writer, seeding) = (
                server.clone(),
                service.clone(),
                at.id,
                server.deployer.seeding.clone(),
            );
            let follower = *id;
            let had_writes = now.state.writers.get(&service).and_then(|w| w.took_over_from) == Some(follower);
            let fresh = stats.untouched() && !had_writes;
            if (!stats.standby || stats.fenced)
                && !fresh
                && !server.deployer.retry.lock().unwrap().contains_key(&key)
            {
                tracing::warn!(
                    service,
                    server = follower,
                    writer,
                    "a second copy accepted changes; it's backed up before it follows the writer again"
                );
                let name = named(now, follower);
                tell(
                    &server,
                    Raise {
                        key: format!("cluster:db:{service}:diverged:{follower}"),
                        kind: "database",
                        severity: Severity::Warn,
                        title: format!("The copy of {service} on {name} may have changes the others don't"),
                        text: format!("It was backed up on {name} before it started following {} again.", named(now, writer)),
                        service: Some(&service),
                        server: Some(name),
                    },
                )
                .await;
            }
            let standbys = standbys.clone();
            let generation = generation.flatten();
            server.deployer.following.lock().unwrap().entry(service.clone()).or_default().insert(follower);
            tokio::spawn(async move {
                let result = async {
                    keep_slots(&server, &service, writer, standbys).await?;
                    role(
                        &server,
                        follower,
                        &service,
                        "follow",
                        json!({ "host": crate::databases::address(&service), "server_id": follower, "generation": generation, "writer": writer }),
                    )
                    .await
                }
                .await;
                {
                    let mut retry = server.deployer.retry.lock().unwrap();
                    match result {
                        Ok(()) => {
                            retry.remove(&(service.clone(), follower));
                        }
                        Err(error) => {
                            tracing::warn!(%error, service, server = follower, "making a standby");
                            let answered = !matches!(error, AppError::Api(_, "server_unreachable"));
                            if answered && !server.cluster.unreachable(follower) {
                                let mut following = server.deployer.following.lock().unwrap();
                                if let Some(known) = following.get_mut(&service) {
                                    known.remove(&follower);
                                }
                            }
                            let tries =
                                retry.get(&(service.clone(), follower)).map_or(0, |(n, _)| *n) + 1;
                            let wait =
                                (STEP_RETRY * 2u32.pow(tries.min(10) - 1)).min(RETRY_CAP);
                            retry.insert((service.clone(), follower), (tries, Instant::now() + wait));
                        }
                    }
                }
                server
                    .deployer
                    .drifting
                    .lock()
                    .unwrap()
                    .remove(&(service.clone(), follower));
                seeding.lock().unwrap().remove(&(service, follower));
            });
        }
    }
    warnings.retain(|_, notes| !notes.is_empty());
    server.deployer.activity.lock().unwrap().databases = warnings;
    Ok(())
}

struct Switching<'a> {
    deployer: &'a Deployer,
    service: &'a str,
}

impl<'a> Switching<'a> {
    fn start(deployer: &'a Deployer, service: &'a str) -> Result<Self> {
        if !deployer.switching.lock().unwrap().insert(service.to_owned()) {
            return Err(AppError::Api(axum::http::StatusCode::CONFLICT, "busy"));
        }
        Ok(Self { deployer, service })
    }
}

impl Drop for Switching<'_> {
    fn drop(&mut self) {
        self.deployer.switching.lock().unwrap().remove(self.service);
    }
}

/// Has to run on the leader, so that its deploys leave the database alone meanwhile.
pub async fn switch_writer(server: &Hosted, service: &str, to: u64) -> Result<()> {
    let _switching = Switching::start(&server.deployer, service)?;
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let writer = state.writers.get(service).ok_or(AppError::Api(
        axum::http::StatusCode::CONFLICT,
        "no_standby",
    ))?;
    if writer.server == to {
        return Ok(());
    }
    let world = world(server).await?;
    let roles = database_roles(server, &world, service).await;
    let generation = roles.get(&writer.server).map(|s| s.generation);
    let ready = |s: &crate::databases::Stats| {
        s.standby && s.following && generation.is_none_or(|g| g == s.generation)
    };
    if !roles.get(&to).is_some_and(ready) {
        return Err(AppError::Api(
            axum::http::StatusCode::CONFLICT,
            "standby_not_ready",
        ));
    }
    let from = writer.server;
    let up = world.servers.iter().any(|s| s.id == from && s.up);
    if up {
        send(
            server,
            from,
            "POST",
            format!("/api/services/{service}/stop"),
            json!({}),
        )
        .await?;
        sleep(Duration::from_secs(2)).await;
    }
    role(server, to, service, "promote", json!({})).await?;
    set_writer(server, service, to, None).await?;
    if up {
        let started = send(
            server,
            from,
            "POST",
            format!("/api/services/{service}/start"),
            json!({}),
        )
        .await;
        if let Err(error) = started {
            tracing::warn!(%error, service, server = from, "starting the copy that took writes before; the next round tries again");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_step_waits_longer_each_time_and_a_new_release_tries_it_again() {
        let update = |service: &str, revision: &str| Step::Update {
            service: service.into(),
            on: 1,
            revision: Some(revision.into()),
        };
        let (broken, fixed) = (update("web", "a"), update("web", "b"));
        let start = Instant::now();
        let mut rollouts = Rollouts::default();
        let refused = crate::failed::compose("no".into());
        rollouts.start(Some(1), std::slice::from_ref(&broken), start);
        assert!(!rollouts.waits(&broken, start));
        rollouts.failed(&broken, &refused, start);
        assert!(rollouts.waits(&broken, start + STEP_RETRY - Duration::from_secs(1)));
        assert!(!rollouts.waits(&broken, start + STEP_RETRY));
        assert!(!rollouts.waits(&update("api", "a"), start), "others go ahead");
        assert!(!rollouts.waits(&fixed, start), "a fix doesn't wait");
        rollouts.failed(&broken, &refused, start);
        assert!(rollouts.waits(&broken, start + STEP_RETRY));
        for _ in 0..40 {
            rollouts.failed(&broken, &refused, start);
        }
        assert!(!rollouts.waits(&broken, start + STEP_RETRY_CAP));
        rollouts.start(Some(1), std::slice::from_ref(&broken), start);
        assert!(rollouts.waits(&broken, start));
        rollouts.start(Some(2), std::slice::from_ref(&broken), start);
        assert!(!rollouts.waits(&broken, start), "deploying again tries right away");
        rollouts.start(Some(2), &[fixed], start);
        assert!(rollouts.failing.is_empty());
    }

    #[test]
    fn a_step_that_comes_back_waits_and_a_busy_service_does_not_back_off() {
        let step = Step::Start { service: "web".into(), on: 1 };
        let start = Instant::now();
        let mut rollouts = Rollouts::default();
        rollouts.start(Some(1), std::slice::from_ref(&step), start);
        rollouts.worked(&step, start);
        assert!(rollouts.waits(&step, start));
        assert!(!rollouts.waits(&step, start + SAME_STEP_AFTER));
        let busy = AppError::Api(axum::http::StatusCode::CONFLICT, "busy");
        for _ in 0..5 {
            rollouts.failed(&step, &busy, start);
        }
        assert!(rollouts.waits(&step, start));
        assert!(!rollouts.waits(&step, start + SAME_STEP_AFTER));
        assert!(rollouts.busy.contains("web") && rollouts.failing.is_empty());
        assert!(rollouts.failed.is_empty(), "being busy doesn't fail the release");
    }

    #[test]
    fn a_server_takes_a_few_rollouts_at_once_and_fewer_retries() {
        let mut rollouts = Rollouts::default();
        let step = |name: &str, on: u64| Step::Start { service: name.into(), on };
        let on = |ids: &[u64]| ids.iter().copied().collect::<BTreeSet<u64>>();
        rollouts.failed(&step("broken", 1), &crate::failed::compose("no".into()), Instant::now());
        for n in 0..ROLLOUTS_PER_SERVER {
            assert!(rollouts.room("web", &on(&[1])));
            assert_eq!(rollouts.room("broken", &on(&[1])), n < RETRIES_PER_SERVER);
            let name = format!("s{n}");
            let rollout = Rollout {
                step: step(&name, 1),
                text: String::new(),
                servers: on(&[1]),
                revision: None,
                database: false,
            };
            rollouts.running.insert(name, rollout);
        }
        assert!(!rollouts.room("web", &on(&[1, 2])));
        assert!(rollouts.room("web", &on(&[2])));
    }

    #[test]
    fn a_cut_off_writer_is_read_only_before_a_standby_takes_over() {
        let worst_fence = crate::cluster::PEER_SILENCE
            + crate::fence::FENCE_AFTER
            + Duration::from_secs(1)
            + crate::services::FENCE_WITHIN;
        assert!(worst_fence < TAKEOVER_MARGIN);
    }

    #[test]
    fn a_server_that_leads_again_forgets_which_copies_followed() {
        let deployer = Deployer::default();
        let knows = || deployer.following.lock().unwrap().contains_key("main");
        deployer.lead_in(Some(4));
        deployer.following.lock().unwrap().insert("main".into(), [3].into());
        deployer.lead_in(Some(4));
        assert!(knows());
        deployer.lead_in(Some(6));
        assert!(!knows(), "server 2 may have followed since");
    }

    #[test]
    fn a_standby_that_may_have_the_last_write_has_to_answer_first() {
        use crate::databases::Stats;
        let following = Stats { standby: true, following: true, ..Stats::default() };
        let alone = Stats { standby: true, ..Stats::default() };
        let writer = Stats::default();
        let copies = [1, 2, 3];
        let both = BTreeMap::from([(1, writer.clone()), (2, following.clone()), (3, following.clone())]);
        let nobody = BTreeSet::new();
        let known = followers(&copies, 1, 2, &both, &nobody);
        assert_eq!(known, [2, 3].into());
        let only = |id: u64| BTreeMap::from([(id, alone.clone())]);
        assert_eq!(unheard(Some(&known), &copies, 1, &only(2)), [3]);
        assert!(unheard(Some(&known), &copies, 1, &both).is_empty());

        let building = BTreeMap::from([(1, writer.clone()), (2, following.clone())]);
        let known = followers(&copies, 1, 1, &building, &nobody);
        assert!(unheard(Some(&known), &copies, 1, &only(2)).is_empty(), "a copy that isn't connected yet doesn't count");
        let known = followers(&copies, 1, 2, &building, &nobody);
        assert_eq!(unheard(Some(&known), &copies, 1, &only(2)), [3], "the writer still has it connected");
        let known = followers(&copies, 1, 1, &building, &[3].into());
        assert_eq!(unheard(Some(&known), &copies, 1, &only(2)), [3], "it can start following any moment");

        let back = BTreeMap::from([(1, writer.clone()), (2, following.clone()), (3, alone.clone())]);
        let known = followers(&copies, 1, 1, &back, &nobody);
        assert_eq!(unheard(Some(&known), &copies, 1, &only(2)), [3], "it's back, but isn't connected yet");
        let older = Stats { generation: Some(1), ..alone.clone() };
        let replaced = BTreeMap::from([(1, writer.clone()), (2, following.clone()), (3, older)]);
        let known = followers(&copies, 1, 1, &replaced, &nobody);
        assert!(unheard(Some(&known), &copies, 1, &only(2)).is_empty(), "it can't follow before it's rebuilt");

        assert_eq!(unheard(None, &copies, 1, &only(2)), [3], "a new leader can't know, so it waits");
        assert!(unheard(None, &[1, 2], 1, &only(2)).is_empty(), "a single standby has everything");
    }

    #[test]
    fn a_database_is_left_alone_while_its_writer_changes() {
        let deployer = Deployer::default();
        let first = Switching::start(&deployer, "main").unwrap();
        assert!(deployer.switching("main") && !deployer.switching("other"));
        assert!(Switching::start(&deployer, "main").is_err(), "one switch at a time");
        assert!(deployer.switching("main"), "a refused switch doesn't end the first");
        drop(first);
        assert!(!deployer.switching("main"));
    }

    #[test]
    fn the_most_caught_up_standby_takes_over() {
        use crate::databases::Stats;
        let standby = |position: Option<u64>, following: bool| Stats {
            standby: true,
            following,
            position,
            ..Stats::default()
        };
        let roles = BTreeMap::from([
            (1, standby(Some(500), false)),
            (2, standby(Some(900), false)),
            (3, standby(None, true)),
            (4, Stats { fenced: true, ..standby(Some(990), false) }),
        ]);
        let picked = most_caught_up(&roles, |s| s.standby && !s.fenced).map(|(id, _)| *id);
        assert_eq!(picked, Some(2));
        let primaries = BTreeMap::from([
            (1, Stats { position: Some(10), ..Stats::default() }),
            (2, Stats { position: Some(70_000), ..Stats::default() }),
        ]);
        assert_eq!(most_caught_up(&primaries, |s| !s.standby).map(|(id, _)| *id), Some(2));
    }

    #[test]
    fn fills_store_installs_like_the_service_store_does() {
        let service = json!({
            "versions": [
                { "version": "2.0-beta", "digest": "sha256:b", "channel": "beta" },
                { "version": "1.9", "digest": "sha256:a", "channel": "stable" },
            ],
            "settings": [
                { "id": "NAME", "kind": "text", "default": "home" },
                { "id": "FAST", "kind": "switch" },
                { "id": "MODE", "kind": "choice", "choices": [{ "value": "lite" }, { "value": "full" }] },
                { "id": "KEY", "kind": "text" },
            ],
        });
        assert_eq!(newest(&service).unwrap()["version"], "1.9");
        assert_eq!(digest_of(&service, "2.0-beta").unwrap(), "sha256:b");
        assert!(digest_of(&service, "3.0").is_err());
        let chosen = BTreeMap::from([("KEY".to_owned(), "secret".to_owned())]);
        let values = defaults(&service, &chosen);
        assert_eq!(values["NAME"], "home");
        assert_eq!(values["FAST"], "false");
        assert_eq!(values["MODE"], "lite");
        assert_eq!(values["KEY"], "secret");
    }
}
