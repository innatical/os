//! Services that come with apps from the store, like a VPN's. An administrator allows each one, and
//! `innos-confine` runs it as a unit and a user of its own. See `docs/development/app-services.md`.

use std::{
    collections::HashSet,
    fs, io,
    path::Path,
    process::Stdio,
    sync::LazyLock,
};

use axum::http::StatusCode;
use innos_desktop_protocol::{
    StoreApp,
    service::{Power, ServiceState, ServiceStatus, StoreService},
};
use tokio::{process::Command, sync::Mutex};

use crate::error::{AppError, Result};

const CONFINE: &str = "/usr/local/bin/innos-confine";
const SHARED: &str = "/run/innos-services";

/// Held while a service changes, so two changes can't pick the same user or start it twice.
static CHANGING: LazyLock<Mutex<()>> = LazyLock::new(Mutex::default);

fn records() -> &'static Path {
    Path::new(StoreApp::FOLDER)
}

fn states() -> &'static Path {
    Path::new(ServiceState::FOLDER)
}

fn unit(app: &str) -> String {
    format!("innos-service-{app}.service")
}

fn write(folder: &Path, app: &str, state: &ServiceState) -> io::Result<()> {
    let folder = folder.join(app);
    fs::create_dir_all(&folder)?;
    let new = folder.join("state.new");
    fs::write(&new, serde_json::to_vec(state)?)?;
    fs::rename(new, folder.join("state.json"))
}

/// An unreadable state still holds a user, so nothing is handed out until it's sorted out.
fn free_user(folder: &Path) -> io::Result<u32> {
    let mut taken = HashSet::new();
    let folders = match fs::read_dir(folder) {
        Ok(folders) => folders,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(*ServiceState::USERS.start()),
        Err(e) => return Err(e),
    };
    for file in folders {
        if let Some(app) = file?.file_name().to_str()
            && let Some(state) = ServiceState::read(folder, app)?
        {
            taken.insert(state.uid);
        }
    }
    ServiceState::USERS
        .clone()
        .find(|uid| !taken.contains(uid))
        .ok_or_else(|| io::Error::other("there are too many services"))
}

async fn systemctl(args: &[&str]) -> bool {
    let ran = Command::new("systemctl").args(args).stdin(Stdio::null()).output().await;
    ran.is_ok_and(|out| out.status.success())
}

async fn running(app: &str) -> bool {
    systemctl(&["is-active", "--quiet", &unit(app)]).await
}

async fn stop(app: &str) {
    let unit = unit(app);
    systemctl(&["stop", &unit]).await;
    systemctl(&["reset-failed", &unit]).await;
}

fn account(uid: u32) -> String {
    format!("innos-service-{uid}")
}

/// The system bus only talks to users that have an account.
async fn add_account(uid: u32) -> io::Result<()> {
    const EXISTS: i32 = 9;
    let (name, uid) = (account(uid), uid.to_string());
    let no_home = ["--no-create-home", "--home-dir", "/nonexistent", "--shell", "/usr/sbin/nologin"];
    let mut group = Command::new("groupadd");
    group.args(["--system", "--gid", &uid, &name]);
    let mut user = Command::new("useradd");
    user.args(["--system", "--uid", &uid, "--gid", &uid]).args(no_home).arg(&name);
    for mut command in [group, user] {
        let out = command.stdin(Stdio::null()).output().await?;
        if !out.status.success() && out.status.code() != Some(EXISTS) {
            return Err(io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_owned()));
        }
    }
    Ok(())
}

async fn start(app: &str, name: &str, uid: u32) -> io::Result<()> {
    add_account(uid).await?;
    let out = Command::new("systemd-run")
        .args(["--quiet", "--collect", "--unit", &unit(app)])
        .arg(format!("--description={name}, from the store"))
        .args(["--property=Restart=on-failure", "--property=RestartSec=2", "--property=TimeoutStopSec=10"])
        .args(["--property=StartLimitIntervalSec=60", "--property=StartLimitBurst=5"])
        .arg("--property=SuccessExitStatus=143")
        .args([CONFINE, "--service", app])
        .stdin(Stdio::null())
        .output()
        .await?;
    if !out.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_owned()));
    }
    Ok(())
}

/// Starts a service that's allowed to run as it is now, and stops one that isn't.
async fn settle(app: &str, restart: bool) {
    let record = StoreApp::read(records(), app).ok();
    let state = ServiceState::read(states(), app).ok().flatten();
    let allowed = record.as_ref().and_then(|r| r.service.as_ref()).zip(state.as_ref()).is_some_and(|(s, state)| state.lets(s));
    if !allowed || restart {
        stop(app).await;
    }
    if let Some((record, state)) = record.zip(state).filter(|_| allowed)
        && (restart || !running(app).await)
        && let Err(error) = start(app, &record.name, state.uid).await
    {
        tracing::warn!(%error, app, "couldn't start an app's service");
    }
    crate::changes::emit(&["linux"]);
}

/// Brings back what was running before the computer or innos restarted.
pub async fn start_all() {
    let _held = CHANGING.lock().await;
    for app in StoreApp::list(records()).into_iter().filter(|a| a.service.is_some()) {
        if ServiceState::read(states(), &app.id).is_ok_and(|s| s.is_some_and(|s| s.on)) {
            settle(&app.id, false).await;
        }
    }
}

fn not_found() -> AppError {
    AppError::Api(StatusCode::NOT_FOUND, "not_found")
}

fn service_of(app: &str) -> Result<StoreService> {
    let service = StoreApp::read(records(), app).ok().and_then(|a| a.service);
    service.filter(StoreService::sound).ok_or_else(not_found)
}

/// An administrator said yes to these powers, which have to be the ones the app has now.
pub async fn allow(app: &str, powers: &[Power]) -> Result<()> {
    let _held = CHANGING.lock().await;
    let service = service_of(app)?;
    if service.powers != powers {
        return Err(AppError::Api(StatusCode::CONFLICT, "service_changed"));
    }
    let known = ServiceState::read(states(), app).map_err(AppError::internal)?;
    let uid = match known {
        Some(state) => state.uid,
        None => free_user(states()).map_err(AppError::internal)?,
    };
    let state = ServiceState { uid, powers: service.powers, on: true };
    write(states(), app, &state).map_err(AppError::internal)?;
    settle(app, true).await;
    Ok(())
}

pub async fn turn_off(app: &str) -> Result<()> {
    let _held = CHANGING.lock().await;
    let state = ServiceState::read(states(), app).ok().flatten().ok_or_else(not_found)?;
    write(states(), app, &ServiceState { on: false, ..state }).map_err(AppError::internal)?;
    settle(app, false).await;
    Ok(())
}

/// After an update, which may need more than was allowed.
pub async fn updated(app: &str) {
    let _held = CHANGING.lock().await;
    if ServiceState::read(states(), app).is_ok_and(|s| s.is_some()) {
        settle(app, true).await;
    }
}

/// Along with its app, once its record is gone.
pub async fn removed(app: &str) {
    if !StoreApp::valid_id(app) {
        return;
    }
    let _held = CHANGING.lock().await;
    stop(app).await;
    if let Ok(Some(state)) = ServiceState::read(states(), app)
        && ServiceState::USERS.contains(&state.uid)
    {
        let _ = Command::new("userdel").arg(account(state.uid)).stdin(Stdio::null()).output().await;
    }
    for folder in [states().join(app), Path::new(SHARED).join(app)] {
        if let Err(error) = fs::remove_dir_all(&folder)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, app, "couldn't clear a service's data");
        }
    }
}

pub async fn list() -> Vec<ServiceStatus> {
    let mut found = Vec::new();
    for app in StoreApp::list(records()) {
        let Some(service) = app.service.filter(StoreService::sound) else { continue };
        let state = ServiceState::read(states(), &app.id).ok().flatten();
        let on = state.as_ref().is_some_and(|s| s.on);
        found.push(ServiceStatus {
            waiting: on && !state.is_some_and(|s| s.covers(&service)),
            running: on && running(&app.id).await,
            on,
            id: app.id,
            name: app.name,
            publisher: app.publisher,
            powers: service.powers,
        });
    }
    found.sort_by_key(|s| s.name.to_lowercase());
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_service_gets_a_user_of_its_own() {
        let folder = std::env::temp_dir().join(format!("innos-app-services-{}", std::process::id()));
        assert_eq!(free_user(&folder).unwrap(), 60600);
        let state = |uid| ServiceState { uid, powers: vec![Power::Background], on: false };
        write(&folder, "com.acme.one", &state(60600)).unwrap();
        write(&folder, "com.acme.two", &state(60602)).unwrap();
        assert_eq!(free_user(&folder).unwrap(), 60601);
        assert_eq!(ServiceState::read(&folder, "com.acme.two").unwrap(), Some(state(60602)));
        fs::write(folder.join("com.acme.two/state.json"), "?").unwrap();
        assert!(free_user(&folder).is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
