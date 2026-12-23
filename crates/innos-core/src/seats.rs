use std::{
    collections::HashMap,
    fs, io,
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::Mutex,
};

use tokio::{
    io::Interest,
    net::{UnixListener, UnixStream},
    sync::{mpsc, watch},
};

pub const DIR: &str = "/run/innos/seat";
pub const NEW_CHANNEL: u8 = b'c';
pub const NEW_HTTP: u8 = b'h';
pub const NEW_PROGRAM: u8 = b'p';

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seat {
    Greeter,
    User(String),
}

impl Seat {
    fn key(&self) -> String {
        match self {
            Self::Greeter => "greeter".to_owned(),
            Self::User(name) => format!("user-{name}"),
        }
    }

    // systemd doesn't expand specifiers in OpenFile=, so every desktop unit names the same socket.
    fn socket_name(&self) -> &'static str {
        match self {
            Self::Greeter => "greeter.sock",
            Self::User(_) => "session.sock",
        }
    }
}

#[derive(Clone)]
pub struct Socket {
    path: PathBuf,
    id: (u64, u64),
}

impl Socket {
    fn bound(path: PathBuf) -> io::Result<Self> {
        let meta = fs::symlink_metadata(&path)?;
        Ok(Self {
            path,
            id: (meta.dev(), meta.ino()),
        })
    }

    pub fn remove(&self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.id) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub struct Opened {
    pub seat: Seat,
    pub listener: UnixListener,
    pub revoked: watch::Receiver<bool>,
    pub socket: Socket,
}

impl Opened {
    pub fn once(&self) -> bool {
        matches!(self.seat, Seat::User(_))
    }
}

struct Live {
    revoke: watch::Sender<bool>,
    tokens: Vec<String>,
    socket: Socket,
}

pub struct Seats {
    dir: PathBuf,
    opened: mpsc::UnboundedSender<Opened>,
    live: Mutex<HashMap<String, Live>>,
}

impl Seats {
    pub fn new(dir: &Path) -> (Self, mpsc::UnboundedReceiver<Opened>) {
        let (opened, receiver) = mpsc::unbounded_channel();
        let seats = Self {
            dir: dir.to_owned(),
            opened,
            live: Mutex::default(),
        };
        (seats, receiver)
    }

    pub fn open(&self, seat: Seat) -> io::Result<Vec<String>> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
        let stale = self.revoke(&seat);
        let path = self.dir.join(seat.socket_name());
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let socket = Socket::bound(path)?;
        let (revoke, revoked) = watch::channel(false);
        self.live.lock().unwrap().insert(
            seat.key(),
            Live {
                revoke,
                tokens: Vec::new(),
                socket: socket.clone(),
            },
        );
        self.opened
            .send(Opened {
                seat,
                listener,
                revoked,
                socket,
            })
            .map_err(|_| io::Error::other("innos isn't serving seats"))?;
        Ok(stale)
    }

    pub fn revoke(&self, seat: &Seat) -> Vec<String> {
        match self.live.lock().unwrap().remove(&seat.key()) {
            Some(live) => {
                live.socket.remove();
                live.revoke.send_replace(true);
                live.tokens
            }
            None => Vec::new(),
        }
    }

    pub fn remember(&self, seat: &Seat, token: &str) -> bool {
        match self.live.lock().unwrap().get_mut(&seat.key()) {
            Some(live) => {
                live.tokens.push(token.to_owned());
                true
            }
            None => false,
        }
    }
}

pub fn pair() -> io::Result<(UnixStream, std::os::unix::net::UnixStream)> {
    let (kept, given) = std::os::unix::net::UnixStream::pair()?;
    kept.set_nonblocking(true)?;
    Ok((UnixStream::from_std(kept)?, given))
}

pub async fn send_fd(stream: &UnixStream, fd: RawFd) -> io::Result<()> {
    loop {
        stream.writable().await?;
        match stream.try_io(Interest::WRITABLE, || send_fd_now(stream.as_raw_fd(), fd)) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            result => return result,
        }
    }
}

fn send_fd_now(socket: RawFd, fd: RawFd) -> io::Result<()> {
    let mut byte = *b"+";
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let space = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) } as usize;
    let mut control = vec![0u8; space];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = space as _;
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<RawFd>(), fd);
    }
    let sent = unsafe { libc::sendmsg(socket, &message, libc::MSG_NOSIGNAL) };
    if sent == 1 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seats_have_their_own_sockets() {
        assert_eq!(Seat::Greeter.socket_name(), "greeter.sock");
        assert_eq!(Seat::User("ada".into()).socket_name(), "session.sock");
    }

    #[tokio::test]
    async fn revoking_a_seat_closes_it_and_returns_its_tokens() {
        let dir = std::env::temp_dir().join(format!("innos-seats-{}", std::process::id()));
        let (seats, mut opened) = Seats::new(&dir);
        let ada = Seat::User("ada".into());
        seats.open(ada.clone()).unwrap();
        let first = opened.recv().await.unwrap();
        assert!(dir.join("session.sock").exists());
        let mode = fs::metadata(dir.join("session.sock"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(seats.remember(&ada, "t1"));
        assert_eq!(seats.revoke(&ada), vec!["t1".to_owned()]);
        assert!(*first.revoked.borrow());
        assert!(!dir.join("session.sock").exists());
        assert!(!seats.remember(&ada, "t2"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn revoking_one_desktop_leaves_the_next_ones_socket() {
        let dir = std::env::temp_dir().join(format!("innos-seats-next-{}", std::process::id()));
        let (seats, mut opened) = Seats::new(&dir);
        let ada = Seat::User("ada".into());
        seats.open(ada.clone()).unwrap();
        let first = opened.recv().await.unwrap();
        seats.open(Seat::User("bob".into())).unwrap();
        let _second = opened.recv().await.unwrap();
        seats.revoke(&ada);
        assert!(*first.revoked.borrow());
        assert!(dir.join("session.sock").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reopening_a_seat_revokes_the_old_one() {
        let dir = std::env::temp_dir().join(format!("innos-seats-re-{}", std::process::id()));
        let (seats, mut opened) = Seats::new(&dir);
        seats.open(Seat::Greeter).unwrap();
        let old = opened.recv().await.unwrap();
        seats.open(Seat::Greeter).unwrap();
        let new = opened.recv().await.unwrap();
        assert!(*old.revoked.borrow());
        assert!(!*new.revoked.borrow());
        let _ = fs::remove_dir_all(&dir);
    }
}
