use std::{
    fs::{File, OpenOptions},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    process::Command,
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::Drive;

const NO_WINDOW: u32 = 0x0800_0000;
const SHARE_READ_WRITE: u32 = 0x1 | 0x2;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Disk {
    number: u32,
    friendly_name: Option<String>,
    size: u64,
}

fn quiet(program: &str) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(NO_WINDOW);
    command
}

pub fn list() -> Result<Vec<Drive>> {
    let script = "ConvertTo-Json -Compress -InputObject @(Get-Disk | Where-Object { $_.BusType -in 'USB','SD','MMC' -and -not $_.IsBoot -and -not $_.IsSystem -and -not $_.IsReadOnly } | Select-Object Number,FriendlyName,Size)";
    let out = quiet("powershell").args(["-NoProfile", "-NonInteractive", "-Command", script]).output()?;
    if !out.status.success() {
        bail!("Couldn't list drives: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let disks: Vec<Disk> = if text.trim().is_empty() { Vec::new() } else { serde_json::from_str(text.trim())? };
    Ok(disks
        .into_iter()
        .filter(|d| d.size > 0)
        .map(|d| Drive {
            id: d.number.to_string(),
            name: d.friendly_name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| "USB drive".into()),
            size: d.size,
        })
        .collect())
}

/// Removes the drive's partitions so Windows lets go of its volumes, then opens the whole disk.
pub fn open(drive: &Drive) -> Result<File> {
    let number: u32 = drive.id.parse()?;
    let script = std::env::temp_dir().join("innos-installer-diskpart.txt");
    std::fs::write(&script, format!("select disk {number}\r\nclean\r\n"))?;
    let out = quiet("diskpart").arg("/s").arg(&script).output()?;
    let _ = std::fs::remove_file(&script);
    if !out.status.success() {
        bail!("Windows couldn't clear the drive: {}", String::from_utf8_lossy(&out.stdout).trim());
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(SHARE_READ_WRITE)
        .open(format!(r"\\.\PhysicalDrive{number}"))
        .context("Windows didn't open the drive.")
}

pub fn flush(device: &File) -> std::io::Result<()> {
    device.sync_all()
}

pub fn settle(_: &File) {}

pub fn finish(_: &Drive) {}
