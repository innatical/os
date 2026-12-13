use std::{
    io::{self, IsTerminal, Read, Write},
    path::PathBuf,
};

use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, body::Bytes, header};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::UnixStream;


const USAGE: &str = "usage: inn os secret [--mine] list
       inn os secret [--mine] get <name>
       inn os secret [--mine] set <name> [--note <text>]   (reads the value from stdin)
       inn os secret [--mine] rm <name>
       inn os secret status";

struct Client {
    socket: PathBuf,
    vault: &'static str,
}

fn explain(code: &str) -> String {
    match code {
        "forbidden" => "only root can use the server's secrets; try sudo, or --mine".into(),
        "no_person" => "this Linux user isn't anyone on this server".into(),
        "vault_locked" => {
            "these secrets are locked on this server; unlock them in the Secrets app".into()
        }
        "not_found" | "no_vault" => "there's no secret with that name".into(),
        "unauthenticated" => "couldn't tell which user is asking".into(),
        code => code.replace('_', " "),
    }
}

impl Client {
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value, String> {
        let stream = UnixStream::connect(&self.socket).await.map_err(|e| {
            format!(
                "can't reach innos at {}: {e}. Is it running?",
                self.socket.display()
            )
        })?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| e.to_string())?;
        tokio::spawn(connection);
        let separator = if path.contains('?') { '&' } else { '?' };
        let request = Request::builder()
            .method(method)
            .uri(format!("{path}{separator}vault={}", self.vault))
            .header(header::HOST, "innos")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(
                body.map(|body| body.to_string()).unwrap_or_default(),
            )))
            .map_err(|e| e.to_string())?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if status.is_success() {
            Ok(value)
        } else {
            Err(explain(value["error"].as_str().unwrap_or("request failed")))
        }
    }

    async fn find(&self, name: &str) -> Result<Option<Value>, String> {
        let items = self.call(Method::GET, "/items", None).await?;
        Ok(items.as_array().and_then(|items| {
            items
                .iter()
                .find(|item| item["name"] == name && item.get("attributes").is_none())
                .cloned()
        }))
    }

    async fn named(&self, name: &str) -> Result<String, String> {
        let item = self.find(name).await?.ok_or_else(|| explain("not_found"))?;
        Ok(item["id"].as_str().unwrap_or_default().to_owned())
    }
}

fn read_value(name: &str) -> Result<String, String> {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        let mut value = String::new();
        stdin
            .lock()
            .read_to_string(&mut value)
            .map_err(|e| e.to_string())?;
        if value.ends_with('\n') {
            value.pop();
            if value.ends_with('\r') {
                value.pop();
            }
        }
        return Ok(value);
    }
    eprint!("Value for {name}: ");
    io::stderr().flush().ok();
    let hidden = Hidden::new();
    let mut value = String::new();
    stdin.read_line(&mut value).map_err(|e| e.to_string())?;
    drop(hidden);
    eprintln!();
    Ok(value.trim_end_matches(['\r', '\n']).to_owned())
}

struct Hidden(Option<libc::termios>);

impl Hidden {
    fn new() -> Self {
        let mut old: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut old) } != 0 {
            return Self(None);
        }
        let mut quiet = old;
        quiet.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &quiet) };
        Self(Some(old))
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        if let Some(old) = &self.0 {
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, old) };
        }
    }
}

pub async fn run(args: impl Iterator<Item = String>) -> Result<(), String> {
    let mut vault = "server";
    let mut socket = std::env::var_os("INNOS_CONTROL_SOCKET")
        .map(PathBuf::from)
        .or_else(|| {
            let config = std::fs::read("/etc/innos/config.json").ok()?;
            let config: Value = serde_json::from_slice(&config).ok()?;
            config["control_socket"].as_str().map(PathBuf::from)
        })
        .unwrap_or_else(|| innos::CONTROL_SOCKET.into());
    let mut rest = Vec::new();
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mine" => vault = "mine",
            "--socket" => socket = args.next().ok_or(USAGE)?.into(),
            _ => rest.push(arg),
        }
    }
    let client = Client { socket, vault };
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    match rest.as_slice() {
        ["list"] => {
            let items = client.call(Method::GET, "/items", None).await?;
            for item in items.as_array().into_iter().flatten() {
                println!("{}", item["name"].as_str().unwrap_or_default());
            }
        }
        ["get", name] => {
            let id = client.named(name).await?;
            let item = client
                .call(Method::GET, &format!("/items/{id}"), None)
                .await?;
            println!("{}", item["value"].as_str().unwrap_or_default());
        }
        ["set", name, extra @ ..] => {
            let note = match extra {
                [] => None,
                ["--note", note] => Some(*note),
                _ => return Err(USAGE.into()),
            };
            let value = read_value(name)?;
            if value.is_empty() {
                return Err("the value is empty".into());
            }
            match client.find(name).await? {
                Some(existing) => {
                    let id = existing["id"].as_str().unwrap_or_default();
                    let note = note.map(str::to_owned).unwrap_or_else(|| {
                        existing["note"].as_str().unwrap_or_default().to_owned()
                    });
                    let body = json!({ "name": name, "value": value, "note": note });
                    client
                        .call(Method::PUT, &format!("/items/{id}"), Some(body))
                        .await?;
                }
                None => {
                    let body = json!({ "name": name, "value": value, "note": note.unwrap_or("") });
                    client.call(Method::POST, "/items", Some(body)).await?;
                }
            }
        }
        ["rm", name] => {
            let id = client.named(name).await?;
            client
                .call(Method::DELETE, &format!("/items/{id}"), None)
                .await?;
        }
        ["status"] => {
            let status = client.call(Method::GET, "/status", None).await?;
            let protection = match status["protection"].as_str() {
                Some("tpm") => "locked to this server's TPM",
                Some("host") => "protected by the system key only (no TPM)",
                Some("none") => "not protected",
                _ => "not loaded",
            };
            println!("Vault key: {protection}");
            for view in status["vaults"].as_array().into_iter().flatten() {
                let state = if !view["exists"].as_bool().unwrap_or(false) {
                    "empty".to_owned()
                } else if view["unlocked"].as_bool().unwrap_or(false) {
                    format!("{} secrets", view["secrets"])
                } else {
                    "locked".to_owned()
                };
                println!("{}: {state}", view["which"].as_str().unwrap_or_default());
            }
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
