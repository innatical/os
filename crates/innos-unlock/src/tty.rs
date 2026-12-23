use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::OpenOptionsExt,
    },
    process::Command,
};

const CONSOLE: &str = "/dev/tty0";
const ACTIVE: &str = "/sys/class/tty/console/active";
const KEYMAPS: &str = "/usr/share/innos/keymaps";

const SET_MODE: u32 = 0x4b3a;
const GET_LOCKS: u32 = 0x4b64;
const CAPS: libc::c_char = 4;
const TEXT: libc::c_int = 0;
const GRAPHICS: libc::c_int = 1;
const LOCK_SWITCH: u32 = 0x560b;
const UNLOCK_SWITCH: u32 = 0x560c;

pub struct Tty {
    file: File,
    saved: libc::termios,
}

impl Tty {
    pub fn open(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        // SAFETY: termios is plain data, filled by tcgetattr before it's used, and the descriptor is open.
        let saved = unsafe {
            let mut saved = std::mem::zeroed();
            if libc::tcgetattr(file.as_raw_fd(), &mut saved) < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(file.as_raw_fd(), libc::TCSANOW, &raw) < 0 {
                return Err(io::Error::last_os_error());
            }
            saved
        };
        Ok(Self { file, saved })
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    pub fn read(&mut self) -> io::Result<Vec<u8>> {
        let mut buffer = [0; 1024];
        match self.file.read(&mut buffer) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => Ok(buffer[..n].to_vec()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    pub fn write(&mut self, text: &str) {
        let _ = self.file.write_all(text.as_bytes());
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        // SAFETY: the descriptor is open and `saved` came from tcgetattr.
        unsafe { libc::tcsetattr(self.file.as_raw_fd(), libc::TCSANOW, &self.saved) };
    }
}

fn set(file: &File, request: u32, value: libc::c_int) -> io::Result<()> {
    // SAFETY: these console requests take a plain number.
    if unsafe { libc::ioctl(file.as_raw_fd(), request as _, value) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The computer's own screen and keyboard. The picture stays up unless `reset` is called.
pub struct Console {
    pub tty: Tty,
}

impl Console {
    pub fn take() -> io::Result<Self> {
        let tty = Tty::open(CONSOLE)?;
        set(&tty.file, SET_MODE, GRAPHICS)?;
        let _ = set(&tty.file, LOCK_SWITCH, 0);
        Ok(Self { tty })
    }

    pub fn caps_lock(&self) -> bool {
        let mut locks: libc::c_char = 0;
        // SAFETY: this request writes one byte.
        unsafe { libc::ioctl(self.tty.fd(), GET_LOCKS as _, &mut locks) >= 0 && locks & CAPS != 0 }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        let _ = set(&self.tty.file, UNLOCK_SWITCH, 0);
    }
}

pub fn reset() {
    if let Ok(file) = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(CONSOLE) {
        let _ = set(&file, UNLOCK_SWITCH, 0);
        let _ = set(&file, SET_MODE, TEXT);
    }
}

/// Consoles besides the screen, such as a serial port, which get a plain prompt.
pub fn others() -> Vec<Tty> {
    fs::read_to_string(ACTIVE)
        .unwrap_or_default()
        .split_whitespace()
        .filter(|name| !name.strip_prefix("tty").is_some_and(|n| n.chars().all(|c| c.is_ascii_digit())))
        .filter_map(|name| Tty::open(&format!("/dev/{name}")).ok())
        .collect()
}

pub fn load(layout: &str) {
    let map = format!("{KEYMAPS}/{layout}.map");
    let _ = Command::new("kbd_mode").args(["-u", "-C", CONSOLE]).status();
    match Command::new("loadkeys").args(["-q", "-u", "-C", CONSOLE, &map]).status() {
        Ok(status) if status.success() => {}
        other => eprintln!("innos: the {layout} keyboard layout didn't load: {other:?}"),
    }
}

/// Console keymaps for layouts with accented letters use another lock for Caps Lock, which the kernel doesn't report.
pub fn hidden_caps_lock(layout: &str) -> bool {
    fs::read_to_string(format!("{KEYMAPS}/{layout}.map"))
        .is_ok_and(|map| map.lines().any(|line| line.starts_with("keycode 58 = CtrlL_Lock")))
}
