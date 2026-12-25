use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

use axum::http::StatusCode;
use openraft::async_runtime::WatchReceiver;
use serde::{Deserialize, Serialize};

use super::{Cluster, Command, Running, write_error};
use crate::deploy::{
    disks,
    reading::{EMPTYING, LABELS},
};
use innos::error::{AppError, Result};

const MOST: usize = 50;
/// Names that mean something else in `on`.
pub const TAKEN: [&str; 2] = ["zone", "arch"];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

impl Traits {
    pub fn problem(&self) -> Option<&'static str> {
        if self.zone.as_deref().is_some_and(|zone| !valid(zone)) {
            return Some("invalid_zone");
        }
        (!valid_labels(&self.labels)).then_some("invalid_labels")
    }

    pub fn matches(&self, wanted: &BTreeMap<String, Vec<String>>) -> bool {
        wanted.iter().all(|(key, any)| {
            let has = match key.as_str() {
                "zone" => self.zone.as_ref(),
                "arch" => self.arch.as_ref(),
                label => self.labels.get(label),
            };
            has.is_some_and(|has| any.contains(has))
        })
    }
}

pub fn valid(text: &str) -> bool {
    (1..=63).contains(&text.len())
        && text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn valid_labels(labels: &BTreeMap<String, String>) -> bool {
    labels.len() <= MOST
        && labels
            .iter()
            .all(|(key, value)| valid(key) && !TAKEN.contains(&key.as_str()) && valid(value))
}

/// What a server says about itself, kept for when it's offline, and what people set for it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facts {
    #[serde(default)]
    pub own: Traits,
    #[serde(default)]
    pub set: Traits,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub empty: bool,
}

impl Facts {
    pub fn all(&self) -> Traits {
        let mut labels = self.own.labels.clone();
        labels.extend(self.set.labels.clone());
        Traits {
            arch: self.own.arch.clone(),
            zone: self.set.zone.clone().or(self.own.zone.clone()),
            labels,
        }
    }
}

// Only written once every server knows the labels feature, and Empty the one for emptying servers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AboutChange {
    Own(Traits),
    Set(Traits),
    Gone,
    Empty(bool),
}

pub(super) fn apply(facts: &mut BTreeMap<u64, Facts>, node: u64, change: &AboutChange) {
    match change {
        AboutChange::Own(own) => facts.entry(node).or_default().own = own.clone(),
        AboutChange::Set(set) => facts.entry(node).or_default().set = set.clone(),
        AboutChange::Gone => {
            facts.remove(&node);
        }
        AboutChange::Empty(empty) => facts.entry(node).or_default().empty = *empty,
    }
}

static DECLARED: OnceLock<Traits> = OnceLock::new();

/// Takes the zone and labels from the config file.
pub fn declare(zone: Option<String>, labels: BTreeMap<String, String>) -> Result<(), &'static str> {
    let declared = Traits { arch: None, zone, labels };
    if let Some(problem) = declared.problem() {
        return Err(problem);
    }
    let _ = DECLARED.set(declared);
    Ok(())
}

/// The name that container images use for a processor.
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

pub(super) fn here() -> Traits {
    let declared = DECLARED.get().cloned().unwrap_or_default();
    Traits {
        arch: Some(arch().to_owned()),
        zone: declared
            .zone
            .or_else(|| Some(disks::machine()?.zone).filter(|zone| valid(zone))),
        labels: declared.labels,
    }
}

impl Cluster {
    /// What servers say right now wins over what was kept, since that's written a little later.
    pub async fn about(&self) -> BTreeMap<u64, Facts> {
        let Some(running) = self.running.read().await.clone() else {
            return BTreeMap::new();
        };
        let mut found = running.shared.borrow().about.clone();
        for (node, own) in self.said_about(&running) {
            found.entry(node).or_default().own = own;
        }
        found
    }

    fn said_about(&self, running: &Running) -> Vec<(u64, Traits)> {
        let heard = self
            .heard()
            .into_iter()
            .filter_map(|hello| Some((hello.node, hello.about?)));
        heard.chain([(running.identity.node, here())]).collect()
    }

    pub async fn describe(&self, node: u64, set: Traits) -> Result<()> {
        if let Some(problem) = set.problem() {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, problem));
        }
        self.change_about(node, LABELS, AboutChange::Set(set)).await
    }

    pub async fn set_empty(&self, node: u64, empty: bool) -> Result<()> {
        self.change_about(node, EMPTYING, AboutChange::Empty(empty)).await
    }

    async fn change_about(&self, node: u64, feature: &'static str, change: AboutChange) -> Result<()> {
        let behind = self.lacking(&BTreeSet::from([feature])).await;
        if !behind.is_empty() {
            return Err(crate::failed::servers_behind(&behind));
        }
        let known = self
            .view()
            .await?
            .is_some_and(|v| v.servers.iter().any(|s| s.id == node.to_string()));
        if !known {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "server_not_found"));
        }
        self.write(Command::About { node, change }).await
    }

    pub(super) async fn keep_about(&self, running: &Running) -> Result<()> {
        let members: BTreeSet<u64> = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .nodes()
            .map(|(id, _)| *id)
            .collect();
        let kept = running.shared.borrow().about.clone();
        let own = self
            .said_about(running)
            .into_iter()
            .filter(|(node, own)| {
                members.contains(node) && kept.get(node).map(|facts| &facts.own) != Some(own)
            })
            .map(|(node, own)| (node, AboutChange::Own(own)));
        let gone = kept
            .keys()
            .filter(|node| !members.contains(node))
            .map(|node| (*node, AboutChange::Gone));
        let changes: Vec<(u64, AboutChange)> = own.chain(gone).collect();
        if changes.is_empty() || !self.lacking(&BTreeSet::from([LABELS])).await.is_empty() {
            return Ok(());
        }
        for (node, change) in changes {
            running
                .raft
                .client_write(Command::About { node, change })
                .await
                .map_err(write_error)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(all: &[(&str, &str)]) -> BTreeMap<String, String> {
        all.iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn traits(arch: Option<&str>, zone: Option<&str>, all: &[(&str, &str)]) -> Traits {
        Traits {
            arch: arch.map(str::to_owned),
            zone: zone.map(str::to_owned),
            labels: labels(all),
        }
    }

    #[test]
    fn what_people_set_wins_over_what_a_server_says() {
        let mut facts = BTreeMap::new();
        let own = traits(Some("arm64"), Some("a"), &[("ssd", "true"), ("rack", "1")]);
        apply(&mut facts, 1, &AboutChange::Own(own));
        let set = traits(None, Some("b"), &[("rack", "2")]);
        apply(&mut facts, 1, &AboutChange::Set(set));
        let all = facts[&1].all();
        assert_eq!((all.arch.as_deref(), all.zone.as_deref()), (Some("arm64"), Some("b")));
        assert_eq!(all.labels, labels(&[("ssd", "true"), ("rack", "2")]));
        apply(&mut facts, 1, &AboutChange::Set(Traits::default()));
        assert_eq!(facts[&1].all().zone.as_deref(), Some("a"));
        apply(&mut facts, 1, &AboutChange::Empty(true));
        apply(&mut facts, 1, &AboutChange::Own(Traits::default()));
        assert!(facts[&1].empty);
        apply(&mut facts, 1, &AboutChange::Empty(false));
        assert!(!facts[&1].empty);
        apply(&mut facts, 1, &AboutChange::Gone);
        assert!(facts.is_empty());
    }

    #[test]
    fn labels_are_short_and_plain() {
        let fine = traits(None, Some("eu-1a"), &[("ssd", "true"), ("example.com", "x_1")]);
        assert_eq!(fine.problem(), None);
        assert_eq!(traits(None, Some("a b"), &[]).problem(), Some("invalid_zone"));
        for wrong in [("zone", "a"), ("arch", "arm64"), ("", "x"), ("a", ""), ("-a", "x"), ("a", "x y")] {
            assert_eq!(traits(None, None, &[wrong]).problem(), Some("invalid_labels"), "{wrong:?}");
        }
    }
}
