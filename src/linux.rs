use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde::Serialize;
use tokio::process::Command;

use crate::error::{AppError, Result};

const REMOTE: &str = "flathub";

#[derive(Serialize, Clone)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub version: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Install,
    Remove,
}

#[derive(Serialize, Clone)]
pub struct Busy {
    pub id: String,
    pub action: Action,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct Status {
    pub available: bool,
    pub arch: Option<String>,
    pub installed: Vec<Installed>,
    pub busy: Vec<Busy>,
}

#[derive(Default)]
pub struct Linux {
    busy: Arc<Mutex<HashMap<String, Busy>>>,
}

pub fn valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    id.len() <= 255
        && parts.len() >= 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

async fn flatpak(args: &[&str]) -> std::result::Result<String, String> {
    let out = Command::new("flatpak")
        .args(args)
        .env("LANG", "C.UTF-8")
        .output()
        .await
        .map_err(|e| e.to_string())?;
    finish(out)
}

// Flatpak's sandbox can't start inside innos's hardened service, so changes run as their own unit.
async fn flatpak_outside(args: &[&str]) -> std::result::Result<String, String> {
    let mut wrapped = vec![
        "--quiet",
        "--wait",
        "--pipe",
        "--collect",
        "--setenv=LANG=C.UTF-8",
        "flatpak",
    ];
    wrapped.extend_from_slice(args);
    match Command::new("systemd-run")
        .args(&wrapped)
        .stdin(std::process::Stdio::null())
        .output()
        .await
    {
        Ok(out) => finish(out),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => flatpak(args).await,
        Err(error) => Err(error.to_string()),
    }
}

fn finish(out: std::process::Output) -> std::result::Result<String, String> {
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        let line = text
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("flatpak failed");
        return Err(line.trim().trim_start_matches("error: ").to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn parse_list(text: &str) -> Vec<Installed> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let id = fields.next()?.trim();
            if !valid_id(id) {
                return None;
            }
            Some(Installed {
                id: id.to_owned(),
                name: fields.next().unwrap_or(id).trim().to_owned(),
                version: fields.next().unwrap_or("").trim().to_owned(),
            })
        })
        .collect()
}

impl Linux {
    pub async fn status(&self) -> Status {
        let Ok(arch) = flatpak(&["--default-arch"]).await else {
            return Status {
                available: false,
                arch: None,
                installed: Vec::new(),
                busy: Vec::new(),
            };
        };
        let installed = flatpak(&[
            "list",
            "--system",
            "--app",
            "--columns=application,name,version",
        ])
        .await
        .map(|text| parse_list(&text))
        .unwrap_or_default();
        Status {
            available: true,
            arch: Some(arch.trim().to_owned()),
            installed,
            busy: self.busy.lock().unwrap().values().cloned().collect(),
        }
    }

    pub fn start(&self, id: &str, action: Action) -> Result<()> {
        if !valid_id(id) {
            return Err(AppError::Api(
                axum::http::StatusCode::BAD_REQUEST,
                "invalid_name",
            ));
        }
        {
            let mut busy = self.busy.lock().unwrap();
            if busy.get(id).is_some_and(|b| b.error.is_none()) {
                return Err(AppError::Api(axum::http::StatusCode::CONFLICT, "busy"));
            }
            busy.insert(
                id.to_owned(),
                Busy {
                    id: id.to_owned(),
                    action: action.clone(),
                    error: None,
                },
            );
        }
        let busy = self.busy.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let result = match action {
                Action::Install => {
                    flatpak_outside(&["install", "--system", "--noninteractive", "-y", REMOTE, &id])
                        .await
                }
                Action::Remove => {
                    flatpak_outside(&["uninstall", "--system", "--noninteractive", "-y", &id]).await
                }
            };
            let result = match result {
                Err(error) if out_of_space(&error).await => {
                    Err("There isn't enough free space for this app.".to_owned())
                }
                other => other,
            };
            let mut busy = busy.lock().unwrap();
            match result {
                Ok(_) => {
                    busy.remove(&id);
                }
                Err(error) => {
                    tracing::warn!(id, error, "flatpak");
                    if let Some(entry) = busy.get_mut(&id) {
                        entry.error = Some(error);
                    }
                }
            }
        });
        Ok(())
    }

    pub fn dismiss(&self, id: &str) {
        self.busy.lock().unwrap().remove(id);
    }
}

const LOW_SPACE: u64 = 1 << 30;

async fn out_of_space(error: &str) -> bool {
    let lower = error.to_lowercase();
    if lower.contains("disk space") || lower.contains("free space") || lower.contains("no space") {
        return true;
    }
    if !lower.contains("apply_extra") {
        return false;
    }
    let Ok(out) = Command::new("df")
        .args(["--output=avail", "-B1", "/var/lib/flatpak"])
        .output()
        .await
    else {
        return false;
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .nth(1)
        .and_then(|l| l.trim().parse::<u64>().ok())
        .is_some_and(|free| free < LOW_SPACE)
}

pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_flatpak_list() {
        let text = "org.mozilla.firefox\tFirefox\t147.0\ncom.valvesoftware.Steam\tSteam\t1.0.0.85\nnot-an-id\tx\t1\n";
        let found = parse_list(text);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, "Firefox");
        assert_eq!(found[1].version, "1.0.0.85");
    }

    #[test]
    fn encodes_queries() {
        assert_eq!(encode("vs code"), "vs%20code");
        assert_eq!(encode("a&b=c"), "a%26b%3Dc");
    }
}
