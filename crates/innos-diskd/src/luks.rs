use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{
    disks,
    run::{Result, attempt, input, output, run},
};

const NAME: &str = "innos-other";
const SECTOR: u64 = 512;

#[derive(Deserialize, Clone)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn text(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

#[derive(Serialize)]
pub struct Measured {
    pub shrink_to: Option<u64>,
}

pub struct Opened {
    pub device: String,
    pub fstype: Option<String>,
    pub offset: u64,
}

pub fn open(node: &str, passphrase: &Secret, readonly: bool) -> Result<Opened> {
    close();
    let mut args = vec!["open", "--type", "luks", "--key-file=-"];
    if readonly {
        args.push("--readonly");
    }
    args.extend([node, NAME]);
    input("cryptsetup", &args, &passphrase.0).map_err(|e| {
        if e.contains("No key available") {
            "That passphrase didn't work.".to_owned()
        } else {
            e
        }
    })?;
    let opened = (|| {
        let device = format!("/dev/mapper/{NAME}");
        let offset = offset(&output("cryptsetup", &["status", NAME])?).ok_or("couldn't read the encryption header size")?;
        let (_, fstype) = attempt("blkid", &["-p", "-o", "value", "-s", "TYPE", &device]);
        let fstype = Some(fstype.trim().to_owned()).filter(|t| !t.is_empty());
        Ok(Opened { device, fstype, offset })
    })();
    if opened.is_err() {
        close();
    }
    opened
}

pub fn attach(name: &str, node: &str, recovery_key: &Secret, readonly: bool) -> Result<()> {
    let passwords = crate::passwords::slots(node);
    if crate::passwords::open(node, name, &recovery_key.0, &passwords, readonly) {
        return Ok(());
    }
    let key = crate::unlock::normalize(&recovery_key.0);
    if !passwords.is_empty() && crate::recovery::unknown_word(&key).is_some() {
        return Err("That password or recovery key didn't work.".into());
    }
    if let Some(word) = crate::recovery::unknown_word(&key) {
        return Err(format!("\"{word}\" isn't one of the recovery key words."));
    }
    let mut args = vec!["open", "--type", "luks", "--allow-discards", "--key-file=-"];
    if readonly {
        args.push("--readonly");
    }
    args.extend([node, name]);
    input("cryptsetup", &args, &key).map_err(|e| if e.contains("No key available") { "That recovery key didn't work.".to_owned() } else { e })?;
    if !readonly {
        crate::recovery::mark_used_key(node, &key);
    }
    Ok(())
}

pub fn close() {
    let _ = run("cryptsetup", &["close", NAME]);
}

pub fn resize(passphrase: &Secret, size: u64) -> Result<()> {
    input("cryptsetup", &["resize", "--key-file=-", "--size", &(size / SECTOR).to_string(), NAME], &passphrase.0)
}

pub fn minimum(opened: &Opened) -> Result<u64> {
    match opened.fstype.as_deref() {
        Some("LVM2_member") => Err("It uses LVM inside its encryption, which can't be resized from here.".into()),
        fstype => disks::fs_min(&opened.device, fstype)
            .map(|min| disks::with_margin(min) + opened.offset)
            .ok_or_else(|| format!("Its {} file system can't be resized from here.", fstype.unwrap_or("unknown"))),
    }
}

pub fn measure(node: &str, passphrase: &Secret) -> Result<Measured> {
    let size: u64 = output("blockdev", &["--getsize64", node])?.trim().parse().map_err(|_| "couldn't read the partition size")?;
    let opened = open(node, passphrase, true)?;
    let min = minimum(&opened);
    close();
    Ok(Measured { shrink_to: Some(min?).filter(|&to| to < size) })
}

pub fn offset(status: &str) -> Option<u64> {
    let line = status.lines().find_map(|l| l.trim().strip_prefix("offset:"))?;
    Some(line.split_whitespace().next()?.parse::<u64>().ok()? * SECTOR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_data_offset() {
        let status = "/dev/mapper/innos-other is active.\n  type:    LUKS2\n  cipher:  aes-xts-plain64\n  device:  /dev/nvme0n1p3\n  sector size:  512\n  offset:  32768 sectors\n  size:    976384000 sectors\n  mode:    read/write\n";
        assert_eq!(offset(status), Some(16 << 20));
        assert_eq!(offset("nothing"), None);
    }

    #[test]
    fn hides_passphrases_from_logs() {
        let secret: Secret = serde_json::from_str("\"hunter2\"").unwrap();
        assert_eq!(format!("{secret:?}"), "<hidden>");
    }
}
