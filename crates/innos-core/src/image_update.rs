//! A desktop release carries the image's layers. Only the layers that differ from the running image are downloaded,
//! rebuilt from the installed copy's chunks where they can be, and innos-diskd installs the image beside the
//! running one, which the next restart switches to.

use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

use sha2::{Digest, Sha256};

use crate::ship::{Manifest, Updater};

const DISK: &str = "/run/innos/disk";
const RUNNING: &str = "/run/innos/image";
const IMAGE: &str = "/usr/lib/innos/image";
const DISKD: &str = "/usr/local/bin/innos-diskd";

/// Whether this is an installed desktop, which updates its image.
pub fn supported() -> bool {
    running().is_some_and(|version| Path::new(&format!("{DISK}/@system/{version}/layers")).exists())
}

fn running() -> Option<String> {
    let version = fs::read_to_string(RUNNING).ok()?.trim().to_owned();
    (!version.is_empty() && !version.contains('/')).then_some(version)
}

/// Which image this computer runs: `amd64`, `arm64`, or `arm64-mac` for Apple silicon.
pub fn arch() -> String {
    if let Ok(image) = fs::read_to_string(IMAGE) {
        return image.trim().to_owned();
    }
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
    .to_owned()
}

/// The release's file for one of its image's layers.
pub fn file_name(arch: &str, layer: &str) -> String {
    format!("innos-desktop-{arch}-{layer}")
}

/// The layers of the release's image for `arch`, bottom first.
pub fn layers(release: &Manifest, arch: &str) -> Result<Vec<String>, String> {
    let layers: Vec<String> = release
        .meta
        .get("layers")
        .and_then(|layers| layers.get(arch))
        .and_then(|layers| serde_json::from_value(layers.clone()).ok())
        .ok_or_else(|| format!("{} has no image for {arch}", release.version))?;
    let valid = |name: &String| {
        name.ends_with(".squashfs")
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    if layers.is_empty() || !layers.iter().all(valid) {
        return Err(format!(
            "{}'s image for {arch} lists odd layers",
            release.version
        ));
    }
    Ok(layers)
}

/// Downloads the layers of `release` that the running image doesn't have into `stage`, with the list innos-diskd
/// reads. `progress` gets how far along the downloads are, from 0 to 1.
pub fn stage(
    updater: &Updater,
    release: &Manifest,
    stage: &Path,
    hashes: &Path,
    progress: &mut dyn FnMut(f32),
) -> Result<(), String> {
    let arch = arch();
    let layers = layers(release, &arch)?;
    let running = running().ok_or("this computer's image isn't known")?;
    let installed_dir = PathBuf::from(DISK).join("@system").join(&running);
    let installed: Vec<String> = fs::read_to_string(installed_dir.join("layers"))
        .map_err(|e| format!("the running image's layers aren't readable: {e}"))?
        .split_whitespace()
        .map(str::to_owned)
        .collect();

    let mut known: BTreeMap<String, String> = fs::read(hashes)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default();
    known.retain(|key, _| key.starts_with(&format!("{running}/")));
    let mut wanted = Vec::new();
    for layer in &layers {
        let update = updater
            .update(release, &file_name(&arch, layer))
            .map_err(|e| e.to_string())?;
        if installed.contains(layer) {
            let key = format!("{running}/{layer}");
            let have = match known.get(&key) {
                Some(hash) => hash.clone(),
                None => {
                    let hash = sha256(&installed_dir.join(layer))?;
                    known.insert(key, hash.clone());
                    hash
                }
            };
            if have == update.sha256() {
                continue;
            }
        }
        wanted.push((layer, update));
    }
    if let Ok(json) = serde_json::to_vec(&known) {
        let _ = fs::write(hashes, json);
    }
    if wanted.is_empty() {
        return Err(format!(
            "this computer already has the image {} comes with",
            release.version
        ));
    }

    let _ = fs::remove_dir_all(stage);
    fs::create_dir_all(stage).map_err(|e| e.to_string())?;
    let count = wanted.len() as f32;
    for (n, (layer, update)) in wanted.iter().enumerate() {
        let seeds: Vec<PathBuf> = if installed.contains(layer) {
            vec![installed_dir.join(layer)]
        } else {
            installed
                .iter()
                .map(|name| installed_dir.join(name))
                .collect()
        };
        updater
            .download_reusing(update, &stage.join(layer), &seeds, &mut |done, needed| {
                let part = if needed == 0 {
                    1.0
                } else {
                    done as f32 / needed as f32
                };
                progress((n as f32 + part) / count);
            })
            .map_err(|e| format!("downloading {layer}: {e}"))?;
    }
    fs::write(stage.join("layers"), layers.join("\n") + "\n").map_err(|e| e.to_string())
}

/// Has innos-diskd install the staged image beside the running one, outside innos's sandbox since it writes the
/// boot partitions. Returns what it printed.
pub fn install(stage: &Path) -> Result<String, String> {
    let output = Command::new("systemd-run")
        .args([
            "--unit",
            "innos-image-update",
            "--collect",
            "--quiet",
            "--wait",
            "--pipe",
            "--",
        ])
        .args([DISKD, "apply-staged"])
        .arg(stage)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("systemd-run: {e}"))?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        Ok(text)
    } else {
        Err(text
            .lines()
            .last()
            .unwrap_or("innos-diskd failed")
            .to_owned())
    }
}

/// Changes with every restart, so an update that's ready can tell whether the computer restarted since.
pub fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn sha256(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        hash.update(&buf[..read]);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_image_layers_for_an_arch() {
        let mut release: Manifest = serde_json::from_value(serde_json::json!({
            "schema": 1,
            "name": "innos-desktop",
            "version": "26.51.0",
            "files": {},
            "meta": { "layers": { "amd64": ["filesystem.squashfs", "zz-innos.squashfs"] } }
        }))
        .unwrap();
        assert_eq!(
            layers(&release, "amd64").unwrap(),
            ["filesystem.squashfs", "zz-innos.squashfs"]
        );
        assert!(layers(&release, "arm64").is_err());
        release.meta.insert(
            "layers".into(),
            serde_json::json!({ "amd64": ["../etc.squashfs"] }),
        );
        assert!(layers(&release, "amd64").is_err());
        assert_eq!(
            file_name("amd64", "zz-innos.squashfs"),
            "innos-desktop-amd64-zz-innos.squashfs"
        );
    }
}
