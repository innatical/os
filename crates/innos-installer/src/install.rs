use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    image,
    disks::{self, BOOT, Disk, ESP, Gap, MIB, align_down, align_up},
    luks::{self, Secret},
    run::{Result, both, chroot, input, output, run},
    setup,
};

const TARGET: &str = "/run/innos/target";
const DISK: &str = "/run/innos/disk";
const LAYERS: &str = "/run/innos/layers";
const MAPPER: &str = "innatical-root";
const MEDIUM: &str = "/run/live/medium/live";

#[derive(Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum How {
    Erase,
    Free { start: u64 },
    Shrink {
        partition: String,
        size: u64,
        #[serde(default)]
        passphrase: Option<Secret>,
    },
}

#[derive(Serialize, Clone, Default)]
pub struct Status {
    pub state: State,
    pub step: Option<String>,
    pub progress: f32,
    pub error: Option<String>,
    pub recovery_key: Option<String>,
    pub encrypted: bool,
}

#[derive(Serialize, Clone, Copy, Default, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Idle,
    Running,
    Done,
    Failed,
}

struct Job {
    status: Arc<Mutex<Status>>,
}

impl Job {
    fn step(&self, step: &str, progress: f32) {
        let mut s = self.status.lock().unwrap();
        s.step = Some(step.to_owned());
        s.progress = progress;
        eprintln!("install: {step}");
    }

    fn progress(&self, progress: f32) {
        self.status.lock().unwrap().progress = progress;
    }
}

pub fn start(disk: String, how: How, status: Arc<Mutex<Status>>) -> Result<()> {
    {
        let mut s = status.lock().unwrap();
        if s.state == State::Running || s.state == State::Done {
            return Err("an install already ran".into());
        }
        *s = Status { state: State::Running, step: Some("Checking the disk".into()), ..Status::default() };
    }
    thread::spawn(move || {
        let job = Job { status: status.clone() };
        let result = install(&job, &disk, &how);
        teardown();
        let mut s = status.lock().unwrap();
        match result {
            Ok(()) => {
                s.state = State::Done;
                s.progress = 1.0;
                s.step = None;
            }
            Err(error) => {
                eprintln!("install failed: {error}");
                s.state = State::Failed;
                s.error = Some(error);
                s.recovery_key = None;
            }
        }
    });
    Ok(())
}

struct Layout {
    esp: String,
    new_esp: bool,
    boot: String,
    root: String,
}

fn install(job: &Job, path: &str, how: &How) -> Result<()> {
    let probe = disks::probe()?;
    if !probe.efi {
        return Err("Start this computer from the USB in UEFI mode to install.".into());
    }
    let disk = probe.disks.iter().find(|d| d.path == path).ok_or("That disk is gone.")?.clone();
    if disk.medium {
        return Err("That's the USB innatical OS is running from.".into());
    }
    if disk.keep && matches!(how, How::Erase) {
        return Err("Erasing a disk needs the USB installer.".into());
    }
    if disk.partitions.iter().any(|p| p.mounted && !p.setup) {
        return Err("Something on that disk is in use.".into());
    }
    job.step("Preparing the disk", 0.02);
    let layout = partition(&disk, how)?;
    let encrypted = probe.tpm;
    job.status.lock().unwrap().encrypted = encrypted;

    if layout.new_esp {
        run("mkfs.vfat", &["-F", "32", "-n", "EFI", &layout.esp])?;
    }
    run("mkfs.ext4", &["-F", "-q", "-L", "innatical-boot", &layout.boot])?;
    let device = if encrypted {
        job.step("Encrypting the disk", 0.05);
        let key = encrypt(&layout.root)?;
        job.status.lock().unwrap().recovery_key = Some(key);
        format!("/dev/mapper/{MAPPER}")
    } else {
        layout.root.clone()
    };
    run("mkfs.btrfs", &["-f", "-q", "-L", "innatical", &device])?;
    fs::create_dir_all(DISK).map_err(|e| e.to_string())?;
    run("mount", &["-t", "btrfs", "-o", "compress=zstd", &device, DISK])?;
    for subvolume in image::SUBVOLUMES {
        run("btrfs", &["subvolume", "create", &format!("{DISK}/{subvolume}")])?;
    }
    for dir in ["upper", "work"] {
        fs::create_dir_all(format!("{DISK}/@state/{dir}")).map_err(|e| e.to_string())?;
    }

    job.step("Copying innatical OS", 0.08);
    let layers = image::layers_in(MEDIUM)?;
    let version = fs::read_to_string("/usr/lib/innatical/version").map_err(|e| format!("image version: {e}"))?.trim().to_owned();
    image::store(DISK, &image::Image { version: version.clone(), layers }, |done| job.progress(0.08 + 0.6 * done))?;

    job.step("Setting up", 0.7);
    image::assemble(DISK, &version, &format!("{DISK}/@state"), TARGET, LAYERS)?;
    run("cp", &["-a", &format!("{TARGET}/home/."), &format!("{DISK}/@home/")])?;
    run("mount", &["--bind", &format!("{DISK}/@home"), &format!("{TARGET}/home")])?;
    fs::create_dir_all(format!("{TARGET}/var/lib/containers")).map_err(|e| e.to_string())?;
    run("mount", &["--bind", &format!("{DISK}/@containers"), &format!("{TARGET}/var/lib/containers")])?;
    let flatpak = format!("{TARGET}/var/lib/flatpak");
    fs::create_dir_all(&flatpak).map_err(|e| e.to_string())?;
    run("cp", &["-a", &format!("{flatpak}/."), &format!("{DISK}/@flatpak/")])?;
    run("mount", &["--bind", &format!("{DISK}/@flatpak"), &flatpak])?;
    let kernel = image::kernel(TARGET)?;
    let boot = format!("{TARGET}/boot");
    run("mount", &[&layout.boot, &boot])?;
    fs::create_dir_all(format!("{boot}/efi")).map_err(|e| e.to_string())?;
    run("mount", &[&layout.esp, &format!("{boot}/efi")])?;

    let erased = matches!(how, How::Erase);
    configure(&layout, &device, encrypted, erased)?;
    if let Some(partition) = probe.setup.as_ref().filter(|_| disk.partitions.iter().any(|p| p.setup)) {
        setup::remember(TARGET, partition)?;
    }
    job.step("Installing the boot loader", 0.85);
    image::boot_files(TARGET, &version, &kernel)?;
    image::write_menu(&boot, &[version])?;
    job.step("Finishing", 0.98);
    if probe.setup.is_some() {
        setup::forget_boot_entry();
    }
    run("sync", &[])?;
    Ok(())
}

fn partition(disk: &Disk, how: &How) -> Result<Layout> {
    let sector = disk.sector;
    if disk.table.as_deref().is_some_and(|t| t != "gpt") && !matches!(how, How::Erase) {
        return Err("Installing next to another system needs a GPT disk.".into());
    }
    let (region, esp) = match how {
        How::Erase => {
            run("wipefs", &["-a", "-q", &disk.path])?;
            run("sgdisk", &["--zap-all", &disk.path])?;
            run("sgdisk", &["-o", &disk.path])?;
            settle(&disk.path);
            let last = align_down(disk.size - 34 * sector);
            (Gap { start: MIB, size: last - MIB }, None)
        }
        How::Free { start } => {
            let gap = disk.free.iter().find(|g| g.start == *start).ok_or("That free space is gone.")?;
            (*gap, disk.esp().map(|p| p.path.clone()))
        }
        How::Shrink { partition, size, passphrase } => {
            let part = disk.partitions.iter().find(|p| &p.path == partition).ok_or("That partition is gone.")?;
            let size = align_up(*size);
            if size >= part.size {
                return Err("That size doesn't fit.".into());
            }
            match (part.fstype.as_deref(), passphrase) {
                (Some("crypto_LUKS"), Some(passphrase)) => shrink_encrypted(&part.path, passphrase, size)?,
                (Some("crypto_LUKS"), None) => return Err("Unlock that partition first.".into()),
                (fstype, _) => {
                    let min = part.shrink_to.ok_or("That partition can't be shrunk.")?;
                    if size < min {
                        return Err("That size doesn't fit.".into());
                    }
                    shrink_fs(&part.path, fstype, size)?;
                }
            }
            input("sfdisk", &["--no-reread", "-N", &part.number.to_string(), &disk.path], &format!(", {}\n", size / sector))?;
            settle(&disk.path);
            (disk.gap_after(part.start + size), disk.esp().map(|p| p.path.clone()))
        }
    };
    let need = BOOT + disks::MIN + if esp.is_some() { 0 } else { ESP };
    if region.size < need {
        return Err("There isn't enough room.".into());
    }
    let mut at = region.start / sector;
    let end = (region.start + region.size) / sector - 1;
    let mut add = |size: Option<u64>, kind: &str, name: &str| -> Result<String> {
        let last = size.map_or(end, |s| at + s / sector - 1);
        run(
            "sgdisk",
            &["-n", &format!("0:{at}:{last}"), "-t", &format!("0:{kind}"), "-c", &format!("0:{name}"), &disk.path],
        )?;
        let start = at;
        at = last + 1;
        settle(&disk.path);
        node_at(&disk.path, start)
    };
    let (esp, new_esp) = match esp {
        Some(esp) => (esp, false),
        None => (add(Some(ESP), "ef00", "EFI system partition")?, true),
    };
    let boot = add(Some(BOOT), "8300", "innatical boot")?;
    let root = add(None, "8309", "innatical")?;
    Ok(Layout { esp, new_esp, boot, root })
}

fn shrink_encrypted(node: &str, passphrase: &Secret, size: u64) -> Result<()> {
    let opened = luks::open(node, passphrase, false)?;
    let shrunk = (|| {
        if size < luks::minimum(&opened)? {
            return Err("That size doesn't fit.".to_owned());
        }
        let inner = size - opened.offset;
        shrink_fs(&opened.device, opened.fstype.as_deref(), inner)?;
        luks::resize(passphrase, inner)
    })();
    luks::close();
    shrunk
}

fn shrink_fs(device: &str, fstype: Option<&str>, size: u64) -> Result<()> {
    match fstype {
        Some("ntfs") => run("ntfsresize", &["--force", "--force", "--no-progress-bar", "--size", &size.to_string(), device]),
        Some("btrfs") => {
            let dir = "/run/innos/shrink";
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            run("mount", &["-t", "btrfs", device, dir])?;
            let resized = run("btrfs", &["filesystem", "resize", &size.to_string(), dir]);
            let _ = run("umount", &[dir]);
            resized
        }
        Some("ext4" | "ext3" | "ext2") => {
            let _ = run("e2fsck", &["-f", "-y", device]);
            run("resize2fs", &[device, &format!("{}M", size / MIB)])
        }
        _ => Err("That partition can't be shrunk.".into()),
    }
}

fn node_at(disk: &str, start: u64) -> Result<String> {
    let json: serde_json::Value =
        serde_json::from_str(&output("sfdisk", &["-J", disk])?).map_err(|e| e.to_string())?;
    json["partitiontable"]["partitions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["start"].as_u64() == Some(start))
        .and_then(|p| p["node"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| format!("couldn't find the new partition on {disk}"))
}

fn settle(disk: &str) {
    let _ = run("partx", &["-u", disk]);
    let _ = run("udevadm", &["settle"]);
    thread::sleep(Duration::from_millis(300));
}

fn encrypt(root: &str) -> Result<String> {
    let key = "/run/innos/install.key";
    let mut bytes = [0u8; 64];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .map_err(|e| e.to_string())?;
    let unlock = format!("--unlock-key-file={key}");
    let result = (|| {
        fs::write(key, bytes).map_err(|e| e.to_string())?;
        run(
            "cryptsetup",
            &["luksFormat", "--type", "luks2", "--batch-mode", "--label", "innatical", "--key-file", key, root],
        )?;
        run("systemd-cryptenroll", &[&unlock, "--tpm2-device=auto", "--tpm2-pcrs=7", root])?;
        let printed = both("systemd-cryptenroll", &[&unlock, "--recovery-key", root])?;
        let recovery = recovery_key(&printed).ok_or("couldn't read the recovery key")?;
        run("cryptsetup", &["open", "--key-file", key, "--allow-discards", root, MAPPER])?;
        run("systemd-cryptenroll", &[&unlock, "--wipe-slot=password", root])?;
        Ok(recovery)
    })();
    let _ = fs::write(key, [0u8; 64]);
    let _ = fs::remove_file(key);
    result
}

pub fn recovery_key(text: &str) -> Option<String> {
    let mut plain = String::new();
    let mut escape = false;
    for c in text.chars() {
        match (escape, c) {
            (false, '\x1b') => escape = true,
            (true, c) if c.is_ascii_alphabetic() => escape = false,
            (true, _) => {}
            (false, c) => plain.push(c),
        }
    }
    plain
        .split_whitespace()
        .find(|word| {
            let groups: Vec<&str> = word.split('-').collect();
            groups.len() == 8 && groups.iter().all(|g| g.len() == 8 && g.chars().all(|c| "cbdefghijklnrtuv".contains(c)))
        })
        .map(str::to_owned)
}

fn uuid(device: &str) -> Result<String> {
    Ok(output("blkid", &["-s", "UUID", "-o", "value", device])?.trim().to_owned())
}

fn kept_args() -> String {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    cmdline
        .split_whitespace()
        .filter(|a| ["innos.gpu=", "modprobe.blacklist=", "console="].iter().any(|p| a.starts_with(p)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn configure(layout: &Layout, device: &str, encrypted: bool, erased: bool) -> Result<()> {
    let write = |path: &str, text: &str| image::write_file(&format!("{TARGET}{path}"), text);
    write(
        "/etc/fstab",
        &format!("UUID={} /boot ext4 defaults 0 2\nUUID={} /boot/efi vfat umask=0077 0 1\n", uuid(&layout.boot)?, uuid(&layout.esp)?),
    )?;
    let mut cmdline = format!("root=UUID={} rootfstype=btrfs rootflags=compress=zstd rw {}", uuid(device)?, kept_args());
    if encrypted {
        let luks = uuid(&layout.root)?;
        cmdline = format!("rd.luks.name={luks}={MAPPER} rd.luks.options=tpm2-device=auto,discard {cmdline}");
    }
    write("/etc/innatical/installed", "")?;
    write("/etc/machine-id", "")?;
    let _ = fs::remove_file(format!("{TARGET}/var/lib/dbus/machine-id"));
    let _ = fs::remove_dir_all(format!("{TARGET}/etc/systemd/system/serial-getty@ttyAMA0.service.d"));

    let boot = format!("{TARGET}/boot");
    image::Settings { cmdline, menu: !erased }.write(&boot)?;
    let theme = format!("{boot}/grub/themes/innatical");
    fs::create_dir_all(&theme).map_err(|e| e.to_string())?;
    run("cp", &["-a", &format!("{TARGET}/usr/share/innatical/grub-theme/."), &theme])?;

    image::bind_system(TARGET)?;
    let target = match std::env::consts::ARCH {
        "aarch64" => "arm64-efi",
        _ => "x86_64-efi",
    };
    let removable = if erased { "--force-extra-removable" } else { "" };
    chroot(
        TARGET,
        &format!(
            r#"
passwd -l root >/dev/null
rm -f /etc/ssh/ssh_host_*
ssh-keygen -A >/dev/null 2>&1 || true
grub-install --target={target} --efi-directory=/boot/efi --bootloader-id=innatical --uefi-secure-boot --recheck {removable}
"#
        ),
    )?;
    Ok(())
}

fn teardown() {
    image::release(TARGET, LAYERS);
    let _ = run("umount", &["-R", DISK]);
    if Path::new(&format!("/dev/mapper/{MAPPER}")).exists() {
        let _ = run("cryptsetup", &["close", MAPPER]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_recovery_key() {
        let printed = "A secret recovery key has been generated for this volume:\n\n    🔐 \x1b[1mcbdefghi-jklnrtuv-cbdefghi-jklnrtuv-cbdefghi-jklnrtuv-cbdefghi-jklnrtuv\x1b[0m\n";
        assert_eq!(recovery_key(printed).as_deref(), Some("cbdefghi-jklnrtuv-cbdefghi-jklnrtuv-cbdefghi-jklnrtuv-cbdefghi-jklnrtuv"));
        assert_eq!(recovery_key("nothing here"), None);
    }
}
