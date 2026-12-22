use std::process::Stdio;

use axum::body::Bytes;
use futures_util::{Stream, stream};
use tokio::io::{AsyncBufReadExt, BufReader};

use super::*;

const TAIL_MAX: u32 = 1000;
const LINE_CHARS: usize = 2000;
const HEARTBEAT: Duration = Duration::from_secs(30);

fn valid_since(since: &str) -> bool {
    (1..=40).contains(&since.len())
        && !since.starts_with('-')
        && since
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":.+-".contains(&b))
}

fn args(tail: u32, since: Option<&str>, follow: bool) -> Result<Vec<String>> {
    let mut args: Vec<String> = ["logs", "--no-color", "--timestamps", "--tail"]
        .map(String::from)
        .into();
    args.push(tail.min(TAIL_MAX).to_string());
    if let Some(since) = since {
        if !valid_since(since) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_since"));
        }
        args.push(format!("--since={since}"));
    }
    if follow {
        args.push("--follow".into());
    }
    Ok(args)
}

fn line(raw: &str) -> Option<Value> {
    let (container, stamped) = raw.split_once(" | ").unwrap_or(("", raw));
    let (at, text) = stamped.split_once(' ').unwrap_or(("", stamped));
    (!text.is_empty() || !at.is_empty()).then(|| {
        json!({
            "container": container.trim(),
            "at": at,
            "text": text.chars().take(LINE_CHARS).collect::<String>(),
        })
    })
}

impl Services {
    pub async fn logs(&self, name: &str, tail: u32, since: Option<&str>) -> Result<Vec<Value>> {
        self.installed(name).await?;
        let args = args(tail, since, false)?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = self.compose_output(name, &args).await?;
        Ok(String::from_utf8_lossy(&output).lines().filter_map(line).collect())
    }

    pub async fn follow(
        &self,
        name: &str,
        tail: u32,
        since: Option<&str>,
    ) -> Result<impl Stream<Item = io::Result<Bytes>> + Send + 'static> {
        self.installed(name).await?;
        let args = args(tail, since, true)?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut command = self.compose_command(name, &args).await?;
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("docker compose logs has no output"))?;
        let lines = BufReader::new(stdout).lines();
        Ok(stream::unfold(Some((lines, child)), |state| async move {
            let (mut lines, child) = state?;
            match timeout(HEARTBEAT, lines.next_line()).await {
                Err(_) => Some((Ok(Bytes::from_static(b"\n")), Some((lines, child)))),
                Ok(Ok(Some(raw))) => {
                    let chunk = line(&raw).map_or_else(Bytes::new, |v| Bytes::from(format!("{v}\n")));
                    Some((Ok(chunk), Some((lines, child))))
                }
                Ok(Ok(None)) => None,
                Ok(Err(error)) => Some((Err(error), None)),
            }
        }))
    }

    pub(super) async fn keeping_logs<T>(
        &self,
        name: &str,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        crate::logbook::flush(self, name).await;
        work.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_takes_timestamps_and_durations_only() {
        assert!(valid_since("2026-12-21T10:00:00.123456789Z"));
        assert!(valid_since("2026-12-21T10:00:00+01:00"));
        assert!(valid_since("10m"));
        assert!(!valid_since("-x"));
        assert!(!valid_since("a b"));
        assert!(!valid_since(""));
        assert_eq!(args(5000, Some("10m"), true).unwrap()[4..], ["1000", "--since=10m", "--follow"]);
    }

    #[test]
    fn reads_compose_lines() {
        let found = line("innos-api-web-1  | 2026-12-21T10:00:00.000000000Z hello | there").unwrap();
        assert_eq!(found["container"], "innos-api-web-1");
        assert_eq!(found["at"], "2026-12-21T10:00:00.000000000Z");
        assert_eq!(found["text"], "hello | there");
        assert!(line("").is_none());
    }
}
