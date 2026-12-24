//! The desktop that started the app, which draws the questions. innos hands over its connection, so
//! no other program can start apps or answer for the person.

use std::{
    fs::File,
    io::{self, BufRead, BufReader, Write},
    net::Shutdown,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::net::UnixStream,
    },
};

use innos_desktop_protocol::{Argument, FromConfined, ToConfined};

use crate::sys::check;

pub enum Source {
    File(String),
    Store(String),
}

pub struct Start {
    pub source: Source,
    pub args: Vec<Argument>,
    pub opening: Option<String>,
    pub wayland: String,
}

pub enum Change {
    Decide(String, String, Option<bool>),
    Forget(String),
}

pub enum Wants {
    Start(Start),
    Permissions(Option<Change>),
}

pub struct Desktop {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Desktop {
    pub fn on_stdin() -> io::Result<Self> {
        let fd = check(unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3) })?;
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        stream.peer_addr()?;
        check(unsafe { libc::dup2(File::open("/dev/null")?.as_raw_fd(), 0) })?;
        Self::over(stream)
    }

    fn over(stream: UnixStream) -> io::Result<Self> {
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Self { stream, reader })
    }

    pub fn another(&self) -> io::Result<Self> {
        Self::over(self.stream.try_clone()?)
    }

    pub fn fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }

    fn hear(&mut self) -> io::Result<ToConfined> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(serde_json::from_str(&line)?)
    }

    pub fn wants(&mut self) -> io::Result<Wants> {
        let (source, args, opening, wayland) = match self.hear()? {
            ToConfined::Start {
                path,
                args,
                opening,
                wayland,
            } => (Source::File(path), args, opening, wayland),
            ToConfined::StartStore {
                app,
                args,
                opening,
                wayland,
            } => (Source::Store(app), args, opening, wayland),
            ToConfined::Permissions => return Ok(Wants::Permissions(None)),
            ToConfined::Decide { app, what, allow } => {
                return Ok(Wants::Permissions(Some(Change::Decide(app, what, allow))));
            }
            ToConfined::Forget { app } => {
                return Ok(Wants::Permissions(Some(Change::Forget(app))));
            }
            ToConfined::Answer { .. } => return Err(io::Error::other("nothing was asked")),
        };
        let number = wayland.strip_prefix("wayland-").unwrap_or_default();
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(io::Error::other("that isn't a Wayland socket"));
        }
        Ok(Wants::Start(Start {
            source,
            args,
            opening,
            wayland,
        }))
    }

    pub fn say(&self, what: &FromConfined) {
        let mut line = serde_json::to_vec(what).expect("messages serialize");
        line.push(b'\n');
        let _ = (&self.stream).write_all(&line);
    }

    /// Also ends a question another process is waiting on.
    pub fn hang_up(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }

    /// Whether an app that's about to start is another version of this one.
    pub fn same(&mut self, name: &str) -> Option<bool> {
        self.answer(&FromConfined::Same {
            name: name.to_owned(),
        })
    }

    /// innos hears a yes itself. This only waits until the question is over, and says whether it was refused.
    pub fn service(&mut self, question: &FromConfined) -> bool {
        self.answer(question) == Some(false)
    }

    pub fn ask(&mut self, what: &str) -> Option<bool> {
        self.answer(&FromConfined::Ask {
            what: what.to_owned(),
        })
    }

    fn answer(&mut self, question: &FromConfined) -> Option<bool> {
        self.say(question);
        match self.hear() {
            Ok(ToConfined::Answer { allow }) => allow,
            _ => None,
        }
    }
}
