use std::{collections::BTreeSet, fmt::Display, time::Duration};

use anyhow::{Result, anyhow, bail};
use innos_ui_client::{ApiError, message};
use innterm::{Progress, dim, println, prompt};
use jiff::{Timestamp, tz::TimeZone};
use serde::Serialize;

use crate::server::Server;

const EVERY: Duration = Duration::from_secs(1);

pub fn json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// Backups count milliseconds, everything else seconds.
fn seconds(at: i64) -> i64 {
    if at > 100_000_000_000 { at / 1000 } else { at }
}

pub fn date(at: i64) -> String {
    Timestamp::from_second(seconds(at)).map_or_else(
        |_| "unknown".into(),
        |at| {
            at.to_zoned_datetime(TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        },
    )
}

pub fn ago(at: i64) -> String {
    let seconds = Timestamp::now().as_second() - seconds(at);
    match seconds {
        ..60 => "just now".into(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86_400 => format!("{}h ago", seconds / 3600),
        86_400..2_592_000 => format!("{}d ago", seconds / 86_400),
        _ => date(at)[..10].to_owned(),
    }
}

pub fn span(seconds: u64) -> String {
    match seconds {
        ..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
        _ => format!("{}d {}h", seconds / 86_400, seconds % 86_400 / 3600),
    }
}

pub fn size(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if size < 1000.0 {
            return match unit {
                "B" | "KB" => format!("{size:.0} {unit}"),
                _ => format!("{size:.1} {unit}"),
            };
        }
        size /= 1000.0;
    }
    format!("{size:.1} TB")
}

/// A moment like `2026-12-21T10:00:00Z`, `2026-12-21 10:00` in this computer's time zone, or an age like `10m` or `3d`.
pub fn moment(text: &str) -> Result<i64> {
    let text = text.trim();
    if let Some((number, unit)) = text.split_at_checked(text.len().saturating_sub(1))
        && let Ok(number) = number.parse::<u32>()
        && let Some(seconds) = [("s", 1), ("m", 60), ("h", 3600), ("d", 86_400)]
            .iter()
            .find_map(|(name, seconds)| (*name == unit).then_some(*seconds))
    {
        return Ok(Timestamp::now().as_second() - i64::from(number) * seconds);
    }
    if let Ok(at) = text.parse::<Timestamp>() {
        return Ok(at.as_second());
    }
    text.parse::<jiff::civil::DateTime>()
        .ok()
        .and_then(|at| at.to_zoned_datetime(TimeZone::system()).ok())
        .map(|at| at.timestamp().as_second())
        .ok_or_else(|| anyhow!("{text:?} isn't a time. Use one like \"2026-12-21 10:00\", or an age like 10m, 2h or 3d"))
}

/// A thing's details, one to a line.
#[derive(Default)]
pub struct Facts(Vec<(String, String)>);

impl Facts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn row(&mut self, name: &str, value: &dyn Display) {
        self.0.push((name.to_owned(), value.to_string()));
    }

    pub fn print(&self) {
        let width = self
            .0
            .iter()
            .map(|(name, _)| name.chars().count())
            .max()
            .unwrap_or_default();
        for (name, value) in &self.0 {
            println!("{}  {value}", dim(format!("{name:width$}")));
        }
    }
}

pub fn confirm(yes: bool, question: &str) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !prompt::interactive() {
        bail!("this needs a yes. Add --yes to go ahead without asking");
    }
    match prompt::confirm(question, false)? {
        true => Ok(()),
        false => bail!("nothing changed"),
    }
}

fn lower(text: &str) -> String {
    let mut letters = text.chars();
    match (letters.next(), letters.clone().next()) {
        (Some(first), Some(next)) if next.is_lowercase() => {
            first.to_lowercase().chain(letters).collect()
        }
        _ => text.to_owned(),
    }
}

pub fn explain(error: anyhow::Error) -> anyhow::Error {
    let api = match error.downcast::<ApiError>() {
        Ok(api) => api,
        Err(error) => return error,
    };
    if !api.problems.is_empty() {
        let lines: Vec<_> = api
            .problems
            .iter()
            .map(|problem| match &problem.service {
                Some(service) => format!("  {service}: {}", problem.message),
                None => format!("  {}", problem.message),
            })
            .collect();
        return anyhow!("the deploy file has problems:\n{}", lines.join("\n"));
    }
    match (api.code.as_str(), &api.detail) {
        ("reauthentication_required", _) => {
            anyhow!(
                "this needs a recent sign-in. Run inn login, then try again within five minutes"
            )
        }
        ("project_token", _) => {
            anyhow!("that token doesn't reach this. Use one for this project or the whole cluster")
        }
        ("clustering_off", _) => anyhow!(
            "clusters need the Pro edition, which is free. Switch with: inn os updates edition pro"
        ),
        ("no_cluster", _) => {
            anyhow!(
                "this server isn't in a cluster, which deploys and databases need. Start one with: inn os cluster create <name>"
            )
        }
        ("bad_response", _) => {
            anyhow!("the server's answer isn't one this inn knows. Update both and try again")
        }
        (_, Some(detail)) => anyhow!("{detail}"),
        (code, None) => match message(code) {
            Some(text) => anyhow!(
                "{}",
                lower(
                    text.trim_end_matches(" Reload the page.")
                        .trim_end_matches('.')
                )
            ),
            None => anyhow!("the server refused with {code}"),
        },
    }
}

fn step(action: &str, step: &str) -> String {
    let words = |text: &str| text.replace('_', " ");
    match step {
        "" | "preparing" => words(action),
        step => format!("{}: {}", words(action), words(step)),
    }
}

/// Follows what the server is doing to `service` until it's finished.
pub async fn wait(server: &Server, service: &str) -> Result<()> {
    let mut shown: Option<(String, Progress)> = None;
    let mut missing = 0;
    loop {
        let jobs = server.jobs().await?;
        let mine = jobs.iter().filter(|job| job.name == service);
        let Some(job) = mine.max_by_key(|job| (!job.done, job.started_at)) else {
            missing += 1;
            if missing > 2 {
                return Ok(());
            }
            tokio::time::sleep(EVERY).await;
            continue;
        };
        if job.done {
            return match (&job.detail, &job.error) {
                (Some(detail), Some(_)) => Err(anyhow!("{detail}")),
                (None, Some(code)) => Err(explain(ApiError::new(code.as_str()).into())),
                _ => Ok(()),
            };
        }
        let text = format!("{service}: {}", step(&job.action, &job.step));
        if shown.as_ref().is_none_or(|(old, _)| *old != text) {
            drop(shown.take());
            shown = Some((text.clone(), Progress::start(&text)));
        }
        if let (Some((_, bar)), Some(progress)) = (&shown, &job.progress)
            && let Some(total) = progress.total
        {
            bar.set(progress.done, total);
        }
        tokio::time::sleep(EVERY).await;
    }
}

/// The id of a server in the cluster, by its name or id.
pub async fn node(server: &Server, wanted: &str) -> Result<String> {
    let servers = server.servers().await?;
    if let Some(found) = servers
        .iter()
        .find(|s| s.id == wanted || s.name.eq_ignore_ascii_case(wanted))
    {
        return Ok(found.id.clone());
    }
    let names: BTreeSet<_> = servers.iter().map(|s| s.name.as_str()).collect();
    bail!(
        "there's no server called {wanted:?} in the cluster. It has {}",
        list(names)
    )
}

pub fn list<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let names: Vec<_> = names.into_iter().collect();
    match names.as_slice() {
        [] => "none".into(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_moments() {
        let now = Timestamp::now().as_second();
        assert!((moment("2h").unwrap() - (now - 7200)).abs() <= 1);
        assert_eq!(moment("2026-12-21T10:00:00Z").unwrap(), 1_797_847_200);
        assert!(moment("2026-12-21 10:00").is_ok());
        assert!(moment("soon").is_err() && moment("").is_err() && moment("5é").is_err());
    }

    #[test]
    fn shows_sizes_and_spans() {
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_500_000), "1.5 MB");
        assert_eq!(size(2_000_000_000_000), "2.0 TB");
        assert_eq!(span(93_600), "1d 2h");
        assert_eq!(date(1_798_061_797_668), date(1_798_061_797));
        assert_eq!(list(["a", "b", "c"]), "a, b and c");
    }

    #[test]
    fn explains_errors() {
        let text = |code: &str| explain(ApiError::new(code).into()).to_string();
        assert_eq!(
            text("invalid_credentials"),
            "that username and password don't match"
        );
        assert_eq!(text("odd"), "the server refused with odd");
        assert_eq!(explain(anyhow!("plain")).to_string(), "plain");
    }
}
