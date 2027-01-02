use std::{
    collections::VecDeque,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use serde::Serialize;
use tokio::sync::watch;

const KEPT: usize = 512;
const QUIET: &[&str] = &[
    "changes",
    "desktop",
    "login",
    "logout",
    "search",
    "setup",
];

/// Means every area, for changes too broad to name, like a whole cluster state being restored.
pub const EVERYTHING: &str = "*";

static HUB: LazyLock<Changes> = LazyLock::new(Changes::default);

pub fn hub() -> &'static Changes {
    &HUB
}

pub fn emit(areas: &[&str]) {
    for area in areas {
        HUB.emit(area);
    }
}

/// A short log of which areas of the API changed, for clients to long-poll so every open view stays current.
pub struct Changes {
    epoch: String,
    recent: Mutex<VecDeque<(u64, String)>>,
    seq: watch::Sender<u64>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Batch {
    pub epoch: String,
    pub seq: u64,
    pub areas: Vec<String>,
    pub reset: bool,
}

impl Default for Changes {
    fn default() -> Self {
        Self {
            epoch: uuid::Uuid::new_v4().simple().to_string(),
            recent: Mutex::default(),
            seq: watch::Sender::new(0),
        }
    }
}

impl Changes {
    pub fn emit(&self, area: &str) {
        let mut recent = self.recent.lock().unwrap();
        let seq = *self.seq.borrow() + 1;
        recent.push_back((seq, area.to_owned()));
        if recent.len() > KEPT {
            recent.pop_front();
        }
        self.seq.send_replace(seq);
    }

    /// Records the change a successful write to `path` made, unless it only reads or signs in.
    pub fn record(&self, path: &str) {
        if let Some(area) = area(path) {
            self.emit(area);
        }
    }

    pub async fn since(&self, epoch: Option<&str>, after: Option<u64>, wait: Duration) -> Batch {
        let Some(after) = after.filter(|_| epoch == Some(self.epoch.as_str())) else {
            return self.batch(*self.seq.borrow(), Vec::new(), after.is_some());
        };
        let mut seen = self.seq.subscribe();
        let _ = tokio::time::timeout(wait, seen.wait_for(|seq| *seq > after)).await;
        let recent = self.recent.lock().unwrap();
        let seq = *self.seq.borrow();
        let oldest = recent.front().map_or(seq + 1, |(at, _)| *at);
        if after > seq || (seq > after && oldest > after + 1) {
            return self.batch(seq, Vec::new(), true);
        }
        let mut areas: Vec<String> = Vec::new();
        for (_, area) in recent.iter().filter(|(at, _)| *at > after) {
            if !areas.contains(area) {
                areas.push(area.clone());
            }
        }
        self.batch(seq, areas, false)
    }

    fn batch(&self, seq: u64, areas: Vec<String>, reset: bool) -> Batch {
        Batch {
            epoch: self.epoch.clone(),
            seq,
            areas,
            reset,
        }
    }
}

fn area(path: &str) -> Option<&str> {
    let mut parts = path
        .trim_matches('/')
        .split('/')
        .skip_while(|p| *p == "api");
    let mut first = parts.next().filter(|p| !p.is_empty())?;
    if first == "servers" {
        parts.next()?;
        first = parts.next()?;
    }
    let rest: Vec<&str> = parts.collect();
    let reads = matches!(rest.last(), Some(&("plan" | "test" | "check" | "ticket")))
        || (first == "native" && matches!(rest.get(1), Some(&("view" | "search" | "widgets"))));
    (!reads && !QUIET.contains(&first)).then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas_come_from_the_path_past_any_relay() {
        assert_eq!(area("/files/trash"), Some("files"));
        assert_eq!(area("/api/vaults/home"), Some("vaults"));
        assert_eq!(area("/servers/7/files/move"), Some("files"));
        assert_eq!(area("/native/notes/view"), None);
        assert_eq!(area("/native/notes"), Some("native"));
        assert_eq!(area("/deploy/plan"), None);
        assert_eq!(area("/login"), None);
        assert_eq!(area("/servers/7/terminals/x"), Some("terminals"));
        assert_eq!(area("/terminals/ticket"), None);
    }

    #[tokio::test]
    async fn waits_for_changes_and_resets_when_it_falls_behind() {
        let changes = Changes::default();
        let first = changes.since(None, None, Duration::ZERO).await;
        assert_eq!((first.seq, first.reset), (0, false));
        let epoch = Some(first.epoch.as_str());

        let quiet = changes
            .since(epoch, Some(0), Duration::from_millis(10))
            .await;
        assert!(quiet.areas.is_empty() && !quiet.reset);

        changes.emit("files");
        changes.emit("files");
        changes.emit("vaults");
        let batch = changes.since(epoch, Some(0), Duration::from_secs(5)).await;
        assert_eq!(
            (batch.seq, batch.areas),
            (3, vec!["files".to_owned(), "vaults".to_owned()])
        );

        assert!(
            changes
                .since(Some("old"), Some(3), Duration::ZERO)
                .await
                .reset
        );
        for _ in 0..KEPT + 1 {
            changes.emit("files");
        }
        assert!(changes.since(epoch, Some(3), Duration::ZERO).await.reset);
    }
}
