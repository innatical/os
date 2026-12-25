use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use croner::{
    Cron,
    parser::{CronParser, Seconds, Year},
};
use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{MissedTickBehavior, interval};

use super::{
    Container, Grant, Placement, Problem, RawPlacement, RawUses, ServiceSpec, Spec, container,
    duration, placement,
    plan::{Server, Step},
    room::{Needs, RawNeeds, Room},
    run::{Current, Secrets, ask, hex, repo_ref, secrets, send, world_seen, Look},
    uses,
};
use crate::{
    alerts::{Raise, Severity},
    cluster::{DeployChange, DeployState},
    outside::Reaches,
    node::{Hosted, Node},
};
use innos::error::{AppError, Result};

pub const RUNS_KEPT: usize = 20;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const LONGEST: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const EVERY: Duration = Duration::from_secs(5);
const START_WAIT: u64 = 5 * 60;
const LOST_AFTER: u64 = 10 * 60;
const RETRY_FIRST: u64 = 60;
const RETRY_LONGEST: u64 = 30 * 60;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    pub container: Container,
    pub from: Option<String>,
    pub schedule: Option<Schedule>,
    pub before: BTreeSet<String>,
    pub timeout: Duration,
    pub overlap: Overlap,
    pub on: Placement,
    pub secrets: Vec<String>,
    pub databases: BTreeMap<String, Grant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<Needs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reaches: Option<Reaches>,
}

impl JobSpec {
    pub fn room(&self) -> Room {
        let room = self
            .needs
            .unwrap_or_default()
            .or(self.container.memory, self.container.cpus);
        Room { gpus: self.container.gpus, ..room }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Overlap {
    Forbid,
    Allow,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub cron: String,
    pub timezone: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawJob {
    from: Option<String>,
    schedule: Option<String>,
    #[serde(default)]
    before: Vec<String>,
    timezone: Option<String>,
    timeout: Option<String>,
    overlap: Option<String>,
    on: Option<RawPlacement>,
    #[serde(default)]
    secrets: Vec<String>,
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
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    tmpfs: Vec<String>,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    init: bool,
    memory: Option<toml::Value>,
    cpus: Option<toml::Value>,
    shm: Option<toml::Value>,
    gpus: Option<u64>,
    registry: Option<container::Registry>,
    capabilities: Option<Vec<String>>,
    needs: Option<RawNeeds>,
    reaches: Option<Vec<String>>,
}

impl Schedule {
    pub fn new(cron: &str, timezone: Option<&str>) -> Result<Self, &'static str> {
        let schedule = Self {
            cron: cron.trim().to_owned(),
            timezone: timezone.map(|tz| tz.trim().to_owned()),
        };
        schedule.parts().map(|_| schedule)
    }

    fn parts(&self) -> Result<(Cron, TimeZone), &'static str> {
        let cron = CronParser::builder()
            .seconds(Seconds::Disallowed)
            .year(Year::Disallowed)
            .build()
            .parse(&self.cron)
            .map_err(|_| "Set schedule to five cron fields, like \"0 3 * * *\" for 3am every day.")?;
        let zone = match &self.timezone {
            None => TimeZone::UTC,
            Some(name) => TimeZone::get(name).map_err(|_| {
                "Set timezone to a name like \"Europe/London\", or leave it out for UTC."
            })?,
        };
        Ok((cron, zone))
    }

    fn find(&self, at: u64, forward: bool) -> Option<u64> {
        let (cron, zone) = self.parts().ok()?;
        let at = Timestamp::from_second(i64::try_from(at).ok()?).ok()?.to_zoned_datetime(zone);
        let found = match forward {
            true => cron.find_next_occurrence(&at, false),
            false => cron.find_previous_occurrence(&at, true),
        };
        u64::try_from(found.ok()?.timestamp().as_second()).ok()
    }

    pub fn latest(&self, at: u64) -> Option<u64> {
        self.find(at, false)
    }

    pub fn next(&self, at: u64) -> Option<u64> {
        self.find(at, true)
    }
}

pub(super) fn check(
    name: &str,
    raw: RawJob,
    services: &BTreeMap<String, ServiceSpec>,
) -> Result<JobSpec, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut problem = |message: &str| problems.push(Problem::service(name, message));
    if !crate::services::valid_name(name) {
        problem("Use lowercase letters, numbers and hyphens for the job's name.");
    }
    let schedule = match raw.schedule.as_deref() {
        None if raw.before.is_empty() => {
            problem(
                "Say when it runs, like schedule = \"0 3 * * *\" for 3am every day, or which services it runs before, like before = [\"api\"].",
            );
            Err(())
        }
        None => Ok(None),
        Some(cron) => Schedule::new(cron, raw.timezone.as_deref())
            .map(Some)
            .map_err(&mut problem),
    };
    if raw.schedule.is_none() && raw.timezone.is_some() {
        problem("timezone only goes with a schedule.");
    }
    let mut before = BTreeSet::new();
    for service in raw.before {
        match services.get(&service) {
            Some(found) if found.container().is_some() => {
                before.insert(service);
            }
            _ => problem(&format!(
                "{service} isn't one of your own services in this file. List services with an image or build in before."
            )),
        }
    }
    let timeout = match raw.timeout.as_deref() {
        None => DEFAULT_TIMEOUT,
        Some(text) => match duration(text) {
            Some(found) if found >= Duration::from_secs(60) && found <= LONGEST => found,
            _ => {
                problem("Set timeout to a time like \"30m\" or \"2h\", between a minute and a week.");
                DEFAULT_TIMEOUT
            }
        },
    };
    let overlap = match raw.overlap.as_deref() {
        None | Some("forbid") => Overlap::Forbid,
        Some("allow") => Overlap::Allow,
        Some(_) => {
            problem("Set overlap to \"forbid\" or \"allow\".");
            Overlap::Forbid
        }
    };
    let on = placement(raw.on, &mut problem);
    let mut databases = uses(name, raw.databases, &mut problem);
    let mut secrets = raw.secrets;
    for message in super::secret_problems(&secrets) {
        problem(&message);
    }
    let own = container::Raw {
        image: raw.image,
        build: raw.build,
        command: raw.command,
        entrypoint: raw.entrypoint,
        workdir: raw.workdir,
        user: raw.user,
        env: raw.env,
        files: raw.files,
        tmpfs: raw.tmpfs,
        read_only: raw.read_only,
        init: raw.init,
        memory: raw.memory,
        cpus: raw.cpus,
        shm: raw.shm,
        gpus: raw.gpus,
        registry: raw.registry,
        capabilities: raw.capabilities,
        ..container::Raw::default()
    };
    let reaches = match raw.reaches {
        Some(raw) => Some(Reaches::check(raw, &mut problem)),
        None => raw
            .from
            .as_ref()
            .and_then(|from| services.get(from)?.reaches.clone()),
    };
    let container = match &raw.from {
        None => {
            secrets.sort();
            secrets.dedup();
            own.check(&secrets, &mut problem)
        }
        Some(from) => match services.get(from).and_then(|s| Some((s, s.container()?))) {
            Some((service, base)) => {
                if own.image.is_some()
                    || own.build.is_some()
                    || !own.files.is_empty()
                    || own.registry.is_some()
                {
                    problem(
                        "A job that runs from a service uses that service's image. Take out image, build, files and registry.",
                    );
                }
                secrets.extend(service.secrets.iter().cloned());
                secrets.sort();
                secrets.dedup();
                for (db, grant) in &service.databases {
                    databases.entry(db.clone()).or_insert_with(|| grant.clone());
                }
                let mut notes = Vec::new();
                let own = own.convert(&mut notes);
                let mut container = Container {
                    port: None,
                    ports: Vec::new(),
                    volumes: BTreeMap::new(),
                    health: None,
                    ready: None,
                    gpus: own.gpus,
                    ..base.clone()
                };
                container.command = own.command.or(container.command);
                container.entrypoint = own.entrypoint.or(container.entrypoint);
                container.workdir = own.workdir.or(container.workdir);
                container.user = own.user.or(container.user);
                container.env.extend(own.env);
                container.tmpfs.extend(own.tmpfs);
                container.read_only |= own.read_only;
                container.init |= own.init;
                container.memory = own.memory.or(container.memory);
                container.cpus = own.cpus.or(container.cpus);
                container.shm = own.shm.or(container.shm);
                container.capabilities = own.capabilities.or(container.capabilities);
                notes.extend(container.problems());
                notes.extend(container.secret_problems(&secrets));
                notes.iter().for_each(|note| problem(note));
                notes.is_empty().then_some(container)
            }
            None => {
                problem(&format!(
                    "{from} isn't one of your own services in this file. Set from to a service with an image or build."
                ));
                None
            }
        },
    };
    let limits = container.as_ref().map(|c| (c.memory, c.cpus)).unwrap_or_default();
    let needs = raw.needs.map(|raw| raw.check(limits.0, limits.1, &mut problem));
    match (container, schedule) {
        (Some(container), Ok(schedule)) if problems.is_empty() => Ok(JobSpec {
            container: Container {
                cut: reaches.as_ref().is_some_and(Reaches::cut),
                ..container
            },
            reaches,
            from: raw.from,
            schedule,
            before,
            timeout,
            overlap,
            on,
            secrets,
            databases,
            needs,
        }),
        _ => Err(problems),
    }
}

pub fn due(schedule: &Schedule, fired: Option<u64>, since: u64, now: u64) -> Option<u64> {
    let latest = schedule.latest(now)?;
    (latest > fired.unwrap_or(0).max(since)).then_some(latest)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobState {
    pub fired: Option<u64>,
    pub runs: Vec<Run>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub due: Option<u64>,
    pub server: Option<u64>,
    pub fired_at: u64,
    pub started_at: Option<u64>,
    pub finished_at: Option<u64>,
    pub status: Status,
    pub exit: Option<i64>,
    pub error: Option<String>,
    #[serde(default)]
    pub log: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Running,
    Succeeded,
    Failed,
    TimedOut,
    Skipped,
    Lost,
}

impl Status {
    pub fn finished(self) -> bool {
        !matches!(self, Status::Pending | Status::Running)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum JobChange {
    Fired {
        job: String,
        run: Run,
        overlap: Overlap,
    },
    Started {
        job: String,
        id: String,
        at: u64,
    },
    Finished {
        job: String,
        id: String,
        at: u64,
        status: Status,
        exit: Option<i64>,
        error: Option<String>,
        log: String,
    },
    Keep(BTreeSet<String>),
}

impl std::fmt::Display for JobChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JobChange::Fired { job, .. } => write!(f, "run the job {job}"),
            JobChange::Started { job, .. } => write!(f, "note that {job} started"),
            JobChange::Finished { job, status, .. } => write!(f, "note that {job} ended: {status:?}"),
            JobChange::Keep(jobs) => write!(f, "keep the runs of {} jobs", jobs.len()),
        }
    }
}

fn run_mut<'a>(jobs: &'a mut BTreeMap<String, JobState>, job: &str, id: &str) -> Option<&'a mut Run> {
    jobs.get_mut(job)?.runs.iter_mut().find(|r| r.id == id)
}

pub fn apply(jobs: &mut BTreeMap<String, JobState>, change: &JobChange) {
    match change {
        JobChange::Fired { job, run, overlap } => {
            let state = jobs.entry(job.clone()).or_default();
            if state.runs.iter().any(|r| r.id == run.id) {
                return;
            }
            if let Some(due) = run.due {
                if state.fired.is_some_and(|fired| fired >= due) {
                    return;
                }
                state.fired = Some(due);
            }
            let mut run = run.clone();
            let busy = state.runs.iter().any(|r| !r.status.finished());
            if run.status == Status::Pending && *overlap == Overlap::Forbid && busy {
                run.status = Status::Skipped;
                run.finished_at = Some(run.fired_at);
                run.error = Some("The last run was still going.".into());
            }
            state.runs.push(run);
            while state.runs.len() > RUNS_KEPT {
                match state.runs.iter().position(|r| r.status.finished()) {
                    Some(oldest) => {
                        state.runs.remove(oldest);
                    }
                    None => break,
                }
            }
        }
        JobChange::Started { job, id, at } => {
            if let Some(run) = run_mut(jobs, job, id) {
                if run.status == Status::Pending {
                    run.status = Status::Running;
                    run.started_at = Some(*at);
                }
            }
        }
        JobChange::Finished {
            job,
            id,
            at,
            status,
            exit,
            error,
            log,
        } => {
            if let Some(run) = run_mut(jobs, job, id)
                && !run.status.finished()
                && status.finished()
            {
                run.status = *status;
                run.finished_at = Some(*at);
                run.exit = *exit;
                run.error = error.clone();
                run.log = log.clone();
            }
        }
        JobChange::Keep(kept) => jobs.retain(|job, _| kept.contains(job)),
    }
}

pub fn pick(
    servers: &[Server],
    on: &Placement,
    busy: &BTreeMap<u64, usize>,
    preferred: &BTreeSet<u64>,
    fits: impl Fn(&Server) -> bool,
) -> Option<u64> {
    servers
        .iter()
        .filter(|s| s.up && !s.draining && on.allows(s))
        .min_by_key(|s| {
            (
                !fits(s),
                !preferred.contains(&s.id),
                busy.get(&s.id).copied().unwrap_or(0),
                s.id,
            )
        })
        .map(|s| s.id)
}

fn busy(state: &DeployState) -> BTreeMap<u64, usize> {
    let mut busy = BTreeMap::new();
    for run in state.jobs.values().flat_map(|j| &j.runs) {
        if let (false, Some(server)) = (run.status.finished(), run.server) {
            *busy.entry(server).or_default() += 1;
        }
    }
    busy
}

fn run_of(state: &DeployState, job: &str, id: &str) -> Option<Run> {
    state.jobs.get(job)?.runs.iter().find(|r| r.id == id).cloned()
}

pub async fn fire(
    server: &Hosted,
    name: &str,
    job: &JobSpec,
    due: Option<u64>,
    key: Option<String>,
) -> Result<Run> {
    let world = world_seen(server, Look::Loose).await?;
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let preferred = job
        .from
        .as_ref()
        .and_then(|from| state.placed.get(from))
        .cloned()
        .unwrap_or_default();
    let reading = server.cluster.deploy_reading().await;
    let mut used = super::plan::loads(&reading.or_default().scaled(&state.scaled), &world);
    if let Some(spec) = reading.spec() {
        for (other, jobs) in &state.jobs {
            let Some(room) = spec.jobs.get(other).map(JobSpec::room) else {
                continue;
            };
            for on in jobs.runs.iter().filter(|r| !r.status.finished()).filter_map(|r| r.server) {
                let load = used.entry(on).or_default();
                load.used = load.used.plus(room);
            }
        }
    }
    let gpus = job.container.gpus;
    let servers: Vec<Server> = world
        .servers
        .iter()
        .filter(|s| gpus == 0 || super::plan::free(s, &used).is_some_and(|free| free.gpus >= gpus))
        .cloned()
        .collect();
    let on = pick(&servers, &job.on, &busy(&state), &preferred, |server| {
        super::plan::free(server, &used).is_none_or(|free| free.holds(job.room()) > 0)
    });
    let now = innos::now();
    let run = Run {
        id: uuid::Uuid::new_v4().simple().to_string(),
        due,
        server: on,
        fired_at: now,
        started_at: None,
        finished_at: on.is_none().then_some(now),
        status: if on.is_some() { Status::Pending } else { Status::Failed },
        exit: None,
        error: on
            .is_none()
            .then(|| match gpus {
                0 => "No server it's allowed to run on was online.".to_owned(),
                _ => "No server it's allowed to run on had enough free GPUs.".to_owned(),
            }),
        log: String::new(),
        key,
    };
    server
        .cluster
        .deploy_change(DeployChange::Job(JobChange::Fired {
            job: name.to_owned(),
            run: run.clone(),
            overlap: job.overlap,
        }))
        .await?;
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    run_of(&state, name, &run.id).ok_or(AppError::Api(
        axum::http::StatusCode::CONFLICT,
        "already_fired",
    ))
}

/// A service with a rollout runs the same version under two names, and it should only be migrated for once.
fn versions(now: &Current) -> BTreeMap<String, (String, String)> {
    let mut versions: BTreeMap<String, (String, String)> = now
        .world
        .revisions
        .iter()
        .map(|(name, revision)| (name.clone(), (name.clone(), revision.clone())))
        .collect();
    versions.extend(now.spec.rollouts.versions.clone());
    versions
}

fn migration_key(job: &JobSpec, commit: Option<&str>, versions: &BTreeMap<String, (String, String)>) -> String {
    let mut text = serde_json::to_string(&job.container).unwrap_or_default();
    if job.container.from_repo() {
        text.push_str(&format!("\ncommit {}", commit.unwrap_or_default()));
    }
    let mut lines: Vec<String> = job
        .before
        .iter()
        .map(|service| match versions.get(service) {
            Some((name, version)) => format!("\n{name} {version}"),
            None => format!("\n{service} "),
        })
        .collect();
    lines.sort();
    text.push_str(&lines.concat());
    hex(&text)
}

pub fn current_key(now: &Current, name: &str) -> Option<String> {
    let job = now.spec.jobs.get(name).filter(|j| !j.before.is_empty())?;
    Some(migration_key(job, super::run::deployed_commit(&now.state), &versions(now)))
}

fn retry_after(failures: usize) -> u64 {
    let doublings = u32::try_from(failures.saturating_sub(1)).unwrap_or(u32::MAX).min(10);
    (RETRY_FIRST << doublings).min(RETRY_LONGEST)
}

pub fn changes_code(step: &Step) -> bool {
    matches!(
        step,
        Step::Install { .. } | Step::Update { revision: Some(_), .. }
    )
}

#[derive(Debug, PartialEq)]
pub enum Hold {
    Waiting,
    Failed(String),
}

#[derive(Debug, PartialEq)]
enum Next {
    Done,
    Wait,
    Fire,
}

fn decide<'a>(runs: &'a [Run], key: &str, ready: bool, now: u64) -> (Next, Option<&'a Run>) {
    let mine: Vec<&Run> = runs.iter().filter(|r| r.key.as_deref() == Some(key)).collect();
    if mine.iter().any(|r| r.status == Status::Succeeded) {
        return (Next::Done, None);
    }
    let failures: Vec<&Run> = mine
        .iter()
        .copied()
        .filter(|r| r.status.finished() && r.status != Status::Skipped)
        .collect();
    let last = failures.last().copied();
    let busy = runs.iter().any(|r| !r.status.finished());
    let retry_at = last
        .and_then(|r| r.finished_at)
        .map_or(0, |at| at + retry_after(failures.len()));
    match !busy && ready && now >= retry_at {
        true => (Next::Fire, last),
        false => (Next::Wait, last),
    }
}

pub async fn gate(server: &Hosted, now: &Current) -> BTreeMap<String, Hold> {
    let mut held = BTreeMap::new();
    let commit = super::run::deployed_commit(&now.state);
    for (name, job) in now.spec.jobs.iter().filter(|(_, j)| !j.before.is_empty()) {
        let gated: Vec<&String> = job
            .before
            .iter()
            .filter(|service| {
                now.plan
                    .steps
                    .iter()
                    .any(|step| step.service() == service.as_str() && changes_code(step))
            })
            .collect();
        if gated.is_empty() {
            continue;
        }
        let key = migration_key(job, commit, &versions(now));
        let runs = now.state.jobs.get(name).map_or(&[][..], |j| j.runs.as_slice());
        let ready = job.databases.keys().all(|db| now.state.writers.contains_key(db));
        let (next, failed) = decide(runs, &key, ready, innos::now());
        if next == Next::Done {
            continue;
        }
        if next == Next::Fire {
            match fire(server, name, job, None, Some(key)).await {
                Ok(run) => tracing::info!(job = name, run = run.id, "running a migration before deploying"),
                Err(error) => tracing::warn!(%error, job = name, "starting a migration"),
            }
        }
        let hold = || match failed {
            Some(run) => Hold::Failed(format!(
                "The migration {name} failed, so the new version waits. {}",
                describe(run, Some(job.timeout))
            )),
            None => Hold::Waiting,
        };
        for service in gated {
            held.insert(service.clone(), hold());
        }
    }
    held
}

pub fn holds(held: &BTreeMap<String, Hold>, step: &Step) -> bool {
    changes_code(step) && held.contains_key(step.service())
}

pub async fn keep_jobs(server: Node) {
    let mut tick = interval(EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut alerted = BTreeMap::new();
    loop {
        tick.tick().await;
        if !server.cluster.leading().await {
            alerted.clear();
            continue;
        }
        if let Err(error) = round(&server, &mut alerted).await {
            tracing::warn!(%error, "running scheduled jobs");
        }
    }
}

async fn round(server: &Node, alerted: &mut BTreeMap<String, String>) -> Result<()> {
    let Some(state) = server.cluster.deploy_state().await else {
        return Ok(());
    };
    let reading = server.cluster.read_deploy(&state);
    if !reading.is_current() {
        return Ok(());
    }
    let spec = reading.or_default();
    let since = state.deployed.as_ref().map_or(u64::MAX, |d| d.applied_at);
    if spec.jobs.is_empty() && state.jobs.is_empty() {
        return Ok(());
    }
    let now = innos::now();
    for (name, job) in &spec.jobs {
        let fired = state.jobs.get(name).and_then(|j| j.fired);
        if let Some(schedule) = &job.schedule
            && let Some(due) = due(schedule, fired, since, now)
        {
            match fire(server, name, job, Some(due), None).await {
                Ok(run) => tracing::info!(job = name, run = run.id, status = ?run.status, "fired a scheduled job"),
                Err(error) => tracing::warn!(%error, job = name, "firing a scheduled job"),
            }
        }
    }
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let mut found = None;
    for (name, kept) in &state.jobs {
        for run in kept.runs.iter().filter(|r| !r.status.finished()) {
            if !server.cluster.leading().await {
                return Ok(());
            }
            if let Err(error) = follow(server, &spec, &state, name, run, &mut found).await {
                tracing::warn!(%error, job = name, run = run.id, "following a job run");
            }
        }
    }
    let gone: Vec<&String> = state
        .jobs
        .keys()
        .filter(|name| !spec.jobs.contains_key(*name))
        .collect();
    let settled = gone
        .iter()
        .all(|name| state.jobs[*name].runs.iter().all(|r| r.status.finished()));
    if !gone.is_empty() && settled {
        server
            .cluster
            .deploy_change(DeployChange::Job(JobChange::Keep(
                spec.jobs.keys().cloned().collect(),
            )))
            .await?;
    }
    alert(server, &spec, &state, alerted).await;
    Ok(())
}

async fn finish(
    server: &Hosted,
    job: &str,
    run: &Run,
    status: Status,
    exit: Option<i64>,
    error: Option<String>,
    log: String,
) -> Result<()> {
    server
        .cluster
        .deploy_change(DeployChange::Job(JobChange::Finished {
            job: job.to_owned(),
            id: run.id.clone(),
            at: innos::now(),
            status,
            exit,
            error,
            log,
        }))
        .await
}

async fn follow(
    server: &Hosted,
    spec: &Spec,
    state: &DeployState,
    name: &str,
    run: &Run,
    found: &mut Option<Secrets>,
) -> Result<()> {
    let now = innos::now();
    let job = spec.jobs.get(name);
    let Some(on) = run.server else {
        let error = Some("It wasn't given a server.".to_owned());
        return finish(server, name, run, Status::Lost, None, error, String::new()).await;
    };
    let path = format!("/api/deploy/runs/{}", run.id);
    if run.status == Status::Pending {
        let Some(job) = job else {
            let error = Some("It was taken out of the deploy file before it started.".to_owned());
            return finish(server, name, run, Status::Failed, None, error, String::new()).await;
        };
        if found.is_none() {
            *found = Some(secrets(server, spec).await);
        }
        let known = found.as_ref().map(|f| f.for_service(name)).unwrap_or_default();
        let env = found
            .as_ref()
            .map(|f| f.env_with_reads(name))
            .unwrap_or_default();
        let missing: Vec<&str> = job
            .secrets
            .iter()
            .filter(|key| !known.contains_key(*key))
            .map(String::as_str)
            .collect();
        let waited = now.saturating_sub(run.fired_at) >= START_WAIT;
        let unready = if !missing.is_empty() {
            Some(format!("It needs {} first.", missing.join(", ")))
        } else if !job.databases.is_empty() && env.is_empty() {
            Some("Its database logins weren't ready.".to_owned())
        } else {
            None
        };
        if let Some(error) = unready {
            if waited {
                return finish(server, name, run, Status::Failed, None, Some(error), String::new()).await;
            }
            return Ok(());
        }
        let repo = match job.container.from_repo() {
            true => Some(repo_ref(state)?),
            false => None,
        };
        let body = json!({
            "id": run.id,
            "job": name,
            "container": job.container,
            "repo": repo,
            "secrets": known,
            "env": env,
        });
        return match send(server, on, "POST", "/api/deploy/runs".into(), body).await {
            Ok(()) => {
                server
                    .cluster
                    .deploy_change(DeployChange::Job(JobChange::Started {
                        job: name.to_owned(),
                        id: run.id.clone(),
                        at: now,
                    }))
                    .await
            }
            Err(error) if waited => {
                let error = Some(format!("Server {on} couldn't start it: {error}"));
                finish(server, name, run, Status::Lost, None, error, String::new()).await
            }
            Err(error) => {
                tracing::debug!(%error, job = name, server = on, "starting a job run");
                Ok(())
            }
        };
    }
    let timeout = job.map(|j| j.timeout.as_secs());
    let started = run.started_at.unwrap_or(run.fired_at);
    let seen = match ask(server, on, &path).await {
        Ok(seen) => seen,
        Err(error) => {
            if now >= started + timeout.unwrap_or(0) + LOST_AFTER {
                let error = Some(format!("Server {on} stopped answering while it ran."));
                return finish(server, name, run, Status::Lost, None, error, String::new()).await;
            }
            tracing::debug!(%error, job = name, server = on, "checking on a job run");
            return Ok(());
        }
    };
    match seen["state"].as_str() {
        Some("exited" | "failed") => {
            let exit = seen["exit"].as_i64();
            let at = seen["finished_at"].as_u64().unwrap_or(now);
            let over = timeout.is_some_and(|t| at >= started + t);
            let status = match (exit, over) {
                (Some(0), _) => Status::Succeeded,
                (Some(_), true) => Status::TimedOut,
                _ => Status::Failed,
            };
            let error = seen["error"].as_str().map(str::to_owned);
            let log = seen["log"].as_str().unwrap_or_default().to_owned();
            finish(server, name, run, status, exit, error, log).await?;
            if let Err(error) = send(server, on, "DELETE", path, json!({})).await {
                tracing::debug!(%error, job = name, server = on, "cleaning up a job run");
            }
            Ok(())
        }
        Some("missing") => {
            let error = Some(format!("Its container on server {on} is gone."));
            finish(server, name, run, Status::Lost, None, error, String::new()).await
        }
        _ => {
            if timeout.is_none_or(|t| now >= started + t) {
                send(server, on, "POST", format!("{path}/stop"), json!({})).await?;
            }
            Ok(())
        }
    }
}

pub fn describe(run: &Run, timeout: Option<Duration>) -> String {
    let error = run.error.as_deref().map(|e| format!(" {e}")).unwrap_or_default();
    match run.status {
        Status::Failed => match run.exit {
            Some(code) => format!("It stopped with exit code {code}.{error}"),
            None => format!("It didn't start.{error}"),
        },
        Status::TimedOut => match timeout {
            Some(t) => format!(
                "It ran longer than its timeout of {} minutes, so it was stopped.",
                t.as_secs() / 60
            ),
            None => "It ran longer than its timeout, so it was stopped.".into(),
        },
        Status::Lost => format!("Its result was lost.{error}"),
        _ => error.trim().to_owned(),
    }
}

async fn alert(
    server: &Node,
    spec: &Spec,
    state: &DeployState,
    alerted: &mut BTreeMap<String, String>,
) {
    alerted.retain(|job, _| state.jobs.contains_key(job));
    for (name, kept) in &state.jobs {
        let Some(last) = kept
            .runs
            .iter()
            .rev()
            .find(|r| r.status.finished() && r.status != Status::Skipped)
        else {
            continue;
        };
        if alerted.get(name) == Some(&last.id) {
            continue;
        }
        let key = format!("cluster:job:{name}");
        let alerts = &server.services.alerts;
        let done = match last.status {
            Status::Succeeded => alerts.resolve(&key).await,
            _ => {
                alerts
                    .raise(Raise {
                        key,
                        kind: "job",
                        severity: Severity::Bad,
                        title: format!("The job {name} failed"),
                        text: describe(last, spec.jobs.get(name).map(|j| j.timeout)),
                        service: Some(name),
                        server: last.server.map(|id| id.to_string()),
                    })
                    .await
            }
        };
        match done {
            Ok(()) => {
                alerted.insert(name.clone(), last.id.clone());
            }
            Err(error) => tracing::warn!(%error, job = name, "noting a job's result"),
        }
    }
}

pub fn view(spec: &Spec, state: &DeployState, now: u64) -> Value {
    let names: BTreeSet<&String> = spec.jobs.keys().chain(state.jobs.keys()).collect();
    let jobs: Vec<Value> = names
        .into_iter()
        .map(|name| {
            let job = spec.jobs.get(name);
            let runs: Vec<&Run> = state
                .jobs
                .get(name)
                .map(|kept| kept.runs.iter().rev().collect())
                .unwrap_or_default();
            json!({
                "name": name,
                "deployed": job.is_some(),
                "schedule": job.and_then(|j| j.schedule.as_ref()).map(|s| &s.cron),
                "timezone": job
                    .and_then(|j| j.schedule.as_ref())
                    .map(|s| s.timezone.as_deref().unwrap_or("UTC")),
                "next": job.and_then(|j| j.schedule.as_ref()?.next(now)),
                "before": job.map(|j| &j.before),
                "timeout": job.map(|j| j.timeout.as_secs()),
                "overlap": job.map(|j| j.overlap),
                "from": job.and_then(|j| j.from.as_ref()),
                "image": job.map(|j| j.container.describe()),
                "runs": runs,
            })
        })
        .collect();
    json!({ "jobs": jobs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{Access, parse_toml};

    fn at(text: &str) -> u64 {
        text.parse::<Timestamp>().unwrap().as_second() as u64
    }

    fn run(id: &str, due: Option<u64>) -> Run {
        Run {
            id: id.into(),
            due,
            server: Some(1),
            fired_at: due.unwrap_or(0),
            started_at: None,
            finished_at: None,
            status: Status::Pending,
            exit: None,
            error: None,
            log: String::new(),
            key: None,
        }
    }

    fn fired(job: &str, run: Run) -> JobChange {
        JobChange::Fired {
            job: job.into(),
            run,
            overlap: Overlap::Forbid,
        }
    }

    fn ended(id: &str, key: &str, status: Status, at: u64) -> Run {
        Run {
            status,
            finished_at: Some(at),
            exit: Some(1),
            key: Some(key.into()),
            ..run(id, None)
        }
    }

    #[test]
    fn migrations_run_before_the_services_they_list() {
        let spec = parse_toml(
            r#"
            [services.api]
            background = true
            image = "ghcr.io/acme/api:2"
            port = 3000

            [services.worker]
            background = true
            image = "ghcr.io/acme/worker:2"

            [jobs.migrate]
            from = "api"
            command = ["api", "migrate"]
            before = ["api", "worker"]
            "#,
        )
        .unwrap();
        let job = &spec.jobs["migrate"];
        assert!(job.schedule.is_none());
        assert_eq!(job.before, BTreeSet::from(["api".to_owned(), "worker".to_owned()]));

        let line = |name: &str, version: &str| (name.to_owned(), version.to_owned());
        let revisions = BTreeMap::from([
            ("api".to_owned(), line("api", "a1")),
            ("worker".to_owned(), line("worker", "w1")),
        ]);
        let key = migration_key(job, None, &revisions);
        assert_eq!(key, migration_key(job, Some("abc"), &revisions));
        let mut worker_changed = revisions.clone();
        worker_changed.insert("worker".into(), line("worker", "w2"));
        assert_ne!(key, migration_key(job, None, &worker_changed));

        let about = |text: &str| -> Vec<String> {
            parse_toml(text)
                .unwrap_err()
                .into_iter()
                .map(|p| p.message)
                .collect()
        };
        assert!(about("[jobs.m]\nimage = \"m\"")[0].contains("before = [\"api\"]"));
        assert!(about("[jobs.m]\nimage = \"m\"\nbefore = [\"nope\"]")[0].contains("nope isn't one of your own services"));
        assert!(
            about("[databases.db]\nengine = \"postgres\"\n[jobs.m]\nimage = \"m\"\nbefore = [\"db\"]")
                .iter()
                .any(|p| p.contains("db isn't one of your own services"))
        );
        assert!(about("[services.a]\nimage = \"a\"\n[jobs.m]\nimage = \"m\"\nbefore = [\"a\"]\ntimezone = \"UTC\"")[0].contains("timezone only goes"));
    }

    #[test]
    fn a_migration_runs_once_and_retries_after_failing() {
        let now = 10_000;
        assert_eq!(decide(&[], "k", true, now).0, Next::Fire);
        assert_eq!(decide(&[], "k", false, now).0, Next::Wait);

        let pending = Run { key: Some("k".into()), ..run("p", None) };
        assert_eq!(decide(std::slice::from_ref(&pending), "k", true, now).0, Next::Wait);
        let other = run("scheduled", None);
        assert_eq!(decide(&[other], "k", true, now).0, Next::Wait);

        let done = Run { status: Status::Succeeded, ..pending };
        assert_eq!(decide(std::slice::from_ref(&done), "k", true, now).0, Next::Done);
        assert_eq!(decide(&[done], "k2", true, now).0, Next::Fire);

        let failed = ended("f1", "k", Status::Failed, now - 30);
        let (next, last) = decide(std::slice::from_ref(&failed), "k", true, now);
        assert_eq!(next, Next::Wait);
        assert_eq!(last.unwrap().id, "f1");
        assert_eq!(decide(std::slice::from_ref(&failed), "k", true, now + 30).0, Next::Fire);

        let twice = [failed, ended("f2", "k", Status::TimedOut, now)];
        assert_eq!(decide(&twice, "k", true, now + 119).0, Next::Wait);
        assert_eq!(decide(&twice, "k", true, now + 120).0, Next::Fire);
        assert_eq!(retry_after(20), RETRY_LONGEST);
    }

    #[test]
    fn only_steps_that_change_code_wait_for_a_migration() {
        let held = BTreeMap::from([("api".to_owned(), Hold::Waiting)]);
        let install = Step::Install { service: "api".into(), on: 1, version: None };
        let update = Step::Update { service: "api".into(), on: 1, revision: Some("r".into()) };
        let shown = Step::Update { service: "api".into(), on: 1, revision: None };
        let moved = Step::Move { service: "api".into(), from: 1, to: 2 };
        let start = Step::Start { service: "api".into(), on: 1 };
        let other = Step::Install { service: "web".into(), on: 1, version: None };
        assert!(holds(&held, &install));
        assert!(holds(&held, &update));
        assert!(!holds(&held, &shown));
        assert!(!holds(&held, &moved));
        assert!(!holds(&held, &start));
        assert!(!holds(&held, &other));
    }

    #[test]
    fn reads_jobs_written_like_services() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"

            [services.api]
            background = true
            image = "ghcr.io/acme/api:1"
            secrets = ["API_KEY"]
            env = { KEY = "${API_KEY}", LOG = "info" }
            databases = ["main"]
            port = 8080
            volumes = { data = "/data" }

            [jobs.cleanup]
            image = "ghcr.io/acme/tools:2"
            command = ["cleanup", "--older-than", "30d"]
            schedule = "0 3 * * *"
            timezone = "Europe/London"
            timeout = "30m"
            secrets = ["TOKEN"]
            env = { AUTH = "Bearer ${TOKEN}" }
            databases = { main = { name = "api", access = "read" } }
            on = "primary"

            [jobs.report]
            from = "api"
            command = "bin/report"
            schedule = "@hourly"
            overlap = "allow"
            env = { LOG = "debug" }
            "#,
        )
        .unwrap();
        let cleanup = &spec.jobs["cleanup"];
        assert_eq!(cleanup.schedule.as_ref().unwrap().timezone.as_deref(), Some("Europe/London"));
        assert_eq!(cleanup.timeout, Duration::from_secs(30 * 60));
        assert_eq!(cleanup.overlap, Overlap::Forbid);
        assert_eq!(cleanup.on, Placement::Primary);
        assert_eq!(cleanup.databases["main"].access, Access::Read);
        assert_eq!(cleanup.container.image.as_deref(), Some("ghcr.io/acme/tools:2"));
        let report = &spec.jobs["report"];
        assert_eq!(report.timeout, DEFAULT_TIMEOUT);
        assert_eq!(report.overlap, Overlap::Allow);
        assert_eq!(report.secrets, ["API_KEY"]);
        assert_eq!(report.databases["main"].database, "api");
        assert_eq!(report.container.image.as_deref(), Some("ghcr.io/acme/api:1"));
        assert_eq!(report.container.env["LOG"], "debug");
        assert_eq!(report.container.env["KEY"], "${API_KEY}");
        assert_eq!(report.container.port, None);
        assert!(report.container.volumes.is_empty());
        let logins = spec.logins("main");
        assert_eq!(logins["cleanup"].database, "api");
        assert_eq!(logins["report"].access, Access::Full);
        assert!(spec.reachers("main").unwrap().contains("report"));
    }

    #[test]
    fn explains_what_is_wrong_with_a_job() {
        let problems = parse_toml(
            r#"
            [databases.main]
            engine = "redis"

            [services.web]
            image = "nginx"

            [jobs.web]
            image = "x"
            schedule = "* * * * *"

            [jobs.never]
            image = "x"

            [jobs.odd]
            image = "x"
            schedule = "every day"
            timezone = "Mars/Olympus"
            timeout = "10s"
            overlap = "replace"
            env = { A = "${MISSING}" }

            [jobs.zone]
            image = "x"
            schedule = "0 3 * * *"
            timezone = "Mars/Olympus"

            [jobs.copy]
            from = "nothing"
            schedule = "0 3 * * *"

            [jobs.twice]
            from = "web"
            image = "y"
            schedule = "0 3 * * *"

            [jobs.seconds]
            image = "x"
            schedule = "0 0 3 * * *"
            "#,
        )
        .unwrap_err();
        let about = |job: &str| {
            problems
                .iter()
                .filter(|p| p.service.as_deref() == Some(job))
                .map(|p| p.message.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(about("web"), ["A job can't share a name with a service or database."]);
        assert!(about("never")[0].starts_with("Say when it runs"));
        assert_eq!(about("odd").len(), 4, "{:?}", about("odd"));
        assert!(about("zone")[0].starts_with("Set timezone"));
        assert!(about("copy")[0].starts_with("nothing isn't one of your own services"));
        assert!(about("twice")[0].starts_with("A job that runs from a service"));
        assert!(about("seconds")[0].starts_with("Set schedule"));
        assert!(parse_toml("[jobs.x]\nimage = \"x\"\nschedule = \"@daily\"\nport = 80").is_err());
        assert!(parse_toml("[jobs.x]\nimage = \"x\"\nschedule = \"@daily\"\nvolumes = { a = \"/a\" }").is_err());
        let reached = parse_toml(
            "[services.api]\nimage = \"a\"\nreached_by = [\"sync\"]\n[jobs.sync]\nimage = \"s\"\nschedule = \"@daily\"",
        );
        assert!(reached.is_ok());
    }

    #[test]
    fn schedules_follow_cron_in_utc_or_a_timezone() {
        let daily = Schedule::new("0 3 * * *", None).unwrap();
        let now = at("2026-12-17T10:30:00Z");
        assert_eq!(daily.latest(now), Some(at("2026-12-17T03:00:00Z")));
        assert_eq!(daily.next(now), Some(at("2026-12-18T03:00:00Z")));
        assert_eq!(daily.latest(at("2026-12-17T03:00:00Z")), Some(at("2026-12-17T03:00:00Z")));
        assert_eq!(daily.next(at("2026-12-17T03:00:00Z")), Some(at("2026-12-18T03:00:00Z")));
        let new_york = Schedule::new("0 3 * * *", Some("America/New_York")).unwrap();
        assert_eq!(new_york.next(now), Some(at("2026-12-18T08:00:00Z")));
        assert_eq!(
            new_york.next(at("2026-07-01T00:00:00Z")),
            Some(at("2026-07-01T07:00:00Z"))
        );
        let weekdays = Schedule::new("*/15 9-17 * * MON-FRI", None).unwrap();
        assert_eq!(
            weekdays.next(at("2026-12-18T17:50:00Z")),
            Some(at("2026-12-21T09:00:00Z"))
        );
        assert!(Schedule::new("61 * * * *", None).is_err());
        assert!(Schedule::new("0 3 * * *", Some("Nowhere/Special")).is_err());
    }

    #[test]
    fn fires_each_time_once_and_catches_up_at_most_once() {
        let hourly = Schedule::new("0 * * * *", None).unwrap();
        let deployed = at("2026-12-17T09:20:00Z");
        assert_eq!(due(&hourly, None, deployed, at("2026-12-17T09:59:59Z")), None);
        let ten = at("2026-12-17T10:00:00Z");
        assert_eq!(due(&hourly, None, deployed, ten), Some(ten));
        assert_eq!(due(&hourly, None, deployed, ten + 4), Some(ten));
        assert_eq!(due(&hourly, Some(ten), deployed, ten + 4), None);
        assert_eq!(due(&hourly, Some(ten), deployed, at("2026-12-17T10:59:00Z")), None);
        let down_until = at("2026-12-17T14:20:00Z");
        assert_eq!(
            due(&hourly, Some(ten), deployed, down_until),
            Some(at("2026-12-17T14:00:00Z"))
        );
        let redeployed = at("2026-12-17T14:10:00Z");
        assert_eq!(due(&hourly, Some(ten), redeployed, down_until), None);
    }

    #[test]
    fn the_raft_log_keeps_one_run_per_firing() {
        let mut jobs = BTreeMap::new();
        let ten = at("2026-12-17T10:00:00Z");
        apply(&mut jobs, &fired("cleanup", run("a", Some(ten))));
        apply(&mut jobs, &fired("cleanup", run("b", Some(ten))));
        apply(&mut jobs, &fired("cleanup", run("a", Some(ten + 3600))));
        let state = &jobs["cleanup"];
        assert_eq!(state.runs.len(), 1);
        assert_eq!(state.runs[0].id, "a");
        assert_eq!(state.fired, Some(ten));
        apply(&mut jobs, &fired("cleanup", run("c", Some(ten - 3600))));
        assert_eq!(jobs["cleanup"].runs.len(), 1);

        apply(&mut jobs, &fired("cleanup", run("d", Some(ten + 7200))));
        let skipped = &jobs["cleanup"].runs[1];
        assert_eq!((skipped.id.as_str(), skipped.status), ("d", Status::Skipped));
        apply(
            &mut jobs,
            &JobChange::Started {
                job: "cleanup".into(),
                id: "a".into(),
                at: ten + 1,
            },
        );
        let finished = |id: &str, status| JobChange::Finished {
            job: "cleanup".into(),
            id: id.into(),
            at: ten + 60,
            status,
            exit: Some(0),
            error: None,
            log: "done".into(),
        };
        apply(&mut jobs, &finished("a", Status::Succeeded));
        apply(&mut jobs, &finished("a", Status::Failed));
        let a = &jobs["cleanup"].runs[0];
        assert_eq!((a.status, a.started_at, a.log.as_str()), (Status::Succeeded, Some(ten + 1), "done"));
        apply(&mut jobs, &fired("cleanup", run("manual", None)));
        assert_eq!(jobs["cleanup"].runs[2].status, Status::Pending);
        assert_eq!(jobs["cleanup"].fired, Some(ten + 7200));
        apply(
            &mut jobs,
            &JobChange::Fired {
                job: "cleanup".into(),
                run: run("overlap", None),
                overlap: Overlap::Allow,
            },
        );
        assert_eq!(jobs["cleanup"].runs[3].status, Status::Pending);

        for n in 0..30 {
            apply(&mut jobs, &fired("cleanup", run(&format!("n{n}"), Some(ten + 10_000 + n))));
        }
        let runs = &jobs["cleanup"].runs;
        assert_eq!(runs.len(), RUNS_KEPT);
        assert!(runs.iter().any(|r| r.id == "manual"));
        assert!(runs.iter().any(|r| r.id == "overlap"));
        assert_eq!(runs.last().unwrap().id, "n29");
        apply(&mut jobs, &JobChange::Keep(BTreeSet::new()));
        assert!(jobs.is_empty());
    }

    #[test]
    fn runs_on_one_eligible_server_preferring_where_its_service_runs() {
        let server = |id: u64, name: &str| Server {
            id,
            name: name.into(),
            up: true,
            offline_for: Duration::ZERO,
            primary: id == 1,
            entry_only: false,
            temporary: false,
            draining: false,
            witness: false,
            room: None,
            machine: None,
        };
        let servers = vec![
            server(1, "tower"),
            Server {
                up: false,
                ..server(2, "nas")
            },
            server(3, "mini"),
            Server {
                draining: true,
                ..server(4, "old")
            },
        ];
        let none = BTreeSet::new();
        let busy = BTreeMap::from([(1, 2)]);
        assert_eq!(pick(&servers, &Placement::Any, &busy, &none, |_| true), Some(3));
        assert_eq!(pick(&servers, &Placement::Primary, &busy, &none, |_| true), Some(1));
        assert_eq!(
            pick(&servers, &Placement::Any, &busy, &BTreeSet::from([1]), |_| true),
            Some(1)
        );
        assert_eq!(
            pick(&servers, &Placement::Any, &busy, &BTreeSet::from([1]), |s| s.id != 1),
            Some(3)
        );
        assert_eq!(pick(&servers, &Placement::Primary, &busy, &none, |_| false), Some(1));
        let named = Placement::Servers(vec!["nas".into(), "old".into()]);
        assert_eq!(pick(&servers, &named, &busy, &none, |_| true), None);
    }
}
