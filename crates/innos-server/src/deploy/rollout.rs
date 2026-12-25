use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Container, Grant, Kind, ServiceSpec, Source, Spec, duration,
    plan::{holders, installed},
    run::{Current, deployed_commit, hex},
    scale::loads,
};
use crate::{
    alerts::{Raise, Severity},
    cluster::{DeployChange, DeployState},
    node::Hosted,
};
use innos::error::{AppError, Result};

const NEXT: &str = "-next";
const DEFAULT_STEPS: [u8; 2] = [10, 50];
const DEFAULT_WAIT: Duration = Duration::from_secs(5 * 60);
const MOST_STEPS: usize = 10;
const UNHEALTHY_FOR: Duration = Duration::from_secs(30);
const ENOUGH: f64 = 20.0;
const WORSE: f64 = 0.05;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rollout {
    pub steps: Vec<u8>,
    pub wait: Duration,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawRollout {
    steps: Option<Vec<u8>>,
    wait: Option<String>,
}

impl RawRollout {
    pub fn check(self, problem: &mut impl FnMut(&str)) -> Rollout {
        let steps = self.steps.unwrap_or(DEFAULT_STEPS.into());
        let rising = steps.windows(2).all(|pair| pair[0] < pair[1]);
        if !(1..=MOST_STEPS).contains(&steps.len()) || !rising || !steps.iter().all(|s| (1..100).contains(s)) {
            problem("Set rollout.steps to shares of visitors that go up, like [5, 25, 50], each between 1 and 99.");
        }
        let wait = match self.wait.as_deref().map(duration) {
            None => DEFAULT_WAIT,
            Some(Some(wait)) if (Duration::from_secs(30)..=Duration::from_secs(24 * 3600)).contains(&wait) => wait,
            Some(_) => {
                problem("Set rollout.wait to a time like \"5m\", between 30 seconds and a day.");
                DEFAULT_WAIT
            }
        };
        Rollout { steps, wait }
    }
}

pub fn next_name(service: &str) -> String {
    format!("{service}{NEXT}")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Trying,
    Finishing,
    Stopped,
}

/// `stable` stays text, so a server that doesn't know a newer setting can still read the cluster's state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub stable: String,
    #[serde(default)]
    pub next: Option<Next>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Next {
    pub id: String,
    pub step: usize,
    pub since: Option<u64>,
    pub phase: Phase,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Split {
    pub next: String,
    pub share: u8,
    pub live: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Applied {
    pub splits: BTreeMap<String, Split>,
    pub from: BTreeMap<String, String>,
    pub commits: BTreeMap<String, String>,
    pub versions: BTreeMap<String, (String, String)>,
}

#[derive(Serialize, Deserialize)]
struct Version {
    container: Container,
    secrets: Vec<String>,
    databases: BTreeMap<String, Grant>,
    commit: Option<String>,
}

fn version(service: &ServiceSpec, commit: Option<&str>) -> Option<String> {
    let container = service.container()?.clone();
    let commit = commit.filter(|_| container.from_repo()).map(str::to_owned);
    serde_json::to_string(&Version {
        container,
        secrets: service.secrets.clone(),
        databases: service.databases.clone(),
        commit,
    })
    .ok()
}

impl Kept {
    fn active(&self, id: &str) -> Option<&Next> {
        self.next
            .as_ref()
            .filter(|next| next.id == id && next.phase != Phase::Stopped)
    }

    pub fn running(&self) -> bool {
        self.next.as_ref().is_some_and(|next| next.phase != Phase::Stopped)
    }
}

fn copies(all: u16, share: u8) -> u16 {
    (u32::from(all) * u32::from(share)).div_ceil(100).max(1) as u16
}

impl Spec {
    pub fn has_rollouts(&self) -> bool {
        self.services.values().any(|s| s.rollout.is_some())
    }

    /// What should run right now: the version people already use, and the one that's being tried beside it.
    pub fn rolled(mut self, state: &DeployState, commit: Option<&str>) -> Self {
        let names: Vec<String> = self
            .services
            .iter()
            .filter(|(_, s)| s.rollout.is_some())
            .map(|(name, _)| name.clone())
            .collect();
        for name in names {
            self.roll(&name, state, commit);
        }
        self
    }

    fn roll(&mut self, name: &str, state: &DeployState, commit: Option<&str>) {
        let file = self.services[name].clone();
        let (Some(rollout), Some(wanted)) = (&file.rollout, version(&file, commit)) else {
            return;
        };
        let id = hex(&wanted);
        let mark = |id: String| (name.to_owned(), id);
        self.rollouts.versions.insert(name.to_owned(), mark(id.clone()));
        let Some(kept) = state.rollouts.get(name).filter(|kept| kept.stable != wanted) else {
            return;
        };
        let Ok(stable) = serde_json::from_str::<Version>(&kept.stable) else {
            return;
        };
        let active = kept.active(&id);
        if active.is_none_or(|next| next.phase != Phase::Finishing)
            && let Some(service) = self.services.get_mut(name)
        {
            service.source = Source::Container(Box::new(stable.container));
            service.secrets = stable.secrets;
            service.databases = stable.databases;
            self.rollouts.commits.extend(stable.commit.map(|commit| (name.to_owned(), commit)));
            self.rollouts.versions.insert(name.to_owned(), mark(hex(&kept.stable)));
        }
        let Some(active) = active else {
            return;
        };
        let next = next_name(name);
        let share = rollout.steps.get(active.step).or(rollout.steps.last()).copied().unwrap_or(0);
        let all = match &file.scale {
            Some(scale) => state.scaled.get(name).copied().unwrap_or(scale.min).clamp(scale.min, scale.max),
            None => file.copies,
        };
        self.services.insert(
            next.clone(),
            ServiceSpec {
                kind: Kind::Background,
                copies: copies(all, share),
                scale: None,
                domains: Vec::new(),
                public: Vec::new(),
                dns: None,
                dns_at: None,
                certificate: None,
                tunnel: None,
                rollout: None,
                visitors: None,
                ..file
            },
        );
        for service in self.services.values_mut() {
            if let Some(reachers) = &mut service.reached_by
                && reachers.contains(name)
            {
                reachers.insert(next.clone());
            }
        }
        for members in self.projects.values_mut() {
            if members.contains(name) {
                members.insert(next.clone());
            }
        }
        for job in self.jobs.values_mut() {
            if job.before.remove(name) {
                job.before.insert(next.clone());
            }
        }
        self.rollouts.versions.insert(next.clone(), mark(id));
        self.rollouts.from.insert(next.clone(), name.to_owned());
        self.rollouts.splits.insert(
            name.to_owned(),
            Split { next, share, live: active.since.is_some() },
        );
    }
}

impl Split {
    /// Growing the share keeps everyone who already got the new version on it.
    pub fn takes(&self, service: &str, visitor: std::net::IpAddr) -> bool {
        let digest = crate::visits::sha256(&format!("{service} {visitor}"));
        let place = u16::from_be_bytes([digest[0], digest[1]]) % 100;
        self.live && place < u16::from(self.share)
    }
}

#[derive(Debug, Default)]
struct Seen {
    ready: bool,
    settled: bool,
    broken: Option<String>,
}

fn advance(rollout: &Rollout, wanted: &str, kept: Option<&Kept>, seen: Seen, now: u64) -> Option<Kept> {
    let settled = |next| Some(Kept { stable: wanted.to_owned(), next });
    let Some(kept) = kept else {
        return settled(None);
    };
    if kept.stable == wanted {
        return kept.next.as_ref().and_then(|_| settled(None));
    }
    let changed = |next: Next| Some(Kept { stable: kept.stable.clone(), next: Some(next) });
    let id = hex(wanted);
    let Some(next) = kept.next.as_ref().filter(|next| next.id == id) else {
        return changed(Next { id, step: 0, since: None, phase: Phase::Trying, reason: None });
    };
    let next = next.clone();
    match (&next.phase, seen.broken, next.since) {
        (Phase::Stopped, ..) => None,
        (Phase::Trying, Some(reason), _) => {
            changed(Next { phase: Phase::Stopped, reason: Some(reason), ..next })
        }
        (Phase::Trying, None, None) => seen.ready.then(|| changed(Next { since: Some(now), ..next }))?,
        (Phase::Trying, None, Some(since)) => {
            if !seen.ready || now.saturating_sub(since) < rollout.wait.as_secs() {
                return None;
            }
            match next.step + 1 < rollout.steps.len() {
                true => changed(Next { step: next.step + 1, since: Some(now), ..next }),
                false => changed(Next { phase: Phase::Finishing, ..next }),
            }
        }
        (Phase::Finishing, ..) => seen.settled.then(|| settled(None))?,
    }
}

#[derive(Default)]
pub struct Watch(std::sync::Mutex<BTreeMap<String, Instant>>);

fn runs_well(now: &Current, service: &str) -> Option<bool> {
    let on: Vec<_> = holders(&now.world, service).into_iter().filter(|s| s.up).collect();
    if on.is_empty() {
        return None;
    }
    Some(on.iter().all(|s| {
        installed(&now.world, s.id, service).is_some_and(|a| a.status == "running")
    }))
}

fn quiet(now: &Current, service: &str) -> bool {
    !now.world.rolling.contains_key(service) && !now.plan.steps.iter().any(|s| s.service() == service)
}

/// The share of answers that were errors, once there are enough of them to say.
async fn failing(server: &Hosted, now: &Current, service: &str, within: u64) -> Option<f64> {
    let loads = loads(server, now, service, within).await?;
    let requests: f64 = loads.iter().map(|l| l.requests).sum();
    let failed: f64 = loads.iter().map(|l| l.failed).sum();
    (requests * 60.0 >= ENOUGH).then(|| failed / requests)
}

async fn look(server: &Hosted, now: &Current, service: &str, failure: Option<String>) -> Seen {
    let next = next_name(service);
    let well = runs_well(now, &next);
    let unhealthy = {
        let mut watch = server.deployer.watch.0.lock().unwrap();
        match well {
            Some(false) if quiet(now, &next) => {
                watch.entry(next.clone()).or_insert_with(Instant::now).elapsed() >= UNHEALTHY_FOR
            }
            _ => {
                watch.remove(&next);
                false
            }
        }
    };
    let mut broken = failure.or_else(|| unhealthy.then(|| "Its copies stopped passing their checks.".into()));
    let live = now.state.rollouts.get(service).and_then(|kept| kept.next.as_ref()?.since);
    if broken.is_none()
        && let Some(within) = live.map(|since| innos::now().saturating_sub(since))
        && let Some(new) = failing(server, now, &next, within).await
    {
        let old = failing(server, now, service, within).await.unwrap_or(0.0);
        if new > old + WORSE {
            broken = Some(format!(
                "{:.0}% of its answers were errors, against {:.0}% from the version before it.",
                new * 100.0,
                old * 100.0
            ));
        }
    }
    Seen {
        ready: well == Some(true) && quiet(now, &next),
        settled: runs_well(now, service) == Some(true) && quiet(now, service),
        broken,
    }
}

pub(super) fn stopped(state: &DeployState) -> Option<String> {
    state.rollouts.iter().find_map(|(service, kept)| {
        let next = kept.next.as_ref().filter(|next| next.phase == Phase::Stopped)?;
        let reason = next.reason.as_deref().unwrap_or_default();
        Some(format!("The new version of {service} was taken back. {reason}"))
    })
}

/// Moves each rollout along, and says whether anything changed.
pub(super) async fn keep(server: &Hosted, now: &Current, failures: &BTreeMap<String, String>) -> Result<bool> {
    let Some(spec) = server.cluster.deploy_file(&now.state) else {
        return Ok(false);
    };
    let mut moved = false;
    let commit = deployed_commit(&now.state);
    let mut wanted = BTreeSet::new();
    for (name, service) in &spec.services {
        let (Some(rollout), Some(version)) = (&service.rollout, version(service, commit)) else {
            continue;
        };
        wanted.insert(name.clone());
        let kept = now.state.rollouts.get(name);
        let seen = match kept.is_some_and(Kept::running) {
            true => look(server, now, name, failures.get(&next_name(name)).cloned()).await,
            false => Seen::default(),
        };
        let Some(next) = advance(rollout, &version, kept, seen, innos::now()) else {
            continue;
        };
        say(server, name, &next).await;
        change(server, name, kept.cloned(), Some(next)).await?;
        moved = true;
    }
    for (name, kept) in &now.state.rollouts {
        if !wanted.contains(name) {
            change(server, name, Some(kept.clone()), None).await?;
            moved = true;
        }
    }
    Ok(moved)
}

async fn change(server: &Hosted, service: &str, was: Option<Kept>, now: Option<Kept>) -> Result<()> {
    server
        .cluster
        .deploy_change(DeployChange::Rollout { service: service.to_owned(), was, now })
        .await?;
    innos::changes::emit(&["deploy"]);
    Ok(())
}

async fn say(server: &Hosted, service: &str, kept: &Kept) {
    let key = format!("cluster:rollout:{service}");
    let alerts = &server.services.alerts;
    let stopped = kept.next.as_ref().filter(|next| next.phase == Phase::Stopped);
    let done = match stopped {
        Some(next) => {
            let reason = next.reason.clone().unwrap_or_default();
            alerts
                .raise(Raise {
                    key,
                    kind: "rollout",
                    severity: Severity::Bad,
                    title: format!("The new version of {service} was taken back"),
                    text: format!("{reason} Everyone gets the version before it again."),
                    service: Some(service),
                    server: None,
                })
                .await
        }
        None => alerts.resolve(&key).await,
    };
    if let Err(error) = done {
        tracing::warn!(%error, service, "saying how a rollout went");
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Finish,
    Stop,
    Retry,
}

pub async fn act(server: &Hosted, service: &str, action: Action, by: &str) -> Result<()> {
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let refuse = || AppError::Api(axum::http::StatusCode::CONFLICT, "no_rollout");
    let kept = state.rollouts.get(service).cloned().ok_or_else(refuse)?;
    let next = kept.next.clone().ok_or_else(refuse)?;
    let next = match (action, &next.phase) {
        (Action::Finish, Phase::Trying) => Next { phase: Phase::Finishing, ..next },
        (Action::Stop, Phase::Trying | Phase::Finishing) => Next {
            phase: Phase::Stopped,
            reason: Some(format!("{by} stopped it.")),
            ..next
        },
        (Action::Retry, Phase::Stopped) => Next {
            step: 0,
            since: None,
            phase: Phase::Trying,
            reason: None,
            ..next
        },
        _ => return Err(refuse()),
    };
    let now = Kept { next: Some(next), ..kept.clone() };
    if !matches!(action, Action::Stop) {
        let _ = server.services.alerts.resolve(&format!("cluster:rollout:{service}")).await;
    }
    change(server, service, Some(kept), Some(now)).await
}

pub fn view(spec: &Spec, state: &DeployState, service: &str) -> Value {
    let rollout = spec.services.get(service).and_then(|s| s.rollout.as_ref());
    let next = state.rollouts.get(service).and_then(|kept| kept.next.as_ref());
    let (Some(rollout), Some(next)) = (rollout, next) else {
        return Value::Null;
    };
    let share = rollout.steps.get(next.step).or(rollout.steps.last());
    json!({
        "phase": next.phase,
        "step": next.step + 1,
        "steps": rollout.steps.len(),
        "share": share,
        "since": next.since,
        "wait": rollout.wait.as_secs(),
        "reason": next.reason,
        "next": next_name(service),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{parse_toml, reading::needs};

    fn shop(image: &str, extra: &str) -> Spec {
        parse_toml(&format!(
            "[databases.main]\nengine = \"postgres\"\n\
             [services.web]\nimage = \"{image}\"\nport = 80\ncopies = 5\ndomains = [\"example.com\"]\ndatabases = [\"main\"]\n\
             rollout = {{ steps = [10, 50], wait = \"5m\" }}\n{extra}\n\
             [services.api]\nimage = \"api\"\nbackground = true\nport = 80\nreached_by = [\"web\"]\n\
             [jobs.migrate]\nfrom = \"web\"\nbefore = [\"web\"]\ncommand = [\"migrate\"]"
        ))
        .unwrap()
    }

    fn image(spec: &Spec, name: &str) -> Option<String> {
        spec.services.get(name)?.container()?.image.clone()
    }

    fn state(kept: &Kept) -> DeployState {
        DeployState {
            rollouts: BTreeMap::from([("web".to_owned(), kept.clone())]),
            ..DeployState::default()
        }
    }

    #[test]
    fn a_new_version_is_tried_beside_the_old_one_and_then_replaces_it() {
        let (old, new) = (shop("web:1", ""), shop("web:2", ""));
        assert!(needs(&new).contains("rollout"));
        let rollout = new.services["web"].rollout.clone().unwrap();
        let wanted = version(&new.services["web"], None).unwrap();
        let first = advance(&rollout, &version(&old.services["web"], None).unwrap(), None, Seen::default(), 0).unwrap();
        assert_eq!(old.clone().rolled(&state(&first), None).services, old.services, "nothing changes until there's a new version");

        let waiting = new.clone().rolled(&state(&first), None);
        assert_eq!(image(&waiting, "web").as_deref(), Some("web:1"), "it waits for the leader");
        assert!(!waiting.services.contains_key("web-next"));

        let ready = || Seen { ready: true, ..Seen::default() };
        let step = |kept: &Kept, seen, now| advance(&rollout, &wanted, Some(kept), seen, now);
        let tried = step(&first, Seen::default(), 100).unwrap();
        let both = new.clone().rolled(&state(&tried), None);
        assert_eq!(image(&both, "web").as_deref(), Some("web:1"));
        assert_eq!(image(&both, "web-next").as_deref(), Some("web:2"));
        let next = &both.services["web-next"];
        assert!(next.domains.is_empty() && next.copies == 1 && next.kind == Kind::Background);
        assert!(!both.rollouts.splits["web"].live, "visitors wait until it runs");
        assert_eq!(both.services["api"].reached_by, Some(["web".to_owned(), "web-next".to_owned()].into()));
        assert_eq!(both.jobs["migrate"].before, ["web-next".to_owned()].into());
        assert_eq!(both.lookup("web-next").from, Some("web"), "it uses the service's own secrets");
        assert!(both.logins("main").contains_key("web-next"));

        assert_eq!(step(&tried, Seen::default(), 100), None);
        let live = step(&tried, ready(), 200).unwrap();
        assert!(new.clone().rolled(&state(&live), None).rollouts.splits["web"].live);
        assert_eq!(step(&live, ready(), 499), None);
        let half = step(&live, ready(), 500).unwrap();
        assert_eq!(new.clone().rolled(&state(&half), None).services["web-next"].copies, 3);
        assert_eq!(step(&half, Seen::default(), 5000), None, "it waits for every copy");
        let last = step(&half, ready(), 800).unwrap();
        let finishing = new.clone().rolled(&state(&last), None);
        assert_eq!(image(&finishing, "web").as_deref(), Some("web:2"));
        assert!(finishing.services.contains_key("web-next"), "it keeps its visitors until the others are done");
        assert_eq!(finishing.rollouts.versions["web"], both.rollouts.versions["web-next"], "a migration runs once");
        assert_eq!(step(&last, ready(), 900), None);
        let done = step(&last, Seen { settled: true, ..ready() }, 900).unwrap();
        assert_eq!(done, Kept { stable: wanted.clone(), next: None });
        assert_eq!(new.clone().rolled(&state(&done), None).services, new.services);
    }

    #[test]
    fn a_broken_version_is_taken_back_until_the_next_one() {
        let (old, new) = (shop("web:1", ""), shop("web:2", ""));
        let rollout = new.services["web"].rollout.clone().unwrap();
        let of = |spec: &Spec| version(&spec.services["web"], None).unwrap();
        let first = Kept { stable: of(&old), next: None };
        let tried = advance(&rollout, &of(&new), Some(&first), Seen::default(), 0).unwrap();
        let broken = Seen { broken: Some("It broke.".into()), ready: true, settled: false };
        let stopped = advance(&rollout, &of(&new), Some(&tried), broken, 10).unwrap();
        let back = new.clone().rolled(&state(&stopped), None);
        assert_eq!(image(&back, "web").as_deref(), Some("web:1"));
        assert!(!back.services.contains_key("web-next") && back.rollouts.splits.is_empty());
        assert_eq!(advance(&rollout, &of(&new), Some(&stopped), Seen::default(), 99), None);
        let fixed = advance(&rollout, &of(&shop("web:3", "")), Some(&stopped), Seen::default(), 99).unwrap();
        assert_eq!(fixed.next.unwrap().phase, Phase::Trying);
        let undone = advance(&rollout, &of(&old), Some(&stopped), Seen::default(), 99).unwrap();
        assert_eq!(undone, first);
        let grown = shop("web:2", "heal_after = \"1m\"");
        assert_eq!(grown.rolled(&state(&stopped), None).services["web"].heal_after, Some(Duration::from_secs(60)), "other settings apply at once");
    }

    #[test]
    fn a_visitor_stays_on_the_new_version_as_its_share_grows() {
        let split = |share| Split { next: "web-next".into(), share, live: true };
        let visitors: Vec<std::net::IpAddr> =
            (0..2000u16).map(|n| std::net::Ipv4Addr::new(10, 0, (n >> 8) as u8, n as u8).into()).collect();
        let on = |share| visitors.iter().filter(|v| split(share).takes("web", **v)).collect::<BTreeSet<_>>();
        assert!((60..140).contains(&on(5).len()), "{}", on(5).len());
        assert!(on(5).is_subset(&on(25)) && on(25).is_subset(&on(50)));
        assert!(!Split { live: false, ..split(99) }.takes("web", visitors[0]));
    }

    #[test]
    fn only_services_that_can_run_two_versions_roll_out() {
        let service = |extra: &str| format!("[services.web]\nimage = \"w\"\nport = 80\nrollout = {{}}\n{extra}");
        assert!(parse_toml(&service("domains = [\"example.com\"]")).is_ok());
        for wrong in [
            "",
            "domains = [\"example.com\"]\nvolumes = { data = \"/data\" }",
            "domains = [\"example.com\"]\nnumbered = true",
            "domains = [\"example.com\"]\ncopies = \"every\"",
            "domains = [\"example.com\"]\n[services.web-next]\nimage = \"x\"",
        ] {
            assert!(parse_toml(&service(wrong)).is_err(), "{wrong}");
        }
        for steps in ["[]", "[50, 25]", "[0]", "[100]"] {
            let source = service("domains = [\"example.com\"]").replace("{}", &format!("{{ steps = {steps} }}"));
            assert!(parse_toml(&source).is_err(), "{steps}");
        }
    }
}
