use std::{collections::HashMap, path::PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

const DEFAULT_SOCKET: &str = "/run/innos/control.sock";

#[derive(Clone, Debug, Deserialize)]
pub struct Listed {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub attributes: HashMap<String, String>,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub attributes: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
}

#[derive(Debug)]
pub enum Failure {
    Locked,
    Missing,
    Other(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Locked => write!(f, "the vault is locked"),
            Failure::Missing => write!(f, "no such item"),
            Failure::Other(reason) => write!(f, "{reason}"),
        }
    }
}

pub struct Innos {
    socket: PathBuf,
}

fn decode_chunked(mut body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(end) = body.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&body[..end])
            .ok()
            .and_then(|line| usize::from_str_radix(line.split(';').next()?.trim(), 16).ok())
            .unwrap_or(0);
        if size == 0 || body.len() < end + 2 + size {
            break;
        }
        out.extend_from_slice(&body[end + 2..end + 2 + size]);
        body = &body[(end + 4 + size).min(body.len())..];
    }
    out
}

impl Innos {
    pub fn new() -> Self {
        Self {
            socket: std::env::var_os("INNOS_CONTROL_SOCKET")
                .map(PathBuf::from)
                .unwrap_or_else(|| DEFAULT_SOCKET.into()),
        }
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value, Failure> {
        let failed = |e: std::io::Error| Failure::Other(format!("innos: {e}"));
        let mut stream = UnixStream::connect(&self.socket).await.map_err(failed)?;
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        let separator = if path.contains('?') { '&' } else { '?' };
        let request = format!(
            "{method} {path}{separator}vault=mine HTTP/1.1\r\nHost: innos\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.map_err(failed)?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.map_err(failed)?;
        let split = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| Failure::Other("innos: malformed reply".into()))?;
        let head = String::from_utf8_lossy(&response[..split]).to_ascii_lowercase();
        let status: u16 = head
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(500);
        let raw = &response[split + 4..];
        let raw = if head.contains("transfer-encoding: chunked") {
            decode_chunked(raw)
        } else {
            raw.to_vec()
        };
        let value: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            return Ok(value);
        }
        Err(match value["error"].as_str() {
            Some("vault_locked") => Failure::Locked,
            Some("not_found" | "no_vault") => Failure::Missing,
            Some(code) => Failure::Other(code.to_owned()),
            None => Failure::Other(format!("innos replied {status}")),
        })
    }

    fn parse<T: DeserializeOwned>(value: Value) -> Result<T, Failure> {
        serde_json::from_value(value).map_err(|e| Failure::Other(e.to_string()))
    }

    pub async fn list(&self) -> Result<Vec<Listed>, Failure> {
        let listed: Vec<Listed> = Self::parse(self.call("GET", "/items", None).await?)?;
        Ok(listed
            .into_iter()
            .filter(|item| !item.attributes.is_empty())
            .collect())
    }

    pub async fn get(&self, id: &str) -> Result<Item, Failure> {
        Self::parse(self.call("GET", &format!("/items/{id}"), None).await?)
    }

    pub async fn create(&self, item: &Item) -> Result<String, Failure> {
        let body = serde_json::to_value(item).map_err(|e| Failure::Other(e.to_string()))?;
        let reply = self.call("POST", "/items", Some(body)).await?;
        reply["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Failure::Other("innos: no id".into()))
    }

    pub async fn update(&self, id: &str, item: &Item) -> Result<(), Failure> {
        let body = serde_json::to_value(item).map_err(|e| Failure::Other(e.to_string()))?;
        self.call("PUT", &format!("/items/{id}"), Some(body))
            .await
            .map(drop)
    }

    pub async fn delete(&self, id: &str) -> Result<(), Failure> {
        self.call("DELETE", &format!("/items/{id}"), None)
            .await
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_chunked_bodies() {
        assert_eq!(
            decode_chunked(b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"),
            b"hello world"
        );
    }
}
