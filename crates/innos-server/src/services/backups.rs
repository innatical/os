use std::{os::unix::fs::PermissionsExt, process::Stdio};

use serde::Deserialize;

use super::policy::Policy;
use super::*;
use crate::offsite::Remote;
use crate::services::policies::Policies as _;

mod offsite;

use crate::store::Schedule;
pub use offsite::RemoteBackup;

pub(super) const HELPER: &str =
    "busybox:1.38.0@sha256:a46257e06c82ad85242d0d38077d0a52d9896389ca60a1a59d3463db586e5fa4";
const VOLUME_LABEL: &str = "com.docker.compose.volume";
const META: &str = "backup.json";
const PARTIAL: &str = ".partial";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Manual,
    #[serde(rename = "daily")]
    Scheduled,
    BeforeUpdate,
    BeforeRestore,
}

impl Kind {
    fn keep(self) -> usize {
        match self {
            Kind::Manual => 5,
            Kind::Scheduled => usize::MAX,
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
    #[serde(default)]
    embed: bool,
    #[serde(default)]
    screen: Option<Screen>,
}

#[derive(Serialize, Deserialize)]
struct Volume {
    name: String,
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<String>,
}

impl Volume {
    fn is_folder(&self) -> bool {
        self.name.starts_with('/')
    }

    fn inside(&self) -> String {
        self.file.as_ref().map_or(".".into(), |file| format!("./{file}"))
    }
}

#[derive(Serialize, Deserialize)]
struct Meta {
    service: String,
    kind: Kind,
    created_at: u64,
    compose: String,
    install: Option<SavedInstall>,
    access: SavedAccess,
    volumes: Vec<Volume>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    chunks: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deployed: Option<crate::store::DeployedService>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct Backup {
    id: String,
    service: String,
    kind: Kind,
    created_at: u64,
    version: Option<String>,
    size: u64,
}

/// Backups that were already measured, by folder, with when their description was written.
pub(super) type Measured = HashMap<PathBuf, (std::time::SystemTime, Backup)>;

impl Backup {
    pub fn service(&self) -> &str {
        &self.service
    }
}

fn own_folders(config: &serde_json::Value, roots: &[PathBuf]) -> Vec<Volume> {
    let roots: Vec<PathBuf> = roots.iter().filter_map(|r| std::fs::canonicalize(r).ok()).collect();
    let mut sources: Vec<(PathBuf, PathBuf)> = config["services"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, part)| part["volumes"].as_array())
        .flatten()
        .filter(|mount| mount["type"] == "bind")
        .filter_map(|mount| mount["source"].as_str())
        .filter(|source| !source.contains(':'))
        .filter_map(|source| Some((std::fs::canonicalize(source).ok()?, PathBuf::from(source))))
        .filter(|(real, _)| roots.iter().any(|root| real.starts_with(root) && real != root))
        .filter(|(real, _)| real.is_dir() || real.is_file())
        .collect();
    sources.sort();
    let mut kept: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (real, source) in sources {
        if !kept.iter().any(|(outer, _)| real.starts_with(outer)) {
            kept.push((real, source));
        }
    }
    kept.into_iter()
        .filter_map(|(real, source)| {
            let key = source
                .to_string_lossy()
                .bytes()
                .map(|b| if b.is_ascii_alphanumeric() || b"_-".contains(&b) { b as char } else { '.' })
                .collect::<String>();
            let (place, file) = match real.is_file() {
                true => (source.parent()?, Some(source.file_name()?.to_str()?.to_owned())),
                false => (source.as_path(), None),
            };
            Some(Volume {
                name: place.to_str()?.to_owned(),
                key: format!("folder{key}"),
                file,
            })
        })
        .collect()
}

fn own_volumes(listed: &str, project: &str, config: &serde_json::Value) -> Vec<Volume> {
    let declared: BTreeMap<&str, &str> = config["volumes"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, volume)| Some((volume["name"].as_str()?, key.as_str())))
        .collect();
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            && !s.starts_with('.')
    };
    listed
        .lines()
        .filter_map(|line| {
            let mut parts = line.trim_end().split('\t');
            let name = parts.next()?;
            let labelled = parts.next() == Some(project);
            let label = parts.next().filter(|_| labelled);
            let key = declared.get(name).copied().or(label)?;
            (plain(name) && plain(key)).then(|| Volume {
                name: name.to_owned(),
                key: key.to_owned(),
                file: None,
            })
        })
        .collect()
}

/// Leaves out volumes the service used before, like a disk that has moved on or the volume its data was copied from.
fn in_use(volumes: &mut Vec<Volume>, config: &serde_json::Value) {
    volumes.retain(|volume| match config["volumes"][&volume.key]["name"].as_str() {
        Some(now) => now == volume.name,
        None => !crate::deploy::disks::is_disk(&volume.name),
    });
}

fn valid_id(id: &str) -> bool {
    (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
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

impl Services {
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

    pub(super) async fn run_helper(mut command: Command) -> Result<Vec<u8>> {
        let output = timeout(COPY_TIMEOUT, command.output())
            .await
            .map_err(|_| crate::failed::compose("copying the service's data timed out".into()))??;
        if !output.status.success() {
            return Err(crate::failed::compose(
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
                Err(crate::failed::compose(problem.trim().to_owned()))
            }
        };
        timeout(COPY_TIMEOUT, work)
            .await
            .map_err(|_| crate::failed::compose("copying the service's data timed out".into()))?
    }

    pub(super) async fn data_volume(&self, name: &str) -> Result<String> {
        let data = self.volumes(name).await?.into_iter().find(|v| v.key == "data");
        data.map(|v| v.name)
            .ok_or_else(|| crate::failed::compose("the database has no data volume".into()))
    }

    async fn volumes(&self, name: &str) -> Result<Vec<Volume>> {
        let config = self.config(name).await?;
        let mut found = self.volumes_ever(name, &config).await?;
        in_use(&mut found, &config);
        let mut roots = vec![self.service_dir(name)?];
        roots.extend(self.imported_from(name).await.map(PathBuf::from));
        found.extend(own_folders(&config, &roots));
        Ok(found)
    }

    async fn volumes_ever(&self, name: &str, config: &serde_json::Value) -> Result<Vec<Volume>> {
        let mut command = Command::new(&self.program);
        command.args([
            "volume",
            "ls",
            "--format",
            &format!(
                "{{{{.Name}}}}\t{{{{.Label \"{PROJECT_LABEL}\"}}}}\t{{{{.Label \"{VOLUME_LABEL}\"}}}}"
            ),
        ]);
        let out = Self::run_helper(self.run(command)).await?;
        let mut found = own_volumes(
            &String::from_utf8_lossy(&out),
            &format!("{PREFIX}{name}"),
            config,
        );
        found.retain(|volume| !together::is_scratch(name, &volume.key) && !crate::deploy::shared::is_shared(&volume.name));
        Ok(found)
    }

    async fn imported_from(&self, name: &str) -> Option<String> {
        let path = self.service_dir(name).ok()?.join(FOLDER_FILE);
        fs::read_to_string(path).await.ok()
    }

    pub(super) async fn volumes_to_delete(&self, name: &str) -> Vec<String> {
        let Ok(config) = self.config(name).await else {
            return Vec::new();
        };
        let Ok(volumes) = self.volumes_ever(name, &config).await else {
            return Vec::new();
        };
        volumes
            .into_iter()
            .filter(|v| config["volumes"][&v.key]["external"] != true)
            .map(|v| v.name)
            .collect()
    }

    async fn volume_size(&self, volume: &Volume) -> Result<u64> {
        let out = Self::run_helper(self.helper(&volume.name, true, &["du", "-sk", &format!("/data/{}", volume.inside())])).await?;
        Ok(String::from_utf8_lossy(&out)
            .split_whitespace()
            .next()
            .and_then(|kb| kb.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024)
    }

    async fn read_meta(&self, name: &str, id: &str) -> Result<(PathBuf, Meta)> {
        self.service_dir(name)?;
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

    pub async fn latest_backups(&self) -> Result<BTreeMap<String, u64>> {
        let mut latest = BTreeMap::new();
        let Ok(mut services) = fs::read_dir(self.backups_dir()).await else {
            return Ok(latest);
        };
        while let Some(service) = services.next_entry().await? {
            let name = service.file_name().to_string_lossy().into_owned();
            if !valid_name(&name) {
                continue;
            }
            let mut entries = fs::read_dir(service.path()).await?;
            while let Some(entry) = entries.next_entry().await? {
                let id = entry.file_name().to_string_lossy().into_owned();
                let Some(at) = id.parse::<u64>().ok().filter(|_| valid_id(&id)) else {
                    continue;
                };
                if !fs::try_exists(entry.path().join(META)).await.unwrap_or(false) {
                    continue;
                }
                let newest = latest.entry(name.clone()).or_insert(at);
                *newest = (*newest).max(at);
            }
        }
        Ok(latest)
    }

    pub async fn backups(&self) -> Result<Vec<Backup>> {
        let mut found = Vec::new();
        let Ok(mut services) = fs::read_dir(self.backups_dir()).await else {
            return Ok(found);
        };
        let known = self.measured.lock().unwrap().clone();
        let mut measured = Measured::new();
        while let Some(service) = services.next_entry().await? {
            let name = service.file_name().to_string_lossy().into_owned();
            if !valid_name(&name) {
                continue;
            }
            let mut entries = fs::read_dir(service.path()).await?;
            while let Some(entry) = entries.next_entry().await? {
                let path = entry.path();
                let Ok(written) = fs::metadata(path.join(META)).await.and_then(|meta| meta.modified()) else {
                    continue;
                };
                if let Some((at, backup)) = known.get(&path)
                    && *at == written
                {
                    found.push(backup.clone());
                    measured.insert(path, (written, backup.clone()));
                    continue;
                }
                let id = entry.file_name().to_string_lossy().into_owned();
                let Ok((dir, meta)) = self.read_meta(&name, &id).await else {
                    continue;
                };
                let (chunks, all) = self.chunks.size(&meta.chunks.values().flatten().collect()).await?;
                let backup = Backup {
                    id,
                    service: name.clone(),
                    kind: meta.kind,
                    created_at: meta.created_at,
                    version: meta.install.map(|i| template::tag(&i.version).to_owned()),
                    size: folder_size(&dir).await + chunks,
                };
                if all {
                    measured.insert(path, (written, backup.clone()));
                }
                found.push(backup);
            }
        }
        *self.measured.lock().unwrap() = measured;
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
        if result.is_ok()
            && let Err(error) = self.alerts.resolve(&format!("backup:{name}")).await
        {
            tracing::warn!(%error, "resolving a backup alert");
        }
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
            needed += self.volume_size(volume).await?;
        }
        let root = self.backups_dir();
        private_dir(&root.join(name)).await?;
        if crate::space::at(&root).is_some_and(|space| space.free < needed + MIN_FREE) {
            return Err(AppError::Api(StatusCode::INSUFFICIENT_STORAGE, "low_disk"));
        }
        let running = self
            .list()
            .await?
            .iter()
            .any(|a| a.name == name && a.is_up());
        job.step("backing_up");
        if running
            && !keep_stopped
            && let Some(database) = self.database(name).await
        {
            self.write_database_backup(name, compose, kind, &database, volumes)
                .await?;
            self.prune(name, kind).await?;
            return Ok(true);
        }
        let pauses = running && !keep_stopped && !volumes.is_empty();
        if pauses {
            self.compose(name, &["pause"]).await?;
        } else if running && keep_stopped {
            self.compose(name, &["stop"]).await?;
        }
        let saved = self.write_backup(name, compose, kind, volumes).await;
        if pauses {
            self.compose(name, &["unpause"]).await?;
        } else if running && keep_stopped && saved.is_err() {
            self.compose(name, &["start"]).await?;
        }
        saved?;
        self.prune(name, kind).await?;
        Ok(running)
    }

    pub(super) async fn saved_lately(&self, name: &str) -> bool {
        let since = now_ms().saturating_sub(6 * 60 * 60 * 1000);
        self.backups().await.is_ok_and(|backups| {
            backups.iter().any(|b| {
                b.service == name && b.kind == Kind::BeforeRestore && b.created_at >= since
            })
        })
    }

    async fn write_database_backup(
        &self,
        name: &str,
        compose: &str,
        kind: Kind,
        database: &crate::databases::Database,
        volumes: Vec<Volume>,
    ) -> Result<()> {
        let scratch = volumes
            .iter()
            .find(|v| v.key == "backup")
            .map(|v| v.name.clone())
            .ok_or_else(|| crate::failed::compose("the database has no backup volume".into()))?;
        let data: Vec<Volume> = volumes.into_iter().filter(|v| v.key == "data").collect();
        let script = database.dump_script();
        self.compose_copy(
            name,
            &["exec", "-T", crate::databases::SERVICE, "sh", "-c", &script],
        )
        .await?;
        let mut saved = self
            .write_backup_from(name, compose, kind, data, Some(&scratch))
            .await;
        if saved.is_ok()
            && let Some(check) = database.check_script()
            && let Err(error) = self.database_exec(name, &check).await
        {
            tracing::warn!(%error, service = name, "a database backup didn't start cleanly");
            saved = Err(crate::failed::compose(
                "the backup was saved, but a test copy of it didn't start, so don't rely on it".into(),
            ));
        }
        let clean = format!("rm -rf {}/now", crate::databases::SCRATCH);
        let _ = self
            .compose(
                name,
                &["exec", "-T", crate::databases::SERVICE, "sh", "-c", &clean],
            )
            .await;
        saved
    }

    async fn write_backup(
        &self,
        name: &str,
        compose: &str,
        kind: Kind,
        volumes: Vec<Volume>,
    ) -> Result<()> {
        self.write_backup_from(name, compose, kind, volumes, None)
            .await
    }

    async fn write_backup_from(
        &self,
        name: &str,
        compose: &str,
        kind: Kind,
        volumes: Vec<Volume>,
        dumped: Option<&str>,
    ) -> Result<()> {
        let created_at = now_ms();
        let folder = self.backups_dir().join(name);
        let done = folder.join(created_at.to_string());
        let partial = folder.join(format!("{created_at}{PARTIAL}"));
        private_dir(&partial).await?;
        let written = async {
            let mut chunks = std::collections::BTreeMap::new();
            for volume in &volumes {
                let command = match dumped {
                    Some(scratch) => {
                        self.helper(scratch, true, &["tar", "-cf", "-", "-C", "/data/now", "."])
                    }
                    None => {
                        let inside = volume.inside();
                        self.helper(&volume.name, true, &["tar", "-cf", "-", "-C", "/data", &inside])
                    }
                };
                chunks.insert(volume.key.clone(), self.chunk_out(command).await?);
            }
            let install = self
                .store
                .installs()
                .await?
                .into_iter()
                .find(|i| i.name == name);
            let access = self.access(name).await?;
            let deployed = self
                .store
                .deployed()
                .await?
                .into_iter()
                .find(|d| d.name == name);
            let identity = match dumped.and(self.database(name).await) {
                Some(database) => self.database_identity(name, &database).await,
                None => None,
            };
            let meta = Meta {
                deployed,
                identity,
                folder: self.imported_from(name).await,
                service: name.to_owned(),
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
                    embed: access.embed,
                    screen: access.screen,
                },
                volumes,
                chunks,
            };
            let text = serde_json::to_string_pretty(&meta).map_err(AppError::internal)?;
            write_private(&partial.join(META), &text).await?;
            self.list_backup(&partial, &done).await?;
            self.backed_up.send_modify(|count| *count += 1);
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
            .filter(|b| b.service == name && b.kind == kind)
            .collect();
        let old: Vec<&Backup> = if kind == Kind::Scheduled {
            let keep = self.policy_for(name).await?.keep;
            let times: Vec<u64> = same.iter().map(|b| b.created_at).collect();
            let kept = super::policy::keep(&times, keep);
            same.iter()
                .filter(|b| !kept.contains(&b.created_at))
                .collect()
        } else {
            same.iter().skip(kind.keep()).collect()
        };
        for old in &old {
            fs::remove_dir_all(self.backups_dir().join(name).join(&old.id)).await?;
        }
        if !old.is_empty() {
            innos::changes::emit(&["backups"]);
        }
        self.collect_chunks().await
    }

    pub async fn policy_for(&self, name: &str) -> Result<Policy> {
        if let Some(policy) = self.store.service_backup_policies().await?.remove(name) {
            return Ok(policy);
        }
        self.store.backup_policy().await
    }

    pub async fn delete_backup(&self, name: &str, id: &str) -> Result<()> {
        let (dir, _) = self.read_meta(name, id).await?;
        fs::remove_dir_all(dir).await?;
        self.collect_chunks().await
    }

    pub(super) async fn forget_backups(&self, name: &str) -> Result<()> {
        let dir = self.backups_dir().join(name);
        if fs::try_exists(&dir).await? {
            fs::remove_dir_all(dir).await?;
        }
        self.collect_chunks().await
    }

    pub async fn clean_partial_backups(&self) {
        let Ok(mut services) = fs::read_dir(self.backups_dir()).await else {
            return;
        };
        while let Ok(Some(service)) = services.next_entry().await {
            let Ok(mut entries) = fs::read_dir(service.path()).await else {
                continue;
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                if entry.file_name().to_string_lossy().ends_with(PARTIAL) {
                    let _ = fs::remove_dir_all(entry.path()).await;
                }
            }
        }
    }

    pub async fn restore_backup(
        &self,
        job: Running,
        name: &str,
        id: &str,
        remote: Option<Remote>,
    ) -> Result<()> {
        let result = self.restore_backup_now(&job, name, id, remote.as_ref()).await;
        job.finish(&result);
        result
    }

    async fn restore_backup_now(
        &self,
        job: &Running,
        name: &str,
        id: &str,
        remote: Option<&Remote>,
    ) -> Result<()> {
        let _guard = self.lock(name).await;
        self.restore_locked(job, name, id, remote, true).await
    }

    async fn restore_locked(
        &self,
        job: &Running,
        name: &str,
        id: &str,
        remote: Option<&Remote>,
        save_first: bool,
    ) -> Result<()> {
        let (folder, mut meta) = self.read_meta(name, id).await?;
        self.whole(&folder).await?;
        let dir = self.service_dir(name)?;
        let installed = fs::try_exists(dir.join(COMPOSE_FILE)).await?;
        let moved = match installed {
            true => {
                let current = fs::read_to_string(dir.join(COMPOSE_FILE)).await?;
                crate::deploy::disks::kept_on(&current, &meta.compose)
            }
            false => crate::deploy::disks::off_disks(&format!("{PREFIX}{name}"), &meta.compose),
        };
        if let Some((compose, names)) = moved {
            meta.compose = compose;
            for volume in &mut meta.volumes {
                if let Some(now) = names.get(&volume.key) {
                    volume.name.clone_from(now);
                }
            }
            // Without a revision it's out of date, so the next deploy puts it on a disk again.
            if !installed && let Some(deployed) = &mut meta.deployed {
                deployed.revision = None;
            }
        }
        if installed
            && save_first
            && let Some(remote) = remote
            && let Some(database) = self.database(name).await.filter(|d| d.rewinds())
            && let Err(error) = self.ship_rest(remote, name, &database).await
        {
            tracing::warn!(error, service = name, "uploading the last changes before a restore");
        }
        let running = if installed && !save_first {
            self.compose(name, &["stop"]).await?;
            true
        } else if installed {
            let compose = fs::read_to_string(dir.join(COMPOSE_FILE)).await?;
            self.back_up_locked(job, name, &compose, Kind::BeforeRestore, true)
                .await?
        } else {
            true
        };
        job.step("restoring_backup");
        let mut put = self.put_back(name, &folder, &meta, remote, installed).await;
        if let Err(error) = &put
            && installed
            && save_first
            && let Some(saved) = self.newest_backup(name, Kind::BeforeRestore).await?
        {
            tracing::warn!(%error, service = name, "a restore failed, so the service is put back as it was");
            job.step("restoring");
            let (folder, meta) = self.read_meta(name, &saved).await?;
            self.put_back(name, &folder, &meta, None, true).await?;
        } else if put.is_err() {
            return put;
        }
        if running {
            job.step("starting");
            let started = async {
                self.compose(name, &["up", "--detach", "--remove-orphans"]).await?;
                self.settle(job, name).await
            };
            put = put.and(started.await);
        }
        put
    }

    async fn newest_backup(&self, name: &str, kind: Kind) -> Result<Option<String>> {
        let backups = self.backups().await?.into_iter();
        let newest = backups.filter(|b| b.service == name && b.kind == kind).max_by_key(|b| b.created_at);
        Ok(newest.map(|b| b.id))
    }

    async fn whole(&self, backup: &Path) -> Result<()> {
        match self.missing_chunks(backup).await?.is_empty() {
            true => Ok(()),
            false => Err(crate::failed::compose("A piece of that backup is missing, so nothing was changed.".into())),
        }
    }

    async fn put_back(
        &self,
        name: &str,
        folder: &Path,
        meta: &Meta,
        remote: Option<&Remote>,
        installed: bool,
    ) -> Result<()> {
        let dir = self.service_dir(name)?;
        let restored = crate::databases::Database::labelled(&meta.compose);
        let newest = match &restored {
            Some((crate::databases::Engine::Postgres, _)) => {
                self.newest_timeline(name, installed, remote).await?
            }
            _ => 0,
        };
        if !installed {
            fs::create_dir_all(&dir).await?;
            self.store
                .set_service_access(&ServiceAccess {
                    name: name.to_owned(),
                    port: meta.access.port,
                    public: meta.access.public,
                    local: meta.access.local,
                    embed: meta.access.embed,
                    screen: meta.access.screen,
                })
                .await?;
        }
        write_private(&dir.join(COMPOSE_FILE), &meta.compose).await?;
        if let Some(folder) = &meta.folder {
            write_private(&dir.join(FOLDER_FILE), folder).await?;
        }
        self.store
            .forget_origin(name, meta.install.is_none(), meta.deployed.is_none())
            .await?;
        if let Some(deployed) = &meta.deployed {
            self.store
                .set_deployed(&crate::store::DeployedService {
                    name: name.to_owned(),
                    ..deployed.clone()
                })
                .await?;
        }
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
            if !volume.is_folder() {
                Self::run_helper(self.run(create)).await?;
            }
            if let Some(names) = meta.chunks.get(&volume.key) {
                let unpack = match &volume.file {
                    Some(_) => "tar -xf - -C /data",
                    None => "rm -rf /data/..?* /data/.[!.]* /data/* && tar -xf - -C /data",
                };
                let command = self.helper(
                    &volume.name,
                    false,
                    &["sh", "-c", unpack],
                );
                self.chunk_in(command, names).await?;
                continue;
            }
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
        if restored.is_some() {
            self.set_generation(name, Some(now_ms())).await?;
        }
        self.match_mode(name, &dir).await?;
        if let Some(database) = self.database(name).await
            && let Some(script) = database.new_timeline_script(newest)
        {
            self.one_off(name, &script).await?;
        }
        Ok(())
    }

    async fn one_off(&self, name: &str, script: &str) -> Result<()> {
        let part = crate::databases::SERVICE;
        self.compose_copy(
            name,
            &["run", "--rm", "--no-deps", "-T", "--entrypoint", "sh", part, "-c", script],
        )
        .await
        .map(drop)
    }

    async fn newest_timeline(
        &self,
        name: &str,
        installed: bool,
        remote: Option<&Remote>,
    ) -> Result<u32> {
        let mut files = Vec::new();
        if installed
            && let Some(data) = self.volumes(name).await?.iter().find(|v| v.key == "data")
        {
            let list = "ls /data/archive /data/*/docker/pg_wal 2>/dev/null; true";
            let out = Self::run_helper(self.helper(&data.name, true, &["sh", "-c", list])).await?;
            files.extend(String::from_utf8_lossy(&out).lines().map(str::to_owned));
        }
        if let Some(remote) = remote {
            let logs = self.remote_logs(remote, name).await.map_err(crate::failed::compose)?;
            files.extend(logs.into_iter().map(|log| log.file));
        }
        Ok(files.iter().filter_map(|f| offsite::timeline_of(f)).max().unwrap_or(0))
    }

    pub async fn rewind_window(
        &self,
        name: &str,
        remote: Option<&Remote>,
    ) -> Result<Option<(u64, u64)>> {
        self.service_dir(name)?;
        let Some(database) = self.database(name).await.filter(|d| d.rewinds()) else {
            return Ok(None);
        };
        let oldest_backup = self
            .backups()
            .await?
            .into_iter()
            .filter(|b| b.service == name)
            .map(|b| b.created_at / 1000)
            .min();
        let oldest_change = self
            .database_exec(name, &database.oldest_archive_script())
            .await
            .ok()
            .and_then(|out| String::from_utf8_lossy(&out).trim().parse::<u64>().ok());
        let now = now_ms() / 1000;
        let local = match (oldest_backup, oldest_change) {
            (Some(backup), Some(change)) => Some(backup.max(change)),
            _ => None,
        };
        let offsite = match remote {
            Some(remote) => self
                .offsite_window(remote, name)
                .await
                .map(|(start, _)| start),
            None => None,
        };
        Ok(local
            .into_iter()
            .chain(offsite)
            .min()
            .map(|start| (start.min(now), now)))
    }

    /// `began` is when a restore that just made this database started. What it wrote since then is ignored.
    pub async fn rewind(
        &self,
        job: Running,
        name: &str,
        at: u64,
        remote: Option<Remote>,
        began: Option<u64>,
    ) -> Result<()> {
        let result = self.rewind_now(&job, name, at, remote.as_ref(), began).await;
        job.finish(&result);
        result
    }

    async fn rewind_now(
        &self,
        job: &Running,
        name: &str,
        at: u64,
        remote: Option<&Remote>,
        began: Option<u64>,
    ) -> Result<()> {
        let _guard = self.lock(name).await;
        let database = self
            .database(name)
            .await
            .filter(|d| d.rewinds())
            .ok_or(AppError::Api(StatusCode::BAD_REQUEST, "cant_rewind"))?;
        let too_early = || AppError::Api(StatusCode::BAD_REQUEST, "too_early");
        let local_base = self
            .backups()
            .await?
            .into_iter()
            .filter(|b| b.service == name && b.created_at / 1000 <= at)
            .max_by_key(|b| b.created_at);
        let oldest_change = self
            .database_exec(name, &database.oldest_archive_script())
            .await
            .ok()
            .and_then(|out| String::from_utf8_lossy(&out).trim().parse::<u64>().ok());
        let restored_at = self.generation(name).await;
        let mut covered = began.is_none() && local_base.as_ref().is_some_and(|base| {
            oldest_change.is_some_and(|oldest| covers(base.created_at, oldest, restored_at))
        });
        let postgres = database.engine == crate::databases::Engine::Postgres;
        let current = self.database_identity(name, &database).await;
        if let Some(base) = &local_base
            && postgres
        {
            let (_, meta) = self.read_meta(name, &base.id).await?;
            covered &= meta.identity.is_none() || current.is_none() || meta.identity == current;
        }
        job.step("backing_up");
        let (base_id, fetched) = match (covered, local_base, remote) {
            (true, Some(base), _) => (base.id, None),
            (_, _, Some(remote)) => {
                let base = self
                    .newest_offsite_base(remote, name, at)
                    .await
                    .ok_or_else(too_early)?;
                self.fetch_offsite(remote, name, &base.id).await?;
                let (_, meta) = self.read_meta(name, &base.id).await?;
                let from = meta.identity.as_deref();
                let logs = self
                    .download_logs(remote, name, database.engine, from, base.created_at / 1000, at, began)
                    .await?;
                (base.id, Some(logs))
            }
            (_, Some(_), None) if oldest_change.is_some() => return Err(too_early()),
            (_, Some(base), None) => (base.id, None),
            (_, None, None) => return Err(too_early()),
        };
        let started = now_ms();
        let result = self
            .rewind_from(job, name, at, &database, &base_id, current, fetched.as_ref(), began)
            .await;
        if let Some((dir, _)) = fetched {
            let _ = fs::remove_dir_all(dir).await;
        }
        let Err(error) = result else {
            return Ok(());
        };
        let saved = self.backups().await?.into_iter().filter(|b| {
            b.service == name && b.kind == Kind::BeforeRestore && b.created_at >= started
        });
        if let Some(saved) = saved.max_by_key(|b| b.created_at) {
            tracing::warn!(%error, service = name, "going back failed, so the database is put back as it was");
            job.step("restoring");
            self.restore_locked(job, name, &saved.id, None, false).await?;
        }
        Err(error)
    }

    async fn rewind_from(
        &self,
        job: &Running,
        name: &str,
        at: u64,
        database: &crate::databases::Database,
        base_id: &str,
        current: Option<String>,
        fetched: Option<&(PathBuf, Vec<offsite::RemoteLog>)>,
        began: Option<u64>,
    ) -> Result<()> {
        let (folder, meta) = self.read_meta(name, base_id).await?;
        self.whole(&folder).await?;
        let data = self.data_volume(name).await?;
        let names = meta
            .chunks
            .get("data")
            .ok_or_else(|| crate::failed::compose("that backup has no data".into()))?;
        let scratch = self
            .volumes(name)
            .await?
            .into_iter()
            .find(|v| v.key == "backup")
            .ok_or_else(|| crate::failed::compose("the database has no backup volume".into()))?;
        let compose = fs::read_to_string(self.service_dir(name)?.join(COMPOSE_FILE)).await?;
        let _ = self.database_exec(name, &database.flush_script()).await;
        self.back_up_locked(job, name, &compose, Kind::BeforeRestore, false)
            .await?;
        job.step("restoring_backup");
        let part = crate::databases::SERVICE;
        let foreign = meta.identity.is_some() && current.is_some() && meta.identity != current;
        let mut dated: Vec<(String, u64)> = Vec::new();
        if let Some(script) = database.dated_logs_script().filter(|_| !foreign && began.is_none())
            && let Ok(out) = self.database_exec(name, &script).await
        {
            dated.extend(String::from_utf8_lossy(&out).lines().filter_map(|line| {
                let (file, at) = line.split_once(' ')?;
                Some((file.to_owned(), at.trim().parse().ok()?))
            }));
        }
        if let Some((_, logs)) = fetched {
            dated.extend(logs.iter().map(|log| (log.file.clone(), log.modified)));
        }
        let timeline = offsite::timeline_at(dated.iter().map(|(f, m)| (f.as_str(), *m)), at);
        self.compose(name, &["stop", part]).await?;
        self.one_off(name, &database.keep_archive_script()).await?;
        if let Some((fetched, _)) = fetched {
            let replace = foreign || database.engine == crate::databases::Engine::Mysql;
            self.copy_in_logs(&scratch.name, fetched, replace).await?;
        }
        let command = self.helper(
            &data,
            false,
            &[
                "sh",
                "-c",
                "rm -rf /data/..?* /data/.[!.]* /data/* && tar -xf - -C /data",
            ],
        );
        self.chunk_in(command, names).await?;
        self.one_off(name, &database.rewind_script(at, timeline)).await?;
        self.set_generation(name, Some(now_ms())).await?;
        job.step("starting");
        self.compose(name, &["up", "--detach"]).await?;
        let postgres = database.engine == crate::databases::Engine::Postgres;
        let admin = crate::databases::Admin::of(&meta.compose)
            .zip(crate::databases::Admin::of(&compose));
        timeout(
            COPY_TIMEOUT,
            self.database_exec(name, &database.rewound_script()),
        )
        .await
        .map_err(|_| crate::failed::compose("the database didn't finish going back".into()))??;
        if let Some((from, to)) = admin.as_ref().filter(|_| postgres) {
            self.change_admin(name, from, to).await?;
        }
        Ok(())
    }

    async fn copy_in_logs(&self, scratch: &str, from: &Path, replace: bool) -> Result<()> {
        let script = if replace {
            "rm -rf /data/keep && mkdir -p /data/keep && cp -a /in/. /data/keep/"
        } else {
            "mkdir -p /data/keep && cp -a /in/. /data/keep/"
        };
        let mut command = Command::new(&self.program);
        command
            .args(["run", "--rm", "--network", "none", "-v"])
            .arg(format!("{scratch}:/data"))
            .arg("-v")
            .arg(format!("{}:/in:ro", from.display()))
            .args([HELPER, "sh", "-c", script]);
        Self::run_helper(self.run(command)).await.map(drop)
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

    async fn prune_logs(&self, name: &str, policy: &crate::services::policy::Policy) -> Result<()> {
        let Some(database) = self.database(name).await else {
            return Ok(());
        };
        if database.engine != crate::databases::Engine::Postgres {
            return Ok(());
        }
        if let Some(script) = database.forget_older_script() {
            self.database_exec(name, &script).await?;
        }
        let Some(measure) = database.measured_logs_script() else {
            return Ok(());
        };
        let measured = self.database_exec(name, &measure).await?;
        let measured = String::from_utf8_lossy(&measured);
        let in_bucket = policy.offsite && self.backup_target().await?.is_some();
        let sent = if in_bucket {
            Some(self.offsite.state.lock().await.sent.clone())
        } else {
            None
        };
        let check = sent
            .as_ref()
            .map(|sent| move |file: &str| sent.contains(&format!("{name}/{file}")));
        let script = database.prune_archive_script(
            policy.server_log_days(in_bucket),
            &measured,
            innos::now(),
            check.as_ref().map(|c| c as &dyn Fn(&str) -> bool),
        );
        if let Some(script) = script {
            self.database_exec(name, &script).await?;
        }
        Ok(())
    }

    async fn daily_backups(&self) -> Result<()> {
        let fallback = self.store.backup_policy().await?;
        let overrides = self.store.service_backup_policies().await?;
        let backups = self.backups().await?;
        let now = now_ms() / 1000;
        for service in self.known_list().await? {
            let policy = overrides.get(&service.name).copied().unwrap_or(fallback);
            if service.is_up()
                && let Err(error) = self.prune_logs(&service.name, &policy).await
            {
                tracing::warn!(%error, service = service.name, "pruning the database change log");
            }
            let last = backups
                .iter()
                .filter(|b| b.service == service.name && b.kind == Kind::Scheduled)
                .map(|b| b.created_at / 1000)
                .max();
            let restored = self
                .generation(&service.name)
                .await
                .is_some_and(|at| last.is_none_or(|last| last * 1000 < at));
            if !policy.due(last, now) && !(restored && policy.due(None, now)) {
                continue;
            }
            let Ok(job) = self.jobs.start(&service.name, "backup") else {
                continue;
            };
            let key = format!("backup:{}", service.name);
            let noted = match self.back_up(job, &service.name, Kind::Scheduled).await {
                Ok(_) => Ok(()),
                Err(error) => {
                    tracing::warn!(%error, service = service.name, "scheduled backup");
                    self.alerts
                        .raise(crate::alerts::Raise {
                            key,
                            kind: "backup",
                            severity: crate::alerts::Severity::Bad,
                            title: format!("The scheduled backup of {} failed", service.name),
                            text: match &error {
                                AppError::Failed { detail, .. } => detail.clone(),
                                error => error.to_string(),
                            },
                            service: Some(&service.name),
                            server: None,
                        })
                        .await
                }
            };
            if let Err(error) = noted {
                tracing::warn!(%error, "noting an alert");
            }
        }
        Ok(())
    }
}

fn echo(error: &AppError) -> AppError {
    match error {
        AppError::Api(status, code) => AppError::Api(*status, code),
        AppError::Failed {
            status,
            code,
            detail,
            shown,
        } => AppError::Failed {
            status: *status,
            code,
            detail: detail.clone(),
            shown: *shown,
        },
        error => AppError::Internal(error.to_string()),
    }
}

fn swap_port(compose: &str, old: u16, new: u16) -> String {
    let from = format!("{old}:");
    let mut out = String::with_capacity(compose.len());
    let mut rest = compose;
    while let Some(at) = rest.find(&from) {
        let before = rest[..at].chars().next_back();
        out.push_str(&rest[..at]);
        if before.is_none_or(|c| !c.is_ascii_digit() && c != '.' && c != ':') {
            out.push_str(&format!("{new}:"));
        } else {
            out.push_str(&from);
        }
        rest = &rest[at + from.len()..];
    }
    out.push_str(rest);
    out
}

impl Services {
    pub async fn back_up_for_move(&self, job: Running, name: &str) -> Result<(String, bool)> {
        let result = async {
            let _guard = self.lock(name).await;
            let dir = self.installed(name).await?;
            let compose = fs::read_to_string(dir.join(COMPOSE_FILE)).await?;
            let running = self
                .back_up_locked(&job, name, &compose, Kind::Manual, true)
                .await?;
            let id = self
                .backups()
                .await?
                .into_iter()
                .filter(|b| b.service == name)
                .max_by_key(|b| b.created_at)
                .map(|b| b.id)
                .ok_or_else(|| AppError::internal("the backup went missing"))?;
            Ok((id, running))
        }
        .await;
        job.finish(&result.as_ref().map(drop).map_err(echo));
        result
    }

    pub async fn backup_files(&self, name: &str, id: &str) -> Result<Vec<String>> {
        let (_, meta) = self.read_meta(name, id).await?;
        let mut files = vec![META.to_owned()];
        files.extend(
            meta.volumes
                .iter()
                .filter(|v| !meta.chunks.contains_key(&v.key))
                .map(|v| format!("{}.tar.gz", v.key)),
        );
        Ok(files)
    }

    pub async fn backup_file(&self, name: &str, id: &str, file: &str) -> Result<PathBuf> {
        let (dir, _) = self.read_meta(name, id).await?;
        if !self.backup_files(name, id).await?.iter().any(|f| f == file) {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "backup_not_found"));
        }
        Ok(dir.join(file))
    }

    pub async fn incoming_backup(&self, name: &str, id: &str) -> Result<PathBuf> {
        self.service_dir(name)?;
        if !valid_id(id) {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "backup_not_found"));
        }
        let dir = self.backups_dir().join(name).join(format!("{id}{PARTIAL}"));
        if fs::try_exists(&dir).await? {
            fs::remove_dir_all(&dir).await?;
        }
        private_dir(&dir).await?;
        Ok(dir)
    }

    /// A cleanup that's reading the folder right now could miss it under both names.
    async fn list_backup(&self, partial: &Path, done: &Path) -> Result<()> {
        let _writing = self.chunks.writing().await;
        Ok(fs::rename(partial, done).await?)
    }

    pub async fn finish_incoming(&self, name: &str, id: &str) -> Result<()> {
        let folder = self.backups_dir().join(name);
        self.list_backup(&folder.join(format!("{id}{PARTIAL}")), &folder.join(id)).await?;
        let (dir, mut meta) = self.read_meta(name, id).await?;
        let used: Vec<u16> = self
            .store
            .installs()
            .await?
            .iter()
            .filter(|i| i.name != name)
            .map(|i| i.port)
            .collect();
        if let Some(install) = &mut meta.install {
            let port = install.port;
            let free =
                !used.contains(&port)
                    && TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok()
                    && self.reserve(port, name);
            if !free {
                let new = self.free_port(name).await?;
                meta.compose = swap_port(&meta.compose, port, new);
                install.port = new;
                let text = serde_json::to_string(&meta).map_err(AppError::internal)?;
                write_private(&dir.join(META), &text).await?;
            }
        }
        Ok(())
    }

    pub async fn restore_moved(&self, job: &Running, name: &str, id: &str) -> Result<()> {
        self.restore_backup_now(job, name, id, None).await
    }
}

impl Services {
    async fn chunk_out(&self, mut command: Command) -> Result<Vec<String>> {
        use tokio::io::AsyncReadExt;
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let work = async {
            let mut child = command.spawn()?;
            let stdout = child.stdout.take().expect("piped");
            let mut stderr = child.stderr.take().expect("piped");
            let mut problem = String::new();
            let (names, _) = tokio::join!(
                self.chunks.store(stdout),
                stderr.read_to_string(&mut problem)
            );
            let status = child.wait().await?;
            if !status.success() {
                return Err(crate::failed::compose(problem.trim().to_owned()));
            }
            names
        };
        timeout(COPY_TIMEOUT, work)
            .await
            .map_err(|_| crate::failed::compose("copying the service's data timed out".into()))?
    }

    async fn chunk_in(&self, mut command: Command, names: &[String]) -> Result<()> {
        use tokio::io::AsyncReadExt;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let work = async {
            let mut child = command.spawn()?;
            let stdin = child.stdin.take().expect("piped");
            let mut stderr = child.stderr.take().expect("piped");
            let mut problem = String::new();
            let (written, _) = tokio::join!(
                self.chunks.restore(names, stdin),
                stderr.read_to_string(&mut problem)
            );
            let status = child.wait().await?;
            if matches!(written, Err(AppError::Api(..))) {
                return Err(crate::failed::compose("A piece of that backup is missing.".into()));
            }
            if !status.success() {
                return Err(crate::failed::compose(problem.trim().to_owned()));
            }
            written
        };
        timeout(COPY_TIMEOUT, work)
            .await
            .map_err(|_| crate::failed::compose("copying the service's data timed out".into()))?
    }

    async fn collect_chunks(&self) -> Result<()> {
        self.chunks.collect(self.needed_chunks()).await
    }

    /// What the backups here and those on their way need, or nothing if that can't be said yet.
    async fn needed_chunks(&self) -> Result<Option<HashSet<String>>> {
        let mut keep = HashSet::new();
        let Ok(mut services) = fs::read_dir(self.backups_dir()).await else {
            return Ok(None);
        };
        while let Some(service) = services.next_entry().await? {
            let name = service.file_name().to_string_lossy().into_owned();
            if !valid_name(&name) {
                continue;
            }
            let mut entries = fs::read_dir(service.path()).await?;
            while let Some(entry) = entries.next_entry().await? {
                let path = entry.path().join(META);
                let Ok(text) = fs::read_to_string(&path).await else {
                    if entry.file_name().to_string_lossy().ends_with(PARTIAL) {
                        return Ok(None);
                    }
                    continue;
                };
                if let Ok(meta) = serde_json::from_str::<Meta>(&text) {
                    keep.extend(meta.chunks.into_values().flatten());
                }
            }
        }
        Ok(Some(keep))
    }

    pub async fn backup_chunks(&self, name: &str, id: &str) -> Result<Vec<String>> {
        let (_, meta) = self.read_meta(name, id).await?;
        Ok(meta.chunks.into_values().flatten().collect())
    }

    pub async fn missing_chunks(&self, incoming: &Path) -> Result<Vec<String>> {
        let text = fs::read_to_string(incoming.join(META)).await?;
        let meta: Meta = serde_json::from_str(&text).map_err(AppError::internal)?;
        // A cleanup that began before the backup was listed has to finish first.
        drop(self.chunks.writing().await);
        let mut missing = Vec::new();
        for name in meta.chunks.into_values().flatten() {
            if !self.chunks.has(&name).await && !missing.contains(&name) {
                missing.push(name);
            }
        }
        Ok(missing)
    }

    pub async fn chunk_file(&self, name: &str) -> Result<PathBuf> {
        self.chunks.file(name).await
    }

    pub async fn receive_chunk(&self, name: &str, packed: Vec<u8>) -> Result<()> {
        self.chunks.receive(name, packed).await
    }
}

impl Services {
    pub async fn backup_copies(&self) -> Result<u8> {
        self.store.backup_copies().await
    }

    pub async fn set_backup_copies(&self, copies: u8) -> Result<()> {
        self.store.set_backup_copies(copies).await
    }

    pub async fn has_backup(&self, name: &str, id: &str) -> bool {
        self.read_meta(name, id).await.is_ok()
    }

    pub async fn accept_copy(&self, name: &str, id: &str) -> Result<()> {
        let folder = self.backups_dir().join(name);
        self.list_backup(&folder.join(format!("{id}{PARTIAL}")), &folder.join(id)).await?;
        let (_, meta) = self.read_meta(name, id).await?;
        self.prune(name, meta.kind).await
    }
}

impl Services {
    pub async fn docker(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut command = Command::new(&self.program);
        command.args(args);
        let done = output(self.run(command)).await;
        if !super::only_reads(args) {
            self.docker.note_change();
        }
        done
    }

    pub async fn render(
        &self,
        name: &str,
        file: &Path,
        env: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        let folder = file.parent().unwrap_or(file);
        let mut command = Command::new(&self.program);
        command
            .arg("compose")
            .args(["--project-name", &format!("{}{name}", super::PREFIX)])
            .arg("--project-directory")
            .arg(folder)
            .arg("--file")
            .arg(file)
            .args(["config", "--format", "json"]);
        let mut command = self.run(command);
        command.envs(env);
        let rendered = output(command).await?;
        String::from_utf8(rendered).map_err(AppError::internal)
    }

    pub async fn system_compose(
        &self,
        project: &str,
        file: &Path,
        args: &[&str],
    ) -> Result<Vec<u8>> {
        let mut command = Command::new(&self.program);
        command
            .arg("compose")
            .args(["--project-name", project])
            .arg("--file")
            .arg(file)
            .args(args);
        output(self.run(command)).await
    }
}

#[cfg(test)]
mod moving {
    use super::swap_port;

    #[test]
    fn swaps_only_the_host_port() {
        let compose =
            "ports:\n  - \"8080:80\"\n  - 18080:81\n  - 127.0.0.1:8080:82\nenv: X=8080:\n";
        assert_eq!(
            swap_port(compose, 8080, 8085),
            "ports:\n  - \"8085:80\"\n  - 18080:81\n  - 127.0.0.1:8080:82\nenv: X=8085:\n"
        );
    }
}

fn covers(base: u64, oldest: u64, restored_at: Option<u64>) -> bool {
    let made = base / 1000;
    oldest <= made
        || oldest <= made + 600
            && restored_at.is_none_or(|at| base >= at || oldest < at / 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_begun_in_the_second_of_a_restore_is_the_new_history() {
        assert!(covers(100_000, 90, None));
        assert!(covers(100_000, 150, None));
        assert!(!covers(100_000, 701, None));
        assert!(covers(100_000, 110, Some(150_000)));
        assert!(!covers(100_000, 150, Some(150_400)));
        assert!(!covers(100_000, 151, Some(150_400)));
        assert!(covers(160_000, 161, Some(150_400)));
    }

    #[tokio::test]
    async fn a_backup_is_measured_once_all_its_pieces_are_here() {
        let root = std::env::temp_dir().join(format!("innos-measured-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root.join("innos.db")).await.unwrap();
        let docker = Arc::new(Docker::new(root.join("docker.sock")));
        let services = Services::new(root.join("services"), docker, store, "docker".into());
        let backup = services.backups_dir().join("web/1700000000000");
        std::fs::create_dir_all(&backup).unwrap();
        let chunk = "ab".repeat(32);
        let write = |created_at: u64| {
            let text = serde_json::json!({
                "service": "web", "kind": "manual", "created_at": created_at, "compose": "", "install": null,
                "access": { "port": null, "public": false, "local": false }, "volumes": [],
                "chunks": { "data": [chunk] },
            })
            .to_string();
            std::fs::write(backup.join(META), &text).unwrap();
            text.len() as u64
        };
        let described = write(1);
        let size = async || services.backups().await.unwrap()[0].size;
        assert_eq!(size().await, described);

        let piece = chunks::under(&services.backups_dir()).join("ab").join(&chunk);
        std::fs::create_dir_all(piece.parent().unwrap()).unwrap();
        std::fs::write(&piece, [0; 100]).unwrap();
        assert_eq!(size().await, described + 100, "a piece that arrived later counts");
        std::fs::remove_file(&piece).unwrap();
        assert_eq!(size().await, described + 100, "a whole backup isn't measured again");

        write(2);
        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options().write(true).open(backup.join(META)).unwrap().set_modified(later).unwrap();
        let again = services.backups().await.unwrap();
        assert_eq!((again[0].created_at, again[0].size), (2, described), "a rewritten one is");

        std::fs::remove_dir_all(&backup).unwrap();
        assert!(services.backups().await.unwrap().is_empty());
        assert!(services.measured.lock().unwrap().is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_service_owns_the_folders_beside_its_compose_file() {
        let root = std::env::temp_dir().join(format!("innos-folders-{}", uuid::Uuid::new_v4().simple()));
        let (project, media) = (root.join("notes"), root.join("media"));
        std::fs::create_dir_all(project.join("data/deep")).unwrap();
        std::fs::create_dir_all(&media).unwrap();
        std::fs::write(project.join("app.conf"), "x").unwrap();
        std::os::unix::fs::symlink(&media, project.join("link")).unwrap();
        let mount = |path: PathBuf| serde_json::json!({ "type": "bind", "source": path, "target": "/x" });
        let config = serde_json::json!({ "services": { "web": { "volumes": [
            mount(project.join("data")),
            mount(project.join("data/deep")),
            mount(project.join("app.conf")),
            mount(project.join("link")),
            mount(project.join("gone")),
            mount(project.clone()),
            mount(media.clone()),
            mount("/".into()),
        ] } } });
        let found: Vec<(String, Option<String>)> = own_folders(&config, std::slice::from_ref(&project))
            .into_iter()
            .map(|v| (v.name, v.file))
            .collect();
        let text = |path: PathBuf| path.to_string_lossy().into_owned();
        assert_eq!(found, [(text(project.clone()), Some("app.conf".into())), (text(project.join("data")), None)]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_the_disk_a_service_has_now_is_its_data() {
        let config = serde_json::json!({ "volumes": { "data": { "name": "innos-disk-new" } } });
        let project = "innos-main";
        let line = |name: &str, key: &str| format!("{name}\t{project}\t{key}\n");
        let listed = line("innos-disk-gone", "data")
            + &line("innos-disk-new", "data")
            + &line("innos-main_data", "data")
            + &line("innos-disk-other", "files")
            + &line("innos-main_old", "old");
        let mut found = own_volumes(&listed, project, &config);
        assert_eq!(found.len(), 5);
        in_use(&mut found, &config);
        let names: Vec<_> = found.into_iter().map(|v| v.name).collect();
        assert_eq!(names, ["innos-disk-new", "innos-main_old"]);
    }

    #[test]
    fn a_service_owns_its_labelled_and_its_declared_volumes() {
        let config = serde_json::json!({ "volumes": {
            "data": { "name": "notes_data" },
            "missing": { "name": "notes_missing" },
        } });
        let listed = "notes_data\tnotes\tdata\ninnos-notes_old\tinnos-notes\told\nother_data\tother\tdata\nloose\t\t\n";
        let found: Vec<_> = own_volumes(listed, "innos-notes", &config)
            .into_iter()
            .map(|v| (v.name, v.key))
            .collect();
        assert_eq!(
            found,
            [
                ("notes_data".into(), "data".into()),
                ("innos-notes_old".into(), "old".into())
            ]
        );
    }
}
