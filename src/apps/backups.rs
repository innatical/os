use std::{
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    process::Stdio,
};

use serde::Deserialize;

use super::*;
use crate::store::Schedule;

const HELPER: &str =
    "busybox:1.38.0@sha256:a46257e06c82ad85242d0d38077d0a52d9896389ca60a1a59d3463db586e5fa4";
const VOLUME_LABEL: &str = "com.docker.compose.volume";
const META: &str = "backup.json";
const PARTIAL: &str = ".partial";
const COPY_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Manual,
    Daily,
    BeforeUpdate,
    BeforeRestore,
}

impl Kind {
    fn keep(self) -> usize {
        match self {
            Kind::Manual => 5,
            Kind::Daily => 7,
            Kind::BeforeUpdate => 3,
            Kind::BeforeRestore => 2,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SavedInstall {
    version: String,
    port: u16,
    secrets: String,
    settings: String,
}

#[derive(Serialize, Deserialize)]
struct SavedAccess {
    port: Option<u16>,
    public: bool,
    local: bool,
}

#[derive(Serialize, Deserialize)]
struct Volume {
    name: String,
    key: String,
}

#[derive(Serialize, Deserialize)]
struct Meta {
    app: String,
    kind: Kind,
    created_at: u64,
    compose: String,
    install: Option<SavedInstall>,
    access: SavedAccess,
    volumes: Vec<Volume>,
}

#[derive(Serialize)]
pub struct Backup {
    id: String,
    app: String,
    kind: Kind,
    created_at: u64,
    version: Option<String>,
    size: u64,
}

fn valid_id(id: &str) -> bool {
    (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn space_at(path: &Path) -> Option<u64> {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(sysinfo::Disk::available_space)
}

async fn private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path).await?;
    fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).await
}

async fn folder_size(path: &Path) -> u64 {
    let mut total = 0;
    if let Ok(mut entries) = fs::read_dir(path).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if let Ok(meta) = entry.metadata().await {
                total += meta.len();
            }
        }
    }
    total
}

impl Apps {
    fn backups_dir(&self) -> PathBuf {
        self.dir.with_file_name("backups")
    }

    fn helper(&self, volume: &str, read_only: bool, args: &[&str]) -> Command {
        let mount = format!("{volume}:/data{}", if read_only { ":ro" } else { "" });
        let mut command = Command::new(&self.program);
        command
            .args([
                "run",
                "--rm",
                "-i",
                "--network",
                "none",
                "-v",
                &mount,
                HELPER,
            ])
            .args(args);
        self.run(command)
    }

    async fn run_helper(mut command: Command) -> Result<Vec<u8>> {
        let output = timeout(COPY_TIMEOUT, command.output())
            .await
            .map_err(|_| AppError::Compose("copying the app's data timed out".into()))??;
        if !output.status.success() {
            return Err(AppError::Compose(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ));
        }
        Ok(output.stdout)
    }

    async fn stream_helper(mut command: Command) -> Result<()> {
        use tokio::io::AsyncReadExt;
        command.stderr(Stdio::piped());
        let work = async {
            let mut child = command.spawn()?;
            let mut problem = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                stderr.read_to_string(&mut problem).await?;
            }
            let status = child.wait().await?;
            if status.success() {
                Ok(())
            } else {
                Err(AppError::Compose(problem.trim().to_owned()))
            }
        };
        timeout(COPY_TIMEOUT, work)
            .await
            .map_err(|_| AppError::Compose("copying the app's data timed out".into()))?
    }

    async fn volumes(&self, name: &str) -> Result<Vec<Volume>> {
        let mut command = Command::new(&self.program);
        command.args([
            "volume",
            "ls",
            "--filter",
            &format!("label={PROJECT_LABEL}={PREFIX}{name}"),
            "--format",
            &format!("{{{{.Name}}}}\t{{{{.Label \"{VOLUME_LABEL}\"}}}}"),
        ]);
        let out = Self::run_helper(self.run(command)).await?;
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|line| {
                let (name, key) = line.trim().split_once('\t')?;
                let plain = |s: &str| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                        && !s.starts_with('.')
                };
                if !plain(name) || !plain(key) {
                    return None;
                }
                Some(Volume {
                    name: name.to_owned(),
                    key: key.to_owned(),
                })
            })
            .collect())
    }

    async fn volume_size(&self, volume: &str) -> Result<u64> {
        let out = Self::run_helper(self.helper(volume, true, &["du", "-sk", "/data"])).await?;
        Ok(String::from_utf8_lossy(&out)
            .split_whitespace()
            .next()
            .and_then(|kb| kb.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024)
    }

    async fn read_meta(&self, name: &str, id: &str) -> Result<(PathBuf, Meta)> {
        self.app_dir(name)?;
        if !valid_id(id) {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "backup_not_found"));
        }
        let dir = self.backups_dir().join(name).join(id);
        let text = fs::read_to_string(dir.join(META))
            .await
            .map_err(|_| AppError::Api(StatusCode::NOT_FOUND, "backup_not_found"))?;
        let meta: Meta = serde_json::from_str(&text).map_err(AppError::internal)?;
        Ok((dir, meta))
    }

    pub async fn backups(&self) -> Result<Vec<Backup>> {
        let mut found = Vec::new();
        let Ok(mut apps) = fs::read_dir(self.backups_dir()).await else {
            return Ok(found);
        };
        while let Some(app) = apps.next_entry().await? {
            let name = app.file_name().to_string_lossy().into_owned();
            if !valid_name(&name) {
                continue;
            }
            let mut entries = fs::read_dir(app.path()).await?;
            while let Some(entry) = entries.next_entry().await? {
                let id = entry.file_name().to_string_lossy().into_owned();
                let Ok((dir, meta)) = self.read_meta(&name, &id).await else {
                    continue;
                };
                found.push(Backup {
                    id,
                    app: name.clone(),
                    kind: meta.kind,
                    created_at: meta.created_at,
                    version: meta.install.map(|i| template::tag(&i.version).to_owned()),
                    size: folder_size(&dir).await,
                });
            }
        }
        found.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(found)
    }

    pub async fn back_up(&self, job: Running, name: &str, kind: Kind) -> Result<()> {
        let result = async {
            let _guard = self.lock(name).await;
            let dir = self.installed(name).await?;
            let compose = fs::read_to_string(dir.join(COMPOSE_FILE)).await?;
            self.back_up_locked(&job, name, &compose, kind, false)
                .await
                .map(drop)
        }
        .await;
        job.finish(&result);
        result
    }

    pub(super) async fn back_up_locked(
        &self,
        job: &Running,
        name: &str,
        compose: &str,
        kind: Kind,
        keep_stopped: bool,
    ) -> Result<bool> {
        let volumes = self.volumes(name).await?;
        let mut needed = 0;
        for volume in &volumes {
            needed += self.volume_size(&volume.name).await?;
        }
        let root = self.backups_dir();
        private_dir(&root.join(name)).await?;
        if space_at(&root).is_some_and(|free| free < needed + MIN_FREE) {
            return Err(AppError::Api(StatusCode::INSUFFICIENT_STORAGE, "low_disk"));
        }
        let running = self
            .list()
            .await?
            .iter()
            .any(|a| a.name == name && a.is_up());
        job.step("backing_up");
        if running {
            self.compose(name, &["stop"]).await?;
        }
        let saved = self.write_backup(name, compose, kind, volumes).await;
        if running && (saved.is_err() || !keep_stopped) {
            self.compose(name, &["start"]).await?;
        }
        saved?;
        self.prune(name, kind).await?;
        Ok(running)
    }

    async fn write_backup(
        &self,
        name: &str,
        compose: &str,
        kind: Kind,
        volumes: Vec<Volume>,
    ) -> Result<()> {
        let created_at = now_ms();
        let folder = self.backups_dir().join(name);
        let done = folder.join(created_at.to_string());
        let partial = folder.join(format!("{created_at}{PARTIAL}"));
        private_dir(&partial).await?;
        let written = async {
            for volume in &volumes {
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(partial.join(format!("{}.tar.gz", volume.key)))?;
                let mut command = self.helper(
                    &volume.name,
                    true,
                    &["tar", "-czf", "-", "-C", "/data", "."],
                );
                command.stdout(Stdio::from(file));
                Self::stream_helper(command).await?;
            }
            let install = self
                .store
                .installs()
                .await?
                .into_iter()
                .find(|i| i.name == name);
            let access = self.access(name).await?;
            let meta = Meta {
                app: name.to_owned(),
                kind,
                created_at,
                compose: compose.to_owned(),
                install: install.map(|i| SavedInstall {
                    version: i.version,
                    port: i.port,
                    secrets: i.secrets,
                    settings: i.settings,
                }),
                access: SavedAccess {
                    port: access.port,
                    public: access.public,
                    local: access.local,
                },
                volumes,
            };
            let text = serde_json::to_string_pretty(&meta).map_err(AppError::internal)?;
            write_private(&partial.join(META), &text).await?;
            fs::rename(&partial, &done).await?;
            Ok(())
        }
        .await;
        if written.is_err() {
            let _ = fs::remove_dir_all(&partial).await;
        }
        written
    }

    async fn prune(&self, name: &str, kind: Kind) -> Result<()> {
        let same: Vec<_> = self
            .backups()
            .await?
            .into_iter()
            .filter(|b| b.app == name && b.kind == kind)
            .collect();
        for old in same.into_iter().skip(kind.keep()) {
            fs::remove_dir_all(self.backups_dir().join(name).join(&old.id)).await?;
        }
        Ok(())
    }

    pub async fn delete_backup(&self, name: &str, id: &str) -> Result<()> {
        let (dir, _) = self.read_meta(name, id).await?;
        fs::remove_dir_all(dir).await?;
        Ok(())
    }

    pub(super) async fn forget_backups(&self, name: &str) -> Result<()> {
        let dir = self.backups_dir().join(name);
        if fs::try_exists(&dir).await? {
            fs::remove_dir_all(dir).await?;
        }
        Ok(())
    }

    pub async fn clean_partial_backups(&self) {
        let Ok(mut apps) = fs::read_dir(self.backups_dir()).await else {
            return;
        };
        while let Ok(Some(app)) = apps.next_entry().await {
            let Ok(mut entries) = fs::read_dir(app.path()).await else {
                continue;
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                if entry.file_name().to_string_lossy().ends_with(PARTIAL) {
                    let _ = fs::remove_dir_all(entry.path()).await;
                }
            }
        }
    }

    pub async fn restore_backup(&self, job: Running, name: &str, id: &str) -> Result<()> {
        let result = self.restore_backup_now(&job, name, id).await;
        job.finish(&result);
        result
    }

    async fn restore_backup_now(&self, job: &Running, name: &str, id: &str) -> Result<()> {
        let _guard = self.lock(name).await;
        let (folder, meta) = self.read_meta(name, id).await?;
        let dir = self.app_dir(name)?;
        let installed = fs::try_exists(dir.join(COMPOSE_FILE)).await?;
        let running = if installed {
            let compose = fs::read_to_string(dir.join(COMPOSE_FILE)).await?;
            self.back_up_locked(job, name, &compose, Kind::BeforeRestore, true)
                .await?
        } else {
            true
        };
        job.step("restoring_backup");
        if installed {
            fs::remove_file(dir.join(COMPOSE_FILE)).await?;
        } else {
            fs::create_dir_all(&dir).await?;
            self.store
                .set_app_access(&AppAccess {
                    name: name.to_owned(),
                    port: meta.access.port,
                    public: meta.access.public,
                    local: meta.access.local,
                })
                .await?;
        }
        write_private(&dir.join(COMPOSE_FILE), &meta.compose).await?;
        if let Some(install) = &meta.install {
            self.store
                .save_install(&Install {
                    name: name.to_owned(),
                    version: install.version.clone(),
                    port: install.port,
                    secrets: install.secrets.clone(),
                    settings: install.settings.clone(),
                })
                .await?;
        }
        for volume in &meta.volumes {
            let mut create = Command::new(&self.program);
            create.args([
                "volume",
                "create",
                "--label",
                &format!("{PROJECT_LABEL}={PREFIX}{name}"),
                "--label",
                &format!("{VOLUME_LABEL}={}", volume.key),
                &volume.name,
            ]);
            Self::run_helper(self.run(create)).await?;
            let file = std::fs::File::open(folder.join(format!("{}.tar.gz", volume.key)))?;
            let mut command = self.helper(
                &volume.name,
                false,
                &[
                    "sh",
                    "-c",
                    "rm -rf /data/..?* /data/.[!.]* /data/* && tar -xzf - -C /data",
                ],
            );
            command.stdin(Stdio::from(file)).stdout(Stdio::null());
            Self::stream_helper(command).await?;
        }
        self.match_mode(name, &dir).await?;
        if running {
            job.step("starting");
            self.compose(name, &["up", "--detach", "--remove-orphans"])
                .await?;
            self.settle(job, name).await?;
        }
        Ok(())
    }

    pub async fn backup_schedule(&self) -> Result<Schedule> {
        self.store.backup_schedule().await
    }

    pub async fn set_backup_schedule(&self, schedule: Schedule) -> Result<()> {
        self.store.set_backup_schedule(schedule).await
    }

    pub async fn keep_backed_up(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(5 * 60)).await;
            if let Err(error) = self.daily_backups().await {
                tracing::warn!(%error, "daily backups");
            }
        }
    }

    async fn daily_backups(&self) -> Result<()> {
        let schedule = self.store.backup_schedule().await?;
        let hour = (now_ms() / 1000 / 3600 % 24) as u8;
        if !schedule.enabled || hour != schedule.hour {
            return Ok(());
        }
        let backups = self.backups().await?;
        let recent = now_ms().saturating_sub(20 * 60 * 60 * 1000);
        for app in self.list().await? {
            let done = backups
                .iter()
                .any(|b| b.app == app.name && b.kind == Kind::Daily && b.created_at > recent);
            if done {
                continue;
            }
            let Ok(job) = self.jobs.start(&app.name, "backup") else {
                continue;
            };
            if let Err(error) = self.back_up(job, &app.name, Kind::Daily).await {
                tracing::warn!(%error, app = app.name, "daily backup");
            }
        }
        Ok(())
    }
}
