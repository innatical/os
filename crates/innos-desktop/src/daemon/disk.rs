use std::{
    fs, io::Write, os::unix::fs::OpenOptionsExt, path::Path, process::Command, sync::Arc,
};

use axum::{
    Json, Router,
    http::StatusCode,
    routing::{get, post},
};
use innos::{
    api::{Admin, Server},
    error::{AppError, Result as Answer},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

const UNIT: &str = "innos-recovery-key.service";
const REQUEST: &str = "/run/innos/recovery-key-request.json";
const REPLY: &str = "/run/innos/recovery-key.json";
const USED: &str = "/run/innos/recovery-key-used";
const DISK_KEY: &str = "/etc/innos/disk.key";
const PASSWORD_UNIT: &str = "innos-disk-password.service";
const PASSWORD_REQUEST: &str = "/run/innos/disk-password-request.json";
const PASSWORD_REPLY: &str = "/run/innos/disk-password-reply.json";
const TYPED: &str = "/run/innos/disk-password";
const BY_PASSWORD: &str = "/run/innos/disk-by-password";

#[derive(Serialize)]
struct Encryption {
    encrypted: bool,
    replaceable: bool,
    password: bool,
    used: bool,
}

#[derive(Deserialize)]
struct Saved {
    id: String,
}

static REPLACING: Mutex<()> = Mutex::const_new(());
static CHANGING: Mutex<()> = Mutex::const_new(());

pub fn routes(server: Arc<Server>) -> Router {
    Router::new()
        .route("/disk/recovery-key", get(encryption).post(replace))
        .route("/disk/recovery-key/next", post(offer).put(confirm))
        .with_state(server)
}

async fn encryption(_: Admin) -> Answer<Json<Encryption>> {
    let encrypted = tokio::task::spawn_blocking(|| encrypted_root(Path::new("/sys/block")))
        .await
        .map_err(AppError::internal)?;
    let replaceable = encrypted && innos::power::managed() && Path::new(DISK_KEY).exists();
    Ok(Json(Encryption {
        encrypted,
        replaceable,
        password: encrypted && Path::new(BY_PASSWORD).exists(),
        used: replaceable && Path::new(USED).exists(),
    }))
}

fn encrypted_root(blocks: &Path) -> bool {
    let Ok(entries) = fs::read_dir(blocks) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let read =
            |file: &str| fs::read_to_string(entry.path().join("dm").join(file)).unwrap_or_default();
        read("name").trim() == "innos-root" && read("uuid").starts_with("CRYPT-LUKS")
    })
}

async fn replace(_: Admin) -> Answer<Json<Value>> {
    change(json!({ "step": "replace" })).await.map(Json)
}

/// Makes the next recovery key. The current one works until the new one is confirmed.
async fn offer(_: Admin) -> Answer<Json<Value>> {
    change(json!({ "step": "offer" })).await.map(Json)
}

async fn confirm(_: Admin, Json(saved): Json<Saved>) -> Answer<Json<Value>> {
    change(json!({ "step": "confirm", "id": saved.id })).await.map(Json)
}

async fn change(request: Value) -> Answer<Value> {
    let _one = REPLACING.lock().await;
    tokio::task::spawn_blocking(move || {
        if !innos::power::managed() {
            return Err(AppError::Api(StatusCode::CONFLICT, "unmanaged"));
        }
        ask(UNIT, REQUEST, &request, REPLY, "recovery_key_failed")
    })
    .await
    .map_err(AppError::internal)?
}

fn ask(unit: &str, path: &str, request: &Value, reply: &str, code: &'static str) -> Answer<Value> {
    let _ = fs::remove_file(path);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(request.to_string().as_bytes()))
        .map_err(AppError::internal)?;
    let reply = answer(unit, reply);
    let _ = fs::remove_file(path);
    let reply = reply?;
    match reply["error"].as_str() {
        None => Ok(reply),
        Some(error) => Err(AppError::Failed {
            status: StatusCode::CONFLICT,
            code,
            detail: error.to_owned(),
            shown: true,
        }),
    }
}

fn answer(unit: &str, reply: &str) -> Answer<Value> {
    let _ = fs::remove_file(reply);
    let started = Command::new("systemctl")
        .args(["start", unit])
        .output()
        .map_err(AppError::internal)?;
    let read = fs::read(reply);
    let _ = fs::remove_file(reply);
    match read {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(AppError::internal),
        Err(e) => Err(AppError::internal(format!(
            "{unit}: {e}: {}",
            String::from_utf8_lossy(&started.stderr).trim()
        ))),
    }
}

/// The password the disk was unlocked with, which the start leaves behind for signing in.
pub fn take_typed() -> Option<String> {
    let typed = fs::read_to_string(TYPED).ok()?;
    let _ = fs::write(TYPED, vec![0u8; typed.len()]);
    let _ = fs::remove_file(TYPED);
    Some(typed).filter(|typed| !typed.is_empty())
}

pub async fn sync(request: Value) -> Answer<()> {
    let _one = CHANGING.lock().await;
    tokio::task::spawn_blocking(move || {
        if !innos::power::managed() || !encrypted_root(Path::new("/sys/block")) {
            return Ok(());
        }
        ask(PASSWORD_UNIT, PASSWORD_REQUEST, &request, PASSWORD_REPLY, "disk_password_failed").map(drop)
    })
    .await
    .map_err(AppError::internal)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_luks_root_counts_as_encrypted() {
        let root =
            std::env::temp_dir().join(format!("innos-disk-{}", uuid::Uuid::new_v4().simple()));
        let dm = root.join("dm-0/dm");
        fs::create_dir_all(&dm).unwrap();
        fs::write(dm.join("name"), "innos-root\n").unwrap();
        fs::write(dm.join("uuid"), "\n").unwrap();
        assert!(!encrypted_root(&root));
        fs::write(dm.join("uuid"), "CRYPT-LUKS2-0123-innos-root\n").unwrap();
        assert!(encrypted_root(&root));
        let _ = fs::remove_dir_all(root);
    }
}
