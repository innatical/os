mod api;

use std::{
    collections::BTreeMap,
    fmt, fs, io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::{
    net::TcpListener,
    sync::{Mutex, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};

use innos::error::{AppError, Result};

use crate::{cluster::Cluster, services::Services, tls::Tls};

pub const IMAGE: &str = "tailscale/tailscale:v1.104.7@sha256:72c1e19e0aedca96b8533bbb0b4368564410ff20b17e53b804eb6c1f04a31be4";
const CONTAINER: &str = "innos-tailscale";
pub(crate) const SPEC_LABEL: &str = "innos.tailscale";
const STATE: &str = "/var/lib/tailscale";
const KEY_FILE: &str = "auth-key";
const EVERY: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(60);
const SERVICES_EVERY: Duration = Duration::from_secs(60);
const CERT_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const CERT_RETRY: Duration = Duration::from_secs(10 * 60);
const LOGIN_WAIT: Duration = Duration::from_secs(15);
const JOIN_RETRY: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    on: bool,
    automation: Option<Automation>,
    owner: String,
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("on", &self.on)
            .field("automated", &self.automation.is_some())
            .field("owner", &self.owner)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Automation {
    pub client_id: String,
    pub client_secret: String,
    pub tag: String,
}

impl Automation {
    fn key(&self) -> String {
        format!("{}?preauthorized=true&ephemeral=false", self.client_secret)
    }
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
    Setting,
    Approval,
    Ready,
    Taken,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Named {
    pub service: String,
    pub host: Option<String>,
    pub state: Naming,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub on: bool,
    pub phase: Phase,
    pub login_url: Option<String>,
    pub ip: Option<Ipv4Addr>,
    pub name: Option<String>,
    pub https: bool,
    pub tagged: bool,
    pub tag: Option<String>,
    pub automated: bool,
    pub services: Vec<Named>,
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

    pub fn service_at(&self, host: &str) -> Option<&str> {
        self.services
            .iter()
            .find(|named| named.host.as_deref() == Some(host))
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
    #[serde(rename = "MagicDNSSuffix")]
    suffix: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Peer {
    #[serde(rename = "ID")]
    id: String,
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "Tags")]
    tags: Option<Vec<String>>,
}

#[derive(Default)]
struct Loop {
    joined: Option<Instant>,
    join_problem: Option<&'static str>,
    cert: Option<(String, Instant)>,
    https: bool,
    served: Option<BTreeMap<String, String>>,
    tcp: BTreeMap<String, u16>,
    services_at: Option<Instant>,
    named: Vec<Named>,
    problem: Option<&'static str>,
}

pub struct Tailscale {
    dir: PathBuf,
    services: Arc<Services>,
    cluster: Arc<Cluster>,
    pub tls: Arc<Tls>,
    serve_to: SocketAddr,
    api: api::Api,
    pub snapshot: watch::Sender<Snapshot>,
    pub port_problem: watch::Sender<Option<&'static str>>,
    wake: watch::Sender<()>,
    acting: Mutex<()>,
    state: Mutex<Loop>,
    forwards: std::sync::Mutex<BTreeMap<String, Forward>>,
}

struct Forward {
    local: u16,
    task: JoinHandle<()>,
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.task.abort();
    }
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

fn label(address: &str) -> String {
    let label: String = address
        .split('.')
        .next()
        .unwrap_or_default()
        .bytes()
        .filter(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .map(|b| b.to_ascii_lowercase() as char)
        .collect();
    let label = label.trim_matches('-');
    if label.is_empty() {
        "innos".into()
    } else {
        label.into()
    }
}

fn host_label() -> String {
    label(&sysinfo::System::host_name().unwrap_or_default())
}

fn valid_tag(tag: &str) -> bool {
    tag.strip_prefix("tag:").is_some_and(|name| {
        (1..=63).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn refused() -> AppError {
    AppError::Api(StatusCode::BAD_REQUEST, "tailscale_key_refused")
}

impl Tailscale {
    pub fn new(
        data_dir: &std::path::Path,
        services: Arc<Services>,
        cluster: Arc<Cluster>,
        tls: Arc<Tls>,
        serve_to: SocketAddr,
    ) -> Result<Self> {
        let http = innos::cloud::http_client(None).map_err(AppError::internal)?;
        Ok(Self {
            dir: data_dir.join("tailscale"),
            services,
            cluster,
            tls,
            serve_to,
            api: api::Api::new(http),
            snapshot: watch::Sender::default(),
            port_problem: watch::Sender::new(None),
            wake: watch::Sender::new(()),
            acting: Mutex::default(),
            state: Mutex::default(),
            forwards: std::sync::Mutex::default(),
        })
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

    async fn save(&self, mut settings: Settings) -> Result<Settings> {
        if settings.owner.is_empty() {
            settings.owner = crate::visits::random()?;
        }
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

    async fn cli(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut full = vec!["exec", CONTAINER, "tailscale"];
        full.extend_from_slice(args);
        self.docker(&full).await
    }

    async fn ensure(&self) -> Result<()> {
        let state = self.state_dir();
        fs::create_dir_all(&state)?;
        let state = state.to_string_lossy().into_owned();
        let spec = hex(&crate::visits::sha256(&format!("{IMAGE}\n{state}")));
        let format = format!("{{{{.Label \"{SPEC_LABEL}\"}}}}\t{{{{.State}}}}");
        let listed = self
            .docker(&[
                "ps",
                "--all",
                "--filter",
                &format!("name=^{CONTAINER}$"),
                "--format",
                &format,
            ])
            .await?;
        let listed = String::from_utf8_lossy(&listed);
        let mut parts = listed.trim().split('\t');
        match (parts.next(), parts.next()) {
            (Some(have), Some("running")) if have == spec => return Ok(()),
            (Some(have), Some(_)) if have == spec => {
                self.docker(&["start", CONTAINER]).await?;
                return Ok(());
            }
            (Some(have), _) if !have.is_empty() => {
                self.docker(&["rm", "--force", CONTAINER]).await?;
            }
            _ => {}
        }
        self.docker(&[
            "run",
            "--detach",
            "--name",
            CONTAINER,
            "--network",
            "host",
            "--cap-add",
            "NET_ADMIN",
            "--cap-add",
            "NET_RAW",
            "--device",
            "/dev/net/tun:/dev/net/tun",
            "--volume",
            &format!("{state}:{STATE}"),
            "--restart",
            "unless-stopped",
            "--label",
            &format!("{SPEC_LABEL}={spec}"),
            "--entrypoint",
            "tailscaled",
            IMAGE,
            &format!("--state={STATE}/tailscaled.state"),
            &format!("--statedir={STATE}"),
        ])
        .await?;
        for _ in 0..20 {
            if self.cli(&["status", "--json"]).await.is_ok() {
                break;
            }
            sleep(Duration::from_millis(250)).await;
        }
        Ok(())
    }

    async fn status(&self) -> Result<Status> {
        let out = self.cli(&["status", "--json"]).await?;
        serde_json::from_slice(&out).map_err(AppError::internal)
    }

    fn show(&self, snapshot: Snapshot) {
        self.snapshot.send_if_modified(|held| {
            let changed = *held != snapshot;
            *held = snapshot;
            changed
        });
    }

    pub fn view(&self) -> Snapshot {
        self.snapshot.borrow().clone()
    }

    fn read(&self, status: &Status, settings: &Settings) -> Snapshot {
        let phase = match status.backend_state.as_str() {
            "Running" => Phase::Connected,
            "NeedsLogin" => Phase::NeedsLogin,
            "NeedsMachineAuth" => Phase::NeedsApproval,
            "Stopped" => Phase::Stopped,
            _ => Phase::Starting,
        };
        let me = status.me.as_ref();
        let tag = settings.automation.as_ref().map(|a| a.tag.clone());
        let tags = me.and_then(|me| me.tags.as_deref()).unwrap_or_default();
        Snapshot {
            on: settings.on,
            phase,
            login_url: Some(status.auth_url.clone())
                .filter(|url| phase == Phase::NeedsLogin && url.starts_with("https://")),
            ip: status.ips.iter().flatten().find_map(|ip| match ip {
                IpAddr::V4(ip) => Some(*ip),
                IpAddr::V6(_) => None,
            }),
            name: me
                .map(|me| me.dns_name.trim_end_matches('.').to_ascii_lowercase())
                .filter(|name| !name.is_empty()),
            tagged: tag
                .as_ref()
                .map_or(!tags.is_empty(), |tag| tags.contains(tag)),
            automated: settings.automation.is_some(),
            tag,
            ..Snapshot::default()
        }
    }

    async fn up(&self, key: Option<&str>, tag: Option<&str>, again: bool) -> Result<()> {
        let host = host_label();
        let mut args = vec![
            "up".to_owned(),
            "--reset".into(),
            format!("--hostname={host}"),
            "--accept-dns=false".into(),
        ];
        if let Some(tag) = tag {
            args.push(format!("--advertise-tags={tag}"));
        }
        if again {
            args.push("--force-reauth".into());
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let Some(key) = key else {
            let mut detached = vec!["exec", "--detach", CONTAINER, "tailscale"];
            detached.extend_from_slice(&args);
            return self.docker(&detached).await.map(drop);
        };
        let file = self.state_dir().join(KEY_FILE);
        innos::write_private(&file, key)?;
        let pointer = format!("--auth-key=file:{STATE}/{KEY_FILE}");
        let mut keyed = args.clone();
        keyed.extend([pointer.as_str(), "--timeout=60s"]);
        let result = timeout(Duration::from_secs(75), self.cli(&keyed)).await;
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
        self.ensure().await?;
        let automation = settings.automation.as_ref();
        let tag = automation.map(|a| a.tag.as_str());
        match (key.as_deref(), automation) {
            (Some(key), _) => self.up(Some(key), tag, false).await?,
            (None, Some(automation)) => self.up(Some(&automation.key()), tag, false).await?,
            (None, None) => self.up(None, None, false).await?,
        }
        self.state.lock().await.joined = Some(Instant::now());
        let deadline = Instant::now() + LOGIN_WAIT;
        loop {
            let snapshot = match self.status().await {
                Ok(status) => self.read(&status, &settings),
                Err(_) => Snapshot::default(),
            };
            if snapshot.login_url.is_some() || snapshot.connected() || Instant::now() > deadline {
                self.wake.send_replace(());
                return Ok(Snapshot {
                    https: self.view().https,
                    ..snapshot
                });
            }
            sleep(Duration::from_millis(500)).await;
        }
    }

    pub async fn automate(&self, automation: Option<Automation>) -> Result<Snapshot> {
        let _acting = self.acting.lock().await;
        let mut settings = self.settings().await;
        if let Some(automation) = &automation {
            if !valid_tag(&automation.tag) || automation.client_id.trim().is_empty() {
                return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_tag"));
            }
            self.api.token(automation).await?;
        } else if let Some(old) = &settings.automation {
            self.release_all(old, &settings.owner).await;
        }
        settings.automation = automation.clone();
        let settings = self.save(settings).await?;
        {
            let mut state = self.state.lock().await;
            state.services_at = None;
            state.named.clear();
        }
        if let Some(automation) = &automation
            && settings.on
            && let Ok(status) = self.status().await
            && !self.read(&status, &settings).tagged
        {
            self.up(Some(&automation.key()), Some(&automation.tag), true)
                .await?;
        }
        self.wake.send_replace(());
        Ok(self.view())
    }

    pub async fn disconnect(&self) -> Result<()> {
        let _acting = self.acting.lock().await;
        let mut settings = self.settings().await;
        settings.on = false;
        let settings = self.save(settings).await?;
        self.teardown(&settings).await;
        self.wake.send_replace(());
        Ok(())
    }

    async fn teardown(&self, settings: &Settings) {
        if let Some(automation) = &settings.automation {
            self.release_all(automation, &settings.owner).await;
        }
        let _ = self.cli(&["serve", "reset"]).await;
        let _ = self.cli(&["logout"]).await;
        let _ = self.docker(&["rm", "--force", CONTAINER]).await;
        if let Err(error) = fs::remove_dir_all(self.state_dir())
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "removing the Tailscale state");
        }
        *self.state.lock().await = Loop::default();
        self.forwards.lock().unwrap().clear();
        self.tls.clear_magic();
    }

    async fn release_all(&self, automation: &Automation, owner: &str) {
        let served = self.state.lock().await.served.clone().unwrap_or_default();
        let Ok(token) = self.api.token(automation).await else {
            return;
        };
        let me = self.status().await.ok().and_then(|s| s.me).map(|me| me.id);
        for service in served.values() {
            self.retire(service).await;
            self.release(&token, service, owner, me.as_deref()).await;
        }
    }

    async fn release(&self, token: &str, service: &str, owner: &str, me: Option<&str>) {
        let ours = self.api.comment(token, service).await.ok().flatten();
        if ours.as_deref() != Some(&marker(owner)) {
            return;
        }
        let others = self
            .api
            .hosts(token, service)
            .await
            .map(|hosts| hosts.iter().any(|host| Some(host.id.as_str()) != me))
            .unwrap_or(true);
        if !others && let Err(error) = self.api.delete(token, service).await {
            tracing::warn!(%error, "removing a Tailscale service");
        }
    }

    pub async fn run(self: Arc<Self>) {
        let mut wake = self.wake.subscribe();
        loop {
            wake.mark_unchanged();
            let wait = match self.tick().await {
                Ok(true) => EVERY,
                Ok(false) => IDLE,
                Err(error) => {
                    tracing::warn!(%error, "keeping Tailscale connected");
                    self.snapshot.send_modify(|snapshot| {
                        snapshot.problem = Some("container_failed");
                    });
                    EVERY
                }
            };
            tokio::select! {
                () = sleep(wait) => {}
                _ = wake.changed() => {}
            }
        }
    }

    async fn tick(&self) -> Result<bool> {
        let _acting = self.acting.lock().await;
        let settings = self.settings().await;
        if !settings.on {
            if self.state_dir().exists() {
                self.teardown(&settings).await;
            }
            self.tls.clear_magic();
            self.show(Snapshot::default());
            return Ok(false);
        }
        self.ensure().await?;
        let mut status = self.status().await?;
        let mut state = self.state.lock().await;
        if self
            .join(&mut state, &self.read(&status, &settings), &settings)
            .await
        {
            status = self.status().await?;
        }
        let mut snapshot = self.read(&status, &settings);
        state.problem = None;
        if snapshot.connected() {
            if let Some(name) = &snapshot.name {
                self.machine_cert(&mut state, name).await;
            }
            match &settings.automation {
                Some(automation) if snapshot.tagged => {
                    let me = status.me.as_ref().map_or("", |me| me.id.as_str());
                    self.sync_services(&mut state, automation, me, &status.suffix, &settings.owner)
                        .await;
                }
                Some(_) => {
                    state.named.clear();
                    state.problem = Some("not_tagged");
                }
                None => {
                    for service in state.served.take().unwrap_or_default().values() {
                        self.retire(service).await;
                    }
                    state.named.clear();
                }
            }
        }
        snapshot.https = state.https;
        snapshot.services = state.named.clone();
        snapshot.problem = state
            .problem
            .or(state.join_problem)
            .or(*self.port_problem.borrow());
        self.show(snapshot);
        Ok(true)
    }

    async fn join(&self, state: &mut Loop, snapshot: &Snapshot, settings: &Settings) -> bool {
        if state.joined.is_some_and(|at| at.elapsed() < JOIN_RETRY) {
            return false;
        }
        let joined = match &settings.automation {
            Some(automation) if !snapshot.connected() || !snapshot.tagged => {
                self.up(
                    Some(&automation.key()),
                    Some(&automation.tag),
                    snapshot.connected(),
                )
                .await
            }
            None if matches!(snapshot.phase, Phase::NeedsLogin | Phase::Stopped)
                && snapshot.login_url.is_none() =>
            {
                self.up(None, None, false).await
            }
            _ => return false,
        };
        state.joined = Some(Instant::now());
        state.join_problem = match joined {
            Ok(()) => None,
            Err(error) => {
                tracing::warn!(%error, "joining the tailnet");
                Some("automation_refused")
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

    async fn sync_services(
        &self,
        state: &mut Loop,
        automation: &Automation,
        me: &str,
        suffix: &str,
        owner: &str,
    ) {
        if state
            .services_at
            .is_some_and(|at| at.elapsed() < SERVICES_EVERY)
        {
            return;
        }
        state.services_at = Some(Instant::now());
        let (wanted, databases): (Vec<String>, BTreeMap<String, u16>) = match self.services.list().await {
            Ok(list) => {
                let databases = self.tailnet_databases(&list).await;
                let wanted = list
                    .iter()
                    .filter(|service| !service.background() && service.port().is_some())
                    .filter(|service| !databases.contains_key(service.name()))
                    .map(|service| service.name().to_owned())
                    .collect();
                (wanted, databases)
            }
            Err(error) => {
                tracing::warn!(%error, "listing services for Tailscale");
                return;
            }
        };
        let token = match self.api.token(automation).await {
            Ok(token) => token,
            Err(error) => {
                tracing::warn!(%error, "signing in to the Tailscale API");
                state.problem = Some("automation_refused");
                return;
            }
        };
        if state.served.is_none() {
            state.served = Some(self.hosting().await);
        }
        let mut served = state.served.take().unwrap_or_default();
        let target = format!("http://{}", self.serve_to);
        let mut named = Vec::new();
        for service in &wanted {
            let svc = match served.get(service) {
                Some(svc) => svc.clone(),
                None => match self.claim(&token, service, owner, &automation.tag, "tcp:443").await {
                    Ok(Some(svc)) => {
                        let flag = format!("--service={svc}");
                        if let Err(error) = self
                            .cli(&["serve", "--yes", &flag, "--https=443", &target])
                            .await
                        {
                            tracing::warn!(%error, service, "serving on the tailnet");
                            named.push(Named {
                                service: service.clone(),
                                host: None,
                                state: Naming::Failed,
                            });
                            continue;
                        }
                        served.insert(service.clone(), svc.clone());
                        svc
                    }
                    Ok(None) => {
                        named.push(Named {
                            service: service.clone(),
                            host: None,
                            state: Naming::Taken,
                        });
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(%error, service, "creating a Tailscale service");
                        named.push(Named {
                            service: service.clone(),
                            host: None,
                            state: Naming::Failed,
                        });
                        continue;
                    }
                },
            };
            named.push(self.naming(&token, service, &svc, me, suffix).await);
        }
        for (database, port) in &databases {
            let local = match self.forward(database, *port).await {
                Ok(local) => local,
                Err(error) => {
                    tracing::warn!(%error, database, "listening for the tailnet");
                    named.push(Named {
                        service: database.clone(),
                        host: None,
                        state: Naming::Failed,
                    });
                    continue;
                }
            };
            let svc = match served.get(database) {
                Some(svc) => Some(svc.clone()),
                None => match self
                    .claim(&token, database, owner, &automation.tag, &format!("tcp:{port}"))
                    .await
                {
                    Ok(found) => found,
                    Err(error) => {
                        tracing::warn!(%error, database, "creating a Tailscale service");
                        None
                    }
                },
            };
            let Some(svc) = svc else {
                named.push(Named {
                    service: database.clone(),
                    host: None,
                    state: Naming::Taken,
                });
                continue;
            };
            if state.tcp.get(&svc) != Some(&local) {
                let flag = format!("--service={svc}");
                let tcp = format!("--tcp={port}");
                let target = format!("tcp://127.0.0.1:{local}");
                if let Err(error) = self.cli(&["serve", "--yes", &flag, &tcp, &target]).await {
                    tracing::warn!(%error, database, "serving a database on the tailnet");
                    named.push(Named {
                        service: database.clone(),
                        host: None,
                        state: Naming::Failed,
                    });
                    continue;
                }
                state.tcp.insert(svc.clone(), local);
            }
            served.insert(database.clone(), svc.clone());
            named.push(self.naming(&token, database, &svc, me, suffix).await);
        }
        let gone: Vec<String> = served
            .keys()
            .filter(|service| !wanted.contains(service) && !databases.contains_key(*service))
            .cloned()
            .collect();
        for service in gone {
            if let Some(svc) = served.remove(&service) {
                self.retire(&svc).await;
                self.release(&token, &svc, owner, Some(me)).await;
                state.tcp.remove(&svc);
            }
        }
        self.forwards
            .lock()
            .unwrap()
            .retain(|database, _| databases.contains_key(database));
        state.served = Some(served);
        state.named = named;
    }

    async fn naming(&self, token: &str, service: &str, svc: &str, me: &str, suffix: &str) -> Named {
        let host = format!("{}.{suffix}", svc.trim_start_matches("svc:"));
        let mine = self
            .api
            .hosts(token, svc)
            .await
            .ok()
            .and_then(|hosts| hosts.into_iter().find(|host| host.id == me));
        let state = match mine {
            None => Naming::Setting,
            Some(host) if host.approved => Naming::Ready,
            Some(_) => match self.api.approve(token, svc, me).await {
                Ok(true) => Naming::Ready,
                _ => Naming::Approval,
            },
        };
        Named {
            service: service.to_owned(),
            host: Some(host),
            state,
        }
    }

    async fn tailnet_databases(&self, local: &[crate::services::Service]) -> BTreeMap<String, u16> {
        let spec = self
            .cluster
            .deploy_state()
            .await
            .and_then(|state| state.deployed)
            .and_then(|deployed| crate::deploy::parse_toml(&deployed.source).ok())
            .unwrap_or_default();
        spec.services
            .iter()
            .filter(|(_, wanted)| wanted.tailnet)
            .filter(|(name, _)| local.iter().any(|service| service.name() == name.as_str()))
            .filter_map(|(name, wanted)| Some((name.clone(), wanted.database.as_ref()?.engine.port())))
            .collect()
    }

    async fn forward(&self, database: &str, port: u16) -> Result<u16> {
        if let Some(forward) = self.forwards.lock().unwrap().get(database)
            && !forward.task.is_finished()
        {
            return Ok(forward.local);
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let local = listener.local_addr()?.port();
        let (services, cluster) = (self.services.clone(), self.cluster.clone());
        let name = database.to_owned();
        let task = tokio::spawn(async move {
            let turn = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let (services, cluster, turn, name) =
                    (services.clone(), cluster.clone(), turn.clone(), name.clone());
                tokio::spawn(async move {
                    let round = services.round(&name);
                    let carried = async {
                        let mut upstream =
                            crate::mesh::open_with(&cluster, &services, &name, port, &turn, false).await?;
                        services.carry(&name, round, &mut socket, &mut upstream).await
                    };
                    if let Err(error) = carried.await {
                        tracing::debug!(%error, database = name, "a tailnet database connection");
                    }
                });
            }
        });
        self.forwards
            .lock()
            .unwrap()
            .insert(database.to_owned(), Forward { local, task });
        Ok(local)
    }

    async fn hosting(&self) -> BTreeMap<String, String> {
        let Ok(out) = self.cli(&["serve", "status", "--json"]).await else {
            return BTreeMap::new();
        };
        let config: serde_json::Value = serde_json::from_slice(&out).unwrap_or_default();
        let suffix = format!("-{}", host_label());
        ["Services", "services"]
            .iter()
            .filter_map(|key| config[key].as_object())
            .flat_map(|services| services.keys())
            .filter_map(|svc| {
                let name = svc.strip_prefix("svc:")?;
                let service = name.strip_suffix(&suffix).unwrap_or(name);
                Some((service.to_owned(), svc.clone()))
            })
            .collect()
    }

    async fn retire(&self, svc: &str) {
        let _ = self.cli(&["serve", "drain", svc]).await;
        let _ = self.cli(&["serve", "clear", svc]).await;
    }

    async fn claim(
        &self,
        token: &str,
        service: &str,
        owner: &str,
        tag: &str,
        port: &str,
    ) -> Result<Option<String>> {
        let marker = marker(owner);
        for name in [service.to_owned(), format!("{service}-{}", host_label())] {
            if name.len() > 63 {
                continue;
            }
            let svc = format!("svc:{name}");
            match self.api.comment(token, &svc).await? {
                Some(comment) if comment == marker => {
                    self.api.create(token, &svc, &marker, tag, port).await?;
                    return Ok(Some(svc));
                }
                Some(_) => continue,
                None => {
                    self.api.create(token, &svc, &marker, tag, port).await?;
                    return Ok(Some(svc));
                }
            }
        }
        Ok(None)
    }
}

fn marker(owner: &str) -> String {
    format!("innos {owner}")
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
        assert_eq!(label("Docky.home.arpa"), "docky");
        assert_eq!(label("my_server"), "myserver");
        assert_eq!(label(""), "innos");
        assert!(valid_tag("tag:innos"));
        assert!(!valid_tag("innos"));
        assert!(!valid_tag("tag:in nos"));
    }

    #[test]
    fn only_ready_names_are_reachable() {
        let named = |service: &str, state| Named {
            service: service.into(),
            host: Some(format!("{service}.tail1.ts.net")),
            state,
        };
        let snapshot = Snapshot {
            phase: Phase::Connected,
            ip: Some(Ipv4Addr::new(100, 101, 1, 2)),
            name: Some("docky.tail1.ts.net".into()),
            https: true,
            services: vec![
                named("jellyfin", Naming::Ready),
                named("immich", Naming::Approval),
            ],
            ..Snapshot::default()
        };
        assert_eq!(snapshot.magic(), Some("docky.tail1.ts.net"));
        assert_eq!(snapshot.service_at("immich.tail1.ts.net"), Some("immich"));
        assert_eq!(snapshot.host_of("jellyfin"), Some("jellyfin.tail1.ts.net"));
        assert_eq!(snapshot.host_of("immich"), None);
        let offline = Snapshot {
            phase: Phase::NeedsLogin,
            ..snapshot
        };
        assert_eq!(offline.magic(), None);
    }

    #[test]
    fn settings_never_print_the_secret() {
        let settings = Settings {
            on: true,
            automation: Some(Automation {
                client_id: "id".into(),
                client_secret: "tskey-client-secret".into(),
                tag: "tag:innos".into(),
            }),
            owner: "o".into(),
        };
        assert!(!format!("{settings:?}").contains("secret"));
    }
}
