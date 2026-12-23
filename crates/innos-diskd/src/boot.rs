use std::{fs, path::Path, process::Command};

use crate::{
    disks,
    image::write_file,
    run::{Result, attempt, output, run},
};

pub const UKI: &str = "usr/lib/innos/boot/innos.efi";
pub const LOADER: &str = "usr/lib/innos/boot/systemd-boot.efi";
const TRIES: u32 = 3;
const LABEL: &str = "innaticalOS";

pub enum Source<'a> {
    Root(&'a str),
    Layers(&'a [String]),
}

impl Source<'_> {
    pub fn read(&self, path: &str) -> Result<Vec<u8>> {
        match self {
            Source::Root(root) => {
                fs::read(format!("{root}/{path}")).map_err(|e| format!("{path}: {e}"))
            }
            Source::Layers(layers) => {
                for layer in layers.iter().rev() {
                    let out = Command::new("unsquashfs")
                        .args(["-cat", layer, path])
                        .output()
                        .map_err(|e| e.to_string())?;
                    if out.status.success() && !out.stdout.is_empty() {
                        return Ok(out.stdout);
                    }
                }
                Err(format!("the image has no {path}"))
            }
        }
    }
}

fn arch() -> (&'static str, &'static str) {
    match std::env::consts::ARCH {
        "aarch64" => ("aa64", "AA64"),
        _ => ("x64", "X64"),
    }
}

fn place(path: &str, bytes: &[u8]) -> Result<()> {
    if fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    if let Some(parent) = Path::new(path).parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let temp = format!("{path}.new");
    fs::write(&temp, bytes).map_err(|e| format!("{path}: {e}"))?;
    fs::File::open(&temp)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())?;
    fs::rename(&temp, path).map_err(|e| format!("{path}: {e}"))
}

/// Puts shim, our signed systemd-boot and its settings on the EFI partition. shim starts whatever is named grub*.efi next to it.
pub fn install_loader(source: &Source, esp: &str, removable: bool) -> Result<()> {
    let (arch, upper) = arch();
    let shim = source.read(&format!("usr/lib/shim/shim{arch}.efi.signed"))?;
    let manager = source.read(&format!("usr/lib/shim/mm{arch}.efi.signed"))?;
    let loader = source.read(LOADER)?;
    let mut dirs = vec![(format!("{esp}/EFI/innos"), format!("shim{arch}.efi"))];
    if removable {
        dirs.push((format!("{esp}/EFI/BOOT"), format!("BOOT{upper}.EFI")));
    }
    for (dir, first) in dirs {
        place(&format!("{dir}/{first}"), &shim)?;
        place(&format!("{dir}/mm{arch}.efi"), &manager)?;
        place(&format!("{dir}/grub{arch}.efi"), &loader)?;
    }
    write_file(&format!("{esp}/loader/loader.conf"), LOADER_CONF)
}

pub const DEVICE_TREES: &str = "usr/lib/innos/boot/devicetrees.bin";

/// Gives a Mac the device trees that match the image's kernel, keeping the m1n1 and U-Boot Asahi's installer chose.
pub fn install_device_trees(source: &Source, esp: &str) -> Result<()> {
    if disks::system_esp().is_none() {
        return Ok(());
    }
    let trees = source.read(DEVICE_TREES)?;
    let path = format!("{esp}/m1n1/boot.bin");
    let old = fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
    let new = with_device_trees(&old, &trees)
        .ok_or("This Mac's boot file isn't one Asahi's installer made, so it was left alone.")?;
    if new == old {
        return Ok(());
    }
    place(&format!("{path}.old"), &old)?;
    place(&path, &new)
}

/// boot.bin is m1n1, then a device tree for each Mac, then a gzipped U-Boot and m1n1's settings.
fn with_device_trees(boot: &[u8], trees: &[u8]) -> Option<Vec<u8>> {
    if after_device_trees(trees, 0)? != trees.len() {
        return None;
    }
    let starts = boot.windows(4).enumerate().filter(|(_, w)| *w == FDT_MAGIC);
    let (start, end) = starts
        .filter_map(|(at, _)| Some((at, after_device_trees(boot, at)?)))
        .find(|(_, end)| boot[*end..].starts_with(&GZIP_MAGIC))?;
    Some([&boot[..start], trees, &boot[end..]].concat())
}

const FDT_MAGIC: [u8; 4] = [0xd0, 0x0d, 0xfe, 0xed];
const FDT_HEADER: usize = 40;
const GZIP_MAGIC: [u8; 3] = [0x1f, 0x8b, 0x08];

fn after_device_trees(bytes: &[u8], start: usize) -> Option<usize> {
    let mut at = start;
    while bytes[at..].starts_with(&FDT_MAGIC) {
        let size = u32::from_be_bytes(bytes.get(at + 4..at + 8)?.try_into().ok()?) as usize;
        if size < FDT_HEADER || size > bytes.len() - at {
            return None;
        }
        at += size;
    }
    (at > start).then_some(at)
}

pub fn has_fallback(esp: &str) -> bool {
    let (arch, _) = arch();
    Path::new(&format!("{esp}/EFI/BOOT/grub{arch}.efi")).exists()
}

pub const LOADER_CONF: &str = "timeout 0\neditor no\nauto-entries yes\nauto-firmware yes\nreboot-for-bitlocker yes\nconsole-mode keep\n";

pub fn boot_entry(disk: &str, esp_number: u32) -> Result<()> {
    // A Mac's U-Boot can't save boot entries; it starts EFI/BOOT.
    if disks::system_esp().is_some() {
        return Ok(());
    }
    let listing = output("efibootmgr", &[]).unwrap_or_default();
    for line in listing.lines() {
        let Some(rest) = line.strip_prefix("Boot") else {
            continue;
        };
        let Some((number, name)) = rest.split_at_checked(4) else {
            continue;
        };
        let name = name.trim_start_matches('*').trim_start();
        if number.chars().all(|c| c.is_ascii_hexdigit())
            && (name == LABEL || name.starts_with(&format!("{LABEL}\t")))
        {
            let _ = run("efibootmgr", &["-q", "-b", number, "-B"]);
        }
    }
    let (arch, _) = arch();
    run(
        "efibootmgr",
        &[
            "-q",
            "-c",
            "-d",
            disk,
            "-p",
            &esp_number.to_string(),
            "-L",
            LABEL,
            "-l",
            &format!("\\EFI\\innos\\shim{arch}.efi"),
        ],
    )
}

pub fn uki_version(name: &str) -> Option<&str> {
    let stem = name.strip_prefix("innos-")?.strip_suffix(".efi")?;
    Some(stem.split_once('+').map_or(stem, |(v, _)| v))
}

fn ukis(xbootldr: &str) -> Vec<(String, String)> {
    fs::read_dir(format!("{xbootldr}/EFI/Linux"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            uki_version(&name).map(|v| (v.to_owned(), name.clone()))
        })
        .collect()
}

/// Adds the image's signed UKI with boot counting, so systemd-boot falls back to the previous one if it keeps failing.
pub fn install_uki(source: &Source, xbootldr: &str, version: &str) -> Result<()> {
    let uki = source.read(UKI)?;
    for (found, name) in ukis(xbootldr) {
        if found == version {
            let _ = fs::remove_file(format!("{xbootldr}/EFI/Linux/{name}"));
        }
    }
    place(
        &format!("{xbootldr}/EFI/Linux/innos-{version}+{TRIES}.efi"),
        &uki,
    )
}

const BOOT_COUNT: &str =
    "/sys/firmware/efi/efivars/LoaderBootCountPath-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

/// systemd-boot counts down tries in the UKI's name; once a start gets this far, drop the counter so it's kept.
pub fn bless(xbootldr: &str) -> Result<()> {
    let Ok(raw) = fs::read(BOOT_COUNT) else {
        return Ok(());
    };
    let units: Vec<u16> = raw
        .get(4..)
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let path = String::from_utf16_lossy(&units)
        .trim_end_matches('\0')
        .to_owned();
    let name = path.rsplit('\\').next().unwrap_or_default();
    let version = uki_version(name).ok_or_else(|| format!("{path} isn't an innaticalOS start"))?;
    let from = format!("{xbootldr}/EFI/Linux/{name}");
    if !Path::new(&from).exists() {
        return Ok(());
    }
    fs::rename(&from, format!("{xbootldr}/EFI/Linux/innos-{version}.efi"))
        .map_err(|e| format!("{from}: {e}"))?;
    run("sync", &["-f", xbootldr])
}

fn out_of_tries(name: &str) -> bool {
    name.strip_suffix(".efi")
        .and_then(|stem| stem.split_once('+'))
        .is_some_and(|(_, tries)| tries.split('-').next() == Some("0"))
}

/// A newer version that used up its tries, which means systemd-boot went back to the one running now.
pub fn gave_up_on(xbootldr: &str, current: &str) -> Option<String> {
    ukis(xbootldr)
        .into_iter()
        .filter(|(version, name)| version.as_str() > current && out_of_tries(name))
        .map(|(version, _)| version)
        .max()
}

pub fn prune(xbootldr: &str, keep: &[String]) {
    for (version, name) in ukis(xbootldr) {
        if !keep.contains(&version) {
            let _ = fs::remove_file(format!("{xbootldr}/EFI/Linux/{name}"));
        }
    }
}

pub const MOK_PASSWORD: &str = "inn";

/// Asks shim to trust our key. The person confirms it once in MokManager on the next start.
pub fn request_mok(cert: &str) -> Result<bool> {
    let (_, state) = attempt("mokutil", &["--sb-state"]);
    if !state.contains("SecureBoot enabled") {
        return Ok(false);
    }
    let (_, test) = attempt("mokutil", &["--test-key", cert]);
    if test.contains("already enrolled") {
        return Ok(false);
    }
    let hash = output("mokutil", &[&format!("--generate-hash={MOK_PASSWORD}")])?;
    let file = format!("{}/innos-mok.hash", std::env::temp_dir().display());
    fs::write(&file, hash.trim()).map_err(|e| e.to_string())?;
    let imported = run("mokutil", &["--import", cert, "--hash-file", &file]);
    let _ = fs::remove_file(&file);
    imported.map(|()| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_versions_with_and_without_boot_counters() {
        assert_eq!(
            uki_version("innos-20261220.101500+3.efi"),
            Some("20261220.101500")
        );
        assert_eq!(
            uki_version("innos-20261220.101500+1-2.efi"),
            Some("20261220.101500")
        );
        assert_eq!(
            uki_version("innos-20261220.101500.efi"),
            Some("20261220.101500")
        );
        assert_eq!(uki_version("other.efi"), None);
    }

    #[test]
    fn knows_when_a_version_ran_out_of_tries() {
        assert!(out_of_tries("innos-20261220.101500+0-3.efi"));
        assert!(out_of_tries("innos-20261220.101500+0.efi"));
        assert!(!out_of_tries("innos-20261220.101500+1-2.efi"));
        assert!(!out_of_tries("innos-20261220.101500+3.efi"));
        assert!(!out_of_tries("innos-20261220.101500.efi"));
    }

    fn tree(fill: u8, size: usize) -> Vec<u8> {
        let mut tree = vec![fill; size];
        tree[..4].copy_from_slice(&FDT_MAGIC);
        tree[4..8].copy_from_slice(&(size as u32).to_be_bytes());
        tree
    }

    #[test]
    fn swaps_only_the_device_trees() {
        let m1n1 = [b"m1n1".as_slice(), &FDT_MAGIC, b"\0\0\0\x01code"].concat();
        let uboot = [GZIP_MAGIC.as_slice(), b"u-boot", b"\nchosen.x=1\n"].concat();
        let boot = [m1n1.clone(), tree(1, 64), tree(2, 80), uboot.clone()].concat();
        let trees = [tree(3, 100), tree(4, 48), tree(5, 41)].concat();
        assert_eq!(
            with_device_trees(&boot, &trees),
            Some([m1n1.clone(), trees.clone(), uboot.clone()].concat())
        );
        assert_eq!(with_device_trees(&[m1n1, uboot].concat(), &trees), None);
        assert_eq!(with_device_trees(&boot, b"not device trees"), None);
        assert_eq!(with_device_trees(&boot, &trees[..trees.len() - 1]), None);
    }

    #[test]
    #[ignore = "needs Asahi's boot.bin and an image's device trees"]
    fn swaps_the_device_trees_in_asahis_own_boot_file() {
        let read = |name: &str| fs::read(std::env::var(name).unwrap()).unwrap();
        let (boot, trees) = (read("BOOT_BIN"), read("DEVICE_TREES"));
        let new = with_device_trees(&boot, &trees).unwrap();
        assert_eq!(with_device_trees(&new, &trees).unwrap(), new);
        fs::write(std::env::var("OUT").unwrap(), new).unwrap();
    }

    #[test]
    fn hides_the_menu_and_keeps_bitlocker_happy() {
        assert!(LOADER_CONF.starts_with("timeout 0\n"));
        assert!(LOADER_CONF.contains("editor no\n"));
        assert!(LOADER_CONF.contains("reboot-for-bitlocker yes\n"));
    }
}
