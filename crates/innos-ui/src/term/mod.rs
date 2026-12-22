use std::rc::Rc;

use futures::channel::mpsc;
use gpui::{App, Global};

#[cfg(feature = "terminal")]
mod view;
#[cfg(feature = "terminal")]
pub use view::{TermEvent, TermView};

pub enum PtyEvent {
    Output(Vec<u8>),
    Exit(i32),
    Lost(String),
    Process(String),
}

pub trait PtyLink {
    fn write(&self, data: &[u8]);
    fn resize(&self, cols: u16, rows: u16);
    fn close(&self);
}

pub type Events = mpsc::UnboundedSender<PtyEvent>;
pub type Link = Rc<dyn PtyLink>;

#[derive(Clone)]
pub enum Host {
    Remote(Rc<dyn Fn(String, Events) -> Link>),
    Local(Rc<dyn Fn(u16, u16, Events) -> Result<Link, String>>),
}

impl Global for Host {}

pub fn host(cx: &App) -> Option<Host> {
    if cfg!(feature = "terminal") { cx.try_global::<Host>().cloned() } else { None }
}

#[cfg(all(feature = "terminal", unix, not(target_family = "wasm")))]
pub use local::local;

#[cfg(all(feature = "terminal", unix, not(target_family = "wasm")))]
mod local {
    use std::{
        fs::File,
        io::{Read, Write},
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::process::CommandExt,
        },
        process::{Command, Stdio},
        rc::Rc,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    use super::{Events, Host, Link, PtyEvent, PtyLink};

    struct Local {
        master: File,
        pid: i32,
    }

    impl PtyLink for Local {
        fn write(&self, data: &[u8]) {
            let _ = (&self.master).write_all(data);
        }

        fn resize(&self, cols: u16, rows: u16) {
            resize(self.master.as_raw_fd(), cols, rows);
        }

        fn close(&self) {
            unsafe { libc::kill(-self.pid, libc::SIGHUP) };
        }
    }

    impl Drop for Local {
        fn drop(&mut self) {
            self.close();
        }
    }

    fn resize(fd: i32, cols: u16, rows: u16) {
        let size = libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: 0, ws_ypixel: 0 };
        unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) };
    }

    fn spawn(cols: u16, rows: u16, events: Events) -> std::io::Result<Link> {
        let (mut master, mut slave) = (0, 0);
        let opened = unsafe {
            libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
        };
        if opened != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let master = unsafe { OwnedFd::from_raw_fd(master) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        resize(master.as_raw_fd(), cols, rows);
        let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/bash".into());
        let name = shell.rsplit('/').next().unwrap_or("sh").to_owned();
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        let mut command = Command::new(&shell);
        command
            .arg0(format!("-{name}"))
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env_remove("INNOS_DESKTOP_NATIVE")
            .current_dir(home)
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        let pid = child.id() as i32;
        let mut reader = File::from(master.try_clone()?);
        let done = Arc::new(AtomicBool::new(false));
        watch(File::from(master.try_clone()?), events.clone(), done.clone())?;
        std::thread::Builder::new().name("terminal".into()).spawn(move || {
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        if events.unbounded_send(PtyEvent::Output(buffer[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            done.store(true, Ordering::Relaxed);
            let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
            let _ = events.unbounded_send(PtyEvent::Exit(code));
        })?;
        Ok(Rc::new(Local { master: File::from(master), pid }))
    }

    fn watch(master: File, events: Events, done: Arc<AtomicBool>) -> std::io::Result<()> {
        std::thread::Builder::new().name("terminal-process".into()).spawn(move || {
            let mut last = None;
            while !done.load(Ordering::Relaxed) {
                if let Some(name) = foreground(master.as_raw_fd())
                    && last.as_ref() != Some(&name)
                {
                    if events.unbounded_send(PtyEvent::Process(name.clone())).is_err() {
                        break;
                    }
                    last = Some(name);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        })?;
        Ok(())
    }

    fn foreground(fd: i32) -> Option<String> {
        let group = unsafe { libc::tcgetpgrp(fd) };
        if group <= 0 {
            return None;
        }
        name(group)
    }

    #[cfg(target_os = "linux")]
    fn name(pid: i32) -> Option<String> {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        Some(comm.trim().to_owned()).filter(|n| !n.is_empty())
    }

    #[cfg(target_os = "macos")]
    fn name(pid: i32) -> Option<String> {
        let mut buffer = [0u8; 256];
        let n = unsafe { libc::proc_name(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
        (n > 0).then(|| String::from_utf8_lossy(&buffer[..n as usize]).into_owned())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn name(_: i32) -> Option<String> {
        None
    }

    pub fn local() -> Host {
        Host::Local(Rc::new(|cols, rows, events| spawn(cols, rows, events).map_err(|e| e.to_string())))
    }
}
