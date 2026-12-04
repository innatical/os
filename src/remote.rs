use std::{
    fs, io,
    io::Write,
    net::Ipv4Addr,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ::aws_lc_rs::{
    digest, rand,
    signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair},
};
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, Uri, body::Bytes, header};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use rustls::crypto::aws_lc_rs;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sysinfo::System;
use tokio::{
    sync::watch,
    time::{interval, sleep, timeout},
};

use crate::{
    auth::{new_setup_code, remove},
    error::{AppError, Result},
    store::{Link, Mode, Store},
    tunnel::State,
    visits::Keys,
};

const TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_secs(3);
const MAX_BODY: usize = 64 * 1024;
const MAX_STORE: usize = 16 * 1024 * 1024;

pub(crate) type Http = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

pub(crate) fn http_client() -> Result<Http, String> {
    let connector = HttpsConnectorBuilder::new()
        .with_provider_and_webpki_roots(aws_lc_rs::default_provider())
        .map_err(|e| e.to_string())?
        .https_or_http()
        .enable_http1()
        .build();
    Ok(Client::builder(TokioExecutor::new()).build(connector))
}

pub struct Remote {
    api_url: String,
    http: Http,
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
    changing: tokio::sync::Mutex<()>,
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
    desktop: Option<String>,
    issuer: String,
    cloud_url: String,
}

struct Place {
    issuer: String,
    cloud_url: String,
    desktop: String,
}

#[derive(Serialize)]
pub struct View {
    local: bool,
    pub tunnel: State,
    link: Option<Link>,
    pairing: Option<Pairing>,
    fingerprint: Option<String>,
}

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
        let message = format!("innatical-os v2\n{action}\n{subject}\n{timestamp}");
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

fn server_name() -> String {
    let name: String = System::host_name()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let name = name.trim();
    if name.is_empty() { "Server" } else { name }.to_owned()
}

fn origin(url: &str) -> Option<String> {
    let uri: Uri = url.parse().ok().filter(|_| allowed_url(url))?;
    let host = uri.host()?;
    let port = uri.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{host}{port}", uri.scheme_str()?))
}

pub(crate) fn allowed_url(url: &str) -> bool {
    let Ok(uri) = url.parse::<Uri>() else {
        return false;
    };
    let local = matches!(
        uri.host(),
        Some("localhost" | "127.0.0.1" | "host.docker.internal")
    );
    match uri.scheme_str() {
        Some("https") => uri.host().is_some(),
        Some("http") => local,
        _ => false,
    }
}

fn no_pairing() -> AppError {
    AppError::Api(StatusCode::CONFLICT, "no_pairing")
}

fn is_api(error: &AppError, status: StatusCode) -> bool {
    matches!(error, AppError::Api(s, _) if *s == status)
}

impl Remote {
    pub fn new(api_url: &str, store: Store, data_dir: &Path) -> Result<Arc<Self>, String> {
        let api_url = api_url.trim_end_matches('/').to_owned();
        if !allowed_url(&api_url) {
            return Err(format!("api_url: {api_url} must use https"));
        }
        Ok(Arc::new(Self {
            api_url,
            http: http_client()?,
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
            changing: tokio::sync::Mutex::default(),
        }))
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Bytes> {
        let failed = |e: &dyn std::fmt::Display| AppError::Innatical(e.to_string());
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("{}/os{path}", self.api_url))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::USER_AGENT, "innatical-os")
            .body(Full::from(body.to_string()))
            .map_err(|e| failed(&e))?;
        let send = async {
            let response = self.http.request(request).await.map_err(|e| failed(&e))?;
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
        Ok(View {
            local,
            tunnel,
            link: self.store.link().await?,
            pairing,
            fingerprint: Key::load(&self.key_path)?.map(|key| key.fingerprint()),
        })
    }

    pub async fn start(self: &Arc<Self>) -> Result<()> {
        let _guard = self.changing.lock().await;
        if self.store.link().await?.is_some() {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_linked"));
        }
        if let Some(old) = self.pairing.lock().unwrap().take() {
            let remote = self.clone();
            tokio::spawn(async move { remote.act("pairings", &old.id, "cancel").await });
        }

        let key = Key::load_or_create(&self.key_path)?;
        let (public, name) = (key.public(), server_name());
        let mut body = key.proof("pair", &format!("{public}\n{name}"))?;
        body["public_key"] = json!(public);
        body["name"] = json!(name);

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
        tokio::spawn(self.clone().poll(id));
        Ok(())
    }

    async fn poll(self: Arc<Self>, id: String) {
        #[derive(Deserialize)]
        struct Status {
            status: String,
            account: Option<Account>,
            address: Option<String>,
        }
        loop {
            sleep(POLL).await;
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
            if let Some(pairing) = self.pairing.lock().unwrap().as_mut()
                && pairing.id == id
            {
                pairing.status = reply.status;
                pairing.account = reply.account;
                pairing.address = reply.address;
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
                tracing::info!("this server was removed from its innatical account");
                self.forget().await
            }
            result => result.map(drop),
        }
    }

    pub fn dev_relay<'a>(&self, ticket: &'a Ticket) -> Option<(String, &'a str)> {
        let uri: Uri = self.api_url.parse().ok()?;
        if uri.scheme_str() != Some("http") {
            return None;
        }
        Some((format!("{}:443", uri.host()?), ticket.ca.as_deref()?))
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

    pub async fn set_local(&self, on: bool) -> Result<()> {
        if self.accessible().await.is_none() {
            return Err(AppError::Api(StatusCode::CONFLICT, "not_linked"));
        }
        self.store.set_local(on).await?;
        self.local_wanted.send_replace(());
        Ok(())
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
        if !on && self.store.mode().await? == Mode::Cloud {
            return Err(AppError::Api(StatusCode::CONFLICT, "only_way_in"));
        }
        self.store.set_access(on).await?;
        self.access.send_replace(());
        Ok(())
    }

    pub async fn ticket(&self) -> Result<Ticket> {
        let link = self.store.link().await?.ok_or_else(no_pairing)?;
        let reply = self.act("servers", &link.server_id, "ticket").await?;
        let ticket: Ticket =
            serde_json::from_slice(&reply).map_err(|e| AppError::Innatical(e.to_string()))?;
        let desktop = ticket.desktop.as_ref().unwrap_or(&ticket.cloud_url);
        let desktop = origin(desktop).filter(|_| allowed_url(&ticket.cloud_url));
        let Some(desktop) = desktop else {
            return Err(AppError::Innatical("unexpected ticket".into()));
        };
        *self.place.lock().unwrap() = Some(Place {
            issuer: ticket.issuer.clone(),
            cloud_url: ticket.cloud_url.clone(),
            desktop,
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

    pub fn cloud_url(&self) -> Option<String> {
        let place = self.place.lock().unwrap();
        place.as_ref().map(|p| p.cloud_url.clone())
    }

    pub fn desktop(&self) -> Option<String> {
        let place = self.place.lock().unwrap();
        place.as_ref().map(|p| p.desktop.clone())
    }

    pub async fn allows_visit(&self, token: &str, host: &str, link: &Link, secret: &str) -> bool {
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
        issuer.is_some_and(|issuer| self.visit_keys.allows(token, &issuer, host, link, secret))
    }

    pub async fn store(&self) -> Result<Bytes> {
        let failed = |e: &dyn std::fmt::Display| AppError::Innatical(e.to_string());
        let uri = format!("{}/store/apps", self.api_url)
            .parse()
            .map_err(|e| failed(&e))?;
        let fetch = async {
            let response = self.http.get(uri).await.map_err(|e| failed(&e))?;
            if response.status() == StatusCode::SERVICE_UNAVAILABLE {
                return Err(AppError::Api(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "store_unavailable",
                ));
            }
            if !response.status().is_success() {
                return Err(failed(&response.status()));
            }
            Limited::new(response.into_body(), MAX_STORE)
                .collect()
                .await
                .map(|body| body.to_bytes())
                .map_err(|e| failed(&e))
        };
        timeout(TIMEOUT, fetch).await.map_err(|e| failed(&e))?
    }

    async fn jwks(&self) -> Result<Value> {
        let failed = |e: &dyn std::fmt::Display| AppError::Innatical(e.to_string());
        let uri = format!("{}/.well-known/jwks.json", self.api_url)
            .parse()
            .map_err(|e| failed(&e))?;
        let fetch = async {
            let response = self.http.get(uri).await.map_err(|e| failed(&e))?;
            let body = Limited::new(response.into_body(), MAX_BODY)
                .collect()
                .await
                .map_err(|e| failed(&e))?
                .to_bytes();
            serde_json::from_slice(&body).map_err(|e| failed(&e))
        };
        timeout(TIMEOUT, fetch).await.map_err(|e| failed(&e))?
    }

    pub async fn keep_checking(self: Arc<Self>) {
        let mut every = interval(Duration::from_secs(15 * 60));
        loop {
            every.tick().await;
            if let Err(error) = self.check().await {
                tracing::warn!(%error, "checking the link to innatical");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_this_machine() {
        for url in ["https://api.innatical.com", "http://localhost:3900"] {
            assert!(allowed_url(url));
        }
        for url in [
            "http://api.innatical.com",
            "javascript:alert(1)",
            "/pair",
            "http://localhost.evil.example",
        ] {
            assert!(!allowed_url(url));
        }
    }
}
