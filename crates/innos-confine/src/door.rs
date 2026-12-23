//! A folder that stops an app the moment it reaches inside, until someone says whether it may. The
//! kernel's automounter does the stopping: yes attaches the real folder, and no says it isn't there.

use std::{
    fs::File,
    io::{self, Read},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
};

use crate::sys::{self, check};

const READY: libc::Ioctl = 0x9360;
const FAIL: libc::Ioctl = 0x9361;
const MISSING_DIRECT: i32 = 5;

#[repr(C)]
struct Packet {
    version: i32,
    kind: i32,
    token: u32,
    device: u32,
    inode: u64,
    uid: u32,
    gid: u32,
    pid: u32,
    tgid: u32,
    len: u32,
    name: [u8; 256],
}

pub struct Door {
    pub name: String,
    pipe: File,
    frame: OwnedFd,
    at: PathBuf,
    behind: OwnedFd,
    open: bool,
}

impl Door {
    /// Only this process's group passes through while it's shut, so the app must be in another one.
    pub fn hang(name: &str, at: &Path, behind: OwnedFd) -> io::Result<Self> {
        let mut ends = [0; 2];
        check(unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) })?;
        let (ours, kernels) =
            unsafe { (File::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
        let spot = sys::folder(at)?;
        let options = format!(
            "fd={},pgrp={},minproto=5,maxproto=5,direct",
            kernels.as_raw_fd(),
            unsafe { libc::getpgrp() }
        );
        let flags = libc::MS_NOSUID | libc::MS_NODEV;
        sys::mount(
            "innos",
            format!("/proc/self/fd/{}", spot.as_raw_fd()),
            "autofs",
            flags,
            &options,
        )?;
        let frame = open_root(at)?;
        Ok(Self {
            name: name.to_owned(),
            pipe: ours,
            frame,
            at: at.to_owned(),
            behind,
            open: false,
        })
    }

    pub fn fd(&self) -> RawFd {
        self.pipe.as_raw_fd()
    }

    /// Someone is waiting at the door.
    pub fn answer(&mut self, allowed: impl FnOnce(&str) -> bool) -> io::Result<()> {
        let mut packet: Packet = unsafe { std::mem::zeroed() };
        let bytes = unsafe {
            std::slice::from_raw_parts_mut((&raw mut packet).cast::<u8>(), size_of::<Packet>())
        };
        self.pipe.read_exact(bytes)?;
        if packet.kind != MISSING_DIRECT {
            return self.tell(FAIL, packet.token);
        }
        if !self.open && !allowed(&self.name) {
            return self.tell(FAIL, packet.token);
        }
        if !self.open
            && let Err(error) = self.open()
        {
            self.tell(FAIL, packet.token)?;
            return Err(error);
        }
        self.tell(READY, packet.token)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    fn open(&mut self) -> io::Result<()> {
        sys::attach(&self.behind, &self.frame)?;
        match sys::detached(&self.at, false) {
            Ok(another) => self.behind = another,
            Err(error) => {
                sys::detach(&self.at, libc::MNT_DETACH)?;
                return Err(error);
            }
        }
        self.open = true;
        Ok(())
    }

    /// Takes the folder away. False if the app has something open in there, which it keeps.
    pub fn shut(&mut self) -> io::Result<bool> {
        let unused = match sys::detach(&self.at, 0) {
            Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                sys::detach(&self.at, libc::MNT_DETACH)?;
                false
            }
            done => done.map(|()| true)?,
        };
        self.open = false;
        Ok(unused)
    }

    fn tell(&self, what: libc::Ioctl, token: u32) -> io::Result<()> {
        check(unsafe { libc::ioctl(self.frame.as_raw_fd(), what, libc::c_ulong::from(token)) })
            .map(drop)
    }
}

fn open_root(at: &Path) -> io::Result<OwnedFd> {
    let name = sys::c(at);
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = check(unsafe { libc::open(name.as_ptr(), flags) })?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
