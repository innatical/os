use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    alerts::{Raise, Severity, size},
    cluster::Health,
    node::{Hosted, Node},
};
use innos::error::Result;

/// Less than this and nothing new is downloaded.
pub const MIN_FREE: u64 = 2_000_000_000;
const LOW_FREE: u64 = 40_000_000_000;
const NEARLY_FREE: u64 = 10_000_000_000;
const EVERY: Duration = Duration::from_secs(60);
const LOW_FOR: Duration = Duration::from_secs(10 * 60);
const ALERTS: &str = "cluster:disk:";
const PRETEND: &str = "INNOS_DISK_SPACE";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Space {
    pub free: u64,
    pub total: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    #[default]
    Fine,
    Low,
    Nearly,
    Full,
}

impl Space {
    pub fn level(self) -> Level {
        let share = |percent: u64| self.total / 100 * percent;
        if self.free < MIN_FREE.min(share(20)) {
            Level::Full
        } else if self.free < NEARLY_FREE.min(share(7)) {
            Level::Nearly
        } else if self.free < LOW_FREE.min(share(15)) {
            Level::Low
        } else {
            Level::Fine
        }
    }

    pub fn used_percent(self) -> u64 {
        match self.total {
            0 => 0,
            total => (total - self.free.min(total)) * 100 / total,
        }
    }
}

pub fn at(path: &Path) -> Option<Space> {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| Space { free: d.available_space(), total: d.total_space() })
}

fn pretend() -> Option<Space> {
    let text = std::fs::read_to_string(std::env::var_os(PRETEND)?).ok()?;
    let mut numbers = text.split_whitespace().map(str::parse::<u64>);
    Some(Space { free: numbers.next()?.ok()?, total: numbers.next()?.ok()? })
}

/// The disk that Docker keeps images and volumes on.
pub fn for_docker(otherwise: &Path) -> Option<Space> {
    let docker = Path::new("/var/lib/docker");
    pretend().or_else(|| at(if docker.exists() { docker } else { otherwise }))
}

static LAST: Mutex<Option<Space>> = Mutex::new(None);

/// What the last look found, so asking never waits for a slow disk.
pub fn here() -> Option<Space> {
    *LAST.lock().unwrap()
}

pub(crate) async fn look(otherwise: PathBuf) -> Option<Space> {
    let found = tokio::task::spawn_blocking(move || for_docker(&otherwise)).await.ok()?;
    *LAST.lock().unwrap() = found;
    found
}

pub async fn keep_space(server: Node) {
    let mut cleaned = None;
    loop {
        server.services.keep_images(&server, &mut cleaned).await;
        if server.cluster.leading().await
            && let Err(error) = note_low(&server).await
        {
            tracing::debug!(%error, "checking for servers with a full disk");
        }
        tokio::time::sleep(EVERY).await;
    }
}

async fn note_low(server: &Hosted) -> Result<()> {
    let Some(view) = server.cluster.view().await? else {
        return Ok(());
    };
    let mut still = BTreeSet::new();
    for listed in &view.servers {
        let key = format!("{ALERTS}{}", listed.id);
        let Some(space) = listed.disk.filter(|_| listed.health == Health::Up) else {
            still.insert(key);
            continue;
        };
        let level = space.level();
        if level == Level::Fine {
            continue;
        }
        still.insert(key.clone());
        let after = if level == Level::Low { LOW_FOR } else { Duration::ZERO };
        server.services.alerts.raise_after(raise(key, &listed.name, space), after).await?;
    }
    server.services.alerts.keep_only(ALERTS, &still).await
}

fn raise(key: String, name: &str, space: Space) -> Raise<'static> {
    let level = space.level();
    let (state, what) = match level {
        Level::Full => ("full", "New copies aren't placed on it until there's more room."),
        _ => ("almost full", "New copies go to other servers first."),
    };
    Raise {
        key,
        kind: "disk",
        severity: if level >= Level::Nearly { Severity::Bad } else { Severity::Warn },
        title: format!("{name}'s disk is {state}"),
        text: format!("{} of {} is free. {what}", size(space.free), size(space.total)),
        service: None,
        server: Some(name.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    fn level(free: u64, total: u64) -> Level {
        Space { free: free * GB, total: total * GB }.level()
    }

    #[test]
    fn small_disks_go_by_share_and_big_ones_by_size() {
        assert_eq!(level(10, 25), Level::Fine);
        assert_eq!(level(3, 25), Level::Low);
        assert_eq!(level(1, 25), Level::Full);
        assert_eq!(level(300, 4000), Level::Fine);
        assert_eq!(level(30, 4000), Level::Low);
        assert_eq!(level(9, 4000), Level::Nearly);
        assert_eq!(level(1, 4000), Level::Full);
        assert_eq!(Space { free: 0, total: 0 }.level(), Level::Fine);
        assert_eq!(Space { free: 30 * GB, total: 100 * GB }.used_percent(), 70);
    }

    #[test]
    fn the_alert_says_how_much_is_left() {
        let gb = 1024 * 1024 * 1024;
        let low = raise("k".into(), "attic", Space { free: 3 * gb, total: 25 * gb });
        assert_eq!(low.title, "attic's disk is almost full");
        assert_eq!(low.severity, Severity::Warn);
        assert!(low.text.starts_with("3.0 GB of 25.0 GB is free."));
    }
}
