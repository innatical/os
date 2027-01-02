//! The part of the API other people build on. It's described in v1.json, and it only changes by adding to it.

use std::{
    collections::{BTreeMap, VecDeque},
    convert::Infallible,
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{self, KeepAlive, Sse},
    },
    routing::{get, post, put},
};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout};

use super::{
    AppState, May, needs,
    scope::{On, Sees, Somewhere},
    server::{HistoryQuery, ProjectDeveloper, ProjectSource, dev_apply_project, service_history},
};
use crate::{
    cluster::{Commit, DeployState, Health, Release, ReleaseStatus},
    deploy::{
        Kind, Source, Spec,
        jobs::{self, Status},
        plan,
        run::{Current, current_view, send},
    },
    events::{self, Event},
};
use innos::{
    error::{AppError, Result},
    roles::{Caller, Permission, Reach},
};

const DESCRIPTION: &str = include_str!("v1.json");
const RUNS: usize = 100;
/// Streams end after a while, so whoever reads them has to show again that they may.
const STREAM: Duration = Duration::from_secs(10 * 60);
const LOOK: Duration = Duration::from_secs(2);
const LONGEST_WAIT: u64 = 30;

pub(super) fn routes(api: Router<AppState>) -> Router<AppState> {
    api.route("/v1", get(me))
        .route("/v1/openapi.json", get(description))
        .route("/v1/services", get(services))
        .route("/v1/services/{service}", get(service))
        .route("/v1/services/{service}/restart", post(restart))
        .route("/v1/services/{service}/logs", get(logs))
        .route("/v1/servers", get(servers))
        .route("/v1/jobs", get(list_jobs))
        .route("/v1/jobs/{job}/runs", get(runs).post(start_run))
        .route("/v1/jobs/{job}/runs/{id}", get(run).delete(stop_run))
        .route("/v1/deploys", get(deploys))
        .route("/v1/projects/{project}", put(deploy_project))
        .route("/v1/events", get(events))
}

#[derive(Serialize)]
struct Me {
    name: String,
    everywhere: Vec<Permission>,
    projects: BTreeMap<String, Vec<Permission>>,
}

#[derive(Serialize)]
struct Service {
    name: String,
    project: Option<String>,
    kind: &'static str,
    image: Option<String>,
    copies: usize,
    domains: Vec<String>,
    servers: Vec<ServiceOn>,
}

#[derive(Serialize)]
struct ServiceOn {
    server: String,
    up: bool,
    status: Option<String>,
    running: usize,
}

#[derive(Serialize)]
struct ServerInfo {
    id: String,
    name: String,
    up: bool,
    leader: bool,
    zone: Option<String>,
    arch: Option<String>,
    labels: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct Line {
    at: String,
    server: String,
    container: String,
    text: String,
}

#[derive(Serialize)]
struct Job {
    name: String,
    project: Option<String>,
    schedule: Option<String>,
    timezone: Option<String>,
    next: Option<u64>,
    parallel: usize,
    waiting: usize,
    running: usize,
}

#[derive(Serialize)]
struct Run {
    id: String,
    job: String,
    status: Status,
    attempt: u16,
    key: Option<String>,
    args: Vec<String>,
    number: Option<u16>,
    count: Option<u16>,
    server: Option<String>,
    queued_at: u64,
    started_at: Option<u64>,
    finished_at: Option<u64>,
    exit: Option<i64>,
    error: Option<String>,
    log: String,
}

#[derive(Serialize)]
struct Deploy {
    id: u64,
    at: u64,
    by: String,
    title: String,
    author: Option<String>,
    commit: Option<Commit>,
    project: Option<String>,
    changes: Vec<String>,
    status: ReleaseStatus,
    finished_at: Option<u64>,
    error: Option<String>,
    rollback_of: Option<u64>,
}

#[derive(Serialize)]
struct Events {
    events: Vec<Event>,
    next: u64,
    missed: bool,
}

fn no_cluster() -> AppError {
    AppError::Api(StatusCode::NOT_FOUND, "no_cluster")
}

async fn description() -> Response {
    ([(header::CONTENT_TYPE, "application/json")], DESCRIPTION).into_response()
}

async fn me(who: Caller) -> Json<Me> {
    let list = |given: &std::collections::BTreeSet<Permission>| given.iter().copied().collect();
    Json(Me {
        name: who.user.username.clone(),
        everywhere: list(&who.reach.everywhere),
        projects: who.reach.projects.iter().map(|(name, given)| (name.clone(), list(given))).collect(),
    })
}

fn described(now: &Current, name: &str) -> Option<Service> {
    let service = now.spec.services.get(name)?;
    let servers = plan::holders(&now.world, name).into_iter().map(|server| {
        let on = now.world.services.get(&server.id);
        let installed = on.and_then(|services| services.iter().find(|a| a.name == name));
        ServiceOn {
            server: server.name.clone(),
            up: server.up,
            status: installed.map(|a| a.status.clone()),
            running: installed.map_or(0, |a| match service.stacks() {
                true => a.running,
                false => usize::from(a.status == "running"),
            }),
        }
    });
    Some(Service {
        name: name.to_owned(),
        project: now.spec.project_of(name).map(str::to_owned),
        kind: match (&service.database, service.kind) {
            (Some(_), _) => "database",
            (None, Kind::Background) => "background",
            (None, Kind::Shown) => "service",
        },
        image: match &service.source {
            Source::Container(container) => container.image.clone(),
            _ => None,
        },
        copies: plan::running(name, service, &now.world),
        domains: service.domains.clone(),
        servers: servers.collect(),
    })
}

async fn services(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::See>,
) -> Result<Json<Vec<Service>>> {
    let Some(now) = current_view(&state).await? else {
        return Ok(Json(Vec::new()));
    };
    let sees = Sees::of(&state, &who).await;
    let names = now.spec.services.keys().filter(|name| sees.service(name));
    Ok(Json(names.filter_map(|name| described(&now, name)).collect()))
}

async fn service(
    State(state): State<AppState>,
    _: On<needs::See>,
    Path(name): Path<String>,
) -> Result<Json<Service>> {
    let now = current_view(&state).await?;
    now.and_then(|now| described(&now, &name))
        .map(Json)
        .ok_or(AppError::Api(StatusCode::NOT_FOUND, "service_not_found"))
}

async fn restart(
    State(state): State<AppState>,
    _: On<needs::Operate>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let now = current_view(&state).await?;
    let missing = AppError::Api(StatusCode::NOT_FOUND, "service_not_found");
    let now = now.filter(|now| now.spec.services.contains_key(&name)).ok_or(missing)?;
    for server in plan::holders(&now.world, &name).into_iter().filter(|server| server.up) {
        send(&state, server.id, "POST", format!("/api/services/{name}/restart"), json!({})).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn logs(
    state: State<AppState>,
    who: On<needs::Logs>,
    name: Path<String>,
    query: Query<HistoryQuery>,
) -> Result<Json<Vec<Line>>> {
    let Json(lines) = service_history(state, who, name, query).await?;
    let text = |line: &Value, key: &str| match &line[key] {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let lines = lines.iter().map(|line| Line {
        at: text(line, "at"),
        server: text(line, "server_name"),
        container: text(line, "container"),
        text: text(line, "text"),
    });
    Ok(Json(lines.collect()))
}

async fn servers(State(state): State<AppState>, _: May<needs::See>) -> Result<Json<Vec<ServerInfo>>> {
    let view = state.cluster.view().await?.ok_or_else(no_cluster)?;
    let servers = view.servers.into_iter().map(|server| ServerInfo {
        id: server.id,
        name: server.name,
        up: server.health != Health::Down,
        leader: server.leader,
        zone: server.about.zone,
        arch: server.about.arch,
        labels: server.about.labels,
    });
    Ok(Json(servers.collect()))
}

async fn deployed(state: &AppState) -> Result<(Spec, DeployState)> {
    let deploy = state.cluster.deploy_state().await.ok_or_else(no_cluster)?;
    Ok((state.cluster.read_deploy(&deploy).or_default(), deploy))
}

async fn list_jobs(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::See>,
) -> Result<Json<Vec<Job>>> {
    let (spec, deploy) = deployed(&state).await?;
    let now = innos::now();
    let mine = spec.jobs.iter().filter(|(name, _)| who.reach.may_in(Permission::See, spec.project_of(name)));
    let jobs = mine.map(|(name, job)| {
        let kept = deploy.jobs.get(name);
        let count = |wanted: &[Status]| {
            kept.map_or(0, |kept| kept.runs.iter().filter(|r| wanted.contains(&r.status)).count())
        };
        Job {
            name: name.clone(),
            project: spec.project_of(name).map(str::to_owned),
            schedule: job.schedule.as_ref().map(|s| s.cron.clone()),
            timezone: job.schedule.as_ref().and_then(|s| s.timezone.clone()),
            next: job.schedule.as_ref().and_then(|s| s.next(now)),
            parallel: job.parallel(),
            waiting: count(&[Status::Waiting]),
            running: count(&[Status::Pending, Status::Running]),
        }
    });
    Ok(Json(jobs.collect()))
}

async fn names(state: &AppState) -> BTreeMap<u64, String> {
    let view = state.cluster.view().await.ok().flatten();
    let servers = view.into_iter().flat_map(|view| view.servers);
    servers.filter_map(|server| Some((server.id.parse().ok()?, server.name))).collect()
}

fn told(job: &str, run: &jobs::Run, names: &BTreeMap<u64, String>) -> Run {
    let asked = run.asked.clone().unwrap_or_default();
    Run {
        id: run.id.clone(),
        job: job.to_owned(),
        status: run.status,
        attempt: run.attempt + 1,
        key: asked.key,
        args: asked.args,
        number: asked.number.map(|(number, _)| number),
        count: asked.number.map(|(_, count)| count),
        server: run.server.map(|id| names.get(&id).cloned().unwrap_or_else(|| id.to_string())),
        queued_at: run.fired_at,
        started_at: run.started_at,
        finished_at: run.finished_at,
        exit: run.exit,
        error: run.error.clone(),
        log: run.log.clone(),
    }
}

async fn runs(
    State(state): State<AppState>,
    _: On<needs::See>,
    Path(job): Path<String>,
) -> Result<Json<Vec<Run>>> {
    let (spec, deploy) = deployed(&state).await?;
    if !spec.jobs.contains_key(&job) && !deploy.jobs.contains_key(&job) {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "job_not_found"));
    }
    let names = names(&state).await;
    let runs = deploy.jobs.get(&job).into_iter().flat_map(|kept| kept.runs.iter().rev());
    Ok(Json(runs.take(RUNS).map(|run| told(&job, run, &names)).collect()))
}

async fn start_run(
    State(state): State<AppState>,
    _: On<needs::Operate>,
    Path(name): Path<String>,
    body: Option<Json<jobs::Start>>,
) -> Result<Response> {
    let (_, deploy) = deployed(&state).await?;
    let reading = state.cluster.read_deploy(&deploy);
    if !reading.is_current() {
        return Err(crate::failed::unreadable());
    }
    let spec = reading.or_default();
    let job = spec.jobs.get(&name).ok_or(AppError::Api(StatusCode::NOT_FOUND, "job_not_found"))?;
    let asked = body.map(|Json(body)| body).unwrap_or_default().check(job).map_err(|detail| AppError::Failed {
        status: StatusCode::BAD_REQUEST,
        code: "invalid_run",
        detail,
        shown: true,
    })?;
    let kept = deploy.jobs.get(&name);
    let again = asked
        .iter()
        .all(|asked| asked.key.as_deref().is_some_and(|key| kept.is_some_and(|kept| kept.asked_with(key).is_some())));
    let runs = jobs::queue(&state, &name, job, None, asked).await?;
    let names = names(&state).await;
    let runs: Vec<Run> = runs.iter().map(|run| told(&name, run, &names)).collect();
    let status = if again { StatusCode::OK } else { StatusCode::CREATED };
    Ok((status, Json(json!({ "runs": runs }))).into_response())
}

async fn find_run(state: &AppState, job: &str, id: &str) -> Result<Run> {
    let (_, deploy) = deployed(state).await?;
    let run = deploy.jobs.get(job).and_then(|kept| kept.runs.iter().find(|run| run.id == id));
    let run = run.ok_or(AppError::Api(StatusCode::NOT_FOUND, "run_not_found"))?;
    Ok(told(job, run, &names(state).await))
}

async fn run(
    State(state): State<AppState>,
    _: On<needs::See>,
    Path((job, id)): Path<(String, String)>,
) -> Result<Json<Run>> {
    find_run(&state, &job, &id).await.map(Json)
}

async fn stop_run(
    State(state): State<AppState>,
    _: On<needs::Operate>,
    Path((job, id)): Path<(String, String)>,
) -> Result<Json<Run>> {
    find_run(&state, &job, &id).await?;
    jobs::stop(&state, &job, &id).await?;
    find_run(&state, &job, &id).await.map(Json)
}

fn release(release: &Release) -> Deploy {
    Deploy {
        id: release.id,
        at: release.at,
        by: release.by.clone(),
        title: release.title.clone(),
        author: release.author.clone(),
        commit: release.commit.clone(),
        project: release.project.clone(),
        changes: release.changes.clone(),
        status: release.status,
        finished_at: release.finished_at,
        error: release.error.clone(),
        rollback_of: release.rollback_of,
    }
}

async fn deploys(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::See>,
) -> Result<Json<Vec<Deploy>>> {
    let (_, deploy) = deployed(&state).await?;
    let history = deploy.history.iter().rev();
    let mine = history.filter(|r| who.reach.may_in(Permission::See, r.project.as_deref()));
    Ok(Json(mine.map(release).collect()))
}

async fn deploy_project(
    State(state): State<AppState>,
    who: ProjectDeveloper,
    Path(name): Path<String>,
    body: Json<ProjectSource>,
) -> Result<Response> {
    let answer = dev_apply_project(State(state.clone()), who, Path(name.clone()), body).await?;
    if !answer.status().is_success() {
        return Ok(answer);
    }
    let (_, deploy) = deployed(&state).await?;
    let mine = deploy.history.iter().rev().find(|r| r.project.as_ref() == Some(&name));
    let mine = mine.ok_or_else(|| AppError::internal("the deploy isn't in the history"))?;
    Ok(Json(release(mine)).into_response())
}

#[derive(Deserialize)]
struct EventsQuery {
    after: Option<u64>,
    limit: Option<usize>,
    wait: Option<u64>,
}

async fn events(
    State(state): State<AppState>,
    Somewhere(who, _): Somewhere<needs::See>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> Result<Response> {
    let sent = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    if !state.cluster.in_cluster() {
        return Err(no_cluster());
    }
    if sent("accept").is_some_and(|accept| accept.contains("text/event-stream")) {
        let after = sent("last-event-id").and_then(|id| id.parse().ok()).or(query.after);
        let keep = KeepAlive::new().interval(Duration::from_secs(15));
        return Ok(Sse::new(stream(state, who.reach, after)).keep_alive(keep).into_response());
    }
    let limit = query.limit.unwrap_or(events::PAGE).clamp(1, events::PAGE);
    let until = Instant::now() + Duration::from_secs(query.wait.unwrap_or(0).min(LONGEST_WAIT));
    let mut after = query.after;
    let mut missed = false;
    loop {
        let page = state.cluster.events(after, limit).await?;
        missed |= page.missed;
        after = Some(page.next);
        let full = page.events.len() == limit;
        let mine = visible(page.events, &who.reach);
        if !mine.is_empty() || (!full && Instant::now() >= until) {
            return Ok(Json(Events { events: mine, next: page.next, missed }).into_response());
        }
        if !full {
            let _ = timeout(LOOK.min(until - Instant::now()), state.cluster.something_happened()).await;
        }
    }
}

fn visible(events: Vec<Event>, reach: &Reach) -> Vec<Event> {
    events.into_iter().filter(|event| reach.may_in(Permission::See, event.project.as_deref())).collect()
}

struct Reader {
    state: AppState,
    reach: Reach,
    after: Option<u64>,
    ready: VecDeque<sse::Event>,
    until: Instant,
}

impl Reader {
    async fn next(&mut self) -> Option<sse::Event> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Some(event);
            }
            if Instant::now() >= self.until {
                return None;
            }
            let page = self.state.cluster.events(self.after, events::PAGE).await.ok()?;
            self.after = Some(page.next);
            if page.missed {
                let data = json!({ "type": "missed", "next": page.next });
                self.ready.push_back(sse::Event::default().data(data.to_string()));
            }
            let quiet = page.events.is_empty();
            for event in visible(page.events, &self.reach) {
                let text = serde_json::to_string(&event).ok()?;
                self.ready.push_back(sse::Event::default().id(event.id.to_string()).data(text));
            }
            if quiet && self.ready.is_empty() {
                let _ = timeout(LOOK, self.state.cluster.something_happened()).await;
            }
        }
    }
}

fn stream(
    state: AppState,
    reach: Reach,
    after: Option<u64>,
) -> impl Stream<Item = Result<sse::Event, Infallible>> + Send + 'static {
    let until = Instant::now() + STREAM;
    let reader = Reader { state, reach, after, ready: VecDeque::new(), until };
    futures_util::stream::unfold(reader, |mut reader| async move {
        let event = reader.next().await?;
        Some((Ok(event), reader))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema<'a>(all: &'a Value, name: &str) -> &'a Value {
        let found = &all["components"]["schemas"][name];
        assert!(found.is_object(), "v1.json doesn't describe {name}");
        found
    }

    fn same(all: &Value, name: &str, sample: impl Serialize) {
        let sample = serde_json::to_value(sample).unwrap();
        let described = schema(all, name)["properties"].as_object().unwrap();
        let mut said: Vec<&String> = described.keys().collect();
        let mut sent: Vec<&String> = sample.as_object().unwrap().keys().collect();
        said.sort();
        sent.sort();
        assert_eq!(sent, said, "{name} doesn't match v1.json");
    }

    #[test]
    fn answers_match_their_description() {
        let all: Value = serde_json::from_str(DESCRIPTION).unwrap();
        same(&all, "Me", Me { name: String::new(), everywhere: Vec::new(), projects: BTreeMap::new() });
        let on = ServiceOn { server: String::new(), up: true, status: None, running: 0 };
        same(&all, "ServiceOn", on);
        same(&all, "Service", Service {
            name: String::new(),
            project: None,
            kind: "service",
            image: None,
            copies: 1,
            domains: Vec::new(),
            servers: Vec::new(),
        });
        same(&all, "Server", ServerInfo {
            id: String::new(),
            name: String::new(),
            up: true,
            leader: false,
            zone: None,
            arch: None,
            labels: BTreeMap::new(),
        });
        let line = || String::new();
        same(&all, "Line", Line { at: line(), server: line(), container: line(), text: line() });
        same(&all, "Job", Job {
            name: String::new(),
            project: None,
            schedule: None,
            timezone: None,
            next: None,
            parallel: 1,
            waiting: 0,
            running: 0,
        });
        let run: jobs::Run = serde_json::from_value(json!({ "id": "a", "fired_at": 1, "status": "waiting" })).unwrap();
        same(&all, "Run", told("send", &run, &BTreeMap::new()));
        same(&all, "Deploy", release(&Release {
            id: 1,
            at: 1,
            by: String::new(),
            origin: Default::default(),
            title: String::new(),
            author: None,
            changes: Vec::new(),
            status: ReleaseStatus::Done,
            finished_at: None,
            error: None,
            rollback_of: None,
            source: String::new(),
            project: None,
            commit: None,
        }));
        same(&all, "Events", Events { events: Vec::new(), next: 0, missed: false });
        same(&all, "Event", Event {
            id: 1,
            at: 1,
            kind: String::new(),
            project: None,
            service: None,
            server: None,
            text: String::new(),
            data: json!({}),
        });
        let kinds = &schema(&all, "Event")["properties"]["type"]["enum"];
        assert_eq!(*kinds, json!(events::KINDS));
    }

    #[test]
    fn every_route_is_described() {
        let all: Value = serde_json::from_str(DESCRIPTION).unwrap();
        let said = all["paths"].as_object().unwrap().iter().flat_map(|(path, ways)| {
            let ways = ways.as_object().unwrap().keys().filter(|way| *way != "parameters");
            ways.map(move |way| format!("{} /v1{}", way.to_uppercase(), path.trim_end_matches('/')))
        });
        let mut said: Vec<String> = said.collect();
        said.sort();
        let listed = include_str!("../../tests/routes.txt").lines().filter_map(|line| line.rsplit_once(' '));
        let mut listed: Vec<&str> = listed.map(|(route, _)| route).filter(|route| route.contains(" /v1")).collect();
        listed.sort();
        assert_eq!(said, listed);
    }
}
