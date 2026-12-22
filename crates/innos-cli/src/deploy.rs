use std::{
    io::{BufRead, Write},
    sync::Arc,
};

use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, body::Bytes, header};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::{client::legacy::Client, rt::TokioExecutor};
use rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
use serde_json::{Value, json};

use crate::client::Pinned;

pub const USAGE: &str = "usage: inn os plan <file> [--server <url>] [--fingerprint <fingerprint>]
       inn os apply <file> [--server <url>] [--fingerprint <fingerprint>] [--yes]

Shows or applies a deploy file on a cluster. Make a developer token in Settings and
set INNOS_TOKEN to it. --server (or INNOS_SERVER) is the cluster's address, like its
Cloud address or https://192.168.1.20:8090. For a server's own address, pass the
fingerprint from `sudo inn os fingerprint` (or INNOS_FINGERPRINT).";

type Result<T, E = String> = std::result::Result<T, E>;

struct Options {
    file: String,
    server: String,
    fingerprint: Option<String>,
    token: String,
    yes: bool,
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Options> {
    let mut file = None;
    let mut server = std::env::var("INNOS_SERVER").ok();
    let mut fingerprint = std::env::var("INNOS_FINGERPRINT").ok();
    let mut yes = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--server" => server = Some(args.next().ok_or(USAGE)?),
            "--fingerprint" => fingerprint = Some(args.next().ok_or(USAGE)?),
            "--yes" | "-y" => yes = true,
            _ if file.is_none() && !arg.starts_with('-') => file = Some(arg),
            _ => return Err(USAGE.into()),
        }
    }
    let server = server
        .ok_or("set the cluster's address with --server or INNOS_SERVER")?
        .trim_end_matches('/')
        .to_owned();
    let server = if server.contains("://") {
        server
    } else {
        format!("https://{server}")
    };
    let token = std::env::var("INNOS_TOKEN")
        .map_err(|_| "set INNOS_TOKEN to a developer token from Settings")?;
    Ok(Options {
        file: file.ok_or(USAGE)?,
        server,
        fingerprint,
        token,
        yes,
    })
}

pub(crate) fn tls(fingerprint: Option<String>) -> Result<ClientConfig> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    Ok(match fingerprint {
        Some(fingerprint) => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned {
                fingerprint,
                provider,
            }))
            .with_no_client_auth(),
        None => builder
            .with_root_certificates(RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.into(),
            })
            .with_no_client_auth(),
    })
}

async fn call(options: &Options, method: Method, path: &str, body: Value) -> Result<(u16, Value)> {
    let connector = HttpsConnectorBuilder::new()
        .with_tls_config(tls(options.fingerprint.clone())?)
        .https_only()
        .enable_http1()
        .build();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);
    let request = Request::builder()
        .method(method)
        .uri(format!("{}{path}", options.server))
        .header(header::AUTHORIZATION, format!("Bearer {}", options.token))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .map_err(|e| e.to_string())?;
    let response = client
        .request(request)
        .await
        .map_err(|e| format!("couldn't reach {}: {e}", options.server))?;
    let status = response.status().as_u16();
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|e| e.to_string())?
        .to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if status == 401 {
        return Err(
            "the server didn't accept INNOS_TOKEN. Make a new developer token in Settings.".into(),
        );
    }
    Ok((status, value))
}

fn show(plan: &Value) -> bool {
    let steps = plan["steps"].as_array().cloned().unwrap_or_default();
    let notes = plan["notes"].as_array().cloned().unwrap_or_default();
    if steps.is_empty() {
        println!("No changes. The cluster already matches the file.");
    }
    for step in &steps {
        let mark = match step["kind"].as_str() {
            Some("install") => "+",
            Some("remove") => "-",
            _ => "~",
        };
        println!("  {mark} {}", step["text"].as_str().unwrap_or_default());
    }
    for note in &notes {
        println!(
            "  ! {}: {}",
            note["app"].as_str().unwrap_or_default(),
            note["text"].as_str().unwrap_or_default()
        );
    }
    !steps.is_empty()
}

fn problems(reply: &Value) -> String {
    let lines: Vec<String> = reply["problems"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| match p["app"].as_str() {
            Some(app) => format!("  {app}: {}", p["message"].as_str().unwrap_or_default()),
            None => format!("  {}", p["message"].as_str().unwrap_or_default()),
        })
        .collect();
    format!("the deploy file has problems:\n{}", lines.join("\n"))
}

fn refused(status: u16, reply: &Value) -> String {
    match reply["error"].as_str() {
        Some("no_cluster") => {
            "that server isn't in a cluster. Start one in Settings › Servers.".into()
        }
        Some(code) => format!("the server refused with {status} ({code})"),
        None => format!("the server refused with {status}"),
    }
}

pub async fn run(command: &str, args: impl Iterator<Item = String>) -> Result<()> {
    let options = options(args)?;
    let source = std::fs::read_to_string(&options.file)
        .map_err(|e| format!("couldn't read {}: {e}", options.file))?;
    let body = json!({ "source": source });
    let (status, reply) =
        call(&options, Method::POST, "/api/dev/deploy/plan", body.clone()).await?;
    match status {
        200 => {}
        422 => return Err(problems(&reply)),
        _ => return Err(refused(status, &reply)),
    }
    let changes = show(&reply["plan"]);
    if command == "plan" {
        return Ok(());
    }
    if !options.yes {
        print!("{}Apply this file? [y/N] ", if changes { "\n" } else { "" });
        std::io::stdout().flush().map_err(|e| e.to_string())?;
        let mut answer = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!("Nothing changed.");
            return Ok(());
        }
    }
    let (status, reply) = call(&options, Method::PUT, "/api/dev/deploy", body).await?;
    match status {
        200 => {
            println!(
                "Applied. The cluster is making these changes now; follow along in the Deploy app."
            );
            Ok(())
        }
        422 => Err(problems(&reply)),
        _ => Err(refused(status, &reply)),
    }
}
