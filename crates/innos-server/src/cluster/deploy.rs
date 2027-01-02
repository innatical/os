use std::collections::{BTreeMap, BTreeSet};

use openraft::async_runtime::WatchReceiver;
use serde::{Deserialize, Serialize};

use super::{Cluster, Command, unix_now};
use crate::deploy::{
    Reading, Spec,
    disks::Disk,
    rollout::{Kept, next_name},
};
use innos::error::Result;

const QUORUM_FRESH: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeployState {
    pub deployed: Option<Deployed>,
    #[serde(default)]
    pub retired: BTreeSet<String>,
    #[serde(default)]
    pub placed: BTreeMap<String, BTreeSet<u64>>,
    #[serde(default)]
    pub git: Option<crate::deploy::git::Repo>,
    #[serde(default)]
    pub key: Option<DeployKey>,
    #[serde(default)]
    pub history: Vec<Release>,
    #[serde(default)]
    pub waiting: Option<Waiting>,
    #[serde(default)]
    pub skipped: Option<String>,
    #[serde(default)]
    pub held: bool,
    #[serde(default)]
    pub approve: bool,
    #[serde(default)]
    pub hurry: BTreeSet<String>,
    #[serde(default)]
    pub ports: BTreeMap<String, Vec<u16>>,
    #[serde(default)]
    pub writers: BTreeMap<String, Writer>,
    #[serde(default)]
    pub scaled: BTreeMap<String, u16>,
    #[serde(default)]
    pub numbers: BTreeMap<String, BTreeMap<u16, u64>>,
    #[serde(default)]
    pub jobs: BTreeMap<String, crate::deploy::jobs::JobState>,
    #[serde(default)]
    pub disks: BTreeMap<String, Disk>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rollouts: BTreeMap<String, Kept>,
    /// Whether each project has names of its own, also for projects that were removed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub naming: BTreeMap<String, bool>,
    /// The last event each webhook was sent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sent: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writer {
    pub server: u64,
    pub since: u64,
    pub took_over_from: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Urgent {
    release: Option<u64>,
    hurry: BTreeSet<String>,
    writers: BTreeMap<String, Writer>,
    rollouts: BTreeMap<String, Kept>,
    asleep: BTreeSet<String>,
}

pub const HISTORY: usize = 30;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub id: u64,
    pub at: u64,
    pub by: String,
    pub origin: Origin,
    pub title: String,
    pub author: Option<String>,
    pub changes: Vec<String>,
    pub status: ReleaseStatus,
    pub finished_at: Option<u64>,
    pub error: Option<String>,
    pub rollback_of: Option<u64>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<Commit>,
}

/// The commit in a project's own repository that a deploy came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub id: String,
    pub repository: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseStatus {
    Deploying,
    Done,
    Failed,
    Replaced,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct About {
    pub title: String,
    pub author: Option<String>,
    pub changes: Vec<String>,
    pub rollback_of: Option<u64>,
    pub hold: bool,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<Commit>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Waiting {
    pub commit: String,
    pub title: String,
    pub author: Option<String>,
    pub source: String,
    pub at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeployKey {
    pub private: String,
    pub public: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Origin {
    #[default]
    Editor,
    Upload {
        name: String,
    },
    Git {
        commit: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Deployed {
    pub source: String,
    pub format: String,
    pub services: BTreeSet<String>,
    pub applied_at: u64,
    pub by: String,
    #[serde(default)]
    pub origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, ProjectFile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub claims: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub naming: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repositories: BTreeMap<String, Repository>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub id: u64,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
}

impl Deployed {
    pub fn cluster_file(&self) -> &str {
        self.root.as_deref().unwrap_or(&self.source)
    }

    pub fn project_sources(&self) -> BTreeMap<String, String> {
        self.projects
            .iter()
            .map(|(name, file)| (name.clone(), file.source.clone()))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectFile {
    pub source: String,
    pub applied_at: u64,
    pub by: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DeployChange {
    Apply(Deployed),
    Stop,
    Placed {
        service: String,
        servers: BTreeSet<u64>,
    },
    Retired(String),
    Git(Option<crate::deploy::git::Repo>),
    Key(Option<DeployKey>),
    Release(Deployed, About),
    Finished {
        id: u64,
        at: u64,
        error: Option<String>,
    },
    Waiting(Option<Waiting>),
    Skip(String),
    Hold(bool),
    Approve(bool),
    Hurry {
        service: String,
        on: bool,
    },
    Ports {
        service: String,
        ports: Vec<u16>,
    },
    Writer {
        service: String,
        writer: Option<Writer>,
    },
    Scale {
        service: String,
        copies: Option<u16>,
    },
    Numbers {
        service: String,
        numbers: BTreeMap<u16, u64>,
    },
    Job(crate::deploy::jobs::JobChange),
    // Only written for deploy files that need the cloud-disks feature, so every server knows it.
    Disk {
        name: String,
        disk: Option<Box<Disk>>,
    },
    // Only written for deploy files that need the rollout feature.
    Rollout {
        service: String,
        was: Option<Kept>,
        now: Option<Kept>,
    },
    // Only written for deploy files that need the hooks feature.
    Sent {
        webhook: String,
        id: Option<u64>,
    },
}

impl std::fmt::Display for DeployChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeployChange::Apply(deployed) => write!(f, "deploy {} services", deployed.services.len()),
            DeployChange::Stop => write!(f, "stop managing services from a deploy"),
            DeployChange::Placed { service, .. } => write!(f, "note where {service} runs"),
            DeployChange::Retired(service) => write!(f, "finish removing {service}"),
            DeployChange::Git(Some(repo)) => write!(f, "deploy from {}", repo.url),
            DeployChange::Git(None) => write!(f, "stop deploying from git"),
            DeployChange::Key(_) => write!(f, "keep a deploy key"),
            DeployChange::Release(_, about) => write!(f, "deploy {}", about.title),
            DeployChange::Finished { id, .. } => write!(f, "finish deploy {id}"),
            DeployChange::Waiting(_) => write!(f, "note a commit waiting to deploy"),
            DeployChange::Skip(commit) => write!(f, "skip {commit}"),
            DeployChange::Hold(held) => write!(f, "hold deploys: {held}"),
            DeployChange::Approve(on) => write!(f, "approve deploys: {on}"),
            DeployChange::Hurry { service, .. } => write!(f, "move {service} now"),
            DeployChange::Ports { service, .. } => write!(f, "note {service}'s ports"),
            DeployChange::Writer { service, writer } => match writer {
                Some(writer) => write!(f, "send {service}'s writes to {}", writer.server),
                None => write!(f, "forget where {service}'s writes go"),
            },
            DeployChange::Scale { service, copies } => match copies {
                Some(copies) => write!(f, "run {copies} copies of {service}"),
                None => write!(f, "stop scaling {service}"),
            },
            DeployChange::Numbers { service, .. } => write!(f, "number {service}'s copies"),
            DeployChange::Job(change) => write!(f, "{change}"),
            DeployChange::Rollout { service, .. } => write!(f, "move {service}'s rollout along"),
            DeployChange::Disk { name, disk: Some(_) } => write!(f, "note the disk {name}"),
            DeployChange::Disk { name, disk: None } => write!(f, "forget the disk {name}"),
            DeployChange::Sent { webhook, .. } => write!(f, "note what {webhook} was sent"),
        }
    }
}

impl DeployState {
    pub fn retiring(&self, services: &BTreeSet<String>) -> BTreeSet<String> {
        let before = self
            .deployed
            .as_ref()
            .map(|d| d.services.clone())
            .unwrap_or_default();
        before
            .union(&self.retired)
            .filter(|service| !services.contains(*service))
            .cloned()
            .collect()
    }

    fn urgent(&self) -> Urgent {
        Urgent {
            release: self.history.last().map(|r| r.id),
            hurry: self.hurry.clone(),
            writers: self.writers.clone(),
            rollouts: self.rollouts.clone(),
            asleep: self.scaled.iter().filter(|(_, copies)| **copies == 0).map(|(service, _)| service.clone()).collect(),
        }
    }

    pub fn live(&self) -> Option<&Release> {
        self.history
            .iter()
            .rev()
            .find(|r| r.status != ReleaseStatus::Replaced)
    }

    fn deploy(&mut self, deployed: &Deployed) {
        self.retired = self.retiring(&deployed.services);
        for (service, kept) in std::mem::take(&mut self.rollouts) {
            if deployed.services.contains(&service) {
                self.rollouts.insert(service, kept);
            } else if kept.running() {
                self.retired.insert(next_name(&service));
            }
        }
        let trying = self.rollouts.iter().filter(|(_, kept)| kept.running());
        let mut services: BTreeSet<String> = trying.map(|(service, _)| next_name(service)).collect();
        services.extend(deployed.services.iter().cloned());
        self.placed.retain(|service, _| services.contains(service));
        self.hurry.retain(|service| services.contains(service));
        self.ports.retain(|service, _| services.contains(service));
        self.writers.retain(|service, _| services.contains(service));
        self.scaled.retain(|service, _| services.contains(service));
        self.numbers.retain(|service, _| services.contains(service));
        self.naming.extend(deployed.naming.clone());
        self.deployed = Some(deployed.clone());
    }

    fn roll(&mut self, service: &str, was: &Option<Kept>, now: &Option<Kept>) {
        if self.rollouts.get(service) != was.as_ref() {
            return;
        }
        let next = next_name(service);
        match now.as_ref().is_some_and(Kept::running) {
            true => {
                self.retired.remove(&next);
            }
            false if was.as_ref().is_some_and(Kept::running) => {
                self.retired.insert(next);
            }
            false => {}
        }
        match now {
            Some(kept) => self.rollouts.insert(service.to_owned(), kept.clone()),
            None => self.rollouts.remove(service),
        };
    }

    pub(super) fn apply(&mut self, change: &DeployChange) {
        match change {
            DeployChange::Apply(deployed) => self.deploy(deployed),
            DeployChange::Release(deployed, about) => {
                self.deploy(deployed);
                for release in &mut self.history {
                    if release.status == ReleaseStatus::Deploying {
                        release.status = ReleaseStatus::Replaced;
                    }
                }
                let id = self.history.last().map_or(1, |r| r.id + 1);
                self.history.push(Release {
                    id,
                    at: deployed.applied_at,
                    by: deployed.by.clone(),
                    origin: deployed.origin.clone(),
                    title: about.title.clone(),
                    author: about.author.clone(),
                    changes: about.changes.clone(),
                    status: ReleaseStatus::Deploying,
                    finished_at: None,
                    error: None,
                    rollback_of: about.rollback_of,
                    source: match &about.project {
                        Some(project) => deployed
                            .projects
                            .get(project)
                            .map(|file| file.source.clone())
                            .unwrap_or_default(),
                        None => deployed.cluster_file().to_owned(),
                    },
                    project: about.project.clone(),
                    commit: about.commit.clone(),
                });
                let extra = self.history.len().saturating_sub(HISTORY);
                self.history.drain(..extra);
                self.held = about.hold;
                if let Origin::Git { commit } = &deployed.origin
                    && self.waiting.as_ref().is_some_and(|w| &w.commit == commit)
                {
                    self.waiting = None;
                }
            }
            DeployChange::Finished { id, at, error } => {
                if let Some(release) = self.history.iter_mut().find(|r| r.id == *id)
                    && matches!(
                        release.status,
                        ReleaseStatus::Deploying | ReleaseStatus::Failed
                    )
                {
                    release.status = if error.is_some() {
                        ReleaseStatus::Failed
                    } else {
                        ReleaseStatus::Done
                    };
                    release.error = error.clone();
                    release.finished_at = Some(*at);
                }
            }
            DeployChange::Waiting(waiting) => self.waiting = waiting.clone(),
            DeployChange::Skip(commit) => {
                self.skipped = Some(commit.clone());
                self.waiting = None;
            }
            DeployChange::Hold(held) => self.held = *held,
            DeployChange::Approve(on) => self.approve = *on,
            DeployChange::Ports { service, ports } => {
                if ports.is_empty() {
                    self.ports.remove(service);
                } else {
                    self.ports.insert(service.clone(), ports.clone());
                }
            }
            DeployChange::Writer { service, writer } => match writer {
                Some(writer) => {
                    self.writers.insert(service.clone(), writer.clone());
                }
                None => {
                    self.writers.remove(service);
                }
            },
            DeployChange::Numbers { service, numbers } => {
                if numbers.is_empty() {
                    self.numbers.remove(service);
                } else {
                    self.numbers.insert(service.clone(), numbers.clone());
                }
            }
            DeployChange::Scale { service, copies } => match copies {
                Some(copies) => {
                    self.scaled.insert(service.clone(), *copies);
                }
                None => {
                    self.scaled.remove(service);
                }
            },
            DeployChange::Hurry { service, on } => {
                if *on {
                    self.hurry.insert(service.clone());
                } else {
                    self.hurry.remove(service);
                }
            }
            DeployChange::Stop => {
                *self = Self {
                    key: self.key.take(),
                    history: std::mem::take(&mut self.history),
                    jobs: std::mem::take(&mut self.jobs),
                    disks: std::mem::take(&mut self.disks),
                    naming: std::mem::take(&mut self.naming),
                    approve: self.approve,
                    ..Self::default()
                };
                for release in &mut self.history {
                    if release.status == ReleaseStatus::Deploying {
                        release.status = ReleaseStatus::Replaced;
                    }
                }
            }
            DeployChange::Placed { service, servers } => {
                if servers.is_empty() {
                    self.placed.remove(service);
                } else {
                    self.placed.insert(service.clone(), servers.clone());
                }
            }
            DeployChange::Retired(service) => {
                self.retired.remove(service);
            }
            DeployChange::Git(repo) => self.git = repo.clone(),
            DeployChange::Key(key) => self.key = key.clone(),
            DeployChange::Job(change) => crate::deploy::jobs::apply(&mut self.jobs, change),
            DeployChange::Rollout { service, was, now } => self.roll(service, was, now),
            DeployChange::Disk { name, disk } => match disk {
                Some(disk) => {
                    self.disks.insert(name.clone(), (**disk).clone());
                }
                None => {
                    self.disks.remove(name);
                }
            },
            DeployChange::Sent { webhook, id } => match id {
                Some(id) => {
                    self.sent.insert(webhook.clone(), *id);
                }
                None => {
                    self.sent.remove(webhook);
                }
            },
        }
    }
}

impl Cluster {
    pub fn read_deploy(&self, state: &DeployState) -> Reading {
        let commit = crate::deploy::run::deployed_commit(state);
        self.specs.read(state.deployed.as_ref()).map(|spec| match spec.has_rollouts() {
            true => Spec::clone(&spec).rolled(state, commit).into(),
            false => spec,
        })
    }

    /// The deploy file as it's written, without the versions its rollouts keep running.
    pub fn deploy_file(&self, state: &DeployState) -> Option<std::sync::Arc<Spec>> {
        match self.specs.read(state.deployed.as_ref()) {
            Reading::Current(spec) => Some(spec),
            _ => None,
        }
    }

    pub async fn deploy_reading(&self) -> Reading {
        match self.running.read().await.clone() {
            Some(running) => self.read_deploy(&running.shared.borrow().deploy),
            None => Reading::Nothing,
        }
    }

    pub async fn deploy_state(&self) -> Option<DeployState> {
        let running = self.running.read().await.clone()?;
        Some(running.shared.borrow().deploy.clone())
    }

    pub async fn urgent(&self) -> Option<Urgent> {
        let running = self.running.read().await.clone()?;
        let urgent = running.shared.borrow().deploy.urgent();
        Some(urgent)
    }

    /// Returns once something changed since `seen` that shouldn't wait for the next look.
    pub async fn urgent_change(&self, seen: &Option<Urgent>) {
        loop {
            let running = self.running.read().await.clone();
            if let Some(running) = running {
                let mut shared = running.shared.clone();
                let changed = shared
                    .wait_for(|shared| Some(shared.deploy.urgent()) != *seen)
                    .await
                    .is_ok();
                if changed {
                    return;
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }

    pub async fn apply_deploy(&self, deployed: Deployed, about: About) -> Result<()> {
        self.current().await?;
        self.write(Command::Deploy(DeployChange::Release(deployed, about)))
            .await
    }

    pub async fn deploy_change(&self, change: DeployChange) -> Result<()> {
        self.write(Command::Deploy(change)).await
    }

    pub async fn finish_release(&self, id: u64, error: Option<String>) -> Result<()> {
        self.deploy_change(DeployChange::Finished {
            id,
            at: unix_now(),
            error,
        })
        .await
    }

    pub async fn set_deploy_git(&self, repo: Option<crate::deploy::git::Repo>) -> Result<()> {
        self.write(Command::Deploy(DeployChange::Git(repo))).await
    }

    pub async fn set_deploy_key(&self, key: DeployKey) -> Result<()> {
        self.write(Command::Deploy(DeployChange::Key(Some(key))))
            .await
    }

    pub async fn stop_deploy(&self) -> Result<()> {
        self.write(Command::Deploy(DeployChange::Stop)).await
    }

    pub async fn note_placed(&self, service: &str, servers: BTreeSet<u64>) -> Result<()> {
        self.write(Command::Deploy(DeployChange::Placed {
            service: service.to_owned(),
            servers,
        }))
        .await
    }

    pub async fn done_retiring(&self, service: &str) -> Result<()> {
        self.write(Command::Deploy(DeployChange::Retired(service.to_owned())))
            .await
    }

    pub async fn leading(&self) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        if !Self::is_leader(&running) {
            return false;
        }
        let metrics = running.raft.metrics().borrow_watched().clone();
        let alone = metrics.membership_config.membership().voter_ids().count() < 2;
        alone
            || metrics
                .last_quorum_acked
                .is_some_and(|acked| openraft::Instant::elapsed(&*acked) < QUORUM_FRESH)
    }

    pub async fn confirm_leading(&self) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        let confirmed = tokio::time::timeout(
            QUORUM_FRESH,
            running.raft.ensure_linearizable(openraft::ReadPolicy::ReadIndex),
        )
        .await;
        matches!(confirmed, Ok(Ok(_)))
    }

    /// Whether everything the cluster had decided by now has reached this server. A lease on nothing changes nothing.
    pub async fn confirm_fresh(&self) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        let nothing = Command::Lease { service: String::new(), server: running.identity.node };
        let Ok(Ok(Some(index))) = tokio::time::timeout(QUORUM_FRESH, self.write_once(nothing)).await else {
            return false;
        };
        let applied = running.raft.metrics().borrow_watched().last_applied;
        applied.is_some_and(|applied| applied.index >= index)
    }

    pub async fn leader_id(&self) -> Option<u64> {
        let running = self.running.read().await.clone()?;
        running.raft.metrics().borrow_watched().current_leader
    }

    pub async fn term(&self) -> Option<u64> {
        let running = self.running.read().await.clone()?;
        Some(running.raft.metrics().borrow_watched().current_term)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deployed(services: &[&str]) -> Deployed {
        Deployed {
            source: String::new(),
            format: "toml".into(),
            services: services.iter().map(|a| (*a).to_owned()).collect(),
            applied_at: 0,
            by: String::new(),
            origin: Origin::Editor,
            root: None,
            projects: BTreeMap::new(),
            claims: BTreeMap::new(),
            naming: BTreeMap::new(),
            repositories: BTreeMap::new(),
        }
    }

    fn about(title: &str) -> About {
        About {
            title: title.into(),
            author: None,
            changes: Vec::new(),
            rollback_of: None,
            hold: false,
            project: None,
            commit: None,
        }
    }

    #[test]
    fn remembers_disks_after_their_service_is_gone() {
        let mut state = DeployState::default();
        let disk = crate::deploy::disks::Disk {
            service: "a".into(),
            volume: "data".into(),
            ..Default::default()
        };
        state.apply(&DeployChange::Release(deployed(&["a"]), about("first")));
        state.apply(&DeployChange::Disk {
            name: "innos-1".into(),
            disk: Some(Box::new(disk.clone())),
        });
        state.apply(&DeployChange::Release(deployed(&[]), about("second")));
        state.apply(&DeployChange::Stop);
        assert_eq!(state.disks.get("innos-1"), Some(&disk));
        state.apply(&DeployChange::Disk {
            name: "innos-1".into(),
            disk: None,
        });
        assert!(state.disks.is_empty());
    }

    #[test]
    fn keeps_a_history_of_deploys() {
        let mut state = DeployState::default();
        state.apply(&DeployChange::Release(deployed(&["a"]), about("first")));
        state.apply(&DeployChange::Finished {
            id: 1,
            at: 5,
            error: None,
        });
        state.apply(&DeployChange::Release(deployed(&["a"]), about("second")));
        state.apply(&DeployChange::Release(
            deployed(&["a"]),
            About {
                rollback_of: Some(1),
                hold: true,
                ..about("third")
            },
        ));
        let statuses: Vec<_> = state.history.iter().map(|r| r.status).collect();
        assert_eq!(
            statuses,
            [
                ReleaseStatus::Done,
                ReleaseStatus::Replaced,
                ReleaseStatus::Deploying
            ]
        );
        assert!(state.held);
        assert_eq!(state.live().unwrap().id, 3);
        state.apply(&DeployChange::Finished {
            id: 3,
            at: 9,
            error: Some("broke".into()),
        });
        assert_eq!(state.history[2].status, ReleaseStatus::Failed);
        state.apply(&DeployChange::Finished {
            id: 3,
            at: 10,
            error: None,
        });
        assert_eq!(state.history[2].status, ReleaseStatus::Done);
        for n in 0..40 {
            state.apply(&DeployChange::Release(
                deployed(&["a"]),
                about(&n.to_string()),
            ));
        }
        assert_eq!(state.history.len(), HISTORY);
        assert_eq!(state.history.last().unwrap().id, 43);
    }

    #[test]
    fn services_taken_out_are_retired_until_removed() {
        let mut state = DeployState::default();
        state.apply(&DeployChange::Apply(deployed(&["a", "b"])));
        assert!(state.retired.is_empty());
        state.apply(&DeployChange::Apply(deployed(&["b"])));
        assert_eq!(state.retired, BTreeSet::from(["a".to_owned()]));
        state.apply(&DeployChange::Apply(deployed(&["c"])));
        assert_eq!(
            state.retired,
            BTreeSet::from(["a".to_owned(), "b".to_owned()])
        );
        state.apply(&DeployChange::Apply(deployed(&["a", "c"])));
        assert_eq!(state.retired, BTreeSet::from(["b".to_owned()]));
        state.apply(&DeployChange::Retired("b".into()));
        assert!(state.retired.is_empty());
    }

    #[test]
    fn a_version_being_tried_is_removed_when_its_rollout_ends() {
        use crate::deploy::rollout::{Next, Phase};
        let kept = |phase: Option<Phase>| Kept {
            stable: "{}".into(),
            next: phase.map(|phase| Next { id: "a".into(), step: 0, since: None, phase, reason: None }),
        };
        let mut state = DeployState::default();
        state.apply(&DeployChange::Apply(deployed(&["web"])));
        let mut last = None;
        let mut roll = |state: &mut DeployState, now: Option<Kept>| {
            let was = std::mem::replace(&mut last, now.clone());
            state.apply(&DeployChange::Rollout { service: "web".into(), was, now });
        };
        let next = BTreeSet::from(["web-next".to_owned()]);
        roll(&mut state, Some(kept(Some(Phase::Trying))));
        state.apply(&DeployChange::Placed { service: "web-next".into(), servers: [1].into() });
        state.apply(&DeployChange::Apply(deployed(&["web", "api"])));
        assert!(state.placed.contains_key("web-next") && state.retired.is_empty());
        state.apply(&DeployChange::Rollout { service: "web".into(), was: None, now: None });
        assert!(state.rollouts["web"].running(), "a change made from an old look does nothing");
        roll(&mut state, Some(kept(Some(Phase::Stopped))));
        assert_eq!(state.retired, next);
        roll(&mut state, Some(kept(Some(Phase::Trying))));
        assert!(state.retired.is_empty());
        state.apply(&DeployChange::Apply(deployed(&["api"])));
        assert_eq!(state.retired, BTreeSet::from(["web".to_owned(), "web-next".to_owned()]));
        assert!(state.rollouts.is_empty());
    }
}
