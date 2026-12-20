use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

use crate::run::{Result, output, run};

pub const SUBVOLUMES: [&str; 6] = ["@system", "@state", "@home", "@containers", "@flatpak", "@snapshots"];

pub struct Image {
    pub version: String,
    pub layers: Vec<String>,
}

pub fn write_file(path: &str, text: &str) -> Result<()> {
    if let Some(parent) = Path::new(path).parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    fs::write(path, text).map_err(|e| format!("{path}: {e}"))
}

pub fn store(disk: &str, image: &Image, mut progress: impl FnMut(f32)) -> Result<()> {
    let dir = format!("{disk}/@system/{}", image.version);
    let partial = format!("{dir}.partial");
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
    let total: u64 = image.layers.iter().map(|l| fs::metadata(l).map_or(0, |m| m.len())).sum::<u64>().max(1);
    let mut done = 0u64;
    let mut names = Vec::new();
    for layer in &image.layers {
        let name = Path::new(layer).file_name().ok_or("bad layer name")?.to_string_lossy().into_owned();
        let mut from = fs::File::open(layer).map_err(|e| format!("{layer}: {e}"))?;
        let mut to = fs::File::create(format!("{partial}/{name}")).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 4 << 20];
        loop {
            let n = from.read(&mut buf).map_err(|e| format!("{layer}: {e}"))?;
            if n == 0 {
                break;
            }
            to.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            done += n as u64;
            progress(done as f32 / total as f32);
        }
        to.sync_all().map_err(|e| e.to_string())?;
        names.push(name);
    }
    write_file(&format!("{partial}/layers"), &(names.join("\n") + "\n"))?;
    let _ = fs::remove_dir_all(&dir);
    fs::rename(&partial, &dir).map_err(|e| e.to_string())
}

pub fn versions(disk: &str) -> Vec<String> {
    let mut found: Vec<String> = fs::read_dir(format!("{disk}/@system"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.ends_with(".partial") && Path::new(&format!("{disk}/@system/{name}/layers")).exists())
        .collect();
    found.sort();
    found.reverse();
    found
}

pub fn assemble(disk: &str, version: &str, upper: &str, at: &str, layers_at: &str) -> Result<()> {
    let dir = format!("{disk}/@system/{version}");
    let list = fs::read_to_string(format!("{dir}/layers")).map_err(|e| format!("image {version}: {e}"))?;
    let mut lower = Vec::new();
    for (n, layer) in list.split_whitespace().enumerate() {
        let point = format!("{layers_at}/{n}");
        fs::create_dir_all(&point).map_err(|e| e.to_string())?;
        run("mount", &["-t", "squashfs", "-o", "ro,loop", &format!("{dir}/{layer}"), &point])?;
        lower.insert(0, point);
    }
    fs::create_dir_all(at).map_err(|e| e.to_string())?;
    run(
        "mount",
        &["-t", "overlay", "overlay", "-o", &format!("lowerdir={},upperdir={upper}/upper,workdir={upper}/work", lower.join(":")), at],
    )
}

pub fn release(at: &str, layers_at: &str) {
    let _ = run("umount", &["-R", at]);
    let _ = run("umount", &["-R", "-l", at]);
    if let Ok(entries) = fs::read_dir(layers_at) {
        for entry in entries.flatten() {
            let _ = run("umount", &[&entry.path().to_string_lossy()]);
        }
    }
}

pub fn bind_system(root: &str) -> Result<()> {
    for (from, to) in [("/dev", "dev"), ("/proc", "proc"), ("/sys", "sys"), ("/run/udev", "run/udev")] {
        let to = format!("{root}/{to}");
        fs::create_dir_all(&to).map_err(|e| e.to_string())?;
        run("mount", &["--rbind", from, &to])?;
        run("mount", &["--make-rslave", &to])?;
    }
    Ok(())
}

pub fn prune(disk: &str, keep: &[String]) {
    for version in versions(disk) {
        if !keep.contains(&version) {
            let _ = fs::remove_dir_all(format!("{disk}/@system/{version}"));
        }
    }
}

pub fn snapshot(disk: &str, name: &str) -> Result<()> {
    run("btrfs", &["subvolume", "snapshot", "-r", &format!("{disk}/@state"), &format!("{disk}/@snapshots/{name}")])
}

pub fn image_version(layers: &[String]) -> Result<String> {
    for layer in layers.iter().rev() {
        if let Ok(text) = output("unsquashfs", &["-cat", layer, "usr/lib/innatical/version"]) {
            let text = text.trim();
            if !text.is_empty() {
                return Ok(text.to_owned());
            }
        }
    }
    Err("the image has no version".into())
}

pub fn layers_in(dir: &str) -> Result<Vec<String>> {
    if let Ok(module) = fs::read_to_string(format!("{dir}/filesystem.module")) {
        let found: Vec<String> =
            module.split_whitespace().map(|name| format!("{dir}/{name}")).filter(|p| Path::new(p).exists()).collect();
        if !found.is_empty() {
            return Ok(found);
        }
    }
    let mut found: Vec<String> = fs::read_dir(dir)
        .map_err(|e| format!("{dir}: {e}"))?
        .flatten()
        .map(|e| e.path().to_string_lossy().into_owned())
        .filter(|p| p.ends_with(".squashfs"))
        .collect();
    found.sort();
    Ok(found)
}
