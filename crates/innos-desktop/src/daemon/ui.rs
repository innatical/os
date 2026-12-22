use std::{
    fs, io,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    time::Duration,
};

use innos::ship::{self, Manifest, Project, Version};
use innos_desktop_protocol::{UiBuild, same_line};

/// Outside the private data directory, so the compositor can read it as the signed-in person.
pub const UPDATES: &str = "/var/lib/innos-desktop-ui";
const BINARY: &str = "innos-desktop-ui";
const EVERY: Duration = Duration::from_secs(6 * 3600);
const RETRY: Duration = Duration::from_secs(15 * 60);

fn asset() -> String {
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };
    format!("{BINARY}-{arch}")
}

fn on_this_line(release: &Manifest) -> bool {
    same_line(&release.version, innos::VERSION)
}

/// Keeps the newest desktop UI this OS can run in `updates`, with the one before it kept to fall back to.
pub async fn keep_updated(data_dir: PathBuf, updates: PathBuf) {
    loop {
        let wait = match update(&data_dir, &updates).await {
            Ok(Some(version)) => {
                tracing::info!(%version, "desktop UI updated; it starts with the next sign-in");
                EVERY
            }
            Ok(None) => EVERY,
            Err(error) => {
                tracing::warn!(%error, "updating the desktop UI");
                RETRY
            }
        };
        tokio::time::sleep(wait).await;
    }
}

async fn update(data_dir: &Path, updates: &Path) -> Result<Option<String>, String> {
    let channel = innos::update::channel(data_dir);
    let (data_dir, updates) = (data_dir.to_owned(), updates.to_owned());
    ship::blocking(move || {
        let name = ship::channel_name(channel);
        let followed = fs::read_to_string(updates.join("channel")).unwrap_or_default();
        let current = (followed.trim() == name).then(|| installed(&updates.join("current"))).flatten();
        let updater = Project::DesktopUi
            .updater(name, Some(&data_dir))?
            .accept(on_this_line)
            .asset(&asset())
            .current(current.as_deref());
        let pointer = updater.pointer().map_err(|e| e.to_string())?;
        tell_the_compositor(&updates, &pointer).map_err(|e| format!("listing withdrawn builds: {e}"))?;
        let Some(release) = updater.newest().map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        install(&updater, &release, &updates, name).map_err(|e| e.to_string())?;
        Ok(Some(release.version))
    })
    .await
}

fn installed(slot: &Path) -> Option<String> {
    let build: UiBuild = serde_json::from_slice(&fs::read(slot.join("build.json")).ok()?).ok()?;
    Some(build.build)
}

fn install(updater: &ship::Updater, release: &Manifest, updates: &Path, channel: &str) -> Result<(), String> {
    let builds = updates.join("builds");
    let dir = builds.join(&release.version);
    let partial = builds.join(format!(".{}.part", release.version));
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
    open_up(updates).map_err(|e| e.to_string())?;
    open_up(&builds).map_err(|e| e.to_string())?;
    let update = updater.update(release, &asset()).map_err(|e| e.to_string())?;
    let binary = partial.join(BINARY);
    updater.download(&update, &binary).map_err(|e| e.to_string())?;
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    let build = UiBuild {
        build: release.version.clone(),
        built: innos::now(),
    };
    fs::write(partial.join("build.json"), serde_json::to_vec(&build).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    open_up(&partial).map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(&dir);
    fs::rename(&partial, &dir).map_err(|e| e.to_string())?;
    switch(updates, &dir).map_err(|e| e.to_string())?;
    fs::write(updates.join("channel"), channel).map_err(|e| e.to_string())?;
    prune(updates);
    Ok(())
}

fn open_up(dir: &Path) -> io::Result<()> {
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
}

/// Points `current` at `dir` and `previous` at what `current` was, each swapped in with a rename.
fn switch(updates: &Path, dir: &Path) -> io::Result<()> {
    let current = updates.join("current");
    if let Ok(was) = fs::read_link(&current)
        && was != dir
    {
        replace_link(updates, "previous", &was)?;
    }
    replace_link(updates, "current", dir)
}

fn replace_link(updates: &Path, slot: &str, to: &Path) -> io::Result<()> {
    let part = updates.join(format!(".{slot}.part"));
    let _ = fs::remove_file(&part);
    symlink(to, &part)?;
    fs::rename(part, updates.join(slot))
}

fn prune(updates: &Path) {
    let keep: Vec<PathBuf> = ["current", "previous"]
        .iter()
        .filter_map(|slot| fs::read_link(updates.join(slot)).ok())
        .collect();
    for entry in fs::read_dir(updates.join("builds")).into_iter().flatten().flatten() {
        if !keep.contains(&entry.path()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Writes the installed builds the channel's pointer says are revoked, which the compositor skips.
fn tell_the_compositor(updates: &Path, pointer: &Manifest) -> io::Result<()> {
    if !updates.is_dir() {
        return Ok(());
    }
    let revoked: String = fs::read_dir(updates.join("builds"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| installed(&entry.path()))
        .filter(|build| Version::parse(build).is_some_and(|version| pointer.is_revoked(&version)))
        .map(|build| format!("{build}\n"))
        .collect();
    let part = updates.join(".revoked.part");
    fs::write(&part, revoked)?;
    fs::set_permissions(&part, fs::Permissions::from_mode(0o644))?;
    fs::rename(part, updates.join("revoked"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(version: &str) -> Manifest {
        let json = serde_json::json!({ "schema": 1, "name": "innos-desktop-ui", "version": version, "files": {} });
        Manifest::parse(&serde_json::to_vec(&json).unwrap()).unwrap()
    }

    #[test]
    fn runs_only_builds_from_this_line() {
        let (year, week) = innos_desktop_protocol::line(innos::VERSION).unwrap();
        assert!(on_this_line(&release(&format!("{year}.{week}.4"))));
        assert!(on_this_line(&release(&format!("{year}.{week}.0-beta.2"))));
        assert!(!on_this_line(&release(&format!("{year}.{}.0", week + 1))));
    }

    #[test]
    fn keeps_the_previous_build_and_lists_revoked_ones() {
        let root = std::env::temp_dir().join(format!("innos-desktop-ui-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for version in ["26.50.0", "26.50.1", "26.49.0"] {
            let dir = root.join("builds").join(version);
            fs::create_dir_all(&dir).unwrap();
            let build = UiBuild { build: version.into(), built: 0 };
            fs::write(dir.join("build.json"), serde_json::to_vec(&build).unwrap()).unwrap();
        }
        switch(&root, &root.join("builds/26.50.0")).unwrap();
        switch(&root, &root.join("builds/26.50.1")).unwrap();
        assert_eq!(installed(&root.join("current")).as_deref(), Some("26.50.1"));
        assert_eq!(installed(&root.join("previous")).as_deref(), Some("26.50.0"));
        prune(&root);
        assert!(!root.join("builds/26.49.0").exists());

        let mut pointer = release("26.50.1");
        pointer.revoked = vec!["26.50.0".into()];
        tell_the_compositor(&root, &pointer).unwrap();
        assert_eq!(fs::read_to_string(root.join("revoked")).unwrap(), "26.50.0\n");
        fs::remove_dir_all(&root).unwrap();
    }
}
