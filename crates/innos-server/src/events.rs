use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use hyper::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::time::{sleep, timeout};

use crate::{
    alerts::{Raise, Severity, signature},
    cluster::{Command, DeployChange, DeployState, Deployed, ReleaseStatus},
    deploy::{
        hooks::Webhook,
        jobs::{JobChange, Status},
        outlet::{self, Sent},
        rollout::Kept,
    },
    node::Node,
};

pub const FEATURE: &str = "events";
pub const PAGE: usize = 200;
const KEPT: i64 = 10_000;
/// How many events one entry of the cluster's log can make, so every server gives them the same ids.
const PER_ENTRY: u64 = 1000;
/// How far ahead of this server another one can be before its events must be from another cluster.
const AHEAD: u64 = 1000 * PER_ENTRY;
const EVERY: Duration = Duration::from_secs(5);
const ANSWER: Duration = Duration::from_secs(15);
const LONGEST_WAIT: Duration = Duration::from_secs(5 * 60);
const SAVE_AFTER: usize = 100;
const TELL_AFTER: u32 = 3;

pub const KINDS: [&str; 16] = [
    "deploy.started",
    "deploy.finished",
    "deploy.failed",
    "deploy.stopped",
    "service.placed",
    "service.removed",
    "service.scaled",
    "service.rollout",
    "database.writer",
    "job.started",
    "job.finished",
    "job.failed",
    "server.joined",
    "server.left",
    "alert.raised",
    "alert.resolved",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: u64,
    pub at: u64,
    #[serde(rename = "type")]
    pub kind: String,
    pub project: Option<String>,
    pub service: Option<String>,
    pub server: Option<String>,
    pub text: String,
    pub data: Value,
}

/// Something only one server knows about, that it tells the others.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub at: u64,
    pub kind: String,
    pub project: Option<String>,
    pub service: Option<String>,
    pub server: Option<String>,
    pub text: String,
    pub data: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub events: Vec<Event>,
    /// Where to go on from.
    pub next: u64,
    /// Whether there were events that aren't kept any more.
    pub missed: bool,
}

pub fn known(pattern: &str) -> bool {
    KINDS.iter().any(|kind| fits(pattern, kind))
}

fn fits(pattern: &str, kind: &str) -> bool {
    match pattern.strip_suffix(".*") {
        Some(group) => kind.split_once('.').is_some_and(|(of, _)| of == group),
        None => pattern == kind,
    }
}

pub fn wanted(patterns: &[String], kind: &str) -> bool {
    patterns.is_empty() || patterns.iter().any(|pattern| fits(pattern, kind))
}

/// Which project everything in the deploy file belongs to.
#[derive(Default)]
pub struct Owners {
    seen: Option<(u64, usize)>,
    projects: BTreeMap<String, String>,
}

impl Owners {
    fn project(&mut self, deployed: Option<&Deployed>, name: &str) -> Option<String> {
        let deployed = deployed?;
        let now = (deployed.applied_at, deployed.source.len());
        if self.seen != Some(now) {
            self.seen = Some(now);
            self.projects = members(&deployed.source);
        }
        let of = |name: &str| self.projects.get(name).cloned();
        of(name).or_else(|| of(name.strip_suffix("-next")?))
    }
}

fn members(source: &str) -> BTreeMap<String, String> {
    let file: toml::Table = toml::from_str(source).unwrap_or_default();
    let projects = file.get("projects").and_then(|p| p.as_table());
    projects
        .into_iter()
        .flatten()
        .filter_map(|(project, entry)| Some((project, entry.get("members")?.as_array()?)))
        .flat_map(|(project, members)| {
            members.iter().filter_map(move |name| Some((name.as_str()?.to_owned(), project.clone())))
        })
        .collect()
}

fn list(names: &[String]) -> String {
    match names {
        [] => "no server".into(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn about(kind: &str, service: &str, text: String, data: Value) -> Note {
    Note {
        kind: kind.into(),
        service: Some(service.to_owned()),
        text,
        data,
        ..Note::default()
    }
}

/// What a command is about to change. It has to be asked before the command is applied.
pub fn of(state: &DeployState, command: &Command, owners: &mut Owners, name: &dyn Fn(u64) -> String) -> Vec<Note> {
    let change = match command {
        Command::Noted(note) => {
            let mut note = note.clone();
            if let Some(service) = &note.service {
                note.project = owners.project(state.deployed.as_ref(), service);
            }
            return vec![note];
        }
        Command::Deploy(change) => change,
        _ => return Vec::new(),
    };
    let mut found = changed(state, change, name);
    for note in &mut found {
        if note.project.is_none()
            && let Some(service) = &note.service
        {
            note.project = owners.project(state.deployed.as_ref(), service);
        }
    }
    found
}

fn changed(state: &DeployState, change: &DeployChange, name: &dyn Fn(u64) -> String) -> Vec<Note> {
    match change {
        DeployChange::Release(deployed, about_it) => {
            let id = state.history.last().map_or(1, |r| r.id + 1);
            let started = Note {
                at: deployed.applied_at,
                kind: "deploy.started".into(),
                project: about_it.project.clone(),
                text: about_it.title.clone(),
                data: json!({
                    "deploy": id,
                    "by": deployed.by,
                    "changes": about_it.changes,
                    "rollback_of": about_it.rollback_of,
                }),
                ..Note::default()
            };
            let before = state.deployed.iter().flat_map(|d| &d.services);
            let gone = before.filter(|service| !deployed.services.contains(*service));
            std::iter::once(started)
                .chain(gone.map(|service| {
                    about("service.removed", service, format!("{service} was taken out of the deploy file"), json!({}))
                }))
                .collect()
        }
        DeployChange::Finished { id, at, error } => {
            let Some(release) = state.history.iter().find(|r| r.id == *id) else {
                return Vec::new();
            };
            let again = release.status == ReleaseStatus::Failed && release.error == *error;
            if again || !matches!(release.status, ReleaseStatus::Deploying | ReleaseStatus::Failed) {
                return Vec::new();
            }
            let (kind, text) = match error {
                None => ("deploy.finished", release.title.clone()),
                Some(error) => ("deploy.failed", format!("{}: {error}", release.title)),
            };
            vec![Note {
                at: *at,
                kind: kind.into(),
                project: release.project.clone(),
                text,
                data: json!({ "deploy": id, "by": release.by, "error": error }),
                ..Note::default()
            }]
        }
        DeployChange::Stop => vec![Note {
            kind: "deploy.stopped".into(),
            text: "The cluster stopped managing services from a deploy file".into(),
            data: json!({}),
            ..Note::default()
        }],
        DeployChange::Placed { service, servers } => {
            let before = state.placed.get(service).cloned().unwrap_or_default();
            if before == *servers {
                return Vec::new();
            }
            let named = |ids: Vec<&u64>| ids.into_iter().map(|id| name(*id)).collect::<Vec<_>>();
            let on = named(servers.iter().collect());
            let text = format!("{service} runs on {}", list(&on));
            let data = json!({
                "servers": on,
                "added": named(servers.difference(&before).collect()),
                "gone": named(before.difference(servers).collect()),
            });
            vec![about("service.placed", service, text, data)]
        }
        DeployChange::Writer { service, writer: Some(writer) } => {
            if state.writers.get(service).is_some_and(|before| before.server == writer.server) {
                return Vec::new();
            }
            let on = name(writer.server);
            let from = writer.took_over_from.map(name);
            let text = match &from {
                Some(from) => format!("{on} took over the writes for {service} from {from}"),
                None => format!("{service} takes writes on {on}"),
            };
            vec![Note {
                server: Some(on),
                ..about("database.writer", service, text, json!({ "took_over_from": from }))
            }]
        }
        DeployChange::Scale { service, copies: Some(copies) } => {
            let before = state.scaled.get(service);
            if before == Some(copies) {
                return Vec::new();
            }
            let data = json!({ "copies": copies, "before": before });
            vec![about("service.scaled", service, format!("{service} runs {copies} copies"), data)]
        }
        DeployChange::Rollout { service, was, now } => {
            let before = state.rollouts.get(service);
            let running = |kept: Option<&Kept>| kept.is_some_and(Kept::running);
            if before != was.as_ref() || running(before) == running(now.as_ref()) {
                return Vec::new();
            }
            let reason = now.as_ref().and_then(|kept| kept.next.as_ref()?.reason.clone());
            let text = match (running(now.as_ref()), &reason) {
                (true, _) => format!("{service} started trying a new version"),
                (false, None) => format!("{service} finished trying a new version"),
                (false, Some(reason)) => format!("{service} went back to the old version. {reason}"),
            };
            let data = json!({ "running": running(now.as_ref()), "reason": reason });
            vec![about("service.rollout", service, text, data)]
        }
        DeployChange::Job(change) => job(state, change, name).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn job(state: &DeployState, change: &JobChange, name: &dyn Fn(u64) -> String) -> Option<Note> {
    let run = |job: &String, id: &String| state.jobs.get(job)?.runs.iter().find(|r| r.id == *id);
    match change {
        JobChange::Started { job, id, at } => {
            let run = run(job, id).filter(|r| r.status == Status::Pending)?;
            let data = json!({ "run": id, "attempt": run.attempt });
            Some(Note {
                at: *at,
                server: run.server.map(name),
                ..about("job.started", job, format!("{job} started"), data)
            })
        }
        JobChange::Finished { job, id, at, status, exit, error, .. } => {
            let run = run(job, id).filter(|r| !r.status.finished())?;
            let done = *status == Status::Succeeded;
            let (kind, text) = match done {
                true => ("job.finished", format!("{job} finished")),
                false => ("job.failed", format!("{job} failed")),
            };
            let data = json!({ "run": id, "status": status, "exit": exit, "error": error, "attempt": run.attempt });
            Some(Note { at: *at, server: run.server.map(name), ..about(kind, job, text, data) })
        }
        JobChange::Fired { job, run, .. } if run.status == Status::Failed => {
            let data = json!({ "run": run.id, "status": run.status, "error": run.error });
            Some(Note { at: run.fired_at, ..about("job.failed", job, format!("{job} failed"), data) })
        }
        _ => None,
    }
}

pub fn members_changed(before: &BTreeMap<u64, String>, after: &BTreeMap<u64, String>) -> Vec<Note> {
    let note = |kind: &str, id: u64, name: &String, text: String| Note {
        kind: kind.into(),
        server: Some(name.clone()),
        text,
        data: json!({ "id": id.to_string() }),
        ..Note::default()
    };
    let joined = after.iter().filter(|(id, _)| !before.contains_key(id));
    let left = before.iter().filter(|(id, _)| !after.contains_key(id));
    joined
        .map(|(id, name)| note("server.joined", *id, name, format!("{name} joined the cluster")))
        .chain(left.map(|(id, name)| note("server.left", *id, name, format!("{name} left the cluster"))))
        .collect()
}

pub fn numbered(index: u64, notes: Vec<Note>) -> impl Iterator<Item = Event> {
    let now = innos::now();
    let notes = notes.into_iter().take(PER_ENTRY as usize - 1);
    (index * PER_ENTRY..).zip(notes).map(move |(id, note)| Event {
        id,
        at: if note.at == 0 { now } else { note.at },
        kind: note.kind,
        project: note.project,
        service: note.service,
        server: note.server,
        text: note.text,
        data: note.data,
    })
}

pub const TABLES: [&str; 2] = [
    "CREATE TABLE IF NOT EXISTS events (id INTEGER PRIMARY KEY, event TEXT NOT NULL) STRICT",
    "CREATE TABLE IF NOT EXISTS events_from (one INTEGER PRIMARY KEY CHECK (one = 1), id INTEGER NOT NULL) STRICT",
];

async fn set_floor(tx: &mut sqlx::SqliteConnection, id: i64) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO events_from (one, id) VALUES (1, $1) ON CONFLICT (one) DO UPDATE SET id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

pub async fn keep(pool: &SqlitePool, events: &[Event]) -> sqlx::Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for event in events {
        sqlx::query("INSERT OR IGNORE INTO events (id, event) VALUES ($1, $2)")
            .bind(event.id as i64)
            .bind(serde_json::to_string(event).unwrap_or_default())
            .execute(&mut *tx)
            .await?;
    }
    let oldest: Option<i64> = sqlx::query_scalar("SELECT id FROM events ORDER BY id DESC LIMIT 1 OFFSET $1")
        .bind(KEPT)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(oldest) = oldest {
        sqlx::query("DELETE FROM events WHERE id <= $1").bind(oldest).execute(&mut *tx).await?;
        set_floor(&mut tx, oldest).await?;
    }
    tx.commit().await
}

/// Starts over after this server skipped part of the cluster's log.
pub async fn skip_to(pool: &SqlitePool, index: u64) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM events").execute(&mut *tx).await?;
    set_floor(&mut tx, (index * PER_ENTRY + PER_ENTRY - 1) as i64).await?;
    tx.commit().await
}

pub async fn page(pool: &SqlitePool, after: Option<u64>, limit: usize) -> sqlx::Result<Page> {
    let floor: Option<i64> = sqlx::query_scalar("SELECT id FROM events_from").fetch_optional(pool).await?;
    let last: Option<i64> = sqlx::query_scalar("SELECT MAX(id) FROM events").fetch_one(pool).await?;
    let floor = floor.unwrap_or(0) as u64;
    let latest = last.map_or(floor, |last| floor.max(last as u64));
    let Some(after) = after else {
        return Ok(Page { next: latest, ..Page::default() });
    };
    let elsewhere = after > latest + AHEAD;
    let missed = elsewhere || (after != 0 && after < floor);
    let from = if elsewhere { 0 } else { after };
    let rows: Vec<String> = sqlx::query_scalar("SELECT event FROM events WHERE id > $1 ORDER BY id LIMIT $2")
        .bind(from as i64)
        .bind(limit as i64)
        .fetch_all(pool)
        .await?;
    let events: Vec<Event> = rows.iter().filter_map(|row| serde_json::from_str(row).ok()).collect();
    let next = events.last().map_or(if elsewhere { latest } else { after.max(floor) }, |event| event.id);
    Ok(Page { events, next, missed })
}

/// Tells the cluster about alerts, which each server keeps for itself.
pub async fn keep_noting(node: Node) {
    let mut known: Option<HashMap<String, bool>> = None;
    loop {
        sleep(EVERY).await;
        if !node.cluster.in_cluster() || !node.cluster.lacking(&[FEATURE].into()).await.is_empty() {
            continue;
        }
        let Ok(alerts) = node.services.alerts.list().await else {
            continue;
        };
        let now = innos::now() as i64;
        let before = known.take().unwrap_or_else(|| {
            let old = alerts.iter().filter(|a| a.resolved_at.unwrap_or(a.raised_at) < now - 60);
            old.map(|a| (a.id.clone(), a.resolved_at.is_some())).collect()
        });
        let leading = node.cluster.leading().await;
        let mut after = HashMap::new();
        for alert in &alerts {
            let resolved = alert.resolved_at.is_some();
            let told = before.get(&alert.id).copied();
            let handed_over = resolved && !leading && alert.key.starts_with("cluster:");
            let mut say = told;
            for (kind, at) in [("alert.raised", Some(alert.raised_at)), ("alert.resolved", alert.resolved_at)] {
                let resolving = kind == "alert.resolved";
                let (Some(at), true) = (at, say.is_none_or(|told| resolving && !told)) else {
                    continue;
                };
                if resolving && (handed_over || alert.resolved_at == Some(alert.raised_at)) {
                    say = Some(true);
                    continue;
                }
                let note = Note {
                    at: at as u64,
                    kind: kind.into(),
                    project: None,
                    service: alert.service.clone(),
                    server: Some(alert.server.clone().unwrap_or_else(crate::cluster::host_name)),
                    text: alert.title.clone(),
                    data: json!({
                        "alert": alert.id,
                        "about": alert.kind,
                        "severity": alert.severity,
                        "text": alert.text,
                    }),
                };
                match node.cluster.note(note).await {
                    Ok(()) => say = Some(resolving),
                    Err(error) => {
                        tracing::debug!(%error, "telling the cluster about an alert");
                        break;
                    }
                }
            }
            if let Some(say) = say {
                after.insert(alert.id.clone(), say);
            }
        }
        known = Some(after);
    }
}

#[derive(Default)]
struct Line {
    at: Option<u64>,
    unsaved: usize,
    failures: u32,
    wait: Option<Instant>,
    busy: bool,
}

type Lines = Arc<Mutex<HashMap<String, Line>>>;

fn alert_key(name: &str) -> String {
    format!("cluster:webhook:{name}")
}

/// The leader sends events to webhooks. Where each one got to is kept by the cluster, so a new leader goes on from there.
pub async fn keep_sending(node: Node) {
    let lines = Lines::default();
    loop {
        tokio::select! {
            () = sleep(EVERY) => {}
            () = node.cluster.something_happened() => {}
        }
        if !node.cluster.leading().await {
            lines.lock().unwrap().retain(|_, line| line.busy);
            continue;
        }
        let (Some(state), reading) = (node.cluster.deploy_state().await, node.cluster.deploy_reading().await) else {
            continue;
        };
        if !reading.is_current() {
            continue;
        }
        let spec = reading.or_default();
        for name in state.sent.keys().filter(|name| !spec.webhooks.contains_key(*name)) {
            let forget = DeployChange::Sent { webhook: name.clone(), id: None };
            if node.cluster.deploy_change(forget).await.is_ok() {
                lines.lock().unwrap().remove(name);
                let _ = node.services.alerts.resolve(&alert_key(name)).await;
            }
        }
        for (name, hook) in &spec.webhooks {
            {
                let mut lines = lines.lock().unwrap();
                let line = lines.entry(name.clone()).or_default();
                if line.busy || line.wait.is_some_and(|until| Instant::now() < until) {
                    continue;
                }
                line.busy = true;
            }
            let port = hook.to.port(&spec);
            let kept = state.sent.get(name).copied();
            let (node, lines, name, hook) = (node.clone(), lines.clone(), name.clone(), hook.clone());
            tokio::spawn(async move { send(node, lines, name, hook, port, kept).await });
        }
        sleep(Duration::from_millis(500)).await;
    }
}

async fn send(node: Node, lines: Lines, name: String, hook: Webhook, port: u16, kept: Option<u64>) {
    let from = lines.lock().unwrap().get(&name).and_then(|line| line.at).or(kept);
    let (at, sent) = send_on(&node, &hook, port, from).await;
    let (save, failures) = {
        let mut lines = lines.lock().unwrap();
        let line = lines.entry(name.clone()).or_default();
        let moved = at != line.at;
        line.at = at;
        match sent {
            Ok(done) => {
                line.unsaved += done.seen;
                line.failures = 0;
                line.wait = None;
                let save = kept.is_none() || (moved && done.sent > 0) || line.unsaved >= SAVE_AFTER;
                if save {
                    line.unsaved = 0;
                }
                (save, Ok(done.sent > 0))
            }
            Err(error) => {
                line.failures += 1;
                line.wait = Some(Instant::now() + LONGEST_WAIT.min(EVERY * 2u32.pow(line.failures.min(6))));
                (moved && at != kept, Err((line.failures, error)))
            }
        }
    };
    if save
        && let Some(id) = at
    {
        let change = DeployChange::Sent { webhook: name.clone(), id: Some(id) };
        if let Err(error) = node.cluster.deploy_change(change).await {
            tracing::warn!(%error, webhook = name, "keeping which events were sent");
        }
    }
    let alerts = &node.services.alerts;
    let told = match failures {
        Ok(true) => alerts.resolve(&alert_key(&name)).await,
        Ok(false) => Ok(()),
        Err((failures, error)) => {
            tracing::debug!(error, webhook = name, "sending events");
            match failures >= TELL_AFTER {
                true => {
                    let raise = Raise {
                        key: alert_key(&name),
                        kind: "server",
                        severity: Severity::Warn,
                        title: format!("The webhook {name} isn't taking events"),
                        text: format!("{error} Events wait until it does, and the oldest are dropped after {KEPT}."),
                        service: None,
                        server: None,
                    };
                    alerts.raise(raise).await
                }
                false => Ok(()),
            }
        }
    };
    if let Err(error) = told {
        tracing::warn!(%error, "noting how a webhook is doing");
    }
    if let Some(line) = lines.lock().unwrap().get_mut(&name) {
        line.busy = false;
    }
}

#[derive(Default)]
struct Done {
    seen: usize,
    sent: usize,
}

async fn send_on(node: &Node, hook: &Webhook, port: u16, from: Option<u64>) -> (Option<u64>, Result<Done, String>) {
    let mut at = from;
    let mut done = Done::default();
    loop {
        let page = match node.cluster.events(at, PAGE).await {
            Ok(page) => page,
            Err(error) => return (at, Err(error.to_string())),
        };
        if at.is_none() || page.events.is_empty() {
            return (Some(page.next), Ok(done));
        }
        for event in &page.events {
            done.seen += 1;
            let theirs = hook.project.is_none() || hook.project == event.project;
            if theirs && wanted(&hook.events, &event.kind) {
                if let Err(error) = send_one(node, hook, port, event).await {
                    return (at, Err(error));
                }
                done.sent += 1;
            }
            at = Some(event.id);
        }
    }
}

async fn send_one(node: &Node, hook: &Webhook, port: u16, event: &Event) -> Result<(), String> {
    let body = serde_json::to_vec(event).map_err(|e| e.to_string())?;
    let mut headers = vec![("user-agent", "innos-events".to_owned())];
    if let Some(secret) = &hook.secret {
        let secret = outlet::secret(node, secret).await?;
        let now = innos::now() as i64;
        headers.push(("x-innos-timestamp", now.to_string()));
        headers.push(("x-innos-signature", signature(&secret, now, &body)));
    }
    let sent = Sent { method: Method::POST, path: hook.path.clone(), headers, body };
    let (status, _) = timeout(ANSWER, outlet::send(node, &hook.to, port, sent))
        .await
        .map_err(|_| "It didn't answer in time.".to_owned())??;
    match status.is_success() {
        true => Ok(()),
        false => Err(format!("It answered {status}.")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::cluster::{About, Writer};

    fn deployed(source: &str, services: &[&str]) -> Deployed {
        serde_json::from_value(json!({
            "source": source,
            "format": "toml",
            "services": services,
            "applied_at": 100,
            "by": "ada",
        }))
        .unwrap()
    }

    fn told(state: &DeployState, change: DeployChange) -> Vec<Note> {
        let name = |id: u64| format!("box-{id}");
        of(state, &Command::Deploy(change), &mut Owners::default(), &name)
    }

    #[test]
    fn patterns_name_one_event_or_a_group() {
        assert!(known("deploy.failed") && known("deploy.*") && known("job.*"));
        assert!(!known("deploy") && !known("*") && !known("deploys.*") && !known("deploy.f*"));
        assert!(wanted(&[], "job.failed"));
        assert!(wanted(&["alert.*".into(), "job.failed".into()], "job.failed"));
        assert!(!wanted(&["alert.*".into()], "job.failed"));
    }

    #[test]
    fn changes_become_events_with_their_project() {
        let file = "[projects.shop]\nmembers = ['api', 'main']\n";
        let mut state = DeployState { deployed: Some(deployed(file, &["api", "main", "web"])), ..Default::default() };
        state.placed.insert("api".into(), BTreeSet::from([1, 2]));
        let placed = told(&state, DeployChange::Placed { service: "api".into(), servers: BTreeSet::from([2, 3]) });
        assert_eq!(placed[0].text, "api runs on box-2 and box-3");
        assert_eq!(placed[0].project.as_deref(), Some("shop"));
        assert_eq!(placed[0].data["added"], json!(["box-3"]));
        assert_eq!(placed[0].data["gone"], json!(["box-1"]));
        let same = DeployChange::Placed { service: "api".into(), servers: BTreeSet::from([1, 2]) };
        assert!(told(&state, same).is_empty());

        let writer = Writer { server: 2, since: 5, took_over_from: Some(1) };
        let taken = told(&state, DeployChange::Writer { service: "main".into(), writer: Some(writer) });
        assert_eq!(taken[0].text, "box-2 took over the writes for main from box-1");

        let about = About {
            title: "Uploaded deploy.toml".into(),
            author: None,
            changes: Vec::new(),
            rollback_of: None,
            hold: false,
            project: None,
            commit: None,
        };
        let next = told(&state, DeployChange::Release(deployed("", &["web"]), about));
        let kinds: Vec<_> = next.iter().map(|n| (n.kind.as_str(), n.project.as_deref())).collect();
        assert_eq!(
            kinds,
            [("deploy.started", None), ("service.removed", Some("shop")), ("service.removed", Some("shop"))]
        );
    }

    #[test]
    fn servers_come_and_go() {
        let names = |ids: &[u64]| ids.iter().map(|id| (*id, format!("box-{id}"))).collect();
        let found = members_changed(&names(&[1, 2]), &names(&[2, 3]));
        let said: Vec<_> = found.iter().map(|n| n.text.as_str()).collect();
        assert_eq!(said, ["box-3 joined the cluster", "box-1 left the cluster"]);
    }

    fn event(id: u64) -> Event {
        let note = Note { at: 1, kind: "job.failed".into(), data: json!({}), ..Note::default() };
        Event { id, ..numbered(1, vec![note]).next().unwrap() }
    }

    #[tokio::test]
    async fn readers_go_on_from_where_they_were() {
        let dir = std::env::temp_dir().join(format!("innos-events-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::cluster::open_state(&dir.join("cluster.db")).await.unwrap();
        assert_eq!(page(&pool, Some(0), 10).await.unwrap(), Page::default());
        let some: Vec<Event> = [1000, 1001, 2000].map(event).into();
        keep(&pool, &some).await.unwrap();
        keep(&pool, &some[..2]).await.unwrap();
        let first = page(&pool, Some(0), 2).await.unwrap();
        assert_eq!((first.events.len(), first.next, first.missed), (2, 1001, false));
        let rest = page(&pool, Some(first.next), 10).await.unwrap();
        assert_eq!((rest.events.len(), rest.next), (1, 2000));
        let none = page(&pool, Some(2000), 10).await.unwrap();
        assert_eq!((none.events.len(), none.next, none.missed), (0, 2000, false));
        assert_eq!(page(&pool, None, 10).await.unwrap().next, 2000);

        skip_to(&pool, 9).await.unwrap();
        keep(&pool, &[event(10_000)]).await.unwrap();
        let after = page(&pool, Some(2000), 10).await.unwrap();
        assert_eq!((after.events.len(), after.next, after.missed), (1, 10_000, true));
        assert!(page(&pool, Some(AHEAD * 2), 10).await.unwrap().missed);
        pool.close().await;
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
