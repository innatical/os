use std::collections::BTreeMap;

use aws_lc_rs::{digest, rand};
use openraft::async_runtime::WatchReceiver;
use serde::{Deserialize, Serialize};

use super::{Cluster, Command};
use innos::{
    error::Result,
    vault::hybrid::{b64, open_box, seal_box},
};

pub const TRAFFIC_KEY: &str = "INNOS_TRAFFIC_KEY";
const SEALED: &str = "innos-sealed:1:";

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

#[derive(Clone, Default)]
pub struct Keys(Vec<([u8; 32], String)>);

impl Keys {
    pub fn new(values: &[String]) -> Self {
        Self(
            values
                .iter()
                .filter_map(|value| {
                    let key: [u8; 32] = b64::decode(value.trim())?.try_into().ok()?;
                    Some((key, key_id(&key)))
                })
                .collect(),
        )
    }

    pub fn random() -> String {
        let mut key = [0; 32];
        rand::fill(&mut key).expect("the system has randomness");
        b64::encode(&key)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn seal(&self, context: &str, plain: &str) -> Option<String> {
        let (key, id) = self.0.first()?;
        let boxed = seal_box(key, plain.as_bytes(), &format!("innos-traffic/{context}")).ok()?;
        Some(format!("{SEALED}{id}:{}", b64::encode(&boxed)))
    }

    pub fn open(&self, context: &str, value: &str) -> Option<String> {
        let Some(rest) = value.strip_prefix(SEALED) else {
            return Some(value.to_owned());
        };
        let (id, boxed) = rest.split_once(':')?;
        let (key, _) = self.0.iter().find(|(_, have)| have == id)?;
        let plain = open_box(key, &b64::decode(boxed)?, &format!("innos-traffic/{context}")).ok()?;
        String::from_utf8(plain).ok()
    }

    pub fn seal_if(&self, seal: bool, context: &str, plain: String) -> String {
        match seal {
            true => self.seal(context, &plain).unwrap_or(plain),
            false => plain,
        }
    }
}

fn key_id(key: &[u8; 32]) -> String {
    let named = [b"innos-traffic-key/".as_slice(), key].concat();
    digest::digest(&digest::SHA256, &named)
        .as_ref()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn sealed(value: &str) -> bool {
    value.starts_with(SEALED)
}

pub fn certificate_context(domain: &str) -> String {
    format!("certificate/{domain}")
}

impl TrafficState {
    pub fn has_secrets(&self) -> bool {
        !self.certificates.is_empty() || self.acme.is_some() || self.tunnel.is_some()
    }

    pub fn is_sealed(&self) -> bool {
        self.certificates.values().any(|c| sealed(&c.key))
            || self.acme.as_deref().is_some_and(sealed)
            || self.tunnel.as_ref().is_some_and(|t| sealed(&t.token))
    }

    pub fn resealed(&self, keys: &Keys, seal: bool) -> Vec<TrafficChange> {
        let convert = |context: &str, value: &str| {
            if sealed(value) == seal {
                return None;
            }
            match seal {
                true => keys.seal(context, value),
                false => keys.open(context, value),
            }
        };
        let mut changes = Vec::new();
        for (domain, certificate) in &self.certificates {
            if let Some(key) = convert(&certificate_context(domain), &certificate.key) {
                changes.push(TrafficChange::Certificate {
                    domain: domain.clone(),
                    certificate: Some(Certificate {
                        key,
                        ..certificate.clone()
                    }),
                });
            }
        }
        if let Some(acme) = self.acme.as_deref().and_then(|a| convert("acme", a)) {
            changes.push(TrafficChange::Acme(Some(acme)));
        }
        if let Some(tunnel) = &self.tunnel
            && let Some(token) = convert("tunnel", &tunnel.token)
        {
            changes.push(TrafficChange::Tunnel(Some(Tunnel {
                token,
                ..tunnel.clone()
            })));
        }
        changes
    }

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

    pub async fn committed(&self, table: &str, id: &str) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        let key = super::rows::key_of(&super::rows::Cell::Text(id.to_owned()));
        running
            .shared
            .borrow()
            .rows
            .get(table)
            .is_some_and(|rows| rows.contains_key(&key))
    }

    pub async fn seal_traffic(&self) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        let me = running.identity.node;
        let others: Vec<u64> = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .nodes()
            .map(|(id, _)| *id)
            .filter(|id| *id != me)
            .collect();
        let sealed = running.shared.borrow().traffic.is_sealed();
        drop(running);
        self.all_seal(&others).unwrap_or(sealed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain() -> TrafficState {
        let mut traffic = TrafficState::default();
        traffic.certificates.insert(
            "app.example.com".into(),
            Certificate {
                chain: "chain".into(),
                key: "private key".into(),
                expires_at: 2,
                issued_at: 1,
            },
        );
        traffic.acme = Some("{\"id\":\"account\"}".into());
        traffic.tunnel = Some(Tunnel {
            token: "tunnel token".into(),
            set_at: 1,
            by: "ada".into(),
        });
        traffic
    }

    #[test]
    fn seals_and_opens() {
        let keys = Keys::new(&[Keys::random()]);
        let sealed = keys.seal("tunnel", "secret").unwrap();
        assert!(super::sealed(&sealed));
        assert!(!sealed.contains("secret"));
        assert_eq!(keys.open("tunnel", &sealed).as_deref(), Some("secret"));
        assert_eq!(keys.open("acme", &sealed), None);
        assert_eq!(Keys::new(&[Keys::random()]).open("tunnel", &sealed), None);
        assert_eq!(Keys::default().open("tunnel", &sealed), None);
        assert_eq!(keys.open("tunnel", "plain").as_deref(), Some("plain"));
        assert!(Keys::default().seal("tunnel", "secret").is_none());
        let (first, second) = (Keys::random(), Keys::random());
        let sealed = Keys::new(&[second.clone()]).seal("tunnel", "secret").unwrap();
        let both = Keys::new(&[first, second]);
        assert_eq!(both.open("tunnel", &sealed).as_deref(), Some("secret"));
    }

    #[test]
    fn migrates_plain_state_and_back() {
        let keys = Keys::new(&[Keys::random()]);
        let before = plain();
        let mut traffic = before.clone();
        assert!(!traffic.is_sealed());
        let changes = traffic.resealed(&keys, true);
        assert_eq!(changes.len(), 3);
        for change in &changes {
            traffic.apply(change);
        }
        let certificate = &traffic.certificates["app.example.com"];
        assert!(super::sealed(&certificate.key));
        assert_eq!(certificate.issued_at, 1);
        assert!(super::sealed(traffic.acme.as_deref().unwrap()));
        assert!(super::sealed(&traffic.tunnel.as_ref().unwrap().token));
        assert!(!serde_json::to_string(&traffic).unwrap().contains("private key"));
        let context = certificate_context("app.example.com");
        assert_eq!(keys.open(&context, &certificate.key).as_deref(), Some("private key"));
        assert!(traffic.resealed(&keys, true).is_empty());
        for change in &traffic.resealed(&keys, false) {
            traffic.apply(change);
        }
        assert_eq!(traffic, before);
    }

    #[test]
    fn a_locked_vault_changes_nothing() {
        let keys = Keys::new(&[Keys::random()]);
        let mut traffic = plain();
        assert!(traffic.resealed(&Keys::default(), true).is_empty());
        for change in &traffic.resealed(&keys, true) {
            traffic.apply(change);
        }
        assert!(traffic.resealed(&Keys::default(), false).is_empty());
        assert!(traffic.resealed(&Keys::default(), true).is_empty());
    }

    #[test]
    fn older_servers_read_sealed_state() {
        let keys = Keys::new(&[Keys::random()]);
        let mut traffic = plain();
        for change in &traffic.resealed(&keys, true) {
            traffic.apply(change);
        }
        let json = serde_json::to_string(&traffic).unwrap();
        let read: TrafficState = serde_json::from_str(&json).unwrap();
        assert_eq!(read, traffic);
        let hello: super::super::peers::Hello =
            serde_json::from_str(r#"{"node":1,"leader":null,"holding":false}"#).unwrap();
        assert!(!hello.seals);
    }
}
