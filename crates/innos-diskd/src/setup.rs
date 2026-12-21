use std::{fs, path::Path};

use crate::{
    image,
    run::{Result, input, output, run},
};

pub const LABEL: &str = "INNOS_SETUP";
const ENTRY: &str = "innaticalOS setup";
const MARKER: &str = "/etc/innos/setup-partition";
const DISK: &str = "/run/innos/disk";
const SLACK: u64 = 64 << 20;

/// The installer app's partition this was started from, when there's no USB.
pub fn current() -> Option<String> {
    parse(&fs::read_to_string("/proc/cmdline").ok()?)
}

fn parse(cmdline: &str) -> Option<String> {
    let partition = cmdline
        .split_whitespace()
        .find_map(|a| a.strip_prefix("innos.setup="))?;
    let valid =
        partition.len() == 36 && partition.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    valid.then(|| partition.to_ascii_lowercase())
}

pub fn remember(target: &str, partition: &str) -> Result<()> {
    image::write_file(&format!("{target}{MARKER}"), &format!("{partition}\n"))
}

pub fn forget_boot_entry() {
    for number in entries(&output("efibootmgr", &[]).unwrap_or_default()) {
        let _ = run("efibootmgr", &["-q", "-b", &number, "-B"]);
    }
}

fn entries(listing: &str) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| {
            let (number, name) = line.strip_prefix("Boot")?.split_at_checked(4)?;
            let name = name.trim_start_matches('*').trim_start();
            let rest = name.strip_prefix(ENTRY)?;
            (number.chars().all(|c| c.is_ascii_hexdigit())
                && (rest.is_empty() || rest.starts_with(['\t', ' '])))
            .then(|| number.to_owned())
        })
        .collect()
}

pub fn reclaim() -> Result<()> {
    let Ok(partition) = fs::read_to_string(MARKER) else {
        return Ok(());
    };
    let source = output("findmnt", &["-nvo", "SOURCE", DISK])?
        .trim()
        .to_owned();
    let root = if source.starts_with("/dev/mapper/") {
        underneath(&source)?
    } else {
        source.clone()
    };
    let disk = parent(&root)?;
    remove(partition.trim(), &disk)?;

    input(
        "sfdisk",
        &[
            "--no-reread",
            "--no-tell-kernel",
            "-N",
            &number(&root)?,
            &disk,
        ],
        ", +\n",
    )?;
    run("partx", &["-u", "--nr", &number(&root)?, &disk])?;
    run("btrfs", &["filesystem", "resize", "max", DISK])?;
    // The root's mapping is sized when it's opened, so it comes up at its full size on the next start.
    if size(&source)? + SLACK >= size(&root)? {
        fs::remove_file(MARKER).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn remove(partition: &str, disk: &str) -> Result<()> {
    let link = format!("/dev/disk/by-partuuid/{partition}");
    if !Path::new(&link).exists() {
        return Ok(());
    }
    let node = fs::canonicalize(&link)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned();
    let label = output("blkid", &["-p", "-s", "LABEL", "-o", "value", &node]).unwrap_or_default();
    if parent(&node)? != disk || label.trim() != LABEL {
        return Err(format!("{node} isn't the setup partition"));
    }
    if run("findmnt", &["-n", &node]).is_ok() {
        return Err(format!("{node} is in use"));
    }
    let number = number(&node)?;
    run(
        "sfdisk",
        &["--no-reread", "--no-tell-kernel", "--delete", disk, &number],
    )?;
    run("partx", &["-d", "--nr", &number, disk])?;
    let _ = run("udevadm", &["settle"]);
    Ok(())
}

fn underneath(mapped: &str) -> Result<String> {
    let name = output("lsblk", &["-ndo", "PKNAME", mapped])?
        .trim()
        .to_owned();
    if name.is_empty() {
        Err(format!("couldn't find what {mapped} is on"))
    } else {
        Ok(format!("/dev/{name}"))
    }
}

fn parent(device: &str) -> Result<String> {
    let name = output("lsblk", &["-dnpo", "PKNAME", device])?
        .trim()
        .to_owned();
    if name.is_empty() {
        Err(format!("{device} isn't on a disk"))
    } else {
        Ok(name)
    }
}

fn number(node: &str) -> Result<String> {
    Ok(output("lsblk", &["-dno", "PARTN", node])?.trim().to_owned())
}

fn size(device: &str) -> Result<u64> {
    output("blockdev", &["--getsize64", device])?
        .trim()
        .parse()
        .map_err(|_| format!("couldn't measure {device}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "3F2504E0-4F89-11D3-9A0C-0305E82C3301";

    #[test]
    fn reads_the_partition_from_the_kernel_line() {
        let found = parse(&format!(
            "boot=live quiet innos.setup={ID} innos.gpu=auto\n"
        ));
        assert_eq!(found, Some(ID.to_lowercase()));
        assert_eq!(parse("boot=live innos.gpu=auto"), None);
        assert_eq!(parse("innos.setup=../../sda1"), None);
    }

    #[test]
    fn finds_only_our_boot_entries() {
        let listing = "BootCurrent: 0003\nBootOrder: 0000,0003\nBoot0000* Windows Boot Manager\tHD(1,GPT)\nBoot0003* innaticalOS setup\tHD(5,GPT)\nBoot000A  innaticalOS setup\nBoot0004* innatical\tHD(1,GPT)\nBoot0005* innaticalOS setups\n";
        assert_eq!(entries(listing), ["0003", "000A"]);
    }
}
