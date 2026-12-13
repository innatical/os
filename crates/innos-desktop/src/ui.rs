use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use innos_desktop_protocol::UiBuild;

pub const UPDATES: &str = "/var/lib/innatical/shell-ui";
const BINARY: &str = "innos-desktop-ui";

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
    if !build.compatible() {
        tracing::warn!(build = %build.build, protocol = build.protocol, "skipping a UI build this shell can't talk to");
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

    fn build(root: &Path, name: &str, protocol: u32) -> PathBuf {
        let dir = root.join("builds").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(BINARY), b"").unwrap();
        let info = UiBuild { build: name.into(), protocol, built: 0 };
        fs::write(dir.join("build.json"), serde_json::to_vec(&info).unwrap()).unwrap();
        dir
    }

    #[test]
    fn falls_back_from_new_to_previous_to_bundled() {
        let root = std::env::temp_dir().join(format!("innos-ui-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let new = build(&root, "new", innos_desktop_protocol::VERSION);
        let old = build(&root, "old", innos_desktop_protocol::VERSION);
        build(&root, "future", innos_desktop_protocol::VERSION + 1);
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

        fs::write(root.join("revoked"), "new\n").unwrap();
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
