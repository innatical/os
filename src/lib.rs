pub mod accounts;
pub mod api;
pub mod apps;
pub mod auth;
pub mod client;
pub mod config;
pub mod dav;
pub mod desktop;
pub mod docker;
pub mod error;
pub mod files;
pub mod front;
pub mod gate;
pub mod jobs;
pub mod local;
pub mod mux;
pub mod native;
pub mod pull;
pub mod ratelimit;
pub mod release;
pub mod remote;
pub mod store;
pub mod system;
pub mod template;
pub mod tls;
pub mod tunnel;
pub mod update;
pub mod visits;
pub mod web;

pub const VERSION: &str = match option_env!("INNOS_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};
