use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::atomic::Ordering,
    time::Duration,
};

use crate::api::{relayed, relayed_json};
use crate::node::{Hosted, Node};
use serde_json::{Value, json};

use super::{Choice, Outcome, Pending, View};
use crate::{
    cluster::{Health, MaintenanceChange, Rollout, ServerView, Stage},
    copies::robot,
    deploy::{plan::holders, run},
};
use innos::error::{AppError, Result};

use innos::store::UpdateSchedule;

const TICK: Duration = Duration::from_secs(60);
const CHECK_EVERY: u64 = 6 * 60 * 60;
const WINDOW: u64 = 3;
const DRAIN_LIMIT: u64 = 15 * 60;
const UPDATE_LIMIT: u64 = 90 * 60;
const RESEND_AFTER: u64 = 3 * 60;
const RESTART_LIMIT: u64 = 20 * 60;
const REST: u64 = 2 * 60;
const DAILY: u64 = 20 * 60 * 60;
const DAY: u64 = 24 * 60 * 60;
const FIX_RETRY: u64 = 30 * 60;

pub fn in_window(hour: u8, now: u64) -> bool {
    let current = now / 3600 % 24;
    (current + 24 - u64::from(hour)) % 24 < WINDOW
}

fn due(view: &View, now: u64, urgent: bool) -> bool {
    urgent
        || view
            .result
            .as_ref()
            .is_none_or(|r| now.saturating_sub(r.at) >= CHECK_EVERY)
}

pub fn scheduled_day(schedule: &UpdateSchedule, now: u64) -> bool {
    let into = (now / 3600 % 24 + 24 - u64::from(schedule.hour)) % 24;
    let opened = now.saturating_sub(into * 3600);
    let weekday = (opened / DAY + 3) % 7;
    schedule.days & (1 << weekday) != 0
}

pub fn open_now(schedule: &UpdateSchedule, now: u64) -> bool {
    schedule.enabled
        && in_window(schedule.hour, now)
        && (schedule.security_daily || scheduled_day(schedule, now))
}

pub fn choice_for(
    schedule: &UpdateSchedule,
    now: u64,
    urgent: bool,
    pending: &Pending,
) -> Option<Choice> {
    if urgent {
        return Some(Choice {
            security_only: schedule.security_only,
            ..Choice::default()
        });
    }
    if !schedule.enabled {
        return None;
    }
    if pending.fixable() {
        return Some(Choice {
            fix: true,
            ..Choice::default()
        });
    }
    if !in_window(schedule.hour, now) {
        return None;
    }
    let wait = if pending.rolling {
        schedule.rolling_wait_days
    } else {
        schedule.wait_days
    };
    let ready_before = Some(now.saturating_sub(u64::from(wait) * DAY));
    if scheduled_day(schedule, now) {
        Some(Choice {
            security_only: schedule.security_only && !pending.rolling,
            ready_before,
            fix: false,
        })
    } else if schedule.security_daily && pending.security_known && !pending.rolling {
        Some(Choice {
            security_only: true,
            ready_before,
            fix: false,
        })
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Wanted {
    choice: Choice,
    install: bool,
    disruptive: bool,
    restart: bool,
}

fn wants(view: &View, schedule: &UpdateSchedule, now: u64, urgent: bool) -> Option<Wanted> {
    let pending = view.pending.as_ref().filter(|_| view.supported)?;
    let choice = choice_for(schedule, now, urgent, pending)?;
    let retry = if choice.fix {
        view.result
            .as_ref()
            .is_none_or(|r| now.saturating_sub(r.at) >= FIX_RETRY)
    } else {
        due(view, now, urgent)
    };
    let install = !pending.chosen(choice).is_empty() && retry;
    Some(Wanted {
        choice,
        install,
        disruptive: install && pending.disruptive(choice),
        restart: pending.reboot && schedule.reboot && !choice.fix,
    })
}

pub async fn keep_checked(server: Node) {
    if !server.packages.supported() {
        return;
    }
    tokio::time::sleep(Duration::from_secs(30)).await;
    loop {
        let packages = &server.packages;
        packages.settle().await;
        packages.refresh_blocklist().await;
        let stale = packages
            .pending()
            .is_none_or(|p| innos::now().saturating_sub(p.checked_at) >= CHECK_EVERY);
        if stale
            && !packages.applying()
            && let Err(error) = packages.check().await
        {
            tracing::warn!(error, "checking for system updates");
        }
        tokio::time::sleep(TICK).await;
    }
}

pub async fn keep_updated(server: Node) {
    loop {
        tokio::time::sleep(TICK).await;
        let schedule = match server.packages.schedule().await {
            Ok(schedule) => schedule,
            Err(error) => {
                tracing::warn!(%error, "reading the update schedule");
                continue;
            }
        };
        let result = if server.cluster.in_cluster() {
            if !server.cluster.leading().await {
                continue;
            }
            cluster_round(&server, &schedule).await
        } else {
            alone_round(&server, &schedule).await
        };
        if let Err(error) = result {
            tracing::warn!(error, "keeping system packages up to date");
        }
    }
}

async fn alone_round(server: &Hosted, schedule: &UpdateSchedule) -> Result<(), String> {
    let packages = &server.packages;
    if !packages.supported() || packages.applying() {
        return Ok(());
    }
    let view = packages.view();
    if view.state != "idle" {
        return Ok(());
    }
    let now = innos::now();
    let urgent = packages.take_now();
    let Some(wanted) = wants(&view, schedule, now, urgent) else {
        return Ok(());
    };
    if wanted.install {
        return packages.apply(wanted.choice).await;
    }
    let rested = packages
        .rebooted_at()
        .is_none_or(|at| now.saturating_sub(at) > DAILY);
    if wanted.restart && rested {
        return packages.reboot();
    }
    Ok(())
}

fn client() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

async fn ask(
    server: &Hosted,
    on: u64,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value> {
    let response = relayed(
        server,
        on,
        &robot(),
        client(),
        method,
        path.to_owned(),
        body,
    )
    .await?;
    let status = response.status();
    let value = relayed_json(response).await.unwrap_or_default();
    if status.is_success() {
        Ok(value)
    } else {
        Err(AppError::Internal(
            value["error"]
                .as_str()
                .map_or_else(|| status.to_string(), str::to_owned),
        ))
    }
}

async fn reports(server: &Hosted, servers: &[ServerView]) -> BTreeMap<u64, View> {
    let asked = futures_util::future::join_all(
        servers
            .iter()
            .filter(|s| s.health == Health::Up)
            .filter_map(|s| s.id.parse::<u64>().ok())
            .map(|id| async move {
                let view = ask(server, id, "GET", "/api/system/packages", None).await;
                (id, view.ok().and_then(|v| serde_json::from_value(v).ok()))
            }),
    )
    .await;
    asked
        .into_iter()
        .filter_map(|(id, view)| Some((id, view?)))
        .collect()
}

async fn finish(server: &Hosted, node: u64, ok: bool, text: String) -> Result<(), String> {
    server
        .cluster
        .maintenance_change(MaintenanceChange::Finish {
            node,
            outcome: Outcome {
                at: innos::now(),
                ok,
                text,
            },
            pause: !ok,
        })
        .await
        .map_err(|e| e.to_string())
}

async fn stage(server: &Hosted, node: u64, stage: Stage) -> Result<(), String> {
    server
        .cluster
        .maintenance_change(MaintenanceChange::Stage {
            node,
            stage,
            at: innos::now(),
        })
        .await
        .map_err(|e| e.to_string())
}

async fn cluster_round(server: &Hosted, schedule: &UpdateSchedule) -> Result<(), String> {
    let state = server.cluster.maintenance_state().await.unwrap_or_default();
    let Some(view) = server.cluster.view().await.map_err(|e| e.to_string())? else {
        return Ok(());
    };
    let reports = reports(server, &view.servers).await;
    let name = |id: u64| {
        view.servers
            .iter()
            .find(|s| s.id == id.to_string())
            .map_or_else(|| id.to_string(), |s| s.name.clone())
    };
    let me = view
        .servers
        .iter()
        .find(|s| s.me)
        .and_then(|s| s.id.parse::<u64>().ok());
    let now = innos::now();

    if let Some(rollout) = state.rollout.clone() {
        let up = view
            .servers
            .iter()
            .any(|s| s.id == rollout.node.to_string() && s.health == Health::Up);
        return advance(
            server,
            schedule,
            &rollout,
            reports.get(&rollout.node),
            up,
            me,
            &name(rollout.node),
        )
        .await;
    }
    if state.paused.is_some() {
        return Ok(());
    }

    for (id, report) in &reports {
        if report.state != "idle" {
            continue;
        }
        if let Some(wanted) = wants(report, schedule, now, state.now)
            && wanted.install
            && !wanted.disruptive
        {
            ask(
                server,
                *id,
                "POST",
                "/api/system/packages/apply",
                Some(json!(wanted.choice)),
            )
            .await
            .map_err(|e| format!("Couldn't update {}: {e}", name(*id)))?;
        }
    }

    let mut candidates: Vec<(u64, Wanted)> = reports
        .iter()
        .filter(|(_, report)| report.state == "idle")
        .filter_map(|(id, report)| Some((*id, wants(report, schedule, now, state.now)?)))
        .filter(|(id, wanted)| {
            (wanted.disruptive || wanted.restart)
                && (state.now
                    || wanted.choice.fix
                    || state
                        .outcomes
                        .get(id)
                        .is_none_or(|o| now.saturating_sub(o.at) > DAILY))
        })
        .collect();
    if candidates.is_empty() {
        if state.now {
            server
                .cluster
                .maintenance_change(MaintenanceChange::Now(false))
                .await
                .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    let resting = state
        .outcomes
        .values()
        .any(|o| now.saturating_sub(o.at) < REST);
    let everyone_up = view.servers.iter().all(|s| s.health == Health::Up);
    if resting || !everyone_up {
        return Ok(());
    }
    if let Some(current) = run::current(server).await.map_err(|e| e.to_string())?
        && !(current.plan.steps.is_empty() && current.world.rolling.is_empty())
    {
        return Ok(());
    }
    candidates.sort_by_key(|(id, _)| Some(*id) == me);
    let (node, wanted) = candidates[0];
    if Some(node) == me {
        tracing::info!("handing over the cluster to update this server");
        return server.cluster.step_down().await.map_err(|e| e.to_string());
    }
    tracing::info!(server = name(node), "taking a server out to update it");
    server
        .cluster
        .maintenance_change(MaintenanceChange::Start(Rollout {
            node,
            stage: Stage::Draining,
            since: now,
            started: now,
            booted_at: reports[&node].booted_at,
            choice: wanted.choice,
        }))
        .await
        .map_err(|e| e.to_string())
}

async fn advance(
    server: &Hosted,
    schedule: &UpdateSchedule,
    rollout: &Rollout,
    report: Option<&View>,
    up: bool,
    me: Option<u64>,
    name: &str,
) -> Result<(), String> {
    let node = rollout.node;
    let elapsed = innos::now().saturating_sub(rollout.since);
    let apply = || async {
        ask(
            server,
            node,
            "POST",
            "/api/system/packages/apply",
            Some(json!(rollout.choice)),
        )
        .await
    };
    match rollout.stage {
        Stage::Draining => {
            if Some(node) == me {
                return server.cluster.step_down().await.map_err(|e| e.to_string());
            }
            if let Some(current) = run::current(server).await.map_err(|e| e.to_string())? {
                for (service, writer) in &current.state.writers {
                    if writer.server != node {
                        continue;
                    }
                    let other = holders(&current.world, service)
                        .into_iter()
                        .find(|s| s.id != node && s.up)
                        .map(|s| s.id);
                    if let Some(other) = other
                        && let Err(error) = run::switch_writer(server, service, other).await
                    {
                        tracing::warn!(%error, service, "moving writes off a server before updating it");
                    }
                }
                let busy = current
                    .spec
                    .services
                    .iter()
                    .filter(|(_, spec)| !spec.every)
                    .any(|(service, _)| holders(&current.world, service).iter().any(|s| s.id == node));
                if busy && elapsed < DRAIN_LIMIT {
                    return Ok(());
                }
            }
            apply()
                .await
                .map_err(|e| format!("Couldn't start updating {name}: {e}"))?;
            stage(server, node, Stage::Updating).await
        }
        Stage::Updating => {
            let finished = report.and_then(|r| {
                r.result
                    .as_ref()
                    .filter(|o| o.at >= rollout.since && r.state == "idle")
            });
            match (finished, report) {
                (Some(outcome), _) if !outcome.ok => {
                    finish(
                        server,
                        node,
                        false,
                        format!("Updating {name} failed. {}", outcome.text),
                    )
                    .await
                }
                (Some(_), Some(report)) => {
                    let reboot = report.pending.as_ref().is_some_and(|p| p.reboot);
                    if reboot && schedule.reboot {
                        ask(server, node, "POST", "/api/system/packages/reboot", None)
                            .await
                            .map_err(|e| format!("Couldn't restart {name}: {e}"))?;
                        stage(server, node, Stage::Restarting).await
                    } else if reboot {
                        finish(
                            server,
                            node,
                            true,
                            "Updated. It needs a restart to finish.".into(),
                        )
                        .await
                    } else {
                        finish(server, node, true, "Updated".into()).await
                    }
                }
                _ if elapsed > UPDATE_LIMIT => {
                    finish(
                        server,
                        node,
                        false,
                        format!("Updating {name} took too long."),
                    )
                    .await
                }
                (_, Some(report)) if report.state == "idle" && elapsed > RESEND_AFTER => {
                    apply().await.map(drop).map_err(|e| e.to_string())
                }
                _ => Ok(()),
            }
        }
        Stage::Restarting => {
            let back = up && report.is_some_and(|r| r.booted_at > rollout.booted_at + 60);
            if back {
                finish(server, node, true, "Updated and restarted".into()).await
            } else if elapsed > RESTART_LIMIT {
                finish(
                    server,
                    node,
                    false,
                    format!("{name} didn't come back within 20 minutes of restarting."),
                )
                .await
            } else {
                Ok(())
            }
        }
    }
}

pub async fn set_schedule(server: &Hosted, schedule: UpdateSchedule) -> Result<Value> {
    if schedule.hour > 23
        || schedule.days > 0x7f
        || schedule.wait_days > 30
        || schedule.rolling_wait_days > 30
    {
        return Err(AppError::Api(
            axum::http::StatusCode::BAD_REQUEST,
            "invalid_schedule",
        ));
    }
    server.packages.set_schedule(schedule).await?;
    overview(server).await
}

pub async fn overview(server: &Hosted) -> Result<Value> {
    let schedule = server.packages.schedule().await?;
    let view = if server.cluster.in_cluster() {
        server.cluster.view().await?
    } else {
        None
    };
    let Some(view) = view else {
        return Ok(json!({
            "schedule": schedule,
            "cluster": false,
            "servers": [{
                "id": null,
                "name": crate::cluster::host_name(),
                "me": true,
                "up": true,
                "report": server.packages.view(),
            }],
            "rollout": null,
            "paused": null,
            "now": server.packages.now.load(Ordering::Relaxed),
            "in_window": open_now(&schedule, innos::now()),
        }));
    };
    let state = server.cluster.maintenance_state().await.unwrap_or_default();
    let reports = reports(server, &view.servers).await;
    let servers: Vec<Value> = view
        .servers
        .iter()
        .map(|s| {
            let id = s.id.parse::<u64>().ok();
            json!({
                "id": s.id,
                "name": s.name,
                "me": s.me,
                "up": s.health == Health::Up,
                "report": id.and_then(|id| reports.get(&id)),
                "outcome": id.and_then(|id| state.outcomes.get(&id)),
            })
        })
        .collect();
    Ok(json!({
        "schedule": schedule,
        "cluster": true,
        "servers": servers,
        "rollout": state.rollout.as_ref().map(|r| json!({
            "server": r.node.to_string(),
            "stage": r.stage,
            "since": r.since,
            "started": r.started,
        })),
        "paused": state.paused,
        "now": state.now,
        "in_window": open_now(&schedule, innos::now()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages::{Package, Pending};

    const TUESDAY_5AM: u64 = 75 * DAY + 5 * 3600;

    fn view(packages: &[(&str, u64)], reboot: bool, result_at: Option<u64>) -> View {
        View {
            supported: true,
            distro: Some("Debian".into()),
            manager: None,
            state: "idle".into(),
            pending: Some(Pending {
                packages: packages
                    .iter()
                    .map(|(name, seen_at)| Package {
                        name: (*name).into(),
                        from: None,
                        to: "2".into(),
                        security: *name != "vim",
                        seen_at: *seen_at,
                        blocked: None,
                    })
                    .collect(),
                security_known: true,
                reboot,
                ..Pending::default()
            }),
            result: result_at.map(|at| Outcome {
                at,
                ok: true,
                text: "Updated".into(),
            }),
            error: None,
            booted_at: 0,
            blocklist: None,
        }
    }

    fn summary(wanted: Option<Wanted>) -> Option<(bool, bool, bool)> {
        wanted.map(|w| (w.install, w.disruptive, w.restart))
    }

    #[test]
    fn the_window_wraps_past_midnight() {
        let at = |hour: u64| 86_400 * 100 + hour * 3600 + 120;
        assert!(in_window(4, at(4)));
        assert!(in_window(4, at(6)));
        assert!(!in_window(4, at(7)));
        assert!(!in_window(4, at(3)));
        assert!(in_window(23, at(0)));
        assert!(in_window(23, at(1)));
        assert!(!in_window(23, at(2)));
    }

    #[test]
    fn the_week_starts_on_monday_and_follows_the_window() {
        let schedule = UpdateSchedule::default();
        assert!(scheduled_day(&schedule, TUESDAY_5AM));
        assert!(!scheduled_day(&schedule, TUESDAY_5AM + DAY));
        let late = UpdateSchedule {
            hour: 23,
            ..schedule
        };
        assert!(scheduled_day(&late, 5 * DAY + 23 * 3600));
        assert!(scheduled_day(&late, 6 * DAY + 3600));
        assert!(!scheduled_day(&late, 4 * DAY + 23 * 3600));
    }

    #[test]
    fn updates_wait_for_the_scheduled_day_and_their_waiting_period() {
        let schedule = UpdateSchedule {
            security_only: true,
            security_daily: false,
            ..UpdateSchedule::default()
        };
        let now = TUESDAY_5AM;
        let old = now - 3 * DAY;
        assert_eq!(
            summary(wants(
                &view(&[("openssl", old)], false, None),
                &schedule,
                now,
                false
            )),
            Some((true, false, false))
        );
        assert_eq!(
            summary(wants(
                &view(&[("openssl", now - DAY)], false, None),
                &schedule,
                now,
                false
            )),
            Some((false, false, false))
        );
        assert_eq!(
            summary(wants(
                &view(&[("libc6", old)], false, None),
                &schedule,
                now,
                false
            )),
            Some((true, true, false))
        );
        assert_eq!(
            summary(wants(
                &view(&[("vim", old)], false, None),
                &schedule,
                now,
                false
            )),
            Some((false, false, false))
        );
        assert_eq!(
            summary(wants(
                &view(&[("openssl", old)], false, None),
                &schedule,
                now + DAY,
                false
            )),
            None
        );
        assert_eq!(
            summary(wants(
                &view(&[("openssl", old)], false, None),
                &schedule,
                now + 6 * 3600,
                false
            )),
            None
        );
        let daily = UpdateSchedule {
            security_daily: true,
            security_only: false,
            ..schedule
        };
        let wanted = wants(
            &view(&[("openssl", old)], false, None),
            &daily,
            now + DAY,
            false,
        )
        .unwrap();
        assert!(wanted.install && wanted.choice.security_only);
        let off = UpdateSchedule {
            enabled: false,
            ..schedule
        };
        assert_eq!(
            wants(&view(&[("openssl", old)], false, None), &off, now, false),
            None
        );
        let urgent = wants(
            &view(&[("openssl", now)], false, None),
            &off,
            now + 3600 * 9,
            true,
        )
        .unwrap();
        assert!(urgent.install);
        assert_eq!(urgent.choice.ready_before, None);
        let no_restarts = UpdateSchedule {
            reboot: false,
            ..schedule
        };
        assert_eq!(
            summary(wants(&view(&[], true, None), &schedule, now, false)),
            Some((false, false, true))
        );
        assert_eq!(
            summary(wants(&view(&[], true, None), &no_restarts, now, false)),
            Some((false, false, false))
        );
    }

    #[test]
    fn a_server_isnt_updated_over_and_over() {
        let schedule = UpdateSchedule::default();
        let now = TUESDAY_5AM;
        let old = now - 3 * DAY;
        let recent = view(&[("openssl", old)], false, Some(now - 60));
        assert!(!wants(&recent, &schedule, now, false).unwrap().install);
        assert!(wants(&recent, &schedule, now, true).unwrap().install);
        let earlier = view(&[("openssl", old)], false, Some(now - CHECK_EVERY));
        assert!(wants(&earlier, &schedule, now, false).unwrap().install);
    }

    #[test]
    fn rolling_systems_wait_longer_and_fixes_go_in_straight_away() {
        let schedule = UpdateSchedule::default();
        let now = TUESDAY_5AM;
        let mut rolling = view(&[("openssl", now - 3 * DAY)], false, None);
        rolling.pending.as_mut().unwrap().rolling = true;
        assert!(!wants(&rolling, &schedule, now, false).unwrap().install);
        rolling.pending.as_mut().unwrap().packages[0].seen_at = now - 8 * DAY;
        assert!(wants(&rolling, &schedule, now, false).unwrap().install);
        assert_eq!(wants(&rolling, &schedule, now + DAY, false), None);

        let mut flagged = view(&[("openssl", now), ("vim", now)], true, Some(now - 3600));
        flagged.pending.as_mut().unwrap().flagged = vec![crate::packages::Flag {
            name: "openssl".into(),
            version: "1".into(),
            id: "openssl".into(),
            about: "Bad".into(),
        }];
        let later = now + 9 * 3600;
        let wanted = wants(&flagged, &schedule, later, false).unwrap();
        assert!(wanted.choice.fix && wanted.install && !wanted.restart);
        assert_eq!(
            flagged
                .pending
                .as_ref()
                .unwrap()
                .chosen(wanted.choice)
                .len(),
            1
        );
        let recent = view(&[("openssl", now)], false, Some(later - 60));
        let mut recent = recent;
        recent.pending.as_mut().unwrap().flagged =
            flagged.pending.as_ref().unwrap().flagged.clone();
        assert!(!wants(&recent, &schedule, later, false).unwrap().install);
        let off = UpdateSchedule {
            enabled: false,
            ..schedule
        };
        assert_eq!(wants(&flagged, &off, later, false), None);
    }
}
