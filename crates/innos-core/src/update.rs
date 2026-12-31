use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::{process::Command, sync::Mutex};

use crate::{
    VERSION,
    error::{AppError, Result},
    image_update,
    release::{self, Flavor, Listing, Version},
    ship,
};

const FRESH: Duration = Duration::from_secs(10 * 60);
const RECHECK: Duration = Duration::from_secs(60);
const GIVE_UP: u64 = 30 * 60;
const INNOS: &str = "/usr/local/bin/innos";

pub struct Updater {
    data_dir: PathBuf,
    dir: PathBuf,
    flavor: Flavor,
    releases: Mutex<Option<(Instant, Listing)>>,
    running: Arc<AtomicBool>,
    progress: Arc<std::sync::Mutex<Option<f32>>>,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    version: String,
    started_at: u64,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Idle,
    Updating,
    /// Installed beside the running version, waiting for a restart.
    Ready,
    Failed,
}

#[derive(Serialize)]
pub struct View {
    version: &'static str,
    supported: bool,
    beta: bool,
    channel: Channel,
    dev: bool,
    revoked: bool,
    available: Option<String>,
    unreachable: bool,
    state: State,
    target: Option<String>,
    detail: Option<String>,
    progress: Option<f32>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn supported(flavor: Flavor) -> bool {
    env::var_os("INVOCATION_ID").is_some()
        && Path::new("/run/systemd/system").exists()
        && env::current_exe().is_ok_and(|exe| exe.to_string_lossy().starts_with(INNOS))
        && (flavor == Flavor::Server || image_update::supported())
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Ga,
    Beta,
    Dev,
}

impl Channel {
    pub fn betas(self) -> bool {
        self != Channel::Ga
    }

    pub fn segment(self) -> &'static str {
        match self {
            Channel::Ga => "",
            Channel::Beta => "beta",
            Channel::Dev => "dev",
        }
    }
}

pub fn dev_build() -> bool {
    Version::parse(VERSION).is_some_and(|version| version.is_dev())
}

pub fn channel(data_dir: &Path) -> Channel {
    let dir = data_dir.join("update");
    match fs::read_to_string(dir.join("channel"))
        .as_deref()
        .map(str::trim)
    {
        Ok("beta") => Channel::Beta,
        Ok("dev") if dev_build() => Channel::Dev,
        Ok("dev") => Channel::Beta,
        Ok(_) => Channel::Ga,
        Err(_) if dir.join("beta").exists() => Channel::Beta,
        Err(_) => Channel::Ga,
    }
}

fn newest(versions: &[Version], channel: Channel) -> Option<&Version> {
    let current = Version::parse(VERSION)?;
    if channel == Channel::Dev {
        return None;
    }
    versions
        .iter()
        .filter(|version| channel.betas() || !version.is_beta())
        .find(|version| **version > current)
}

impl Updater {
    pub fn new(data_dir: &Path, flavor: Flavor) -> Self {
        Self {
            data_dir: data_dir.to_owned(),
            dir: data_dir.join("update"),
            flavor,
            releases: Mutex::default(),
            running: Arc::default(),
            progress: Arc::default(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn beta(&self) -> bool {
        self.channel().betas()
    }

    pub fn channel(&self) -> Channel {
        channel(&self.data_dir)
    }

    pub fn set_channel(&self, channel: Channel) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let name = serde_json::to_value(channel).map_err(AppError::internal)?;
        fs::write(self.path("channel"), name.as_str().unwrap_or("ga"))?;
        remove(&self.path("beta"))?;
        Ok(())
    }

    async fn releases(&self, check: bool) -> Result<Listing, String> {
        let mut cached = self.releases.lock().await;
        if let Some((at, listing)) = &*cached {
            let wait = if check { RECHECK } else { FRESH };
            if at.elapsed() < wait {
                return Ok(listing.clone());
            }
        }
        let listing = release::list(self.flavor, Some(self.data_dir.clone())).await?;
        *cached = Some((Instant::now(), listing.clone()));
        Ok(listing)
    }

    fn clear(&self) -> Result<()> {
        for name in ["pending.json", "exit", "log", "install.sh", "ready"] {
            remove(&self.path(name))?;
        }
        match fs::remove_dir_all(self.path("stage")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn state(&self) -> Result<(State, Option<String>, Option<String>)> {
        let pending = match fs::read(self.path("pending.json")) {
            Ok(data) => serde_json::from_slice::<Pending>(&data).ok(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let Some(pending) = pending else {
            return Ok((State::Idle, None, None));
        };
        if Version::parse(&pending.version) == Version::parse(VERSION) {
            self.clear()?;
            return Ok((State::Idle, None, None));
        }
        let finished = self.path("exit").exists();
        if self.flavor == Flavor::Desktop {
            return Ok(self.image_state(pending.version, finished));
        }
        if !finished && now().saturating_sub(pending.started_at) < GIVE_UP {
            return Ok((State::Updating, Some(pending.version), None));
        }
        Ok((State::Failed, Some(pending.version), self.logged_error()))
    }

    fn logged_error(&self) -> Option<String> {
        let log = fs::read_to_string(self.path("log")).unwrap_or_default();
        log.lines()
            .rev()
            .find_map(|line| line.strip_prefix("error: "))
            .map(str::to_owned)
    }

    fn image_state(
        &self,
        target: String,
        finished: bool,
    ) -> (State, Option<String>, Option<String>) {
        if !finished {
            return match self.running.load(Ordering::SeqCst) {
                true => (State::Updating, Some(target), None),
                false => (
                    State::Failed,
                    Some(target),
                    Some("it stopped when innaticalOS restarted".into()),
                ),
            };
        }
        match fs::read_to_string(self.path("ready")) {
            Ok(boot) if boot.trim() == image_update::boot_id() => {
                (State::Ready, Some(target), None)
            }
            Ok(_) => (
                State::Failed,
                Some(target),
                Some("it didn't start, so this computer went back to the version it had".into()),
            ),
            Err(_) => (State::Failed, Some(target), self.logged_error()),
        }
    }

    pub async fn view(&self, check: bool) -> Result<View> {
        let beta = self.beta();
        let (state, target, detail) = self.state()?;
        let supported = supported(self.flavor);
        let releases = if supported {
            self.releases(check).await.map(Some)
        } else {
            Ok(None)
        };
        let listing = releases.as_ref().ok().and_then(Option::as_ref);
        if let Err(error) = &releases {
            tracing::warn!(%error, "checking for updates");
        }
        Ok(View {
            version: VERSION,
            supported,
            beta,
            channel: self.channel(),
            dev: dev_build(),
            revoked: Version::parse(VERSION)
                .is_some_and(|current| listing.is_some_and(|listing| listing.revoked(&current))),
            available: listing
                .filter(|_| state == State::Idle || state == State::Failed)
                .and_then(|listing| {
                    newest(&listing.versions(true), self.channel()).map(ToString::to_string)
                }),
            unreachable: releases.is_err(),
            progress: (state == State::Updating)
                .then(|| *self.progress.lock().unwrap_or_else(|e| e.into_inner()))
                .flatten(),
            state,
            target,
            detail,
        })
    }

    /// The version as it's listed, even if this server already has it.
    pub async fn offered(&self, wanted: &str) -> Result<String> {
        let listing = self.releases(false).await.map_err(|error| {
            tracing::warn!(%error, "looking up a version");
            AppError::Api(StatusCode::BAD_GATEWAY, "releases_unavailable")
        })?;
        listing
            .versions(true)
            .into_iter()
            .find(|version| Version::parse(wanted).as_ref() == Some(version))
            .map(|version| version.to_string())
            .ok_or(AppError::Api(StatusCode::BAD_REQUEST, "invalid_version"))
    }

    pub fn dismiss(&self) -> Result<()> {
        if self.state()?.0 == State::Failed {
            self.clear()?;
        }
        Ok(())
    }

    pub async fn start(&self, wanted: &str) -> Result<()> {
        if !supported(self.flavor) {
            return Err(AppError::Api(StatusCode::CONFLICT, "update_unsupported"));
        }
        if matches!(self.state()?.0, State::Updating | State::Ready) {
            return Err(AppError::Api(StatusCode::CONFLICT, "update_running"));
        }
        let unavailable = |error: String| {
            tracing::warn!(%error, "starting an update");
            AppError::Api(StatusCode::BAD_GATEWAY, "releases_unavailable")
        };
        let current = Version::parse(VERSION);
        let version = self
            .releases(false)
            .await
            .map_err(unavailable)?
            .versions(true)
            .into_iter()
            .find(|version| Version::parse(wanted).as_ref() == Some(version))
            .filter(|version| current.as_ref().is_none_or(|current| version > current))
            .ok_or(AppError::Api(StatusCode::BAD_REQUEST, "invalid_version"))?;
        if self.flavor == Flavor::Desktop {
            return self.start_image(version);
        }
        let installer = release::installer(self.flavor, &version, Some(self.data_dir.clone()))
            .await
            .map_err(unavailable)?;

        self.clear()?;
        fs::create_dir_all(&self.dir)?;
        let script = self.path("install.sh");
        fs::write(&script, installer)?;
        let pending = Pending {
            version: version.to_string(),
            started_at: now(),
        };
        fs::write(
            self.path("pending.json"),
            serde_json::to_vec(&pending).map_err(AppError::internal)?,
        )?;
        let output = Command::new("systemd-run")
            .args(["--unit", "innos-update", "--collect", "--quiet", "--"])
            .args(["sh", "-c", RUN, "innos-update"])
            .arg(&script)
            .arg(self.path("log"))
            .arg(self.path("exit"))
            .stdin(Stdio::null())
            .output()
            .await;
        match output {
            Ok(output) if output.status.success() => {
                tracing::info!(%version, "updating");
                Ok(())
            }
            Ok(output) => {
                self.clear()?;
                let error = String::from_utf8_lossy(&output.stderr);
                if error.contains("already") {
                    return Err(AppError::Api(StatusCode::CONFLICT, "update_running"));
                }
                Err(AppError::Internal(format!("systemd-run: {}", error.trim())))
            }
            Err(error) => {
                self.clear()?;
                Err(AppError::internal(error))
            }
        }
    }
}

impl Updater {
    fn start_image(&self, version: Version) -> Result<()> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Err(AppError::Api(StatusCode::CONFLICT, "update_running"));
        }
        let started = (|| {
            self.clear()?;
            fs::create_dir_all(&self.dir)?;
            let pending = Pending {
                version: version.to_string(),
                started_at: now(),
            };
            fs::write(
                self.path("pending.json"),
                serde_json::to_vec(&pending).map_err(AppError::internal)?,
            )?;
            Ok::<_, AppError>(())
        })();
        if let Err(error) = started {
            self.running.store(false, Ordering::SeqCst);
            return Err(error);
        }
        *self.progress.lock().unwrap_or_else(|e| e.into_inner()) = Some(0.0);
        let dir = self.dir.clone();
        let data_dir = self.data_dir.clone();
        let running = self.running.clone();
        let progress = self.progress.clone();
        tracing::info!(%version, "updating the image");
        tokio::spawn(async move {
            let job_dir = dir.clone();
            let shown = progress.clone();
            let done = ship::blocking(move || {
                let updater = ship::Project::Desktop.updater("stable", Some(&data_dir))?;
                let index = updater
                    .releases()
                    .map_err(|e| format!("couldn't read the list of releases: {e}"))?;
                let wanted = innship_update::Version::parse(&version.to_string())
                    .ok_or_else(|| format!("{version} isn't a version"))?;
                let release = index
                    .get(&wanted)
                    .map(|listed| listed.release.clone())
                    .ok_or_else(|| format!("there's no release {version}"))?;
                let stage = job_dir.join("stage");
                let mut told = -1;
                image_update::stage(
                    &updater,
                    &release,
                    &stage,
                    &job_dir.join("hashes.json"),
                    &mut |part| {
                        *shown.lock().unwrap_or_else(|e| e.into_inner()) = Some(part);
                        let step = (part * 50.0) as i32;
                        if step != told {
                            told = step;
                            crate::changes::emit(&["update"]);
                        }
                    },
                )?;
                *shown.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let installed = image_update::install(&stage);
                let _ = fs::remove_dir_all(&stage);
                installed
            })
            .await;
            let (log, code) = match done {
                Ok(text) => {
                    let _ = fs::write(dir.join("ready"), image_update::boot_id());
                    (text, 0)
                }
                Err(error) => {
                    tracing::warn!(%error, "updating the image");
                    (format!("error: {error}\n"), 1)
                }
            };
            let _ = fs::write(dir.join("log"), log);
            let _ = fs::write(dir.join("exit"), format!("{code}\n"));
            *progress.lock().unwrap_or_else(|e| e.into_inner()) = None;
            running.store(false, Ordering::SeqCst);
            crate::changes::emit(&["update", "system"]);
        });
        Ok(())
    }
}

const RUN: &str = r#"sh "$1" --connect >"$2" 2>&1; echo $? >"$3.part" && mv "$3.part" "$3""#;

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn updater() -> (Updater, PathBuf) {
        let dir = env::temp_dir().join(format!("innos-update-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("update")).unwrap();
        (
            Updater::new(&dir, Flavor::Server),
            dir,
        )
    }

    fn pend(updater: &Updater, version: &str, started_at: u64) {
        let pending = Pending {
            version: version.into(),
            started_at,
        };
        fs::write(
            updater.path("pending.json"),
            serde_json::to_vec(&pending).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn works_out_how_an_update_went() {
        let (updater, dir) = updater();
        assert_eq!(updater.state().unwrap().0, State::Idle);

        pend(&updater, "99.0.0", now());
        assert_eq!(
            updater.state().unwrap(),
            (State::Updating, Some("99.0.0".into()), None)
        );

        fs::write(
            updater.path("log"),
            "Installing innaticalOS\nerror: the new version didn't start\n",
        )
        .unwrap();
        fs::write(updater.path("exit"), "1\n").unwrap();
        assert_eq!(
            updater.state().unwrap(),
            (
                State::Failed,
                Some("99.0.0".into()),
                Some("the new version didn't start".into())
            )
        );
        updater.dismiss().unwrap();
        assert_eq!(updater.state().unwrap().0, State::Idle);

        pend(&updater, "99.0.0", now() - GIVE_UP - 1);
        assert_eq!(updater.state().unwrap().0, State::Failed);

        pend(&updater, VERSION, now());
        assert_eq!(updater.state().unwrap().0, State::Idle);
        assert!(!updater.path("pending.json").exists());

        assert_eq!(updater.channel(), Channel::Ga);
        fs::write(updater.path("beta"), b"").unwrap();
        assert_eq!(updater.channel(), Channel::Beta);
        updater.set_channel(Channel::Dev).unwrap();
        let dev = if dev_build() {
            Channel::Dev
        } else {
            Channel::Beta
        };
        assert_eq!(updater.channel(), dev);
        assert!(updater.beta() && !updater.path("beta").exists());
        updater.set_channel(Channel::Ga).unwrap();
        assert!(!updater.beta());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn offers_only_newer_versions_on_the_channel() {
        let current = Version::parse(VERSION).unwrap().to_string();
        let versions: Vec<_> = ["999.0.0-beta.1", "998.0.0", &current, "0.0.1"]
            .into_iter()
            .map(|v| Version::parse(v).unwrap())
            .collect();
        assert_eq!(
            newest(&versions, Channel::Ga).unwrap().to_string(),
            "998.0.0"
        );
        assert_eq!(
            newest(&versions, Channel::Beta).unwrap().to_string(),
            "999.0.0-beta.1"
        );
        assert_eq!(newest(&versions[2..], Channel::Beta), None);
        assert_eq!(newest(&versions, Channel::Dev), None);
    }
}
