mod devices;

use std::{
    collections::BTreeMap,
    fmt, fs, io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{Mutex, watch},
    time::{sleep, timeout},
};

use innos::{
    error::{AppError, Result},
    vault::Vaults,
};

use crate::{cluster::Cluster, services::Services, tls::Tls};

pub const IMAGE: &str = "tailscale/tailscale:v1.104.7@sha256:72c1e19e0aedca96b8533bbb0b4368564410ff20b17e53b804eb6c1f04a31be4";
const CONTAINER: &str = "innos-tailscale";
pub(crate) const SPEC_LABEL: &str = "innos.tailscale";
const STATE: &str = "/var/lib/tailscale";
const SOCKET: &str = "/run/tailscale/tailscaled.sock";
const STATUS_WAIT: Duration = Duration::from_secs(5);
const KEY_FILE: &str = "auth-key";
const EVERY: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(60);
const CERT_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const CERT_RETRY: Duration = Duration::from_secs(10 * 60);
const LOGIN_WAIT: Duration = Duration::from_secs(15);
const JOIN_RETRY: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    on: bool,
    devices: BTreeMap<String, Device>,
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("on", &self.on)
            .field("devices", &self.devices.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    host: Option<String>,
    login_url: Option<String>,
    problem: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Off,
    Starting,
    NeedsLogin,
    NeedsApproval,
    Stopped,
    Connected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Naming {
    Off,
    Starting,
    NeedsLogin,
    Ready,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Named {
    pub service: String,
    pub port: Option<u16>,
    pub host: Option<String>,
    pub login_url: Option<String>,
    pub state: Naming,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub on: bool,
    pub phase: Phase,
    pub login_url: Option<String>,
    pub ip: Option<Ipv4Addr>,
    pub name: Option<String>,
    pub https: bool,
    pub services: Vec<Named>,
    /// One name for the control panel that follows the cluster's lead.
    pub panel: Option<Named>,
    pub problem: Option<&'static str>,
}

impl Snapshot {
    pub fn connected(&self) -> bool {
        self.phase == Phase::Connected && self.ip.is_some()
    }

    pub fn magic(&self) -> Option<&str> {
        self.name
            .as_deref()
            .filter(|_| self.https && self.connected())
    }

    pub fn shared_panel(&self) -> Option<&str> {
        self.panel
            .as_ref()
            .filter(|named| named.state == Naming::Ready)
            .and_then(|named| named.host.as_deref())
    }

    pub fn panel_host(&self) -> Option<&str> {
        self.shared_panel().or_else(|| self.magic())
    }

    pub fn is_panel(&self, host: &str) -> bool {
        self.magic() == Some(host) || self.shared_panel() == Some(host)
    }

    pub fn service_at(&self, host: &str) -> Option<&str> {
        self.services
            .iter()
            .find(|named| named.state == Naming::Ready && named.host.as_deref() == Some(host))
            .map(|named| named.service.as_str())
    }

    pub fn host_of(&self, service: &str) -> Option<&str> {
        self.services
            .iter()
            .find(|named| named.service == service && named.state == Naming::Ready)
            .and_then(|named| named.host.as_deref())
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Status {
    #[serde(rename = "BackendState")]
    backend_state: String,
    #[serde(rename = "AuthURL")]
    auth_url: String,
    #[serde(rename = "TailscaleIPs")]
    ips: Option<Vec<IpAddr>>,
    #[serde(rename = "Self")]
    me: Option<Peer>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Peer {
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "HostName")]
    host_name: String,
}

impl Status {
    fn login_url(&self) -> Option<String> {
        Some(self.auth_url.clone())
            .filter(|url| self.backend_state == "NeedsLogin" && url.starts_with("https://"))
    }

    fn dns_name(&self) -> Option<String> {
        self.me
            .as_ref()
            .map(|me| me.dns_name.trim_end_matches('.').to_ascii_lowercase())
            .filter(|name| !name.is_empty())
    }
}

#[derive(Default)]
struct Loop {
    joined: Option<Instant>,
    join_problem: Option<&'static str>,
    cert: Option<(String, Instant)>,
    named: Option<String>,
    https: bool,
}

pub struct Tailscale {
    dir: PathBuf,
    services: Arc<Services>,
    cluster: Arc<Cluster>,
    vaults: Arc<Vaults>,
    pub tls: Arc<Tls>,
    serve_to: SocketAddr,
    pub snapshot: watch::Sender<Snapshot>,
    pub port_problem: watch::Sender<Option<&'static str>>,
    wake: watch::Sender<()>,
    acting: Mutex<()>,
    state: Mutex<Loop>,
    devices: Mutex<BTreeMap<String, devices::Held>>,
    forwards: std::sync::Mutex<BTreeMap<String, devices::Forward>>,
    swept: std::sync::Mutex<Option<Instant>>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn split_pem(text: &str) -> (String, String) {
    let (mut chain, mut key, mut block) = (String::new(), String::new(), String::new());
    for line in text.lines() {
        if line.starts_with("-----BEGIN ") {
            block.clear();
        }
        block.push_str(line);
        block.push('\n');
        if line.starts_with("-----END ") {
            if line.contains("PRIVATE KEY") {
                key.push_str(&block);
            } else {
                chain.push_str(&block);
            }
            block.clear();
        }
    }
    (chain, key)
}

fn label(text: &str) -> String {
    let mut label = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            label.push(c.to_ascii_lowercase());
        } else if !label.is_empty() && !label.ends_with('-') {
            label.push('-');
        }
    }
    label.truncate(63);
    let label = label.trim_matches('-');
    if label.is_empty() {
        "innos".into()
    } else {
        label.into()
    }
}

fn host_label() -> String {
    let host = sysinfo::System::host_name().unwrap_or_default();
    label(host.split('.').next().unwrap_or_default())
}

fn refused() -> AppError {
    AppError::Api(StatusCode::BAD_REQUEST, "tailscale_key_refused")
}

fn phase(backend: &str) -> Phase {
    match backend {
        "Running" => Phase::Connected,
        "NeedsLogin" => Phase::NeedsLogin,
        "NeedsMachineAuth" => Phase::NeedsApproval,
        "Stopped" => Phase::Stopped,
        _ => Phase::Starting,
    }
}

impl Tailscale {
    pub fn new(
        data_dir: &std::path::Path,
        services: Arc<Services>,
        cluster: Arc<Cluster>,
        vaults: Arc<Vaults>,
        tls: Arc<Tls>,
        serve_to: SocketAddr,
    ) -> Self {
        Self {
            dir: data_dir.join("tailscale"),
            services,
            cluster,
            vaults,
            tls,
            serve_to,
            snapshot: watch::Sender::default(),
            port_problem: watch::Sender::new(None),
            wake: watch::Sender::new(()),
            acting: Mutex::default(),
            state: Mutex::default(),
            devices: Mutex::default(),
            forwards: std::sync::Mutex::default(),
            swept: std::sync::Mutex::default(),
        }
    }

    fn local_settings(&self) -> Settings {
        fs::read(self.dir.join("settings.json"))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    fn save_local(&self, settings: &Settings) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let text = serde_json::to_string(settings).map_err(AppError::internal)?;
        innos::write_private(&self.dir.join("settings.json"), &text)?;
        Ok(())
    }

    async fn settings(&self) -> Settings {
        let local = self.local_settings();
        match self.cluster.tailscale().await {
            None => local,
            Some(Some(shared)) => {
                if shared != local
                    && let Err(error) = self.save_local(&shared)
                {
                    tracing::warn!(%error, "saving the cluster's Tailscale settings");
                }
                shared
            }
            Some(None) => {
                if local != Settings::default()
                    && let Err(error) = self.cluster.set_tailscale(local.clone()).await
                {
                    tracing::debug!(%error, "sharing the Tailscale settings with the cluster");
                }
                local
            }
        }
    }

    async fn save(&self, settings: Settings) -> Result<Settings> {
        self.save_local(&settings)?;
        if self.cluster.me().await.is_some() {
            self.cluster.set_tailscale(settings.clone()).await?;
        }
        Ok(settings)
    }

    fn state_dir(&self) -> PathBuf {
        self.dir.join("state")
    }

    async fn docker(&self, args: &[&str]) -> Result<Vec<u8>> {
        self.services.docker(args).await
    }

    async fn cli_in(&self, container: &str, args: &[&str]) -> Result<Vec<u8>> {
        let mut full = vec!["exec", container, "tailscale"];
        full.extend_from_slice(args);
        self.docker(&full).await
    }

    async fn cli(&self, args: &[&str]) -> Result<Vec<u8>> {
        self.cli_in(CONTAINER, args).await
    }

    async fn ensure_container(&self, name: &str, state: &Path, userspace: bool) -> Result<()> {
        fs::create_dir_all(state)?;
        let state = state.to_string_lossy().into_owned();
        let spec = hex(&crate::visits::sha256(&format!(
            "{IMAGE}\n{state}\n{userspace}"
        )));
        if let Some(have) = self.services.docker_api().named(name).await? {
            if have.labels.get(SPEC_LABEL) != Some(&spec) {
                self.docker(&["rm", "--force", name]).await?;
            } else if have.state == "running" {
                return Ok(());
            } else {
                return self.docker(&["start", name]).await.map(drop);
            }
        }
        let volume = format!("{state}:{STATE}");
        let label = format!("{SPEC_LABEL}={spec}");
        let state_file = format!("--state={STATE}/tailscaled.state");
        let state_dir = format!("--statedir={STATE}");
        let mut args = vec!["run", "--detach", "--name", name, "--network", "host"];
        if !userspace {
            args.extend([
                "--cap-add",
                "NET_ADMIN",
                "--cap-add",
                "NET_RAW",
                "--device",
                "/dev/net/tun:/dev/net/tun",
            ]);
        }
        args.extend([
            "--volume",
            &volume,
            "--restart",
            "unless-stopped",
            "--label",
            &label,
            "--entrypoint",
            "tailscaled",
            IMAGE,
            &state_file,
            &state_dir,
        ]);
        if userspace {
            args.push("--tun=userspace-networking");
        }
        self.docker(&args).await?;
        for _ in 0..20 {
            if self.cli_in(name, &["status", "--json"]).await.is_ok() {
                break;
            }
            sleep(Duration::from_millis(250)).await;
        }
        Ok(())
    }

    async fn status_in(&self, container: &str) -> Result<Status> {
        if let Some(status) = self.status_over_socket(container).await {
            return Ok(status);
        }
        let out = self.cli_in(container, &["status", "--json"]).await?;
        serde_json::from_slice(&out).map_err(AppError::internal)
    }

    async fn status_over_socket(&self, container: &str) -> Option<Status> {
        let about = self.services.docker_api().inspect(container).await.ok()?;
        let pid = about["State"]["Pid"].as_u64().filter(|pid| *pid > 0)?;
        let socket = PathBuf::from(format!("/proc/{pid}/root{SOCKET}"));
        let asked = crate::docker::ask(&socket, "local-tailscaled.sock", "/localapi/v0/status?peers=false", STATUS_WAIT).await;
        asked.inspect_err(|error| tracing::debug!(error, container, "asking tailscaled for its status")).ok()
    }

    fn show(&self, snapshot: Snapshot) {
        self.snapshot.send_if_modified(|held| {
            let changed = *held != snapshot;
            if changed {
                innos::changes::emit(&["tailscale", "services"]);
            }
            *held = snapshot;
            changed
        });
    }

    pub fn view(&self) -> Snapshot {
        self.snapshot.borrow().clone()
    }

    fn read(&self, status: &Status, settings: &Settings) -> Snapshot {
        Snapshot {
            on: settings.on,
            phase: phase(&status.backend_state),
            login_url: status.login_url(),
            ip: status.ips.iter().flatten().find_map(|ip| match ip {
                IpAddr::V4(ip) => Some(*ip),
                IpAddr::V6(_) => None,
            }),
            name: status.dns_name(),
            ..Snapshot::default()
        }
    }

    async fn up(&self, key: Option<&str>) -> Result<()> {
        let hostname = format!("--hostname={}", host_label());
        let args = ["up", "--reset", &hostname, "--accept-dns=false"];
        let Some(key) = key else {
            let mut detached = vec!["exec", "--detach", CONTAINER, "tailscale"];
            detached.extend_from_slice(&args);
            return self.docker(&detached).await.map(drop);
        };
        self.up_with_key(CONTAINER, &self.state_dir(), &args, key).await
    }

    async fn up_with_key(&self, container: &str, dir: &Path, args: &[&str], key: &str) -> Result<()> {
        let file = dir.join(KEY_FILE);
        innos::write_private(&file, key)?;
        let pointer = format!("--auth-key=file:{STATE}/{KEY_FILE}");
        let mut keyed = args.to_vec();
        keyed.extend([pointer.as_str(), "--timeout=60s"]);
        let result = timeout(Duration::from_secs(75), self.cli_in(container, &keyed)).await;
        if let Err(error) = fs::remove_file(&file)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "removing the Tailscale key file");
        }
        match result {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => {
                tracing::warn!(%error, "joining the tailnet");
                Err(refused())
            }
            Err(_) => Err(refused()),
        }
    }

    pub async fn connect(&self, key: Option<String>) -> Result<Snapshot> {
        let _acting = self.acting.lock().await;
        let key = key
            .map(|key| key.trim().to_owned())
            .filter(|key| !key.is_empty());
        if key.as_deref().is_some_and(|key| !key.starts_with("tskey-")) {
            return Err(refused());
        }
        let mut settings = self.settings().await;
        settings.on = true;
        let settings = self.save(settings).await?;
        self.ensure_container(CONTAINER, &self.state_dir(), false)
            .await?;
        self.up(key.as_deref()).await?;
        self.state.lock().await.joined = Some(Instant::now());
        let deadline = Instant::now() + LOGIN_WAIT;
        loop {
            let snapshot = match self.status_in(CONTAINER).await {
                Ok(status) => self.read(&status, &settings),
                Err(_) => Snapshot::default(),
            };
            if snapshot.login_url.is_some() || snapshot.connected() || Instant::now() > deadline {
                self.wake.send_replace(());
                let held = self.view();
                return Ok(Snapshot {
                    https: held.https,
                    services: held.services,
                    panel: held.panel,
                    ..snapshot
                });
            }
            sleep(Duration::from_millis(500)).await;
        }
    }

    pub async fn disconnect(&self) -> Result<()> {
        let _acting = self.acting.lock().await;
        let mut settings = self.settings().await;
        settings.on = false;
        self.save(settings).await?;
        self.teardown().await;
        self.wake.send_replace(());
        Ok(())
    }

    async fn teardown(&self) {
        let _ = self.cli(&["logout"]).await;
        let _ = self.docker(&["rm", "--force", CONTAINER]).await;
        if let Err(error) = fs::remove_dir_all(self.state_dir())
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "removing the Tailscale state");
        }
        *self.state.lock().await = Loop::default();
        self.tls.clear_magic();
    }

    pub async fn run(self: Arc<Self>) {
        let mut wake = self.wake.subscribe();
        loop {
            wake.mark_unchanged();
            let busy = self.tick().await;
            let changed = self.cluster.tailscale_changed();
            tokio::select! {
                () = sleep(if busy { EVERY } else { IDLE }) => {}
                _ = wake.changed() => {}
                () = changed => {}
            }
        }
    }

    async fn tick(&self) -> bool {
        let _acting = self.acting.lock().await;
        let settings = self.settings().await;
        let mut snapshot = match self.machine(&settings).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(%error, "keeping Tailscale connected");
                Snapshot {
                    on: settings.on,
                    problem: Some("container_failed"),
                    ..Snapshot::default()
                }
            }
        };
        let (services, busy) = self.keep_devices(&settings).await;
        (snapshot.panel, snapshot.services) = devices::split(services);
        self.show(snapshot);
        settings.on || busy
    }

    async fn machine(&self, settings: &Settings) -> Result<Snapshot> {
        if !settings.on {
            if self.state_dir().exists() {
                self.teardown().await;
            }
            self.tls.clear_magic();
            return Ok(Snapshot::default());
        }
        self.ensure_container(CONTAINER, &self.state_dir(), false)
            .await?;
        let mut status = self.status_in(CONTAINER).await?;
        let mut state = self.state.lock().await;
        if self.join(&mut state, &self.read(&status, settings)).await {
            status = self.status_in(CONTAINER).await?;
        }
        let mut snapshot = self.read(&status, settings);
        if snapshot.connected() {
            self.rename(CONTAINER, &host_label(), &status, &mut state.named).await;
        }
        if snapshot.connected()
            && let Some(name) = &snapshot.name
        {
            self.machine_cert(&mut state, name).await;
        }
        snapshot.https = state.https;
        snapshot.problem = state.join_problem.or(*self.port_problem.borrow());
        Ok(snapshot)
    }

    async fn join(&self, state: &mut Loop, snapshot: &Snapshot) -> bool {
        if state.joined.is_some_and(|at| at.elapsed() < JOIN_RETRY)
            || !matches!(snapshot.phase, Phase::NeedsLogin | Phase::Stopped)
            || snapshot.login_url.is_some()
        {
            return false;
        }
        state.joined = Some(Instant::now());
        state.join_problem = match self.up(None).await {
            Ok(()) => None,
            Err(error) => {
                tracing::warn!(%error, "joining the tailnet");
                Some("join_failed")
            }
        };
        true
    }

    async fn machine_cert(&self, state: &mut Loop, name: &str) {
        if state
            .cert
            .as_ref()
            .is_some_and(|(held, next)| held == name && Instant::now() < *next)
        {
            return;
        }
        let issued = self
            .cli(&["cert", "--cert-file=-", "--key-file=-", name])
            .await
            .and_then(|out| {
                let (chain, key) = split_pem(&String::from_utf8_lossy(&out));
                self.tls.set_magic(name, &chain, &key)
            });
        match issued {
            Ok(()) => {
                state.https = true;
                state.cert = Some((name.to_owned(), Instant::now() + CERT_EVERY));
            }
            Err(error) => {
                tracing::info!(%error, name, "no certificate for the tailnet name");
                state.https = false;
                self.tls.clear_magic();
                state.cert = Some((name.to_owned(), Instant::now() + CERT_RETRY));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pem_output_splits_into_chain_and_key() {
        let out = "-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----\n\
                   -----BEGIN CERTIFICATE-----\nBBB\n-----END CERTIFICATE-----\n\
                   -----BEGIN EC PRIVATE KEY-----\nCCC\n-----END EC PRIVATE KEY-----\n";
        let (chain, key) = split_pem(out);
        assert_eq!(chain.matches("BEGIN CERTIFICATE").count(), 2);
        assert!(key.starts_with("-----BEGIN EC PRIVATE KEY-----\nCCC\n"));
        assert!(!chain.contains("PRIVATE"));
    }

    #[test]
    fn hostnames_are_dns_labels() {
        assert_eq!(label("docky"), "docky");
        assert_eq!(label("my_server"), "my-server");
        assert_eq!(label("Home Lab--web"), "home-lab-web");
        assert_eq!(label(""), "innos");
        assert_eq!(label(&"a".repeat(80)).len(), 63);
    }

    #[test]
    fn only_ready_names_are_reachable() {
        let named = |service: &str, state| Named {
            service: service.into(),
            port: None,
            host: Some(format!("lab-{service}.tail1.ts.net")),
            login_url: None,
            state,
            problem: None,
        };
        let snapshot = Snapshot {
            phase: Phase::Connected,
            ip: Some(Ipv4Addr::new(100, 101, 1, 2)),
            name: Some("docky.tail1.ts.net".into()),
            https: true,
            services: vec![named("web", Naming::Ready), named("wiki", Naming::Failed)],
            panel: Some(named("panel", Naming::Ready)),
            ..Snapshot::default()
        };
        assert_eq!(snapshot.magic(), Some("docky.tail1.ts.net"));
        assert_eq!(snapshot.service_at("lab-web.tail1.ts.net"), Some("web"));
        assert_eq!(snapshot.service_at("lab-wiki.tail1.ts.net"), None);
        assert_eq!(snapshot.host_of("web"), Some("lab-web.tail1.ts.net"));
        assert_eq!(snapshot.host_of("wiki"), None);
        assert!(snapshot.is_panel("lab-panel.tail1.ts.net") && snapshot.is_panel("docky.tail1.ts.net"));
        assert!(!snapshot.is_panel("lab-web.tail1.ts.net"));
        let offline = Snapshot {
            phase: Phase::NeedsLogin,
            ..snapshot
        };
        assert_eq!(offline.magic(), None);
    }

    #[test]
    fn settings_never_print_login_links() {
        let mut settings = Settings::default();
        settings.devices.insert(
            "web".into(),
            Device {
                login_url: Some("https://login.tailscale.com/a/secret".into()),
                ..Device::default()
            },
        );
        let printed = format!("{settings:?}");
        assert!(printed.contains("web") && !printed.contains("secret"));
    }
}
