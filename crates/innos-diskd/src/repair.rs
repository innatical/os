use std::{
    fs,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    thread,
};

use serde::Serialize;

use crate::{
    boot,
    disks::{self, Install},
    image::{self, Image},
    install::{self, DISK, Job, Kind, MAPPER, MEDIUM, Status},
    luks::{self, Secret},
    passwords,
    run::{Result, attempt, output, run},
};

const BOOT_DIR: &str = "/run/innos/repair-boot";
const ESP_DIR: &str = "/run/innos/repair-esp";
const CARRIED: [&str; 17] = [
    "var/lib/innos",
    "var/lib/bluetooth",
    "etc/innos",
    "etc/fstab",
    "etc/machine-id",
    "etc/hostname",
    "etc/localtime",
    "etc/timezone",
    "etc/default/keyboard",
    "etc/default/locale",
    "etc/passwd",
    "etc/shadow",
    "etc/group",
    "etc/gshadow",
    "etc/subuid",
    "etc/subgid",
    "etc/NetworkManager/system-connections",
];

#[derive(Serialize)]
pub struct Found {
    pub locked: bool,
    pub versions: Vec<String>,
    pub usb: String,
    pub newer: bool,
    pub older: bool,
    /// Whether a password opens it, and the layout it was chosen on.
    pub password: bool,
    pub keyboard: Option<String>,
}

pub fn usb_version() -> Result<String> {
    Ok(fs::read_to_string("/usr/lib/innos/version")
        .map_err(|e| format!("image version: {e}"))?
        .trim()
        .to_owned())
}

fn find(partition: &str) -> Result<Install> {
    disks::probe()?
        .installs
        .into_iter()
        .find(|i| i.partition == partition)
        .ok_or_else(|| "That install is gone.".into())
}

/// Encrypted installs only open with a password or the recovery key here: the TPM is sealed to the installed boot chain, never this USB.
fn open(
    install: &Install,
    recovery_key: Option<&Secret>,
    readonly: bool,
) -> Result<Option<String>> {
    if !install.encrypted {
        return Ok(Some(install.partition.clone()));
    }
    let Some(key) = recovery_key else {
        return Ok(None);
    };
    luks::attach(MAPPER, &install.partition, key, readonly)?;
    Ok(Some(format!("/dev/mapper/{MAPPER}")))
}

fn mount(device: &str, readonly: bool) -> Result<()> {
    fs::create_dir_all(DISK).map_err(|e| e.to_string())?;
    let options = if readonly { "ro" } else { "compress=zstd" };
    run("mount", &["-t", "btrfs", "-o", options, device, DISK])
        .map_err(|e| format!("The system partition didn't mount, so it may be damaged beyond what repair can fix. {e}"))
}

pub fn inspect(partition: &str, recovery_key: Option<&Secret>) -> Result<Found> {
    let install = find(partition)?;
    let usb = usb_version()?;
    install::teardown();
    let password = install.encrypted && !passwords::slots(partition).is_empty();
    let keyboard = passwords::layout(partition).filter(|_| password);
    let Some(device) = open(&install, recovery_key, true)? else {
        return Ok(Found {
            locked: true,
            versions: Vec::new(),
            usb,
            newer: false,
            older: false,
            password,
            keyboard,
        });
    };
    let result = mount(&device, true).map(|()| image::versions(DISK));
    install::teardown();
    let versions = result?;
    let newest = versions.first();
    Ok(Found {
        locked: false,
        newer: newest.is_none_or(|n| usb > *n),
        older: newest.is_some_and(|n| usb < *n),
        versions,
        usb,
        password,
        keyboard,
    })
}

pub fn start(
    partition: String,
    recovery_key: Option<Secret>,
    reset: bool,
    status: Arc<Mutex<Status>>,
) -> Result<()> {
    let job = Job::begin(&status, Kind::Repair, "Unlocking the disk")?;
    thread::spawn(move || {
        let result = repair(&job, &partition, recovery_key.as_ref(), reset);
        for dir in [ESP_DIR, BOOT_DIR] {
            let _ = run("umount", &[dir]);
        }
        install::teardown();
        job.finish(result);
    });
    Ok(())
}

fn repair(job: &Job, partition: &str, recovery_key: Option<&Secret>, reset: bool) -> Result<()> {
    if !Path::new("/sys/firmware/efi").exists() {
        return Err("Start this computer from the USB in UEFI mode to repair it.".into());
    }
    let install = find(partition)?;
    let boot = install
        .boot
        .clone()
        .ok_or("The install's boot partition is missing, so it can't be repaired from here.")?;
    let esp = install
        .esp
        .clone()
        .ok_or("The install's EFI partition is missing, so it can't be repaired from here.")?;
    let usb = usb_version()?;
    install::teardown();
    let device =
        open(&install, recovery_key, false)?.ok_or("Enter the recovery key to unlock the disk.")?;
    mount(&device, false)?;
    for subvolume in image::SUBVOLUMES {
        if !Path::new(&format!("{DISK}/{subvolume}")).exists() {
            run(
                "btrfs",
                &["subvolume", "create", &format!("{DISK}/{subvolume}")],
            )?;
        }
    }
    for dir in ["upper", "work"] {
        fs::create_dir_all(format!("{DISK}/@state/{dir}")).map_err(|e| e.to_string())?;
    }

    let installed = image::versions(DISK);
    if let Some(newest) = installed.first().filter(|n| usb < **n) {
        return Err(format!(
            "This USB has an older version ({usb}) than the one installed ({newest}). Make a USB with the latest version to repair it."
        ));
    }
    let updating = installed.first().is_none_or(|n| usb > *n);
    job.status.lock().unwrap().kind = if updating { Kind::Update } else { Kind::Repair };

    job.step("Saving a snapshot of the system", 0.03);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    image::snapshot(
        DISK,
        &format!(
            "state-{}-{stamp}",
            installed.first().map_or("none", String::as_str)
        ),
    )?;
    if reset {
        job.step("Resetting system settings", 0.05);
        reset_state()?;
    }

    job.step(
        if updating {
            "Copying the new version"
        } else {
            "Copying innaticalOS"
        },
        0.08,
    );
    let layers = image::layers_in(MEDIUM)?;
    image::store(
        DISK,
        &Image {
            version: usb.clone(),
            layers,
        },
        |done| job.progress(0.08 + 0.6 * done),
    )?;

    job.step("Repairing the boot loader", 0.7);
    let _ = attempt("fsck.vfat", &["-a", &esp]);
    let fstype = output("blkid", &["-p", "-s", "TYPE", "-o", "value", &boot]).unwrap_or_default();
    if fstype.trim() == "vfat" {
        let _ = attempt("fsck.vfat", &["-a", &boot]);
    } else if boot == esp {
        return Err("This Mac's EFI partition is damaged, so it was left alone.".into());
    } else {
        run("mkfs.vfat", &["-F", "32", "-n", "INNOS-BOOT", &boot])?;
        run(
            "sgdisk",
            &["-t", &format!("{}:ea00", number(&boot)?), &install.disk],
        )?;
    }
    for (partition, dir) in [(&boot, BOOT_DIR), (&esp, ESP_DIR)] {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        run("mount", &[partition.as_str(), dir])?;
    }
    image::write_file(
        &format!("{DISK}/@state/upper/etc/fstab"),
        &install::fstab(&boot, &esp)?,
    )?;
    let dir = format!("{DISK}/@system/{usb}");
    let list = fs::read_to_string(format!("{dir}/layers")).map_err(|e| e.to_string())?;
    let layers: Vec<String> = list
        .split_whitespace()
        .map(|l| format!("{dir}/{l}"))
        .collect();
    let source = boot::Source::Layers(&layers);
    let windows = Path::new(&format!("{ESP_DIR}/EFI/Microsoft/Boot/bootmgfw.efi")).exists();
    boot::install_loader(&source, ESP_DIR, !windows || boot::has_fallback(ESP_DIR))?;
    boot::install_device_trees(&source, ESP_DIR)?;
    boot::install_uki(&source, BOOT_DIR, &usb)?;
    boot::boot_entry(
        &install.disk,
        number(&esp)?
            .parse()
            .map_err(|_| "bad EFI partition number")?,
    )?;
    let cert = format!("{}/secure-boot.der", std::env::temp_dir().display());
    fs::write(&cert, source.read("usr/share/innos/secure-boot.der")?)
        .map_err(|e| e.to_string())?;
    job.status.lock().unwrap().mok = boot::request_mok(&cert)?;

    job.step("Finishing", 0.95);
    let mut keep = vec![usb.clone()];
    keep.extend(installed.into_iter().find(|v| *v != usb));
    boot::prune(BOOT_DIR, &keep);
    image::prune(DISK, &keep);
    run("sync", &[])
}

fn number(node: &str) -> Result<String> {
    Ok(output("lsblk", &["-dno", "PARTN", node])?.trim().to_owned())
}

fn reset_state() -> Result<()> {
    let upper = format!("{DISK}/@state/upper");
    let old = format!("{DISK}/@state/upper.old");
    let work = format!("{DISK}/@state/work");
    let _ = run("rm", &["-rf", &old]);
    fs::rename(&upper, &old).map_err(|e| e.to_string())?;
    fs::create_dir_all(&upper).map_err(|e| e.to_string())?;
    let _ = run("rm", &["-rf", &work]);
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let mut carried: Vec<String> = CARRIED.iter().map(|p| (*p).to_owned()).collect();
    if let Ok(entries) = fs::read_dir(format!("{old}/etc/sudoers.d")) {
        carried.extend(
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("innos-"))
                .map(|n| format!("etc/sudoers.d/{n}")),
        );
    }
    for path in carried
        .iter()
        .filter(|p| fs::symlink_metadata(format!("{old}/{p}")).is_ok())
    {
        let out = Command::new("cp")
            .current_dir(&old)
            .args(["-a", "--parents", path.as_str(), &upper])
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!(
                "keeping {path}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    run("rm", &["-rf", &old])
}
