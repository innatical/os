use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use innos_desktop_protocol::UiBuild;

pub const UPDATES: &str = "/var/lib/innos-desktop-ui";
const BINARY: &str = "innos-desktop-ui";
const VERSION: &str = match option_env!("INNOS_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

pub fn candidates(updates: &Path, bundled: OsString) -> Vec<PathBuf> {
    let revoked = fs::read_to_string(updates.join("revoked")).unwrap_or_default();
    let revoked: Vec<&str> = revoked.lines().map(str::trim).collect();
    let mut found: Vec<PathBuf> = ["current", "previous"]
        .into_iter()
        .filter_map(|slot| usable(&updates.join(slot), &revoked))
        .collect();
    found.dedup();
    found.push(bundled.into());
    found
}

fn usable(dir: &Path, revoked: &[&str]) -> Option<PathBuf> {
    let dir = fs::canonicalize(dir).ok()?;
    let build: UiBuild = serde_json::from_slice(&fs::read(dir.join("build.json")).ok()?).ok()?;
    if revoked.contains(&build.build.as_str()) {
        tracing::warn!(build = %build.build, "skipping a withdrawn UI build");
        return None;
    }
    if !build.runs_on(VERSION) {
        tracing::warn!(build = %build.build, os = VERSION, "skipping a UI build from another release line");
        return None;
    }
    let binary = dir.join(BINARY);
    binary.is_file().then_some(binary)
}

pub fn pick(candidates: &[PathBuf], failures: u32) -> &Path {
    let index = (failures.saturating_sub(1) / 2) as usize;
    &candidates[index.min(candidates.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(root: &Path, name: &str, version: &str) -> PathBuf {
        let dir = root.join("builds").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(BINARY), b"").unwrap();
        let info = UiBuild { build: version.into(), built: 0 };
        fs::write(dir.join("build.json"), serde_json::to_vec(&info).unwrap()).unwrap();
        dir
    }

    #[test]
    fn falls_back_from_new_to_previous_to_bundled() {
        let root = std::env::temp_dir().join(format!("innos-ui-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let line = innos_desktop_protocol::line(VERSION).unwrap();
        let newest = format!("{}.{}.2", line.0, line.1);
        let new = build(&root, "new", &newest);
        let old = build(&root, "old", &format!("{}.{}.1", line.0, line.1));
        build(&root, "future", &format!("{}.{}.0", line.0, line.1 + 1));
        std::os::unix::fs::symlink(&new, root.join("current")).unwrap();
        std::os::unix::fs::symlink(&old, root.join("previous")).unwrap();

        let all = candidates(&root, "/usr/local/bin/innos-desktop-ui".into());
        assert_eq!(all.len(), 3);
        let order: Vec<_> = (0..9).map(|failures| pick(&all, failures).to_owned()).collect();
        assert_eq!(order[0], fs::canonicalize(&new).unwrap().join(BINARY));
        assert_eq!(order[2], order[0]);
        assert_eq!(order[3], fs::canonicalize(&old).unwrap().join(BINARY));
        assert_eq!(order[5], PathBuf::from("/usr/local/bin/innos-desktop-ui"));
        assert_eq!(order[8], order[5]);

        fs::write(root.join("revoked"), format!("{newest}\n")).unwrap();
        let without_new = candidates(&root, "bundled".into());
        assert_eq!(without_new, vec![fs::canonicalize(&old).unwrap().join(BINARY), PathBuf::from("bundled")]);
        fs::remove_file(root.join("revoked")).unwrap();

        fs::remove_file(root.join("current")).unwrap();
        std::os::unix::fs::symlink(root.join("builds/future"), root.join("current")).unwrap();
        assert_eq!(candidates(&root, "bundled".into()).len(), 2);

        fs::remove_dir_all(&root).unwrap();
        assert_eq!(candidates(&root, "bundled".into()), vec![PathBuf::from("bundled")]);
    }
}
