use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(feature = "daemon")]
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

#[cfg(feature = "daemon")]
pub mod accounts;
#[cfg(feature = "daemon")]
pub mod api;
#[cfg(feature = "daemon")]
pub mod app_services;
#[cfg(feature = "daemon")]
pub mod auth;
#[cfg(feature = "daemon")]
pub mod changes;
#[cfg(feature = "daemon")]
pub mod cloud;
#[cfg(feature = "daemon")]
pub mod config;
#[cfg(feature = "daemon")]
pub mod daemon;
#[cfg(feature = "daemon")]
pub mod devices;
#[cfg(feature = "daemon")]
pub mod downloads;
#[cfg(feature = "daemon")]
pub mod edition;
#[cfg(feature = "daemon")]
pub mod error;
#[cfg(feature = "daemon")]
pub mod files;
#[cfg(feature = "daemon")]
pub mod front;
#[cfg(feature = "daemon")]
pub mod image_update;
#[cfg(feature = "daemon")]
pub mod linux;
#[cfg(feature = "daemon")]
pub mod machine;
#[cfg(feature = "daemon")]
pub mod native;
#[cfg(feature = "daemon")]
pub mod people;
#[cfg(feature = "daemon")]
pub mod power;
#[cfg(feature = "daemon")]
pub mod ratelimit;
pub mod release;
#[cfg(feature = "daemon")]
pub mod roles;
#[cfg(feature = "daemon")]
pub mod search;
#[cfg(feature = "daemon")]
pub mod seat;
#[cfg(feature = "daemon")]
pub mod seats;
pub mod ship;
#[cfg(feature = "daemon")]
pub mod stats;
#[cfg(feature = "daemon")]
pub mod store;
#[cfg(feature = "daemon")]
pub mod system;
#[cfg(feature = "daemon")]
pub mod update;
#[cfg(feature = "daemon")]
pub mod vault;
#[cfg(feature = "daemon")]
pub mod wallpaper;
#[cfg(feature = "daemon")]
pub mod watch;

pub const VERSION: &str = match option_env!("INNOS_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

pub const CONTROL_SOCKET: &str = "/run/innos/control.sock";

pub fn fingerprint(cert: &[u8]) -> String {
    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, cert);
    hash.as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(feature = "daemon")]
pub fn write_private(path: &Path, content: &str) -> io::Result<()> {
    let temporary = path.with_extension("new");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    fs::rename(temporary, path)
}
