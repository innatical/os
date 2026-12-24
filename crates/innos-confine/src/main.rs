//! Starts a loose program, like an AppImage, so that it can only reach what it's been allowed. A
//! prototype: see `docs/development/permissions.md`.

mod policy;
mod publisher;

#[cfg(target_os = "linux")]
mod again;
#[cfg(target_os = "linux")]
mod desktop;
#[cfg(target_os = "linux")]
mod door;
#[cfg(target_os = "linux")]
mod filter;
#[cfg(target_os = "linux")]
mod grants;
#[cfg(target_os = "linux")]
mod identity;
#[cfg(target_os = "linux")]
mod network;
#[cfg(target_os = "linux")]
mod package;
#[cfg(target_os = "linux")]
mod portals;
#[cfg(target_os = "linux")]
mod run;
#[cfg(target_os = "linux")]
mod service;
#[cfg(target_os = "linux")]
mod space;
#[cfg(target_os = "linux")]
mod store;
#[cfg(target_os = "linux")]
mod sys;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match run::main(std::env::args().skip(1).collect()) {
        Ok(code) => std::process::ExitCode::from(code),
        Err(error) => {
            eprintln!("innos-confine: {error}");
            std::process::ExitCode::from(125)
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("innos-confine only runs on Linux");
}
