use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

use crate::run::{Result, output, run};

pub const SUBVOLUMES: [&str; 6] = ["@system", "@state", "@home", "@containers", "@flatpak", "@snapshots"];
const KEEP: usize = 2;

pub struct Image {
    pub version: String,
    pub layers: Vec<String>,
}

pub struct Settings {
    pub cmdline: String,
    pub menu: bool,
}

impl Settings {
    pub fn read(boot: &str) -> Result<Self> {
        let text = fs::read_to_string(format!("{boot}/innatical/settings")).map_err(|e| format!("boot settings: {e}"))?;
        let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{name}="))).unwrap_or("").to_owned();
        Ok(Self { cmdline: field("cmdline"), menu: field("menu") == "show" })
    }

    pub fn write(&self, boot: &str) -> Result<()> {
        let menu = if self.menu { "show" } else { "hidden" };
        write_file(&format!("{boot}/innatical/settings"), &format!("cmdline={}\nmenu={menu}\n", self.cmdline))
    }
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

pub fn kernel(root: &str) -> Result<(String, String)> {
    let mut found: Vec<String> = fs::read_dir(format!("{root}/boot"))
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("vmlinuz-"))
        .collect();
    found.sort();
    let name = found.pop().ok_or("the image has no kernel")?;
    let version = name.trim_start_matches("vmlinuz-").to_owned();
    let copy = format!("/run/innos/vmlinuz-{version}");
    fs::copy(format!("{root}/boot/{name}"), &copy).map_err(|e| e.to_string())?;
    Ok((version, copy))
}

pub fn boot_files(root: &str, version: &str, kernel: &(String, String)) -> Result<()> {
    let dir = format!("{root}/boot/innatical/{version}");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    fs::copy(&kernel.1, format!("{dir}/vmlinuz")).map_err(|e| e.to_string())?;
    crate::run::chroot(root, &format!("dracut --force /boot/innatical/{version}/initrd.img {}", kernel.0))?;
    Ok(())
}

pub fn prune(disk: &str, boot: &str, keep: &[String]) {
    for version in versions(disk) {
        if !keep.contains(&version) {
            let _ = fs::remove_dir_all(format!("{disk}/@system/{version}"));
            let _ = fs::remove_dir_all(format!("{boot}/innatical/{version}"));
        }
    }
}

pub fn snapshot(disk: &str, name: &str) -> Result<()> {
    run("btrfs", &["subvolume", "snapshot", "-r", &format!("{disk}/@state"), &format!("{disk}/@snapshots/{name}")])
}

pub fn menu(versions: &[String], settings: &Settings, windows: bool) -> String {
    let theme = "/grub/themes/innatical";
    let mut cfg = format!(
        r##"if [ "${{grub_platform}}" = "efi" ]; then
	insmod efi_gop
fi
insmod gfxterm
insmod png
set gfxmode=1920x1080,auto
set gfxpayload=keep
terminal_output gfxterm
background_color "#f4f8ff"
background_image -m center {theme}/splash.png
set theme={theme}/theme.txt
set default=0
"##
    );
    if settings.menu || windows {
        cfg.push_str("set timeout_style=menu\nset timeout=5\n");
    } else {
        cfg.push_str("set timeout_style=hidden\nset timeout=0\ninsmod keystatus\nif keystatus --shift; then\n\tset timeout_style=menu\n\tset timeout=-1\nfi\n");
    }
    let args = "quiet loglevel=3 systemd.show_status=false rd.udev.log_level=3 udev.log_level=3 vt.global_cursor_default=0";
    for (index, version) in versions.iter().take(KEEP).enumerate() {
        let (title, class) = if index == 0 { ("innatical OS", "os") } else { ("innatical OS, previous version", "previous") };
        cfg.push_str(&format!(
            "menuentry \"{title}\" --class innatical-{class} {{\n\tlinux /innatical/{version}/vmlinuz {} {args} innatical.image={version}\n\tinitrd /innatical/{version}/initrd.img\n}}\n",
            settings.cmdline
        ));
    }
    if windows {
        cfg.push_str("menuentry \"Windows\" --class innatical-windows {\n\tinsmod chain\n\tsearch --no-floppy --file --set=root /EFI/Microsoft/Boot/bootmgfw.efi\n\tchainloader /EFI/Microsoft/Boot/bootmgfw.efi\n}\n");
    }
    cfg.push_str("if [ \"${grub_platform}\" = \"efi\" ]; then\n\tmenuentry \"Firmware settings\" --class innatical-firmware {\n\t\tfwsetup\n\t}\nfi\n");
    cfg
}

pub fn write_menu(boot: &str, versions: &[String]) -> Result<()> {
    let settings = Settings::read(boot)?;
    let windows = Path::new(&format!("{boot}/efi/EFI/Microsoft/Boot/bootmgfw.efi")).exists();
    write_file(&format!("{boot}/grub/grub.cfg"), &menu(versions, &settings, windows))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_lists_current_previous_and_windows() {
        let settings = Settings { cmdline: "root=UUID=abc rw".into(), menu: false };
        let versions = vec!["20261207.1".to_owned(), "20261206.1".to_owned(), "20261205.1".to_owned()];
        let hidden = menu(&versions, &settings, false);
        assert!(hidden.contains("timeout_style=hidden"));
        assert!(hidden.contains("linux /innatical/20261207.1/vmlinuz root=UUID=abc rw quiet"));
        assert!(hidden.contains("innatical.image=20261207.1\n"));
        assert!(hidden.contains("previous version"));
        assert!(!hidden.contains("20261205.1"));
        assert!(!hidden.contains("Windows"));
        let shown = menu(&versions[..1], &settings, true);
        assert!(shown.contains("timeout=5"));
        assert!(shown.contains("bootmgfw.efi"));
        assert!(!shown.contains("previous version"));
    }
}
