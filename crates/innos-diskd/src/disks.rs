use std::{collections::HashMap, fs, path::Path};

use serde::Serialize;
use serde_json::Value;

use crate::{
    run::{Result, attempt, output, run},
    setup,
};

pub const MIB: u64 = 1 << 20;
pub const GIB: u64 = 1 << 30;
pub const ESP: u64 = 512 * MIB;
pub const BOOT: u64 = GIB;
pub const MIN: u64 = 20 * GIB;
const ESP_TYPE: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const APPLE_SYSTEM_TYPES: [&str; 2] = [
    "69646961-6700-11aa-aa11-00306543ecac",
    "52637672-7900-11aa-aa11-00306543ecac",
];
const SHRINK_MARGIN: u64 = 4 * GIB;

#[derive(Serialize, Clone)]
pub struct Probe {
    pub efi: bool,
    pub secure_boot: bool,
    /// Whether the TPM can unlock the disk by itself. Without that, a password does.
    pub unlocks_itself: bool,
    pub tpm: bool,
    pub min: u64,
    pub setup: Option<String>,
    pub disks: Vec<Disk>,
    pub installs: Vec<Install>,
}

#[derive(Serialize, Clone)]
pub struct Install {
    pub disk: String,
    pub model: Option<String>,
    pub partition: String,
    pub encrypted: bool,
    pub boot: Option<String>,
    pub esp: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct Disk {
    pub path: String,
    pub model: Option<String>,
    pub size: u64,
    pub removable: bool,
    pub transport: Option<String>,
    pub table: Option<String>,
    pub medium: bool,
    pub keep: bool,
    pub mac: bool,
    pub systems: Vec<String>,
    pub partitions: Vec<Partition>,
    pub free: Vec<Gap>,
    #[serde(skip)]
    pub sector: u64,
    #[serde(skip)]
    pub last: u64,
}

#[derive(Serialize, Clone)]
pub struct Partition {
    pub path: String,
    pub number: u32,
    pub start: u64,
    pub size: u64,
    pub fstype: Option<String>,
    pub label: Option<String>,
    #[serde(skip)]
    pub partlabel: Option<String>,
    pub esp: bool,
    pub system: Option<String>,
    pub setup: bool,
    pub mounted: bool,
    pub shrink_to: Option<u64>,
    pub blocked: Option<Blocked>,
}

#[derive(Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Blocked {
    Bitlocker,
    Hibernated,
    Encrypted,
}

#[derive(Serialize, Clone, Copy, PartialEq, Debug)]
pub struct Gap {
    pub start: u64,
    pub size: u64,
}

impl Disk {
    pub fn esp(&self) -> Option<&Partition> {
        self.partitions
            .iter()
            .find(|p| p.esp && p.fstype.as_deref() == Some("vfat"))
    }

    pub fn gap_after(&self, end: u64) -> Gap {
        let next = self
            .partitions
            .iter()
            .map(|p| p.start)
            .filter(|&s| s >= end)
            .min()
            .unwrap_or(self.last);
        let start = align_up(end);
        Gap {
            start,
            size: align_down(next).saturating_sub(start),
        }
    }
}

pub fn probe() -> Result<Probe> {
    let setup = setup::current();
    let system_esp = system_esp();
    let medium = medium_disk();
    let systems = os_prober();
    let tree: Value = serde_json::from_str(&output(
        "lsblk",
        &[
            "-J",
            "-b",
            "-p",
            "-o",
            "NAME,SIZE,TYPE,MODEL,TRAN,RM,RO,FSTYPE,LABEL,PARTLABEL,MOUNTPOINTS",
        ],
    )?)
    .map_err(|e| e.to_string())?;
    let mut disks = Vec::new();
    let mut installs = Vec::new();
    for device in tree["blockdevices"].as_array().into_iter().flatten() {
        if device["type"].as_str() != Some("disk") || flag(&device["ro"]) {
            continue;
        }
        let path = text(&device["name"]).unwrap_or_default();
        if path.starts_with("/dev/zram") || path.starts_with("/dev/loop") {
            continue;
        }
        let size = number(&device["size"]);
        let mut info = HashMap::new();
        for child in device["children"].as_array().into_iter().flatten() {
            info.insert(text(&child["name"]).unwrap_or_default(), child.clone());
        }
        let table = partition_table(&path);
        let (label, sector, first, last, raw) = match &table {
            Some(t) => t.clone(),
            None => (None, 512, MIB / 512, size, Vec::new()),
        };
        let is_ours = |uuid: &str| setup.as_ref().is_some_and(|s| uuid.eq_ignore_ascii_case(s));
        let from_usb =
            medium.as_deref() == Some(path.as_str()) && !raw.iter().any(|e| is_ours(&e.uuid));
        let mut partitions = Vec::new();
        for Entry {
            node,
            number,
            start,
            length,
            kind,
            uuid,
        } in &raw
        {
            let child = info.get(node);
            let fstype = child.and_then(|c| text(&c["fstype"]));
            let mounted = child.is_some_and(|c| mounted(&c["mountpoints"]));
            let start = start * sector;
            let length = length * sector;
            let ours = is_ours(uuid);
            let (shrink_to, blocked) = if mounted || ours || from_usb {
                (None, None)
            } else {
                match shrinkable(node, fstype.as_deref(), length) {
                    Ok(to) => (to, None),
                    Err(why) => (None, Some(why)),
                }
            };
            partitions.push(Partition {
                path: node.clone(),
                number: *number,
                start,
                size: length,
                label: child.and_then(|c| text(&c["label"])),
                partlabel: child.and_then(|c| text(&c["partlabel"])),
                esp: is_esp(kind, uuid, system_esp.as_deref()),
                system: systems.get(node).cloned(),
                setup: ours,
                mounted,
                shrink_to,
                blocked,
                fstype,
            });
        }
        if !from_usb && let Some(install) = installed(&path, text(&device["model"]), &partitions) {
            installs.push(install);
        }
        let used: Vec<(u64, u64)> = partitions.iter().map(|p| (p.start, p.size)).collect();
        let mut names: Vec<String> = partitions.iter().filter_map(|p| p.system.clone()).collect();
        names.dedup();
        let mac = is_mac(raw.iter().map(|e| e.kind.as_str()));
        disks.push(Disk {
            medium: from_usb,
            keep: setup.is_some() || mac,
            mac,
            model: text(&device["model"]).map(|m| m.trim().to_owned()),
            removable: flag(&device["rm"]),
            transport: text(&device["tran"]),
            table: label,
            systems: names,
            free: gaps(first * sector, last, &used),
            partitions,
            sector,
            last,
            size,
            path,
        });
    }
    let secure_boot = secure_boot();
    let tpm = fs::read_to_string("/sys/class/tpm/tpm0/tpm_version_major")
        .is_ok_and(|v| v.trim() == "2");
    Ok(Probe {
        efi: Path::new("/sys/firmware/efi").exists(),
        unlocks_itself: tpm && secure_boot && Path::new(crate::unlock::IMAGE_PCR_KEY).exists(),
        secure_boot,
        tpm,
        min: MIN,
        setup,
        disks,
        installs,
    })
}

/// Each system on an Apple silicon Mac has its own EFI partition. This is the one this Mac started from.
pub fn system_esp() -> Option<String> {
    let id = fs::read_to_string("/proc/device-tree/chosen/asahi,efi-system-partition").ok()?;
    let id = id.trim_matches(['\0', '\n', ' ']);
    (!id.is_empty()).then(|| id.to_owned())
}

fn is_esp(kind: &str, uuid: &str, system: Option<&str>) -> bool {
    kind.eq_ignore_ascii_case(ESP_TYPE) && system.is_none_or(|s| s.eq_ignore_ascii_case(uuid))
}

/// Losing either of these partitions leaves an Apple silicon Mac unable to start until it's restored from another Mac.
fn is_mac<'a>(mut kinds: impl Iterator<Item = &'a str>) -> bool {
    kinds.any(|kind| {
        APPLE_SYSTEM_TYPES
            .iter()
            .any(|t| kind.eq_ignore_ascii_case(t))
    })
}

fn installed(disk: &str, model: Option<String>, partitions: &[Partition]) -> Option<Install> {
    let root = partitions.iter().find(|p| {
        p.label.as_deref() == Some("innos")
            && matches!(p.fstype.as_deref(), Some("crypto_LUKS" | "btrfs"))
    })?;
    let esp = partitions
        .iter()
        .find(|p| p.esp && p.fstype.as_deref() == Some("vfat"))
        .map(|p| p.path.clone());
    let boot = partitions
        .iter()
        .find(|p| p.partlabel.as_deref() == Some("innaticalOS boot"))
        .map(|p| p.path.clone());
    Some(Install {
        disk: disk.to_owned(),
        model: model.map(|m| m.trim().to_owned()),
        partition: root.path.clone(),
        encrypted: root.fstype.as_deref() == Some("crypto_LUKS"),
        boot: if system_esp().is_some() {
            esp.clone()
        } else {
            boot
        },
        esp,
    })
}

type Table = (Option<String>, u64, u64, u64, Vec<Entry>);

#[derive(Clone)]
struct Entry {
    node: String,
    number: u32,
    start: u64,
    length: u64,
    kind: String,
    uuid: String,
}

fn partition_table(disk: &str) -> Option<Table> {
    let json: Value = serde_json::from_str(&output("sfdisk", &["-J", disk]).ok()?).ok()?;
    let table = &json["partitiontable"];
    let sector = table["sectorsize"].as_u64().unwrap_or(512);
    let first = table["firstlba"].as_u64().unwrap_or(2048);
    let last = table["lastlba"].as_u64().map_or(0, |l| (l + 1) * sector);
    let mut parts = Vec::new();
    for p in table["partitions"].as_array().into_iter().flatten() {
        let node = text(&p["node"])?;
        let digits: String = node
            .chars()
            .rev()
            .take_while(char::is_ascii_digit)
            .collect();
        let index: u32 = digits.chars().rev().collect::<String>().parse().ok()?;
        parts.push(Entry {
            node,
            number: index,
            start: number(&p["start"]),
            length: number(&p["size"]),
            kind: text(&p["type"]).unwrap_or_default(),
            uuid: text(&p["uuid"]).unwrap_or_default(),
        });
    }
    Some((text(&table["label"]), sector, first, last, parts))
}

pub fn gaps(first: u64, last: u64, used: &[(u64, u64)]) -> Vec<Gap> {
    let mut used = used.to_vec();
    used.sort();
    let mut gaps = Vec::new();
    let mut at = first;
    for (start, size) in used.into_iter().chain([(last, 0)]) {
        let begin = align_up(at);
        let end = align_down(start);
        if end > begin && end - begin >= GIB {
            gaps.push(Gap {
                start: begin,
                size: end - begin,
            });
        }
        at = at.max(start + size);
    }
    gaps
}

pub fn align_up(n: u64) -> u64 {
    n.div_ceil(MIB) * MIB
}

pub fn align_down(n: u64) -> u64 {
    n / MIB * MIB
}

fn shrinkable(
    node: &str,
    fstype: Option<&str>,
    size: u64,
) -> std::result::Result<Option<u64>, Blocked> {
    let min = match fstype {
        Some("BitLocker") => return Err(Blocked::Bitlocker),
        Some("crypto_LUKS") => return Err(Blocked::Encrypted),
        Some("ntfs") => {
            let (ok, info) = attempt(
                "ntfsresize",
                &["--info", "--force", "--no-progress-bar", node],
            );
            if !ok && hibernated(&info) {
                return Err(Blocked::Hibernated);
            }
            ntfs_min(&info)
        }
        other => fs_min(node, other),
    };
    Ok(min.map(with_margin).filter(|&to| to < size))
}

pub fn with_margin(min: u64) -> u64 {
    align_up(min + SHRINK_MARGIN.max(min / 10))
}

pub fn fs_min(device: &str, fstype: Option<&str>) -> Option<u64> {
    match fstype? {
        "ext4" | "ext3" | "ext2" => ext_min(device),
        "btrfs" => btrfs_min(device),
        _ => None,
    }
}

pub fn hibernated(info: &str) -> bool {
    let info = info.to_lowercase();
    info.contains("hibernat")
        || info.contains("windows cache")
        || info.contains("unclean file system")
}

fn ext_min(node: &str) -> Option<u64> {
    let estimate = crate::run::both("resize2fs", &["-P", node]).ok()?;
    let blocks: u64 = estimate
        .lines()
        .find_map(|l| l.split("filesystem:").nth(1))?
        .trim()
        .parse()
        .ok()?;
    let info = output("tune2fs", &["-l", node]).ok()?;
    let block: u64 = info
        .lines()
        .find_map(|l| l.strip_prefix("Block size:"))?
        .trim()
        .parse()
        .ok()?;
    Some(blocks * block)
}

fn btrfs_min(node: &str) -> Option<u64> {
    let dir = "/run/innos/probe";
    fs::create_dir_all(dir).ok()?;
    run(
        "mount",
        &["-t", "btrfs", "-o", "ro,rescue=nologreplay", node, dir],
    )
    .ok()?;
    let min = output("btrfs", &["inspect-internal", "min-dev-size", dir]);
    let _ = run("umount", &[dir]);
    btrfs_bytes(&min.ok()?)
}

pub fn btrfs_bytes(text: &str) -> Option<u64> {
    text.split_whitespace().next()?.parse().ok()
}

pub fn ntfs_min(info: &str) -> Option<u64> {
    let line = info.lines().find(|l| l.contains("You might resize at"))?;
    line.split("resize at")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn os_prober() -> HashMap<String, String> {
    let mut found = HashMap::new();
    for line in output("os-prober", &[]).unwrap_or_default().lines() {
        let fields: Vec<&str> = line.split(':').collect();
        let Some(device) = fields.first().and_then(|d| d.split('@').next()) else {
            continue;
        };
        let name = fields.get(1).filter(|n| !n.is_empty()).or(fields.get(2));
        if let Some(name) = name {
            let name = name.replace("Windows Boot Manager", "Windows");
            found.entry(device.to_owned()).or_insert(name);
        }
    }
    found
}

fn medium_disk() -> Option<String> {
    let source = output("findmnt", &["-no", "SOURCE", "/run/live/medium"]).ok()?;
    let source = source.trim();
    let parent = output("lsblk", &["-npo", "PKNAME", source]).ok()?;
    let parent = parent.lines().next().unwrap_or("").trim();
    Some(if parent.is_empty() {
        source.to_owned()
    } else {
        parent.to_owned()
    })
}

fn secure_boot() -> bool {
    fs::read("/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c")
        .is_ok_and(|v| v.last() == Some(&1))
}

fn text(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn number(v: &Value) -> u64 {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0)
}

fn flag(v: &Value) -> bool {
    v.as_bool()
        .unwrap_or_else(|| v.as_str() == Some("1") || v.as_u64() == Some(1))
}

fn mounted(v: &Value) -> bool {
    match v {
        Value::Array(points) => points
            .iter()
            .any(|p| p.as_str().is_some_and(|s| !s.is_empty())),
        Value::String(s) => !s.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_gaps_between_partitions() {
        let used = [(MIB, 100 * MIB), (101 * MIB, 50 * GIB)];
        let found = gaps(MIB, 120 * GIB, &used);
        assert_eq!(
            found,
            vec![Gap {
                start: 101 * MIB + 50 * GIB,
                size: 120 * GIB - (101 * MIB + 50 * GIB)
            }]
        );
        assert!(gaps(MIB, 10 * GIB, &[(MIB, 10 * GIB - 2 * MIB)]).is_empty());
        assert_eq!(
            gaps(MIB, 32 * GIB, &[]),
            vec![Gap {
                start: MIB,
                size: 32 * GIB - MIB
            }]
        );
    }

    #[test]
    fn knows_a_macs_own_disk() {
        let mac = [
            "69646961-6700-11AA-AA11-00306543ECAC",
            "7C3457EF-0000-11AA-AA11-00306543ECAC",
            "52637672-7900-11AA-AA11-00306543ECAC",
        ];
        assert!(is_mac(mac.into_iter()));
        assert!(!is_mac(
            ["7C3457EF-0000-11AA-AA11-00306543ECAC", ESP_TYPE].into_iter()
        ));
    }

    #[test]
    fn uses_only_the_efi_partition_a_mac_started_from() {
        let ours = "5D1C6D3E-7A0B-4E0F-9F57-2B1C0D9E8F7A";
        let other = "0F4A2B6C-1D3E-4F5A-8B7C-9D0E1F2A3B4C";
        assert!(is_esp(ESP_TYPE, ours, None));
        assert!(is_esp(ESP_TYPE, ours, Some(&ours.to_lowercase())));
        assert!(!is_esp(ESP_TYPE, other, Some(ours)));
        assert!(!is_esp(
            "0FC63DAF-8483-4772-8E79-3D69D8477DE4",
            ours,
            Some(ours)
        ));
    }

    #[test]
    fn reads_ntfsresize() {
        let info = "ntfsresize v2022.10.3\nYou might resize at 25409376256 bytes or 25410 MB (freeing 7520 MB).\n";
        assert_eq!(ntfs_min(info), Some(25409376256));
        assert_eq!(ntfs_min("nothing"), None);
    }

    #[test]
    fn spots_hibernated_windows() {
        assert!(hibernated("Windows is hibernated, refused to mount."));
        assert!(hibernated(
            "The disk contains an unclean file system (0, 0).\nMetadata kept in Windows cache, refused to mount."
        ));
        assert!(!hibernated(
            "ERROR(2): Opening '/dev/sda3' as NTFS failed: No such file or directory"
        ));
    }

    #[test]
    fn reads_btrfs_min_dev_size() {
        assert_eq!(
            btrfs_bytes("41204768768 bytes (38.38GiB)\n"),
            Some(41204768768)
        );
        assert_eq!(btrfs_bytes(""), None);
    }
}
