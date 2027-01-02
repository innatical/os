mod deploy;
mod errors;
mod files;
mod ops;
pub mod passwords;
mod search;
mod transport;
mod types;

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

use http::{Method, Request};
use serde::{Serialize, de::DeserializeOwned};

pub use errors::message;
pub use files::FilesAt;
pub use innos_seal as seal;
pub use search::{FoundFile, FoundItem, Pick, SearchAnswer, SearchApp, SearchOpened, SearchSettings};
pub use transport::{Reply, Transport};
pub use types::*;

#[derive(Debug, Clone, Default)]
pub struct ApiError {
    pub code: String,
    pub detail: Option<String>,
    pub problems: Vec<DeployProblem>,
}

impl ApiError {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            ..Default::default()
        }
    }

    pub fn signed_out(&self) -> bool {
        self.code == "unauthorized"
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.detail {
            Some(detail) => write!(f, "{}: {detail}", self.code),
            None => f.write_str(&self.code),
        }
    }
}

impl std::error::Error for ApiError {}

pub type Result<T> = std::result::Result<T, ApiError>;

#[derive(Clone)]
pub struct Api {
    base: Arc<str>,
    token: Arc<RwLock<Option<String>>>,
    http: Arc<dyn Transport>,
    me: Arc<RwLock<Option<String>>>,
    placement: Arc<RwLock<HashMap<String, String>>>,
}

impl Api {
    #[cfg(feature = "gpui")]
    pub fn new(base: &str, http: Arc<dyn http_client::HttpClient>) -> Self {
        Self::over(base, Arc::new(http))
    }

    pub fn over(base: &str, http: Arc<dyn Transport>) -> Self {
        Self {
            base: base.trim_end_matches('/').into(),
            token: Arc::default(),
            http,
            me: Arc::default(),
            placement: Arc::default(),
        }
    }

    pub fn url(&self, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") || path.starts_with("data:")
        {
            path.to_owned()
        } else {
            format!("{}{path}", self.base)
        }
    }

    pub fn token(&self) -> Option<String> {
        self.token.read().unwrap().clone()
    }

    pub fn set_token(&self, token: Option<String>) {
        *self.token.write().unwrap() = token;
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T> {
        self.call(method, path, body, false).await
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
        background: bool,
    ) -> Result<T> {
        let body = match body {
            Some(body) => Some((
                serde_json::to_vec(&body).map_err(|e| ApiError::new(e.to_string()))?,
                "application/json",
            )),
            None => None,
        };
        self.request(method, path, body, background, None).await
    }

    pub async fn upload<T: DeserializeOwned>(&self, path: &str, bytes: Vec<u8>) -> Result<T> {
        self.request(
            Method::POST,
            path,
            Some((bytes, "application/octet-stream")),
            false,
            None,
        )
        .await
    }

    pub async fn put_bytes<T: DeserializeOwned>(&self, path: &str, bytes: Vec<u8>) -> Result<T> {
        self.request(
            Method::PUT,
            path,
            Some((bytes, "application/octet-stream")),
            false,
            None,
        )
        .await
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<(Vec<u8>, &str)>,
        background: bool,
        setup: Option<&str>,
    ) -> Result<T> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{}/api{path}", self.base));
        if background {
            request = request.header("prefer", "respond-async");
        }
        if let Some(code) = setup {
            request = request.header("authorization", format!("Setup {}", code.trim()));
        } else if let Some(token) = self.token() {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let body = match body {
            Some((bytes, kind)) => {
                request = request.header("content-type", kind);
                bytes
            }
            None => Vec::new(),
        };
        let request = request
            .body(body)
            .map_err(|e| ApiError::new(e.to_string()))?;
        let response = self.http.send(request).await.map_err(|e| ApiError {
            code: "network".into(),
            detail: Some(format!("{e:#}")),
            ..Default::default()
        })?;
        let status = response.status();
        let text = response.into_body();
        let value: serde_json::Value =
            serde_json::from_slice(&text).unwrap_or(serde_json::Value::Null);
        if status.as_u16() == 401 {
            let code = match value.get("error").and_then(|e| e.as_str()) {
                Some("invalid_credentials") => "invalid_credentials",
                _ => "unauthorized",
            };
            return Err(ApiError::new(code));
        }
        if !status.is_success() {
            let code = value
                .get("error")
                .and_then(|e| e.as_str())
                .unwrap_or("server_error")
                .to_owned();
            let detail = value
                .get("detail")
                .and_then(|d| d.as_str())
                .map(str::to_owned);
            let problems = value
                .get("problems")
                .and_then(|p| serde_json::from_value(p.clone()).ok())
                .unwrap_or_default();
            return Err(ApiError {
                code,
                detail,
                problems,
            });
        }
        serde_json::from_value(value).map_err(|e| ApiError {
            code: "bad_response".into(),
            detail: Some(e.to_string()),
            ..Default::default()
        })
    }

    pub async fn bytes(&self, path: &str, limit: Option<usize>) -> Result<Vec<u8>> {
        let mut request = Request::builder()
            .method(Method::GET)
            .uri(format!("{}/api{path}", self.base));
        if let Some(token) = self.token() {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if let Some(limit) = limit {
            request = request.header("range", format!("bytes=0-{}", limit.saturating_sub(1)));
        }
        let request = request
            .body(Vec::new())
            .map_err(|e| ApiError::new(e.to_string()))?;
        let response = self.http.send(request).await.map_err(|e| ApiError {
            code: "network".into(),
            detail: Some(format!("{e:#}")),
            ..Default::default()
        })?;
        let status = response.status();
        let bytes = response.into_body();
        match status.as_u16() {
            401 => Err(ApiError::new("unauthorized")),
            200..=299 => Ok(bytes),
            _ => Err(ApiError::new("server_error")),
        }
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.send(Method::GET, path, None).await
    }

    pub async fn post<T: DeserializeOwned>(&self, path: &str, body: impl Serialize) -> Result<T> {
        let body = serde_json::to_value(body).map_err(|e| ApiError::new(e.to_string()))?;
        self.send(Method::POST, path, Some(body)).await
    }

    pub async fn put<T: DeserializeOwned>(&self, path: &str, body: impl Serialize) -> Result<T> {
        let body = serde_json::to_value(body).map_err(|e| ApiError::new(e.to_string()))?;
        self.send(Method::PUT, path, Some(body)).await
    }

    pub async fn delete<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.send(Method::DELETE, path, None).await
    }

    pub async fn look(&self) -> Result<Option<LookPrefs>> {
        self.get("/look").await
    }

    pub async fn save_look(&self, look: &LookPrefs) -> Result<serde_json::Value> {
        self.put("/look", look).await
    }

    pub async fn update(&self, check: bool) -> Result<Update> {
        self.get(if check {
            "/update?check=true"
        } else {
            "/update"
        })
        .await
    }

    pub async fn start_update(&self, version: &str) -> Result<serde_json::Value> {
        self.post("/update", serde_json::json!({ "version": version }))
            .await
    }

    pub async fn dismiss_update(&self) -> Result<serde_json::Value> {
        self.delete("/update").await
    }

    pub async fn set_update_channel(&self, channel: &str) -> Result<serde_json::Value> {
        self.put("/update/channel", serde_json::json!({ "channel": channel }))
            .await
    }

    pub async fn fleet_update(&self, check: bool) -> Result<FleetUpdate> {
        self.get(if check {
            "/cluster/update?check=true"
        } else {
            "/cluster/update"
        })
        .await
    }

    pub async fn start_fleet_update(&self, version: &str) -> Result<FleetUpdate> {
        self.post("/cluster/update", serde_json::json!({ "version": version }))
            .await
    }

    pub async fn resume_fleet_update(&self) -> Result<FleetUpdate> {
        self.post("/cluster/update/resume", serde_json::json!({}))
            .await
    }

    pub async fn cancel_fleet_update(&self) -> Result<FleetUpdate> {
        self.delete("/cluster/update").await
    }

    pub async fn set_fleet_channel(&self, channel: &str) -> Result<FleetUpdate> {
        self.put("/cluster/update/channel", serde_json::json!({ "channel": channel }))
            .await
    }

    pub async fn system_updates(&self) -> Result<SystemUpdates> {
        self.get("/system/updates").await
    }

    pub async fn set_update_schedule(&self, schedule: UpdateSchedule) -> Result<SystemUpdates> {
        self.put("/system/updates/schedule", schedule).await
    }

    pub async fn update_system_now(&self) -> Result<SystemUpdates> {
        self.post("/system/updates/now", serde_json::json!({}))
            .await
    }

    pub async fn resume_system_updates(&self) -> Result<SystemUpdates> {
        self.post("/system/updates/resume", serde_json::json!({}))
            .await
    }

    pub async fn check_packages(&self) -> Result<serde_json::Value> {
        self.post("/system/packages/check", serde_json::json!({}))
            .await
    }

    pub async fn backup_policies(&self) -> Result<BackupPolicies> {
        self.get("/backups/policy").await
    }

    pub async fn set_backup_policy(&self, policy: BackupPolicy) -> Result<BackupPolicies> {
        self.put("/backups/policy", policy).await
    }

    pub async fn set_service_backup_policy(
        &self,
        service: &str,
        policy: Option<BackupPolicy>,
    ) -> Result<BackupPolicies> {
        self.put(&format!("/services/{}/backups/policy", ops::encode(service)), policy)
            .await
    }

    pub async fn alerts(&self) -> Result<Alerts> {
        self.get("/alerts").await
    }

    pub async fn dismiss_alert(&self, server: &str, id: &str) -> Result<serde_json::Value> {
        let server = if server.is_empty() { "local" } else { server };
        self.post(&format!("/alerts/{server}/{id}/dismiss"), serde_json::json!({}))
            .await
    }

    pub async fn alert_webhook(&self) -> Result<AlertWebhook> {
        self.get("/alerts/webhook").await
    }

    pub async fn set_alert_webhook(&self, url: &str) -> Result<WebhookSecret> {
        self.put("/alerts/webhook", serde_json::json!({ "url": url }))
            .await
    }

    pub async fn rotate_alert_webhook_secret(&self) -> Result<WebhookSecret> {
        self.post("/alerts/webhook/secret", serde_json::json!({}))
            .await
    }

    pub async fn remove_alert_webhook(&self) -> Result<serde_json::Value> {
        self.delete("/alerts/webhook").await
    }

    pub async fn test_alert_webhook(&self, url: Option<&str>) -> Result<serde_json::Value> {
        self.post("/alerts/webhook/test", serde_json::json!({ "url": url }))
            .await
    }

    pub async fn offsite(&self) -> Result<Offsite> {
        self.get("/backups/offsite").await
    }

    pub async fn connect_bucket(&self, bucket: ConnectBucket) -> Result<Connected> {
        self.put("/backups/offsite", bucket).await
    }

    pub async fn disconnect_bucket(&self) -> Result<serde_json::Value> {
        self.delete("/backups/offsite").await
    }

    pub async fn backup_recovery_key(&self) -> Result<String> {
        let found: serde_json::Value = self.get("/backups/offsite/recovery-key").await?;
        Ok(found["recovery_key"].as_str().unwrap_or_default().to_owned())
    }

    pub async fn remote_backups(&self) -> Result<RemoteServices> {
        self.get("/backups/offsite/backups").await
    }

    pub async fn restore_remote(
        &self,
        service: &str,
        id: Option<&str>,
        at: Option<i64>,
    ) -> Result<serde_json::Value> {
        self.post(
            "/backups/offsite/restore",
            serde_json::json!({ "service": service, "id": id, "at": at }),
        )
        .await
    }

    pub async fn restore_everything_remote(&self) -> Result<serde_json::Value> {
        self.post("/backups/offsite/restore-all", serde_json::json!({}))
            .await
    }

    pub async fn saved_clusters(&self) -> Result<SavedClusters> {
        self.get("/backups/offsite/clusters").await
    }

    /// `anyway` starts it even when a service's data couldn't be restored.
    pub async fn restore_cluster(&self, id: &str, anyway: bool) -> Result<serde_json::Value> {
        self.post(
            "/backups/offsite/restore-cluster",
            serde_json::json!({ "id": id, "anyway": anyway }),
        )
        .await
    }

    pub async fn edition(&self) -> Result<EditionState> {
        self.get("/edition").await
    }

    pub async fn set_edition(&self, edition: &str) -> Result<serde_json::Value> {
        self.put("/edition", serde_json::json!({ "edition": edition }))
            .await
    }

    pub async fn cluster(&self) -> Result<ClusterState> {
        self.get("/cluster").await
    }

    pub async fn remote(&self) -> Result<Remote> {
        self.get("/remote").await
    }

    pub async fn tailscale(&self) -> Result<Tailscale> {
        self.get("/tailscale").await
    }

    pub async fn connect_tailscale(&self, auth_key: Option<String>) -> Result<Tailscale> {
        self.post("/tailscale/connect", serde_json::json!({ "auth_key": auth_key }))
            .await
    }

    pub async fn disconnect_tailscale(&self) -> Result<serde_json::Value> {
        self.post("/tailscale/disconnect", serde_json::json!({})).await
    }

    pub async fn add_panel_to_tailnet(&self, auth_key: Option<String>) -> Result<Tailscale> {
        self.put("/tailscale/panel", serde_json::json!({ "auth_key": auth_key }))
            .await
    }

    pub async fn remove_panel_from_tailnet(&self) -> Result<Tailscale> {
        self.delete("/tailscale/panel").await
    }

    pub async fn add_to_tailnet(&self, service: &str) -> Result<Tailscale> {
        self.put(&format!("/tailscale/services/{service}"), serde_json::json!({}))
            .await
    }

    pub async fn remove_from_tailnet(&self, service: &str) -> Result<Tailscale> {
        self.delete(&format!("/tailscale/services/{service}")).await
    }

    pub async fn machine(&self) -> Result<Machine> {
        self.get("/machine").await
    }

    pub async fn set_machine(&self, change: &MachineChange) -> Result<()> {
        self.request::<serde_json::Value>(Method::PUT, "/machine", Some((serde_json::to_vec(change).map_err(|e| ApiError::new(e.to_string()))?, "application/json")), false, None)
            .await
            .map(drop)
    }

    pub async fn network(&self) -> Result<NetworkStatus> {
        self.get("/network").await
    }

    pub async fn set_wifi(&self, enabled: bool) -> Result<()> {
        self.put::<serde_json::Value>("/network/wifi", serde_json::json!({ "enabled": enabled }))
            .await
            .map(drop)
    }

    pub async fn join_wifi(&self, ssid: &str, password: Option<&str>) -> Result<()> {
        self.post::<serde_json::Value>("/network/wifi/connect", serde_json::json!({ "ssid": ssid, "password": password }))
            .await
            .map(drop)
    }

    pub async fn forget_wifi(&self, ssid: &str) -> Result<()> {
        self.post::<serde_json::Value>("/network/wifi/forget", serde_json::json!({ "ssid": ssid }))
            .await
            .map(drop)
    }

    pub async fn bluetooth(&self) -> Result<Bluetooth> {
        self.get("/bluetooth").await
    }

    pub async fn set_bluetooth(&self, enabled: bool) -> Result<()> {
        self.put::<serde_json::Value>("/bluetooth", serde_json::json!({ "enabled": enabled }))
            .await
            .map(drop)
    }

    pub async fn scan_bluetooth(&self) -> Result<()> {
        self.post::<serde_json::Value>("/bluetooth/scan", serde_json::json!({}))
            .await
            .map(drop)
    }

    /// Runs `pair`, `connect`, `disconnect` or `forget` on a Bluetooth device.
    pub async fn bluetooth_device(&self, action: &str, address: &str) -> Result<()> {
        self.post::<serde_json::Value>(
            &format!("/bluetooth/{action}"),
            serde_json::json!({ "address": address }),
        )
        .await
        .map(drop)
    }

    pub async fn scan_wifi(&self) -> Result<()> {
        self.post::<serde_json::Value>("/network/wifi/scan", serde_json::json!({}))
            .await
            .map(drop)
    }

    pub async fn power(&self) -> Result<Power> {
        self.get("/power").await
    }

    pub async fn power_action(&self, action: &str) -> Result<()> {
        self.post::<serde_json::Value>("/power", serde_json::json!({ "action": action }))
            .await
            .map(drop)
    }

    pub async fn disk_encryption(&self) -> Result<DiskEncryption> {
        self.get("/disk/recovery-key").await
    }

    pub async fn new_disk_recovery_key(&self) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Made {
            key: String,
        }
        self.post::<Made>("/disk/recovery-key", serde_json::json!({})).await.map(|made| made.key)
    }

    /// Makes the next key. The current one works until the new one is confirmed.
    pub async fn next_disk_recovery_key(&self) -> Result<NextRecoveryKey> {
        self.post("/disk/recovery-key/next", serde_json::json!({})).await
    }

    pub async fn confirm_disk_recovery_key(&self, id: &str) -> Result<()> {
        self.put::<serde_json::Value>("/disk/recovery-key/next", serde_json::json!({ "id": id })).await.map(drop)
    }

    pub async fn has_windows(&self) -> Result<bool> {
        #[derive(serde::Deserialize)]
        struct Found {
            windows: bool,
        }
        self.get::<Found>("/power/windows").await.map(|found| found.windows)
    }

    pub async fn pair(&self) -> Result<Remote> {
        self.post("/remote/pair", serde_json::json!({})).await
    }

    pub async fn confirm_pairing(&self, account_id: &str) -> Result<serde_json::Value> {
        self.post("/remote/confirm", serde_json::json!({ "account_id": account_id })).await
    }

    pub async fn cancel_pairing(&self) -> Result<serde_json::Value> {
        self.post("/remote/cancel", serde_json::json!({})).await
    }

    pub async fn set_cloud_access(&self, on: bool) -> Result<()> {
        self.put::<serde_json::Value>("/remote/access", serde_json::json!({ "on": on }))
            .await
            .map(drop)
    }

    pub async fn innatical_id_available(&self) -> bool {
        #[derive(serde::Deserialize)]
        struct Found {
            available: bool,
        }
        self.get::<Found>("/innatical-id")
            .await
            .is_ok_and(|found| found.available)
    }

    pub async fn innatical_id(&self) -> Result<InnaticalIdLink> {
        self.get("/account/innatical-id").await
    }

    pub async fn link_innatical_id(&self) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Go {
            url: String,
        }
        self.post::<Go>("/account/innatical-id", serde_json::json!({}))
            .await
            .map(|go| go.url)
    }

    pub async fn unlink_innatical_id(&self) -> Result<()> {
        self.delete::<serde_json::Value>("/account/innatical-id")
            .await
            .map(drop)
    }

    pub async fn cloud_account(&self) -> Result<CloudAccount> {
        self.get("/cloud/account").await
    }

    pub async fn cloud_sign_in(&self) -> Result<CloudAccount> {
        self.post("/cloud/sign-in", serde_json::json!({})).await
    }

    pub async fn cancel_cloud_sign_in(&self) -> Result<()> {
        self.delete::<serde_json::Value>("/cloud/sign-in").await.map(drop)
    }

    pub async fn cloud_sign_out(&self) -> Result<()> {
        self.delete::<serde_json::Value>("/cloud/account").await.map(drop)
    }

    pub async fn desktop_people(&self) -> Result<Vec<DesktopPerson>> {
        self.get("/desktop/people").await
    }

    pub async fn disk_password_waiting(&self) -> Result<bool> {
        #[derive(serde::Deserialize)]
        struct Waiting {
            waiting: bool,
        }
        Ok(self.get::<Waiting>("/desktop/disk-password").await?.waiting)
    }

    /// Signs in the person whose password unlocked the disk.
    pub async fn disk_sign_in(&self) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Token {
            token: String,
        }
        let token: Token = self.post("/desktop/disk-password", serde_json::json!({})).await?;
        self.set_token(Some(token.token.clone()));
        Ok(token.token)
    }

    pub async fn start_desktop(&self) -> Result<serde_json::Value> {
        self.post("/desktop/session", serde_json::json!({})).await
    }

    pub async fn end_desktop(&self) -> Result<()> {
        self.delete::<serde_json::Value>("/desktop/session").await.map(drop)
    }

    pub async fn setup(&self, code: &str, username: &str, password: &str) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Token {
            token: String,
        }
        let token: Token = self
            .post("/setup", serde_json::json!({ "code": code, "username": username, "password": password }))
            .await?;
        self.set_token(Some(token.token.clone()));
        Ok(token.token)
    }

    async fn with_code<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        code: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T> {
        let body = body.map(|b| (b.to_string().into_bytes(), "application/json"));
        self.request(method, path, body, false, Some(code)).await
    }

    pub async fn check_code(&self, code: &str) -> Result<()> {
        self.with_code::<serde_json::Value>(Method::POST, "/setup/check", code, None).await.map(drop)
    }

    pub async fn setup_local(&self, code: &str) -> Result<()> {
        self.with_code::<serde_json::Value>(Method::POST, "/setup/local", code, None).await.map(drop)
    }

    pub async fn setup_cloud(&self, code: &str) -> Result<Remote> {
        self.with_code(Method::GET, "/setup/cloud", code, None).await
    }

    pub async fn setup_pair(&self, code: &str) -> Result<()> {
        self.with_code::<serde_json::Value>(Method::POST, "/setup/cloud", code, None).await.map(drop)
    }

    pub async fn setup_confirm(&self, code: &str, account_id: &str) -> Result<()> {
        let body = serde_json::json!({ "account_id": account_id });
        self.with_code::<serde_json::Value>(Method::POST, "/setup/cloud/confirm", code, Some(body)).await.map(drop)
    }

    pub async fn setup_cancel(&self, code: &str) -> Result<()> {
        self.with_code::<serde_json::Value>(Method::POST, "/setup/cloud/cancel", code, None).await.map(drop)
    }

    pub async fn setup_unlink(&self, code: &str) -> Result<()> {
        self.with_code::<serde_json::Value>(Method::POST, "/setup/cloud/unlink", code, None).await.map(drop)
    }

    pub async fn setup_join_cluster(&self, code: &str, token: &str) -> Result<()> {
        let body = serde_json::json!({ "token": token });
        self.with_code::<serde_json::Value>(Method::POST, "/setup/cluster/join", code, Some(body)).await.map(drop)
    }

    pub async fn unlink(&self) -> Result<serde_json::Value> {
        self.delete("/remote").await
    }

    pub async fn sign_out(&self) {
        if self.token().is_some() {
            let _: Result<serde_json::Value> = self.post("/logout", serde_json::json!({})).await;
        } else if let Ok(request) = Request::builder()
            .method(Method::POST)
            .uri(format!("{}/_innos/logout", self.base))
            .body(Vec::new())
        {
            let _ = self.http.send(request).await;
        }
        self.set_token(None);
    }

    pub async fn status(&self) -> Result<Status> {
        self.get("/status").await
    }

    pub async fn sign_in(&self, username: &str, password: &str) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Token {
            token: String,
        }
        let token: Token = self
            .post(
                "/login",
                serde_json::json!({ "username": username, "password": password }),
            )
            .await?;
        self.set_token(Some(token.token.clone()));
        Ok(token.token)
    }

    /// `shape` is how many pixels across and down to cut it to.
    pub async fn wallpaper(
        &self,
        style: &str,
        accent: &str,
        dark: bool,
        width: u32,
        shape: Option<(u32, u32)>,
    ) -> Result<Vec<u8>> {
        let mut path = format!("/wallpaper?style={style}&accent={accent}&dark={dark}&width={width}");
        if let Some((across, down)) = shape {
            path.push_str(&format!("&across={across}&down={down}"));
        }
        self.bytes(&path, Some(8 * 1024 * 1024)).await
    }

    /// Which photos the computer comes with.
    pub async fn wallpapers(&self) -> Result<Vec<String>> {
        self.get("/wallpapers").await
    }

    pub async fn system(&self) -> Result<System> {
        self.get("/system").await
    }

    pub async fn processes(&self, server: Option<&str>) -> Result<Processes> {
        self.get(&self.on(server, "/stats/processes")).await
    }

    pub async fn spikes(&self, server: Option<&str>) -> Result<Vec<Spike>> {
        self.get(&self.on(server, "/stats/spikes")).await
    }

    pub async fn stats(&self, server: Option<&str>, range: StatsRange) -> Result<Stats> {
        self.get(&self.on(server, &format!("/stats?range={}", range.as_str()))).await
    }
}
