use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(feature = "desktop")]
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

#[cfg(feature = "desktop")]
pub mod accounts;
#[cfg(feature = "desktop")]
pub mod api;
#[cfg(feature = "server")]
pub mod apps;
#[cfg(feature = "desktop")]
pub mod auth;
#[cfg(feature = "server")]
pub mod autoscale;
#[cfg(feature = "server")]
pub mod packages;
#[cfg(feature = "server")]
pub mod offsite;
pub mod client;
#[cfg(feature = "desktop")]
pub mod cloud;
#[cfg(feature = "server")]
pub mod cluster;
#[cfg(feature = "desktop")]
pub mod config;
#[cfg(feature = "server")]
pub mod copies;
#[cfg(feature = "server")]
pub mod databases;
#[cfg(feature = "server")]
pub mod dav;
#[cfg(feature = "server")]
pub mod deploy;
#[cfg(not(feature = "server"))]
pub mod deploy {
    pub mod cli;
}
#[cfg(feature = "desktop")]
pub mod desktop;
#[cfg(feature = "server")]
pub mod docker;
#[cfg(feature = "desktop")]
pub mod edition;
#[cfg(feature = "server")]
pub mod embeds;
#[cfg(feature = "server")]
pub mod entry;
#[cfg(feature = "desktop")]
pub mod error;
#[cfg(feature = "desktop")]
pub mod files;
#[cfg(feature = "desktop")]
pub mod front;
#[cfg(feature = "server")]
pub mod gate;
pub mod inn;
#[cfg(feature = "server")]
pub mod jobs;
#[cfg(feature = "desktop")]
pub mod linux;
#[cfg(feature = "server")]
pub mod local;
#[cfg(feature = "desktop")]
pub mod machine;
#[cfg(feature = "server")]
pub mod mesh;
#[cfg(feature = "server")]
pub mod mux;
#[cfg(feature = "desktop")]
pub mod native;
#[cfg(feature = "desktop")]
pub mod network;
#[cfg(feature = "desktop")]
pub mod people;
#[cfg(feature = "desktop")]
pub mod power;
#[cfg(feature = "server")]
pub mod pull;
#[cfg(feature = "desktop")]
pub mod ratelimit;
pub mod release;
#[cfg(feature = "server")]
pub mod remote;
pub mod revoke;
pub mod sdk;
#[cfg(feature = "desktop")]
pub mod seat;
#[cfg(feature = "desktop")]
pub mod seats;
#[cfg(feature = "server")]
pub mod sites;
#[cfg(feature = "desktop")]
pub mod stats;
#[cfg(feature = "desktop")]
pub mod store;
#[cfg(feature = "server")]
pub mod sync;
#[cfg(feature = "desktop")]
pub mod system;
#[cfg(feature = "server")]
pub mod template;
#[cfg(feature = "server")]
pub mod tls;
#[cfg(feature = "server")]
pub mod tunnel;
#[cfg(feature = "desktop")]
pub mod update;
#[cfg(feature = "desktop")]
pub mod vault;
#[cfg(feature = "desktop")]
pub mod visits;
#[cfg(feature = "desktop")]
pub mod web;

pub const VERSION: &str = match option_env!("INNOS_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(feature = "desktop")]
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
