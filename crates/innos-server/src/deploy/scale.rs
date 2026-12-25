use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::node::Hosted;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    ServiceSpec, Scale,
    plan::{World, holders},
    run::{Current, ask},
};
use crate::{cluster::DeployChange};
use innos::error::Result;

const UP_AFTER: Duration = Duration::from_secs(60);
const DOWN_AFTER: Duration = Duration::from_secs(5 * 60);
const TOLERANCE: f64 = 0.1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Usage {
    pub cpu: f64,
    pub memory: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requests: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metric: Option<f64>,
}

/// What one server knows about a service: the requests it passed on in a second, and what each copy there reports.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Load {
    pub requests: f64,
    pub metric: Vec<Option<f64>>,
    #[serde(default)]
    pub failed: f64,
    /// Seconds since anything went through that server to the service.
    #[serde(default)]
    pub quiet: Option<u64>,
}

/// Seconds since anything used a service, or nothing if one of the servers doesn't say.
fn quiet(loads: &[Load]) -> Option<u64> {
    let quiet: Option<Vec<u64>> = loads.iter().map(|load| load.quiet).collect();
    quiet?.into_iter().min()
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Totals {
    requests: Option<f64>,
    metric: Option<f64>,
}

fn totals(scale: &Scale, loads: &[Load]) -> Option<Totals> {
    let requests = scale.requests.map(|_| loads.iter().map(|l| l.requests).sum());
    let mut said = loads.iter().flat_map(|l| l.metric.iter().copied());
    let metric = match &scale.metric {
        None => None,
        Some(metric) if metric.shared => Some(said.flatten().reduce(f64::max)?),
        Some(_) => Some(said.try_fold(None, |sum, one| Some(Some(sum.unwrap_or(0.0) + one?)))??),
    };
    Some(Totals { requests, metric })
}

#[derive(Clone, Debug, Serialize)]
pub struct Scaled {
    pub from: u16,
    pub to: u16,
    pub at: u64,
    pub usage: Usage,
}

struct Track {
    since: Instant,
    seen: VecDeque<(Instant, u16)>,
}

#[derive(Default)]
pub struct Scaler {
    tracks: Mutex<BTreeMap<String, Track>>,
    last: Mutex<BTreeMap<String, Scaled>>,
    /// Since when this server has seen a service that sleeps running.
    awake: Mutex<BTreeMap<String, Instant>>,
}

impl Scaler {
    pub fn last(&self) -> BTreeMap<String, Scaled> {
        self.last.lock().unwrap().clone()
    }

    fn note(&self, service: &str, at: Instant, wanted: u16, current: u16) -> Option<u16> {
        let mut tracks = self.tracks.lock().unwrap();
        let track = tracks.entry(service.to_owned()).or_insert_with(|| Track {
            since: at,
            seen: VecDeque::new(),
        });
        track.seen.push_back((at, wanted));
        while track
            .seen
            .front()
            .is_some_and(|(seen, _)| at.duration_since(*seen) > DOWN_AFTER)
        {
            track.seen.pop_front();
        }
        let to = settle(track, at, current);
        if to.is_some() {
            tracks.remove(service);
        }
        to
    }

    fn forget(&self, service: &str) {
        self.tracks.lock().unwrap().remove(service);
        self.awake.lock().unwrap().remove(service);
    }

    /// A copy that just started gets the whole time to be used.
    fn may_sleep(&self, service: &str, now: Instant, idle: Duration, quiet: Option<u64>) -> bool {
        let since = *self.awake.lock().unwrap().entry(service.to_owned()).or_insert(now);
        now.duration_since(since) >= idle && quiet.is_some_and(|quiet| quiet >= idle.as_secs())
    }
}

fn settle(track: &Track, at: Instant, current: u16) -> Option<u16> {
    let lasted = at.duration_since(track.since);
    let within = |window: Duration| {
        track
            .seen
            .iter()
            .filter(move |(seen, _)| at.duration_since(*seen) <= window)
            .map(|(_, wanted)| *wanted)
    };
    if lasted >= UP_AFTER
        && let Some(up) = within(UP_AFTER).min()
        && up > current
    {
        return Some(up);
    }
    if lasted >= DOWN_AFTER
        && let Some(down) = within(DOWN_AFTER).max()
        && down < current
    {
        return Some(down);
    }
    None
}

fn wanted(scale: &Scale, current: u16, usage: &[Usage], totals: Totals) -> u16 {
    if usage.is_empty() {
        return current;
    }
    let running = usage.len() as f64;
    let mut wanted = None;
    let share = |percent: Option<u8>| Some(f64::from(percent?) / 100.0);
    for (target, total) in [
        (share(scale.cpu), Some(usage.iter().map(|u| u.cpu).sum())),
        (share(scale.memory), Some(usage.iter().map(|u| u.memory).sum())),
        (scale.requests.map(f64::from), totals.requests),
        (scale.metric.as_ref().map(|m| f64::from(m.target)), totals.metric),
    ] {
        let (Some(target), Some(total)) = (target, total) else {
            continue;
        };
        let total: f64 = total;
        let ratio = total / running / target;
        let copies = if (ratio - 1.0).abs() <= TOLERANCE {
            current
        } else {
            (total / target - 1e-9)
                .ceil()
                .clamp(0.0, f64::from(u16::MAX)) as u16
        };
        wanted = Some(wanted.map_or(copies, |w: u16| w.max(copies)));
    }
    wanted.unwrap_or(current).clamp(scale.min.max(1), scale.max)
}

fn usage_of(service: &ServiceSpec, measured: &Value) -> Option<Vec<Usage>> {
    let containers: Vec<&Value> = measured
        .as_array()?
        .iter()
        .filter(|c| c["state"] == "running" && c["beside"].is_null())
        .collect();
    if containers.is_empty() {
        return None;
    }
    let cores = service
        .container()
        .and_then(|c| c.cpus)
        .filter(|cpus| *cpus > 0.0)
        .unwrap_or(1.0);
    containers
        .into_iter()
        .map(|container| {
            let limit = service
                .container()
                .and_then(|c| c.memory)
                .map(|m| m as f64)
                .or_else(|| container["memory_limit"].as_f64())
                .filter(|limit| *limit > 0.0)?;
            Some(Usage {
                cpu: container["cpu_percent"].as_f64()? / 100.0 / cores,
                memory: container["memory_bytes"].as_f64()? / limit,
                ..Default::default()
            })
        })
        .collect()
}

fn room(name: &str, service: &ServiceSpec, world: &World) -> u16 {
    let fits = world.servers.iter().filter(|s| {
        s.up && !s.draining && service.on.allows(s) && world.suits(name, s)
    });
    u16::try_from(fits.count()).unwrap_or(u16::MAX)
}

pub(super) async fn loads(server: &Hosted, now: &Current, service: &str, within: u64) -> Option<Vec<Load>> {
    let path = format!("/api/services/{service}/load?within={within}");
    let up = now.world.servers.iter().filter(|s| s.up);
    let asked = up.map(|s| ask(server, s.id, &path));
    futures_util::future::join_all(asked)
        .await
        .into_iter()
        .map(|load| serde_json::from_value(load.ok()?).ok())
        .collect()
}

pub async fn adjust(server: &Hosted, now: &Current) -> Result<()> {
    let scaler = &server.deployer.scaler;
    for service in now.state.scaled.keys() {
        if now.spec.services.get(service).is_none_or(|a| a.scale.is_none()) {
            scaler.forget(service);
            server
                .cluster
                .deploy_change(DeployChange::Scale {
                    service: service.clone(),
                    copies: None,
                })
                .await?;
        }
    }
    let growing = now.spec.servers.is_some();
    for (service, spec) in &now.spec.services {
        let Some(scale) = &spec.scale else {
            continue;
        };
        if now.world.rolling.contains_key(service) || now.plan.steps.iter().any(|s| s.service() == service) {
            continue;
        }
        if spec.copies == 0 {
            scaler.forget(service);
            continue;
        }
        let running: Vec<u64> = holders(&now.world, service)
            .into_iter()
            .filter(|s| s.up && now.world.listed.contains(&s.id))
            .map(|s| s.id)
            .collect();
        if running.is_empty() {
            continue;
        }
        let loads = match scale.idle.is_some() || scale.requests.is_some() || scale.metric.is_some() {
            true => loads(server, now, service, 60).await,
            false => None,
        };
        if let Some(idle) = scale.idle {
            let quiet = loads.as_deref().and_then(quiet);
            if scaler.may_sleep(service, Instant::now(), Duration::from_secs(idle), quiet) {
                tracing::info!(service, "nothing uses this service, so it stops until something does");
                let sleep = DeployChange::Scale { service: service.clone(), copies: Some(0) };
                server.cluster.deploy_change(sleep).await?;
                let slept = Scaled { from: spec.copies, to: 0, at: innos::now(), usage: Usage::default() };
                scaler.last.lock().unwrap().insert(service.clone(), slept);
                scaler.forget(service);
                continue;
            }
        }
        let path = format!("/api/services/{service}/stats");
        let measured =
            futures_util::future::join_all(running.iter().map(|id| ask(server, *id, &path))).await;
        let usage: Option<Vec<Vec<Usage>>> = measured
            .iter()
            .map(|m| m.as_ref().ok().and_then(|m| usage_of(spec, m)))
            .collect();
        let Some(usage) = usage.map(|copies| copies.concat()) else {
            continue;
        };
        let totals = if scale.requests.is_some() || scale.metric.is_some() {
            let Some(totals) = loads.and_then(|loads| totals(scale, &loads)) else {
                continue;
            };
            totals
        } else {
            Totals::default()
        };
        let current = spec.copies;
        let mut target = wanted(scale, current, &usage, totals);
        if !growing && !(now.world.stacks && spec.stacks()) {
            target = target.min(room(service, spec, &now.world).max(scale.min.max(1)));
        }
        let Some(to) = scaler.note(service, Instant::now(), target, current) else {
            continue;
        };
        let copies = usage.len() as f64;
        let average = Usage {
            cpu: usage.iter().map(|u| u.cpu).sum::<f64>() / copies,
            memory: usage.iter().map(|u| u.memory).sum::<f64>() / copies,
            requests: totals.requests.map(|total| total / copies),
            metric: totals.metric.map(|total| total / copies),
        };
        tracing::info!(service, from = current, to, cpu = average.cpu, "scaling");
        server
            .cluster
            .deploy_change(DeployChange::Scale {
                service: service.clone(),
                copies: Some(to),
            })
            .await?;
        scaler.last.lock().unwrap().insert(
            service.clone(),
            Scaled {
                from: current,
                to,
                at: innos::now(),
                usage: average,
            },
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scale(min: u16, max: u16) -> Scale {
        Scale {
            min,
            max,
            cpu: Some(70),
            ..Default::default()
        }
    }

    fn busy(cpu: f64, copies: usize) -> Vec<Usage> {
        vec![Usage { cpu, memory: 0.1, ..Default::default() }; copies]
    }

    fn want(scale: &Scale, current: u16, usage: &[Usage]) -> u16 {
        wanted(scale, current, usage, Totals::default())
    }

    #[test]
    fn sleeps_once_nobody_used_it_for_long_enough() {
        let on = |quiet| Load { quiet, ..Default::default() };
        assert_eq!(quiet(&[on(Some(90)), on(Some(20))]), Some(20));
        assert_eq!(quiet(&[on(Some(90)), on(None)]), None);
        let scaler = Scaler::default();
        let (start, idle) = (Instant::now(), Duration::from_secs(60));
        assert!(!scaler.may_sleep("web", start, idle, Some(5000)), "it only just started");
        assert!(!scaler.may_sleep("web", start + idle, idle, Some(59)));
        assert!(!scaler.may_sleep("web", start + idle, idle, None));
        assert!(scaler.may_sleep("web", start + idle, idle, Some(60)));
        scaler.forget("web");
        assert!(!scaler.may_sleep("web", start + idle * 2, idle, Some(60)), "it was woken");
        assert_eq!(want(&scale(0, 5), 1, &busy(0.0, 1)), 1, "quiet copies alone never stop the last one");
    }

    #[test]
    fn follows_requests_and_reported_numbers() {
        let metric = |shared| crate::deploy::gauge::Gauge {
            path: "/metrics".into(),
            port: 80,
            name: "queue_depth".into(),
            target: 50,
            shared,
        };
        let on = |requests, metric: &[Option<f64>]| Load { requests, metric: metric.to_vec(), ..Default::default() };
        let count = |scale: &Scale, loads: &[Load]| {
            Some(wanted(scale, 2, &busy(0.0, 2), totals(scale, loads)?))
        };

        let requests = Scale { cpu: None, requests: Some(100), ..scale(1, 10) };
        assert_eq!(count(&requests, &[on(300.0, &[]), on(150.0, &[])]), Some(5));
        assert_eq!(count(&requests, &[on(0.0, &[])]), Some(1));

        let own = Scale { cpu: None, metric: Some(metric(false)), ..scale(1, 10) };
        assert_eq!(count(&own, &[on(0.0, &[Some(120.0)]), on(0.0, &[Some(80.0)])]), Some(4));
        assert_eq!(count(&own, &[on(0.0, &[Some(120.0)]), on(0.0, &[None])]), None);
        assert_eq!(count(&own, &[on(0.0, &[])]), None);

        let shared = Scale { cpu: None, metric: Some(metric(true)), ..scale(1, 10) };
        assert_eq!(count(&shared, &[on(0.0, &[Some(150.0)]), on(0.0, &[Some(150.0), None])]), Some(3));
        assert_eq!(count(&shared, &[on(0.0, &[None])]), None);
    }

    #[test]
    fn adds_copies_in_proportion_to_load() {
        assert_eq!(want(&scale(1, 10), 2, &busy(1.4, 2)), 4);
        assert_eq!(want(&scale(1, 10), 2, &busy(0.2, 2)), 1);
        assert_eq!(want(&scale(1, 3), 2, &busy(2.0, 2)), 3);
        assert_eq!(want(&scale(2, 10), 3, &busy(0.01, 3)), 2);
    }

    #[test]
    fn measures_each_copy_on_a_server() {
        let spec = crate::deploy::parse_toml(
            "[services.web]\nimage = \"web\"\ncpus = 0.5\nmemory = \"10m\"\ncopies = { max = 4 }",
        );
        let spec = spec.unwrap().services["web"].clone();
        let copy = |cpu: f64| {
            serde_json::json!({ "state": "running", "cpu_percent": cpu, "memory_bytes": 5 * 1024 * 1024 })
        };
        let gone = serde_json::json!({ "state": "exited" });
        let usage = usage_of(&spec, &serde_json::json!([copy(50.0), copy(25.0), gone])).unwrap();
        let cpu: Vec<f64> = usage.iter().map(|u| u.cpu).collect();
        assert_eq!(cpu, [1.0, 0.5]);
        assert!(usage.iter().all(|u| u.memory == 0.5));
        assert!(usage_of(&spec, &serde_json::json!([])).is_none());
    }

    #[test]
    fn leaves_copies_alone_near_the_target() {
        assert_eq!(want(&scale(1, 10), 3, &busy(0.74, 3)), 3);
        assert_eq!(want(&scale(1, 10), 3, &busy(0.66, 3)), 3);
        assert_eq!(want(&scale(1, 10), 3, &[]), 3);
    }

    #[test]
    fn follows_whichever_target_is_furthest_over() {
        let both = Scale {
            memory: Some(50),
            ..scale(1, 10)
        };
        let usage = vec![
            Usage {
                cpu: 0.1,
                memory: 0.9,
                ..Default::default()
            };
            2
        ];
        assert_eq!(want(&both, 2, &usage), 4);
    }

    #[test]
    fn scales_up_after_a_minute_and_down_after_five() {
        let scaler = Scaler::default();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        assert_eq!(scaler.note("web", at(0), 4, 2), None);
        assert_eq!(scaler.note("web", at(30), 5, 2), None);
        assert_eq!(scaler.note("web", at(60), 6, 2), Some(4));
        for s in (0..300).step_by(15) {
            assert_eq!(scaler.note("web", at(100 + s), 1, 4), None);
        }
        assert_eq!(scaler.note("web", at(400), 2, 4), Some(2));
    }

    #[test]
    fn a_brief_drop_does_not_scale_down() {
        let scaler = Scaler::default();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        for s in (0..=300).step_by(15) {
            let wanted = if s == 150 { 4 } else { 1 };
            assert_eq!(scaler.note("web", at(s), wanted, 4), None);
        }
        assert_eq!(scaler.note("web", at(465), 1, 4), Some(1));
    }
}
