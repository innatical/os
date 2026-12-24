use std::process::Stdio;

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::{digest, rand};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http::{Method, Request, StatusCode, header};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::{
    saved::{Access, Saved, Visit},
    web::Web,
};

/// Where the `inn` that runs this as a component is. It holds the innaticalID sign-in.
const LAUNCHER: &str = "INNATICAL_CLI";
pub const VISIT: &str = "__Host-innos_visit";
const LOGIN: &str = "__Host-innos_login";

pub fn available() -> bool {
    std::env::var_os(LAUNCHER).is_some()
}

async fn launcher(command: &str) -> Result<String> {
    let path = std::env::var_os(LAUNCHER).context(
        "innaticalCloud servers need innatical's own inn. Install it from https://github.com/innatical/cli",
    )?;
    let output = Command::new(path)
        .arg(command)
        .stdin(Stdio::null())
        .output()
        .await
        .context("couldn't run inn")?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    bail!("{}", error.trim().trim_start_matches("error: "))
}

/// The innaticalID that's signed in, without asking innatical.
pub async fn email() -> Option<String> {
    if !available() {
        return None;
    }
    launcher("whoami").await.ok()
}

#[derive(Deserialize)]
pub struct Account {
    url: String,
    token: String,
    email: String,
}

#[derive(Deserialize)]
struct Listed {
    id: String,
    name: String,
    address: Option<String>,
    can_visit: bool,
}

impl Account {
    pub async fn open() -> Result<Self> {
        serde_json::from_str(&launcher("token").await?)
            .context("inn is too old. Update it with: inn update")
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.url))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(
                body.map(|body| body.to_string().into_bytes())
                    .unwrap_or_default(),
            )?;
        let reply = Web::new(None)?.send(request).await?;
        if reply.status().is_success() {
            return serde_json::from_slice(reply.body())
                .context("innatical's answer isn't readable");
        }
        let body: Value = serde_json::from_slice(reply.body()).unwrap_or_default();
        Err(match (reply.status(), body["error"].as_str()) {
            (StatusCode::UNAUTHORIZED, _) => {
                anyhow!("your sign-in ended. Sign in again with: inn login")
            }
            (StatusCode::NOT_FOUND, _) => anyhow!("you don't have access to that server"),
            (_, Some("recovery_hold")) => {
                anyhow!("your account was just recovered, so it can't reach servers for 48 hours")
            }
            (_, Some(code)) => anyhow!("innatical refused with {code}"),
            (status, None) => anyhow!("innatical answered {status}"),
        })
    }

    pub async fn servers(&self) -> Result<Vec<Saved>> {
        let listed: Vec<Listed> = self.call(Method::GET, "/cloud/servers", None).await?;
        Ok(listed
            .into_iter()
            .filter(|server| server.can_visit)
            .filter_map(|server| {
                Some(Saved {
                    name: server.name,
                    address: format!("https://{}", server.address?),
                    fingerprint: None,
                    access: Access::Cloud {
                        id: server.id,
                        visit: None,
                    },
                })
            })
            .collect())
    }

    /// Opens a server the way a browser does: Cloud signs a token for this visit, and the server swaps it for a cookie.
    pub async fn visit(&self, web: &Web, id: &str, address: &str) -> Result<Visit> {
        let mut secret = [0; 32];
        rand::fill(&mut secret).map_err(|_| anyhow!("couldn't make a random number"))?;
        let secret = URL_SAFE_NO_PAD.encode(secret);
        let nonce = URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, secret.as_bytes()));
        let opened: Value = self
            .call(
                Method::POST,
                &format!("/cloud/servers/{id}/visit"),
                Some(json!({ "nonce": nonce })),
            )
            .await?;
        let url = opened["url"].as_str().unwrap_or_default();
        if !url.starts_with(&format!("{address}/_innos/callback?token=")) {
            bail!("this server's address changed. Pick it again with: inn cloud use");
        }
        let request = Request::get(url)
            .header(header::COOKIE, format!("{LOGIN}={secret}./"))
            .body(Vec::new())?;
        let reply = web.send(request).await?;
        let cookie = reply
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|cookie| cookie.to_str().ok())
            .find_map(|cookie| {
                cookie
                    .strip_prefix(VISIT)?
                    .strip_prefix('=')?
                    .split(';')
                    .next()
            })
            .filter(|cookie| !cookie.is_empty());
        match cookie {
            Some(cookie) => Ok(Visit {
                account: self.email.clone(),
                cookie: cookie.to_owned(),
            }),
            None if reply.status() == StatusCode::FORBIDDEN => {
                bail!("{}", String::from_utf8_lossy(reply.body()).trim())
            }
            None => bail!(
                "the server couldn't be opened. It answered {}",
                reply.status()
            ),
        }
    }
}
