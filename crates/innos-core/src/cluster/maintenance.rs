use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{Cluster, Command};
use crate::error::Result;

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
}

impl std::fmt::Display for MaintenanceChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MaintenanceChange::Start(rollout) => write!(f, "start updating {}", rollout.node),
            MaintenanceChange::Stage { node, stage, .. } => write!(f, "{stage:?} {node}"),
            MaintenanceChange::Finish { node, .. } => write!(f, "finish updating {node}"),
            MaintenanceChange::Resume => write!(f, "resume system updates"),
            MaintenanceChange::Now(on) => write!(f, "update now: {on}"),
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
}
