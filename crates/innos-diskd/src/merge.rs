use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

use crate::{
    image,
    run::{Result, run},
};

const ACCOUNTS: [&str; 4] = ["etc/passwd", "etc/group", "etc/shadow", "etc/gshadow"];
const WORK: &str = "/run/innos/merge";

/// Runs in the initrd before the root is assembled. When `version` isn't the image that booted last, it drops the
/// copies in the state that only hide the new image's files, and adds the new image's system accounts. Both are
/// safe to run again, and the previous image sees the same files either way, so falling back to it still works.
pub fn after_switch(disk: &str, version: &str) -> Result<()> {
    let booted = format!("{disk}/@state/booted");
    let previous = fs::read_to_string(&booted)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if !previous.is_empty()
        && previous != version
        && Path::new(&format!("{disk}/@system/{previous}/layers")).exists()
    {
        eprintln!("innos: carrying system settings from {previous} to {version}");
        let old = format!("{WORK}/old");
        let new = format!("{WORK}/new");
        let merged = (|| {
            mount_image(disk, &previous, &old, &format!("{WORK}/old-layers"))?;
            mount_image(disk, version, &new, &format!("{WORK}/new-layers"))?;
            merge(
                Path::new(&format!("{disk}/@state/upper")),
                Path::new(&old),
                Path::new(&new),
            )
        })();
        image::release(&old, &format!("{WORK}/old-layers"));
        image::release(&new, &format!("{WORK}/new-layers"));
        merged?;
    }
    image::write_file(&booted, &format!("{version}\n"))
}

fn mount_image(disk: &str, version: &str, at: &str, layers_at: &str) -> Result<()> {
    let dir = format!("{disk}/@system/{version}");
    let list =
        fs::read_to_string(format!("{dir}/layers")).map_err(|e| format!("image {version}: {e}"))?;
    let mut lower = Vec::new();
    for (n, layer) in list.split_whitespace().enumerate() {
        let point = format!("{layers_at}/{n}");
        fs::create_dir_all(&point).map_err(|e| e.to_string())?;
        run(
            "mount",
            &[
                "-t",
                "squashfs",
                "-o",
                "ro,loop",
                &format!("{dir}/{layer}"),
                &point,
            ],
        )?;
        lower.insert(0, point);
    }
    fs::create_dir_all(at).map_err(|e| e.to_string())?;
    if let [only] = lower.as_slice() {
        return run("mount", &["--bind", "-o", "ro", only, at]);
    }
    run(
        "mount",
        &[
            "-t",
            "overlay",
            "overlay",
            "-o",
            &format!("ro,lowerdir={}", lower.join(":")),
            at,
        ],
    )
}

pub fn merge(upper: &Path, old: &Path, new: &Path) -> Result<()> {
    let mut dropped = 0;
    prune(upper, upper, old, &mut dropped).map_err(|e| format!("{}: {e}", upper.display()))?;
    if dropped > 0 {
        eprintln!("innos: {dropped} files now come from the new image");
    }
    for name in ACCOUNTS {
        let path = upper.join(name);
        let Ok(mine) = fs::read_to_string(&path) else {
            continue;
        };
        let before = fs::read_to_string(old.join(name)).unwrap_or_default();
        let after = fs::read_to_string(new.join(name)).unwrap_or_default();
        if let Some(merged) = accounts(&mine, &before, &after) {
            fs::write(&path, merged).map_err(|e| format!("{name}: {e}"))?;
        }
    }
    Ok(())
}

fn prune(root: &Path, dir: &Path, old: &Path, dropped: &mut usize) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        let relative = path.strip_prefix(root).expect("walked from the root");
        if kind.is_dir() {
            prune(root, &path, old, dropped)?;
            continue;
        }
        if relative.starts_with("usr") || same(&path, &old.join(relative))? {
            fs::remove_file(&path)?;
            *dropped += 1;
        }
    }
    Ok(())
}

/// Whether the state's copy at `mine` is exactly the old image's file at `theirs`, so dropping it changes nothing
/// the user did.
fn same(mine: &Path, theirs: &Path) -> io::Result<bool> {
    let a = fs::symlink_metadata(mine)?;
    let Ok(b) = fs::symlink_metadata(theirs) else {
        return Ok(false);
    };
    if a.mode() != b.mode() || a.uid() != b.uid() || a.gid() != b.gid() {
        return Ok(false);
    }
    if a.file_type().is_symlink() {
        return Ok(b.file_type().is_symlink() && fs::read_link(mine)? == fs::read_link(theirs)?);
    }
    if !a.file_type().is_file() || a.len() != b.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (fs::File::open(mine)?, fs::File::open(theirs)?);
    let (mut p, mut q) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        let n = x.read(&mut p)?;
        if n == 0 {
            return Ok(true);
        }
        y.read_exact(&mut q[..n])?;
        if p[..n] != q[..n] {
            return Ok(false);
        }
    }
}

/// The state's account file with the accounts the new image added, or `None` when there are none. Accounts the
/// old image had are left alone, so ones the user removed stay removed.
fn accounts(mine: &str, old: &str, new: &str) -> Option<String> {
    let name = |line: &str| line.split(':').next().unwrap_or_default().to_owned();
    let known: HashSet<String> = mine.lines().chain(old.lines()).map(name).collect();
    let added: Vec<&str> = new
        .lines()
        .filter(|line| !line.is_empty() && !known.contains(&name(line)))
        .collect();
    if added.is_empty() {
        return None;
    }
    let mut merged = mine.to_owned();
    if !merged.is_empty() && !merged.ends_with('\n') {
        merged.push('\n');
    }
    for line in added {
        merged.push_str(line);
        merged.push('\n');
    }
    Some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_only_new_accounts() {
        let old = "root:x:0:0\nmessagebus:x:100:100\n";
        let new = "root:x:0:0\nmessagebus:x:100:100\ncolord:x:101:101\n";
        let mine = "root:x:0:0\nadam:x:1000:1000\n";
        assert_eq!(
            accounts(mine, old, new).unwrap(),
            "root:x:0:0\nadam:x:1000:1000\ncolord:x:101:101\n"
        );
        assert_eq!(accounts(mine, old, old), None);
        assert_eq!(
            accounts("root:x:0:0", "", "root:x:0:0\nnew:x:1:1\n").unwrap(),
            "root:x:0:0\nnew:x:1:1\n"
        );
    }

    #[test]
    fn drops_copies_that_only_hide_the_image() {
        let dir = std::env::temp_dir().join(format!("innos-merge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (upper, old, new) = (dir.join("upper"), dir.join("old"), dir.join("new"));
        for root in [&upper, &old, &new] {
            fs::create_dir_all(root.join("etc")).unwrap();
            fs::create_dir_all(root.join("usr/local/bin")).unwrap();
        }
        let write = |path: &Path, text: &str| fs::write(path, text).unwrap();
        write(&old.join("etc/same.conf"), "a");
        write(&upper.join("etc/same.conf"), "a");
        write(&old.join("etc/edited.conf"), "a");
        write(&upper.join("etc/edited.conf"), "b");
        write(&upper.join("etc/hostname"), "mine");
        write(&upper.join("usr/local/bin/innos"), "stale");
        write(&old.join("etc/passwd"), "root:x:0:0\n");
        write(&new.join("etc/passwd"), "root:x:0:0\ncolord:x:101:101\n");
        write(&upper.join("etc/passwd"), "root:x:0:0\nadam:x:1000:1000\n");

        merge(&upper, &old, &new).unwrap();
        assert!(!upper.join("etc/same.conf").exists());
        assert!(!upper.join("usr/local/bin/innos").exists());
        assert_eq!(
            fs::read_to_string(upper.join("etc/edited.conf")).unwrap(),
            "b"
        );
        assert_eq!(
            fs::read_to_string(upper.join("etc/hostname")).unwrap(),
            "mine"
        );
        assert_eq!(
            fs::read_to_string(upper.join("etc/passwd")).unwrap(),
            "root:x:0:0\nadam:x:1000:1000\ncolord:x:101:101\n"
        );
        merge(&upper, &old, &new).unwrap();
        assert_eq!(
            fs::read_to_string(upper.join("etc/passwd")).unwrap(),
            "root:x:0:0\nadam:x:1000:1000\ncolord:x:101:101\n"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
