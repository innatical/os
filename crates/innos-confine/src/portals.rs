//! Has portals treat the app as they would a Flatpak: they check what it asks for, and hand it only
//! the files the person picks. For that they need the note in its root, and a record that it's running.

use std::{
    fs::{self, File},
    io,
    os::fd::AsRawFd,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::Command,
};

use crate::{
    space::Person,
    sys::{check, said},
};

pub fn info(id: &str, instance: &str) -> String {
    format!(
        "[Application]\nname={id}\n\n[Instance]\ninstance-id={instance}\n\n[Context]\nshared=network;\n"
    )
}

/// Lets the app have one file until the person signs out, and answers where it will find it.
pub fn share(person: &Person, id: &str, file: &str) -> io::Result<String> {
    if !file.starts_with('/') {
        return Err(io::Error::other("that isn't a file's path"));
    }
    let mut writing = File::options();
    writing.append(true).custom_flags(libc::O_NONBLOCK);
    let writable = person.with_access(|| writing.open(file)).is_ok();
    let runtime = person.runtime();
    let mut export = Command::new("setpriv");
    export
        .args([
            format!("--reuid={}", person.uid),
            format!("--regid={}", person.gid),
        ])
        .args(["--init-groups", "--inh-caps=-all", "flatpak"])
        .args(["document-export", "--transient", "--allow-read"])
        .args(writable.then_some("--allow-write"))
        .args([&format!("--app={id}"), file])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &person.home)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/bus", runtime.display()),
        );
    let told = said(export.output(), "flatpak")?;
    let place = String::from_utf8_lossy(&told.stdout).trim_end().to_owned();
    if !told.status.success() || !place.starts_with('/') {
        let why = String::from_utf8_lossy(&told.stderr);
        return Err(io::Error::other(format!(
            "the file couldn't be passed on: {}",
            why.trim()
        )));
    }
    Ok(place)
}

pub struct Record {
    folder: PathBuf,
    // Flatpak clears away records nobody holds a lock on.
    _lock: File,
}

impl Record {
    pub fn new(person: &Person, instance: &str, pid: libc::pid_t) -> io::Result<Self> {
        let folder = person.runtime().join(".flatpak").join(instance);
        let lock = person.with_access(|| {
            fs::create_dir_all(&folder)?;
            let lock = File::options()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(folder.join(".ref"))?;
            fs::write(
                folder.join("bwrapinfo.json"),
                format!("{{\"child-pid\": {pid}}}"),
            )?;
            Ok(lock)
        })?;
        let mut kind: libc::flock = unsafe { std::mem::zeroed() };
        kind.l_type = libc::F_RDLCK as _;
        kind.l_whence = libc::SEEK_SET as _;
        check(unsafe { libc::fcntl(lock.as_raw_fd(), libc::F_SETLK, &kind) })?;
        Ok(Self {
            folder,
            _lock: lock,
        })
    }

    pub fn close(self, person: &Person) {
        let _ = person.with_access(|| fs::remove_dir_all(&self.folder));
    }
}
