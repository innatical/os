use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, StatusCode,
    body::Bytes,
    header::{self, HeaderValue},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{sync::Mutex, time::timeout};

use innos::{
    cloud::Http,
    error::{AppError, Result},
};

use super::Automation;

const BASE: &str = "https://api.tailscale.com/api/v2";
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BODY: usize = 1024 * 1024;

pub struct Api {
    http: Http,
    token: Mutex<Option<Token>>,
}

struct Token {
    client_id: String,
    value: String,
    until: Instant,
}

pub struct Host {
    pub id: String,
    pub approved: bool,
}

fn failed(error: impl std::fmt::Display) -> AppError {
    AppError::Innatical(format!("tailscale: {error}"))
}

fn form(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl Api {
    pub fn new(http: Http) -> Self {
        Self {
            http,
            token: Mutex::default(),
        }
    }

    async fn send(
        &self,
        method: Method,
        url: &str,
        authorization: Option<&str>,
        body: Option<(&'static str, String)>,
    ) -> Result<(StatusCode, Value)> {
        let mut request = Request::builder()
            .method(method)
            .uri(url)
            .header(header::USER_AGENT, "innos");
        if let Some(token) = authorization {
            let value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(failed)?;
            request = request.header(header::AUTHORIZATION, value);
        }
        let request = match body {
            Some((kind, body)) => request
                .header(header::CONTENT_TYPE, kind)
                .body(Full::from(body)),
            None => request.body(Full::default()),
        }
        .map_err(failed)?;
        let send = async {
            let response = self.http.request(request).await.map_err(failed)?;
            let status = response.status();
            let body: Bytes = Limited::new(response.into_body(), MAX_BODY)
                .collect()
                .await
                .map_err(failed)?
                .to_bytes();
            Ok::<_, AppError>((status, serde_json::from_slice(&body).unwrap_or_default()))
        };
        timeout(TIMEOUT, send).await.map_err(failed)?
    }

    pub async fn token(&self, automation: &Automation) -> Result<String> {
        let mut held = self.token.lock().await;
        if let Some(token) = &*held
            && token.client_id == automation.client_id
            && token.until > Instant::now()
        {
            return Ok(token.value.clone());
        }
        #[derive(Deserialize)]
        struct Reply {
            access_token: String,
            expires_in: u64,
        }
        let body = format!(
            "client_id={}&client_secret={}",
            form(&automation.client_id),
            form(&automation.client_secret)
        );
        let kind = "application/x-www-form-urlencoded";
        let url = format!("{BASE}/oauth/token");
        let (status, reply) = self
            .send(Method::POST, &url, None, Some((kind, body)))
            .await?;
        if !status.is_success() {
            return Err(AppError::Api(
                StatusCode::BAD_REQUEST,
                "tailscale_client_refused",
            ));
        }
        let reply: Reply = serde_json::from_value(reply).map_err(failed)?;
        let life = Duration::from_secs(reply.expires_in.saturating_sub(120).max(60));
        *held = Some(Token {
            client_id: automation.client_id.clone(),
            value: reply.access_token.clone(),
            until: Instant::now() + life,
        });
        Ok(reply.access_token)
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value)> {
        let body = body.map(|body| ("application/json", body.to_string()));
        self.send(method, &format!("{BASE}{path}"), Some(token), body)
            .await
    }

    pub async fn comment(&self, token: &str, service: &str) -> Result<Option<String>> {
        let path = format!("/tailnet/-/services/{service}");
        let (status, reply) = self.call(Method::GET, &path, token, None).await?;
        match status {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => Ok(Some(
                reply["comment"].as_str().unwrap_or_default().to_owned(),
            )),
            status => Err(failed(format!("reading {service}: {status}"))),
        }
    }

    pub async fn create(
        &self,
        token: &str,
        service: &str,
        comment: &str,
        tag: &str,
        port: &str,
    ) -> Result<()> {
        let path = format!("/tailnet/-/services/{service}");
        let body = json!({
            "name": service,
            "comment": comment,
            "ports": [port],
            "tags": [tag],
        });
        let (status, reply) = self.call(Method::PUT, &path, token, Some(body)).await?;
        if !status.is_success() {
            return Err(failed(format!("creating {service}: {status} {reply}")));
        }
        Ok(())
    }

    pub async fn hosts(&self, token: &str, service: &str) -> Result<Vec<Host>> {
        let path = format!("/tailnet/-/services/{service}/devices");
        let (status, reply) = self.call(Method::GET, &path, token, None).await?;
        if !status.is_success() {
            return Err(failed(format!("listing hosts of {service}: {status}")));
        }
        Ok(reply["hosts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|host| Host {
                id: host["stableNodeID"].as_str().unwrap_or_default().to_owned(),
                approved: host["approvalLevel"]
                    .as_str()
                    .is_some_and(|level| level.starts_with("approved")),
            })
            .collect())
    }

    pub async fn approve(&self, token: &str, service: &str, device: &str) -> Result<bool> {
        let path = format!("/tailnet/-/services/{service}/device/{device}/approved");
        let body = json!({ "approved": true });
        let (status, _) = self.call(Method::POST, &path, token, Some(body)).await?;
        Ok(status.is_success())
    }

    pub async fn delete(&self, token: &str, service: &str) -> Result<()> {
        let path = format!("/tailnet/-/services/{service}");
        let (status, _) = self.call(Method::DELETE, &path, token, None).await?;
        if status.is_success() || status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        Err(failed(format!("deleting {service}: {status}")))
    }
}
