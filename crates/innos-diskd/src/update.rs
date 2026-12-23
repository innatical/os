use std::{fs, path::Path};

use crate::{
    boot,
    image::{self, Image},
    run::{Result, run},
};

const DISK: &str = "/run/innos/disk";
const ISO: &str = "/run/innos/update-iso";
const ESP: &str = "/efi";
const XBOOTLDR: &str = "/boot";

pub fn current() -> Option<String> {
    Some(
        fs::read_to_string("/run/innos/image")
            .ok()?
            .trim()
            .to_owned(),
    )
    .filter(|v| !v.is_empty())
}

pub fn apply(iso: &str) -> Result<String> {
    let current = current().ok_or("this isn't an installed innaticalOS")?;
    if !Path::new(&format!("{DISK}/@system")).exists() {
        return Err(format!("{DISK} isn't mounted"));
    }
    fs::create_dir_all(ISO).map_err(|e| e.to_string())?;
    run("mount", &["-o", "ro,loop", iso, ISO])?;
    let result = (|| {
        let layers = image::layers_in(&format!("{ISO}/live"))?;
        let version = image::image_version(&layers)?;
        if version == current || image::versions(DISK).contains(&version) {
            return Err(format!("{version} is already installed"));
        }
        eprintln!("installing {version} next to {current}");
        let mut shown = 0;
        image::store(
            DISK,
            &Image {
                version: version.clone(),
                layers,
            },
            |done| {
                let percent = (done * 100.0) as i32;
                if percent >= shown + 10 {
                    shown = percent;
                    eprintln!("copied {percent}%");
                }
            },
        )?;
        switch_to(&current, &version)?;
        Ok(version)
    })();
    let _ = run("umount", &[ISO]);
    result
}

pub fn apply_layer(layer: &str) -> Result<String> {
    let current = current().ok_or("this isn't an installed innaticalOS")?;
    let list = fs::read_to_string(format!("{DISK}/@system/{current}/layers"))
        .map_err(|e| format!("{DISK} isn't mounted: {e}"))?;
    let name = Path::new(layer)
        .file_name()
        .ok_or("bad layer name")?
        .to_string_lossy()
        .into_owned();
    if !list.split_whitespace().any(|n| n == name) {
        return Err(format!("{current} has no layer called {name}"));
    }
    let staged = format!(
        "{}/innos-layer-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&staged);
    fs::create_dir_all(&staged).map_err(|e| e.to_string())?;
    let result = fs::copy(layer, format!("{staged}/{name}"))
        .map_err(|e| format!("{layer}: {e}"))
        .and_then(|_| image::write_file(&format!("{staged}/layers"), &list))
        .and_then(|()| apply_staged(&staged));
    let _ = fs::remove_dir_all(&staged);
    result
}

/// Installs the image `dir/layers` lists. Each layer is taken from `dir` when it's there, and otherwise from the
/// running image, which has to have it under the same name.
pub fn apply_staged(dir: &str) -> Result<String> {
    let current = current().ok_or("this isn't an installed innaticalOS")?;
    let from = format!("{DISK}/@system/{current}");
    let have = fs::read_to_string(format!("{from}/layers"))
        .map_err(|e| format!("{DISK} isn't mounted: {e}"))?;
    let list =
        fs::read_to_string(format!("{dir}/layers")).map_err(|e| format!("{dir}/layers: {e}"))?;
    let names: Vec<&str> = list.split_whitespace().collect();
    if names.is_empty() || names.iter().any(|n| n.contains('/') || n.starts_with('.')) {
        return Err(format!("{dir}/layers doesn't list layers"));
    }
    let mut sources = Vec::new();
    for name in &names {
        let staged = format!("{dir}/{name}");
        if Path::new(&staged).exists() {
            sources.push((staged, false));
        } else if have.split_whitespace().any(|n| n == *name) {
            sources.push((format!("{from}/{name}"), true));
        } else {
            return Err(format!(
                "{name} isn't staged, and {current} doesn't have it"
            ));
        }
    }
    let paths: Vec<String> = sources.iter().map(|(path, _)| path.clone()).collect();
    let version = image::image_version(&paths)?;
    if version == current || image::versions(DISK).contains(&version) {
        return Err(format!("{version} is already installed"));
    }
    eprintln!("installing {version} next to {current}");
    let dir_to = format!("{DISK}/@system/{version}");
    let partial = format!("{dir_to}.partial");
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
    for (name, (path, kept)) in names.iter().zip(&sources) {
        let to = format!("{partial}/{name}");
        if *kept {
            fs::hard_link(path, &to).map_err(|e| format!("{name}: {e}"))?;
        } else {
            fs::copy(path, &to).map_err(|e| format!("{path}: {e}"))?;
            fs::File::open(&to)
                .and_then(|f| f.sync_all())
                .map_err(|e| e.to_string())?;
        }
    }
    image::write_file(&format!("{partial}/layers"), &(names.join("\n") + "\n"))?;
    fs::rename(&partial, &dir_to).map_err(|e| e.to_string())?;
    switch_to(&current, &version)?;
    Ok(version)
}

fn switch_to(current: &str, version: &str) -> Result<()> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    image::snapshot(DISK, &format!("state-{current}-{stamp}"))?;
    let dir = format!("{DISK}/@system/{version}");
    let list =
        fs::read_to_string(format!("{dir}/layers")).map_err(|e| format!("image {version}: {e}"))?;
    let layers: Vec<String> = list
        .split_whitespace()
        .map(|l| format!("{dir}/{l}"))
        .collect();
    let source = boot::Source::Layers(&layers);
    boot::install_loader(&source, ESP, boot::has_fallback(ESP))?;
    boot::install_device_trees(&source, ESP)?;
    boot::install_uki(&source, XBOOTLDR, version)?;
    let keep = vec![version.to_owned(), current.to_owned()];
    boot::prune(XBOOTLDR, &keep);
    image::prune(DISK, &keep);
    run("sync", &[])
}
