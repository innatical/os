use std::{
    io::{self, IoSlice},
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        linux::net::SocketAddrExt,
        unix::{
            ffi::OsStrExt,
            net::{SocketAddr, UnixDatagram},
        },
    },
    time::Duration,
};

const FIRST: RawFd = 3;
const NAME: &str = "k";
/// Linux takes at most 253 in one message.
const AT_ONCE: usize = 200;
const ANSWERS_WITHIN: Duration = Duration::from_secs(2);

/// What systemd kept from the process before this one. Call it before starting any other program.
pub fn take() -> Vec<OwnedFd> {
    let number = |name: &str| std::env::var(name).ok()?.parse::<i32>().ok();
    if number("LISTEN_PID") != i32::try_from(std::process::id()).ok() {
        return Vec::new();
    }
    let count = number("LISTEN_FDS").unwrap_or(0).max(0);
    let kept = (FIRST..FIRST + count).map(|fd| {
        // SAFETY: systemd opened these for this process, and nothing else has taken them.
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            OwnedFd::from_raw_fd(fd)
        }
    });
    let kept: Vec<OwnedFd> = kept.collect();
    // Connections would never close while systemd has them too.
    if !kept.is_empty()
        && let Err(error) = forget()
    {
        tracing::warn!(%error, "taking back connections from systemd");
    }
    kept
}

pub fn keeps() -> bool {
    std::env::var_os("NOTIFY_SOCKET").is_some()
}

pub fn give(fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    for fds in fds.chunks(AT_ONCE) {
        say(&format!("FDSTORE=1\nFDPOLL=0\nFDNAME={NAME}"), fds)?;
    }
    wait()
}

fn forget() -> io::Result<()> {
    say(&format!("FDSTOREREMOVE=1\nFDNAME={NAME}"), &[])?;
    wait()
}

/// Returns once systemd has read everything said before.
fn wait() -> io::Result<()> {
    let (ours, theirs) = io::pipe()?;
    say("BARRIER=1", &[std::os::fd::AsFd::as_fd(&theirs)])?;
    drop(theirs);
    let mut watched = libc::pollfd { fd: ours.as_raw_fd(), events: 0, revents: 0 };
    // SAFETY: `watched` is one valid entry for the whole call.
    match unsafe { libc::poll(&mut watched, 1, ANSWERS_WITHIN.as_millis() as i32) } {
        1.. => Ok(()),
        0 => Err(io::ErrorKind::TimedOut.into()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn say(text: &str, fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    let path = std::env::var_os("NOTIFY_SOCKET").ok_or(io::ErrorKind::NotFound)?;
    let to = match path.as_bytes().strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name)?,
        None => SocketAddr::from_pathname(&path)?,
    };
    let socket = UnixDatagram::unbound()?;
    socket.connect_addr(&to)?;
    let text = [IoSlice::new(text.as_bytes())];
    let raw: Vec<RawFd> = fds.iter().map(|fd| fd.as_raw_fd()).collect();
    let bytes = std::mem::size_of_val(raw.as_slice());
    // SAFETY: the header points at buffers that outlive the call, and `control` is aligned and has room for `raw`.
    unsafe {
        let mut control = vec![0u64; (libc::CMSG_SPACE(bytes as u32) as usize).div_ceil(8)];
        let mut header: libc::msghdr = std::mem::zeroed();
        header.msg_iov = text.as_ptr().cast_mut().cast();
        header.msg_iovlen = text.len() as _;
        if !raw.is_empty() {
            header.msg_control = control.as_mut_ptr().cast();
            header.msg_controllen = libc::CMSG_SPACE(bytes as u32) as _;
            let first = libc::CMSG_FIRSTHDR(&header);
            (*first).cmsg_level = libc::SOL_SOCKET;
            (*first).cmsg_type = libc::SCM_RIGHTS;
            (*first).cmsg_len = libc::CMSG_LEN(bytes as u32) as _;
            std::ptr::copy_nonoverlapping(raw.as_ptr(), libc::CMSG_DATA(first).cast(), raw.len());
        }
        match libc::sendmsg(socket.as_raw_fd(), &header, libc::MSG_NOSIGNAL) {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }
}

/// A file that only exists in memory.
pub fn memory() -> io::Result<OwnedFd> {
    // SAFETY: the name is a valid C string, and a new descriptor belongs to us.
    match unsafe { libc::memfd_create(c"innos".as_ptr(), libc::MFD_CLOEXEC) } {
        -1 => Err(io::Error::last_os_error()),
        fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
    }
}
