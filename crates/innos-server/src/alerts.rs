use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
    time::{Duration, Instant},
};

use aws_lc_rs::hmac;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, StatusCode, body::Bytes};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{sync::Notify, time::sleep};

use crate::{discord::Discord, node::Node};
use innos::{
    error::{AppError, Result},
    store::Store,
};

const KEEP_RESOLVED: u64 = 30 * 24 * 3600;
const KEEP_AT_MOST: i64 = 500;
const SEND_EVERY: Duration = Duration::from_secs(10);
const SEND_WAIT: Duration = Duration::from_secs(10);
const MOST_ANSWER: usize = 256 * 1024;
const SENT_NONE: i64 = 0;
const SENT_RAISED: i64 = 1;
const SENT_ALL: i64 = 2;
pub const WEBHOOK_SECRET: &str = "INNOS_ALERT_WEBHOOK_SECRET";
const SECRET_PREFIX: &str = "innw_";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warn,
    Bad,
}

impl Severity {
    fn name(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warn => "warn",
            Severity::Bad => "bad",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Alert {
    pub id: String,
    pub key: String,
    pub kind: String,
    pub severity: String,
    pub title: String,
    pub text: String,
    pub service: Option<String>,
    pub server: Option<String>,
    pub raised_at: i64,
    pub resolved_at: Option<i64>,
    pub dismissed_at: Option<i64>,
}

struct Unsent {
    alert: Alert,
    sent: i64,
    message: Option<String>,
}

pub struct Raise<'a> {
    pub key: String,
    pub kind: &'a str,
    pub severity: Severity,
    pub title: String,
    pub text: String,
    pub service: Option<&'a str>,
    pub server: Option<String>,
}

pub struct Alerts {
    store: Store,
    held: Mutex<BTreeMap<String, Instant>>,
    wake: Notify,
}

fn now() -> i64 {
    innos::now() as i64
}

impl Alerts {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            held: Mutex::new(BTreeMap::new()),
            wake: Notify::new(),
        }
    }

    pub async fn raise_after(&self, raise: Raise<'_>, after: Duration) -> Result<()> {
        let since = *self
            .held
            .lock()
            .unwrap()
            .entry(raise.key.clone())
            .or_insert_with(Instant::now);
        if since.elapsed() < after {
            return Ok(());
        }
        self.raise(raise).await
    }

    pub async fn raise(&self, raise: Raise<'_>) -> Result<()> {
        let pool = self.store.pool();
        let updated = sqlx::query(
            "UPDATE alerts SET severity = $2, title = $3, text = $4
             WHERE key = $1 AND resolved_at IS NULL",
        )
        .bind(&raise.key)
        .bind(raise.severity.name())
        .bind(&raise.title)
        .bind(&raise.text)
        .execute(&pool)
        .await?;
        if updated.rows_affected() > 0 {
            return Ok(());
        }
        self.insert(&raise, false).await?;
        tracing::warn!(key = raise.key, "{}", raise.title);
        self.wake.notify_one();
        innos::changes::emit(&["alerts"]);
        Ok(())
    }

    pub async fn event(&self, raise: Raise<'_>) -> Result<()> {
        self.insert(&raise, true).await?;
        self.wake.notify_one();
        innos::changes::emit(&["alerts"]);
        Ok(())
    }

    async fn insert(&self, raise: &Raise<'_>, event: bool) -> Result<()> {
        let at = now();
        sqlx::query(
            "INSERT INTO alerts (id, key, kind, severity, title, text, service, server, raised_at, resolved_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(uuid::Uuid::new_v4().simple().to_string())
        .bind(&raise.key)
        .bind(raise.kind)
        .bind(raise.severity.name())
        .bind(&raise.title)
        .bind(&raise.text)
        .bind(raise.service)
        .bind(&raise.server)
        .bind(at)
        .bind(event.then_some(at))
        .execute(&self.store.pool())
        .await?;
        Ok(())
    }

    pub async fn resolve(&self, key: &str) -> Result<()> {
        self.held.lock().unwrap().remove(key);
        let resolved = sqlx::query(
            "UPDATE alerts SET resolved_at = $2 WHERE key = $1 AND resolved_at IS NULL",
        )
        .bind(key)
        .bind(now())
        .execute(&self.store.pool())
        .await?;
        if resolved.rows_affected() > 0 {
            self.wake.notify_one();
            innos::changes::emit(&["alerts"]);
        }
        Ok(())
    }

    pub async fn keep_only(&self, prefix: &str, still: &BTreeSet<String>) -> Result<()> {
        self.held
            .lock()
            .unwrap()
            .retain(|key, _| !key.starts_with(prefix) || still.contains(key));
        let active: Vec<(String,)> = sqlx::query_as(
            "SELECT key FROM alerts WHERE resolved_at IS NULL AND substr(key, 1, length($1)) = $1",
        )
        .bind(prefix)
        .fetch_all(&self.store.pool())
        .await?;
        for (key,) in active {
            if !still.contains(&key) {
                self.resolve(&key).await?;
            }
        }
        Ok(())
    }

    pub async fn forget(&self, prefix: &str) -> Result<()> {
        self.held.lock().unwrap().retain(|key, _| !key.starts_with(prefix));
        let forgot = sqlx::query(
            "UPDATE alerts SET resolved_at = $2, sent = $3
             WHERE resolved_at IS NULL AND substr(key, 1, length($1)) = $1",
        )
        .bind(prefix)
        .bind(now())
        .bind(SENT_ALL)
        .execute(&self.store.pool())
        .await?;
        if forgot.rows_affected() > 0 {
            innos::changes::emit(&["alerts"]);
        }
        Ok(())
    }

    pub async fn list(&self) -> Result<Vec<Alert>> {
        Ok(sqlx::query_as(
            "SELECT id, key, kind, severity, title, text, service, server, raised_at, resolved_at, dismissed_at
             FROM alerts ORDER BY resolved_at IS NOT NULL, raised_at DESC LIMIT $1",
        )
        .bind(KEEP_AT_MOST)
        .fetch_all(&self.store.pool())
        .await?)
    }

    pub async fn dismiss(&self, id: &str) -> Result<bool> {
        let done = sqlx::query("UPDATE alerts SET dismissed_at = $2 WHERE id = $1 AND dismissed_at IS NULL")
            .bind(id)
            .bind(now())
            .execute(&self.store.pool())
            .await?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn webhook(&self) -> Result<Option<String>> {
        let found: Option<(String,)> = sqlx::query_as("SELECT webhook FROM alert_settings")
            .fetch_optional(&self.store.pool())
            .await?;
        Ok(found.map(|(url,)| url))
    }

    pub async fn set_webhook(&self, url: Option<&str>) -> Result<()> {
        let pool = self.store.pool();
        match url {
            Some(url) => {
                valid_webhook(url)?;
                sqlx::query(
                    "INSERT INTO alert_settings (id, webhook) VALUES (1, $1)
                     ON CONFLICT (id) DO UPDATE SET webhook = $1",
                )
                .bind(url)
                .execute(&pool)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM alert_settings").execute(&pool).await?;
            }
        }
        self.store.touched("alert_settings", "id", 1);
        Ok(())
    }

    async fn prune(&self) -> Result<()> {
        let pool = self.store.pool();
        sqlx::query("DELETE FROM alerts WHERE resolved_at IS NOT NULL AND resolved_at < $1 AND sent = $2")
            .bind(now() - KEEP_RESOLVED as i64)
            .bind(SENT_ALL)
            .execute(&pool)
            .await?;
        sqlx::query(
            "DELETE FROM alerts WHERE resolved_at IS NOT NULL AND id NOT IN
             (SELECT id FROM alerts ORDER BY raised_at DESC LIMIT $1)",
        )
        .bind(KEEP_AT_MOST)
        .execute(&pool)
        .await?;
        Ok(())
    }

    async fn unsent(&self) -> Result<Vec<Unsent>> {
        let rows: Vec<(String, i64, Option<String>)> = sqlx::query_as(
            "SELECT id, sent, message FROM alerts WHERE sent = $1 OR (sent = $2 AND resolved_at IS NOT NULL)
             ORDER BY raised_at LIMIT 50",
        )
        .bind(SENT_NONE)
        .bind(SENT_RAISED)
        .fetch_all(&self.store.pool())
        .await?;
        let all = self.list().await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, sent, message)| {
                let alert = all.iter().find(|a| a.id == id)?.clone();
                Some(Unsent { alert, sent, message })
            })
            .collect())
    }

    async fn mark(&self, id: &str, sent: i64, message: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE alerts SET sent = $2, message = COALESCE($3, message) WHERE id = $1")
            .bind(id)
            .bind(sent)
            .bind(message)
            .execute(&self.store.pool())
            .await?;
        Ok(())
    }
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

pub fn valid_webhook(url: &str) -> Result<()> {
    let ok = url.len() <= 2000
        && (url.starts_with("https://") || url.starts_with("http://"))
        && url.parse::<hyper::Uri>().is_ok_and(|uri| uri.host().is_some());
    if ok {
        Ok(())
    } else {
        Err(AppError::Api(
            axum::http::StatusCode::BAD_REQUEST,
            "invalid_webhook",
        ))
    }
}

pub fn message(alert: &Alert, resolved: bool, cluster: &str) -> serde_json::Value {
    let mark = match (resolved, alert.severity.as_str()) {
        (true, _) => "Resolved",
        (false, "bad") => "Problem",
        (false, "warn") => "Warning",
        _ => "Notice",
    };
    let line = if resolved {
        format!("{mark} on {cluster}: {}", alert.title)
    } else {
        format!("{mark} on {cluster}: {}\n{}", alert.title, alert.text)
    };
    json!({
        "text": line,
        "content": line,
        "state": if resolved { "resolved" } else { "raised" },
        "cluster": cluster,
        "alert": alert,
    })
}

pub fn new_secret() -> Result<String> {
    Ok(format!("{SECRET_PREFIX}{}", crate::visits::random()?))
}

pub fn signature(secret: &str, timestamp: i64, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let mut context = hmac::Context::with_key(&key);
    context.update(format!("{timestamp}.").as_bytes());
    context.update(body);
    let hex: String = context
        .sign()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256={hex}")
}

pub async fn secret(node: &Node) -> Result<Option<String>> {
    node.vaults
        .server_secret(WEBHOOK_SECRET)
        .await
        .map_err(|_| AppError::Api(axum::http::StatusCode::CONFLICT, "vault_locked"))
}

pub async fn rotate_secret(node: &Node) -> Result<String> {
    let secret = new_secret()?;
    node.vaults
        .set_secret_in(innos::vault::SERVER, "", WEBHOOK_SECRET, &secret)
        .await?;
    Ok(secret)
}

pub async fn forget_secret(node: &Node) -> Result<()> {
    node.vaults
        .delete_secret_in(innos::vault::SERVER, "", WEBHOOK_SECRET)
        .await?;
    Ok(())
}

pub(crate) async fn send(
    http: &innos::cloud::Http,
    method: Method,
    url: &str,
    secret: Option<&str>,
    body: &serde_json::Value,
) -> Result<(StatusCode, Bytes)> {
    let body = Bytes::from(body.to_string());
    let mut request = Request::builder()
        .method(method)
        .uri(url)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .header(hyper::header::USER_AGENT, "innos-alerts");
    if let Some(secret) = secret {
        let at = now();
        request = request
            .header("X-Innos-Timestamp", at.to_string())
            .header("X-Innos-Signature", signature(secret, at, &body));
    }
    let request = request
        .body(Full::new(body))
        .map_err(AppError::internal)?;
    let response = tokio::time::timeout(SEND_WAIT, http.request(request))
        .await
        .map_err(|_| AppError::internal("the webhook didn't answer"))?
        .map_err(AppError::internal)?;
    let status = response.status();
    let answer = Limited::new(response.into_body(), MOST_ANSWER).collect();
    let said = match tokio::time::timeout(SEND_WAIT, answer).await {
        Ok(Ok(said)) => said.to_bytes(),
        _ => Bytes::new(),
    };
    Ok((status, said))
}

pub(crate) fn accepted(status: StatusCode) -> Result<()> {
    if status.is_success() {
        Ok(())
    } else {
        Err(AppError::internal(format!("the webhook answered {status}")))
    }
}

/// Answers with the message's id where it can be changed later.
async fn deliver(
    http: &innos::cloud::Http,
    url: &str,
    secret: Option<&str>,
    alert: &Alert,
    resolved: bool,
    cluster: &str,
    earlier: Option<&str>,
) -> Result<Option<String>> {
    if let Some(discord) = Discord::at(url) {
        return discord.deliver(http, alert, resolved, cluster, earlier).await;
    }
    let body = message(alert, resolved, cluster);
    let (status, _) = send(http, Method::POST, url, secret, &body).await?;
    accepted(status)?;
    Ok(None)
}

pub async fn test_webhook(node: &Node, url: &str) -> Result<()> {
    valid_webhook(url)?;
    let http = innos::cloud::http_client(None).map_err(AppError::internal)?;
    let alert = Alert {
        id: "test".into(),
        key: "test".into(),
        kind: "test".into(),
        severity: Severity::Info.name().into(),
        title: "Alerts reach this webhook".into(),
        text: "This is a test from innos. Real alerts look like this.".into(),
        service: None,
        server: None,
        raised_at: now(),
        resolved_at: Some(now()),
        dismissed_at: None,
    };
    let secret = secret(node).await?;
    let cluster = cluster_name(node).await;
    deliver(&http, url, secret.as_deref(), &alert, false, &cluster, None)
        .await
        .map(drop)
}

async fn cluster_name(node: &Node) -> String {
    node.cluster
        .view()
        .await
        .ok()
        .flatten()
        .map(|view| view.name)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "this server".into())
}

async fn signing_secret(node: &Node) -> Result<String> {
    match secret(node).await? {
        Some(secret) => Ok(secret),
        None if !node.cluster.in_cluster() || node.cluster.leading().await => rotate_secret(node).await,
        None => Err(AppError::internal("the leader hasn't made a signing secret yet")),
    }
}

pub async fn keep_sending(node: Node) {
    let Ok(http) = innos::cloud::http_client(None) else {
        tracing::warn!("alerts can't be sent because the web client didn't start");
        return;
    };
    let alerts = node.services.alerts.clone();
    let mut failures = 0u32;
    let mut pruned: Option<Instant> = None;
    loop {
        tokio::select! {
            () = sleep(SEND_EVERY * 2u32.pow(failures.min(5))) => {}
            () = alerts.wake.notified() => {}
        }
        if pruned.is_none_or(|at| at.elapsed() > Duration::from_secs(3600)) {
            pruned = Some(Instant::now());
            if let Err(error) = alerts.prune().await {
                tracing::warn!(%error, "pruning old alerts");
            }
        }
        let (Ok(webhook), Ok(unsent)) = (alerts.webhook().await, alerts.unsent().await) else {
            continue;
        };
        if unsent.is_empty() {
            failures = 0;
            continue;
        }
        let secret = match &webhook {
            Some(_) => match signing_secret(&node).await {
                Ok(secret) => Some(secret),
                Err(error) => {
                    tracing::warn!(%error, "alerts wait for the webhook signing secret");
                    failures += 1;
                    continue;
                }
            },
            None => None,
        };
        let cluster = cluster_name(&node).await;
        let mut failed = false;
        for Unsent { alert, sent, message } in unsent {
            let resolved = alert.resolved_at.is_some();
            let event = resolved && alert.resolved_at == Some(alert.raised_at);
            let (over, next) = match (sent, resolved) {
                (SENT_NONE, false) => (Some(false), SENT_RAISED),
                (SENT_NONE, true) if event => (Some(false), SENT_ALL),
                (SENT_NONE, true) => (None, SENT_ALL),
                (_, true) => (Some(true), SENT_ALL),
                _ => continue,
            };
            let mut posted = None;
            if let (Some(url), Some(over)) = (&webhook, over) {
                let earlier = message.as_deref();
                match deliver(&http, url, secret.as_deref(), &alert, over, &cluster, earlier).await {
                    Ok(id) => posted = id,
                    Err(error) => {
                        tracing::warn!(%error, "sending an alert to the webhook");
                        failed = true;
                        break;
                    }
                }
            }
            let _ = alerts.mark(&alert.id, next, posted.as_deref()).await;
        }
        failures = if failed { failures + 1 } else { 0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhooks_must_be_web_addresses() {
        assert!(valid_webhook("https://hooks.slack.com/services/T/B/X").is_ok());
        assert!(valid_webhook("http://ntfy.lan/alerts").is_ok());
        assert!(valid_webhook("ftp://x").is_err());
        assert!(valid_webhook("https://").is_err());
        assert!(valid_webhook("not a url").is_err());
    }

    #[test]
    fn messages_read_well_in_chat() {
        let mut alert = Alert {
            id: "1".into(),
            key: "k".into(),
            kind: "database".into(),
            severity: "bad".into(),
            title: "main can't save its change log".into(),
            text: "Restoring to a point in time may not work.".into(),
            service: Some("main".into()),
            server: Some("box-2".into()),
            raised_at: 10,
            resolved_at: None,
            dismissed_at: None,
        };
        let raised = message(&alert, false, "Home lab");
        assert_eq!(
            raised["text"],
            "Problem on Home lab: main can't save its change log\nRestoring to a point in time may not work."
        );
        assert_eq!(raised["content"], raised["text"]);
        alert.resolved_at = Some(20);
        let resolved = message(&alert, true, "Home lab");
        assert_eq!(resolved["text"], "Resolved on Home lab: main can't save its change log");
        assert_eq!(resolved["state"], "resolved");
    }

    #[test]
    fn signatures_cover_the_timestamp_and_body() {
        let body = br#"{"text":"hi"}"#;
        let signed = signature("innw_test", 1700000000, body);
        assert_eq!(
            signed,
            "sha256=cde42786aa5b0b7f3865b38e78bfc34a3720603e15374bf02341a4b63f0a8c8e"
        );
        assert_ne!(signed, signature("innw_test", 1700000001, body));
        assert_ne!(signed, signature("innw_other", 1700000000, body));
        assert_ne!(signed, signature("innw_test", 1700000000, br#"{"text":"ho"}"#));
    }

    #[test]
    fn secrets_are_random_and_prefixed() {
        let (a, b) = (new_secret().unwrap(), new_secret().unwrap());
        assert!(a.starts_with("innw_") && a.len() > 40);
        assert_ne!(a, b);
    }

    fn raise(key: &str) -> Raise<'static> {
        Raise {
            key: key.into(),
            kind: "database",
            severity: Severity::Bad,
            title: key.into(),
            text: String::new(),
            service: None,
            server: None,
        }
    }

    #[tokio::test]
    async fn alerts_raise_once_resolve_and_hand_over() {
        let dir = std::env::temp_dir().join(format!("innos-alerts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let alerts = Alerts::new(crate::store::open(&dir.join("innos.db")).await.unwrap());
        alerts.raise(raise("cluster:db:a:down")).await.unwrap();
        alerts.raise(raise("cluster:db:a:down")).await.unwrap();
        alerts.raise_after(raise("cluster:db:b:down"), Duration::from_secs(60)).await.unwrap();
        alerts.event(raise("fence:a")).await.unwrap();
        let listed = alerts.list().await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed[0].resolved_at.is_none());
        let event = listed.iter().find(|a| a.key == "fence:a").unwrap();
        assert_eq!(event.resolved_at, Some(event.raised_at));

        let unsent = alerts.unsent().await.unwrap();
        assert_eq!(unsent.len(), 2);
        for Unsent { alert, .. } in &unsent {
            alerts.mark(&alert.id, SENT_RAISED, Some("m1")).await.unwrap();
        }
        alerts.keep_only("cluster:db:", &BTreeSet::new()).await.unwrap();
        let down = alerts.list().await.unwrap().into_iter().find(|a| a.key == "cluster:db:a:down").unwrap();
        assert!(down.resolved_at.is_some());
        let unsent = alerts.unsent().await.unwrap();
        let over = unsent.iter().find(|u| u.alert.id == down.id).unwrap();
        assert_eq!(over.message.as_deref(), Some("m1"));

        alerts.raise(raise("cluster:db:c:down")).await.unwrap();
        alerts.forget("cluster:").await.unwrap();
        let unsent = alerts.unsent().await.unwrap();
        assert!(unsent.iter().all(|u| u.alert.key !="cluster:db:c:down"));
        assert!(alerts.list().await.unwrap().iter().all(|a| a.resolved_at.is_some()));
        std::fs::remove_dir_all(dir).ok();
    }
}
