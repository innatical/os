use std::{collections::HashMap, fs::File, os::fd::AsRawFd};

use anyhow::{Context, Result};
use serde_json::Value;
use zbus::{blocking::Connection, zvariant};

use super::{Drive, run};

const UDISKS: &str = "org.freedesktop.UDisks2";
const SYSTEM: &[&str] = &["/", "/boot", "/boot/efi", "/efi", "/usr", "/var", "/home", "[SWAP]"];

fn flag(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        Value::String(s) => s == "1",
        Value::Number(n) => n.as_u64() == Some(1),
        _ => false,
    }
}

fn text(value: &Value) -> &str {
    value.as_str().map(str::trim).unwrap_or_default()
}

fn mounts(device: &Value) -> Vec<String> {
    let mut found: Vec<String> = device["mountpoint"].as_str().map(str::to_owned).into_iter().collect();
    for child in device["children"].as_array().into_iter().flatten() {
        found.extend(mounts(child));
    }
    found
}

fn lsblk() -> Result<Vec<Value>> {
    let out = run("lsblk", &["-J", "-b", "-o", "NAME,PATH,SIZE,MODEL,VENDOR,TRAN,RM,HOTPLUG,TYPE,RO,MOUNTPOINT"])?;
    let listed: Value = serde_json::from_slice(&out)?;
    Ok(listed["blockdevices"].as_array().cloned().unwrap_or_default())
}

pub fn list() -> Result<Vec<Drive>> {
    let mut drives = Vec::new();
    for device in lsblk()? {
        let removable = text(&device["tran"]) == "usb" || flag(&device["hotplug"]) || flag(&device["rm"]);
        let size = device["size"].as_u64().or_else(|| text(&device["size"]).parse().ok()).unwrap_or(0);
        if text(&device["type"]) != "disk" || !removable || flag(&device["ro"]) || size == 0 {
            continue;
        }
        if mounts(&device).iter().any(|m| SYSTEM.contains(&m.as_str())) {
            continue;
        }
        let name = [text(&device["vendor"]), text(&device["model"])].join(" ").trim().to_owned();
        drives.push(Drive {
            id: text(&device["path"]).to_owned(),
            name: if name.is_empty() { "USB drive".into() } else { name },
            size,
        });
    }
    Ok(drives)
}

fn object(name: &str) -> String {
    let mut path = String::from("/org/freedesktop/UDisks2/block_devices/");
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() {
            path.push(byte as char);
        } else {
            path.push_str(&format!("_{byte:02x}"));
        }
    }
    path
}

fn mounted_parts(device: &Value, found: &mut Vec<String>) {
    for child in device["children"].as_array().into_iter().flatten() {
        if !child["mountpoint"].is_null() {
            found.push(text(&child["name"]).to_owned());
        }
        mounted_parts(child, found);
    }
}

/// Unmounts the drive's partitions and opens it through udisks, which asks for permission with polkit.
pub fn open(drive: &Drive) -> Result<File> {
    let bus = Connection::system().context("Couldn't reach udisks, which writes to drives.")?;
    let device = lsblk()?.into_iter().find(|d| text(&d["path"]) == drive.id).context("The drive was unplugged.")?;
    let mut parts = Vec::new();
    mounted_parts(&device, &mut parts);
    let none: HashMap<&str, zvariant::Value> = HashMap::new();
    for part in parts {
        bus.call_method(Some(UDISKS), object(&part).as_str(), Some("org.freedesktop.UDisks2.Filesystem"), "Unmount", &(&none,))
            .with_context(|| format!("Couldn't unmount {part}. Close any files open on the drive and try again."))?;
    }
    let options = HashMap::from([("flags", zvariant::Value::from(libc::O_EXCL))]);
    let reply = bus
        .call_method(
            Some(UDISKS),
            object(text(&device["name"])).as_str(),
            Some("org.freedesktop.UDisks2.Block"),
            "OpenDevice",
            &("rw", options),
        )
        .context("Writing to the drive wasn't allowed.")?;
    let fd: zvariant::OwnedFd = reply.body().deserialize()?;
    Ok(File::from(std::os::fd::OwnedFd::from(fd)))
}

pub fn flush(device: &File) -> std::io::Result<()> {
    device.sync_all()
}

/// Drops what the kernel cached while writing, so checking reads back what's really on the drive.
pub fn settle(device: &File) {
    unsafe { libc::posix_fadvise(device.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
}

pub fn finish(_: &Drive) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_udisks_objects() {
        assert_eq!(object("sdb"), "/org/freedesktop/UDisks2/block_devices/sdb");
        assert_eq!(object("mmcblk0"), "/org/freedesktop/UDisks2/block_devices/mmcblk0");
        assert_eq!(object("dm-0"), "/org/freedesktop/UDisks2/block_devices/dm_2d0");
    }
}
