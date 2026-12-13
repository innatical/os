use std::{
    fs::File,
    io,
    mem,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Command, Stdio},
    ptr,
};

use anyhow::{Result, bail};
use plist::Value;

use super::{Drive, run};

fn info(disk: &str) -> Result<plist::Dictionary> {
    let value = Value::from_reader(io::Cursor::new(run("diskutil", &["info", "-plist", disk])?))?;
    value.into_dictionary().ok_or_else(|| anyhow::anyhow!("diskutil gave no info for {disk}"))
}

pub fn list() -> Result<Vec<Drive>> {
    let listed = Value::from_reader(io::Cursor::new(run("diskutil", &["list", "-plist", "external", "physical"])?))?;
    let disks = listed
        .as_dictionary()
        .and_then(|d| d.get("WholeDisks"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut drives = Vec::new();
    for disk in disks.iter().filter_map(Value::as_string) {
        let Ok(info) = info(disk) else { continue };
        let flag = |key: &str| info.get(key).and_then(Value::as_boolean);
        if flag("Internal") != Some(false) || flag("WritableMedia") == Some(false) {
            continue;
        }
        let size = info
            .get("TotalSize")
            .or_else(|| info.get("Size"))
            .and_then(Value::as_unsigned_integer)
            .unwrap_or(0);
        if size == 0 {
            continue;
        }
        let name = info
            .get("MediaName")
            .and_then(Value::as_string)
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("USB drive")
            .to_owned();
        drives.push(Drive { id: format!("/dev/{disk}"), name, size });
    }
    Ok(drives)
}

pub fn open(drive: &Drive) -> Result<File> {
    run("diskutil", &["unmountDisk", "force", &drive.id])?;
    authopen(&drive.id.replacen("/dev/disk", "/dev/rdisk", 1))
}

/// Rust's sync_all uses F_FULLFSYNC, which raw disks reject.
pub fn flush(device: &File) -> io::Result<()> {
    const DKIOCSYNCHRONIZECACHE: libc::c_ulong = 0x2000_6416;
    let fd = device.as_raw_fd();
    if unsafe { libc::fsync(fd) } < 0 || unsafe { libc::ioctl(fd, DKIOCSYNCHRONIZECACHE) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn settle(_: &File) {}

pub fn finish(drive: &Drive) {
    let _ = run("diskutil", &["eject", &drive.id]);
}

/// Opens the raw disk through macOS's authopen, which asks for an administrator's password and
/// hands back the open file over a socket.
fn authopen(path: &str) -> Result<File> {
    let (ours, theirs) = UnixStream::pair()?;
    let mut child = Command::new("/usr/libexec/authopen")
        .args(["-stdoutpipe", "-o", &libc::O_RDWR.to_string(), path])
        .stdin(Stdio::null())
        .stdout(Stdio::from(OwnedFd::from(theirs)))
        .stderr(Stdio::null())
        .spawn()?;
    let fd = receive(&ours);
    let status = child.wait()?;
    match fd? {
        Some(fd) => Ok(File::from(fd)),
        None if !status.success() => bail!("Writing to the drive needs your password."),
        None => bail!("macOS didn't open the drive."),
    }
}

fn receive(socket: &UnixStream) -> io::Result<Option<OwnedFd>> {
    let mut data = [0u8; 64];
    let mut iov = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
    let mut control = [0u64; 8];
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = mem::size_of_val(&control) as _;
    if unsafe { libc::recvmsg(socket.as_raw_fd(), &mut msg, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut header = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    while !header.is_null() {
        unsafe {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let fd = ptr::read_unaligned(libc::CMSG_DATA(header).cast::<libc::c_int>());
                return Ok(Some(OwnedFd::from_raw_fd(fd)));
            }
            header = libc::CMSG_NXTHDR(&msg, header);
        }
    }
    Ok(None)
}
