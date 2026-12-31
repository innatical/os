use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{Cluster, Command};
use crate::deploy::reading::FLEET_UPDATES;
use innos::error::Result;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MaintenanceState {
    #[serde(default)]
    pub rollout: Option<Rollout>,
    #[serde(default)]
    pub paused: Option<Paused>,
    #[serde(default)]
    pub now: bool,
    #[serde(default)]
    pub outcomes: BTreeMap<u64, crate::packages::Outcome>,
    #[serde(default)]
    pub release: Option<ReleaseUpdate>,
}

/// An update of innaticalOS that goes through every server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReleaseUpdate {
    pub version: String,
    pub started: u64,
    pub since: u64,
    #[serde(default)]
    pub node: Option<u64>,
    #[serde(default)]
    pub done: BTreeMap<u64, u64>,
    #[serde(default)]
    pub failed: Option<u64>,
    #[serde(default)]
    pub problem: Option<String>,
    #[serde(default)]
    pub finished: Option<u64>,
}

impl ReleaseUpdate {
    pub fn active(&self) -> bool {
        self.finished.is_none()
    }

    pub fn moving(&self) -> bool {
        self.active() && self.problem.is_none()
    }
}

// Only written once every server knows the fleet-updates feature.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ReleaseChange {
    Start { version: String, at: u64 },
    Server { node: u64, at: u64 },
    Updated { node: u64, at: u64 },
    Failed { node: Option<u64>, reason: String, at: u64 },
    Resume { at: u64 },
    Finished { at: u64 },
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rollout {
    pub node: u64,
    pub stage: Stage,
    pub since: u64,
    pub started: u64,
    pub booted_at: u64,
    #[serde(default)]
    pub choice: crate::packages::Choice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Draining,
    Updating,
    Restarting,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Paused {
    pub reason: String,
    pub at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum MaintenanceChange {
    Start(Rollout),
    Stage {
        node: u64,
        stage: Stage,
        at: u64,
    },
    Finish {
        node: u64,
        outcome: crate::packages::Outcome,
        pause: bool,
    },
    Resume,
    Now(bool),
    Release(ReleaseChange),
}

impl std::fmt::Display for MaintenanceChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MaintenanceChange::Start(rollout) => write!(f, "start updating {}", rollout.node),
            MaintenanceChange::Stage { node, stage, .. } => write!(f, "{stage:?} {node}"),
            MaintenanceChange::Finish { node, .. } => write!(f, "finish updating {node}"),
            MaintenanceChange::Resume => write!(f, "resume system updates"),
            MaintenanceChange::Now(on) => write!(f, "update now: {on}"),
            MaintenanceChange::Release(change) => write!(f, "innaticalOS update: {change:?}"),
        }
    }
}

impl MaintenanceState {
    pub fn draining(&self) -> Option<u64> {
        self.rollout.as_ref().map(|r| r.node)
    }

    pub(super) fn apply(&mut self, change: &MaintenanceChange) {
        match change {
            MaintenanceChange::Start(rollout) => {
                if self.rollout.is_none() && self.paused.is_none() {
                    self.rollout = Some(rollout.clone());
                }
            }
            MaintenanceChange::Stage { node, stage, at } => {
                if let Some(rollout) = self.rollout.as_mut().filter(|r| r.node == *node) {
                    rollout.stage = *stage;
                    rollout.since = *at;
                }
            }
            MaintenanceChange::Finish {
                node,
                outcome,
                pause,
            } => {
                if self.rollout.as_ref().is_some_and(|r| r.node == *node) {
                    self.rollout = None;
                }
                self.outcomes.insert(*node, outcome.clone());
                if *pause {
                    self.paused = Some(Paused {
                        reason: outcome.text.clone(),
                        at: outcome.at,
                    });
                    self.now = false;
                }
            }
            MaintenanceChange::Resume => self.paused = None,
            MaintenanceChange::Now(on) => self.now = *on,
            MaintenanceChange::Release(change) => self.apply_release(change),
        }
    }

    fn apply_release(&mut self, change: &ReleaseChange) {
        if let ReleaseChange::Start { version, at } = change {
            if !self.release.as_ref().is_some_and(ReleaseUpdate::active) {
                self.release = Some(ReleaseUpdate {
                    version: version.clone(),
                    started: *at,
                    since: *at,
                    ..ReleaseUpdate::default()
                });
            }
            return;
        }
        let Some(release) = self.release.as_mut().filter(|r| r.active()) else {
            return;
        };
        match change {
            ReleaseChange::Start { .. } => {}
            ReleaseChange::Server { node, at } => {
                if release.node.is_none() && release.problem.is_none() {
                    release.node = Some(*node);
                    release.since = *at;
                }
            }
            ReleaseChange::Updated { node, at } => {
                if release.node == Some(*node) {
                    release.node = None;
                    release.since = *at;
                    release.done.insert(*node, *at);
                }
            }
            ReleaseChange::Failed { node, reason, at } => {
                release.node = None;
                release.failed = *node;
                release.problem = Some(reason.clone());
                release.since = *at;
            }
            ReleaseChange::Resume { at } => {
                if release.problem.take().is_some() {
                    release.failed = None;
                    release.since = *at;
                }
            }
            ReleaseChange::Finished { at } => release.finished = Some(*at),
            ReleaseChange::Cancel => self.release = None,
        }
    }
}

impl Cluster {
    pub async fn maintenance_state(&self) -> Option<MaintenanceState> {
        let running = self.running.read().await.clone()?;
        Some(running.shared.borrow().maintenance.clone())
    }

    pub async fn maintenance_change(&self, change: MaintenanceChange) -> Result<()> {
        self.write(Command::Maintenance(change)).await
    }

    pub async fn release_change(&self, change: ReleaseChange) -> Result<()> {
        let behind = self.lacking(&[FLEET_UPDATES].into()).await;
        if !behind.is_empty() {
            return Err(crate::failed::behind_on(
                "Not every server can update together with the others yet.",
                &behind,
            ));
        }
        self.maintenance_change(MaintenanceChange::Release(change)).await
    }

    pub async fn step_down(&self) -> Result<()> {
        let running = self.current().await?;
        if Self::is_leader(&running) {
            self.hand_over(&running).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages::Outcome;

    fn rollout(node: u64) -> Rollout {
        Rollout {
            node,
            stage: Stage::Draining,
            since: 1,
            started: 1,
            booted_at: 0,
            choice: crate::packages::Choice::everything(),
        }
    }

    #[test]
    fn one_server_at_a_time_and_a_failure_pauses() {
        let mut state = MaintenanceState::default();
        state.apply(&MaintenanceChange::Start(rollout(1)));
        state.apply(&MaintenanceChange::Start(rollout(2)));
        assert_eq!(state.draining(), Some(1));
        state.apply(&MaintenanceChange::Stage {
            node: 1,
            stage: Stage::Restarting,
            at: 5,
        });
        assert_eq!(state.rollout.as_ref().unwrap().stage, Stage::Restarting);
        state.apply(&MaintenanceChange::Finish {
            node: 1,
            outcome: Outcome {
                at: 9,
                ok: false,
                text: "tower didn't come back".into(),
            },
            pause: true,
        });
        assert_eq!(state.draining(), None);
        assert!(state.paused.is_some());
        state.apply(&MaintenanceChange::Start(rollout(2)));
        assert_eq!(state.draining(), None);
        state.apply(&MaintenanceChange::Resume);
        state.apply(&MaintenanceChange::Start(rollout(2)));
        assert_eq!(state.draining(), Some(2));
    }

    #[test]
    fn a_release_updates_one_server_at_a_time_until_one_fails() {
        let mut state = MaintenanceState::default();
        let mut change = |change| {
            state.apply(&MaintenanceChange::Release(change));
            state.release.clone().unwrap_or_default()
        };
        change(ReleaseChange::Start { version: "2.0.0".into(), at: 1 });
        let kept = change(ReleaseChange::Start { version: "3.0.0".into(), at: 2 });
        assert_eq!((kept.version.as_str(), kept.started), ("2.0.0", 1));
        change(ReleaseChange::Server { node: 1, at: 3 });
        assert_eq!(change(ReleaseChange::Server { node: 2, at: 4 }).node, Some(1));
        let next = change(ReleaseChange::Updated { node: 1, at: 5 });
        assert_eq!((next.node, next.done), (None, [(1, 5)].into()));
        change(ReleaseChange::Server { node: 2, at: 6 });
        let failed = change(ReleaseChange::Failed { node: Some(2), reason: "It broke.".into(), at: 7 });
        assert!(failed.active() && !failed.moving());
        assert_eq!(change(ReleaseChange::Server { node: 2, at: 8 }).node, None);
        let resumed = change(ReleaseChange::Resume { at: 9 });
        assert!(resumed.moving() && resumed.failed.is_none());
        assert!(!change(ReleaseChange::Finished { at: 10 }).active());
        assert_eq!(change(ReleaseChange::Start { version: "3.0.0".into(), at: 11 }).version, "3.0.0");
        assert_eq!(change(ReleaseChange::Cancel), ReleaseUpdate::default());
    }
}
