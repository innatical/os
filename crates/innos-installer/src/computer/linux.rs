use std::{
    env,
    ffi::CString,
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Mutex, OnceLock, PoisonError},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{Computer, GIB, Part, boot};
use crate::image::Arch;

pub const SUPPORTED: bool = true;

const LABEL: &str = "INNOS_SETUP";
const BASIC_DATA: &str = "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7";
const INNOS_ROOT: &str = "ca7d7ccb-63ed-4c53-861c-1742536059cc";
const EFIVARS: &str = "/sys/firmware/efi/efivars";
const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
const LASTING: u32 = 0x7;
const IMMUTABLE: libc::c_int = 0x10;
const HELPER: &str = "--innos-root-helper";
/// btrfs shrinks by whole chunks and needs room to move them.
const BTRFS_SLACK: u64 = 4 * GIB;
const ALLOWED: [&str; 8] = ["btrfs", "cryptsetup", "sfdisk", "partx", "udevadm", "mkfs.vfat", "mount", "umount"];

pub fn name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| release_name(&fs::read_to_string("/etc/os-release").unwrap_or_default()).unwrap_or_else(|| "Linux".into()))
}

fn release_name(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix("NAME="))
        .map(|value| value.trim().trim_matches(['"', '\'']).to_owned())
        .filter(|value| !value.is_empty())
}

fn read(path: impl AsRef<Path>) -> Result<String> {
    let path = path.as_ref();
    Ok(fs::read_to_string(path).with_context(|| format!("couldn't read {}", path.display()))?.trim().to_owned())
}

/// sysfs counts in 512-byte sectors, whatever the disk's own sector size.
fn bytes(path: impl AsRef<Path>) -> Result<u64> {
    Ok(read(path)?.parse::<u64>()? * 512)
}

fn block(name: &str) -> PathBuf {
    Path::new("/sys/class/block").join(name)
}

/// Found by device number, since /dev/mapper nodes aren't always symlinks.
fn kernel_name(device: impl AsRef<Path>) -> Result<String> {
    let number = number(device)?;
    let path = fs::canonicalize(format!("/sys/dev/block/{}:{}", libc::major(number), libc::minor(number)))?;
    Ok(path.file_name().context("odd device")?.to_string_lossy().into_owned())
}

fn number(device: impl AsRef<Path>) -> Result<libc::dev_t> {
    let device = device.as_ref();
    Ok(fs::metadata(device).with_context(|| format!("couldn't find {}", device.display()))?.rdev() as libc::dev_t)
}

fn base(device: &str) -> &str {
    device.rsplit('/').next().unwrap_or(device)
}

#[derive(Debug, PartialEq)]
struct Mount {
    device: String,
    target: String,
    kind: String,
    writable: bool,
}

fn mounts(text: &str) -> Vec<Mount> {
    let unescape = |field: &str| {
        let mut out = String::new();
        let mut rest = field;
        while let Some(at) = rest.find('\\') {
            out.push_str(&rest[..at]);
            match rest.get(at + 1..at + 4).and_then(|code| u8::from_str_radix(code, 8).ok()) {
                Some(byte) => {
                    out.push(byte as char);
                    rest = &rest[at + 4..];
                }
                None => {
                    out.push('\\');
                    rest = &rest[at + 1..];
                }
            }
        }
        out + rest
    };
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (device, target, kind, options) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
            Some(Mount {
                device: unescape(device),
                target: unescape(target),
                kind: kind.to_owned(),
                writable: options.split(',').any(|o| o == "rw"),
            })
        })
        .collect()
}

#[derive(Debug)]
struct Root {
    disk: String,
    partition: String,
    number: u32,
    crypt: Option<String>,
    kind: String,
    holder: u64,
    used: u64,
    /// btrfs only resizes through a read-write mount.
    mount: Option<String>,
    devices: usize,
}

fn root() -> Result<Root> {
    let mounts = mounts(&fs::read_to_string("/proc/self/mounts")?);
    let source = ["/", "/sysroot", "/var", "/home"]
        .iter()
        .find_map(|target| mounts.iter().find(|m| m.target == *target && m.device.starts_with("/dev/")))
        .with_context(|| format!("Couldn't find the disk {} is on.", name()))?;
    let device = number(&source.device)?;
    let same = |m: &&Mount| m.kind == source.kind && number(&m.device).is_ok_and(|d| d == device);
    let holder = kernel_name(&source.device)?;
    let (partition, crypt) = if block(&holder).join("partition").exists() {
        (holder.clone(), None)
    } else {
        let uuid = read(block(&holder).join("dm/uuid")).unwrap_or_default();
        let under: Vec<_> = fs::read_dir(block(&holder).join("slaves")).map(|d| d.flatten().collect()).unwrap_or_default();
        if !uuid.starts_with("CRYPT-") || under.len() != 1 {
            bail!("{} is on a volume group or RAID, which can't be set up from here. Use a USB stick instead.", name());
        }
        let name = read(block(&holder).join("dm/name"))?;
        (under[0].file_name().to_string_lossy().into_owned(), Some(name))
    };
    if !block(&partition).join("partition").exists() {
        bail!("{} isn't on a regular disk partition, so it can't be set up from here. Use a USB stick instead.", name());
    }
    let disk = fs::canonicalize(block(&partition))?
        .parent()
        .and_then(Path::file_name)
        .context("Couldn't find the disk")?
        .to_string_lossy()
        .into_owned();
    let devices = fs::read_dir("/sys/fs/btrfs")
        .into_iter()
        .flatten()
        .flatten()
        .map(|fs| fs.path().join("devices"))
        .find(|devices| devices.join(&holder).exists())
        .map_or(0, |devices| fs::read_dir(devices).map_or(0, Iterator::count));
    Ok(Root {
        number: read(block(&partition).join("partition"))?.parse()?,
        used: used(&source.target)?,
        holder: bytes(block(&holder).join("size"))?,
        mount: mounts.iter().filter(same).find(|m| m.writable).map(|m| m.target.clone()),
        kind: source.kind.clone(),
        disk,
        partition,
        crypt,
        devices,
    })
}

fn used(target: &str) -> Result<u64> {
    let path = CString::new(target)?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok((stats.f_blocks - stats.f_bfree) as u64 * stats.f_frsize as u64)
}

impl Root {
    fn can_shrink(&self) -> bool {
        self.kind == "btrfs" && self.devices == 1 && self.mount.is_some()
    }

    fn size(&self) -> Result<u64> {
        bytes(block(&self.partition).join("size"))
    }

    /// None while a LUKS mapping is still bigger than its partition, until the next restart.
    fn header(&self) -> Result<Option<u64>> {
        Ok(self.size()?.checked_sub(self.holder))
    }
}

fn partitions(disk: &str) -> Result<Vec<(String, Part)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(Path::new("/sys/block").join(disk))?.flatten() {
        let path = entry.path();
        if path.join("partition").exists() {
            let part = Part { offset: bytes(path.join("start"))?, size: bytes(path.join("size"))? };
            found.push((entry.file_name().to_string_lossy().into_owned(), part));
        }
    }
    found.sort_by_key(|(_, p)| p.offset);
    Ok(found)
}

fn has(program: &str) -> bool {
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path).chain(["/usr/sbin".into(), "/sbin".into()]).any(|dir| dir.join(program).is_file())
}

fn tool(program: &str) -> String {
    ["/usr/sbin", "/sbin", "/usr/bin", "/bin"]
        .iter()
        .map(|dir| Path::new(dir).join(program))
        .find(|path| path.is_file())
        .map_or_else(|| program.to_owned(), |path| path.to_string_lossy().into_owned())
}

fn on_battery() -> bool {
    fs::read_dir("/sys/class/power_supply")
        .into_iter()
        .flatten()
        .flatten()
        .any(|supply| read(supply.path().join("status")).is_ok_and(|s| s == "Discharging"))
}

fn memory() -> u64 {
    let text = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    text.lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
        .map_or(0, |kib| kib * 1024)
}

pub fn inspect() -> Result<Computer> {
    let uefi = Path::new("/sys/firmware/efi").exists();
    let mut computer = Computer {
        arch: if cfg!(target_arch = "aarch64") { Arch::Arm } else { Arch::Pc },
        uefi,
        secure_boot: uefi && Vars.read_var("SecureBoot").ok().flatten().is_some_and(|v| v == [1]),
        gpt: false,
        unsupported: None,
        can_shrink: false,
        memory: memory(),
        on_battery: on_battery(),
        bitlocker: false,
        disk: String::new(),
        disk_name: "this disk".into(),
        disk_size: 0,
        sector: 512,
        system: Part { offset: 0, size: 0 },
        system_min: 0,
        parts: Vec::new(),
    };
    let root = match root() {
        Ok(root) => root,
        Err(error) => {
            computer.unsupported = Some(error.to_string());
            return Ok(computer);
        }
    };
    let disk = Path::new("/sys/block").join(&root.disk);
    let parts = partitions(&root.disk)?;
    let system = parts.iter().find(|(name, _)| *name == root.partition).map(|(_, p)| *p).context("Couldn't find the system's partition.")?;
    let pttype = Command::new("lsblk").args(["-dno", "PTTYPE", &format!("/dev/{}", root.disk)]).output()?;
    computer.gpt = String::from_utf8_lossy(&pttype.stdout).trim() == "gpt";
    computer.can_shrink = root.can_shrink() && (root.crypt.is_none() || has("cryptsetup")) && has("btrfs");
    computer.unsupported = ["pkexec", "sfdisk", "partx", "mkfs.vfat"]
        .into_iter()
        .find(|program| !has(program))
        .map(|program| format!("This computer doesn't have {program}, which setup needs. Use a USB stick instead."));
    computer.disk = format!("/dev/{}", root.disk);
    computer.disk_name = read(disk.join("device/model")).ok().filter(|n| !n.is_empty()).unwrap_or_else(|| "this disk".into());
    computer.disk_size = bytes(disk.join("size"))?;
    computer.sector = read(disk.join("queue/logical_block_size"))?.parse()?;
    computer.system = system;
    match root.header()? {
        Some(header) if computer.can_shrink => computer.system_min = header + root.used + BTRFS_SLACK,
        Some(_) => computer.system_min = system.size,
        None => computer.unsupported = Some(format!("Restart {}, then open this app again.", name())),
    }
    computer.parts = parts.into_iter().map(|(_, p)| p).collect();
    Ok(computer)
}

pub fn folder() -> Result<PathBuf> {
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".local/state")))
        .context("There's no home folder to keep setup's progress in.")?;
    let dir = base.join("innos-installer");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn by_id(partition: &str) -> PathBuf {
    Path::new("/dev/disk/by-partuuid").join(partition.trim_matches(['{', '}']).to_ascii_lowercase())
}

pub fn exists(partition: &str) -> Result<bool> {
    Ok(by_id(partition).exists())
}

pub fn installed(disk: &str, setup: Part) -> Result<bool> {
    for (name, part) in partitions(base(disk))? {
        if (part.offset + part.size).abs_diff(setup.offset) > 2 << 20 {
            continue;
        }
        let kind = Command::new("lsblk").args(["-dno", "PARTTYPE", &format!("/dev/{name}")]).output()?;
        if String::from_utf8_lossy(&kind.stdout).trim().eq_ignore_ascii_case(INNOS_ROOT) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn sectors(bytes: u64, sector: u64) -> u64 {
    bytes / sector
}

fn sector_size(disk: &str) -> Result<u64> {
    Ok(read(Path::new("/sys/block").join(base(disk)).join("queue/logical_block_size"))?.parse()?)
}

pub fn shrink(size: u64) -> Result<()> {
    let root = root()?;
    let mount = root.mount.as_deref().filter(|_| root.can_shrink()).context("This system's disk can't shrink while it's running.")?;
    let header = root.header()?.with_context(|| format!("Restart {}, then try again.", name()))?;
    let holder = size.checked_sub(header).context("That's too small.")?;
    let disk = format!("/dev/{}", root.disk);
    let number = root.number.to_string();
    run("btrfs", &["filesystem", "resize", &holder.to_string(), mount], "")?;
    if let Some(crypt) = &root.crypt {
        resize_crypt(crypt, Some(holder));
    }
    let script = format!(", {}\n", sectors(size, sector_size(&disk)?));
    run("sfdisk", &["--no-reread", "--no-tell-kernel", "-N", &number, &disk], &script)?;
    run("partx", &["-u", "--nr", &number, &disk], "")?;
    Ok(())
}

pub fn grow(size: u64) -> Result<()> {
    let root = root()?;
    let disk = format!("/dev/{}", root.disk);
    let number = root.number.to_string();
    if root.size()? < size {
        let script = format!(", {}\n", sectors(size, sector_size(&disk)?));
        run("sfdisk", &["--no-reread", "--no-tell-kernel", "-N", &number, &disk], &script)?;
        run("partx", &["-u", "--nr", &number, &disk], "")?;
    }
    if let Some(crypt) = &root.crypt {
        resize_crypt(crypt, None);
    }
    if let Some(mount) = root.mount.as_deref().filter(|_| root.kind == "btrfs") {
        run("btrfs", &["filesystem", "resize", "max", mount], "")?;
    }
    Ok(())
}

/// Best effort: without its key in the keyring, the mapping only catches up on the next start.
fn resize_crypt(name: &str, size: Option<u64>) {
    let sectors = size.map(|size| (size / 512).to_string());
    let mut args = vec!["resize", "--token-only"];
    if let Some(sectors) = &sectors {
        args.extend(["--size", sectors]);
    }
    args.push(name);
    if let Err(error) = run("cryptsetup", &args, "") {
        log::warn!("leaving {name} at its size until the next start: {error:#}");
    }
}

#[derive(Deserialize)]
struct Table {
    partitiontable: Layout,
}

#[derive(Deserialize)]
struct Layout {
    #[serde(default)]
    partitions: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    node: String,
    start: u64,
    size: u64,
    uuid: Option<String>,
}

impl Entry {
    fn number(&self) -> Result<u32> {
        let digits = self.node.len() - self.node.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        Ok(self.node[self.node.len() - digits..].parse()?)
    }
}

fn table(disk: &str) -> Result<Vec<Entry>> {
    let text = run("sfdisk", &["-J", disk], "")?;
    Ok(serde_json::from_str::<Table>(&text).context("Couldn't read the disk's partition table.")?.partitiontable.partitions)
}

fn find(disk: &str, part: Part) -> Result<Option<Entry>> {
    let sector = sector_size(disk)?;
    Ok(table(disk)?.into_iter().find(|e| e.start * sector == part.offset && e.size * sector == part.size))
}

pub fn create(disk: &str, part: Part) -> Result<(String, PathBuf)> {
    let sector = sector_size(disk)?;
    let script = format!(
        "start={}, size={}, type={BASIC_DATA}, name={LABEL}\n",
        sectors(part.offset, sector),
        sectors(part.size, sector)
    );
    run("sfdisk", &["--append", "--no-reread", "--no-tell-kernel", "--wipe-partitions", "never", disk], &script)
        .context("Couldn't make the setup partition.")?;
    let entry = find(disk, part)?.context("The new partition isn't in the disk's table.")?;
    let id = entry.uuid.clone().context("The new partition has no ID.")?.to_ascii_lowercase();
    run("partx", &["-a", "--nr", &entry.number()?.to_string(), disk], "")?;
    let _ = run("udevadm", &["settle"], "");
    run("mkfs.vfat", &["-F", "32", "-n", LABEL, &entry.node], "").context("Couldn't format the setup partition.")?;
    let mount = folder()?.join("files");
    let _ = fs::remove_dir(&mount);
    fs::create_dir_all(&mount)?;
    let options = format!("uid={},gid={},umask=077", unsafe { libc::getuid() }, unsafe { libc::getgid() });
    run("mount", &["-t", "vfat", "-o", &options, &entry.node, path(&mount)?], "").context("Couldn't open the setup partition.")?;
    Ok((id, mount))
}

fn path(path: &Path) -> Result<&str> {
    path.to_str().context("Setup's folder has an odd name.")
}

pub fn close(_: &str, mount: &Path) -> Result<()> {
    run("umount", &[path(mount)?], "").context("Couldn't finish the setup partition.")?;
    let _ = fs::remove_dir(mount);
    Ok(())
}

pub fn remove(disk: &str, partition: Option<&str>, part: Part) -> Result<()> {
    let Some(entry) = find(disk, part)? else { return Ok(()) };
    if let (Some(want), Some(have)) = (partition, &entry.uuid)
        && !want.trim_matches(['{', '}']).eq_ignore_ascii_case(have)
    {
        bail!("The partition where setup was is now something else, so it was left alone.");
    }
    let node = number(&entry.node).ok();
    let mounted = mounts(&fs::read_to_string("/proc/self/mounts")?)
        .into_iter()
        .filter(|m| node.is_some() && number(&m.device).ok() == node)
        .map(|m| m.target)
        .collect::<Vec<_>>();
    for target in mounted {
        run("umount", &[&target], "")?;
    }
    let number = entry.number()?.to_string();
    run("sfdisk", &["--no-reread", "--no-tell-kernel", "--delete", disk, &number], "").context("Couldn't remove the setup partition.")?;
    let _ = run("partx", &["-d", "--nr", &number, disk], "");
    Ok(())
}

pub fn pause_bitlocker() -> Result<()> {
    Ok(())
}

pub fn restart() -> Result<()> {
    if !Command::new("systemctl").arg("reboot").status()?.success() {
        bail!("{} didn't restart. Restart it yourself.", name());
    }
    Ok(())
}

pub fn add_entry(disk: &str, sector: u64, partition: &str, loader: &str) -> Result<u16> {
    let name = &kernel_name(by_id(partition)).context("The setup partition isn't there.")?;
    if !fs::canonicalize(block(name))?.parent().is_some_and(|p| p.ends_with(base(disk))) {
        bail!("The setup partition is on a different disk.");
    }
    let first = bytes(block(name).join("start"))? / sector;
    let slot = boot::Slot {
        number: read(block(name).join("partition"))?.parse()?,
        first,
        last: first + bytes(block(name).join("size"))? / sector - 1,
        guid: boot::guid(partition)?,
    };
    boot::add(&Vars, &slot, loader)
}

pub fn forget_entry(number: Option<u16>) -> Result<()> {
    boot::forget(&Vars, number)
}

pub fn boot_once(number: u16) -> Result<()> {
    boot::once(&Vars, number)
}

struct Vars;

impl Vars {
    fn read_var(&self, name: &str) -> Result<Option<Vec<u8>>> {
        match fs::read(Path::new(EFIVARS).join(format!("{name}-{GLOBAL}"))) {
            Ok(data) => Ok(Some(data.get(4..).unwrap_or_default().to_vec())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).context("Couldn't read what this computer starts from."),
        }
    }
}

impl boot::Firmware for Vars {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>> {
        self.read_var(name)
    }

    fn write(&self, name: &str, value: &[u8]) -> Result<()> {
        ask(&Ask::SetVar { name: name.to_owned(), value: value.to_vec() }).map(drop)
    }
}

fn set_var(name: &str, value: &[u8]) -> Result<()> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("{name} isn't a boot variable");
    }
    let path = Path::new(EFIVARS).join(format!("{name}-{GLOBAL}"));
    if path.exists() {
        let file = fs::File::open(&path)?;
        let mut flags: libc::c_int = 0;
        unsafe {
            if libc::ioctl(file.as_raw_fd(), libc::FS_IOC_GETFLAGS, &mut flags) == 0 && flags & IMMUTABLE != 0 {
                flags &= !IMMUTABLE;
                libc::ioctl(file.as_raw_fd(), libc::FS_IOC_SETFLAGS, &flags);
            }
        }
    }
    if value.is_empty() {
        return match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error).context("Couldn't change what this computer starts from."),
            _ => Ok(()),
        };
    }
    let mut data = LASTING.to_le_bytes().to_vec();
    data.extend(value);
    let mut file = OpenOptions::new().write(true).create(true).truncate(false).open(&path)?;
    // efivarfs takes a whole variable in a single write.
    let written = file.write(&data).context("Couldn't change what this computer starts from.")?;
    if written != data.len() {
        bail!("Couldn't change what this computer starts from.");
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
enum Ask {
    Run { program: String, args: Vec<String>, input: String },
    SetVar { name: String, value: Vec<u8> },
}

#[derive(Serialize, Deserialize)]
struct Answer {
    ok: bool,
    text: String,
}

struct Helper {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

static ROOT: Mutex<Option<Helper>> = Mutex::new(None);

fn run(program: &str, args: &[&str], input: &str) -> Result<String> {
    ask(&Ask::Run { program: program.to_owned(), args: args.iter().map(|a| (*a).to_owned()).collect(), input: input.to_owned() })
}

fn ask(request: &Ask) -> Result<String> {
    if unsafe { libc::geteuid() } == 0 {
        return handle(request);
    }
    let mut helper = ROOT.lock().unwrap_or_else(PoisonError::into_inner);
    if helper.is_none() {
        *helper = Some(start()?);
    }
    let Some(running) = helper.as_mut() else { unreachable!() };
    let mut line = serde_json::to_string(request)?;
    line.push('\n');
    let mut reply = String::new();
    let sent = running.input.write_all(line.as_bytes()).and_then(|()| running.input.flush());
    if sent.is_err() || running.output.read_line(&mut reply)? == 0 {
        *helper = None;
        bail!("The part of setup that makes changes stopped. Try again.");
    }
    let answer: Answer = serde_json::from_str(&reply)?;
    if answer.ok { Ok(answer.text) } else { bail!("{}", answer.text) }
}

fn start() -> Result<Helper> {
    let program = env::var_os("APPIMAGE").map(PathBuf::from).map_or_else(env::current_exe, Ok)?;
    let mut child = Command::new("pkexec")
        .arg(program)
        .arg(HELPER)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("Couldn't ask for your password.")?;
    let input = child.stdin.take().context("no helper input")?;
    let mut output = BufReader::new(child.stdout.take().context("no helper output")?);
    let mut ready = String::new();
    output.read_line(&mut ready)?;
    if ready.trim() != "ready" {
        let _ = child.wait();
        bail!("Making changes needs your password.");
    }
    Ok(Helper { _child: child, input, output })
}

pub fn serve() {
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let mut out = io::stdout().lock();
    if writeln!(out, "ready").and_then(|()| out.flush()).is_err() {
        return;
    }
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let answer = match serde_json::from_str::<Ask>(&line).map_err(anyhow::Error::from).and_then(|ask| handle(&ask)) {
            Ok(text) => Answer { ok: true, text },
            Err(error) => Answer { ok: false, text: format!("{error:#}") },
        };
        let Ok(text) = serde_json::to_string(&answer) else { break };
        if writeln!(out, "{text}").and_then(|()| out.flush()).is_err() {
            break;
        }
    }
}

fn handle(request: &Ask) -> Result<String> {
    match request {
        Ask::SetVar { name, value } => set_var(name, value).map(|()| String::new()),
        Ask::Run { program, args, input } => {
            if !ALLOWED.contains(&program.as_str()) {
                bail!("{program} isn't something setup runs");
            }
            let mut child = Command::new(tool(program))
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .with_context(|| format!("Couldn't run {program}."))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(input.as_bytes())?;
            }
            let out = child.wait_with_output()?;
            if !out.status.success() {
                bail!("{program} {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
            }
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        }
    }
}

pub fn is_helper() -> bool {
    env::args_os().nth(1).is_some_and(|arg| arg.as_bytes() == HELPER.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_systems_name() {
        assert_eq!(release_name("ID=bazzite\nNAME=\"Bazzite\"\nVERSION=42\n").as_deref(), Some("Bazzite"));
        assert_eq!(release_name("NAME=Fedora Linux\n").as_deref(), Some("Fedora Linux"));
        assert_eq!(release_name("ID=x\n"), None);
    }

    #[test]
    fn reads_mounts() {
        let found = mounts("/dev/nvme0n1p3 /sysroot btrfs ro,relatime 0 0\n/dev/mapper/luks-1 /var/my\\040files btrfs rw,ssd 0 0\ncomposefs / overlay ro 0 0\n");
        assert_eq!(found.len(), 3);
        assert_eq!(found[0], Mount { device: "/dev/nvme0n1p3".into(), target: "/sysroot".into(), kind: "btrfs".into(), writable: false });
        assert_eq!(found[1].target, "/var/my files");
        assert!(found[1].writable);
    }

    #[test]
    fn reads_sfdisk_tables() {
        let text = r#"{"partitiontable": {"label": "gpt", "device": "/dev/nvme0n1", "unit": "sectors", "sectorsize": 512,
            "partitions": [{"node": "/dev/nvme0n1p12", "start": 2048, "size": 4096, "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B", "uuid": "AB-CD"}]}}"#;
        let entries = serde_json::from_str::<Table>(text).unwrap().partitiontable.partitions;
        assert_eq!((entries[0].number().unwrap(), entries[0].start, entries[0].size), (12, 2048, 4096));
    }

    #[test]
    #[ignore = "repartitions the disk the running system is on; only for throwaway machines"]
    fn makes_room_and_puts_it_back() {
        let before = inspect().unwrap();
        println!("{before:#?}");
        assert!(before.blocked().is_none() || !before.uefi, "{:?}", before.blocked());
        assert!(before.can_shrink);
        super::super::KEEP.with(|keep| keep.set(0));
        let image = 512 << 20;
        let most = (1..).map(|n| n * GIB).take_while(|space| before.layout(*space, image).is_some()).last().unwrap();
        println!("making {}GiB of room", most / GIB);
        let layout = before.layout(most, image).unwrap();
        let smaller = layout.system.unwrap();
        shrink(smaller).unwrap();
        let (id, folder) = create(&before.disk, layout.setup).unwrap();
        fs::write(folder.join("hello.txt"), "hi").unwrap();
        close(&id, &folder).unwrap();
        let during = inspect().unwrap();
        assert_eq!(during.system.size, smaller);
        assert!(during.parts.contains(&layout.setup));
        remove(&before.disk, Some(&id), layout.setup).unwrap();
        grow(before.system.size).unwrap();
        let after = inspect().unwrap();
        assert_eq!((after.system, &after.parts), (before.system, &before.parts));
        assert!(after.system_min.abs_diff(before.system_min) < GIB);
    }
}
