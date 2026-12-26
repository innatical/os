use std::{
    fs,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use crate::{
    eventlog,
    passwords::{self, Slot},
    prompt::{Kind, Prompt},
    run::{Result, attempt, input, output, run},
};

const NAME: &str = "innos-root";
const LABEL: &str = "innos";
const LOADER_PART: &str = "/sys/firmware/efi/efivars/LoaderDevicePartUUID-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
const TPM_BANKS: &str = "/sys/firmware/efi/efivars/LoaderTpm2ActivePcrBanks-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
const TPM_TABLE: &str = "/sys/firmware/acpi/tables/TPM2";
const TPM: &str = "/dev/tpmrm0";
pub const CERT: &str = "/usr/share/innos/secure-boot.der";
const PCR_KEY: &str = "/.extra/tpm2-pcr-public-key.pem";
const PCR_SIGNATURE: &str = "/.extra/tpm2-pcr-signature.json";
const KEY_FILE: &str = "/run/innos-unlock.key";
const NOT_SEALED: &str = "/run/innos/disk-not-sealed";
const BY_PASSWORD: &str = "/run/innos/disk-by-password";
pub const IMAGE_PCR_KEY: &str = "/usr/share/innos/pcr-signing.pem";

struct Token {
    pcrs: bool,
    pubkey: String,
}

pub fn unlock() -> Result<()> {
    let tpm = wait_for_tpm()?;
    let root = find_root()?;
    let fstype = output("blkid", &["-p", "-s", "TYPE", "-o", "value", &root]).unwrap_or_default();
    if fstype.trim() != "crypto_LUKS" {
        if fstype.trim() != "btrfs" {
            return Err(format!("{root} isn't an innaticalOS system partition"));
        }
        let sectors = output("blockdev", &["--getsz", &root])?.trim().to_owned();
        run("dmsetup", &["create", NAME, "--table", &format!("0 {sectors} linear {root} 0")])?;
        return seal(tpm);
    }
    let tokens = tpm_tokens(&root);
    if tpm && !tokens.is_empty() && attach_with_tpm(&root) {
        eprintln!("innos: the TPM unlocked the disk ({} slot{})", tokens.len(), if tokens.len() == 1 { "" } else { "s" });
        let tightened = tighten(&root, &tokens);
        seal(tpm)?;
        crate::recovery::announce_used(&root);
        if let Err(why) = tightened {
            note(&why);
        }
        return Ok(());
    }
    let passwords = passwords::slots(&root);
    let layout = passwords::layout(&root).filter(|_| !passwords.is_empty());
    if let Some(layout) = &layout {
        passwords::use_layout(layout);
    }
    let key = ask(&root, &passwords, layout.as_deref().unwrap_or("us"))?;
    let enrolled = if tpm { enroll(&root, &key) } else { Err("this computer has no TPM".into()) };
    seal(tpm)?;
    crate::recovery::announce_used(&root);
    if let Err(why) = enrolled {
        if passwords.is_empty() || !tokens.is_empty() {
            note(&why);
        } else {
            let _ = fs::create_dir_all("/run/innos");
            let _ = fs::write(BY_PASSWORD, "");
        }
    }
    Ok(())
}

fn note(why: &str) {
    eprintln!("innos: the disk isn't sealed to this computer's TPM: {why}");
    let _ = fs::create_dir_all("/run/innos");
    let _ = fs::write(NOT_SEALED, format!("{why}\n"));
}

fn wait_for_tpm() -> Result<bool> {
    let banks = fs::read(TPM_BANKS).ok().map(|raw| efi_string(&raw)).and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok());
    let expected = banks.is_some_and(|b| b != 0) || Path::new(TPM_TABLE).exists() || Path::new("/sys/class/tpm/tpm0").exists();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !Path::new(TPM).exists() {
        if !expected {
            return Ok(false);
        }
        if Instant::now() >= deadline {
            return Err("this computer has a TPM but it never showed up".into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(true)
}

fn efi_string(raw: &[u8]) -> String {
    let units: Vec<u16> = raw.get(4..).unwrap_or_default().as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16_lossy(&units).trim_end_matches('\0').to_owned()
}

fn find_root() -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match locate() {
            Ok(Some(root)) => return Ok(root),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(250)),
            Ok(None) => return Err("the innaticalOS partition never showed up".into()),
            Err(e) => return Err(e),
        }
    }
}

fn locate() -> Result<Option<String>> {
    let raw = fs::read(LOADER_PART).map_err(|e| format!("the boot loader didn't say which disk it started from: {e}"))?;
    let uuid = efi_string(&raw).to_ascii_lowercase();
    let link = format!("/dev/disk/by-partuuid/{uuid}");
    let Ok(esp) = fs::canonicalize(&link) else { return Ok(None) };
    let esp = esp.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or("bad boot partition")?;
    let disk = fs::canonicalize(format!("/sys/class/block/{esp}/.."))
        .map_err(|e| e.to_string())?
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or("couldn't find the boot disk")?;
    let mut found = Vec::new();
    for entry in fs::read_dir(format!("/sys/block/{disk}")).map_err(|e| e.to_string())?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&disk) || !entry.path().join("partition").exists() {
            continue;
        }
        let node = format!("/dev/{name}");
        let label = output("blkid", &["-p", "-s", "PART_ENTRY_NAME", "-o", "value", &node]).unwrap_or_default();
        if label.trim() == LABEL {
            found.push(node);
        }
    }
    match found.len() {
        0 => Ok(None),
        1 => Ok(found.pop()),
        _ => Err(format!("more than one partition on {disk} is called {LABEL}")),
    }
}

fn tpm_tokens(root: &str) -> Vec<Token> {
    let Some(json) = output("cryptsetup", &["luksDump", "--dump-json-metadata", root])
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    else {
        return Vec::new();
    };
    json["tokens"]
        .as_object()
        .into_iter()
        .flat_map(|tokens| tokens.values())
        .filter(|t| t["type"] == "systemd-tpm2")
        .map(|t| Token {
            pcrs: t["tpm2-pcrs"].as_array().is_some_and(|p| !p.is_empty()),
            pubkey: t["tpm2_pubkey"].as_str().unwrap_or_default().to_owned(),
        })
        .collect()
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The installer may leave a slot per predicted PCR 7 value, and older builds' slots may use a retired
/// signing key; once a start passes the event-log check, they're replaced by one slot for this start.
fn tighten(root: &str, tokens: &[Token]) -> Result<()> {
    let pem = fs::read(PCR_KEY).map_err(|e| format!("{PCR_KEY}: {e}"))?;
    let current = base64(&pem);
    let weak = tokens.iter().any(|t| !t.pcrs);
    let moved = tokens.iter().any(|t| t.pubkey != current);
    if !weak && !moved && tokens.len() == 1 {
        return Ok(());
    }
    let result = gate().and_then(|()| {
        run(
            &tool("systemd-cryptenroll"),
            &[
                "--unlock-tpm2-device=auto",
                "--tpm2-device=auto",
                &format!("--tpm2-public-key={PCR_KEY}"),
                "--tpm2-public-key-pcrs=11",
                "--tpm2-pcrs=7+12+13",
                "--wipe-slot=tpm2",
                root,
            ],
        )
    });
    match result {
        Ok(()) => Ok(()),
        Err(why) if weak => {
            let wiped = run(&tool("systemd-cryptenroll"), &["--wipe-slot=tpm2", root]);
            Err(match wiped {
                Ok(()) => why,
                Err(e) => format!("{why}; a TPM slot without PCR 7 couldn't be removed either: {e}"),
            })
        }
        Err(why) if moved => Err(format!("couldn't move the disk to the new signing key: {why}")),
        Err(why) => {
            eprintln!("innos: kept the install-time TPM slots: {why}");
            Ok(())
        }
    }
}

fn gate() -> Result<()> {
    if !Path::new(PCR_KEY).exists() {
        return Err("this build has no signed boot policy".into());
    }
    let ours = fs::read(CERT).map_err(|e| format!("{CERT}: {e}"))?;
    eventlog::check_this_boot(&ours)
}

fn tool(name: &str) -> String {
    [format!("/usr/bin/{name}"), format!("/usr/lib/systemd/{name}")]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or_else(|| name.to_owned())
}

fn attach_with_tpm(root: &str) -> bool {
    let options = format!("tpm2-device=auto,headless=true,discard,tpm2-signature={PCR_SIGNATURE}");
    let (ok, text) = attempt(&tool("systemd-cryptsetup"), &["attach", NAME, root, "-", &options]);
    if !ok {
        eprintln!("innos: the TPM didn't unlock the disk: {}", text.trim());
    }
    ok && Path::new(&format!("/dev/mapper/{NAME}")).exists()
}

fn open_with_recovery_key(root: &str, key: &str, slots: &[String]) -> bool {
    let open = ["open", "--type", "luks", "--allow-discards", "--key-file=-", root, NAME];
    if slots.is_empty() {
        return input("cryptsetup", &open, key).is_ok();
    }
    let opened = slots.iter().find(|slot| input("cryptsetup", &[&open[..], &["--key-slot", slot]].concat(), key).is_ok());
    if let Some(slot) = opened {
        crate::recovery::mark_used(root, slot);
    }
    opened.is_some()
}

pub fn normalize(typed: &str) -> String {
    crate::recovery::normalize(typed)
}

/// Opens the disk with what's typed, a password or the recovery key, and returns it.
fn ask(root: &str, passwords: &[Slot], layout: &str) -> Result<String> {
    let recovery = crate::recovery::slots(root);
    let mut prompt = Prompt::new(!passwords.is_empty(), layout);
    loop {
        let (kind, typed) = prompt.read()?;
        if typed.is_empty() {
            continue;
        }
        if kind != Kind::Recovery && passwords::open(root, NAME, &typed, passwords, false) {
            prompt.done();
            passwords::hand_over(&typed);
            return Ok(typed);
        }
        let key = normalize(&typed);
        let unknown = crate::recovery::unknown_word(&key);
        if unknown.is_none() && !key.is_empty() && open_with_recovery_key(root, &key, &recovery) {
            prompt.done();
            return Ok(key);
        }
        prompt.wrong(&match (kind, unknown) {
            (Kind::Password, _) => "That password didn't work.".to_owned(),
            (Kind::Recovery, Some(word)) => format!("\"{word}\" isn't one of the recovery key words."),
            (Kind::Recovery, None) => "That recovery key didn't work.".to_owned(),
            (Kind::Either, _) => "That didn't work.".to_owned(),
        });
    }
}

/// The old slots are wiped first: cryptenroll skips a policy that's already enrolled, even when a cleared or replaced TPM sealed it.
fn enroll(root: &str, key: &str) -> Result<()> {
    gate()?;
    let unlock = format!("--unlock-key-file={KEY_FILE}");
    let public = format!("--tpm2-public-key={PCR_KEY}");
    let cryptenroll = tool("systemd-cryptenroll");
    let result = write_key(key).and_then(|()| run(&cryptenroll, &[&unlock, "--wipe-slot=tpm2", root])).and_then(|()| {
        run(&cryptenroll, &[&unlock, "--tpm2-device=auto", &public, "--tpm2-public-key-pcrs=11", "--tpm2-pcrs=7+12+13", root])
    });
    let _ = fs::write(KEY_FILE, vec![0u8; key.len()]);
    let _ = fs::remove_file(KEY_FILE);
    result
}

fn write_key(key: &str) -> Result<()> {
    let _ = fs::remove_file(KEY_FILE);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(KEY_FILE).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut file, key.as_bytes()).map_err(|e| e.to_string())
}

/// Moves PCR 11 past the state the disk key is sealed to, so nothing else this boot can unseal it.
fn seal(tpm: bool) -> Result<()> {
    if !tpm {
        return Ok(());
    }
    run(&tool("systemd-pcrextend"), &["innos-disk-unlocked"]).map_err(|e| format!("couldn't close the TPM for this start: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_keys_ignore_spaces_and_case() {
        assert_eq!(normalize(" ABCD-efgh \n"), "abcd-efgh");
    }

    #[test]
    fn encodes_base64_like_systemd() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"-----BEGIN"), "LS0tLS1CRUdJTg==");
    }
}
