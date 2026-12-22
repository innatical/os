use std::path::Path;

pub use innship_update::{Index, Listed, Manifest, Signed, Update, Updater, Version};

const KEY: &str = include_str!("../../../packaging/keys/release.pub");
const BACKUP: &str = include_str!("../../../packaging/keys/backup.pub");
const CDN: &str = "https://cdn.innatical.com/releases/os";

/// Everything innatical releases for innos, all signed with one key but each under its own context and path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Project {
    Server,
    Desktop,
    DesktopUi,
    ServerUi,
    Packages,
}

impl Project {
    pub fn path(self) -> &'static str {
        match self {
            Project::Server => "server",
            Project::Desktop => "desktop",
            Project::DesktopUi => "desktop-ui",
            Project::ServerUi => "server-ui",
            Project::Packages => "packages",
        }
    }

    pub fn name(self) -> String {
        format!("innos-{}", self.path())
    }

    pub fn url(self) -> String {
        format!("{CDN}/{}", self.path())
    }

    /// An updater for `channel`. With `data_dir`, it remembers what it has trusted under `data_dir/releases`, so a
    /// replayed pointer or a followed key rotation survives restarts.
    pub fn updater(self, channel: &str, data_dir: Option<&Path>) -> Result<Updater, String> {
        let updater = Updater::new(&self.name(), &self.url(), KEY, &format!("{}/v1\n", self.name()))
            .and_then(|updater| updater.backup_key(BACKUP))
            .map_err(|e| e.to_string())?
            .channel(channel);
        Ok(match data_dir {
            Some(dir) => updater.state_dir(dir.join("releases")),
            None => updater,
        })
    }
}

/// The channel name for innos's update channel setting.
#[cfg(feature = "daemon")]
pub fn channel_name(channel: crate::update::Channel) -> &'static str {
    match channel {
        crate::update::Channel::Ga => "stable",
        crate::update::Channel::Beta => "beta",
        crate::update::Channel::Dev => "dev",
    }
}

/// Runs blocking release work off the async runtime.
pub async fn blocking<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
}

/// Downloads one file of a release into memory, checked against the signed manifest.
pub fn fetch(updater: &Updater, release: &Manifest, name: &str, limit: u64) -> Result<Vec<u8>, String> {
    let update = updater.update(release, name).map_err(|e| e.to_string())?;
    if update.size() > limit {
        return Err(format!("{name} in {} is too big", release.version));
    }
    let dir = std::env::temp_dir().join(format!("innos-fetch-{}", uuid_like()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(name);
    let fetched = updater
        .download(&update, &path)
        .map_err(|e| e.to_string())
        .and_then(|()| std::fs::read(&path).map_err(|e| e.to_string()));
    let _ = std::fs::remove_dir_all(&dir);
    fetched
}

fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_an_updater_per_project() {
        for project in [
            Project::Server,
            Project::Desktop,
            Project::DesktopUi,
            Project::ServerUi,
            Project::Packages,
        ] {
            assert!(project.updater("stable", None).is_ok(), "{project:?}");
            assert!(project.url().ends_with(project.path()));
        }
    }
}
