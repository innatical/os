use std::{collections::BTreeMap, time::Duration};

use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    cluster::{Health, ReleaseChange, ReleaseUpdate, ServerView},
    deploy::run,
    node::{Hosted, Node},
    packages::ask,
};
use innos::{
    error::{AppError, Result},
    release::Version,
};

const TICK: Duration = Duration::from_secs(5);
const REST: u64 = 15;
const RESEND_AFTER: u64 = 60;
const LIMIT: u64 = 15 * 60;
const DEPLOY_LIMIT: u64 = 10 * 60;

#[derive(Clone, Debug, Default, Deserialize)]
struct Report {
    version: String,
    supported: bool,
    state: String,
    #[serde(default)]
    detail: Option<String>,
}

#[derive(Clone, Debug)]
struct Seen {
    id: u64,
    name: String,
    me: bool,
    up: bool,
    witness: bool,
    report: Option<Report>,
}

impl Seen {
    fn has(&self, version: &str) -> bool {
        self.report
            .as_ref()
            .is_some_and(|report| Version::parse(&report.version) >= Version::parse(version))
    }

    fn supported(&self) -> bool {
        self.report.as_ref().is_none_or(|report| report.supported)
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    HandOver,
    Begin(u64),
    Resend(u64),
    Updated(u64),
    Failed(Option<u64>, String),
    Finished,
}

fn sentence(text: &str) -> String {
    let text = text.trim().trim_end_matches('.');
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| format!("{}{}.", first.to_uppercase(), chars.as_str()))
        .unwrap_or_default()
}

fn next(update: &ReleaseUpdate, servers: &[Seen], now: u64) -> Step {
    if !update.moving() {
        return Step::Wait;
    }
    let version = &update.version;
    let elapsed = now.saturating_sub(update.since);
    if let Some(node) = update.node {
        let Some(server) = servers.iter().find(|s| s.id == node) else {
            return Step::Updated(node);
        };
        if server.up && server.has(version) {
            return Step::Updated(node);
        }
        let name = &server.name;
        return match &server.report {
            Some(report) if report.state == "failed" => {
                let why = sentence(report.detail.as_deref().unwrap_or_default());
                let text = format!("{name} couldn't update, so it's still on {}. {why}", report.version);
                Step::Failed(Some(node), text.trim().to_owned())
            }
            _ if elapsed > LIMIT => {
                Step::Failed(Some(node), format!("{name} didn't come back on {version} within 15 minutes."))
            }
            Some(report) if report.state == "idle" && elapsed > RESEND_AFTER => Step::Resend(node),
            _ => Step::Wait,
        };
    }
    if let Some(away) = servers.iter().find(|s| !s.up || s.report.is_none()) {
        return match elapsed > LIMIT {
            true => Step::Failed(None, format!("{} is offline, and every server has to be up.", away.name)),
            false => Step::Wait,
        };
    }
    let behind = servers.iter().filter(|s| s.supported() && !s.has(version));
    let Some(first) = behind.min_by_key(|s| (s.me, !s.witness, s.id)) else {
        return Step::Finished;
    };
    if update.done.values().any(|at| now.saturating_sub(*at) < REST) {
        return Step::Wait;
    }
    match first.me && servers.len() > 1 {
        true => Step::HandOver,
        false => Step::Begin(first.id),
    }
}

fn status(server: &Seen, update: Option<&ReleaseUpdate>, available: Option<&str>) -> &'static str {
    let update = update.filter(|u| u.active());
    if update.is_some_and(|u| u.node == Some(server.id)) {
        return if server.up { "updating" } else { "restarting" };
    }
    if update.is_some_and(|u| u.failed == Some(server.id)) {
        return "failed";
    }
    if !server.up {
        return "offline";
    }
    let Some(report) = &server.report else {
        return "unreachable";
    };
    if report.state == "updating" {
        return "updating";
    }
    let behind = |version: &str| !server.has(version);
    match update {
        _ if !report.supported => "manual",
        Some(update) if behind(&update.version) => "waiting",
        None if available.is_some_and(behind) => "available",
        _ => "current",
    }
}

async fn look(server: &Hosted, servers: &[ServerView]) -> Vec<Seen> {
    let asked = servers.iter().filter_map(|view| {
        let id = view.id.parse::<u64>().ok()?;
        Some(async move {
            let up = view.health == Health::Up;
            let report = match up {
                true => ask(server, id, "GET", "/api/update", None).await.ok(),
                false => None,
            };
            Seen {
                id,
                name: view.name.clone(),
                me: view.me,
                up,
                witness: view.witness,
                report: report.and_then(|report| serde_json::from_value(report).ok()),
            }
        })
    });
    futures_util::future::join_all(asked).await
}

async fn release(server: &Hosted) -> Option<ReleaseUpdate> {
    server.cluster.maintenance_state().await?.release
}

pub async fn keep_updated(server: Node) {
    loop {
        tokio::time::sleep(TICK).await;
        if !server.cluster.leading().await {
            continue;
        }
        let Some(update) = release(&server).await.filter(ReleaseUpdate::moving) else {
            continue;
        };
        if let Err(error) = round(&server, &update).await {
            tracing::warn!(%error, "updating the cluster");
        }
    }
}

async fn send(server: &Hosted, node: u64, version: &str) -> Result<()> {
    ask(server, node, "POST", "/api/update", Some(json!({ "version": version })))
        .await
        .map(drop)
}

async fn deploying(server: &Hosted) -> bool {
    match run::current(server).await {
        Ok(Some(current)) => !(current.plan.steps.is_empty() && current.world.rolling.is_empty()),
        _ => false,
    }
}

async fn round(server: &Hosted, update: &ReleaseUpdate) -> Result<()> {
    let Some(view) = server.cluster.view().await? else {
        return Ok(());
    };
    let servers = look(server, &view.servers).await;
    let now = innos::now();
    let change = |change| server.cluster.release_change(change);
    match next(update, &servers, now) {
        Step::Wait => Ok(()),
        step @ (Step::HandOver | Step::Begin(_)) => {
            let packages = server.cluster.maintenance_state().await.is_some_and(|s| s.rollout.is_some());
            let waiting = now.saturating_sub(update.since) < DEPLOY_LIMIT && deploying(server).await;
            if packages || waiting {
                return Ok(());
            }
            let Step::Begin(node) = step else {
                tracing::info!("handing over the cluster to update this server");
                return server.cluster.step_down().await;
            };
            tracing::info!(node, version = update.version, "updating a server");
            change(ReleaseChange::Server { node, at: now }).await?;
            match send(server, node, &update.version).await {
                Ok(()) => Ok(()),
                Err(error) => {
                    let name = servers.iter().find(|s| s.id == node).map_or("A server", |s| &s.name);
                    let reason = format!("{name} couldn't start updating. {}", sentence(&error.to_string()));
                    change(ReleaseChange::Failed { node: Some(node), reason, at: now }).await
                }
            }
        }
        Step::Resend(node) => send(server, node, &update.version).await,
        Step::Updated(node) => change(ReleaseChange::Updated { node, at: now }).await,
        Step::Failed(node, reason) => {
            tracing::warn!(reason, "the update stopped");
            change(ReleaseChange::Failed { node, reason, at: now }).await
        }
        Step::Finished => change(ReleaseChange::Finished { at: now }).await,
    }
}

fn target<'a>(servers: &'a [Seen], offered: Option<&'a str>, mine: &'a str) -> Option<&'a str> {
    offered.or_else(|| {
        servers
            .iter()
            .any(|s| s.report.is_some() && s.supported() && !s.has(mine))
            .then_some(mine)
    })
}

pub async fn overview(server: &Hosted, check: bool) -> Result<Value> {
    let own = serde_json::to_value(server.updater.view(check).await?).map_err(AppError::internal)?;
    let (servers, updated) = match server.cluster.view().await? {
        Some(view) => (look(server, &view.servers).await, release(server).await),
        None => {
            let alone = Seen {
                id: 0,
                name: crate::cluster::host_name(),
                me: true,
                up: true,
                witness: false,
                report: serde_json::from_value(own.clone()).ok(),
            };
            (vec![alone], None)
        }
    };
    let mine = own["version"].as_str().unwrap_or_default();
    let available = target(&servers, own["available"].as_str(), mine);
    let done = updated.as_ref().map(|u| u.done.clone()).unwrap_or_default();
    let listed: Vec<Value> = servers
        .iter()
        .map(|s| {
            json!({
                "id": s.id.to_string(),
                "name": s.name,
                "me": s.me,
                "witness": s.witness,
                "version": s.report.as_ref().map(|r| &r.version),
                "status": status(s, updated.as_ref(), available),
                "updated_at": done.get(&s.id),
            })
        })
        .collect();
    Ok(json!({
        "version": mine,
        "supported": servers.iter().any(Seen::supported),
        "channel": own["channel"],
        "dev": own["dev"],
        "revoked": own["revoked"],
        "unreachable": own["unreachable"],
        "available": available,
        "cluster": server.cluster.in_cluster(),
        "servers": listed,
        "update": updated.map(|u| json!({
            "version": u.version,
            "started": u.started,
            "server": u.node.map(|id| id.to_string()),
            "problem": u.problem,
            "finished": u.finished,
        })),
    }))
}

pub async fn start(server: &Hosted, version: Option<String>) -> Result<()> {
    let now = overview(server, false).await?;
    let invalid = AppError::Api(StatusCode::BAD_REQUEST, "invalid_version");
    let Some(version) = version.or_else(|| now["available"].as_str().map(str::to_owned)) else {
        return Err(invalid);
    };
    if !server.cluster.in_cluster() {
        return server.updater.start(&version).await;
    }
    let version = server.updater.offered(&version).await?;
    let behind = now["servers"].as_array().into_iter().flatten().any(|s| {
        s["version"]
            .as_str()
            .is_some_and(|has| Version::parse(has) < Version::parse(&version))
    });
    if !behind {
        return Err(invalid);
    }
    if release(server).await.is_some_and(|u| u.active()) {
        return Err(AppError::Api(StatusCode::CONFLICT, "update_running"));
    }
    server
        .cluster
        .release_change(ReleaseChange::Start { version, at: innos::now() })
        .await
}

pub async fn resume(server: &Hosted) -> Result<()> {
    server
        .cluster
        .release_change(ReleaseChange::Resume { at: innos::now() })
        .await
}

pub async fn cancel(server: &Hosted) -> Result<()> {
    server.cluster.release_change(ReleaseChange::Cancel).await
}

pub async fn set_channel(server: &Hosted, channel: &str) -> Result<()> {
    let body = json!({ "channel": channel });
    let Some(view) = server.cluster.view().await? else {
        return Err(AppError::Api(StatusCode::CONFLICT, "not_clustered"));
    };
    let reached: BTreeMap<u64, &str> = view
        .servers
        .iter()
        .filter(|s| s.health == Health::Up)
        .filter_map(|s| Some((s.id.parse().ok()?, s.name.as_str())))
        .collect();
    let set = reached
        .keys()
        .map(|id| ask(server, *id, "PUT", "/api/update/channel", Some(body.clone())));
    for result in futures_util::future::join_all(set).await {
        result?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "1.0.0";
    const NEW: &str = "1.1.0-beta.2";

    fn seen(id: u64, version: &str) -> Seen {
        Seen {
            id,
            name: format!("server-{id}"),
            me: id == 1,
            up: true,
            witness: id == 3,
            report: Some(Report {
                version: version.into(),
                supported: true,
                state: "idle".into(),
                detail: None,
            }),
        }
    }

    fn update(node: Option<u64>) -> ReleaseUpdate {
        ReleaseUpdate {
            version: NEW.into(),
            started: 100,
            since: 100,
            node,
            ..ReleaseUpdate::default()
        }
    }

    #[test]
    fn the_witness_goes_first_and_the_leader_hands_over_last() {
        let mut servers = [seen(1, OLD), seen(2, OLD), seen(3, OLD)];
        let mut update = update(None);
        assert_eq!(next(&update, &servers, 101), Step::Begin(3));
        servers[2] = seen(3, NEW);
        update.done.insert(3, 200);
        update.since = 200;
        assert_eq!(next(&update, &servers, 205), Step::Wait);
        assert_eq!(next(&update, &servers, 200 + REST), Step::Begin(2));
        servers[1] = seen(2, NEW);
        assert_eq!(next(&update, &servers, 300), Step::HandOver);
        servers[0].me = false;
        servers[1].me = true;
        assert_eq!(next(&update, &servers, 300), Step::Begin(1));
        servers[0] = seen(1, "1.1.0");
        assert_eq!(next(&update, &servers, 300), Step::Finished);
        assert_eq!(next(&update, &[seen(1, OLD)], 300), Step::Begin(1));
    }

    #[test]
    fn a_server_is_done_once_its_back_on_the_new_version() {
        let current = update(Some(2));
        let mut servers = [seen(1, OLD), seen(2, OLD)];
        assert_eq!(next(&current, &servers, 110), Step::Wait);
        assert_eq!(next(&current, &servers, 101 + RESEND_AFTER), Step::Resend(2));
        servers[1].report.as_mut().unwrap().state = "updating".into();
        assert_eq!(next(&current, &servers, 101 + RESEND_AFTER), Step::Wait);
        servers[1] = Seen { up: false, report: None, ..seen(2, OLD) };
        assert_eq!(next(&current, &servers, 200), Step::Wait);
        assert!(matches!(next(&current, &servers, 101 + LIMIT), Step::Failed(Some(2), _)));
        servers[1] = seen(2, NEW);
        assert_eq!(next(&current, &servers, 200), Step::Updated(2));
        assert_eq!(next(&current, &servers[..1], 200), Step::Updated(2), "it left the cluster");
    }

    #[test]
    fn a_failure_stops_the_rest() {
        let mut servers = [seen(1, OLD), seen(2, OLD), seen(3, NEW)];
        let report = servers[1].report.as_mut().unwrap();
        (report.state, report.detail) = ("failed".into(), Some("the new version didn't start".into()));
        let mut current = update(Some(2));
        let Step::Failed(Some(2), why) = next(&current, &servers, 200) else {
            panic!("it goes on");
        };
        assert_eq!(why, "server-2 couldn't update, so it's still on 1.0.0. The new version didn't start.");
        (current.node, current.failed, current.problem) = (None, Some(2), Some(why));
        assert_eq!(next(&current, &servers, 100_000), Step::Wait);
        let shown = |server: &Seen| status(server, Some(&current), Some(NEW));
        assert_eq!(servers.iter().map(shown).collect::<Vec<_>>(), ["waiting", "failed", "current"]);
    }

    #[test]
    fn nothing_starts_while_a_server_is_away() {
        let mut servers = [seen(1, OLD), seen(2, OLD)];
        servers[1].up = false;
        assert_eq!(next(&update(None), &servers, 200), Step::Wait);
        assert!(matches!(next(&update(None), &servers, 101 + LIMIT), Step::Failed(None, _)));
    }

    #[test]
    fn every_server_says_how_its_doing() {
        let mut servers = [seen(1, NEW), seen(2, OLD), seen(3, OLD), seen(4, OLD), seen(5, OLD), seen(6, OLD)];
        servers[2].up = false;
        servers[3].report = None;
        servers[4].report.as_mut().unwrap().supported = false;
        let shown = |update: Option<&ReleaseUpdate>| {
            servers.iter().map(|s| status(s, update, Some(NEW))).collect::<Vec<_>>()
        };
        assert_eq!(shown(None), ["current", "available", "offline", "unreachable", "manual", "available"]);
        assert_eq!(shown(Some(&update(Some(2)))), ["current", "updating", "offline", "unreachable", "manual", "waiting"]);
        assert_eq!(shown(Some(&update(Some(3))))[2], "restarting");
    }

    #[test]
    fn servers_left_behind_can_catch_up_with_this_one() {
        let servers = [seen(1, NEW), seen(2, OLD)];
        assert_eq!(target(&servers, None, NEW), Some(NEW));
        assert_eq!(target(&servers, Some("2.0.0"), NEW), Some("2.0.0"));
        assert_eq!(target(&servers[..1], None, NEW), None);
    }
}
