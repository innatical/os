use std::fs;

use sha2::{Digest, Sha256};

use crate::run::Result;

pub const LOG: &str = "/sys/kernel/security/tpm0/binary_bios_measurements";
pub const CMDLINE: &str = "/usr/lib/innos/cmdline";
pub const MEASURED: &str = "/run/log/systemd/tpm2-measure.log";
pub const MICROSOFT: [&str; 3] = [
    "48e99b991f57fc52f76149599bff0a58c47154229b9f8d603ac40d3500248507",
    "f6124e34125bee3fe6d79a574eaa7b91c0e7bd9d929c1a321178efd611dad901",
    "e5be3e64c6e66a281457ecdece0d6d0787577aad2a3a0144262c10c14ba8d8f1",
];
const SHA256: u16 = 0x000b;
const EV_NO_ACTION: u32 = 0x3;
const EV_SEPARATOR: u32 = 0x4;
const EV_IPL: u32 = 0xd;
const EV_EFI_VARIABLE_DRIVER_CONFIG: u32 = 0x8000_0001;
const EV_EFI_VARIABLE_AUTHORITY: u32 = 0x8000_00e0;
const USERSPACE: u32 = u32::MAX;
const OS_SEPARATOR: &str = "os-separator";

pub struct Event {
    pub pcr: u32,
    pub kind: u32,
    pub sha256: [u8; 32],
    pub data: Vec<u8>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.bytes.len()).ok_or("the TPM event log is cut short")?;
        let out = &self.bytes[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn done(&self) -> bool {
        self.at >= self.bytes.len()
    }
}

pub fn parse(bytes: &[u8]) -> Result<Vec<Event>> {
    let mut r = Reader { bytes, at: 0 };
    r.u32()?;
    r.u32()?;
    r.take(20)?;
    let size = r.u32()? as usize;
    let mut header = Reader { bytes: r.take(size)?, at: 0 };
    if !header.take(16)?.starts_with(b"Spec ID Event03") {
        return Err("the TPM event log isn't in the crypto-agile format".into());
    }
    header.take(8)?;
    let count = header.u32()?;
    let mut sizes = Vec::new();
    for _ in 0..count {
        let alg = header.u16()?;
        let size = header.u16()? as usize;
        sizes.push((alg, size));
    }
    let mut events = Vec::new();
    while !r.done() {
        let pcr = r.u32()?;
        let kind = r.u32()?;
        let digests = r.u32()?;
        let mut sha256 = None;
        for _ in 0..digests {
            let alg = r.u16()?;
            let size = sizes.iter().find(|(a, _)| *a == alg).map(|(_, s)| *s).ok_or("the TPM event log uses an unknown hash")?;
            let digest = r.take(size)?;
            if alg == SHA256 {
                sha256 = Some(digest.try_into().map_err(|_| "bad SHA-256 digest size")?);
            }
        }
        let size = r.u32()? as usize;
        let data = r.take(size)?.to_vec();
        let sha256 = sha256.ok_or("the TPM event log has no SHA-256 digests")?;
        events.push(Event { pcr, kind, sha256, data });
    }
    Ok(events)
}

pub fn replay(events: &[Event], pcr: u32) -> [u8; 32] {
    let mut value = [0u8; 32];
    for event in events.iter().filter(|e| e.pcr == pcr && e.kind != EV_NO_ACTION) {
        let mut hash = Sha256::new();
        hash.update(value);
        hash.update(event.sha256);
        value.copy_from_slice(&hash.finalize());
    }
    value
}

/// systemd's own measurements, which follow the firmware's in each PCR.
pub fn userspace(text: &str) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    for record in text.split('\x1e').map(str::trim).filter(|r| !r.is_empty()) {
        let value: serde_json::Value = serde_json::from_str(record).map_err(|e| format!("{MEASURED}: {e}"))?;
        let pcr = value["pcr"].as_u64().and_then(|p| u32::try_from(p).ok()).ok_or("a userspace measurement has no PCR")?;
        let digest = value["digests"]
            .as_array()
            .and_then(|d| d.iter().find(|d| d["hashAlg"] == "sha256"))
            .and_then(|d| d["digest"].as_str())
            .and_then(unhex)
            .ok_or("a userspace measurement has no SHA-256 digest")?;
        let content = value["content"]["string"].as_str().unwrap_or_default();
        events.push(Event { pcr, kind: USERSPACE, sha256: digest, data: content.as_bytes().to_vec() });
    }
    Ok(events)
}

fn os_separator() -> [u8; 32] {
    Sha256::digest(OS_SEPARATOR).into()
}

fn is_separator(event: &Event) -> bool {
    event.kind == USERSPACE && event.data == OS_SEPARATOR.as_bytes() && event.sha256 == os_separator()
}

/// PCR 12 and 13 on the installed start: systemd-pcrosseparator extends them before the disk unlocks.
pub fn separated_empty() -> [u8; 32] {
    fold(&[os_separator()])
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    if text.len() != 64 {
        return None;
    }
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

struct Variable<'a> {
    name: String,
    data: &'a [u8],
}

fn variable(data: &[u8]) -> Option<Variable<'_>> {
    let mut r = Reader { bytes: data, at: 0 };
    r.take(16).ok()?;
    let name_len = u64::from_le_bytes(r.take(8).ok()?.try_into().ok()?) as usize;
    let data_len = u64::from_le_bytes(r.take(8).ok()?.try_into().ok()?) as usize;
    let name: Vec<u16> = r.take(name_len.checked_mul(2)?).ok()?.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(Variable { name: String::from_utf16_lossy(&name), data: r.take(data_len).ok()? })
}

fn utf16(data: &[u8]) -> String {
    let units: Vec<u16> = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16_lossy(&units).trim_end_matches('\0').trim().to_owned()
}

const SHIM_LOCK: [u8; 16] = [0x50, 0xab, 0x5d, 0x60, 0x46, 0xe0, 0x00, 0x43, 0xab, 0xb6, 0x3d, 0xd8, 0x10, 0xdd, 0x8b, 0x23];

pub struct Expected<'a> {
    pub ours: &'a [u8],
    pub db: &'a [&'a str],
    pub cmdline: &'a str,
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks that this boot went shim → our key → our UKI with nothing added, so it's safe to seal the disk key to it.
pub fn trustworthy(events: &[Event], actual: impl Fn(u32) -> Option<[u8; 32]>, expected: &Expected) -> Result<()> {
    for pcr in [7, 12, 13] {
        if actual(pcr) != Some(replay(events, pcr)) {
            return Err(format!("PCR {pcr} doesn't match the TPM event log"));
        }
    }
    if events.iter().any(|e| [7, 12, 13].contains(&e.pcr) && e.kind == USERSPACE && !is_separator(e)) {
        return Err("something else was measured before the disk unlocked".into());
    }
    let mut secure_boot = false;
    let mut by_us = false;
    for event in events.iter().filter(|e| e.pcr == 7) {
        match event.kind {
            EV_EFI_VARIABLE_DRIVER_CONFIG => {
                if let Some(var) = variable(&event.data).filter(|v| v.name == "SecureBoot") {
                    secure_boot = var.data == [1];
                }
            }
            EV_EFI_VARIABLE_AUTHORITY => {
                let var = variable(&event.data).ok_or("unreadable Secure Boot authority event")?;
                let cert = var.data.get(16..).unwrap_or_default();
                match var.name.as_str() {
                    "SbatLevel" => {}
                    "db" if expected.db.contains(&hex(&Sha256::digest(cert)).as_str()) => {}
                    "db" => return Err("something signed by a certificate other than Microsoft's UEFI CA ran during boot".into()),
                    "MokListRT" if !cert.is_empty() && cert == expected.ours => by_us = true,
                    other => return Err(format!("something signed by another key ({other}) ran during boot")),
                }
            }
            _ => {}
        }
    }
    if !secure_boot {
        return Err("Secure Boot is off".into());
    }
    if !by_us {
        return Err("the boot wasn't verified with innatical's key".into());
    }
    for event in events.iter().filter(|e| e.pcr == 12 && e.kind != EV_NO_ACTION && !is_separator(e)) {
        if event.kind != EV_IPL || utf16(&event.data) != expected.cmdline.trim() {
            return Err("extra boot options, credentials or add-ons were loaded".into());
        }
    }
    if events.iter().any(|e| e.pcr == 13 && e.kind != EV_NO_ACTION && !is_separator(e)) {
        return Err("system extensions were loaded during boot".into());
    }
    Ok(())
}

fn variable_event(guid: [u8; 16], name: &str, data: &[u8]) -> [u8; 32] {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut log = guid.to_vec();
    log.extend((units.len() as u64).to_le_bytes());
    log.extend((data.len() as u64).to_le_bytes());
    log.extend(units.iter().flat_map(|u| u.to_le_bytes()));
    log.extend(data);
    Sha256::digest(&log).into()
}

fn fold(digests: &[[u8; 32]]) -> [u8; 32] {
    fold_onto([0; 32], digests)
}

/// Works out PCR 7 for the installed start from the USB's own start: the firmware part is the same,
/// and where shim logged the distribution key that verified the USB's GRUB, it will log our MOK entry.
/// shim 16 copies its built-in key into MokListRT, so that event is named MokListRT rather than Shim.
/// A second value covers firmware that skips option ROMs when starting from the internal disk.
/// Each value ends with the OS separator that systemd extends before the disk unlocks.
pub fn predict(events: &[Event], actual: impl Fn(u32) -> Option<[u8; 32]>, ours: &[u8]) -> Result<Vec<[u8; 32]>> {
    let pinned: Vec<String> = MICROSOFT.iter().map(|s| (*s).to_owned()).collect();
    predict_with(events, actual, ours, &pinned)
}

/// `pinned` is Microsoft's UEFI CA, its 2023 successor, then the 2023 option ROM CA; only the first two sign shim.
fn predict_with(events: &[Event], actual: impl Fn(u32) -> Option<[u8; 32]>, ours: &[u8], pinned: &[String]) -> Result<Vec<[u8; 32]>> {
    let pcr7: Vec<&Event> = events.iter().filter(|e| e.pcr == 7 && e.kind != EV_NO_ACTION && e.kind != USERSPACE).collect();
    if actual(7) != Some(replay(events, 7)) {
        return Err("PCR 7 doesn't match the TPM event log".into());
    }
    let mut secure_boot = false;
    let mut vendor = Vec::new();
    let mut db = Vec::new();
    let mut sbat = None;
    for (i, event) in pcr7.iter().enumerate() {
        match event.kind {
            EV_EFI_VARIABLE_DRIVER_CONFIG => {
                if let Some(var) = variable(&event.data).filter(|v| v.name == "SecureBoot") {
                    secure_boot = var.data == [1];
                }
            }
            EV_EFI_VARIABLE_AUTHORITY => {
                let var = variable(&event.data).ok_or("unreadable Secure Boot authority event")?;
                let cert = hex(&Sha256::digest(var.data.get(16..).unwrap_or_default()));
                match var.name.as_str() {
                    "SbatLevel" if sbat.is_none() => sbat = Some(i),
                    "Shim" => vendor.push(i),
                    "MokListRT" if var.data.get(16..) != Some(ours) => vendor.push(i),
                    "db" if pinned.contains(&cert) => db.push((i, cert)),
                    other => return Err(format!("this start used an unexpected key ({other})")),
                }
            }
            _ => {}
        }
    }
    if !secure_boot {
        return Err("Secure Boot is off".into());
    }
    let ([vendor], Some(sbat)) = (vendor.as_slice(), sbat) else {
        return Err("this start didn't go through shim the usual way".into());
    };
    let separator = pcr7.iter().position(|e| e.kind == EV_SEPARATOR).ok_or("the TPM event log has no separator")?;
    let mut ours_entry = SHIM_LOCK.to_vec();
    ours_entry.extend(ours);
    let mok = variable_event(SHIM_LOCK, "MokListRT", &ours_entry);
    let observed: Vec<[u8; 32]> = pcr7.iter().enumerate().map(|(i, e)| if i == *vendor { mok } else { e.sha256 }).collect();
    let mut values = vec![fold(&observed)];

    let early: Vec<&(usize, String)> = db.iter().filter(|(i, _)| *i < separator).collect();
    if !early.is_empty() {
        let without: Vec<(usize, [u8; 32])> =
            observed.iter().copied().enumerate().filter(|(i, _)| !early.iter().any(|(e, _)| e == i)).collect();
        let candidates: Vec<&&(usize, String)> = if db.iter().any(|(i, _)| *i > separator && *i < sbat) {
            Vec::new()
        } else {
            early.iter().filter(|(_, cert)| pinned.iter().take(2).any(|p| p == cert)).collect()
        };
        if candidates.is_empty() {
            values.push(fold(&without.iter().map(|(_, d)| *d).collect::<Vec<_>>()));
        }
        for (moved, _) in candidates {
            let mut digests = Vec::new();
            for (i, digest) in &without {
                if *i == sbat {
                    digests.push(pcr7[*moved].sha256);
                }
                digests.push(*digest);
            }
            values.push(fold(&digests));
        }
    }
    values.dedup();
    Ok(values.iter().map(|value| fold_onto(*value, &[os_separator()])).collect())
}

fn fold_onto(mut value: [u8; 32], digests: &[[u8; 32]]) -> [u8; 32] {
    for digest in digests {
        let mut hash = Sha256::new();
        hash.update(value);
        hash.update(digest);
        value.copy_from_slice(&hash.finalize());
    }
    value
}

fn this_boot() -> Result<Vec<Event>> {
    let bytes = fs::read(LOG).map_err(|e| format!("{LOG}: {e}"))?;
    let mut events = parse(&bytes)?;
    match fs::read_to_string(MEASURED) {
        Ok(text) => events.extend(userspace(&text)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{MEASURED}: {e}")),
    }
    Ok(events)
}

pub fn predict_this_boot(ours: &[u8]) -> Result<Vec<[u8; 32]>> {
    predict(&this_boot()?, current_pcr, ours)
}

pub fn current_pcr(pcr: u32) -> Option<[u8; 32]> {
    unhex(fs::read_to_string(format!("/sys/class/tpm/tpm0/pcr-sha256/{pcr}")).ok()?.trim())
}

pub fn check_this_boot(ours: &[u8]) -> Result<()> {
    let cmdline = fs::read_to_string(CMDLINE).map_err(|e| format!("{CMDLINE}: {e}"))?;
    let running = fs::read_to_string("/proc/cmdline").map_err(|e| format!("/proc/cmdline: {e}"))?;
    if running.trim() != cmdline.trim() {
        return Err("this start used different kernel options".into());
    }
    trustworthy(&this_boot()?, current_pcr, &Expected { ours, db: &MICROSOFT, cmdline: &cmdline })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CERT: &[u8] = b"our-cert";
    const MS: &[u8] = b"microsoft";

    fn var(name: &str, data: &[u8]) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut out = vec![0u8; 16];
        out.extend((units.len() as u64).to_le_bytes());
        out.extend((data.len() as u64).to_le_bytes());
        out.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        out.extend(data);
        out
    }

    fn event(pcr: u32, kind: u32, data: Vec<u8>) -> Event {
        Event { pcr, kind, sha256: Sha256::digest(&data).into(), data }
    }

    fn signed(cert: &[u8]) -> Vec<u8> {
        let mut data = vec![0xaa; 16];
        data.extend(cert);
        data
    }

    fn mok(cert: &[u8]) -> Vec<u8> {
        var("MokListRT", &signed(cert))
    }

    fn good() -> Vec<Event> {
        vec![
            event(7, EV_EFI_VARIABLE_DRIVER_CONFIG, var("SecureBoot", &[1])),
            event(7, EV_EFI_VARIABLE_DRIVER_CONFIG, var("db", b"certs")),
            event(7, 4, vec![0; 4]),
            event(7, EV_EFI_VARIABLE_AUTHORITY, var("db", &signed(MS))),
            event(7, EV_EFI_VARIABLE_AUTHORITY, var("SbatLevel", b"sbat,1")),
            event(7, EV_EFI_VARIABLE_AUTHORITY, mok(CERT)),
        ]
    }

    fn check(events: &[Event], cmdline: &str) -> Result<()> {
        let db = hex(&Sha256::digest(MS));
        trustworthy(events, |pcr| Some(replay(events, pcr)), &Expected { ours: CERT, db: &[&db], cmdline })
    }

    #[test]
    fn accepts_our_chain() {
        assert!(check(&good(), "quiet").is_ok());
        assert!(check(&separated(good(), &[7, 12, 13]), "quiet").is_ok());
        assert_eq!(replay(&separated(Vec::new(), &[12]), 12), separated_empty());
        let mut measured = good();
        measured.push(Event { pcr: 7, kind: USERSPACE, sha256: Sha256::digest("other").into(), data: b"other".to_vec() });
        assert!(check(&measured, "quiet").is_err());
        let mut with_options = good();
        let line: Vec<u8> = "quiet\0".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        with_options.push(event(12, EV_IPL, line));
        assert!(check(&with_options, "quiet\n").is_ok());
    }

    #[test]
    fn rejects_other_signers_and_extras() {
        let mut debian = good();
        debian.push(event(7, EV_EFI_VARIABLE_AUTHORITY, var("Shim", b"debian")));
        assert!(check(&debian, "").unwrap_err().contains("Shim"));

        let mut other_mok = good();
        other_mok.pop();
        other_mok.push(event(7, EV_EFI_VARIABLE_AUTHORITY, mok(b"someone-else")));
        assert!(check(&other_mok, "").is_err());

        let mut off = good();
        off[0] = event(7, EV_EFI_VARIABLE_DRIVER_CONFIG, var("SecureBoot", &[0]));
        assert_eq!(check(&off, "").unwrap_err(), "Secure Boot is off");

        let mut extra = good();
        let line: Vec<u8> = "init=/bin/sh".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        extra.push(event(12, EV_IPL, line));
        assert!(check(&extra, "quiet").is_err());

        let mut other_db = good();
        other_db.push(event(7, EV_EFI_VARIABLE_AUTHORITY, var("db", &signed(b"oem"))));
        assert!(check(&other_db, "").unwrap_err().contains("Microsoft"));

        let mut sysext = good();
        sysext.push(event(13, EV_IPL, b"x".to_vec()));
        assert!(check(&sysext, "").is_err());
    }

    fn shim_event(name: &str, data: &[u8]) -> Event {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut out = SHIM_LOCK.to_vec();
        out.extend((units.len() as u64).to_le_bytes());
        out.extend((data.len() as u64).to_le_bytes());
        out.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        out.extend(data);
        event(7, EV_EFI_VARIABLE_AUTHORITY, out)
    }

    fn ms(cert: &[u8]) -> Event {
        event(7, EV_EFI_VARIABLE_AUTHORITY, var("db", &signed(cert)))
    }

    fn start(option_rom: Option<&[u8]>, shim_cert: &[u8], last: Event) -> Vec<Event> {
        let mut events = vec![
            event(7, EV_EFI_VARIABLE_DRIVER_CONFIG, var("SecureBoot", &[1])),
            event(7, EV_EFI_VARIABLE_DRIVER_CONFIG, var("db", b"certs")),
        ];
        if let Some(rom) = option_rom {
            events.push(ms(rom));
        }
        events.push(event(7, EV_SEPARATOR, vec![0; 4]));
        if option_rom != Some(shim_cert) {
            events.push(ms(shim_cert));
        }
        events.push(shim_event("SbatLevel", b"sbat,1,2024"));
        events.push(last);
        events
    }

    fn separated(mut events: Vec<Event>, pcrs: &[u32]) -> Vec<Event> {
        for &pcr in pcrs {
            events.push(Event { pcr, kind: USERSPACE, sha256: os_separator(), data: OS_SEPARATOR.as_bytes().to_vec() });
        }
        events
    }

    #[test]
    fn reads_systemds_measurements() {
        let text = "\x1e{\"pcr\":7,\"digests\":[{\"hashAlg\":\"sha1\",\"digest\":\"0d3751a5a6707fb8918dfbe6b0d9853ca6c313c4\"},{\"hashAlg\":\"sha256\",\"digest\":\"ff5b9d73dad709633ae76adf444012b57e913a12ed7403c3931145862f35f841\"}],\"content_type\":\"systemd\",\"content\":{\"string\":\"os-separator\",\"eventType\":\"os-separator\"}}\n";
        let events = userspace(text).unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].pcr == 7 && is_separator(&events[0]));
        assert!(userspace("\x1e{\"pcr\":7}").is_err());
    }

    fn predicted(live: &[Event], certs: &[&[u8]]) -> Result<Vec<[u8; 32]>> {
        let pinned: Vec<String> = certs.iter().map(|c| hex(&Sha256::digest(c))).collect();
        predict_with(live, |pcr| Some(replay(live, pcr)), CERT, &pinned)
    }

    #[test]
    fn predicts_the_installed_start() {
        let mut ours = SHIM_LOCK.to_vec();
        ours.extend(CERT);
        let installed_mok = || shim_event("MokListRT", &ours);
        let mut debian_entry = SHIM_LOCK.to_vec();
        debian_entry.extend(b"debian-cert");
        let debian = || shim_event("MokListRT", &debian_entry);

        let unlocking = |events: Vec<Event>| replay(&separated(events, &[7]), 7);
        let live = start(None, MS, debian());
        let installed = unlocking(start(None, MS, installed_mok()));
        assert_eq!(predicted(&live, &[MS, b"rom", b"x"]).unwrap(), vec![installed]);
        assert_eq!(predicted(&separated(start(None, MS, debian()), &[7]), &[MS]).unwrap(), vec![installed]);

        let live = start(Some(b"rom"), MS, debian());
        let values = predicted(&live, &[MS, b"x", b"rom"]).unwrap();
        assert_eq!(values, vec![unlocking(start(Some(b"rom"), MS, installed_mok())), installed]);

        let live = start(Some(MS), MS, debian());
        let values = predicted(&live, &[MS, b"x", b"rom"]).unwrap();
        assert_eq!(values, vec![unlocking(start(Some(MS), MS, installed_mok())), installed]);

        let legacy = start(None, MS, shim_event("Shim", b"debian-cert"));
        assert_eq!(predicted(&legacy, &[MS]).unwrap(), vec![installed]);

        let mut tampered = start(None, MS, debian());
        tampered.push(shim_event("MokListRT", b"someone"));
        assert!(predicted(&tampered, &[MS]).is_err());
        let mut off = start(None, MS, debian());
        off[0] = event(7, EV_EFI_VARIABLE_DRIVER_CONFIG, var("SecureBoot", &[0]));
        assert!(predicted(&off, &[MS]).is_err());
    }

    #[test]
    fn rejects_a_log_that_doesnt_match_the_tpm() {
        let events = good();
        let lying = trustworthy(&events, |_| Some([0; 32]), &Expected { ours: CERT, db: &[], cmdline: "" });
        assert!(lying.unwrap_err().contains("doesn't match"));
    }

    #[test]
    fn parses_the_crypto_agile_format() {
        let mut log = Vec::new();
        log.extend(0u32.to_le_bytes());
        log.extend(EV_NO_ACTION.to_le_bytes());
        log.extend([0u8; 20]);
        let mut spec = b"Spec ID Event03\0".to_vec();
        spec.extend([0u8; 8]);
        spec.extend(1u32.to_le_bytes());
        spec.extend(SHA256.to_le_bytes());
        spec.extend(32u16.to_le_bytes());
        spec.push(0);
        log.extend((spec.len() as u32).to_le_bytes());
        log.extend(&spec);
        let data = var("SecureBoot", &[1]);
        log.extend(7u32.to_le_bytes());
        log.extend(EV_EFI_VARIABLE_DRIVER_CONFIG.to_le_bytes());
        log.extend(1u32.to_le_bytes());
        log.extend(SHA256.to_le_bytes());
        let digest: [u8; 32] = Sha256::digest(&data).into();
        log.extend(digest);
        log.extend((data.len() as u32).to_le_bytes());
        log.extend(&data);
        let events = parse(&log).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].pcr, events[0].kind, events[0].sha256), (7, EV_EFI_VARIABLE_DRIVER_CONFIG, digest));
        assert!(parse(&log[..log.len() - 1]).is_err());
    }
}
