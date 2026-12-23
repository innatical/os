use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    boot,
    disks::{self, BOOT, Disk, ESP, Gap, MIB, align_down, align_up},
    eventlog, image,
    luks::{self, Secret},
    passwords, recovery,
    run::{Result, chroot, input, output, run},
    setup, unlock,
};

pub const TARGET: &str = "/run/innos/target";
pub const DISK: &str = "/run/innos/disk";
pub const LAYERS: &str = "/run/innos/layers";
pub const MAPPER: &str = "innos-root";
pub const MEDIUM: &str = "/run/live/medium/live";

#[derive(Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum How {
    Erase,
    Free {
        start: u64,
    },
    Shrink {
        partition: String,
        size: u64,
        #[serde(default)]
        passphrase: Option<Secret>,
    },
}

#[derive(Clone, Default)]
pub struct Typing {
    pub password: Option<Secret>,
    pub keyboard: Option<String>,
}

#[derive(Serialize, Clone, Default)]
pub struct Status {
    pub state: State,
    pub kind: Kind,
    pub step: Option<String>,
    pub progress: f32,
    pub error: Option<String>,
    pub recovery_key: Option<String>,
    pub encrypted: bool,
    pub mok: bool,
}

#[derive(Serialize, Clone, Copy, Default, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Install,
    Update,
    Repair,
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

pub struct Job {
    pub status: Arc<Mutex<Status>>,
}

impl Job {
    pub fn begin(status: &Arc<Mutex<Status>>, kind: Kind, step: &str) -> Result<Self> {
        let mut s = status.lock().unwrap();
        if s.state == State::Running || s.state == State::Done {
            return Err(
                "something already ran from this USB. Restart to do something else.".into(),
            );
        }
        *s = Status {
            state: State::Running,
            kind,
            step: Some(step.into()),
            ..Status::default()
        };
        Ok(Self {
            status: status.clone(),
        })
    }

    pub fn step(&self, step: &str, progress: f32) {
        let mut s = self.status.lock().unwrap();
        s.step = Some(step.to_owned());
        s.progress = progress;
        eprintln!("{step}");
    }

    pub fn progress(&self, progress: f32) {
        self.status.lock().unwrap().progress = progress;
    }

    pub fn finish(&self, result: Result<()>) {
        let mut s = self.status.lock().unwrap();
        match result {
            Ok(()) => {
                s.state = State::Done;
                s.progress = 1.0;
                s.step = None;
            }
            Err(error) => {
                eprintln!("failed: {error}");
                s.state = State::Failed;
                s.error = Some(error);
                s.recovery_key = None;
            }
        }
    }
}

pub fn start(
    disk: String,
    how: How,
    typing: Typing,
    status: Arc<Mutex<Status>>,
) -> Result<()> {
    let job = Job::begin(&status, Kind::Install, "Checking the disk")?;
    thread::spawn(move || {
        let result = install(&job, &disk, &how, &typing);
        teardown();
        job.finish(result);
    });
    Ok(())
}

struct Layout {
    esp: String,
    new_esp: bool,
    boot: String,
    root: String,
}

fn install(job: &Job, path: &str, how: &How, typing: &Typing) -> Result<()> {
    let probe = disks::probe()?;
    if !probe.efi {
        return Err("Start this computer from the USB in UEFI mode to install.".into());
    }
    let disk = probe
        .disks
        .iter()
        .find(|d| d.path == path)
        .ok_or("That disk is gone.")?
        .clone();
    if disk.medium {
        return Err("That's the USB innaticalOS is running from.".into());
    }
    if disk.mac && matches!(how, How::Erase) {
        return Err("This disk has what the Mac needs to start, so it can't be erased.".into());
    }
    if disks::system_esp().is_some() && disk.esp().is_none() {
        return Err("On a Mac, choose the internal disk innaticalOS setup made room on.".into());
    }
    if disks::system_esp().is_some() && !Path::new("/").join(boot::DEVICE_TREES).exists() {
        return Err(
            "This USB isn't for Macs. Make one with the Mac version of innaticalOS.".into(),
        );
    }
    if disk.keep && matches!(how, How::Erase) {
        return Err("Erasing a disk needs the USB installer.".into());
    }
    if disk.partitions.iter().any(|p| p.mounted && !p.setup) {
        return Err("Something on that disk is in use.".into());
    }
    if !probe.unlocks_itself {
        let password = typing.password.as_ref().map(Secret::text);
        passwords::check(password.unwrap_or_default())?;
    }
    if typing
        .keyboard
        .as_deref()
        .is_some_and(|layout| !passwords::valid_layout(layout))
    {
        return Err("That isn't a keyboard layout.".into());
    }
    job.step("Preparing the disk", 0.02);
    let layout = partition(&disk, how)?;

    if layout.new_esp {
        run("mkfs.vfat", &["-F", "32", "-n", "EFI", &layout.esp])?;
    }
    if layout.boot != layout.esp {
        run("mkfs.vfat", &["-F", "32", "-n", "INNOS-BOOT", &layout.boot])?;
    }
    job.step("Encrypting the disk", 0.05);
    let (recovery, mut disk_key) = encrypt(&layout.root, probe.unlocks_itself, typing)?;
    {
        let mut status = job.status.lock().unwrap();
        status.encrypted = true;
        status.recovery_key = Some(recovery);
    }
    let device = format!("/dev/mapper/{MAPPER}");
    run("mkfs.btrfs", &["-f", "-q", "-L", "innos", &device])?;
    fs::create_dir_all(DISK).map_err(|e| e.to_string())?;
    run(
        "mount",
        &["-t", "btrfs", "-o", "compress=zstd", &device, DISK],
    )?;
    for subvolume in image::SUBVOLUMES {
        run(
            "btrfs",
            &["subvolume", "create", &format!("{DISK}/{subvolume}")],
        )?;
    }
    for dir in ["upper", "work"] {
        fs::create_dir_all(format!("{DISK}/@state/{dir}")).map_err(|e| e.to_string())?;
    }

    job.step("Copying innaticalOS", 0.08);
    let layers = image::layers_in(MEDIUM)?;
    let version = fs::read_to_string("/usr/lib/innos/version")
        .map_err(|e| format!("image version: {e}"))?
        .trim()
        .to_owned();
    image::store(
        DISK,
        &image::Image {
            version: version.clone(),
            layers,
        },
        |done| job.progress(0.08 + 0.6 * done),
    )?;

    job.step("Setting up", 0.7);
    image::assemble(DISK, &version, &format!("{DISK}/@state"), TARGET, LAYERS)?;
    run(
        "cp",
        &["-a", &format!("{TARGET}/home/."), &format!("{DISK}/@home/")],
    )?;
    run(
        "mount",
        &[
            "--bind",
            &format!("{DISK}/@home"),
            &format!("{TARGET}/home"),
        ],
    )?;
    fs::create_dir_all(format!("{TARGET}/var/lib/containers")).map_err(|e| e.to_string())?;
    run(
        "mount",
        &[
            "--bind",
            &format!("{DISK}/@containers"),
            &format!("{TARGET}/var/lib/containers"),
        ],
    )?;
    let flatpak = format!("{TARGET}/var/lib/flatpak");
    fs::create_dir_all(&flatpak).map_err(|e| e.to_string())?;
    run(
        "cp",
        &["-a", &format!("{flatpak}/."), &format!("{DISK}/@flatpak/")],
    )?;
    run("mount", &["--bind", &format!("{DISK}/@flatpak"), &flatpak])?;
    let boot = format!("{TARGET}/boot");
    run("mount", &[&layout.boot, &boot])?;
    let esp = format!("{TARGET}/efi");
    fs::create_dir_all(&esp).map_err(|e| e.to_string())?;
    run("mount", &[&layout.esp, &esp])?;

    configure(&layout)?;
    let stored = recovery::store_disk_key(TARGET, &disk_key);
    disk_key.fill(0);
    stored?;
    if let Some(layout) = &typing.keyboard {
        passwords::save_layout(TARGET, layout)?;
    }
    if let Some(partition) = probe
        .setup
        .as_ref()
        .filter(|_| disk.partitions.iter().any(|p| p.setup))
    {
        setup::remember(TARGET, partition)?;
    }
    job.step("Installing the boot loader", 0.85);
    let source = boot::Source::Root(TARGET);
    let removable = matches!(how, How::Erase) || disks::system_esp().is_some();
    boot::install_loader(&source, &esp, removable)?;
    boot::install_device_trees(&source, &esp)?;
    boot::install_uki(&source, &boot, &version)?;
    boot::boot_entry(&disk.path, partition_number(&layout.esp)?)?;
    if probe.secure_boot {
        job.status.lock().unwrap().mok =
            boot::request_mok(&format!("{TARGET}/usr/share/innos/secure-boot.der"))?;
    }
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
            (
                Gap {
                    start: MIB,
                    size: last - MIB,
                },
                None,
            )
        }
        How::Free { start } => {
            let gap = disk
                .free
                .iter()
                .find(|g| g.start == *start)
                .ok_or("That free space is gone.")?;
            (*gap, disk.esp().map(|p| p.path.clone()))
        }
        How::Shrink {
            partition,
            size,
            passphrase,
        } => {
            let part = disk
                .partitions
                .iter()
                .find(|p| &p.path == partition)
                .ok_or("That partition is gone.")?;
            let size = align_up(*size);
            if size >= part.size {
                return Err("That size doesn't fit.".into());
            }
            match (part.fstype.as_deref(), passphrase) {
                (Some("crypto_LUKS"), Some(passphrase)) => {
                    shrink_encrypted(&part.path, passphrase, size)?
                }
                (Some("crypto_LUKS"), None) => return Err("Unlock that partition first.".into()),
                (fstype, _) => {
                    let min = part.shrink_to.ok_or("That partition can't be shrunk.")?;
                    if size < min {
                        return Err("That size doesn't fit.".into());
                    }
                    shrink_fs(&part.path, fstype, size)?;
                }
            }
            input(
                "sfdisk",
                &["--no-reread", "-N", &part.number.to_string(), &disk.path],
                &format!(", {}\n", size / sector),
            )?;
            settle(&disk.path);
            (
                disk.gap_after(part.start + size),
                disk.esp().map(|p| p.path.clone()),
            )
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
            &[
                "-n",
                &format!("0:{at}:{last}"),
                "-t",
                &format!("0:{kind}"),
                "-c",
                &format!("0:{name}"),
                &disk.path,
            ],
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
    let boot = if disks::system_esp().is_some() {
        esp.clone()
    } else {
        add(Some(BOOT), "ea00", "innaticalOS boot")?
    };
    let root = add(None, "8309", "innos")?;
    Ok(Layout {
        esp,
        new_esp,
        boot,
        root,
    })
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
        Some("ntfs") => run(
            "ntfsresize",
            &[
                "--force",
                "--force",
                "--no-progress-bar",
                "--size",
                &size.to_string(),
                device,
            ],
        ),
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

/// The TPM isn't enrolled against this USB's boot chain; the disk key stays so an admin can replace the recovery key.
fn encrypt(root: &str, tpm: bool, typing: &Typing) -> Result<(String, [u8; 64])> {
    let key = "/run/innos/install.key";
    let mut bytes = [0u8; 64];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .map_err(|e| e.to_string())?;
    let unlock = format!("--unlock-key-file={key}");
    let public = format!("--tpm2-public-key={}", unlock::IMAGE_PCR_KEY);
    let result = (|| {
        fs::write(key, bytes).map_err(|e| e.to_string())?;
        run(
            "cryptsetup",
            &[
                "luksFormat",
                "--type",
                "luks2",
                "--batch-mode",
                "--label",
                "innos",
                // The key is 512 random bits, so slow hashing adds nothing.
                "--pbkdf",
                "pbkdf2",
                "--pbkdf-force-iterations",
                "1000",
                "--key-file",
                key,
                root,
            ],
        )?;
        let recovery = recovery::enroll(root, key)?;
        if tpm {
            seal_predicted(root, &unlock, &public);
        } else {
            let password = typing.password.as_ref().map(Secret::text);
            passwords::add(root, key, password.unwrap_or_default(), None)?;
            passwords::set_layout(root, typing.keyboard.as_deref().unwrap_or("us"))?;
        }
        run(
            "cryptsetup",
            &["open", "--key-file", key, "--allow-discards", root, MAPPER],
        )?;
        Ok(recovery)
    })();
    let _ = fs::write(key, [0u8; 64]);
    let _ = fs::remove_file(key);
    result.map(|recovery| (recovery, bytes))
}

/// Seals the key to the PCR values the installed system will have, so there's no gap before its first start.
/// If the prediction can't be made or turns out wrong, the first start asks for the recovery key instead.
fn seal_predicted(root: &str, unlock: &str, public: &str) {
    let empty = eventlog::hex(&eventlog::separated_empty());
    let values = fs::read(unlock::CERT)
        .map_err(|e| e.to_string())
        .and_then(|ours| eventlog::predict_this_boot(&ours));
    let values = match values {
        Ok(values) => values,
        Err(e) => {
            return eprintln!(
                "innos: not sealing to the TPM at install, the first start will ask for the recovery key: {e}"
            );
        }
    };
    for value in values {
        let pcrs = format!(
            "--tpm2-pcrs=7:sha256={}+12:sha256={empty}+13:sha256={empty}",
            eventlog::hex(&value)
        );
        if let Err(e) = run(
            "systemd-cryptenroll",
            &[
                unlock,
                "--tpm2-device=auto",
                public,
                "--tpm2-public-key-pcrs=11",
                &pcrs,
                root,
            ],
        ) {
            eprintln!("innos: couldn't seal to the TPM at install: {e}");
        }
    }
}

fn uuid(device: &str) -> Result<String> {
    Ok(output("blkid", &["-s", "UUID", "-o", "value", device])?
        .trim()
        .to_owned())
}

fn partition_number(node: &str) -> Result<u32> {
    output("lsblk", &["-dno", "PARTN", node])?
        .trim()
        .parse()
        .map_err(|_| format!("couldn't number {node}"))
}

fn gpu_choice(cmdline: &str) -> Option<&str> {
    cmdline
        .split_whitespace()
        .find_map(|a| a.strip_prefix("innos.gpu="))
        .filter(|c| matches!(*c, "open" | "nvidia"))
}

fn configure(layout: &Layout) -> Result<()> {
    let write = |path: &str, text: &str| image::write_file(&format!("{TARGET}{path}"), text);
    write("/etc/fstab", &fstab(&layout.boot, &layout.esp)?)?;
    write("/etc/innos/installed", "")?;
    write("/etc/machine-id", "")?;
    if let Some(choice) = gpu_choice(&fs::read_to_string("/proc/cmdline").unwrap_or_default()) {
        write("/etc/innos/gpu", &format!("{choice}\n"))?;
    }
    let _ = fs::remove_file(format!("{TARGET}/var/lib/dbus/machine-id"));
    let _ = fs::remove_dir_all(format!(
        "{TARGET}/etc/systemd/system/serial-getty@ttyAMA0.service.d"
    ));
    image::bind_system(TARGET)?;
    chroot(
        TARGET,
        "passwd -l root >/dev/null\nrm -f /etc/ssh/ssh_host_*\nssh-keygen -A >/dev/null 2>&1 || true\n",
    )?;
    Ok(())
}

pub fn fstab(boot: &str, esp: &str) -> Result<String> {
    Ok(format!(
        "UUID={} /boot vfat umask=0077 0 2\nUUID={} /efi vfat umask=0077 0 1\n",
        uuid(boot)?,
        uuid(esp)?
    ))
}

pub fn teardown() {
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
    fn keeps_only_a_real_gpu_choice() {
        assert_eq!(
            gpu_choice("boot=live innos.gpu=nvidia quiet"),
            Some("nvidia")
        );
        assert_eq!(gpu_choice("innos.gpu=auto"), None);
        assert_eq!(gpu_choice("quiet"), None);
    }
}
