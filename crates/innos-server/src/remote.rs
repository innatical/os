use std::{
    fs, io,
    io::Write,
    net::Ipv4Addr,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ::aws_lc_rs::{
    digest, rand,
    signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair},
};
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, Uri, body::Bytes, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, watch},
    time::{interval, sleep, timeout},
};

use crate::store::Hosting as _;
use crate::tunnel::State;
use innos::{
    accounts::Accounts,
    auth::{new_setup_code, remove},
    cloud::{Cloud, allowed_url},
    error::{AppError, Result},
    store::{Mode, Store},
};

use crate::{
    cluster::Cluster,
    orgs::{self, Organization},
    store::Link,
    visits::{Keys, Visitor},
};

const TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_secs(3);
const OWNER_POLL: Duration = Duration::from_secs(15);
const OWNER_EVERY: Duration = Duration::from_secs(30);
const CLAIMED_FILE: &str = "cloud-claimed";
const OWNER_PAIRING_FILE: &str = "cloud-pairing.json";

#[derive(Serialize, Deserialize)]
struct SavedPairing {
    id: String,
    code: String,
    url: String,
    expires_at: u64,
}
const MAX_BODY: usize = 1024 * 1024;
const CHECK_AGAIN: Duration = Duration::from_secs(10);
const TELL_EVERY: Duration = Duration::from_secs(15);
const TELL_AGAIN: Duration = Duration::from_secs(10 * 60);
const NAME_MAX: usize = 64;

pub struct Remote {
    cloud: Arc<Cloud>,
    store: Store,
    key_path: PathBuf,
    data_dir: PathBuf,
    pairing: Mutex<Option<Pairing>>,
    place: Mutex<Option<Place>>,
    visit_keys: Keys,
    access: watch::Sender<()>,
    local_wanted: watch::Sender<()>,
    pub tunnel: watch::Sender<State>,
    pub local: watch::Sender<bool>,
    pub local_problem: watch::Sender<Option<&'static str>>,
    changing: tokio::sync::Mutex<()>,
    accounts: OnceLock<Accounts>,
    check_now: Notify,
    asked: Mutex<Option<Instant>>,
    cluster: OnceLock<Weak<Cluster>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct About {
    name: String,
    servers: usize,
    clustered: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Account {
    id: String,
    email: String,
}

#[derive(Clone, Serialize)]
pub struct Pairing {
    #[serde(skip)]
    id: String,
    code: String,
    url: String,
    expires_at: u64,
    status: String,
    account: Option<Account>,
    address: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Ticket {
    pub ticket: String,
    pub relay: String,
    ca: Option<String>,
    issuer: String,
    cloud_url: String,
}

struct Place {
    issuer: String,
    cloud_url: String,
    relay: String,
}

const STUN_PORT: u16 = 3478;

#[derive(Serialize)]
pub struct View {
    local: bool,
    local_problem: Option<&'static str>,
    pub tunnel: State,
    link: Option<Link>,
    pairing: Option<Pairing>,
    fingerprint: Option<String>,
    cluster: Option<String>,
}

pub use innos::cloud::{AccountKey, GrantedKeys, VaultGrant, VaultWrap};

struct Key(PqdsaKeyPair);

impl Key {
    fn load(path: &Path) -> Result<Option<Self>> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let seed = URL_SAFE_NO_PAD
            .decode(text.trim())
            .map_err(AppError::internal)?;
        Self::from_seed(&seed).map(Some)
    }

    fn load_or_create(path: &Path) -> Result<Self> {
        if let Some(key) = Self::load(path)? {
            return Ok(key);
        }
        let mut seed = [0; 32];
        rand::fill(&mut seed).map_err(AppError::internal)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(URL_SAFE_NO_PAD.encode(seed).as_bytes())?;
        file.sync_all()?;
        Self::from_seed(&seed)
    }

    fn from_seed(seed: &[u8]) -> Result<Self> {
        PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, seed)
            .map(Self)
            .map_err(AppError::internal)
    }

    fn public(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0.public_key().as_ref())
    }

    fn fingerprint(&self) -> String {
        let hash = digest::digest(&digest::SHA256, self.0.public_key().as_ref());
        let groups: Vec<_> = hash.as_ref()[..8]
            .chunks(2)
            .map(|c| format!("{:02x}{:02x}", c[0], c[1]))
            .collect();
        groups.join(" ")
    }

    fn proof(&self, action: &str, subject: &str) -> Result<Value> {
        let timestamp = now();
        let message = format!("innos/agent/v1\n{action}\n{subject}\n{timestamp}");
        let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
        let len = self
            .0
            .sign(message.as_bytes(), &mut signature)
            .map_err(AppError::internal)?;
        Ok(json!({
            "timestamp": timestamp,
            "signature": URL_SAFE_NO_PAD.encode(&signature[..len]),
        }))
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn no_pairing() -> AppError {
    AppError::Api(StatusCode::CONFLICT, "no_pairing")
}

fn is_api(error: &AppError, status: StatusCode) -> bool {
    matches!(error, AppError::Api(s, _) if *s == status)
}

impl Remote {
    pub fn new(cloud: Arc<Cloud>, store: Store, data_dir: &Path) -> Arc<Self> {
        Arc::new(Self {
            cloud,
            store,
            key_path: data_dir.join("device.key"),
            data_dir: data_dir.to_owned(),
            pairing: Mutex::default(),
            place: Mutex::default(),
            visit_keys: Keys::default(),
            access: watch::Sender::new(()),
            local_wanted: watch::Sender::new(()),
            tunnel: watch::Sender::default(),
            local: watch::Sender::new(false),
            local_problem: watch::Sender::new(None),
            changing: tokio::sync::Mutex::default(),
            accounts: OnceLock::new(),
            check_now: Notify::new(),
            asked: Mutex::default(),
            cluster: OnceLock::new(),
        })
    }

    pub fn use_cluster(&self, cluster: &Arc<Cluster>) {
        let _ = self.cluster.set(Arc::downgrade(cluster));
    }

    async fn about(&self) -> About {
        let view = match self.cluster.get().and_then(Weak::upgrade) {
            Some(cluster) => cluster.view().await.ok().flatten(),
            None => None,
        };
        let Some(view) = view else {
            return About {
                name: innos::cloud::host_name("Server"),
                servers: 1,
                clustered: false,
            };
        };
        let name: String = view.name.chars().filter(|c| !c.is_control()).take(NAME_MAX).collect();
        let name = match name.trim() {
            "" => innos::cloud::host_name("Cluster"),
            name => name.to_owned(),
        };
        About { name, servers: view.servers.len().max(1), clustered: true }
    }

    pub async fn keep_named(self: Arc<Self>) {
        let mut told = None;
        loop {
            sleep(TELL_EVERY).await;
            let leads = match self.cluster.get().and_then(Weak::upgrade) {
                Some(cluster) => !cluster.in_cluster() || cluster.leading().await,
                None => return,
            };
            let link = match self.store.link().await {
                Ok(Some(link)) if leads => link,
                _ => {
                    told = None;
                    continue;
                }
            };
            let about = (link.server_id.clone(), self.about().await, link.access);
            if told.as_ref() == Some(&about) {
                continue;
            }
            match self.tell(&link, &about.1).await {
                Ok(()) => told = Some(about),
                Err(error) => {
                    tracing::warn!(%error, "telling innaticalCloud about this server");
                    sleep(TELL_AGAIN).await;
                }
            }
        }
    }

    async fn tell(&self, link: &Link, about: &About) -> Result<()> {
        let key = Key::load(&self.key_path)?.ok_or_else(no_pairing)?;
        let id = &link.server_id;
        let subject = format!("{id}\n{}\n{}\n{}", about.name, about.servers, link.access);
        let mut body = key.proof("about", &subject)?;
        body["name"] = json!(about.name);
        body["servers"] = json!(about.servers);
        body["access"] = json!(link.access);
        self.post(&format!("/servers/{id}/about"), &body).await.map(drop)
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Bytes> {
        let failed = |e: &dyn std::fmt::Display| AppError::Innatical(e.to_string());
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("{}/os{path}", self.cloud.api_url()))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::USER_AGENT, "innos")
            .body(Full::from(body.to_string()))
            .map_err(|e| failed(&e))?;
        let send = async {
            let response = self
                .cloud
                .http()
                .request(request)
                .await
                .map_err(|e| failed(&e))?;
            let status = response.status();
            let body = Limited::new(response.into_body(), MAX_BODY)
                .collect()
                .await
                .map_err(|e| failed(&e))?
                .to_bytes();
            Ok::<_, AppError>((status, body))
        };
        let (status, body) = timeout(TIMEOUT, send).await.map_err(|e| failed(&e))??;
        if status.is_success() {
            return Ok(body);
        }
        let reply: Value = serde_json::from_slice(&body).unwrap_or_default();
        let code = match reply["error"].as_str() {
            Some("wrong_clock") => "wrong_clock",
            Some("rate_limited") => "rate_limited",
            Some("remote_unavailable") => "remote_unavailable",
            Some("certificate_failed") => "certificate_failed",
            Some("already_linked") => "already_linked",
            Some("address_taken") => "address_taken",
            Some("not_approved") => "pairing_ended",
            Some("not_found") => "not_found",
            Some("owner_email") => "owner_email",
            Some("invalid_email") => "invalid_email",
            _ => return Err(failed(&format!("{path}: {status}"))),
        };
        Err(AppError::Api(
            StatusCode::from_u16(status.as_u16()).map_err(AppError::internal)?,
            code,
        ))
    }

    async fn post_for<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T> {
        let reply = self.post(path, body).await?;
        serde_json::from_slice(&reply).map_err(|e| AppError::Innatical(e.to_string()))
    }

    async fn act(&self, kind: &str, id: &str, action: &str) -> Result<Bytes> {
        let key = Key::load(&self.key_path)?.ok_or_else(no_pairing)?;
        let path = format!("/{kind}/{id}/{action}");
        self.post(&path, &key.proof(action, id)?).await
    }

    fn current(&self) -> Option<Pairing> {
        self.pairing.lock().unwrap().clone()
    }

    pub async fn view(&self) -> Result<View> {
        let mut pairing = self.current();
        if let Some(p) = &mut pairing
            && p.expires_at <= now()
            && matches!(p.status.as_str(), "pending" | "approved")
        {
            p.status = "expired".into();
            p.account = None;
            p.address = None;
        }
        let tunnel = *self.tunnel.borrow();
        let local = *self.local.borrow();
        let local_problem = *self.local_problem.borrow();
        Ok(View {
            local,
            local_problem,
            tunnel,
            link: self.store.link().await?,
            pairing,
            fingerprint: Key::load(&self.key_path)?.map(|key| key.fingerprint()),
            cluster: Some(self.about().await).filter(|a| a.clustered).map(|a| a.name),
        })
    }

    pub async fn start(self: &Arc<Self>) -> Result<()> {
        self.start_with(None).await
    }

    pub fn claim_for(self: &Arc<Self>, owner: String, address: Option<String>) {
        let claimed = self.data_dir.join(CLAIMED_FILE);
        if claimed.exists() {
            return;
        }
        let remote = self.clone();
        tokio::spawn(async move {
            loop {
                match remote.claim_step(&owner, address.as_deref()).await {
                    Ok(true) => {
                        if let Err(error) = fs::write(&claimed, "") {
                            tracing::warn!(%error, "noting that Cloud is set up");
                        }
                        let _ = fs::remove_file(claimed.with_file_name(OWNER_PAIRING_FILE));
                        return;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(%error, owner, "linking to innaticalCloud for the owner")
                    }
                }
                sleep(OWNER_EVERY).await;
            }
        });
    }

    async fn claim_step(self: &Arc<Self>, owner: &str, address: Option<&str>) -> Result<bool> {
        if self.data_dir.join(CLAIMED_FILE).exists() {
            return Ok(true);
        }
        if self.store.link().await?.is_some() {
            return Ok(true);
        }
        if self.store.mode().await? != Mode::Setup {
            return Ok(true);
        }
        if self.current().is_none() {
            self.resume_owner_pairing();
        }
        let pairing = self.current();
        let live = pairing.as_ref().is_some_and(|p| {
            p.expires_at > now() && matches!(p.status.as_str(), "pending" | "approved")
        });
        let Some(pairing) = pairing.filter(|_| live) else {
            self.start_with(Some((owner, address))).await?;
            tracing::info!(owner, "emailed the owner a link to set up this server");
            return Ok(false);
        };
        let Some(account) = pairing
            .account
            .filter(|a| a.email.eq_ignore_ascii_case(owner))
        else {
            return Ok(false);
        };
        self.confirm(&account.id).await?;
        self.set_access(true).await?;
        tracing::info!(owner, "linked to innaticalCloud for the owner");
        Ok(true)
    }

    fn resume_owner_pairing(self: &Arc<Self>) {
        let Ok(text) = fs::read_to_string(self.data_dir.join(OWNER_PAIRING_FILE)) else {
            return;
        };
        let Ok(saved) = serde_json::from_str::<SavedPairing>(&text) else {
            return;
        };
        if saved.expires_at <= now() {
            return;
        }
        let id = saved.id.clone();
        *self.pairing.lock().unwrap() = Some(Pairing {
            id: saved.id,
            code: saved.code,
            url: saved.url,
            expires_at: saved.expires_at,
            status: "pending".into(),
            account: None,
            address: None,
        });
        tokio::spawn(self.clone().poll(id, OWNER_POLL));
    }

    async fn start_with(self: &Arc<Self>, owner: Option<(&str, Option<&str>)>) -> Result<()> {
        let _guard = self.changing.lock().await;
        if self.store.link().await?.is_some() {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_linked"));
        }
        if let Some(old) = self.pairing.lock().unwrap().take() {
            let remote = self.clone();
            tokio::spawn(async move { remote.act("pairings", &old.id, "cancel").await });
        }

        let key = Key::load_or_create(&self.key_path)?;
        let (public, About { name, servers, .. }) = (key.public(), self.about().await);
        let mut body = key.proof("pair", &format!("{public}\n{name}"))?;
        body["public_key"] = json!(public);
        body["name"] = json!(name);
        body["servers"] = json!(servers);
        if let Some((email, address)) = owner {
            body["owner_email"] = json!(email);
            if let Some(address) = address {
                body["address"] = json!(address);
            }
        }

        #[derive(Deserialize)]
        struct Started {
            id: String,
            code: String,
            url: String,
            expires_at: u64,
        }
        let started: Started = match self.post_for("/pairings", &body).await {
            Err(error) if is_api(&error, StatusCode::CONFLICT) => {
                fs::remove_file(&self.key_path)?;
                return Err(error);
            }
            result => result?,
        };
        if uuid::Uuid::parse_str(&started.id).is_err() || !allowed_url(&started.url) {
            return Err(AppError::Innatical("unexpected pairing reply".into()));
        }
        let every = if owner.is_some() {
            let saved = SavedPairing {
                id: started.id.clone(),
                code: started.code.clone(),
                url: started.url.clone(),
                expires_at: started.expires_at,
            };
            crate::tls::write_private(
                &self.data_dir.join(OWNER_PAIRING_FILE),
                &serde_json::to_string(&saved).map_err(AppError::internal)?,
            )?;
            OWNER_POLL
        } else {
            POLL
        };
        let id = started.id.clone();
        *self.pairing.lock().unwrap() = Some(Pairing {
            id: started.id,
            code: started.code,
            url: started.url,
            expires_at: started.expires_at,
            status: "pending".into(),
            account: None,
            address: None,
        });
        tokio::spawn(self.clone().poll(id, every));
        Ok(())
    }

    async fn poll(self: Arc<Self>, id: String, every: Duration) {
        #[derive(Deserialize)]
        struct Status {
            status: String,
            account: Option<Account>,
            address: Option<String>,
        }
        loop {
            sleep(every).await;
            let waiting = self
                .current()
                .is_some_and(|p| p.id == id && p.status == "pending" && p.expires_at > now());
            if !waiting {
                return;
            }
            let reply = match self.act("pairings", &id, "status").await {
                Ok(reply) => reply,
                Err(error) => {
                    tracing::warn!(%error, "checking the pairing");
                    continue;
                }
            };
            let Ok(reply) = serde_json::from_slice::<Status>(&reply) else {
                continue;
            };
            let mut changed = false;
            if let Some(pairing) = self.pairing.lock().unwrap().as_mut()
                && pairing.id == id
            {
                changed = pairing.status != reply.status
                    || pairing.address != reply.address
                    || pairing.account.is_some() != reply.account.is_some();
                pairing.status = reply.status;
                pairing.account = reply.account;
                pairing.address = reply.address;
            }
            if changed {
                innos::changes::emit(&["remote", "setup"]);
            }
        }
    }

    pub async fn confirm(&self, account_id: &str) -> Result<()> {
        let _guard = self.changing.lock().await;
        let pairing = self.current().ok_or_else(no_pairing)?;
        let account = pairing
            .account
            .filter(|a| a.id == account_id)
            .ok_or_else(no_pairing)?;
        let address = pairing.address.ok_or_else(no_pairing)?;
        self.act("pairings", &pairing.id, "confirm").await?;
        self.store
            .save_link(&pairing.id, &account.id, &account.email, &address)
            .await?;
        *self.pairing.lock().unwrap() = None;
        Ok(())
    }

    pub async fn cancel(&self) -> Result<()> {
        let _guard = self.changing.lock().await;
        let pairing = self.pairing.lock().unwrap().take();
        if let Some(pairing) = pairing
            && let Err(error) = self.act("pairings", &pairing.id, "cancel").await
        {
            tracing::warn!(%error, "cancelling the pairing");
        }
        Ok(())
    }

    pub async fn unlink(&self) -> Result<()> {
        let _guard = self.changing.lock().await;
        let Some(link) = self.store.link().await? else {
            return Ok(());
        };
        if let Err(error) = self.act("servers", &link.server_id, "unlink").await {
            tracing::warn!(%error, "innatical was not told about the unlink");
        }
        self.forget().await
    }

    async fn forget(&self) -> Result<()> {
        self.store.delete_link().await?;
        if self.store.mode().await? == Mode::Cloud {
            new_setup_code(&self.data_dir)?;
            self.store.set_mode(Mode::Setup).await?;
        }
        self.access.send_replace(());
        match fs::remove_file(&self.key_path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub async fn check(&self) -> Result<()> {
        let _guard = self.changing.lock().await;
        let Some(link) = self.store.link().await? else {
            return Ok(());
        };
        match self.act("servers", &link.server_id, "check").await {
            Err(AppError::Api(StatusCode::NOT_FOUND, "not_found")) => {
                tracing::info!("this server was removed from its innaticalID");
                let forgot = self.forget().await;
                innos::changes::emit(&["remote", "cloud", "account", "people"]);
                forgot
            }
            result => self.follow(&result?).await,
        }
    }

    /// Follows the server's organization, if innaticalCloud said anything about it.
    async fn follow(&self, reply: &[u8]) -> Result<()> {
        let reply: Value = serde_json::from_slice(reply).unwrap_or_default();
        let (Some(told), Some(accounts)) = (reply.get("organization"), self.accounts.get()) else {
            return Ok(());
        };
        let organization = Option::<Organization>::deserialize(told)
            .map_err(|e| AppError::Innatical(e.to_string()))?;
        if orgs::follow(&self.store, accounts, organization.as_ref()).await? {
            innos::changes::emit(&["people", "roles", "deploy", "services"]);
        }
        Ok(())
    }

    pub fn use_accounts(&self, accounts: Accounts) {
        let _ = self.accounts.set(accounts);
    }

    /// Keeps the organization roles someone signed in with, and asks about any that are new.
    pub async fn learn_roles(&self, visitor: &Visitor) -> Result<()> {
        orgs::signed_in(&self.store, visitor).await?;
        if orgs::unheard(&self.store, visitor).await? {
            self.check_soon();
        }
        Ok(())
    }

    /// Checks again now instead of at the next round, unless that just happened.
    pub fn check_soon(&self) {
        let mut asked = self.asked.lock().unwrap();
        if asked.is_none_or(|at| at.elapsed() >= CHECK_AGAIN) {
            *asked = Some(Instant::now());
            self.check_now.notify_one();
        }
    }

    /// Where both ends of a direct connection find out how they look from outside.
    pub fn stun(&self) -> Option<String> {
        let host = match self.dev_relay() {
            Some(relay) => relay.trim_end_matches(":443").to_owned(),
            None => self.place.lock().unwrap().as_ref()?.relay.clone(),
        };
        Some(format!("{host}:{STUN_PORT}"))
    }

    pub fn dev_relay(&self) -> Option<String> {
        let uri: Uri = self.cloud.api_url().parse().ok()?;
        if uri.scheme_str() != Some("http") {
            return None;
        }
        Some(format!("{}:443", uri.host()?))
    }

    pub fn dev_relay_ca<'a>(&self, ticket: &'a Ticket) -> Option<&'a str> {
        ticket.ca.as_deref().filter(|_| self.cloud.dev())
    }

    pub fn access_changed(&self) -> watch::Receiver<()> {
        self.access.subscribe()
    }

    pub fn local_changed(&self) -> watch::Receiver<()> {
        self.local_wanted.subscribe()
    }

    pub async fn accessible(&self) -> Option<Link> {
        match self.store.link().await {
            Ok(link) => link.filter(|link| link.access),
            Err(error) => {
                tracing::error!(%error, "reading the link");
                None
            }
        }
    }

    pub async fn set_local_ip(&self, ip: Option<Ipv4Addr>) -> Result<()> {
        let link = self.store.link().await?.ok_or_else(no_pairing)?;
        let key = Key::load(&self.key_path)?.ok_or_else(no_pairing)?;
        let text = ip.map(|ip| ip.to_string());
        let subject = format!(
            "{}\n{}",
            link.server_id,
            text.as_deref().unwrap_or_default()
        );
        let mut body = key.proof("local", &subject)?;
        body["ip"] = json!(text);
        let path = format!("/servers/{}/local", link.server_id);
        self.post(&path, &body).await.map(drop)
    }

    pub fn vouch_for_host(&self, link: &Link, host: &str, nonce: &str) -> Result<(u64, String)> {
        let key = Key::load(&self.key_path)?.ok_or_else(no_pairing)?;
        let proof = key.proof(
            "visit-host",
            &format!("{}\n{host}\n{nonce}", link.server_id),
        )?;
        let timestamp = proof["timestamp"].as_u64().unwrap_or_default();
        let signature = proof["signature"].as_str().unwrap_or_default().to_owned();
        Ok((timestamp, signature))
    }

    pub async fn invite(&self, email: &str) -> Result<Option<String>> {
        let reply = self.membership("invite", "members", email).await?;
        let reply: Value = serde_json::from_slice(&reply).unwrap_or_default();
        Ok(reply["username"].as_str().map(str::to_owned))
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub async fn uninvite(&self, email: &str) -> Result<()> {
        self.membership("uninvite", "members/remove", email)
            .await
            .map(drop)
    }

    async fn membership(&self, action: &str, path: &str, email: &str) -> Result<Bytes> {
        let link = self.store.link().await?.ok_or_else(no_pairing)?;
        let key = Key::load(&self.key_path)?.ok_or_else(no_pairing)?;
        let mut body = key.proof(action, &format!("{}\n{email}", link.server_id))?;
        body["email"] = json!(email);
        let path = format!("/servers/{}/{path}", link.server_id);
        self.post(&path, &body).await
    }

    pub async fn finish_setup(&self) -> Result<()> {
        if self.store.mode().await? == Mode::Setup {
            self.store.set_mode(Mode::Cloud).await?;
            remove(&self.data_dir.join("setup-code"))?;
        }
        Ok(())
    }

    pub async fn unlinked(&self) -> bool {
        matches!(self.store.link().await, Ok(None))
    }

    pub async fn set_access(&self, on: bool) -> Result<()> {
        if self.store.link().await?.is_none() {
            return Err(AppError::Api(StatusCode::CONFLICT, "not_linked"));
        }
        self.store.set_access(on).await?;
        self.access.send_replace(());
        Ok(())
    }

    pub async fn needs_tailnet(&self) -> Result<bool> {
        Ok(self.store.mode().await? == Mode::Cloud
            && self.store.link().await?.is_some_and(|link| !link.access))
    }

    pub async fn ticket(&self) -> Result<Ticket> {
        let link = self.store.link().await?.ok_or_else(no_pairing)?;
        let reply = self.act("servers", &link.server_id, "ticket").await?;
        let ticket: Ticket =
            serde_json::from_slice(&reply).map_err(|e| AppError::Innatical(e.to_string()))?;
        if !allowed_url(&ticket.cloud_url) {
            return Err(AppError::Innatical("unexpected ticket".into()));
        }
        *self.place.lock().unwrap() = Some(Place {
            issuer: ticket.issuer.clone(),
            cloud_url: ticket.cloud_url.clone(),
            relay: ticket.relay.clone(),
        });
        Ok(ticket)
    }

    pub async fn certificate(&self, csr: &[u8]) -> Result<Option<String>> {
        let link = self.store.link().await?.ok_or_else(no_pairing)?;
        let key = Key::load(&self.key_path)?.ok_or_else(no_pairing)?;
        let csr = URL_SAFE_NO_PAD.encode(csr);
        let mut body = key.proof("certificate", &format!("{}\n{csr}", link.server_id))?;
        body["csr"] = json!(csr);
        let path = format!("/servers/{}/certificate", link.server_id);
        let reply: Value = self.post_for(&path, &body).await?;
        Ok(reply["chain"].as_str().map(str::to_owned))
    }

    async fn vault_call(&self, action: &str, payload: Value) -> Result<Bytes> {
        let link = self.store.link().await?.ok_or_else(no_pairing)?;
        let key = Key::load(&self.key_path)?.ok_or_else(no_pairing)?;
        let payload = payload.to_string();
        let hash = URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, payload.as_bytes()));
        let mut body = key.proof(action, &format!("{}\n{hash}", link.server_id))?;
        body["payload"] = json!(payload);
        self.post(&format!("/servers/{}/{action}", link.server_id), &body)
            .await
    }

    pub async fn account_keys(&self, accounts: &[String]) -> Result<Vec<AccountKey>> {
        #[derive(Deserialize)]
        struct Reply {
            keys: Vec<AccountKey>,
        }
        let reply = self
            .vault_call("account-keys", json!({ "accounts": accounts }))
            .await?;
        let reply: Reply =
            serde_json::from_slice(&reply).map_err(|e| AppError::Innatical(e.to_string()))?;
        Ok(reply.keys)
    }

    pub async fn forget_vault_wraps(&self, vaults: &[String]) -> Result<()> {
        self.vault_call("vault-wraps", json!({ "wraps": [], "forget": vaults }))
            .await
            .map(drop)
    }

    pub async fn put_vault_wraps(&self, wraps: &[VaultWrap]) -> Result<()> {
        self.vault_call("vault-wraps", json!({ "wraps": wraps }))
            .await
            .map(drop)
    }

    pub async fn start_vault_request(
        &self,
        account: &str,
        holder: &innos::vault::hybrid::Public,
        vaults: &[String],
    ) -> Result<VaultGrant> {
        let payload = json!({ "account_id": account, "holder": holder, "vaults": vaults });
        let reply = self.vault_call("vault-requests", payload).await?;
        let grant: VaultGrant =
            serde_json::from_slice(&reply).map_err(|e| AppError::Innatical(e.to_string()))?;
        if !allowed_url(&grant.url) {
            return Err(AppError::Innatical("unexpected vault request reply".into()));
        }
        Ok(grant)
    }

    pub async fn vault_request_status(&self, id: &str) -> Result<Option<GrantedKeys>> {
        let reply = self
            .vault_call("vault-request", json!({ "id": id }))
            .await?;
        innos::cloud::granted(&reply)
    }

    pub async fn sign_in_url(&self) -> Option<String> {
        if let Some(url) = self.cloud_url() {
            return Some(url);
        }
        self.ticket().await.ok().map(|ticket| ticket.cloud_url)
    }

    pub fn cloud_url(&self) -> Option<String> {
        let place = self.place.lock().unwrap();
        place.as_ref().map(|p| p.cloud_url.clone())
    }

    pub async fn visitor(
        &self,
        token: &str,
        host: &str,
        link: &Link,
        secret: &str,
    ) -> Option<Visitor> {
        if self.visit_keys.stale() {
            match self.jwks().await {
                Ok(jwks) => self.visit_keys.replace(&jwks),
                Err(error) => tracing::warn!(%error, "fetching keys"),
            }
        }
        let issuer = {
            let place = self.place.lock().unwrap();
            place.as_ref().map(|p| p.issuer.clone())
        };
        self.visit_keys.visitor(token, &issuer?, host, link, secret)
    }

    async fn jwks(&self) -> Result<Value> {
        let failed = |e: &dyn std::fmt::Display| AppError::Innatical(e.to_string());
        let uri = format!("{}/.well-known/jwks.json", self.cloud.api_url())
            .parse()
            .map_err(|e| failed(&e))?;
        let fetch = async {
            let response = self.cloud.http().get(uri).await.map_err(|e| failed(&e))?;
            let body = Limited::new(response.into_body(), MAX_BODY)
                .collect()
                .await
                .map_err(|e| failed(&e))?
                .to_bytes();
            serde_json::from_slice(&body).map_err(|e| failed(&e))
        };
        timeout(TIMEOUT, fetch).await.map_err(|e| failed(&e))?
    }

    pub async fn holder(&self) -> Option<u64> {
        let link = self.accessible().await?;
        let uri = format!("https://{}{}", link.address, crate::gate::HOLDER)
            .parse()
            .ok()?;
        let fetch = async {
            let response = self.cloud.http().get(uri).await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            let body = Limited::new(response.into_body(), 64)
                .collect()
                .await
                .ok()?
                .to_bytes();
            std::str::from_utf8(&body).ok()?.trim().parse().ok()
        };
        timeout(Duration::from_secs(3), fetch).await.ok().flatten()
    }

    pub async fn keep_checking(self: Arc<Self>) {
        let (mut tunnel, mut local, mut problem) =
            (self.tunnel.subscribe(), self.local.subscribe(), self.local_problem.subscribe());
        tokio::spawn(async move {
            let mut seen = (*tunnel.borrow(), *local.borrow(), *problem.borrow());
            loop {
                let open = tokio::select! {
                    changed = tunnel.changed() => changed.is_ok(),
                    changed = local.changed() => changed.is_ok(),
                    changed = problem.changed() => changed.is_ok(),
                };
                if !open {
                    return;
                }
                let now = (*tunnel.borrow(), *local.borrow(), *problem.borrow());
                if now != seen {
                    seen = now;
                    innos::changes::emit(&["remote"]);
                }
            }
        });
        let mut every = interval(Duration::from_secs(15 * 60));
        loop {
            tokio::select! {
                _ = every.tick() => {}
                () = self.check_now.notified() => {}
            }
            if let Err(error) = self.check().await {
                tracing::warn!(%error, "checking the link to innatical");
            }
            self.sign_in_url().await;
        }
    }
}
