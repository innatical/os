use std::{
    os::unix::fs::{PermissionsExt, chown},
    path::Path,
};

use axum::http::StatusCode;
use tokio::process::Command;

use crate::error::{AppError, Result};

const TEMPLATE: &str = "innos-shell@.service";
const UNIT_DIRS: [&str; 2] = ["/etc/systemd/system", "/usr/lib/systemd/system"];
const TOKENS: &str = "/run/innos-shell/sessions";

pub fn available() -> bool {
    UNIT_DIRS
        .iter()
        .any(|dir| Path::new(dir).join(TEMPLATE).exists())
}

fn unavailable() -> AppError {
    AppError::Api(StatusCode::NOT_FOUND, "not_found")
}

fn ids(name: &str) -> Option<(u32, u32)> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.first() == Some(&name))
            .then(|| Some((fields.get(2)?.parse().ok()?, fields.get(3)?.parse().ok()?)))?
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

pub async fn start(linux: &str, token: &str) -> Result<()> {
    if !available() {
        return Err(unavailable());
    }
    if !crate::accounts::valid_name(linux) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
    }
    let (uid, gid) = ids(linux).ok_or(AppError::Api(StatusCode::NOT_FOUND, "account_not_found"))?;
    std::fs::create_dir_all(TOKENS).map_err(AppError::internal)?;
    std::fs::set_permissions(TOKENS, std::fs::Permissions::from_mode(0o755))
        .map_err(AppError::internal)?;
    let path = Path::new(TOKENS).join(format!("{linux}.token"));
    let _ = std::fs::remove_file(&path);
    std::fs::write(&path, token).map_err(AppError::internal)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(AppError::internal)?;
    chown(&path, Some(uid), Some(gid)).map_err(AppError::internal)?;
    systemctl(&[
        "start",
        "--no-block",
        &format!("innos-shell@{linux}.service"),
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
    let _ = std::fs::remove_file(Path::new(TOKENS).join(format!("{linux}.token")));
    systemctl(&[
        "stop",
        "--no-block",
        &format!("innos-shell@{linux}.service"),
    ])
    .await
}
