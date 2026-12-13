use std::{fs, path::Path};

use crate::{
    image::{self, Image},
    run::{Result, run},
};

const DISK: &str = "/run/innatical/disk";
const ISO: &str = "/run/innos/update-iso";
const SCRATCH: &str = "/run/innos/update-scratch";
const TARGET: &str = "/run/innos/update-root";
const LAYERS: &str = "/run/innos/update-layers";

pub fn current() -> Option<String> {
    let cmdline = fs::read_to_string("/proc/cmdline").ok()?;
    cmdline.split_whitespace().find_map(|a| a.strip_prefix("innatical.image=")).map(str::to_owned)
}

pub fn apply(iso: &str) -> Result<String> {
    let current = current().ok_or("this isn't an installed innatical OS")?;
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
        image::store(DISK, &Image { version: version.clone(), layers }, |done| {
            let percent = (done * 100.0) as i32;
            if percent >= shown + 10 {
                shown = percent;
                eprintln!("copied {percent}%");
            }
        })?;
        switch_to(&current, &version)?;
        Ok(version)
    })();
    let _ = run("umount", &[ISO]);
    result
}

pub fn apply_layer(layer: &str) -> Result<String> {
    let current = current().ok_or("this isn't an installed innatical OS")?;
    let from = format!("{DISK}/@system/{current}");
    let list = fs::read_to_string(format!("{from}/layers")).map_err(|e| format!("{DISK} isn't mounted: {e}"))?;
    let name = Path::new(layer).file_name().ok_or("bad layer name")?.to_string_lossy().into_owned();
    if !list.split_whitespace().any(|n| n == name) {
        return Err(format!("{current} has no layer called {name}"));
    }
    let version = image::image_version(&[layer.to_owned()])?;
    if version == current || image::versions(DISK).contains(&version) {
        return Err(format!("{version} is already installed"));
    }
    eprintln!("installing {version} next to {current}");
    let dir = format!("{DISK}/@system/{version}");
    let partial = format!("{dir}.partial");
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
    for kept in list.split_whitespace().filter(|n| *n != name) {
        fs::hard_link(format!("{from}/{kept}"), format!("{partial}/{kept}")).map_err(|e| format!("{kept}: {e}"))?;
    }
    fs::copy(layer, format!("{partial}/{name}")).map_err(|e| format!("{layer}: {e}"))?;
    fs::File::open(format!("{partial}/{name}")).and_then(|f| f.sync_all()).map_err(|e| e.to_string())?;
    image::write_file(&format!("{partial}/layers"), &list)?;
    fs::rename(&partial, &dir).map_err(|e| e.to_string())?;
    switch_to(&current, &version)?;
    Ok(version)
}

fn switch_to(current: &str, version: &str) -> Result<()> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    image::snapshot(DISK, &format!("state-{current}-{stamp}"))?;
    boot_files(version)?;
    let keep = vec![version.to_owned(), current.to_owned()];
    image::write_menu("/boot", &keep)?;
    image::prune(DISK, "/boot", &keep);
    Ok(())
}

fn boot_files(version: &str) -> Result<()> {
    fs::create_dir_all(SCRATCH).map_err(|e| e.to_string())?;
    run("mount", &["-t", "tmpfs", "tmpfs", SCRATCH])?;
    let result = (|| {
        for dir in ["upper", "work"] {
            fs::create_dir_all(format!("{SCRATCH}/{dir}")).map_err(|e| e.to_string())?;
        }
        image::assemble(DISK, version, SCRATCH, TARGET, LAYERS)?;
        let kernel = image::kernel(TARGET)?;
        run("mount", &["--bind", "/boot", &format!("{TARGET}/boot")])?;
        image::bind_system(TARGET)?;
        image::boot_files(TARGET, version, &kernel)
    })();
    image::release(TARGET, LAYERS);
    let _ = run("umount", &[SCRATCH]);
    result
}
