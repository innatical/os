use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::Arc,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use super::{Cluster, Command, identity, unix_now};
use crate::{autoscale::Cloud};
use innos::{
    edition::Edition,
    error::{AppError, Result},
};

const JOIN_FILE: &str = "join";
const JOIN_EVERY: Duration = Duration::from_secs(30);
const JOIN_FOR: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AutoscaleState {
    #[serde(default)]
    pub servers: BTreeMap<String, Made>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Made {
    pub cloud: Cloud,
    pub ticket: String,
    pub created_at: u64,
    #[serde(default)]
    pub node: Option<u64>,
    #[serde(default)]
    pub draining: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AutoscaleChange {
    Made { name: String, made: Box<Made> },
    Joined { ticket: String, node: u64 },
    Drain(String),
    Gone(String),
}

impl std::fmt::Display for AutoscaleChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AutoscaleChange::Made { name, .. } => write!(f, "make server {name}"),
            AutoscaleChange::Joined { node, .. } => write!(f, "note {node} as a made server"),
            AutoscaleChange::Drain(name) => write!(f, "drain {name}"),
            AutoscaleChange::Gone(name) => write!(f, "forget made server {name}"),
        }
    }
}

impl AutoscaleState {
    pub fn temporary(&self) -> BTreeSet<u64> {
        self.servers.values().filter_map(|m| m.node).collect()
    }

    pub fn draining(&self) -> BTreeSet<u64> {
        self.servers
            .values()
            .filter(|m| m.draining)
            .filter_map(|m| m.node)
            .collect()
    }

    pub fn made_with(&self, ticket: &str) -> bool {
        self.servers
            .values()
            .any(|m| m.ticket == ticket && m.node.is_none())
    }

    pub(super) fn apply(&mut self, change: &AutoscaleChange) {
        match change {
            AutoscaleChange::Made { name, made } => {
                self.servers.insert(name.clone(), (**made).clone());
            }
            AutoscaleChange::Joined { ticket, node } => {
                if let Some(made) = self
                    .servers
                    .values_mut()
                    .find(|m| &m.ticket == ticket && m.node.is_none())
                {
                    made.node = Some(*node);
                }
            }
            AutoscaleChange::Drain(name) => {
                if let Some(made) = self.servers.get_mut(name) {
                    made.draining = true;
                }
            }
            AutoscaleChange::Gone(name) => {
                self.servers.remove(name);
            }
        }
    }
}

impl Cluster {
    pub async fn autoscale_state(&self) -> Option<AutoscaleState> {
        let running = self.running.read().await.clone()?;
        Some(running.shared.borrow().autoscale.clone())
    }

    pub async fn autoscale_change(&self, change: AutoscaleChange) -> Result<()> {
        self.write(Command::Autoscale(change)).await
    }

    pub fn join_when_made(self: &Arc<Self>) {
        let path = self.data_dir.join(JOIN_FILE);
        let Ok(token) = fs::read_to_string(&path) else {
            return;
        };
        let cluster = self.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let token = token.trim();
            while started.elapsed() < JOIN_FOR {
                let joined = match cluster.set_edition(Edition::Pro).await {
                    Ok(()) => cluster.join(token).await,
                    Err(error) => Err(error),
                };
                match joined {
                    Ok(()) | Err(AppError::Api(_, "already_in_cluster" | "in_cluster")) => break,
                    Err(error) => {
                        tracing::warn!(%error, "joining the cluster that made this server")
                    }
                }
                tokio::time::sleep(JOIN_EVERY).await;
            }
            let _ = fs::remove_file(&path);
        });
    }

    pub async fn ticket_lasting(&self, life: Duration) -> Result<(String, String)> {
        let secret = identity::random_secret()?;
        let hash = identity::fingerprint(secret.as_bytes());
        let now = unix_now();
        self.write(Command::AddTicket {
            hash: hash.clone(),
            expires: now + life.as_secs(),
            issued: Some(now),
        })
        .await?;
        let running = self.current().await?;
        Ok((self.token_with(&running, secret)?, hash))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autoscale::{Cloud, DigitalOcean};

    fn made(ticket: &str) -> Made {
        Made {
            cloud: Cloud::DigitalOcean(DigitalOcean {
                region: "nyc3".into(),
                size: "s-2vcpu-4gb".into(),
                image: None,
                vpc: None,
                tags: Vec::new(),
                ssh_keys: Vec::new(),
            }),
            ticket: ticket.into(),
            created_at: 0,
            node: None,
            draining: false,
        }
    }

    #[test]
    fn made_servers_are_linked_to_the_node_that_used_their_ticket() {
        let mut state = AutoscaleState::default();
        state.apply(&AutoscaleChange::Made {
            name: "innos-a".into(),
            made: Box::new(made("one")),
        });
        state.apply(&AutoscaleChange::Made {
            name: "innos-b".into(),
            made: Box::new(made("two")),
        });
        assert!(state.made_with("two"));
        state.apply(&AutoscaleChange::Joined {
            ticket: "two".into(),
            node: 7,
        });
        assert!(!state.made_with("two"));
        assert_eq!(state.temporary(), BTreeSet::from([7]));
        state.apply(&AutoscaleChange::Drain("innos-b".into()));
        assert_eq!(state.draining(), BTreeSet::from([7]));
        state.apply(&AutoscaleChange::Gone("innos-b".into()));
        assert!(state.temporary().is_empty());
        assert_eq!(state.servers.len(), 1);
    }
}
