use std::path::Path;

use axum::http::StatusCode;
use tokio::process::Command;

use crate::error::{AppError, Result};

const TEMPLATE: &str = "innos-desktop@.service";
const UNIT_DIRS: [&str; 2] = ["/etc/systemd/system", "/usr/lib/systemd/system"];

pub fn available() -> bool {
    UNIT_DIRS
        .iter()
        .any(|dir| Path::new(dir).join(TEMPLATE).exists())
}

fn unavailable() -> AppError {
    AppError::Api(StatusCode::NOT_FOUND, "not_found")
}

fn exists(name: &str) -> bool {
    std::fs::read_to_string("/etc/passwd").is_ok_and(|passwd| {
        passwd
            .lines()
            .any(|line| line.split(':').next() == Some(name))
    })
}

async fn systemctl(args: &[&str]) -> Result<()> {
    let status = Command::new("systemctl")
        .args(args)
        .status()
        .await
        .map_err(AppError::internal)?;
    if status.success() {
        Ok(())
    } else {
        Err(AppError::internal(format!(
            "systemctl {} failed",
            args.join(" ")
        )))
    }
}

pub async fn start(linux: &str) -> Result<()> {
    if !available() {
        return Err(unavailable());
    }
    if !crate::accounts::valid_name(linux) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
    }
    if !exists(linux) {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "account_not_found"));
    }
    systemctl(&[
        "start",
        "--no-block",
        &format!("innos-desktop@{linux}.service"),
    ])
    .await
}

pub async fn stop(linux: &str) -> Result<()> {
    if !available() {
        return Err(unavailable());
    }
    if !crate::accounts::valid_name(linux) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
    }
    systemctl(&[
        "stop",
        "--no-block",
        &format!("innos-desktop@{linux}.service"),
    ])
    .await
}

/// Runs `innos-confine` for a person's desktop, which says what to start over `desktop`. It needs
/// to mount things, which can't be done inside innos's hardened service, so it's a unit of its own.
pub fn start_program(person: &str, desktop: tokio::net::UnixStream) -> std::io::Result<()> {
    let desktop = desktop.into_std()?;
    desktop.set_nonblocking(false)?;
    let mut run = Command::new("systemd-run")
        .args(["--quiet", "--pipe", "--collect"])
        .args([
            "/usr/local/bin/innos-confine",
            "--user",
            person,
            "--desktop",
        ])
        .stdin(std::os::fd::OwnedFd::from(desktop))
        .spawn()?;
    tokio::spawn(async move {
        if let Err(error) = run.wait().await {
            tracing::warn!(%error, "couldn't follow a program");
        }
    });
    Ok(())
}
