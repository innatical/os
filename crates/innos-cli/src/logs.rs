use std::{collections::HashSet, io::Write, time::Duration};

use anyhow::{Result, bail};
use innos_ui_client::LogLine;

use crate::{server::Server, show};

const FOLLOW_EVERY: Duration = Duration::from_secs(1);
const FOLLOW_TAIL: u32 = 5000;

#[derive(clap::Args)]
pub struct Logs {
    service: String,
    /// Keeps printing new lines
    #[arg(long, short)]
    follow: bool,
    /// How many lines to start with, at most 5000
    #[arg(long, short = 'n', default_value_t = 200)]
    tail: u32,
    /// Starts at a time like 2026-12-21T10:00:00Z, or an age like 10m, 2h or 3d
    #[arg(long)]
    since: Option<String>,
}

pub(crate) fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub(crate) fn part(service: &str, container: &str) -> String {
    let container = container
        .strip_prefix(&format!("innos-{service}-"))
        .unwrap_or(container);
    container
        .rsplit_once('-')
        .filter(|(_, n)| n.chars().all(|c| c.is_ascii_digit()))
        .map_or(container, |(name, _)| name)
        .to_owned()
}

fn text(line: &LogLine, service: &str, servers: bool) -> String {
    let at = line.at.get(5..19).unwrap_or(&line.at).replace('T', " ");
    let part = part(service, &line.container);
    match servers {
        true => format!("{at}  {}  {part}  {}", line.server_name, line.text),
        false => format!("{at}  {part}  {}", line.text),
    }
}

type Seen = (String, String, String, String);

fn key(line: &LogLine) -> Seen {
    (
        line.server.clone(),
        line.container.clone(),
        line.at.clone(),
        line.text.clone(),
    )
}

pub async fn run(server: &Server, mut args: Logs, json: bool) -> Result<()> {
    crate::names::meant(server, [&mut args.service]).await?;
    let mut lines = match server
        .service_history(&args.service, args.tail, args.since.as_deref())
        .await
    {
        Err(error) if error.code == "invalid_since" => {
            bail!("--since takes a time like 2026-12-21T10:00:00Z or an age like 10m")
        }
        Err(error) if error.code == "invalid_name" => bail!("that isn't a service's name"),
        found => found?,
    };
    if json && !args.follow {
        return show::json(&lines);
    }
    if lines.is_empty() {
        innterm::note(format!(
            "There are no logs from {} in that time",
            args.service
        ));
    }
    let mut servers: HashSet<String> = HashSet::new();
    let mut newest: Option<String> = None;
    let mut at_newest: HashSet<Seen> = HashSet::new();
    loop {
        servers.extend(lines.iter().map(|l| l.server.clone()));
        let mut out = std::io::stdout().lock();
        for line in lines {
            match newest.as_ref() {
                Some(n) if line.at < *n || (line.at == *n && at_newest.contains(&key(&line))) => {
                    continue;
                }
                Some(n) if line.at == *n => {}
                _ => {
                    newest = Some(line.at.clone());
                    at_newest.clear();
                }
            }
            match json {
                true => writeln!(out, "{}", serde_json::to_string(&line)?)?,
                false => writeln!(out, "{}", text(&line, &args.service, servers.len() > 1))?,
            }
            at_newest.insert(key(&line));
        }
        out.flush()?;
        drop(out);
        if !args.follow {
            return Ok(());
        }
        tokio::time::sleep(FOLLOW_EVERY).await;
        let since = newest.as_deref().or(Some("1s"));
        lines = match server
            .service_history(&args.service, FOLLOW_TAIL, since)
            .await
        {
            Ok(found) => found,
            Err(error) => {
                innterm::warn(show::explain(error.into()));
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
        let line = LogLine {
            server: "1".into(),
            server_name: "alpha".into(),
            container: "innos-api-web-1".into(),
            at: "2026-12-21T10:00:00.000000000Z".into(),
            text: "hi".into(),
        };
        assert_eq!(text(&line, "api", false), "12-21 10:00:00  web  hi");
        assert_eq!(text(&line, "api", true), "12-21 10:00:00  alpha  web  hi");
        assert_eq!(
            encode("2026-12-21T10:00:00+01:00"),
            "2026-12-21T10%3A00%3A00%2B01%3A00"
        );
    }
}
