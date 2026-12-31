use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicUsize},
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use tokio::{
    net::TcpListener,
    task::JoinHandle,
    time::{sleep, timeout},
};

use innos::{
    error::{AppError, Result},
    vault::SERVER,
};

use super::{
    Device, JOIN_RETRY, LOGIN_WAIT, Named, Naming, Settings, Snapshot, Status, Tailscale,
    host_label, label, refused,
};
use crate::{
    databases::Engine,
    deploy::{Kind, Source},
};

const PREFIX: &str = "innos-tailnet-";
const SECRET: &str = "INNOS_TAILNET_STATE:";
const CERTS: &str = "INNOS_TAILNET_CERTS:";
const KEY: &str = "INNOS_TAILNET_KEY:";
const CERTS_LIMIT: usize = 48 * 1024;
const KEY_WAIT: Duration = Duration::from_secs(90);
/// Not a name a service can have.
pub(super) const PANEL: &str = "control_panel";
const STATE_FILE: &str = "tailscaled.state";
const CLI_WAIT: Duration = Duration::from_secs(30);
const SERVE_RETRY: Duration = Duration::from_secs(60);
const SWEEP_EVERY: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reach {
    Web,
    Database(u16),
}

#[derive(Default)]
pub(super) struct Held {
    joined: Option<Instant>,
    named: Option<String>,
    served: Option<String>,
    failed: Option<(Instant, String)>,
    saved: Option<String>,
    certs: Option<String>,
    refused: bool,
}

fn read_certs(dir: &Path) -> Option<String> {
    let mut found: BTreeMap<String, String> = BTreeMap::new();
    for entry in fs::read_dir(dir.join("certs")).ok()?.flatten() {
        if let (Ok(name), Ok(text)) = (entry.file_name().into_string(), fs::read_to_string(entry.path())) {
            found.insert(name, text);
        }
    }
    let text = serde_json::to_string(&found).ok()?;
    (!found.is_empty() && text.len() <= CERTS_LIMIT).then_some(text)
}

fn write_certs(dir: &Path, text: &str) -> io::Result<()> {
    let found: BTreeMap<String, String> = serde_json::from_str(text)?;
    let certs = dir.join("certs");
    fs::create_dir_all(&certs)?;
    for (name, text) in found.iter().filter(|(name, _)| !name.contains('/') && !name.starts_with('.')) {
        innos::write_private(&certs.join(name), text)?;
    }
    Ok(())
}

pub(super) struct Forward {
    local: u16,
    task: JoinHandle<()>,
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Run,
    Stop,
    Wait,
}

fn secret(service: &str) -> String {
    format!("{SECRET}{service}")
}

fn naming(device: &Device) -> Naming {
    match device {
        Device {
            problem: Some(_), ..
        } => Naming::Failed,
        Device { host: Some(_), .. } => Naming::Ready,
        Device {
            login_url: Some(_), ..
        } => Naming::NeedsLogin,
        _ => Naming::Starting,
    }
}

fn named(devices: &BTreeMap<String, Device>, candidates: &BTreeMap<String, Reach>) -> Vec<Named> {
    let names: BTreeSet<&String> = devices.keys().chain(candidates.keys()).collect();
    names
        .into_iter()
        .map(|service| {
            let port = match candidates.get(service) {
                Some(Reach::Database(port)) => Some(*port),
                _ => None,
            };
            match devices.get(service) {
                Some(device) => Named {
                    service: service.clone(),
                    port,
                    host: device.host.clone(),
                    login_url: device.login_url.clone(),
                    state: naming(device),
                    problem: device.problem.clone(),
                },
                None => Named {
                    service: service.clone(),
                    port,
                    host: None,
                    login_url: None,
                    state: Naming::Off,
                    problem: None,
                },
            }
        })
        .collect()
}

pub(super) fn split(mut all: Vec<Named>) -> (Option<Named>, Vec<Named>) {
    let panel = all.iter().position(|n| n.service == PANEL).map(|at| all.remove(at));
    (panel, all)
}

fn serve_problem(error: &AppError) -> String {
    match error.to_string().to_ascii_lowercase().contains("https") {
        true => "https_off".into(),
        false => "serve_failed".into(),
    }
}

impl Tailscale {
    fn device_root(&self) -> PathBuf {
        self.dir.join("devices")
    }

    fn device_dir(&self, service: &str) -> PathBuf {
        self.device_root().join(service)
    }

    fn listed(&self, devices: &BTreeMap<String, Device>, candidates: &BTreeMap<String, Reach>) -> Snapshot {
        let (panel, services) = split(named(devices, candidates));
        Snapshot { panel, services, ..self.view() }
    }

    pub async fn add(&self, service: &str) -> Result<Snapshot> {
        if service == PANEL {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "service_not_found"));
        }
        self.join_device(service, LOGIN_WAIT).await
    }

    pub async fn add_panel(&self, key: Option<String>) -> Result<Snapshot> {
        let key = key.map(|key| key.trim().to_owned()).filter(|key| !key.is_empty());
        let Some(key) = key else {
            return self.join_device(PANEL, LOGIN_WAIT).await;
        };
        if !key.starts_with("tskey-") {
            return Err(refused());
        }
        if !self.cluster.in_cluster() {
            return Err(AppError::Api(StatusCode::CONFLICT, "not_clustered"));
        }
        self.vaults
            .set_secret_in(SERVER, "", &format!("{KEY}{PANEL}"), &key)
            .await?;
        let deadline = Instant::now() + KEY_WAIT;
        let mut shown = self.join_device(PANEL, Duration::ZERO).await?;
        loop {
            match &shown.panel {
                Some(panel) if panel.problem.as_deref() == Some("key_refused") => {
                    self.leave(PANEL).await?;
                    return Err(refused());
                }
                Some(panel) if matches!(panel.state, Naming::Ready | Naming::Failed) => return Ok(shown),
                _ if Instant::now() > deadline => return Ok(shown),
                _ => {}
            }
            sleep(Duration::from_millis(500)).await;
            shown = self.listed(&self.settings().await.devices, &self.candidates().await);
        }
    }

    pub async fn remove_panel(&self) -> Result<Snapshot> {
        self.leave(PANEL).await
    }

    async fn join_device(&self, service: &str, patience: Duration) -> Result<Snapshot> {
        let candidates = self.candidates().await;
        if !candidates.contains_key(service) {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "service_not_found"));
        }
        {
            let _acting = self.acting.lock().await;
            let mut settings = self.settings().await;
            if !settings.devices.contains_key(service) {
                settings
                    .devices
                    .insert(service.to_owned(), Device::default());
                self.save(settings).await?;
            }
        }
        self.wake.send_replace(());
        let deadline = Instant::now() + patience;
        loop {
            let settings = self.settings().await;
            let settled = settings
                .devices
                .get(service)
                .is_some_and(|device| naming(device) != Naming::Starting);
            if settled || Instant::now() > deadline {
                return Ok(self.listed(&settings.devices, &candidates));
            }
            sleep(Duration::from_millis(500)).await;
        }
    }

    pub async fn remove(&self, service: &str) -> Result<Snapshot> {
        if service == PANEL {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "service_not_found"));
        }
        self.leave(service).await
    }

    async fn leave(&self, service: &str) -> Result<Snapshot> {
        let settings = {
            let _acting = self.acting.lock().await;
            let mut settings = self.settings().await;
            if settings.devices.remove(service).is_some() {
                self.save(settings).await?
            } else {
                settings
            }
        };
        self.wake.send_replace(());
        Ok(self.listed(&settings.devices, &self.candidates().await))
    }

    async fn role(&self) -> Role {
        if !self.cluster.in_cluster() {
            return Role::Run;
        }
        if self.cluster.me().await.is_none() || self.cluster.leader_id().await.is_none() {
            return Role::Wait;
        }
        match self.cluster.leading().await {
            true => Role::Run,
            false => Role::Stop,
        }
    }

    pub(super) async fn keep_devices(&self, settings: &Settings) -> (Vec<Named>, bool) {
        let candidates = self.candidates().await;
        let role = self.role().await;
        let mut devices = settings.devices.clone();
        if role == Role::Run {
            let cluster = match self.cluster.name().await {
                Some(name) => label(&name),
                None => host_label(),
            };
            for (service, device) in devices.iter_mut() {
                let hostname = match service == PANEL {
                    true => cluster.clone(),
                    false => label(&format!("{cluster}-{service}")),
                };
                let reach = candidates.get(service).copied();
                *device = match self.keep_device(service, &hostname, reach).await {
                    Ok(device) => device,
                    Err(error) => {
                        tracing::warn!(%error, service, "keeping a service on the tailnet");
                        Device {
                            problem: Some("container_failed".into()),
                            ..Device::default()
                        }
                    }
                };
            }
            self.share(&devices).await;
        }
        let local = match role {
            Role::Wait => true,
            role => self.clear_devices(&devices, role == Role::Run).await,
        };
        (named(&devices, &candidates), !devices.is_empty() || local)
    }

    async fn share(&self, devices: &BTreeMap<String, Device>) {
        let mut settings = self.settings().await;
        let mut changed = false;
        for (service, device) in devices {
            if let Some(held) = settings.devices.get_mut(service)
                && held != device
            {
                *held = device.clone();
                changed = true;
            }
        }
        if changed && let Err(error) = self.save(settings).await {
            tracing::debug!(%error, "sharing the tailnet devices");
        }
    }

    async fn keep_device(
        &self,
        service: &str,
        hostname: &str,
        reach: Option<Reach>,
    ) -> Result<Device> {
        let container = format!("{PREFIX}{service}");
        let dir = self.device_dir(service);
        let mut devices = self.devices.lock().await;
        let held = devices.entry(service.to_owned()).or_default();
        if !dir.join(STATE_FILE).exists() {
            self.restore(service, &dir, held).await;
        }
        self.ensure_container(&container, &dir, true).await?;
        let mut status = self.status_in(&container).await?;
        let waiting = matches!(
            status.backend_state.as_str(),
            "NeedsLogin" | "Stopped" | "NoState"
        );
        let key = match waiting {
            true => self.vaults.server_secret(&format!("{KEY}{service}")).await.ok().flatten(),
            false => None,
        };
        if let Some(key) = key {
            held.joined = Some(Instant::now());
            held.named = Some(hostname.to_owned());
            let flag = format!("--hostname={hostname}");
            let joined = self
                .up_with_key(&container, &dir, &["up", &flag, "--accept-dns=false"], &key)
                .await;
            held.refused = joined.is_err();
            if let Err(error) = self
                .vaults
                .delete_secret_in(SERVER, "", &format!("{KEY}{service}"))
                .await
            {
                tracing::debug!(%error, service, "forgetting a used auth key");
            }
            status = self.status_in(&container).await?;
        }
        if held.refused && waiting {
            return Ok(Device {
                problem: Some("key_refused".into()),
                ..Device::default()
            });
        }
        if matches!(
            status.backend_state.as_str(),
            "NeedsLogin" | "Stopped" | "NoState"
        ) && status.login_url().is_none()
            && !held.joined.is_some_and(|at| at.elapsed() < JOIN_RETRY)
        {
            held.joined = Some(Instant::now());
            held.named = Some(hostname.to_owned());
            let flag = format!("--hostname={hostname}");
            self.docker(&[
                "exec",
                "--detach",
                &container,
                "tailscale",
                "up",
                &flag,
                "--accept-dns=false",
            ])
            .await?;
            for _ in 0..10 {
                sleep(Duration::from_millis(500)).await;
                status = self.status_in(&container).await?;
                if status.login_url().is_some() || status.backend_state == "Running" {
                    break;
                }
            }
        }
        match status.backend_state.as_str() {
            "Running" => {}
            "NeedsMachineAuth" => {
                return Ok(Device {
                    problem: Some("needs_approval".into()),
                    ..Device::default()
                });
            }
            _ => {
                return Ok(Device {
                    login_url: status.login_url(),
                    ..Device::default()
                });
            }
        }
        self.rename(&container, hostname, &status, held).await;
        self.persist(service, &dir, held).await;
        let Some(host) = status.dns_name() else {
            return Ok(Device::default());
        };
        let problem = match reach {
            None => Some("service_missing".into()),
            Some(reach) => self.serve(service, &container, reach, held).await.err(),
        };
        Ok(Device {
            host: Some(host),
            login_url: None,
            problem,
        })
    }

    async fn rename(&self, container: &str, hostname: &str, status: &Status, held: &mut Held) {
        if held.named.as_deref() == Some(hostname) {
            return;
        }
        held.named = Some(hostname.to_owned());
        if status
            .me
            .as_ref()
            .is_some_and(|me| me.host_name == hostname)
        {
            return;
        }
        let flag = format!("--hostname={hostname}");
        if let Err(error) = self.cli_in(container, &["set", &flag]).await {
            tracing::warn!(%error, hostname, "renaming a tailnet device");
        }
    }

    async fn serve(
        &self,
        service: &str,
        container: &str,
        reach: Reach,
        held: &mut Held,
    ) -> std::result::Result<(), String> {
        let (want, port, target) = match reach {
            Reach::Web => (
                "--https=443".to_owned(),
                443,
                format!("http://{}", self.serve_to),
            ),
            Reach::Database(port) => {
                let local = self.forward(service, port).await.map_err(|error| {
                    tracing::warn!(%error, service, "listening for the tailnet");
                    "serve_failed".to_owned()
                })?;
                (
                    format!("--tcp={port}"),
                    port,
                    format!("tcp://127.0.0.1:{local}"),
                )
            }
        };
        let served = format!("{want} {target}");
        if held.served.as_deref() == Some(&served) {
            return Ok(());
        }
        if let Some((at, problem)) = &held.failed
            && at.elapsed() < SERVE_RETRY
        {
            return Err(problem.clone());
        }
        let applied = timeout(
            CLI_WAIT,
            self.cli_in(container, &["serve", "--bg", "--yes", &want, &target]),
        )
        .await
        .unwrap_or_else(|_| Err(AppError::internal("tailscale serve timed out")));
        match applied {
            Ok(_) => {
                held.served = Some(served);
                held.failed = None;
                Ok(())
            }
            Err(error) => {
                tracing::warn!(%error, service, port, "serving on the tailnet");
                let problem = serve_problem(&error);
                held.failed = Some((Instant::now(), problem.clone()));
                Err(problem)
            }
        }
    }

    async fn restore(&self, service: &str, dir: &Path, held: &mut Held) {
        match self.vaults.server_secret(&secret(service)).await {
            Ok(Some(text)) => {
                let written = fs::create_dir_all(dir)
                    .and_then(|()| innos::write_private(&dir.join(STATE_FILE), &text));
                match written {
                    Ok(()) => held.saved = Some(text),
                    Err(error) => tracing::warn!(%error, service, "restoring a tailnet device"),
                }
                if let Ok(Some(certs)) = self.vaults.server_secret(&format!("{CERTS}{service}")).await {
                    match write_certs(dir, &certs) {
                        Ok(()) => held.certs = Some(certs),
                        Err(error) => tracing::warn!(%error, service, "restoring tailnet certificates"),
                    }
                }
            }
            Ok(None) => {}
            Err(error) => tracing::debug!(%error, service, "no saved tailnet device"),
        }
    }

    async fn persist(&self, service: &str, dir: &Path, held: &mut Held) {
        if let Some(certs) = read_certs(dir).filter(|certs| held.certs.as_ref() != Some(certs)) {
            match self
                .vaults
                .set_secret_in(SERVER, "", &format!("{CERTS}{service}"), &certs)
                .await
            {
                Ok(()) => held.certs = Some(certs),
                Err(error) => tracing::debug!(%error, service, "saving tailnet certificates"),
            }
        }
        let Ok(text) = fs::read_to_string(dir.join(STATE_FILE)) else {
            return;
        };
        if held.saved.as_deref() == Some(text.as_str()) {
            return;
        }
        match self
            .vaults
            .set_secret_in(SERVER, "", &secret(service), &text)
            .await
        {
            Ok(()) => held.saved = Some(text),
            Err(error) => tracing::debug!(%error, service, "saving a tailnet device"),
        }
    }

    async fn clear_devices(&self, devices: &BTreeMap<String, Device>, running: bool) -> bool {
        let listed = match self
            .docker(&[
                "ps",
                "--all",
                "--filter",
                &format!("name=^{PREFIX}"),
                "--format",
                "{{.Names}}",
            ])
            .await
        {
            Ok(listed) => String::from_utf8_lossy(&listed).into_owned(),
            Err(error) => {
                tracing::warn!(%error, "listing tailnet devices");
                return true;
            }
        };
        let mut stale: BTreeSet<String> = listed
            .lines()
            .filter_map(|line| line.trim().strip_prefix(PREFIX))
            .map(str::to_owned)
            .collect();
        if let Ok(dirs) = fs::read_dir(self.device_root()) {
            stale.extend(
                dirs.flatten()
                    .filter_map(|entry| entry.file_name().into_string().ok()),
            );
        }
        stale.retain(|service| !running || !devices.contains_key(service));
        for service in &stale {
            let container = format!("{PREFIX}{service}");
            if running {
                let _ = timeout(CLI_WAIT, self.cli_in(&container, &["logout"])).await;
            }
            let _ = self.docker(&["rm", "--force", &container]).await;
            if let Err(error) = fs::remove_dir_all(self.device_dir(service))
                && error.kind() != io::ErrorKind::NotFound
            {
                tracing::warn!(%error, service, "removing a tailnet device");
            }
            self.devices.lock().await.remove(service);
            self.forwards.lock().unwrap().remove(service);
            for kind in [SECRET, CERTS, KEY].into_iter().filter(|_| running) {
                let name = format!("{kind}{service}");
                if let Err(error) = self.vaults.delete_secret_in(SERVER, "", &name).await {
                    tracing::debug!(%error, service, "forgetting a tailnet device");
                }
            }
        }
        if running {
            self.sweep(devices).await;
        } else {
            self.forwards.lock().unwrap().clear();
        }
        running && !devices.is_empty()
    }

    async fn sweep(&self, devices: &BTreeMap<String, Device>) {
        {
            let mut swept = self.swept.lock().unwrap();
            if swept.is_some_and(|at| at.elapsed() < SWEEP_EVERY) {
                return;
            }
            *swept = Some(Instant::now());
        }
        let Ok(Some(names)) = self.vaults.shared_secrets().await else {
            return;
        };
        for named in names {
            let Some(service) = [SECRET, CERTS, KEY]
                .iter()
                .find_map(|kind| named.name.strip_prefix(kind))
            else {
                continue;
            };
            if !devices.contains_key(service)
                && let Err(error) = self.vaults.delete_secret_in(SERVER, "", &named.name).await
            {
                tracing::debug!(%error, service, "forgetting a tailnet device");
            }
        }
    }

    pub(super) async fn candidates(&self) -> BTreeMap<String, Reach> {
        let mut found = BTreeMap::new();
        match self.services.list().await {
            Ok(list) => found.extend(
                list.iter()
                    .filter(|service| !service.background() && service.port().is_some())
                    .map(|service| (service.name().to_owned(), Reach::Web)),
            ),
            Err(error) => tracing::debug!(%error, "listing services for the tailnet"),
        }
        let spec = self.cluster.deploy_reading().await.or_default();
        for (name, wanted) in &spec.services {
            let shown = matches!(wanted.kind, Kind::Shown);
            let reach = match (&wanted.database, &wanted.source) {
                (Some(database), _) => match database.engine {
                    Engine::Redis => None,
                    engine => Some(Reach::Database(engine.port())),
                },
                (None, Source::Store(_)) if shown => Some(Reach::Web),
                (None, Source::Container(_)) if shown && wanted.port().is_some() => {
                    Some(Reach::Web)
                }
                _ => None,
            };
            match reach {
                Some(reach) => found.insert(name.clone(), reach),
                None => found.remove(name),
            };
        }
        if self.cluster.in_cluster() {
            found.insert(PANEL.to_owned(), Reach::Web);
        }
        found
    }

    async fn forward(&self, service: &str, port: u16) -> Result<u16> {
        if let Some(forward) = self.forwards.lock().unwrap().get(service)
            && !forward.task.is_finished()
        {
            return Ok(forward.local);
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let local = listener.local_addr()?.port();
        let (services, cluster) = (self.services.clone(), self.cluster.clone());
        let name = service.to_owned();
        let task = tokio::spawn(async move {
            let turn = Arc::new(AtomicUsize::new(0));
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let (services, cluster, turn, name) = (
                    services.clone(),
                    cluster.clone(),
                    turn.clone(),
                    name.clone(),
                );
                tokio::spawn(async move {
                    let round = services.round(&name);
                    let carried = async {
                        let upstream =
                            crate::mesh::open_with(&cluster, &services, &name, port, &turn, false)
                                .await?;
                        let carrying = crate::handover::Carrying::new(Box::new(socket), upstream);
                        services.carry(&name, false, round, carrying).await
                    };
                    if let Err(error) = carried.await {
                        tracing::debug!(%error, service = name, "a tailnet connection");
                    }
                });
            }
        });
        self.forwards
            .lock()
            .unwrap()
            .insert(service.to_owned(), Forward { local, task });
        Ok(local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_show_their_state_next_to_services_not_yet_added() {
        let mut devices = BTreeMap::new();
        devices.insert(
            "web".to_owned(),
            Device {
                host: Some("lab-web.tail1.ts.net".into()),
                ..Device::default()
            },
        );
        devices.insert(
            "main".to_owned(),
            Device {
                login_url: Some("https://login.tailscale.com/a/1".into()),
                ..Device::default()
            },
        );
        devices.insert(
            "gone".to_owned(),
            Device {
                host: Some("lab-gone.tail1.ts.net".into()),
                problem: Some("service_missing".into()),
                ..Device::default()
            },
        );
        let candidates = BTreeMap::from([
            ("web".to_owned(), Reach::Web),
            ("main".to_owned(), Reach::Database(5432)),
            ("wiki".to_owned(), Reach::Web),
        ]);
        let named = named(&devices, &candidates);
        let state = |service: &str| named.iter().find(|n| n.service == service).unwrap();
        assert_eq!(named.len(), 4);
        assert_eq!(state("web").state, Naming::Ready);
        assert_eq!(state("main").state, Naming::NeedsLogin);
        assert_eq!(state("main").port, Some(5432));
        assert_eq!(state("gone").state, Naming::Failed);
        assert_eq!(state("wiki").state, Naming::Off);
    }

    #[test]
    fn the_control_panel_is_listed_apart_from_services() {
        let candidates = BTreeMap::from([(PANEL.to_owned(), Reach::Web), ("web".to_owned(), Reach::Web)]);
        let (panel, services) = split(named(&BTreeMap::new(), &candidates));
        assert_eq!(panel.map(|p| p.state), Some(Naming::Off));
        assert_eq!(services.len(), 1);
    }

    #[test]
    fn certificates_move_with_the_device() {
        let root = std::env::temp_dir().join(format!("innos-tailnet-certs-{}", std::process::id()));
        let (from, to) = (root.join("from"), root.join("to"));
        assert_eq!(read_certs(&from), None);
        fs::create_dir_all(from.join("certs")).unwrap();
        fs::write(from.join("certs/lab.tail1.ts.net.crt"), "chain").unwrap();
        let text = read_certs(&from).unwrap();
        write_certs(&to, &text).unwrap();
        assert_eq!(read_certs(&to), Some(text));
        write_certs(&to, r#"{"../escape":"x"}"#).unwrap();
        assert!(!to.join("escape").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn serving_without_https_certificates_says_so() {
        let error = AppError::internal("error: HTTPS is not enabled for your tailnet");
        assert_eq!(serve_problem(&error), "https_off");
        assert_eq!(serve_problem(&AppError::internal("no")), "serve_failed");
    }
}
