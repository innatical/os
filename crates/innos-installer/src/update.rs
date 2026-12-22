use anyhow::Result;
use innship_update::{Staged, Updater};

const KEY: &str = include_str!("../../../packaging/keys/release.pub");
const BACKUP: &str = include_str!("../../../packaging/keys/backup.pub");
const CONTEXT: &str = "innos-installer/v1\n";
pub const RELEASES: &str = "https://cdn.innatical.com/releases/os/installer";
const TEAM: &str = "BB35NX5M25";

#[derive(Clone, Debug)]
pub struct Update {
    pub version: String,
    pub page: String,
    found: innship_update::Update,
}

pub fn current() -> Option<&'static str> {
    option_env!("INNOS_INSTALLER_VERSION").filter(|v| !v.is_empty())
}

fn updater() -> Result<Updater> {
    let channel = if current().is_some_and(|v| v.contains('-')) { "beta" } else { innship_update::STABLE };
    Ok(Updater::new("innos-installer", RELEASES, KEY, CONTEXT)?
        .backup_key(BACKUP)?
        .current(current())
        .channel(channel)
        .team(TEAM))
}

/// A newer, signed version of this app, if there is one. Builds without a release version never update.
pub fn check() -> Result<Option<Update>> {
    let Some(found) = updater()?.check()? else {
        return Ok(None);
    };
    let page = found.url().to_owned();
    Ok(Some(Update { version: found.version.clone(), page, found }))
}

/// Replaces this app with the update and starts it. The caller should quit once this returns.
pub fn install(update: &Update) -> Result<()> {
    let updater = updater()?;
    let staged: Staged = updater.prepare(&update.found)?;
    updater.apply(&staged)?;
    Ok(())
}

/// Windows can't delete a running exe, so the last update's leftover goes on the next start.
#[cfg(windows)]
pub fn tidy() {
    if let Ok(updater) = updater() {
        updater.tidy();
    }
}
