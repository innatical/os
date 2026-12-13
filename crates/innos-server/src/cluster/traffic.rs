use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{Cluster, Command};
use innos::error::Result;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TrafficState {
    #[serde(default)]
    pub entries: BTreeMap<u64, EntryRole>,
    #[serde(default)]
    pub certificates: BTreeMap<String, Certificate>,
    #[serde(default)]
    pub challenges: BTreeMap<String, String>,
    #[serde(default)]
    pub acme: Option<String>,
    #[serde(default)]
    pub tunnel: Option<Tunnel>,
    #[serde(default)]
    pub sites: BTreeMap<String, Site>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Site {
    pub server: u64,
    pub service: String,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryRole {
    pub ports: bool,
    pub only: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Certificate {
    pub chain: String,
    pub key: String,
    pub expires_at: u64,
    pub issued_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tunnel {
    pub token: String,
    pub set_at: u64,
    pub by: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum TrafficChange {
    Entry {
        node: u64,
        entry: Option<EntryRole>,
    },
    Certificate {
        domain: String,
        certificate: Option<Certificate>,
    },
    Challenge {
        token: String,
        value: Option<String>,
    },
    Acme(Option<String>),
    Tunnel(Option<Tunnel>),
    Site {
        domain: String,
        site: Option<Site>,
    },
}

impl std::fmt::Display for TrafficChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrafficChange::Entry {
                node,
                entry: Some(_),
            } => write!(f, "use {node} as an entry"),
            TrafficChange::Entry { node, entry: None } => {
                write!(f, "stop using {node} as an entry")
            }
            TrafficChange::Certificate { domain, .. } => {
                write!(f, "keep a certificate for {domain}")
            }
            TrafficChange::Challenge { .. } => write!(f, "answer a certificate check"),
            TrafficChange::Acme(_) => write!(f, "keep a certificate account"),
            TrafficChange::Tunnel(Some(_)) => write!(f, "connect a Cloudflare Tunnel"),
            TrafficChange::Tunnel(None) => write!(f, "disconnect the Cloudflare Tunnel"),
            TrafficChange::Site {
                domain,
                site: Some(site),
            } => write!(f, "send {domain} to {}", site.service),
            TrafficChange::Site { domain, site: None } => write!(f, "stop serving {domain}"),
        }
    }
}

impl TrafficState {
    pub(super) fn apply(&mut self, change: &TrafficChange) {
        match change {
            TrafficChange::Entry { node, entry } => match entry {
                Some(entry) => {
                    self.entries.insert(*node, *entry);
                }
                None => {
                    self.entries.remove(node);
                }
            },
            TrafficChange::Certificate {
                domain,
                certificate,
            } => match certificate {
                Some(certificate) => {
                    self.certificates
                        .insert(domain.clone(), certificate.clone());
                }
                None => {
                    self.certificates.remove(domain);
                }
            },
            TrafficChange::Challenge { token, value } => match value {
                Some(value) => {
                    self.challenges.insert(token.clone(), value.clone());
                }
                None => {
                    self.challenges.remove(token);
                }
            },
            TrafficChange::Acme(credentials) => self.acme = credentials.clone(),
            TrafficChange::Tunnel(tunnel) => self.tunnel = tunnel.clone(),
            TrafficChange::Site { domain, site } => match site {
                Some(site) => {
                    self.sites.insert(domain.clone(), site.clone());
                }
                None => {
                    self.sites.remove(domain);
                }
            },
        }
    }
}

impl Cluster {
    pub async fn traffic_state(&self) -> Option<TrafficState> {
        let running = self.running.read().await.clone()?;
        Some(running.shared.borrow().traffic.clone())
    }

    pub async fn traffic_change(&self, change: TrafficChange) -> Result<()> {
        self.write(Command::Traffic(change)).await
    }
}
