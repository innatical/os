use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, Uri, body::Bytes, header};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
use rustls_pki_types::{CertificateDer, pem::PemObject};
use serde::{Deserialize, Serialize};
use sysinfo::System;
use tokio::{task::AbortHandle, time::timeout};

use crate::{
    error::{AppError, Result},
    linux::encode,
    store::{CloudAccount, Store},
};

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BODY: usize = 64 * 1024;
const MAX_STORE: usize = 16 * 1024 * 1024;
const CLIENT_ID: &str = "innos-desktop";
const SCOPE: &str = "openid profile email offline_access";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const REFRESH_AFTER: i64 = 12 * 3600;

pub type Http = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

pub fn http_client(extra_ca: Option<&[u8]>) -> Result<Http, String> {
    let mut roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.into(),
    };
    for cert in CertificateDer::pem_slice_iter(extra_ca.unwrap_or_default()) {
        let cert = cert.map_err(|e| format!("dev_ca: {e}"))?;
        roots.add(cert).map_err(|e| format!("dev_ca: {e}"))?;
    }
    let tls = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = HttpsConnectorBuilder::new()
        .with_tls_config(tls)
        .https_or_http()
        .enable_http1()
        .build();
    Ok(Client::builder(TokioExecutor::new()).build(connector))
}

pub fn allowed_url(url: &str) -> bool {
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

pub fn host_name(fallback: &str) -> String {
    let name: String = System::host_name()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let name = name.trim();
    if name.is_empty() { fallback } else { name }.to_owned()
}

fn failed(error: &dyn std::fmt::Display) -> AppError {
    AppError::Innatical(error.to_string())
}

fn not_signed_in() -> AppError {
    AppError::Api(StatusCode::CONFLICT, "not_signed_in")
}

#[derive(Clone, Deserialize)]
pub struct AccountKey {
    pub account_id: String,
    pub key_set_id: String,
    #[serde(with = "crate::vault::hybrid::b64")]
    pub xwing_public_key: Vec<u8>,
}

#[derive(Serialize)]
pub struct VaultWrap {
    pub vault_id: String,
    pub account_id: String,
    pub key_set_id: String,
    #[serde(with = "crate::vault::hybrid::b64")]
    pub sealed: Vec<u8>,
}

#[derive(Clone, Deserialize)]
pub struct VaultGrant {
    pub id: String,
    pub url: String,
    pub expires_at: u64,
}

pub type GrantedKeys = Vec<(String, Vec<u8>)>;

pub fn granted(reply: &[u8]) -> Result<Option<GrantedKeys>> {
    #[derive(Deserialize)]
    struct Granted {
        vault_id: String,
        #[serde(with = "crate::vault::hybrid::b64")]
        sealed: Vec<u8>,
    }
    #[derive(Deserialize)]
    struct Reply {
        status: String,
        #[serde(default)]
        keys: Vec<Granted>,
    }
    let reply: Reply = serde_json::from_slice(reply).map_err(|e| failed(&e))?;
    Ok(match reply.status.as_str() {
        "approved" => Some(
            reply
                .keys
                .into_iter()
                .map(|k| (k.vault_id, k.sealed))
                .collect(),
        ),
        "pending" => None,
        _ => Some(Vec::new()),
    })
}

pub struct Cloud {
    api_url: String,
    dev: bool,
    http: Http,
    store: Store,
    signing_in: Mutex<HashMap<String, SigningIn>>,
    access: Mutex<HashMap<String, (String, Instant)>>,
    refreshing: tokio::sync::Mutex<()>,
    sign_ins: AtomicU64,
}

#[derive(Clone, Serialize)]
pub struct SignIn {
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_at: u64,
    status: &'static str,
}

struct SigningIn {
    view: SignIn,
    task: Option<AbortHandle>,
}

#[derive(Serialize)]
pub struct AccountView {
    account: Option<CloudAccount>,
    sign_in: Option<SignIn>,
}

#[derive(Deserialize)]
struct DeviceCode {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_in: u64,
    interval: Option<u64>,
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    expires_in: Option<u64>,
}

#[derive(Deserialize)]
struct UserInfo {
    sub: String,
    name: Option<String>,
    email: Option<String>,
    picture: Option<String>,
}

enum Poll {
    Pending,
    SlowDown,
    Done(Tokens),
    Ended(&'static str),
}

impl Cloud {
    pub fn new(api_url: &str, extra_ca: Option<&[u8]>, store: Store) -> Result<Arc<Self>, String> {
        let api_url = api_url.trim_end_matches('/').to_owned();
        if !allowed_url(&api_url) {
            return Err(format!("api_url: {api_url} must use https"));
        }
        Ok(Arc::new(Self {
            dev: extra_ca.is_some() || api_url.starts_with("http://"),
            api_url,
            http: http_client(extra_ca)?,
            store,
            signing_in: Mutex::default(),
            access: Mutex::default(),
            refreshing: tokio::sync::Mutex::default(),
            sign_ins: AtomicU64::new(0),
        }))
    }

    pub fn api_url(&self) -> &str {
        &self.api_url
    }

    pub fn dev(&self) -> bool {
        self.dev
    }

    pub fn http(&self) -> &Http {
        &self.http
    }

    async fn send(
        &self,
        request: Request<Full<Bytes>>,
        limit: usize,
    ) -> Result<(StatusCode, Bytes)> {
        let send = async {
            let response = self.http.request(request).await.map_err(|e| failed(&e))?;
            let status = response.status();
            let body = Limited::new(response.into_body(), limit)
                .collect()
                .await
                .map_err(|e| failed(&e))?
                .to_bytes();
            Ok((status, body))
        };
        timeout(TIMEOUT, send).await.map_err(|e| failed(&e))?
    }

    async fn get(&self, path: &str) -> Result<(StatusCode, Bytes)> {
        let request = Request::get(format!("{}{path}", self.api_url))
            .header(header::USER_AGENT, "innos")
            .body(Full::default())
            .map_err(|e| failed(&e))?;
        self.send(request, MAX_STORE).await
    }

    async fn catalog(&self, path: &str) -> Result<Bytes> {
        let (status, body) = self.get(path).await?;
        match status {
            StatusCode::NOT_FOUND => Err(AppError::Api(StatusCode::NOT_FOUND, "not_found")),
            status if status.is_success() => Ok(body),
            _ => Err(AppError::Api(
                StatusCode::SERVICE_UNAVAILABLE,
                "store_unavailable",
            )),
        }
    }

    pub async fn linux_app(&self, id: &str) -> Result<Bytes> {
        self.catalog(&format!("/store/linux/app/{}", encode(id)))
            .await
    }

    pub async fn linux_downloads(&self) -> Result<Bytes> {
        self.catalog("/store/linux/downloads").await
    }

    pub async fn linux_search(&self, query: &str) -> Result<Bytes> {
        let query: String = query.chars().take(80).collect();
        self.catalog(&format!("/store/linux/search?q={}", encode(&query)))
            .await
    }

    pub async fn services(&self) -> Result<Bytes> {
        self.catalog("/store/services?domains=1").await
    }

    pub async fn desktop(&self) -> Result<Bytes> {
        self.catalog("/store/desktop?downloads=1").await
    }

    async fn form(&self, path: &str, fields: &[(&str, &str)]) -> Result<(StatusCode, Bytes)> {
        let body = fields
            .iter()
            .map(|(name, value)| format!("{name}={}", encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("{}/oauth2{path}", self.api_url))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::USER_AGENT, "innos")
            .body(Full::from(body))
            .map_err(|e| failed(&e))?;
        self.send(request, MAX_BODY).await
    }

    pub async fn account(&self, user: &str) -> Result<AccountView> {
        let sign_in = self
            .signing_in
            .lock()
            .unwrap()
            .get(user)
            .map(|s| s.view.clone());
        Ok(AccountView {
            account: self.store.cloud_account(user).await?,
            sign_in,
        })
    }

    pub async fn start_sign_in(self: &Arc<Self>, user: &str) -> Result<AccountView> {
        let device_name = format!("innaticalOS on {}", host_name("a computer"));
        let (status, body) = self
            .form(
                "/device_authorization",
                &[
                    ("client_id", CLIENT_ID),
                    ("scope", SCOPE),
                    ("device_name", &device_name),
                ],
            )
            .await?;
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(AppError::Api(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        if !status.is_success() {
            return Err(failed(&format!("device_authorization: {status}")));
        }
        let code: DeviceCode = serde_json::from_slice(&body).map_err(|e| failed(&e))?;
        if !allowed_url(&code.verification_uri) {
            return Err(failed(&"verification_uri must use https"));
        }
        let view = SignIn {
            user_code: code.user_code,
            verification_uri: code.verification_uri,
            verification_uri_complete: code
                .verification_uri_complete
                .filter(|url| allowed_url(url)),
            expires_at: crate::now() + code.expires_in,
            status: "pending",
        };
        let cloud = self.clone();
        let owner = user.to_owned();
        let interval = code.interval.unwrap_or(5).clamp(1, 60);
        let task = tokio::spawn(async move {
            let status = cloud
                .wait_for_approval(&owner, &code.device_code, interval)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "signing in to innatical");
                    "failed"
                });
            cloud.finish_sign_in(&owner, status);
        });
        let previous = self.signing_in.lock().unwrap().insert(
            user.to_owned(),
            SigningIn {
                view,
                task: Some(task.abort_handle()),
            },
        );
        if let Some(task) = previous.and_then(|p| p.task) {
            task.abort();
        }
        self.account(user).await
    }

    pub fn cancel_sign_in(&self, user: &str) {
        if let Some(task) = self
            .signing_in
            .lock()
            .unwrap()
            .remove(user)
            .and_then(|s| s.task)
        {
            task.abort();
        }
    }

    fn finish_sign_in(&self, user: &str, status: &'static str) {
        let mut signing_in = self.signing_in.lock().unwrap();
        if status == "done" {
            signing_in.remove(user);
        } else if let Some(pending) = signing_in.get_mut(user) {
            pending.view.status = status;
            pending.task = None;
        }
    }

    async fn wait_for_approval(
        &self,
        user: &str,
        device_code: &str,
        mut interval: u64,
    ) -> Result<&'static str> {
        loop {
            tokio::time::sleep(Duration::from_secs(interval)).await;
            match self.poll(device_code).await? {
                Poll::Pending => {}
                Poll::SlowDown => interval += 5,
                Poll::Ended(status) => return Ok(status),
                Poll::Done(tokens) => {
                    let info = self.user_info(&tokens.access_token).await?;
                    self.store
                        .save_cloud_account(
                            user,
                            &CloudAccount {
                                id: info.sub,
                                name: info.name.unwrap_or_default(),
                                email: info.email.unwrap_or_default(),
                                picture: info.picture.filter(|url| allowed_url(url)),
                                signed_in_at: crate::now() as i64,
                            },
                            &tokens.refresh_token,
                        )
                        .await?;
                    self.keep_access(user, &tokens);
                    self.sign_ins.fetch_add(1, Ordering::Relaxed);
                    return Ok("done");
                }
            }
        }
    }

    async fn poll(&self, device_code: &str) -> Result<Poll> {
        let (status, body) = self
            .form(
                "/token",
                &[
                    ("grant_type", DEVICE_GRANT),
                    ("device_code", device_code),
                    ("client_id", CLIENT_ID),
                ],
            )
            .await?;
        if status.is_success() {
            return serde_json::from_slice(&body)
                .map(Poll::Done)
                .map_err(|e| failed(&e));
        }
        let reply: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        Ok(match reply["error"].as_str() {
            Some("authorization_pending") => Poll::Pending,
            Some("slow_down") => Poll::SlowDown,
            Some("access_denied") => Poll::Ended("denied"),
            Some("expired_token") => Poll::Ended("expired"),
            _ => return Err(failed(&format!("token: {status}"))),
        })
    }

    async fn user_info(&self, access_token: &str) -> Result<UserInfo> {
        let request = Request::get(format!("{}/oauth2/userinfo", self.api_url))
            .header(header::AUTHORIZATION, format!("Bearer {access_token}"))
            .header(header::USER_AGENT, "innos")
            .body(Full::default())
            .map_err(|e| failed(&e))?;
        let (status, body) = self.send(request, MAX_BODY).await?;
        if !status.is_success() {
            return Err(failed(&format!("userinfo: {status}")));
        }
        serde_json::from_slice(&body).map_err(|e| failed(&e))
    }

    pub async fn keep_signed_in(self: Arc<Self>) {
        let mut hourly = tokio::time::interval(Duration::from_secs(3600));
        loop {
            hourly.tick().await;
            if let Err(error) = self.refresh_due(crate::now() as i64 - REFRESH_AFTER).await {
                tracing::warn!(%error, "keeping innatical sign-ins fresh");
            }
        }
    }

    pub async fn refresh_due(&self, before: i64) -> Result<()> {
        for (user, _) in self.store.cloud_accounts_refreshed_before(before).await? {
            if let Err(error) = self.refresh(&user).await {
                tracing::warn!(%error, "refreshing an innatical sign-in");
            }
        }
        Ok(())
    }

    pub fn sign_ins(&self) -> u64 {
        self.sign_ins.load(Ordering::Relaxed)
    }

    fn keep_access(&self, user: &str, tokens: &Tokens) {
        let lasts = tokens.expires_in.unwrap_or(300).saturating_sub(60);
        self.access.lock().unwrap().insert(
            user.to_owned(),
            (
                tokens.access_token.clone(),
                Instant::now() + Duration::from_secs(lasts),
            ),
        );
    }

    async fn access_token(&self, user: &str) -> Result<String> {
        let cached = |cloud: &Self| {
            let access = cloud.access.lock().unwrap();
            access
                .get(user)
                .filter(|(_, until)| Instant::now() < *until)
                .map(|(token, _)| token.clone())
        };
        if let Some(token) = cached(self) {
            return Ok(token);
        }
        self.refresh(user).await?;
        cached(self).ok_or_else(not_signed_in)
    }

    async fn refresh(&self, user: &str) -> Result<()> {
        let _refreshing = self.refreshing.lock().await;
        let Some(token) = self.store.cloud_refresh_token(user).await? else {
            return Ok(());
        };
        let (status, body) = self
            .form(
                "/token",
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", &token),
                    ("client_id", CLIENT_ID),
                ],
            )
            .await?;
        if !status.is_success() {
            let reply: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            if reply["error"] == "invalid_grant" {
                tracing::info!("innatical ended a sign-in on this computer");
                self.access.lock().unwrap().remove(user);
                return self.store.forget_cloud_token(user, &token).await;
            }
            return Err(failed(&format!("refresh: {status}")));
        }
        let tokens: Tokens = serde_json::from_slice(&body).map_err(|e| failed(&e))?;
        if !self
            .store
            .replace_cloud_token(user, &token, &tokens.refresh_token)
            .await?
        {
            self.revoke(&tokens.refresh_token).await;
            return Ok(());
        }
        self.keep_access(user, &tokens);
        let info = self.user_info(&tokens.access_token).await?;
        self.store
            .update_cloud_profile(
                user,
                &info.name.unwrap_or_default(),
                &info.email.unwrap_or_default(),
            )
            .await
    }

    async fn desktop_call(&self, user: &str, path: &str, body: serde_json::Value) -> Result<Bytes> {
        let access = self.access_token(user).await?;
        let request = Request::post(format!("{}/os/desktop/{path}", self.api_url))
            .header(header::AUTHORIZATION, format!("Bearer {access}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::USER_AGENT, "innos")
            .body(Full::from(body.to_string()))
            .map_err(|e| failed(&e))?;
        let (status, reply) = self.send(request, MAX_BODY).await?;
        if status.is_success() {
            return Ok(reply);
        }
        if status == StatusCode::UNAUTHORIZED {
            self.access.lock().unwrap().remove(user);
        }
        let error: serde_json::Value = serde_json::from_slice(&reply).unwrap_or_default();
        Err(match error["error"].as_str() {
            Some("rate_limited") => AppError::Api(StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            Some("no_account_key") => AppError::Api(StatusCode::CONFLICT, "no_account_key"),
            _ => failed(&format!("{path}: {status}")),
        })
    }

    pub async fn account_key(&self, user: &str) -> Result<AccountKey> {
        let reply = self
            .desktop_call(user, "account-key", serde_json::json!({}))
            .await?;
        serde_json::from_slice(&reply).map_err(|e| failed(&e))
    }

    pub async fn put_vault_wraps(
        &self,
        user: &str,
        wraps: &[VaultWrap],
        forget: &[String],
    ) -> Result<()> {
        let body = serde_json::json!({ "wraps": wraps, "forget": forget });
        self.desktop_call(user, "vault-wraps", body).await.map(drop)
    }

    pub async fn start_vault_request(
        &self,
        user: &str,
        holder: &crate::vault::hybrid::Public,
        vaults: &[String],
    ) -> Result<VaultGrant> {
        let name = host_name("innaticalOS");
        let body = serde_json::json!({ "holder": holder, "vaults": vaults, "name": name });
        let reply = self.desktop_call(user, "vault-requests", body).await?;
        let grant: VaultGrant = serde_json::from_slice(&reply).map_err(|e| failed(&e))?;
        if !allowed_url(&grant.url) {
            return Err(failed(&"unexpected vault request reply"));
        }
        Ok(grant)
    }

    pub async fn vault_request_status(&self, user: &str, id: &str) -> Result<Option<GrantedKeys>> {
        let reply = self
            .desktop_call(user, "vault-request", serde_json::json!({ "id": id }))
            .await?;
        granted(&reply)
    }

    /// Adds this computer's key to the person's innaticalID, and answers with the phones on it.
    pub async fn nearby(&self, user: &str, key: &str, name: &str) -> Result<serde_json::Value> {
        let body = serde_json::json!({ "key": key, "name": name });
        let reply = self.desktop_call(user, "nearby", body).await?;
        serde_json::from_slice(&reply).map_err(|e| failed(&e))
    }

    /// Ends the sign-in of the person's phone with this key.
    pub async fn sign_out_nearby(&self, user: &str, key: &str) -> Result<()> {
        let body = serde_json::json!({ "key": key });
        self.desktop_call(user, "nearby/sign-out", body)
            .await
            .map(drop)
    }

    pub async fn sign_out(&self, user: &str) -> Result<()> {
        self.cancel_sign_in(user);
        self.access.lock().unwrap().remove(user);
        if let Some(refresh_token) = self.store.delete_cloud_account(user).await? {
            self.revoke(&refresh_token).await;
        }
        Ok(())
    }

    async fn revoke(&self, refresh_token: &str) {
        let revoked = self
            .form(
                "/revoke",
                &[
                    ("token", refresh_token),
                    ("token_type_hint", "refresh_token"),
                    ("client_id", CLIENT_ID),
                ],
            )
            .await;
        if let Err(error) = revoked {
            tracing::warn!(%error, "revoking the innatical sign-in");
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
