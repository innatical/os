use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    sync::Mutex,
    time::Duration,
};

pub const ENV: &str = "INNOS_DESKTOP_CHANNEL";
const NEW_CHANNEL: u8 = b'c';
const NEW_HTTP: u8 = b'h';
const NEW_PROGRAM: u8 = b'p';
const PATIENCE: Duration = Duration::from_secs(10);

pub struct Channel {
    stream: Mutex<UnixStream>,
    fd: RawFd,
}

impl Channel {
    /// # Safety
    /// `fd` must be an open channel socket that nothing else owns.
    pub unsafe fn from_fd(fd: RawFd) -> io::Result<Self> {
        set_cloexec(fd)?;
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        Ok(Self { stream: Mutex::new(stream), fd })
    }

    pub fn from_env() -> Option<io::Result<Self>> {
        let fd: RawFd = std::env::var(ENV).ok()?.parse().ok()?;
        unsafe { std::env::remove_var(ENV) };
        Some(unsafe { Self::from_fd(fd) })
    }

    pub fn as_raw_fd(&self) -> RawFd {
        self.fd
    }

    pub fn new_channel(&self) -> io::Result<OwnedFd> {
        self.ask(NEW_CHANNEL)
    }

    /// A new `innos-confine`, which waits to hear what to start. Closing it ends the app.
    pub fn new_program(&self) -> io::Result<UnixStream> {
        self.ask(NEW_PROGRAM).map(UnixStream::from)
    }

    pub fn connect(&self) -> io::Result<UnixStream> {
        let stream = UnixStream::from(self.ask(NEW_HTTP)?);
        stream.set_read_timeout(None)?;
        Ok(stream)
    }

    pub fn request(&self, method: &str, path: &str, body: &[u8]) -> io::Result<(u16, Vec<u8>)> {
        let mut stream = self.connect()?;
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        let head = format!(
            "{method} {path} HTTP/1.0\r\nHost: desktop\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes())?;
        stream.write_all(body)?;
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply)?;
        let end = reply
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| io::Error::other("innos sent no header"))?;
        let status = std::str::from_utf8(&reply[..end])
            .ok()
            .and_then(|head| head.split(' ').nth(1))
            .and_then(|code| code.parse().ok())
            .ok_or_else(|| io::Error::other("innos sent a bad status line"))?;
        Ok((status, reply.split_off(end + 4)))
    }

    fn ask(&self, op: u8) -> io::Result<OwnedFd> {
        let mut stream = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        stream.write_all(&[op])?;
        receive_fd(stream.as_raw_fd())
    }
}

fn set_cloexec(fd: RawFd) -> io::Result<()> {
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn receive_fd(socket: RawFd) -> io::Result<OwnedFd> {
    let mut byte = [0u8];
    let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
    let space = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) } as usize;
    let mut control = vec![0u8; space];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = space as _;
    let read = loop {
        let read = unsafe { libc::recvmsg(socket, &mut message, libc::MSG_CMSG_CLOEXEC) };
        if read == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        break read;
    };
    if read == -1 {
        return Err(io::Error::last_os_error());
    }
    if read == 0 {
        return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "innos closed the channel"));
    }
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        if header.is_null() || (*header).cmsg_level != libc::SOL_SOCKET || (*header).cmsg_type != libc::SCM_RIGHTS {
            return Err(io::Error::other("innos sent no connection"));
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<RawFd>());
        Ok(OwnedFd::from_raw_fd(fd))
    }
}
