use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::node::Hosted;
use serde::Serialize;
use serde_json::Value;

use super::{
    ServiceSpec, Scale,
    plan::{Server as Member, holders},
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
}

#[derive(Clone, Debug, Serialize)]
pub struct Scaled {
    pub from: u8,
    pub to: u8,
    pub at: u64,
    pub usage: Usage,
}

struct Track {
    since: Instant,
    seen: VecDeque<(Instant, u8)>,
}

#[derive(Default)]
pub struct Scaler {
    tracks: Mutex<BTreeMap<String, Track>>,
    last: Mutex<BTreeMap<String, Scaled>>,
}

impl Scaler {
    pub fn last(&self) -> BTreeMap<String, Scaled> {
        self.last.lock().unwrap().clone()
    }

    fn note(&self, service: &str, at: Instant, wanted: u8, current: u8) -> Option<u8> {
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
    }
}

fn settle(track: &Track, at: Instant, current: u8) -> Option<u8> {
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

pub fn wanted(scale: &Scale, current: u8, usage: &[Usage]) -> u8 {
    if usage.is_empty() {
        return current;
    }
    let running = usage.len() as f64;
    let mut wanted = None;
    for (target, total) in [
        (scale.cpu, usage.iter().map(|u| u.cpu).sum::<f64>()),
        (scale.memory, usage.iter().map(|u| u.memory).sum::<f64>()),
    ] {
        let Some(target) = target else {
            continue;
        };
        let target = f64::from(target) / 100.0;
        let ratio = total / running / target;
        let copies = if (ratio - 1.0).abs() <= TOLERANCE {
            current
        } else {
            (total / target - 1e-9)
                .ceil()
                .clamp(0.0, f64::from(u8::MAX)) as u8
        };
        wanted = Some(wanted.map_or(copies, |w: u8| w.max(copies)));
    }
    wanted.unwrap_or(current).clamp(scale.min, scale.max)
}

fn usage_of(service: &ServiceSpec, measured: &Value) -> Option<Vec<Usage>> {
    let containers: Vec<&Value> = measured
        .as_array()?
        .iter()
        .filter(|c| c["state"] == "running")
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
            })
        })
        .collect()
}

fn room(service: &ServiceSpec, servers: &[Member]) -> u8 {
    let fits = servers.iter().filter(|s| {
        s.up && !s.draining && service.on.allows(s)
    });
    u8::try_from(fits.count()).unwrap_or(u8::MAX)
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
        let Some(scale) = spec.scale else {
            continue;
        };
        if now.world.rolling.contains_key(service) || now.plan.steps.iter().any(|s| s.service() == service) {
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
        let current = spec.copies;
        let mut target = wanted(&scale, current, &usage);
        if !growing && !(now.world.stacks && spec.stacks()) {
            target = target.min(room(spec, &now.world.servers).max(scale.min));
        }
        let Some(to) = scaler.note(service, Instant::now(), target, current) else {
            continue;
        };
        let total = usage.iter().fold(Usage::default(), |sum, u| Usage {
            cpu: sum.cpu + u.cpu,
            memory: sum.memory + u.memory,
        });
        let average = Usage {
            cpu: total.cpu / usage.len() as f64,
            memory: total.memory / usage.len() as f64,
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

    fn scale(min: u8, max: u8) -> Scale {
        Scale {
            min,
            max,
            cpu: Some(70),
            memory: None,
        }
    }

    fn busy(cpu: f64, copies: usize) -> Vec<Usage> {
        vec![Usage { cpu, memory: 0.1 }; copies]
    }

    #[test]
    fn adds_copies_in_proportion_to_load() {
        assert_eq!(wanted(&scale(1, 10), 2, &busy(1.4, 2)), 4);
        assert_eq!(wanted(&scale(1, 10), 2, &busy(0.2, 2)), 1);
        assert_eq!(wanted(&scale(1, 3), 2, &busy(2.0, 2)), 3);
        assert_eq!(wanted(&scale(2, 10), 3, &busy(0.01, 3)), 2);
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
        assert_eq!(wanted(&scale(1, 10), 3, &busy(0.74, 3)), 3);
        assert_eq!(wanted(&scale(1, 10), 3, &busy(0.66, 3)), 3);
        assert_eq!(wanted(&scale(1, 10), 3, &[]), 3);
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
            };
            2
        ];
        assert_eq!(wanted(&both, 2, &usage), 4);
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
