use std::{
    collections::HashMap,
    io,
    os::fd::{FromRawFd, OwnedFd, RawFd},
    sync::{Mutex, OnceLock},
};

use innos_desktop_protocol::{channel::Channel, service::Power};
use serde_json::{Value, json};

const LISTEN_FDS_START: RawFd = 3;

static CHANNEL: OnceLock<Channel> = OnceLock::new();
static TOKEN: Mutex<Option<String>> = Mutex::new(None);

pub struct Passed {
    pub diskd: Option<OwnedFd>,
}

// Takes the sockets systemd opened for us with OpenFile=, so nothing else in the session can reach innos.
pub fn take_passed() -> Passed {
    let ours = std::env::var("LISTEN_PID").ok().and_then(|pid| pid.parse::<u32>().ok()) == Some(std::process::id());
    let count: RawFd = std::env::var("LISTEN_FDS").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
    let names = std::env::var("LISTEN_FDNAMES").unwrap_or_default();
    for name in ["LISTEN_PID", "LISTEN_FDS", "LISTEN_FDNAMES"] {
        unsafe { std::env::remove_var(name) };
    }
    let mut fds: HashMap<String, OwnedFd> = HashMap::new();
    if ours {
        for (index, name) in names.split(':').chain(std::iter::repeat("")).take(count.max(0) as usize).enumerate() {
            let fd = LISTEN_FDS_START + index as RawFd;
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            fds.insert(name.to_owned(), unsafe { OwnedFd::from_raw_fd(fd) });
        }
    }
    if let Some(fd) = fds.remove("innos") {
        use std::os::fd::IntoRawFd;
        match unsafe { Channel::from_fd(fd.into_raw_fd()) } {
            Ok(channel) => {
                let _ = CHANNEL.set(channel);
                watch_for_innos_leaving();
            }
            Err(error) => tracing::error!(%error, "couldn't use the channel to innos"),
        }
    } else {
        tracing::warn!("systemd passed no channel to innos, so the desktop can't sign in by itself");
    }
    Passed { diskd: fds.remove("diskd") }
}

fn watch_for_innos_leaving() {
    let Some(fd) = CHANNEL.get().map(Channel::as_raw_fd) else { return };
    std::thread::spawn(move || loop {
        let mut poll = libc::pollfd { fd, events: libc::POLLRDHUP, revents: 0 };
        let ready = unsafe { libc::poll(&mut poll, 1, -1) };
        if ready == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if poll.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            tracing::error!("innos ended this session's channel, so the session ends");
            std::process::exit(1);
        }
    });
}

pub fn child_channel() -> Option<OwnedFd> {
    let channel = CHANNEL.get()?;
    match channel.new_channel() {
        Ok(fd) => Some(fd),
        Err(error) => {
            tracing::error!(%error, "innos didn't give a child process its own channel");
            None
        }
    }
}

/// Has innos start a program that can only reach what it's been allowed. See `confine.rs`.
pub fn new_program() -> io::Result<std::os::unix::net::UnixStream> {
    CHANNEL.get().ok_or_else(|| io::Error::other("this desktop has no innos to start apps with"))?.new_program()
}

fn ask(method: &str, path: &str, body: Value) -> Option<Value> {
    let channel = CHANNEL.get()?;
    let body = if body.is_null() { Vec::new() } else { body.to_string().into_bytes() };
    match channel.request(method, path, &body) {
        Ok((200, reply)) => serde_json::from_slice(&reply).ok(),
        Ok((status, reply)) => {
            tracing::warn!(status, path, reply = %String::from_utf8_lossy(&reply), "innos refused");
            None
        }
        Err(error) => {
            tracing::warn!(%error, path, "couldn't ask innos");
            None
        }
    }
}

pub fn can_unlock() -> bool {
    CHANNEL.get().is_some() && std::env::var_os("INNOS_DESKTOP_GREETER").is_none()
}

pub fn unlock(password: &str) -> Result<(), String> {
    check("/api/desktop/unlock", &json!({ "password": password }))
}

/// Has a store app's service run, if the password is an administrator's.
pub fn allow_service(app: &str, powers: &[Power], username: Option<&str>, password: &str) -> Result<(), String> {
    check(&format!("/api/linux/{app}/service"), &json!({ "username": username, "password": password, "powers": powers }))
}

/// Sends innos a password, and says what was wrong with it.
fn check(path: &str, body: &Value) -> Result<(), String> {
    let channel = CHANNEL.get().ok_or("unavailable")?;
    match channel.request("POST", path, body.to_string().as_bytes()) {
        Ok((200..=299, _)) => Ok(()),
        Ok((401, _)) => Err("wrong_password".into()),
        Ok((403, _)) => Err("not_an_administrator".into()),
        Ok((409, _)) => Err("service_changed".into()),
        Ok((429, _)) => Err("rate_limited".into()),
        Ok((status, reply)) => {
            tracing::warn!(status, reply = %String::from_utf8_lossy(&reply), "innos couldn't check the password");
            Err("unavailable".into())
        }
        Err(error) => {
            tracing::warn!(%error, "couldn't ask innos to check the password");
            Err("unavailable".into())
        }
    }
}

const COMPANION: &str = "/api/desktop/companion";

/// What `innos-companion` had kept, which is nothing the first time.
pub fn companion() -> Result<Option<Value>, String> {
    let channel = CHANNEL.get().ok_or("this desktop has no innos")?;
    match channel.request("GET", COMPANION, &[]).map_err(|e| e.to_string())? {
        (200, reply) => serde_json::from_slice(&reply).map_err(|e| e.to_string()),
        (status, _) => Err(format!("innos answered {status}")),
    }
}

pub fn save_companion(saved: &Value) -> Result<(), String> {
    let channel = CHANNEL.get().ok_or("this desktop has no innos")?;
    match channel.request("PUT", COMPANION, saved.to_string().as_bytes()).map_err(|e| e.to_string())? {
        (200..=299, _) => Ok(()),
        (status, _) => Err(format!("innos answered {status}")),
    }
}

/// The phones on the person's innaticalID. It can take a while, since innos may have to ask innatical.
pub fn account_phones(computer: &Value) -> Result<Value, String> {
    let channel = CHANNEL.get().ok_or("this desktop has no innos")?;
    let path = format!("{COMPANION}/account");
    match channel.request("POST", &path, computer.to_string().as_bytes()).map_err(|e| e.to_string())? {
        (200, reply) => serde_json::from_slice(&reply).map_err(|e| e.to_string()),
        (status, _) => Err(format!("innos answered {status}")),
    }
}

/// Ends a phone's sign-in to the person's innaticalID.
pub fn sign_out_phone(key: &str) -> Result<(), String> {
    let channel = CHANNEL.get().ok_or("this desktop has no innos")?;
    let (path, body) = (format!("{COMPANION}/sign-out"), json!({ "key": key }).to_string());
    match channel.request("POST", &path, body.as_bytes()).map_err(|e| e.to_string())? {
        (200..=299, _) => Ok(()),
        (status, _) => Err(format!("innos answered {status}")),
    }
}

fn token_from(reply: Option<Value>) -> Option<String> {
    reply?.get("token")?.as_str().map(str::to_owned)
}

pub fn session_token(greeter_unit: bool, live: bool) -> Option<String> {
    let mut held = TOKEN.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_none() {
        *held = match (greeter_unit, live) {
            (false, _) => token_from(ask("POST", "/api/desktop/token", Value::Null)),
            (true, true) => token_from(ask("POST", "/api/desktop/live", Value::Null)),
            (true, false) => None,
        };
    }
    held.clone()
}
