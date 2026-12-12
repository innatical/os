use std::{
    fs::{self, OpenOptions},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::{null, null_mut},
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ENVVAR_NOT_FOUND, ERROR_NOT_ALL_ASSIGNED, ERROR_SUCCESS, GetLastError, HANDLE},
    Security::{AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY},
    System::{
        SystemInformation::{FirmwareTypeUefi, GetFirmwareType},
        Threading::{GetCurrentProcess, OpenProcessToken},
        WindowsProgramming::{GetFirmwareEnvironmentVariableW, SetFirmwareEnvironmentVariableExW},
    },
};

use super::{Computer, Part, boot};
use crate::image::Arch;

pub const SUPPORTED: bool = true;

const LABEL: &str = "INNOS_SETUP";
const NO_WINDOW: u32 = 0x0800_0000;
const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
const GLOBAL: &str = "{8BE4DF61-93CA-11D2-AA0D-00E098032B8C}";
const LASTING: u32 = 0x7;

fn system(program: &str) -> Command {
    let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let mut command = Command::new(root.join("System32").join(program));
    command.creation_flags(NO_WINDOW).stdin(Stdio::null());
    command
}

fn shell(script: &str) -> Result<String> {
    let script = format!(
        "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; $ConfirmPreference = 'None'\n\
         [Console]::OutputEncoding = [Text.Encoding]::UTF8\n\
         $c = $env:SystemDrive[0]\n\
         try {{\n{script}\n}} catch {{ [Console]::Error.Write($_.Exception.Message); exit 1 }}"
    );
    let out = system(r"WindowsPowerShell\v1.0\powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .output()
        .context("Couldn't ask Windows about its disks.")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[derive(Deserialize)]
struct Found {
    processor: u32,
    memory: u64,
    battery: bool,
    bitlocker: bool,
    disk: u32,
    name: Option<String>,
    bus: String,
    style: String,
    size: u64,
    sector: u64,
    windows: Part,
    min: u64,
    dynamic: bool,
    parts: Vec<Part>,
}

pub fn inspect() -> Result<Computer> {
    let text = shell(
        r"$p = Get-Partition -DriveLetter $c
$d = Get-Disk -Number $p.DiskNumber
$all = @(Get-Partition -DiskNumber $d.Number)
$lock = Get-CimInstance -Namespace root/cimv2/Security/MicrosoftVolumeEncryption -ClassName Win32_EncryptableVolume -Filter ('DriveLetter=''{0}:''' -f $c) -ErrorAction SilentlyContinue
$battery = @(Get-CimInstance Win32_Battery -ErrorAction SilentlyContinue)
$dynamic = @($all | Where-Object { $_.GptType -in '{5808c8aa-7e8f-42e0-85d2-e1e90434cfb3}', '{af9b60a0-1431-4f62-bc68-3311714a69ad}' })
ConvertTo-Json -Compress -Depth 3 @{
  processor = [int]@(Get-CimInstance Win32_Processor)[0].Architecture
  memory = [uint64](Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory
  battery = [bool]@($battery | Where-Object { $_.BatteryStatus -in 1, 4, 5 })
  bitlocker = [bool]($lock -and $lock.ProtectionStatus -eq 1)
  disk = [int]$d.Number; name = $d.FriendlyName; bus = [string]$d.BusType; style = [string]$d.PartitionStyle
  size = [uint64]$d.Size; sector = [uint64]$d.LogicalSectorSize
  windows = @{ offset = [uint64]$p.Offset; size = [uint64]$p.Size }
  min = [uint64](Get-PartitionSupportedSize -DriveLetter $c).SizeMin
  dynamic = [bool]$dynamic
  parts = @($all | ForEach-Object { @{ offset = [uint64]$_.Offset; size = [uint64]$_.Size } })
}",
    )
    .context("Couldn't look at this PC's disk.")?;
    let found: Found = serde_json::from_str(&text).context("Windows' answer about this PC's disk didn't make sense.")?;
    let mut firmware = 0;
    let uefi = unsafe { GetFirmwareType(&mut firmware) } != 0 && firmware == FirmwareTypeUefi;
    let secure_boot = uefi && read("SecureBoot").ok().flatten().is_some_and(|v| v == [1]);
    Ok(Computer {
        arch: if found.processor == 12 { Arch::Arm } else { Arch::Pc },
        uefi,
        secure_boot,
        gpt: found.style == "GPT",
        basic: !found.dynamic && found.bus != "Spaces",
        memory: found.memory,
        on_battery: found.battery,
        bitlocker: found.bitlocker,
        disk: found.disk,
        disk_name: found.name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| "this disk".into()),
        disk_size: found.size,
        sector: found.sector,
        windows: found.windows,
        windows_min: found.min,
        parts: found.parts,
    })
}

pub fn folder() -> Result<PathBuf> {
    let base = std::env::var_os("ProgramData").map(PathBuf::from).context("Windows has no ProgramData folder.")?;
    let dir = base.join("innos-setup");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn id(text: &str) -> Result<String> {
    boot::guid(text)?;
    Ok(format!("{{{}}}", text.trim_matches(['{', '}']).to_ascii_lowercase()))
}

pub fn exists(partition: &str) -> Result<bool> {
    Ok(shell(&format!("[bool]@(Get-Partition | Where-Object Guid -eq '{}')", id(partition)?))? == "True")
}

pub fn installed(disk: u32, setup: Part) -> Result<bool> {
    let script = format!(
        "[bool]@(Get-Partition -DiskNumber {disk} | Where-Object {{ $_.GptType -eq '{{ca7d7ccb-63ed-4c53-861c-1742536059cc}}' -and [Math]::Abs([int64]($_.Offset + $_.Size) - {}) -le 2MB }})",
        setup.offset
    );
    Ok(shell(&script)? == "True")
}

pub fn shrink(size: u64) -> Result<()> {
    shell(&format!("Resize-Partition -DriveLetter $c -Size {size}")).map(drop)
}

pub fn grow(size: u64) -> Result<()> {
    shell(&format!(
        "$now = (Get-Partition -DriveLetter $c).Size
$to = [Math]::Min([uint64](Get-PartitionSupportedSize -DriveLetter $c).SizeMax, [uint64]{size})
if ($to -gt $now) {{ Resize-Partition -DriveLetter $c -Size $to }}"
    ))
    .context("Couldn't give the space back to Windows.")
    .map(drop)
}

pub fn create(disk: u32, part: Part) -> Result<(String, PathBuf)> {
    let mount = folder()?.join("files");
    let _ = fs::remove_dir(&mount);
    fs::create_dir_all(&mount)?;
    let made = shell(&format!(
        "$p = New-Partition -DiskNumber {disk} -Offset {} -Size {} -GptType '{{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}}'
$p | Set-Partition -NoDefaultDriveLetter $true
Format-Volume -Partition $p -FileSystem FAT32 -NewFileSystemLabel '{LABEL}' -Force | Out-Null
$p | Add-PartitionAccessPath -AccessPath '{}'
(Get-Partition -DiskNumber {disk} | Where-Object Offset -eq {}).Guid",
        part.offset,
        part.size,
        mount.display().to_string().replace('\'', "''"),
        part.offset
    ))
    .context("Windows couldn't make the setup partition.")?;
    Ok((id(&made)?, mount))
}

pub fn close(partition: &str, mount: &Path) -> Result<()> {
    shell(&format!(
        "Get-Partition | Where-Object Guid -eq '{}' | Remove-PartitionAccessPath -AccessPath '{}'",
        id(partition)?,
        mount.display().to_string().replace('\'', "''")
    ))
    .context("Windows couldn't finish the setup partition.")?;
    let _ = fs::remove_dir(mount);
    Ok(())
}

pub fn remove(disk: u32, partition: Option<&str>, part: Part) -> Result<()> {
    let pick = match partition {
        Some(partition) => format!("$_.Guid -eq '{}'", id(partition)?),
        None => format!("$_.DiskNumber -eq {disk} -and $_.Offset -eq {} -and $_.Size -eq {}", part.offset, part.size),
    };
    shell(&format!("Get-Partition | Where-Object {{ {pick} }} | Remove-Partition -Confirm:$false"))
        .context("Couldn't remove the setup partition.")
        .map(drop)
}

pub fn pause_bitlocker() -> Result<()> {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let out = system("manage-bde.exe").args(["-protectors", "-disable", &drive, "-RebootCount", "1"]).output()?;
    if !out.status.success() {
        bail!("Windows didn't pause BitLocker: {}", String::from_utf8_lossy(&out.stdout).trim());
    }
    Ok(())
}

pub fn restart() -> Result<()> {
    if !system("shutdown.exe").args(["/r", "/t", "0"]).status()?.success() {
        bail!("Windows didn't restart. Restart it yourself from the Start menu.");
    }
    Ok(())
}

pub fn add_entry(disk: u32, sector: u64, partition: &str, loader: &str) -> Result<u16> {
    let mut raw = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .open(format!(r"\\.\PhysicalDrive{disk}"))
        .context("Couldn't read the disk's partition table.")?;
    let slot = boot::find(&mut raw, sector, boot::guid(partition)?)?;
    forget_entry(None)?;
    let mut number = 0;
    while read(&variable(number))?.is_some() {
        number = number.checked_add(1).filter(|n| *n < 0x1000).context("This PC has no room for another boot entry.")?;
    }
    write(&variable(number), &boot::entry(&slot, loader))?;
    let mut order = boot::order(&read("BootOrder")?.unwrap_or_default());
    order.push(number);
    write("BootOrder", &boot::order_bytes(&order))?;
    Ok(number)
}

pub fn forget_entry(number: Option<u16>) -> Result<()> {
    let order = boot::order(&read("BootOrder")?.unwrap_or_default());
    let mut gone = Vec::new();
    for number in order.iter().copied().chain(number) {
        if !gone.contains(&number) && read(&variable(number))?.is_some_and(|e| boot::is_ours(&e)) {
            gone.push(number);
        }
    }
    if gone.is_empty() {
        return Ok(());
    }
    let left: Vec<u16> = order.into_iter().filter(|n| !gone.contains(n)).collect();
    write("BootOrder", &boot::order_bytes(&left))?;
    if read("BootNext")?.is_some_and(|next| boot::order(&next).first().is_some_and(|n| gone.contains(n))) {
        write("BootNext", &[])?;
    }
    gone.into_iter().try_for_each(|number| write(&variable(number), &[]))
}

pub fn boot_once(number: u16) -> Result<()> {
    if !read(&variable(number))?.is_some_and(|e| boot::is_ours(&e)) {
        bail!("This PC forgot the setup's boot entry. Undo this and start again.");
    }
    write("BootNext", &number.to_le_bytes())
}

fn variable(number: u16) -> String {
    format!("Boot{number:04X}")
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn allow_firmware() -> Result<()> {
    let mut token: HANDLE = null_mut();
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut wanted: TOKEN_PRIVILEGES = std::mem::zeroed();
        wanted.PrivilegeCount = 1;
        wanted.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        let found = LookupPrivilegeValueW(null(), wide("SeSystemEnvironmentPrivilege").as_ptr(), &mut wanted.Privileges[0].Luid);
        let set = found != 0 && AdjustTokenPrivileges(token, 0, &wanted, 0, null_mut(), null_mut()) != 0;
        let refused = GetLastError() == ERROR_NOT_ALL_ASSIGNED;
        CloseHandle(token);
        if !set || refused {
            bail!("Windows didn't allow changing what this PC starts from.");
        }
    }
    Ok(())
}

fn read(name: &str) -> Result<Option<Vec<u8>>> {
    allow_firmware()?;
    let mut buf = vec![0; 16 << 10];
    let (name, global) = (wide(name), wide(GLOBAL));
    let len = unsafe { GetFirmwareEnvironmentVariableW(name.as_ptr(), global.as_ptr(), buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len == 0 {
        return match unsafe { GetLastError() } {
            ERROR_ENVVAR_NOT_FOUND | ERROR_SUCCESS => Ok(None),
            code => Err(std::io::Error::from_raw_os_error(code as i32)).context("Couldn't read what this PC starts from."),
        };
    }
    buf.truncate(len as usize);
    Ok(Some(buf))
}

fn write(name: &str, value: &[u8]) -> Result<()> {
    allow_firmware()?;
    let (name, global) = (wide(name), wide(GLOBAL));
    let done = unsafe {
        SetFirmwareEnvironmentVariableExW(name.as_ptr(), global.as_ptr(), value.as_ptr().cast(), value.len() as u32, LASTING)
    };
    if done == 0 {
        let error = std::io::Error::last_os_error();
        if value.is_empty() && error.raw_os_error() == Some(ERROR_ENVVAR_NOT_FOUND as i32) {
            return Ok(());
        }
        return Err(error).context("Couldn't change what this PC starts from.");
    }
    Ok(())
}
