use std::{collections::HashSet, io::Write, time::Duration};

use http_body_util::{BodyExt, Empty};
use hyper::{Request, body::Bytes, header};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::{client::legacy::Client, rt::TokioExecutor};
use serde::Deserialize;

use crate::deploy::tls;

pub const USAGE: &str = "usage: inn os logs <service> [-f] [--tail <n>] [--since <time>]
                   [--server <url>] [--fingerprint <fingerprint>]

Prints a service's logs from every server in the cluster, including servers that are
down and containers that were replaced. Servers keep 7 days of logs and copy them to
two others. -f keeps printing new lines. --tail is how many lines to start with (200,
at most 5000). --since takes a time like 2026-12-21T10:00:00Z or an age like 10m, 2h
or 3d. Set INNOS_TOKEN, INNOS_SERVER and INNOS_FINGERPRINT as for `inn os plan`.";

const FOLLOW_EVERY: Duration = Duration::from_secs(1);
const FOLLOW_TAIL: u32 = 5000;

type Result<T, E = String> = std::result::Result<T, E>;

struct Options {
    service: String,
    server: String,
    fingerprint: Option<String>,
    token: String,
    follow: bool,
    tail: u32,
    since: Option<String>,
}

#[derive(Deserialize, Clone, PartialEq, Eq, Hash)]
struct Line {
    server: String,
    server_name: String,
    container: String,
    at: String,
    text: String,
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Options> {
    let mut service = None;
    let mut server = std::env::var("INNOS_SERVER").ok();
    let mut fingerprint = std::env::var("INNOS_FINGERPRINT").ok();
    let mut follow = false;
    let mut tail = 200;
    let mut since = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--server" => server = Some(args.next().ok_or(USAGE)?),
            "--fingerprint" => fingerprint = Some(args.next().ok_or(USAGE)?),
            "-f" | "--follow" => follow = true,
            "--tail" | "-n" => {
                tail = args
                    .next()
                    .and_then(|n| n.parse().ok())
                    .ok_or("--tail takes a number of lines")?
            }
            "--since" => since = Some(args.next().ok_or(USAGE)?),
            "-h" | "--help" => return Err(USAGE.into()),
            _ if service.is_none() && !arg.starts_with('-') => service = Some(arg),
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
        service: service.ok_or(USAGE)?,
        server,
        fingerprint,
        token,
        follow,
        tail,
        since,
    })
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn part(service: &str, container: &str) -> String {
    let container = container
        .strip_prefix(&format!("innos-{service}-"))
        .unwrap_or(container);
    container
        .rsplit_once('-')
        .filter(|(_, n)| n.chars().all(|c| c.is_ascii_digit()))
        .map_or(container, |(name, _)| name)
        .to_owned()
}

fn show(line: &Line, service: &str, servers: bool) -> String {
    let at = line.at.get(5..19).unwrap_or(&line.at).replace('T', " ");
    let part = part(service, &line.container);
    match servers {
        true => format!("{at}  {}  {part}  {}", line.server_name, line.text),
        false => format!("{at}  {part}  {}", line.text),
    }
}

fn refused(status: u16, body: &[u8]) -> String {
    let reply: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    match (status, reply["error"].as_str()) {
        (401, _) => "the server didn't accept INNOS_TOKEN. Make a new developer token in Settings.".into(),
        (403, _) => "INNOS_TOKEN is for one project. Use a developer token for the whole cluster.".into(),
        (_, Some("invalid_since")) => "--since takes a time like 2026-12-21T10:00:00Z or an age like 10m".into(),
        (_, Some("invalid_name")) => "that isn't a service name".into(),
        (_, Some(code)) => format!("the server refused with {status} ({code})"),
        (_, None) => format!("the server refused with {status}"),
    }
}

pub async fn run(args: impl Iterator<Item = String>) -> Result<()> {
    let options = options(args)?;
    let connector = HttpsConnectorBuilder::new()
        .with_tls_config(tls(options.fingerprint.clone())?)
        .https_only()
        .enable_http1()
        .build();
    let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);
    let fetch = async |tail: u32, since: Option<&str>| -> Result<Vec<Line>> {
        let since = since.map(|s| format!("&since={}", encode(s))).unwrap_or_default();
        let uri = format!(
            "{}/api/deploy/services/{}/logs?tail={tail}{since}",
            options.server,
            encode(&options.service)
        );
        let request = Request::get(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", options.token))
            .body(Empty::new())
            .map_err(|e| e.to_string())?;
        let response = client
            .request(request)
            .await
            .map_err(|e| format!("couldn't reach {}: {e}", options.server))?;
        let status = response.status().as_u16();
        let body = response
            .into_body()
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        if status != 200 {
            return Err(refused(status, &body));
        }
        serde_json::from_slice(&body).map_err(|e| e.to_string())
    };
    let mut lines = fetch(options.tail, options.since.as_deref()).await?;
    let mut servers: HashSet<String> = HashSet::new();
    let mut newest: Option<String> = None;
    let mut at_newest: HashSet<Line> = HashSet::new();
    loop {
        servers.extend(lines.iter().map(|l| l.server.clone()));
        let mut out = std::io::stdout().lock();
        for line in lines {
            match newest.as_ref() {
                Some(n) if line.at < *n || (line.at == *n && at_newest.contains(&line)) => continue,
                Some(n) if line.at == *n => {}
                _ => {
                    newest = Some(line.at.clone());
                    at_newest.clear();
                }
            }
            writeln!(out, "{}", show(&line, &options.service, servers.len() > 1)).map_err(|e| e.to_string())?;
            at_newest.insert(line);
        }
        out.flush().map_err(|e| e.to_string())?;
        drop(out);
        if !options.follow {
            return Ok(());
        }
        tokio::time::sleep(FOLLOW_EVERY).await;
        lines = match fetch(FOLLOW_TAIL, newest.as_deref().or(Some("1s"))).await {
            Ok(found) => found,
            Err(error) => {
                eprintln!("warning: {error}");
                Vec::new()
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_part_name() {
        assert_eq!(part("api", "innos-api-web-1"), "web");
        assert_eq!(part("api", "innos-api-web"), "web");
        assert_eq!(part("api", "other"), "other");
        let line = Line {
            server: "1".into(),
            server_name: "alpha".into(),
            container: "innos-api-web-1".into(),
            at: "2026-12-21T10:00:00.000000000Z".into(),
            text: "hi".into(),
        };
        assert_eq!(show(&line, "api", false), "12-21 10:00:00  web  hi");
        assert_eq!(show(&line, "api", true), "12-21 10:00:00  alpha  web  hi");
        assert_eq!(encode("2026-12-21T10:00:00+01:00"), "2026-12-21T10%3A00%3A00%2B01%3A00");
    }
}
