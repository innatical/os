use std::{fs, io, os::unix::fs::PermissionsExt, path::Path};

use innos::revoke::List;
use serde::Deserialize;

pub const UPDATES: &str = "/var/lib/innatical/shell-ui";

#[derive(Deserialize)]
struct Installed {
    build: String,
    #[serde(default)]
    built: u64,
}

pub fn tell_the_ui(updates: &Path, list: &List) {
    if !updates.is_dir() {
        return;
    }
    let mut revoked = list.revoked_shell_ui().to_vec();
    for build in installed(updates) {
        if list.shell_ui(&build.build, build.built) && !revoked.contains(&build.build) {
            revoked.push(build.build);
        }
    }
    let text: String = revoked.iter().map(|build| format!("{build}\n")).collect();
    if let Err(error) = write(updates, text.as_bytes()) {
        tracing::warn!(%error, "telling the UI which builds are revoked");
    }
}

fn installed(updates: &Path) -> Vec<Installed> {
    fs::read_dir(updates.join("builds"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| fs::read(entry.path().join("build.json")).ok())
        .filter_map(|raw| serde_json::from_slice(&raw).ok())
        .collect()
}

fn write(dir: &Path, data: &[u8]) -> io::Result<()> {
    let part = dir.join(".revoked.part");
    fs::write(&part, data)?;
    fs::set_permissions(&part, fs::Permissions::from_mode(0o644))?;
    fs::rename(part, dir.join("revoked"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_installed_builds_that_are_revoked() {
        let dir = std::env::temp_dir().join(format!("innos-revoked-test-{}", uuid::Uuid::new_v4()));
        for (build, built) in [("old", 10), ("new", 500), ("bad", 600)] {
            let path = dir.join("builds").join(build);
            fs::create_dir_all(&path).unwrap();
            fs::write(
                path.join("build.json"),
                format!(r#"{{"build":"{build}","protocol":1,"built":{built}}}"#),
            )
            .unwrap();
        }
        let list: List = serde_json::from_str(
            r#"{"kind":"revocations","issued":1,"expires":2,"shell_ui":["bad"],"floor":{"shell_ui":100}}"#,
        )
        .unwrap();
        tell_the_ui(&dir, &list);
        let mut told: Vec<_> = fs::read_to_string(dir.join("revoked"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        told.sort();
        assert_eq!(told, ["bad", "old"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
