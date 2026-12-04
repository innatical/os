use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io,
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    fs,
    process::Command,
    sync::OwnedMutexGuard,
    time::{Instant, timeout},
};

mod backups;
mod contain;
mod found;

pub use backups::{Backup, Kind as BackupKind};
pub use found::Others;

use crate::{
    docker::{Container, Docker},
    error::{AppError, Result},
    jobs::{Jobs, Running},
    pull::{self, Pull},
    store::{AppAccess, Install, Mode, Store},
    template::{self, Values},
};

const PREFIX: &str = "innos-";
const COMPOSE_FILE: &str = "compose.yaml";
const CLOSED_FILE: &str = "innos.closed.yaml";
const PREVIOUS_FILE: &str = "innos.previous.yaml";
const MIN_FREE: u64 = 2_000_000_000;
const SETTLE_POLL: Duration = Duration::from_secs(2);
const PORTS: [std::ops::RangeInclusive<u16>; 2] = [8080..=8099, 20000..=29999];
const PROJECT_LABEL: &str = "com.docker.compose.project";
const TIMEOUT: Duration = Duration::from_secs(15 * 60);
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Serialize)]
pub struct App {
    name: String,
    status: &'static str,
    containers: Vec<Container>,
    port: Option<u16>,
    public: bool,
    local: bool,
    version: Option<String>,
    settings: Option<BTreeMap<String, String>>,
}

pub struct FromStore {
    pub version: String,
    pub timezone: String,
    pub web_port: Option<u16>,
    pub settings: BTreeMap<String, String>,
}

pub struct Target {
    pub port: u16,
    pub public: bool,
}

pub struct Apps {
    dir: PathBuf,
    docker: Arc<Docker>,
    store: Store,
    program: PathBuf,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub jobs: Arc<Jobs>,
    steady_for: Duration,
    settle_within: Duration,
}

fn valid_name(name: &str) -> bool {
    name != "local"
        && (1..=63).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn status(containers: &[Container]) -> &'static str {
    let running = containers.iter().filter(|c| c.state == "running").count();
    match running {
        _ if containers.is_empty() => "not_created",
        0 => "stopped",
        n if n == containers.len() => "running",
        _ => "partial",
    }
}

fn closed_ports(config: &Value) -> Result<String> {
    let mut services = String::from("services:\n");
    for (name, service) in config["services"].as_object().into_iter().flatten() {
        if service["network_mode"] == "host" {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "host_network"));
        }
        let Some(ports) = service["ports"].as_array().filter(|p| !p.is_empty()) else {
            continue;
        };
        let ports: Vec<Value> = ports
            .iter()
            .cloned()
            .map(|mut port| {
                port["host_ip"] = json!("127.0.0.1");
                port
            })
            .collect();
        let name = serde_json::to_string(name).map_err(AppError::internal)?;
        let ports = serde_json::to_string(&ports).map_err(AppError::internal)?;
        services.push_str(&format!("  {name}:\n    ports: !override {ports}\n"));
    }
    if services == "services:\n" {
        services = "services: {}\n".into();
    }
    Ok(services)
}

fn published(containers: &[Container]) -> Vec<u16> {
    let mut ports: Vec<_> = containers
        .iter()
        .flat_map(|c| &c.ports)
        .filter(|p| p.protocol == "tcp")
        .filter_map(|p| p.public)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

fn health(containers: &[Container]) -> bool {
    let running = containers.iter().filter(|c| c.state == "running").count();
    running > 0
        && containers.iter().all(|c| match c.state.as_str() {
            "running" => !c.status.contains("health: starting") && !c.status.contains("unhealthy"),
            "exited" => c.status.starts_with("Exited (0)"),
            _ => false,
        })
}

fn free_space(path: &Path) -> Option<u64> {
    let docker = Path::new("/var/lib/docker");
    let path = if docker.exists() { docker } else { path };
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(sysinfo::Disk::available_space)
}

impl App {
    fn is_up(&self) -> bool {
        matches!(self.status, "running" | "partial")
    }
}

impl Apps {
    pub fn new(dir: PathBuf, docker: Arc<Docker>, store: Store, program: PathBuf) -> Self {
        Self {
            dir,
            docker,
            store,
            program,
            locks: Mutex::default(),
            jobs: Arc::default(),
            steady_for: Duration::from_secs(10),
            settle_within: Duration::from_secs(120),
        }
    }

    pub fn settle_after(mut self, steady_for: Duration, within: Duration) -> Self {
        self.steady_for = steady_for;
        self.settle_within = within;
        self
    }

    fn app_dir(&self, name: &str) -> Result<PathBuf> {
        if !valid_name(name) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
        }
        Ok(self.dir.join(name))
    }

    async fn lock(&self, name: &str) -> OwnedMutexGuard<()> {
        let lock = self
            .locks
            .lock()
            .unwrap()
            .entry(name.to_owned())
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    pub async fn list(&self) -> Result<Vec<App>> {
        let mut names = Vec::new();
        match fs::read_dir(&self.dir).await {
            Ok(mut entries) => {
                while let Some(entry) = entries.next_entry().await? {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if valid_name(&name) && fs::try_exists(entry.path().join(COMPOSE_FILE)).await? {
                        names.push(name);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        names.sort();

        let mut projects: HashMap<String, Vec<Container>> = HashMap::new();
        for container in self.docker.containers().await? {
            if let Some(project) = container.labels.get(PROJECT_LABEL) {
                projects.entry(project.clone()).or_default().push(container);
            }
        }
        let access = self.store.app_access().await?;
        let installs = self.store.installs().await?;
        Ok(names
            .into_iter()
            .map(|name| {
                let containers = projects
                    .remove(&format!("{PREFIX}{name}"))
                    .unwrap_or_default();
                let chosen = access.iter().find(|a| a.name == name);
                let open = published(&containers);
                let port = chosen
                    .and_then(|a| a.port)
                    .filter(|port| open.contains(port) || open.is_empty())
                    .or_else(|| open.first().copied());
                let install = installs.iter().find(|i| i.name == name);
                App {
                    port,
                    public: chosen.is_some_and(|a| a.public),
                    local: chosen.is_some_and(|a| a.local),
                    version: install.map(|i| template::tag(&i.version).to_owned()),
                    settings: install
                        .map(|i| serde_json::from_str(&i.settings).unwrap_or_default()),
                    status: status(&containers),
                    name,
                    containers,
                }
            })
            .collect())
    }

    pub async fn target(&self, name: &str) -> Result<Option<Target>> {
        let app = self.list().await?.into_iter().find(|app| app.name == name);
        Ok(app.and_then(|app| {
            Some(Target {
                port: app.port?,
                public: app.public,
            })
        }))
    }

    pub async fn set_access(&self, new: AppAccess) -> Result<()> {
        self.app_dir(&new.name)?;
        let dir = self.installed(&new.name).await?;
        let apps = self.list().await?;
        let app = apps.iter().find(|app| app.name == new.name);
        if let Some(port) = new.port {
            let open = app
                .map(|app| published(&app.containers))
                .unwrap_or_default();
            let allowed = if open.is_empty() {
                port > 0 && self.host_network(&new.name).await?
            } else {
                open.contains(&port)
            };
            if !allowed {
                return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_port"));
            }
        }
        let old = self.access(&new.name).await?;
        self.store.set_app_access(&new).await?;
        if old.local == new.local {
            return Ok(());
        }
        let _guard = self.lock(&new.name).await;
        let running = app.is_some_and(App::is_up);
        if let Err(error) = self.apply(&new.name, &dir, running).await {
            self.store.set_app_access(&old).await?;
            if let Err(error) = self.apply(&new.name, &dir, running).await {
                tracing::warn!(%error, app = new.name, "restoring which ports are open");
            }
            return Err(error);
        }
        Ok(())
    }

    async fn config(&self, name: &str) -> Result<Value> {
        let config = self
            .compose_output(name, &["config", "--format", "json"])
            .await?;
        serde_json::from_slice(&config).map_err(AppError::internal)
    }

    async fn host_network(&self, name: &str) -> Result<bool> {
        let config = self.config(name).await?;
        Ok(config["services"]
            .as_object()
            .into_iter()
            .flatten()
            .any(|(_, service)| service["network_mode"] == "host"))
    }

    async fn access(&self, name: &str) -> Result<AppAccess> {
        let saved = self.store.app_access().await?;
        Ok(saved
            .into_iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| AppAccess {
                name: name.to_owned(),
                port: None,
                public: false,
                local: false,
            }))
    }

    async fn closed(&self, name: &str) -> Result<bool> {
        Ok(self.store.mode().await? != Mode::Local && !self.access(name).await?.local)
    }

    async fn apply(&self, name: &str, dir: &Path, running: bool) -> Result<()> {
        self.match_mode(name, dir).await?;
        if running {
            self.compose(name, &["up", "--detach"]).await?;
        }
        Ok(())
    }

    async fn free_port(&self) -> Result<u16> {
        let mut used: HashSet<u16> = published(&self.docker.containers().await?)
            .into_iter()
            .collect();
        used.extend(self.store.installs().await?.iter().map(|i| i.port));
        PORTS
            .into_iter()
            .flatten()
            .find(|port| {
                !used.contains(port) && TcpListener::bind((Ipv4Addr::UNSPECIFIED, *port)).is_ok()
            })
            .ok_or(AppError::Api(StatusCode::CONFLICT, "no_free_port"))
    }

    pub fn begin(&self, name: &str, action: &'static str) -> Result<Running> {
        self.app_dir(name)?;
        self.jobs.start(name, action)
    }

    pub async fn install(
        &self,
        job: Running,
        name: &str,
        compose: &str,
        local: bool,
        from: Option<FromStore>,
    ) -> Result<()> {
        let result = self.install_now(&job, name, compose, local, from).await;
        job.finish(&result);
        result
    }

    async fn install_now(
        &self,
        job: &Running,
        name: &str,
        compose: &str,
        local: bool,
        from: Option<FromStore>,
    ) -> Result<()> {
        let dir = self.app_dir(name)?;
        let _guard = self.lock(name).await;
        fs::create_dir_all(&self.dir).await?;
        match fs::create_dir(&dir).await {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(AppError::Api(StatusCode::CONFLICT, "app_exists"));
            }
            result => result?,
        }
        let saved = self.access(name).await?;
        let access = AppAccess {
            local,
            port: from.as_ref().and_then(|f| f.web_port).or(saved.port),
            ..saved
        };
        self.store.set_app_access(&access).await?;
        let from_store = from.is_some();
        let filled = match from {
            None => Ok(compose.to_owned()),
            Some(from) => self.record(name, compose, from).await,
        };
        let installed = match filled {
            Ok(compose) => self.create(job, name, &dir, &compose, from_store).await,
            Err(error) => Err(error),
        };
        if installed.is_err() {
            fs::remove_dir_all(&dir).await?;
            self.store.forget_app(name).await?;
        }
        installed
    }

    async fn create(
        &self,
        job: &Running,
        name: &str,
        dir: &Path,
        compose: &str,
        from_store: bool,
    ) -> Result<()> {
        write_private(&dir.join(COMPOSE_FILE), compose).await?;
        self.compose(name, &["config", "--quiet"]).await?;
        if from_store {
            self.contained(name).await?;
        }
        self.match_mode(name, dir).await?;
        let started = async {
            self.download(job, name).await?;
            job.step("starting");
            self.compose(name, &["up", "--detach", "--remove-orphans"])
                .await?;
            self.settle(job, name).await
        }
        .await;
        if started.is_err()
            && let Err(error) = self.compose(name, &["down", "--remove-orphans"]).await
        {
            tracing::warn!(name, %error, "cleaning up a failed install");
        }
        started
    }

    async fn download(&self, job: &Running, name: &str) -> Result<()> {
        if let Some(free) = free_space(&self.dir)
            && free < MIN_FREE
        {
            return Err(AppError::Api(StatusCode::INSUFFICIENT_STORAGE, "low_disk"));
        }
        job.step("downloading");
        let pull = Mutex::new(Pull::default());
        let unpacking = Mutex::new(false);
        let report = |pull: &Pull| {
            let mut unpacking = unpacking.lock().unwrap();
            if *unpacking {
                return;
            }
            if pull.downloaded() {
                *unpacking = true;
                job.step("unpacking");
            } else if let Some(progress) = pull.progress() {
                job.progress(progress);
            }
        };
        let pulling = self.compose_lines(
            name,
            &["--progress", "json", "pull", "--ignore-buildable"],
            |line| {
                let mut pull = pull.lock().unwrap();
                pull.line(line);
                report(&pull);
            },
        );
        let sizes = async {
            let sizes = self.layer_sizes(name).await;
            let mut pull = pull.lock().unwrap();
            pull.sizes(sizes);
            report(&pull);
        };
        tokio::pin!(pulling);
        let success = tokio::select! {
            success = &mut pulling => success,
            () = sizes => pulling.await,
        }?;
        if success {
            Ok(())
        } else {
            Err(AppError::Compose(pull.lock().unwrap().problem()))
        }
    }

    async fn layer_sizes(&self, name: &str) -> HashMap<String, u64> {
        let Ok(arch) = self.docker.arch().await else {
            return HashMap::new();
        };
        let Ok(images) = self.compose_output(name, &["config", "--images"]).await else {
            return HashMap::new();
        };
        let images = String::from_utf8_lossy(&images);
        let mut lookups = tokio::task::JoinSet::new();
        for image in images.lines().map(str::trim).filter(|i| !i.is_empty()) {
            let lookup = Lookup {
                program: self.program.clone(),
                socket: self.docker.socket.clone(),
            };
            let (image, arch) = (image.to_owned(), arch.clone());
            lookups.spawn(async move { lookup.sizes(&image, &arch).await });
        }
        let mut sizes = HashMap::new();
        while let Some(found) = lookups.join_next().await {
            sizes.extend(found.unwrap_or_default());
        }
        sizes
    }

    async fn settle(&self, job: &Running, name: &str) -> Result<()> {
        job.step("checking");
        let project = format!("{PREFIX}{name}");
        let started = Instant::now();
        let mut steady: Option<Instant> = None;
        loop {
            let containers: Vec<_> = self
                .docker
                .containers()
                .await?
                .into_iter()
                .filter(|c| c.labels.get(PROJECT_LABEL) == Some(&project))
                .collect();
            if health(&containers) {
                let since = *steady.get_or_insert_with(Instant::now);
                if since.elapsed() >= self.steady_for {
                    return Ok(());
                }
            } else {
                steady = None;
            }
            if started.elapsed() >= self.settle_within {
                let logs = self
                    .compose_output(name, &["logs", "--no-color", "--tail", "30"])
                    .await
                    .map(|out| String::from_utf8_lossy(&out).trim().to_owned())
                    .unwrap_or_default();
                return Err(AppError::Compose(format!(
                    "{name} didn't stay running.\n\n{logs}"
                )));
            }
            tokio::time::sleep(SETTLE_POLL.min(self.settle_within)).await;
        }
    }

    async fn record(&self, name: &str, template: &str, from: FromStore) -> Result<String> {
        let mut values = Values {
            version: from.version.clone(),
            port: self.free_port().await?,
            timezone: from.timezone,
            secrets: BTreeMap::new(),
            settings: from.settings,
        };
        let compose = template::fill(template, &mut values)?;
        self.save(name, from.version, &values).await?;
        Ok(compose)
    }

    async fn save(&self, name: &str, version: String, values: &Values) -> Result<()> {
        let install = Install {
            name: name.to_owned(),
            version,
            port: values.port,
            secrets: serde_json::to_string(&values.secrets).map_err(AppError::internal)?,
            settings: serde_json::to_string(&values.settings).map_err(AppError::internal)?,
        };
        self.store.save_install(&install).await
    }

    pub async fn update(
        &self,
        job: Running,
        name: &str,
        template: &str,
        to: FromStore,
    ) -> Result<()> {
        let result = self.update_now(&job, name, template, to).await;
        job.finish(&result);
        result
    }

    async fn update_now(
        &self,
        job: &Running,
        name: &str,
        template: &str,
        to: FromStore,
    ) -> Result<()> {
        let _guard = self.lock(name).await;
        let dir = self.installed(name).await?;
        let saved = self
            .store
            .installs()
            .await?
            .into_iter()
            .find(|i| i.name == name);
        let saved = saved.ok_or(AppError::Api(StatusCode::CONFLICT, "not_from_store"))?;
        let mut settings: BTreeMap<String, String> =
            serde_json::from_str(&saved.settings).unwrap_or_default();
        settings.extend(to.settings);
        let changing_version = !to.version.is_empty() && to.version != saved.version;
        let version = if to.version.is_empty() {
            saved.version
        } else {
            to.version
        };
        let mut values = Values {
            version: version.clone(),
            port: saved.port,
            timezone: to.timezone,
            secrets: serde_json::from_str(&saved.secrets).unwrap_or_default(),
            settings,
        };
        let compose = template::fill(template, &mut values)?;
        let running = self
            .list()
            .await?
            .iter()
            .any(|a| a.name == name && a.is_up());
        let (current, previous) = (dir.join(COMPOSE_FILE), dir.join(PREVIOUS_FILE));
        if fs::try_exists(&previous).await? {
            fs::remove_file(&previous).await?;
        }
        fs::rename(&current, &previous).await?;
        write_private(&current, &compose).await?;
        let switched = async {
            self.compose(name, &["config", "--quiet"]).await?;
            self.contained(name).await?;
            self.match_mode(name, &dir).await?;
            self.download(job, name).await?;
            if changing_version {
                let before = fs::read_to_string(&previous).await?;
                self.back_up_locked(job, name, &before, BackupKind::BeforeUpdate, true)
                    .await?;
            }
            if running {
                job.step("starting");
                self.compose(name, &["up", "--detach", "--remove-orphans"])
                    .await?;
                self.settle(job, name).await?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = switched {
            job.step("restoring");
            fs::remove_file(&current).await?;
            fs::rename(&previous, &current).await?;
            if let Err(error) = self.restore(name, &dir, running).await {
                tracing::warn!(%error, app = name, "going back to the previous version");
            }
            return Err(error);
        }
        fs::remove_file(&previous).await?;
        self.save(name, version, &values).await
    }

    async fn restore(&self, name: &str, dir: &Path, running: bool) -> Result<()> {
        self.match_mode(name, dir).await?;
        if running {
            self.compose(name, &["up", "--detach", "--remove-orphans"])
                .await?;
        }
        Ok(())
    }

    pub async fn recover(&self) -> Result<()> {
        let Ok(mut entries) = fs::read_dir(&self.dir).await else {
            return Ok(());
        };
        let project_names: HashSet<String> = self
            .docker
            .containers()
            .await?
            .into_iter()
            .filter_map(|c| c.labels.get(PROJECT_LABEL).cloned())
            .collect();
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            let previous = entry.path().join(PREVIOUS_FILE);
            if !valid_name(&name) || !fs::try_exists(&previous).await? {
                continue;
            }
            let _guard = self.lock(&name).await;
            tracing::warn!(app = name, "an update didn't finish, going back");
            fs::rename(&previous, entry.path().join(COMPOSE_FILE)).await?;
            let running = project_names.contains(&format!("{PREFIX}{name}"));
            if let Err(error) = self.restore(&name, &entry.path(), running).await {
                tracing::warn!(%error, app = name, "going back to the previous version");
            }
        }
        Ok(())
    }

    async fn installed(&self, name: &str) -> Result<PathBuf> {
        let dir = self.app_dir(name)?;
        if !fs::try_exists(dir.join(COMPOSE_FILE)).await? {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "app_not_found"));
        }
        Ok(dir)
    }

    pub async fn remove(&self, job: Running, name: &str, delete_volumes: bool) -> Result<()> {
        let result = async {
            let _guard = self.lock(name).await;
            let dir = self.installed(name).await?;
            job.step("removing");
            let mut args = vec!["down", "--remove-orphans"];
            if delete_volumes {
                args.push("--volumes");
            }
            self.compose(name, &args).await?;
            fs::remove_dir_all(&dir).await?;
            if delete_volumes {
                self.forget_backups(name).await?;
            }
            self.store.forget_app(name).await
        }
        .await;
        job.finish(&result);
        result
    }

    pub async fn action(&self, job: Running, name: &str, action: &str) -> Result<()> {
        let result = async {
            let args: &[&str] = match action {
                "start" => &["up", "--detach"],
                "stop" => &["stop"],
                "restart" => &["restart"],
                _ => return Err(AppError::Api(StatusCode::BAD_REQUEST, "unknown_action")),
            };
            let _guard = self.lock(name).await;
            let dir = self.installed(name).await?;
            if action == "start" {
                self.match_mode(name, &dir).await?;
            }
            job.step(if action == "stop" {
                "stopping"
            } else {
                "starting"
            });
            self.compose(name, args).await
        }
        .await;
        job.finish(&result);
        result
    }

    async fn contained(&self, name: &str) -> Result<()> {
        let config = self
            .compose_output(name, &["config", "--format", "json", "--no-env-resolution"])
            .await?;
        let config: Value = serde_json::from_slice(&config).map_err(AppError::internal)?;
        contain::check(&config, &format!("{PREFIX}{name}")).map_err(|reason| {
            tracing::warn!(app = name, reason, "refused a store app");
            AppError::Compose(format!("This app isn't allowed to {reason}"))
        })
    }

    async fn match_mode(&self, name: &str, dir: &Path) -> Result<()> {
        let path = dir.join(CLOSED_FILE);
        if fs::try_exists(&path).await? {
            fs::remove_file(&path).await?;
        }
        if !self.closed(name).await? {
            return Ok(());
        }
        let config = self
            .compose_output(name, &["config", "--format", "json"])
            .await?;
        let config: Value = serde_json::from_slice(&config).map_err(AppError::internal)?;
        write_private(&path, &closed_ports(&config)?).await?;
        Ok(())
    }

    pub async fn reconcile(&self) -> Result<()> {
        for app in self.list().await? {
            let dir = self.dir.join(&app.name);
            let _guard = self.lock(&app.name).await;
            if !fs::try_exists(dir.join(COMPOSE_FILE)).await? {
                continue;
            }
            let closed = self.closed(&app.name).await?;
            if fs::try_exists(dir.join(CLOSED_FILE)).await? == closed {
                continue;
            }
            if let Err(error) = self.apply(&app.name, &dir, app.is_up()).await {
                if fs::try_exists(dir.join(CLOSED_FILE)).await? == closed {
                    self.undo(&dir, closed).await?;
                }
                tracing::warn!(%error, app = app.name, "changing which ports are open");
            }
        }
        Ok(())
    }

    async fn undo(&self, dir: &Path, closed: bool) -> Result<()> {
        let path = dir.join(CLOSED_FILE);
        if closed {
            fs::remove_file(&path).await?;
        } else {
            write_private(&path, "services: {}\n").await?;
        }
        Ok(())
    }

    pub async fn keep_reconciled(self: Arc<Self>) {
        loop {
            if let Err(error) = self.reconcile().await {
                tracing::debug!(%error, "checking which ports are open");
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    }

    async fn compose(&self, name: &str, args: &[&str]) -> Result<()> {
        self.compose_output(name, args).await.map(drop)
    }

    async fn compose_lines(
        &self,
        name: &str,
        args: &[&str],
        mut each: impl FnMut(&str),
    ) -> Result<bool> {
        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut command = self.compose_command(name, args).await?;
        command.stdout(Stdio::null()).stderr(Stdio::piped());
        let work = async {
            let mut child = command.spawn()?;
            if let Some(stderr) = child.stderr.take() {
                let mut lines = BufReader::new(stderr).lines();
                while let Some(line) = lines.next_line().await? {
                    each(&line);
                }
            }
            Ok::<_, AppError>(child.wait().await?.success())
        };
        timeout(TIMEOUT, work)
            .await
            .map_err(|_| AppError::Compose("docker compose timed out".into()))?
    }

    async fn compose_output(&self, name: &str, args: &[&str]) -> Result<Vec<u8>> {
        output(self.compose_command(name, args).await?).await
    }

    async fn compose_command(&self, name: &str, args: &[&str]) -> Result<Command> {
        let dir = self.dir.join(name);
        let closed = dir.join(CLOSED_FILE);
        let mut command = Command::new(&self.program);
        command
            .arg("compose")
            .args(["--project-name", &format!("{PREFIX}{name}")])
            .arg("--project-directory")
            .arg(&dir)
            .arg("--file")
            .arg(dir.join(COMPOSE_FILE));
        if fs::try_exists(&closed).await? {
            command.arg("--file").arg(&closed);
        }
        command.args(args);
        Ok(self.run(command))
    }

    fn run(&self, command: Command) -> Command {
        docker_env(command, &self.docker.socket)
    }
}

async fn output(mut command: Command) -> Result<Vec<u8>> {
    let output = timeout(TIMEOUT, command.output())
        .await
        .map_err(|_| AppError::Compose("docker compose timed out".into()))??;
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(AppError::Compose(
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    ))
}

fn docker_env(mut command: Command, socket: &Path) -> Command {
    command
        .env_clear()
        .env("DOCKER_HOST", format!("unix://{}", socket.display()))
        .kill_on_drop(true);
    for key in ["PATH", "HOME"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

struct Lookup {
    program: PathBuf,
    socket: PathBuf,
}

impl Lookup {
    async fn sizes(&self, image: &str, arch: &str) -> HashMap<String, u64> {
        let Some(manifest) = self.manifest(image).await else {
            return HashMap::new();
        };
        if manifest.get("layers").is_some() {
            return pull::manifest_sizes(&manifest);
        }
        let Some(digest) = pull::platform_digest(&manifest, arch) else {
            return HashMap::new();
        };
        let reference = format!("{}@{digest}", pull::repository(image));
        self.manifest(&reference)
            .await
            .map(|manifest| pull::manifest_sizes(&manifest))
            .unwrap_or_default()
    }

    async fn manifest(&self, reference: &str) -> Option<Value> {
        let mut command = Command::new(&self.program);
        command.args(["manifest", "inspect", reference]);
        let output = timeout(MANIFEST_TIMEOUT, docker_env(command, &self.socket).output())
            .await
            .ok()?
            .ok()?;
        output
            .status
            .success()
            .then(|| serde_json::from_slice(&output.stdout).ok())
            .flatten()
    }
}

async fn write_private(path: &Path, content: &str) -> io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .await?;
    file.write_all(content.as_bytes()).await?;
    file.sync_all().await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(state: &str, status: &str) -> Container {
        serde_json::from_value(json!({
            "Id": "c", "Names": ["/c"], "Image": "i", "State": state, "Status": status,
        }))
        .unwrap()
    }

    #[test]
    fn healthy_means_running_and_not_failing_a_health_check() {
        let up = container("running", "Up 5 seconds");
        assert!(health(std::slice::from_ref(&up)));
        assert!(health(&[
            up.clone(),
            container("running", "Up 1 minute (healthy)")
        ]));
        assert!(health(&[
            up.clone(),
            container("exited", "Exited (0) 3 seconds ago")
        ]));
        assert!(!health(&[]));
        assert!(!health(&[container("exited", "Exited (0) 3 seconds ago")]));
        assert!(!health(&[
            up.clone(),
            container("restarting", "Restarting (1) 2 seconds ago")
        ]));
        assert!(!health(&[
            up.clone(),
            container("exited", "Exited (137) 1 second ago")
        ]));
        assert!(!health(&[container(
            "running",
            "Up 3 seconds (health: starting)"
        )]));
        assert!(!health(&[container("running", "Up 2 minutes (unhealthy)")]));
    }

    #[test]
    fn names_cannot_leave_the_apps_folder() {
        assert!(valid_name("jellyfin-2"));
        for bad in ["", "..", "a/b", "-x", "x-", "A", "a_b", &"a".repeat(64)] {
            assert!(!valid_name(bad));
        }
    }
}
