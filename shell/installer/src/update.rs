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
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        image::snapshot(DISK, &format!("state-{current}-{stamp}"))?;
        boot_files(&version)?;
        let keep = vec![version.clone(), current.clone()];
        image::write_menu("/boot", &keep)?;
        image::prune(DISK, "/boot", &keep);
        Ok(version)
    })();
    let _ = run("umount", &[ISO]);
    result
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
