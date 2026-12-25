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
use hyper::StatusCode;
use tokio::time::{MissedTickBehavior, interval, sleep};

use super::{
    Container, Grant, Placement, Problem, RawPlacement, RawUses, ServiceSpec, Spec,
    api::{ApiAccess, RawApi},
    container, duration, placement,
    plan::{Loads, Server, Step, World},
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
const SHOWN: usize = 50;
const MOST_KEPT: usize = 500;
const MOST_PARALLEL: u16 = 500;
const MOST_WAITING: usize = 1000;
const MOST_RETRIES: u8 = 20;
const MOST_AT_ONCE: u16 = 100;
const MOST_INPUT: usize = 16 * 1024;
const DEFAULT_KEEP: Duration = Duration::from_secs(24 * 60 * 60);
const LONGEST_KEEP: Duration = Duration::from_secs(90 * 24 * 60 * 60);
const AGAIN_FIRST: u64 = 10;
const AGAIN_LONGEST: u64 = 5 * 60;
const RUN_ENV: &str = "INNOS_";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const LONGEST: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const EVERY: Duration = Duration::from_secs(5);
/// How often runs are looked at while there are any.
const SOON: Duration = Duration::from_secs(2);
const AT_ONCE: usize = 16;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<ApiAccess>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<Queue>,
}

/// How runs wait for each other, for jobs that say so.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    pub parallel: u16,
    pub retries: u8,
    pub keep: Duration,
}

impl JobSpec {
    pub fn queues(&self) -> bool {
        self.queue.is_some()
    }

    /// How many runs may go at once.
    pub fn parallel(&self) -> usize {
        match (&self.queue, self.overlap) {
            (Some(queue), _) => usize::from(queue.parallel),
            (None, Overlap::Forbid) => 1,
            (None, Overlap::Allow) => usize::from(MOST_PARALLEL),
        }
    }

    fn retries(&self) -> u16 {
        self.queue.as_ref().map_or(0, |queue| u16::from(queue.retries))
    }

    fn keep(&self) -> Option<u64> {
        Some(self.queue.as_ref()?.keep.as_secs())
    }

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
    secrets: Vec<super::kept::RawSecret>,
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
    volumes: BTreeMap<String, super::RawVolume>,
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
    api: Option<RawApi>,
    identity: Option<super::identity::Identity>,
    #[serde(default)]
    traces: bool,
    #[serde(default)]
    on_demand: bool,
    parallel: Option<u16>,
    retries: Option<u8>,
    keep: Option<String>,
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
        None if raw.on_demand => Ok(None),
        None if raw.before.is_empty() => {
            problem(
                "Say when it runs, like schedule = \"0 3 * * *\" for 3am every day, which services it runs before, like before = [\"api\"], or on_demand = true if code or people start it.",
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
    let queues = raw.on_demand || raw.parallel.is_some() || raw.retries.is_some() || raw.keep.is_some();
    if queues && !before.is_empty() {
        problem("A job that runs before a service can't use on_demand, parallel, retries or keep. A failed one is tried again without them.");
    }
    if raw.parallel.is_some() && raw.overlap.is_some() {
        problem("Set either overlap or parallel. With parallel, runs past the limit wait for their turn.");
    }
    let queue = queues.then(|| Queue {
        parallel: match raw.parallel {
            Some(parallel) if (1..=MOST_PARALLEL).contains(&parallel) => parallel,
            Some(_) => {
                problem("Set parallel to a number between 1 and 500.");
                1
            }
            None if overlap == Overlap::Allow => MOST_PARALLEL,
            None => 1,
        },
        retries: match raw.retries {
            Some(retries) if retries > MOST_RETRIES => {
                problem("Set retries to 20 or less.");
                0
            }
            retries => retries.unwrap_or(0),
        },
        keep: match raw.keep.as_deref().map(duration) {
            None => DEFAULT_KEEP,
            Some(Some(keep)) if (Duration::from_secs(60)..=LONGEST_KEEP).contains(&keep) => keep,
            Some(_) => {
                problem("Set keep to how long finished runs stay, between \"1m\" and \"90d\".");
                DEFAULT_KEEP
            }
        },
    });
    let on = placement(raw.on, &mut problem);
    let mut databases = uses(name, raw.databases, &mut problem);
    let (mut secrets, kept) = super::kept::split(raw.secrets, &mut problem);
    for message in super::secret_problems(&secrets) {
        problem(&message);
    }
    if raw.volumes.values().any(|volume| !matches!(volume, super::RawVolume::Shared(_))) {
        problem("A job can only use volumes with shared, since it may run on any server.");
    }
    let shared = super::shared::check(&raw.volumes, &mut problem);
    let own = container::Raw {
        shared,
        kept,
        identity: raw.identity,
        traces: raw.traces,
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
    let api = match raw.api {
        Some(raw) => raw.check(&mut problem),
        None => raw.from.as_ref().and_then(|from| services.get(from)?.api.clone()),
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
                    scratch: BTreeMap::new(),
                    with: BTreeMap::new(),
                    ..base.clone()
                };
                container.command = own.command.or(container.command);
                container.entrypoint = own.entrypoint.or(container.entrypoint);
                container.workdir = own.workdir.or(container.workdir);
                container.user = own.user.or(container.user);
                container.env.extend(own.env);
                container.shared.extend(own.shared);
                container.kept.extend(own.kept);
                container.identity = own.identity.or(container.identity);
                container.traces |= own.traces;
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
            api,
            queue,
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
    /// How many seconds finished runs stay, for jobs that say so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<u64>,
}

impl JobState {
    fn unfinished(&self) -> impl Iterator<Item = &Run> {
        self.runs.iter().filter(|r| !r.status.finished())
    }

    pub fn asked_with(&self, key: &str) -> Option<&Run> {
        self.runs.iter().find(|r| r.asked.as_ref().is_some_and(|asked| asked.key.as_deref() == Some(key)))
    }

    fn prune(&mut self, now: u64) {
        let mut newer = self.runs.iter().filter(|r| r.status.finished()).count();
        let recent = |run: &Run| self.keep.is_some_and(|keep| run.finished_at.is_some_and(|at| at + keep >= now));
        self.runs.retain_mut(|run| {
            if !run.status.finished() {
                return true;
            }
            newer -= 1;
            if newer < RUNS_KEPT {
                return true;
            }
            run.log.clear();
            newer < MOST_KEPT && recent(run)
        });
    }
}

/// What someone asked for when they started a run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Asked {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Asking again with the same key gives the run that's already there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Which of how many it is, for runs that are started together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<(u16, u16)>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<Asked>,
    /// How many times it was tried before.
    #[serde(default, skip_serializing_if = "none")]
    pub attempt: u16,
    /// When it got a server, for runs that waited for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stop: bool,
}

fn none(attempt: &u16) -> bool {
    *attempt == 0
}

impl Run {
    /// What its container is called. Each attempt has its own, because an earlier one may still be there.
    fn container(&self) -> String {
        match self.attempt {
            0 => self.id.clone(),
            attempt => {
                let hash = crate::visits::sha256(&format!("{} {attempt}", self.id));
                hash.iter().take(16).map(|b| format!("{b:02x}")).collect()
            }
        }
    }

    fn env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::from([
            ("INNOS_RUN_ID".to_owned(), self.id.clone()),
            ("INNOS_RUN_ATTEMPT".to_owned(), (self.attempt + 1).to_string()),
        ]);
        if let Some(asked) = &self.asked {
            env.extend(asked.env.clone());
            if let Some((number, count)) = asked.number {
                env.insert("INNOS_RUN_NUMBER".into(), number.to_string());
                env.insert("INNOS_RUN_COUNT".into(), count.to_string());
            }
        }
        env
    }

    /// Leaves out the environment it was given, which may hold something private.
    pub fn shown(&self) -> Value {
        let mut run = serde_json::to_value(self).unwrap_or_default();
        if let Some(asked) = run["asked"].as_object_mut() {
            asked.remove("env");
        }
        run
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    // Waiting and Stopped are only written once every server knows the job-runs feature.
    Waiting,
    Stopped,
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
        !matches!(self, Status::Waiting | Status::Pending | Status::Running)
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
    // The rest are only written once every server knows the job-runs feature.
    Queued {
        job: String,
        runs: Vec<Run>,
        keep: Option<u64>,
    },
    Given {
        job: String,
        id: String,
        server: u64,
        at: u64,
    },
    Again {
        job: String,
        id: String,
        not_before: u64,
        error: Option<String>,
    },
    Stop {
        job: String,
        id: String,
        at: u64,
    },
}

impl std::fmt::Display for JobChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JobChange::Fired { job, .. } => write!(f, "run the job {job}"),
            JobChange::Started { job, .. } => write!(f, "note that {job} started"),
            JobChange::Finished { job, status, .. } => write!(f, "note that {job} ended: {status:?}"),
            JobChange::Keep(jobs) => write!(f, "keep the runs of {} jobs", jobs.len()),
            JobChange::Queued { job, runs, .. } => write!(f, "queue {} runs of {job}", runs.len()),
            JobChange::Given { job, server, .. } => write!(f, "run {job} on {server}"),
            JobChange::Again { job, .. } => write!(f, "try {job} again"),
            JobChange::Stop { job, .. } => write!(f, "stop a run of {job}"),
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
            let now = run.fired_at;
            state.runs.push(run);
            state.prune(now);
        }
        JobChange::Queued { job, runs, keep } => {
            let state = jobs.entry(job.clone()).or_default();
            state.keep = *keep;
            if state.unfinished().count() + runs.len() > MOST_WAITING {
                return;
            }
            for run in runs {
                let again = run.asked.as_ref().and_then(|asked| state.asked_with(asked.key.as_deref()?));
                if again.is_some() || state.runs.iter().any(|r| r.id == run.id) {
                    continue;
                }
                if let Some(due) = run.due {
                    if state.fired.is_some_and(|fired| fired >= due) {
                        continue;
                    }
                    state.fired = Some(due);
                }
                state.runs.push(run.clone());
            }
            if let Some(run) = runs.last() {
                state.prune(run.fired_at);
            }
        }
        JobChange::Given { job, id, server, at } => {
            if let Some(run) = run_mut(jobs, job, id).filter(|r| r.status == Status::Waiting) {
                run.status = Status::Pending;
                run.server = Some(*server);
                run.given_at = Some(*at);
                run.not_before = None;
            }
        }
        JobChange::Again { job, id, not_before, error } => {
            let run = run_mut(jobs, job, id);
            if let Some(run) = run.filter(|r| matches!(r.status, Status::Pending | Status::Running) && !r.stop) {
                run.status = Status::Waiting;
                run.server = None;
                run.started_at = None;
                run.given_at = None;
                run.not_before = Some(*not_before);
                run.attempt += 1;
                run.error = error.clone();
            }
        }
        JobChange::Stop { job, id, at } => {
            if let Some(run) = run_mut(jobs, job, id).filter(|r| !r.status.finished()) {
                match run.status {
                    Status::Waiting => {
                        run.status = Status::Stopped;
                        run.finished_at = Some(*at);
                    }
                    _ => run.stop = true,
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
            if let Some(state) = jobs.get_mut(job) {
                state.prune(*at);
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
                s.disk == crate::space::Level::Full,
                !fits(s),
                !preferred.contains(&s.id),
                s.disk,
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

/// Where runs could go right now.
struct Places {
    world: World,
    state: DeployState,
    used: Loads,
    busy: BTreeMap<u64, usize>,
}

impl Places {
    async fn look(server: &Hosted) -> Result<Self> {
        let world = world_seen(server, Look::Loose).await?;
        let state = server.cluster.deploy_state().await.unwrap_or_default();
        let reading = server.cluster.deploy_reading().await;
        let mut used = super::plan::loads(&reading.or_default().scaled(&state.scaled), &world);
        if let Some(spec) = reading.spec() {
            for (other, jobs) in &state.jobs {
                let Some(room) = spec.jobs.get(other).map(JobSpec::room) else {
                    continue;
                };
                for on in jobs.unfinished().filter_map(|r| r.server) {
                    let load = used.entry(on).or_default();
                    load.used = load.used.plus(room);
                }
            }
        }
        let busy = busy(&state);
        Ok(Self { world, state, used, busy })
    }

    fn pick(&self, server: &Hosted, job: &JobSpec) -> Option<u64> {
        let preferred = job.from.as_ref().and_then(|from| self.state.placed.get(from));
        let gpus = job.container.gpus;
        let made_for = server.deployer.platforms.of(&job.container);
        let servers: Vec<Server> = self
            .world
            .servers
            .iter()
            .filter(|s| s.suits(made_for.as_ref()))
            .filter(|s| gpus == 0 || super::plan::free(s, &self.used).is_some_and(|free| free.gpus >= gpus))
            .cloned()
            .collect();
        pick(&servers, &job.on, &self.busy, &preferred.cloned().unwrap_or_default(), |server| {
            super::plan::free(server, &self.used).is_none_or(|free| free.holds(job.room()) > 0)
        })
    }

    fn take(&mut self, on: u64, job: &JobSpec) {
        let load = self.used.entry(on).or_default();
        load.used = load.used.plus(job.room());
        *self.busy.entry(on).or_default() += 1;
    }

    /// Why no server will ever do, as long as the cluster stays the same.
    fn wrong(&self, server: &Hosted, job: &JobSpec) -> Option<String> {
        let made_for = server.deployer.platforms.of(&job.container)?;
        let none = !self.world.servers.iter().any(|s| s.suits(Some(&made_for)));
        none.then(|| super::plan::wrong_processor(&made_for))
    }
}

/// Puts runs in line. The leader gives each one a server when it's its turn.
pub async fn queue(
    server: &Hosted,
    name: &str,
    job: &JobSpec,
    due: Option<u64>,
    asked: Vec<Asked>,
) -> Result<Vec<Run>> {
    let behind = server.cluster.lacking(&[super::reading::JOB_RUNS].into()).await;
    if !behind.is_empty() {
        return Err(crate::failed::servers_behind(&behind));
    }
    let now = innos::now();
    let ids: Vec<String> = asked.iter().map(|_| uuid::Uuid::new_v4().simple().to_string()).collect();
    let runs = ids.iter().zip(&asked).map(|(id, asked)| Run {
        id: id.clone(),
        due,
        server: None,
        fired_at: now,
        started_at: None,
        finished_at: None,
        status: Status::Waiting,
        exit: None,
        error: None,
        log: String::new(),
        key: None,
        asked: (*asked != Asked::default()).then(|| asked.clone()),
        attempt: 0,
        given_at: None,
        not_before: None,
        stop: false,
    });
    let change = JobChange::Queued {
        job: name.to_owned(),
        runs: runs.collect(),
        keep: job.keep(),
    };
    server.cluster.deploy_change(DeployChange::Job(change)).await?;
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let kept = state.jobs.get(name);
    let found: Option<Vec<Run>> = ids
        .iter()
        .zip(&asked)
        .map(|(id, asked)| match run_of(&state, name, id) {
            Some(run) => Some(run),
            None => kept?.asked_with(asked.key.as_deref()?).cloned(),
        })
        .collect();
    found.ok_or(match due {
        Some(_) => AppError::Api(StatusCode::CONFLICT, "already_fired"),
        None => AppError::Api(StatusCode::TOO_MANY_REQUESTS, "queue_full"),
    })
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub count: Option<u16>,
}

impl Start {
    /// One for each run, or what's wrong with it.
    pub fn check(self, job: &JobSpec) -> Result<Vec<Asked>, String> {
        if !job.before.is_empty() {
            return Err("It runs before a service is deployed, so it can't be started with this.".into());
        }
        let count = self.count.unwrap_or(1);
        if !(1..=MOST_AT_ONCE).contains(&count) {
            return Err("Set count to a number between 1 and 100.".into());
        }
        if self.key.as_ref().is_some_and(|key| key.is_empty() || key.len() > 200) {
            return Err("Set key to 200 letters or less.".into());
        }
        let size = self.args.iter().map(String::len).sum::<usize>()
            + self.env.iter().map(|(name, value)| name.len() + value.len()).sum::<usize>();
        if size > MOST_INPUT {
            return Err("args and env can be 16 KB together. Pass the name of a file or a row for more.".into());
        }
        if self.args.iter().chain(self.env.values()).any(|text| text.contains('\0')) {
            return Err("args and env can't have null bytes in them.".into());
        }
        for name in self.env.keys() {
            if !container::valid_env(name) || name.starts_with(RUN_ENV) {
                return Err(format!("{name:?} can't be the name of an environment variable here."));
            }
            if job.secrets.iter().any(|secret| super::env_name(secret) == name) {
                return Err(format!("{name} is one of the job's secrets, so it can't be set for a run."));
            }
        }
        Ok((1..=count)
            .map(|number| Asked {
                args: self.args.clone(),
                env: self.env.clone(),
                key: self.key.as_ref().map(|key| match self.count {
                    None => key.clone(),
                    Some(_) => format!("{key} {number}"),
                }),
                number: self.count.map(|_| (number, count)),
            })
            .collect())
    }
}

/// The job's container with what a run was asked to do.
fn container_for(job: &JobSpec, run: &Run) -> Container {
    let mut container = job.container.clone();
    let Some(asked) = &run.asked else {
        return container;
    };
    container.env.retain(|name, _| !asked.env.contains_key(name));
    if !asked.args.is_empty() {
        container.command = Some(match container.command.take() {
            None => container::Command::Args(asked.args.clone()),
            Some(container::Command::Args(mut all)) => {
                all.extend(asked.args.iter().cloned());
                container::Command::Args(all)
            }
            Some(container::Command::Line(line)) => {
                let quoted: Vec<String> = asked.args.iter().map(|arg| format!("'{}'", arg.replace('\'', r#"'"'"'"#))).collect();
                container::Command::Line(format!("{line} {}", quoted.join(" ")))
            }
        });
    }
    container
}

pub async fn stop(server: &Hosted, name: &str, id: &str) -> Result<()> {
    let behind = server.cluster.lacking(&[super::reading::JOB_RUNS].into()).await;
    if !behind.is_empty() {
        return Err(crate::failed::servers_behind(&behind));
    }
    let change = JobChange::Stop { job: name.to_owned(), id: id.to_owned(), at: innos::now() };
    server.cluster.deploy_change(DeployChange::Job(change)).await
}

pub async fn fire(
    server: &Hosted,
    name: &str,
    job: &JobSpec,
    due: Option<u64>,
    key: Option<String>,
) -> Result<Run> {
    if job.queues() {
        let runs = queue(server, name, job, due, vec![Asked::default()]).await?;
        return runs.into_iter().next().ok_or_else(|| AppError::internal("no run was queued"));
    }
    let places = Places::look(server).await?;
    let gpus = job.container.gpus;
    let wrong = places.wrong(server, job);
    let on = places.pick(server, job);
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
            .then(|| match (wrong, gpus) {
                (Some(wrong), _) => wrong,
                (None, 0) => "No server it's allowed to run on was online.".to_owned(),
                (None, _) => "No server it's allowed to run on had enough free GPUs.".to_owned(),
            }),
        log: String::new(),
        key,
        asked: None,
        attempt: 0,
        given_at: None,
        not_before: None,
        stop: false,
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
    run_of(&state, name, &run.id).ok_or(AppError::Api(StatusCode::CONFLICT, "already_fired"))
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
    let mut seen = BTreeSet::new();
    loop {
        let soon = match seen.is_empty() {
            true => EVERY,
            false => SOON,
        };
        tokio::select! {
            _ = tick.tick() => {}
            () = sleep(soon) => {}
            () = server.cluster.new_run(&seen) => {}
        }
        let before = server.cluster.deploy_state().await.unwrap_or_default();
        seen = before.jobs.values().flat_map(JobState::unfinished).map(|run| run.id.clone()).collect();
        if !server.cluster.leading().await {
            alerted.clear();
            continue;
        }
        if let Err(error) = round(&server, &mut alerted).await {
            tracing::warn!(%error, "running scheduled jobs");
        }
    }
}

/// Gives waiting runs a server, as far as their job lets them go at once.
async fn give(server: &Hosted, spec: &Spec) -> Result<()> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let now = innos::now();
    let mut places = None;
    for (name, kept) in &state.jobs {
        let going = kept.unfinished().filter(|r| r.status != Status::Waiting).count();
        let ready = |r: &&Run| r.status == Status::Waiting && r.not_before.is_none_or(|at| at <= now);
        let mut waiting = kept.runs.iter().filter(ready).peekable();
        if waiting.peek().is_none() {
            continue;
        }
        let Some(job) = spec.jobs.get(name) else {
            for run in waiting {
                let error = Some("It was taken out of the deploy file before it started.".to_owned());
                finish(server, name, run, Status::Failed, None, error, String::new()).await?;
            }
            continue;
        };
        for run in waiting.take(job.parallel().saturating_sub(going)) {
            if places.is_none() {
                places = Some(Places::look(server).await?);
            }
            let Some(places) = &mut places else {
                break;
            };
            if let Some(wrong) = places.wrong(server, job) {
                finish(server, name, run, Status::Failed, None, Some(wrong), String::new()).await?;
                continue;
            }
            let Some(on) = places.pick(server, job) else {
                break;
            };
            places.take(on, job);
            let given = JobChange::Given { job: name.clone(), id: run.id.clone(), server: on, at: now };
            server.cluster.deploy_change(DeployChange::Job(given)).await?;
        }
    }
    Ok(())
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
    follow_all(server, &spec).await;
    if let Err(error) = give(server, &spec).await {
        tracing::warn!(%error, "giving job runs a server");
    }
    let state = server.cluster.deploy_state().await.unwrap_or_default();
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

async fn follow_all(server: &Node, spec: &Spec) {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let going: Vec<(&String, &Run)> = state
        .jobs
        .iter()
        .flat_map(|(name, kept)| kept.unfinished().map(move |run| (name, run)))
        .filter(|(_, run)| run.status != Status::Waiting)
        .collect();
    let starting = going.iter().any(|(_, run)| run.status == Status::Pending);
    let found = match starting {
        true => secrets(server, spec).await,
        false => Secrets::default(),
    };
    for some in going.chunks(AT_ONCE) {
        if !server.cluster.leading().await {
            return;
        }
        let followed = some.iter().map(|(name, run)| {
            let (state, found) = (&state, &found);
            async move {
                if let Err(error) = follow(server, spec, state, name, run, found).await {
                    tracing::warn!(%error, job = name, run = run.id, "following a job run");
                }
            }
        });
        futures_util::future::join_all(followed).await;
    }
}

fn again_after(attempt: u16) -> u64 {
    (AGAIN_FIRST << attempt.min(10)).min(AGAIN_LONGEST)
}

/// Finishes a run, or puts it back in line when it may still be tried again.
#[allow(clippy::too_many_arguments)]
async fn end(
    server: &Hosted,
    name: &str,
    job: Option<&JobSpec>,
    run: &Run,
    status: Status,
    exit: Option<i64>,
    error: Option<String>,
    log: String,
) -> Result<()> {
    if run.stop {
        return finish(server, name, run, Status::Stopped, exit, None, log).await;
    }
    let left = job.is_some_and(|job| run.attempt < job.retries());
    if status == Status::Succeeded || !left {
        return finish(server, name, run, status, exit, error, log).await;
    }
    let ended = Run { status, exit, error, ..run.clone() };
    let again = JobChange::Again {
        job: name.to_owned(),
        id: run.id.clone(),
        not_before: innos::now() + again_after(run.attempt),
        error: Some(describe(&ended, job.map(|j| j.timeout))),
    };
    server.cluster.deploy_change(DeployChange::Job(again)).await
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
    found: &Secrets,
) -> Result<()> {
    let now = innos::now();
    let job = spec.jobs.get(name);
    let Some(on) = run.server else {
        let error = Some("It wasn't given a server.".to_owned());
        return finish(server, name, run, Status::Lost, None, error, String::new()).await;
    };
    let path = format!("/api/deploy/runs/{}", run.container());
    let given = run.given_at.unwrap_or(run.fired_at);
    let again = job.is_some_and(|job| run.attempt < job.retries());
    let gone = again && server.deployer.offline_for(on) >= super::STATELESS_HEAL;
    if run.status == Status::Pending {
        let Some(job) = job else {
            let error = Some("It was taken out of the deploy file before it started.".to_owned());
            return finish(server, name, run, Status::Failed, None, error, String::new()).await;
        };
        if run.stop {
            return finish(server, name, run, Status::Stopped, None, None, String::new()).await;
        }
        let known = found.for_service(name);
        let mut env = found.env_with_reads(name);
        env.extend(run.env());
        let missing: Vec<&str> = job
            .secrets
            .iter()
            .filter(|key| !known.contains_key(super::env_name(key)))
            .map(String::as_str)
            .collect();
        let waited = now.saturating_sub(given) >= START_WAIT;
        let unready = if !missing.is_empty() {
            Some(format!("It needs {} first.", missing.join(", ")))
        } else if !job.databases.is_empty() && !found.env.contains_key(name) {
            Some("Its database logins weren't ready.".to_owned())
        } else if job.api.is_some() && !found.api.contains_key(name) {
            Some("Its token for the API wasn't ready.".to_owned())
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
            "id": run.container(),
            "job": name,
            "container": container_for(job, run),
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
            Err(error) if waited || gone => {
                let error = Some(format!("Server {on} couldn't start it: {error}"));
                end(server, name, Some(job), run, Status::Lost, None, error, String::new()).await
            }
            Err(error) => {
                tracing::debug!(%error, job = name, server = on, "starting a job run");
                Ok(())
            }
        };
    }
    let timeout = job.map(|j| j.timeout.as_secs());
    let started = run.started_at.unwrap_or(given);
    let seen = match ask(server, on, &path).await {
        Ok(seen) => seen,
        Err(error) => {
            if gone || now >= started + timeout.unwrap_or(0) + LOST_AFTER {
                let error = Some(format!("Server {on} stopped answering while it ran."));
                return end(server, name, job, run, Status::Lost, None, error, String::new()).await;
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
            end(server, name, job, run, status, exit, error, log).await?;
            if let Err(error) = send(server, on, "DELETE", path, json!({})).await {
                tracing::debug!(%error, job = name, server = on, "cleaning up a job run");
            }
            Ok(())
        }
        Some("missing") => {
            let error = Some(format!("Its container on server {on} is gone."));
            end(server, name, job, run, Status::Lost, None, error, String::new()).await
        }
        _ => {
            if run.stop || timeout.is_none_or(|t| now >= started + t) {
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
            .find(|r| r.status.finished() && !matches!(r.status, Status::Skipped | Status::Stopped))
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
            let kept = state.jobs.get(name);
            let runs: Vec<Value> = kept
                .into_iter()
                .flat_map(|kept| kept.runs.iter().rev())
                .take(SHOWN)
                .map(Run::shown)
                .collect();
            let waiting = kept.map_or(0, |kept| kept.runs.iter().filter(|r| r.status == Status::Waiting).count());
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
                "parallel": job.and_then(|j| j.queue.as_ref()).map(|queue| queue.parallel),
                "retries": job.and_then(|j| j.queue.as_ref()).map(|queue| queue.retries),
                "waiting": waiting,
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
            asked: None,
            attempt: 0,
            given_at: None,
            not_before: None,
            stop: false,
        }
    }

    const QUEUE: &str = r#"
        [services.api]
        image = "acme/api"
        background = true
        port = 80
        secrets = ["API_KEY"]

        [jobs.send]
        from = "api"
        command = ["api", "send"]
        on_demand = true
        parallel = 3
        retries = 2
        keep = "2h"
        env = { MODE = "slow" }
    "#;

    fn waiting(id: &str, key: Option<&str>, at: u64) -> Run {
        let asked = Asked { key: key.map(str::to_owned), ..Asked::default() };
        Run { status: Status::Waiting, server: None, fired_at: at, asked: Some(asked), ..run(id, None) }
    }

    fn queued(runs: Vec<Run>) -> JobChange {
        JobChange::Queued { job: "send".into(), runs, keep: Some(3600) }
    }

    #[test]
    fn a_job_can_wait_to_be_asked() {
        let spec = parse_toml(QUEUE).unwrap();
        assert!(super::super::reading::needs(&spec).contains("job-runs"));
        let job = &spec.jobs["send"];
        assert_eq!((job.parallel(), job.retries(), job.keep()), (3, 2, Some(7200)));
        assert!(job.schedule.is_none());
        for (extra, says) in [
            ("overlap = 'allow'", "either overlap or parallel"),
            ("before = ['api']", "runs before a service"),
        ] {
            let problems = parse_toml(&format!("{QUEUE}\n{extra}\n")).unwrap_err();
            assert!(problems.iter().any(|p| p.message.contains(says)), "{extra}: {problems:?}");
        }
        for wrong in ["parallel = 0", "retries = 21", "keep = '1s'"] {
            let file = format!("[jobs.a]\nimage = 'a'\non_demand = true\n{wrong}\n");
            assert!(parse_toml(&file).is_err(), "{wrong}");
        }
    }

    #[test]
    fn what_a_run_is_asked_to_do_is_checked() {
        let spec = parse_toml(QUEUE).unwrap();
        let job = &spec.jobs["send"];
        let start = |body: Value| serde_json::from_value::<Start>(body).unwrap().check(job);
        let many = start(json!({ "args": ["it's"], "key": "a", "count": 2 })).unwrap();
        assert_eq!(many[1].key.as_deref(), Some("a 2"));
        assert_eq!(many[1].number, Some((2, 2)));
        for wrong in [
            json!({ "count": 0 }),
            json!({ "count": 101 }),
            json!({ "env": { "API_KEY": "x" } }),
            json!({ "env": { "INNOS_TOKEN": "x" } }),
            json!({ "env": { "a b": "x" } }),
            json!({ "args": ["x".repeat(MOST_INPUT + 1)] }),
        ] {
            assert!(start(wrong.clone()).is_err(), "{wrong}");
        }
        let env = BTreeMap::from([("MODE".to_owned(), "fast".to_owned())]);
        let asked = Asked { args: vec!["it's".into()], env, ..Asked::default() };
        let mine = Run { asked: Some(asked), ..run("a", None) };
        let container = container_for(job, &mine);
        assert!(!container.env.contains_key("MODE"));
        assert_eq!(mine.env()["MODE"], "fast");
        assert_eq!(
            container.command,
            Some(container::Command::Args(vec!["api".into(), "send".into(), "it's".into()]))
        );
        let mut line = job.clone();
        line.container.command = Some(container::Command::Line("api send".into()));
        assert_eq!(
            container_for(&line, &mine).command,
            Some(container::Command::Line(r#"api send 'it'"'"'s'"#.into()))
        );
        assert!(mine.shown()["asked"].get("env").is_none());
    }

    #[test]
    fn runs_wait_in_line_and_are_tried_again() {
        let mut jobs = BTreeMap::new();
        apply(&mut jobs, &queued(vec![waiting("a", Some("one"), 10), waiting("b", None, 10)]));
        apply(&mut jobs, &queued(vec![waiting("c", Some("one"), 11)]));
        assert_eq!(jobs["send"].runs.len(), 2);
        assert_eq!(jobs["send"].asked_with("one").unwrap().id, "a");

        let name = || "send".to_owned();
        apply(&mut jobs, &JobChange::Given { job: name(), id: "a".into(), server: 2, at: 12 });
        apply(&mut jobs, &JobChange::Started { job: name(), id: "a".into(), at: 13 });
        let first = jobs["send"].runs[0].clone();
        assert_eq!((first.status, first.server, first.container()), (Status::Running, Some(2), "a".into()));
        apply(&mut jobs, &JobChange::Again { job: name(), id: "a".into(), not_before: 30, error: None });
        let second = jobs["send"].runs[0].clone();
        assert_eq!((second.status, second.server, second.attempt), (Status::Waiting, None, 1));
        let id = uuid::Uuid::new_v4().simple().to_string();
        assert!(crate::services::valid_run(&Run { id, ..second }.container()));

        apply(&mut jobs, &JobChange::Stop { job: name(), id: "a".into(), at: 40 });
        assert_eq!(jobs["send"].runs[0].status, Status::Stopped);
        apply(&mut jobs, &JobChange::Given { job: name(), id: "b".into(), server: 1, at: 41 });
        apply(&mut jobs, &JobChange::Stop { job: name(), id: "b".into(), at: 42 });
        assert!(jobs["send"].runs[1].stop && !jobs["send"].runs[1].status.finished());
        assert_eq!((again_after(0), again_after(1), again_after(9)), (10, 20, 300));
    }

    #[test]
    fn finished_runs_stay_as_long_as_the_job_says() {
        let mut jobs = BTreeMap::new();
        for at in 0..60_u64 {
            let id = at.to_string();
            let over = Run { status: Status::Succeeded, finished_at: Some(at * 100), log: "x".into(), ..waiting(&id, None, at) };
            apply(&mut jobs, &queued(vec![over]));
        }
        assert_eq!(jobs["send"].runs.len(), 60);
        assert_eq!(jobs["send"].runs.iter().filter(|r| !r.log.is_empty()).count(), RUNS_KEPT);
        apply(&mut jobs, &queued(vec![waiting("last", None, 5900 + 3600 - 2900)]));
        assert_eq!(jobs["send"].runs.len(), 31);
        apply(&mut jobs, &queued(vec![waiting("much-later", None, 1_000_000)]));
        assert_eq!(jobs["send"].runs.len(), RUNS_KEPT + 2);
        apply(&mut jobs, &queued((0..MOST_WAITING).map(|n| waiting(&format!("n{n}"), None, 1_000_000)).collect()));
        assert_eq!(jobs["send"].runs.len(), RUNS_KEPT + 2);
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
        assert_eq!(runs.iter().filter(|r| r.status.finished()).count(), RUNS_KEPT);
        assert_eq!(runs.len(), RUNS_KEPT + 2);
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
            machines: BTreeMap::new(),
            about: Default::default(),
            disk: Default::default(),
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
