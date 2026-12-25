use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, SeekFrom},
    path::{Path, PathBuf},
    sync::RwLock,
};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::Mutex,
};

use innos::error::{AppError, Result};

mod collect;
mod send;
pub mod settings;
mod ship;

pub use collect::{flush, keep_collecting};
pub use send::{deliver, keep_sending};
pub use settings::Keep;
pub use ship::keep_shipping;

pub const LOCAL: &str = "local";
pub const TAIL_MAX: usize = 5000;
const LINE_CHARS: usize = 16 * 1024;
const CURSORS: &str = "cursors.json";
const KEEP: &str = "keep.json";
const SENT: &str = "sent.json";
const READ_CHUNK: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Line {
    pub server: String,
    pub container: String,
    pub at: String,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Append {
    pub source: String,
    pub service: String,
    pub hour: String,
    pub offset: u64,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Read {
    pub service: String,
    pub since: Option<String>,
    pub tail: usize,
}

type Segment = (String, String, String);

#[derive(Default)]
struct State {
    cursors: HashMap<String, String>,
    changed: bool,
    sizes: BTreeMap<Segment, u64>,
}

pub struct Logbook {
    dir: PathBuf,
    source: RwLock<String>,
    keep: RwLock<Keep>,
    state: Mutex<State>,
}

fn valid_source(source: &str) -> bool {
    source == LOCAL || (!source.is_empty() && source.len() <= 20 && source.bytes().all(|b| b.is_ascii_digit()))
}

fn valid_hour(hour: &str) -> bool {
    let b = hour.as_bytes();
    b.len() == 13
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            _ => c.is_ascii_digit(),
        })
}

fn stamped(at: &str) -> bool {
    at.len() >= 20 && valid_hour(&at[..13]) && at.ends_with('Z')
}

pub fn fixed(at: jiff::Timestamp) -> String {
    format!("{}.{:09}Z", at.strftime("%Y-%m-%dT%H:%M:%S"), at.subsec_nanosecond())
}

pub fn since(text: &str) -> Result<String> {
    let invalid = || AppError::Api(StatusCode::BAD_REQUEST, "invalid_since");
    let text = text.trim();
    if let Ok(at) = text.parse::<jiff::Timestamp>() {
        return Ok(fixed(at));
    }
    let split = text.find(|c: char| !c.is_ascii_digit()).ok_or_else(invalid)?;
    let (amount, unit) = text.split_at(split);
    let amount: i64 = amount.parse().map_err(|_| invalid())?;
    let seconds = match unit {
        "s" => amount,
        "m" => amount * 60,
        "h" => amount * 3600,
        "d" => amount * 86_400,
        _ => return Err(invalid()),
    };
    let at = jiff::Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_secs(seconds))
        .map_err(|_| invalid())?;
    Ok(fixed(at))
}

fn cutoff(keep: Keep) -> String {
    let at = jiff::Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_hours(keep.hours.into()))
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    at.strftime("%Y-%m-%dT%H").to_string()
}

fn parse(server: &str, raw: &str) -> Option<Line> {
    let (at, rest) = raw.split_once(' ')?;
    let (container, text) = rest.split_once(' ').unwrap_or((rest, ""));
    Some(Line {
        server: server.to_owned(),
        container: container.to_owned(),
        at: at.to_owned(),
        text: text.to_owned(),
    })
}

pub fn merge(mut lines: Vec<Line>, tail: usize) -> Vec<Line> {
    lines.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.server.cmp(&b.server)));
    let mut seen = HashSet::new();
    lines.retain(|line| seen.insert(line.clone()));
    lines.split_off(lines.len().saturating_sub(tail))
}

async fn tail_lines(path: &Path, want: usize, since: Option<&str>) -> io::Result<Vec<String>> {
    let mut file = fs::File::open(path).await?;
    let mut pos = file.metadata().await?.len();
    let mut carry: Vec<u8> = Vec::new();
    let mut lines = Vec::new();
    while pos > 0 && lines.len() < want {
        let start = pos.saturating_sub(READ_CHUNK);
        let mut buf = vec![0; (pos - start) as usize];
        file.seek(SeekFrom::Start(start)).await?;
        file.read_exact(&mut buf).await?;
        buf.extend_from_slice(&carry);
        let mut parts: Vec<&[u8]> = buf.split(|b| *b == b'\n').collect();
        carry = if start > 0 { parts.remove(0).to_vec() } else { Vec::new() };
        let mut older = false;
        for part in parts.into_iter().rev().filter(|p| !p.is_empty()) {
            let line = String::from_utf8_lossy(part).into_owned();
            older |= since.is_some_and(|since| line.as_str() < since);
            lines.push(line);
        }
        if older {
            break;
        }
        pos = start;
    }
    lines.reverse();
    Ok(lines)
}

async fn private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir).await?;
    fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).await
}

async fn append(path: &Path, text: &str) -> io::Result<u64> {
    if let Some(parent) = path.parent() {
        private_dir(parent).await?;
    }
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .await?;
    file.write_all(text.as_bytes()).await?;
    file.flush().await?;
    Ok(file.metadata().await?.len())
}

async fn listed(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let Ok(mut entries) = fs::read_dir(dir).await else {
        return found;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if let Some(name) = entry.file_name().to_str() {
            found.push((name.to_owned(), entry.path()));
        }
    }
    found
}

impl Logbook {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            source: RwLock::new(LOCAL.to_owned()),
            keep: RwLock::default(),
            state: Mutex::default(),
        }
    }

    async fn saved<T: serde::de::DeserializeOwned>(&self, file: &str) -> Option<T> {
        let bytes = fs::read(self.dir.join(file)).await.ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    async fn save<T: Serialize>(&self, file: &str, value: &T) -> io::Result<()> {
        let fresh = self.dir.join(format!("{file}.new"));
        private_dir(&self.dir).await?;
        fs::write(&fresh, serde_json::to_vec(value)?).await?;
        fs::rename(&fresh, self.dir.join(file)).await
    }

    pub fn keep(&self) -> Keep {
        *self.keep.read().unwrap()
    }

    pub async fn set_keep(&self, keep: Keep) {
        if self.keep() == keep {
            return;
        }
        match self.save(KEEP, &keep).await {
            Ok(()) => *self.keep.write().unwrap() = keep,
            Err(error) => tracing::warn!(%error, "saving how long logs are kept"),
        }
    }

    async fn sent(&self) -> Option<send::Sent> {
        self.saved(SENT).await
    }

    async fn save_sent(&self, sent: &send::Sent) -> io::Result<()> {
        self.save(SENT, sent).await
    }

    async fn forget_sent(&self) {
        let _ = fs::remove_file(self.dir.join(SENT)).await;
    }

    pub fn source(&self) -> String {
        self.source.read().unwrap().clone()
    }

    pub fn set_source(&self, source: String) {
        *self.source.write().unwrap() = source;
    }

    fn segment(&self, source: &str, service: &str, hour: &str) -> PathBuf {
        self.dir.join(service).join(source).join(format!("{hour}.log"))
    }

    async fn segments(&self) -> Vec<(Segment, PathBuf)> {
        let mut found = Vec::new();
        for (service, path) in listed(&self.dir).await {
            if !crate::services::valid_name(&service) {
                continue;
            }
            for (source, path) in listed(&path).await {
                if !valid_source(&source) {
                    continue;
                }
                for (file, path) in listed(&path).await {
                    if let Some(hour) = file.strip_suffix(".log").filter(|h| valid_hour(h)) {
                        found.push(((service.clone(), source.clone(), hour.to_owned()), path));
                    }
                }
            }
        }
        found
    }

    pub async fn load(&self) {
        let cursors = self.saved(CURSORS).await.unwrap_or_default();
        if let Some(keep) = self.saved(KEEP).await {
            *self.keep.write().unwrap() = keep;
        }
        let mut sizes = BTreeMap::new();
        for ((service, source, hour), path) in self.segments().await {
            if let Ok(meta) = fs::metadata(&path).await {
                sizes.insert((source, service, hour), meta.len());
            }
        }
        let mut state = self.state.lock().await;
        state.cursors = cursors;
        state.sizes = sizes;
    }

    pub async fn cursor(&self, container: &str) -> Option<String> {
        self.state.lock().await.cursors.get(container).cloned()
    }

    pub async fn take(&self, id: &str, service: &str, container: &str, lines: Vec<String>) {
        let source = self.source();
        let mut state = self.state.lock().await;
        let cursor = state.cursors.get(id).cloned();
        let mut hours: BTreeMap<String, String> = BTreeMap::new();
        let mut newest = cursor.clone();
        for line in &lines {
            let (at, text) = line.split_once(' ').unwrap_or((line, ""));
            if !stamped(at) || cursor.as_deref().is_some_and(|c| at <= c) {
                continue;
            }
            let text: String = text.chars().take(LINE_CHARS).collect();
            let chunk = hours.entry(at[..13].to_owned()).or_default();
            chunk.push_str(&format!("{at} {container} {text}\n"));
            if newest.as_deref().is_none_or(|n| at > n) {
                newest = Some(at.to_owned());
            }
        }
        for (hour, text) in hours {
            match append(&self.segment(&source, service, &hour), &text).await {
                Ok(len) => {
                    state.sizes.insert((source.clone(), service.to_owned(), hour), len);
                }
                Err(error) => tracing::warn!(%error, service, "writing service logs"),
            }
        }
        if let Some(newest) = newest.filter(|n| cursor.as_ref() != Some(n)) {
            state.cursors.insert(id.to_owned(), newest);
            state.changed = true;
        }
    }

    pub async fn save_cursors(&self, live: &HashSet<String>) {
        let mut state = self.state.lock().await;
        let before = state.cursors.len();
        state.cursors.retain(|id, _| live.contains(id));
        if !state.changed && before == state.cursors.len() {
            return;
        }
        let saved = self.save(CURSORS, &state.cursors).await;
        match saved {
            Ok(()) => state.changed = false,
            Err(error) => tracing::warn!(%error, "saving log cursors"),
        }
    }

    pub async fn own(&self, source: &str) -> Vec<(String, String, u64)> {
        let oldest = cutoff(self.keep());
        self.state
            .lock()
            .await
            .sizes
            .iter()
            .filter(|((s, _, hour), _)| s == source && *hour >= oldest)
            .map(|((_, service, hour), len)| (service.clone(), hour.clone(), *len))
            .collect()
    }

    pub async fn have(&self, source: &str) -> BTreeMap<String, u64> {
        self.state
            .lock()
            .await
            .sizes
            .iter()
            .filter(|((s, ..), _)| s == source)
            .map(|((_, service, hour), len)| (format!("{service}/{hour}"), *len))
            .collect()
    }

    pub async fn chunk(&self, source: &str, service: &str, hour: &str, offset: u64, max: usize) -> io::Result<String> {
        let mut file = fs::File::open(self.segment(source, service, hour)).await?;
        file.seek(SeekFrom::Start(offset)).await?;
        let mut buf = Vec::with_capacity(max);
        file.take(max as u64).read_to_end(&mut buf).await?;
        let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        buf.truncate(end);
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    pub async fn receive(&self, sent: Append) -> Result<u64> {
        if !crate::services::valid_name(&sent.service)
            || !valid_source(&sent.source)
            || !valid_hour(&sent.hour)
            || sent.source == LOCAL
        {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_request"));
        }
        if sent.source == self.source() {
            return Err(AppError::Api(StatusCode::CONFLICT, "own_logs"));
        }
        let end = sent.offset + sent.text.len() as u64;
        if sent.hour < cutoff(self.keep()) {
            return Ok(end);
        }
        let path = self.segment(&sent.source, &sent.service, &sent.hour);
        let mut state = self.state.lock().await;
        let len = fs::metadata(&path).await.map_or(0, |m| m.len());
        if len != sent.offset {
            return Ok(len);
        }
        let len = append(&path, &sent.text).await?;
        state.sizes.insert((sent.source, sent.service, sent.hour), len);
        Ok(len)
    }

    pub async fn read(&self, service: &str, since: Option<&str>, tail: usize) -> Vec<Line> {
        let tail = tail.clamp(1, TAIL_MAX);
        let from = since.map(|s| s.get(..13).unwrap_or(s).to_owned());
        let mut files: Vec<(String, String, PathBuf)> = Vec::new();
        for (source, path) in listed(&self.dir.join(service)).await {
            if !valid_source(&source) {
                continue;
            }
            for (file, path) in listed(&path).await {
                if let Some(hour) = file.strip_suffix(".log").filter(|h| valid_hour(h))
                    && from.as_deref().is_none_or(|from| hour >= from)
                {
                    files.push((hour.to_owned(), source.clone(), path));
                }
            }
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        let mut lines = Vec::new();
        let mut index = 0;
        while index < files.len() {
            let hour = files[index].0.clone();
            while index < files.len() && files[index].0 == hour {
                let (_, source, path) = &files[index];
                for raw in tail_lines(path, tail, since).await.unwrap_or_default() {
                    if let Some(line) = parse(source, &raw)
                        && since.is_none_or(|since| line.at.as_str() >= since)
                    {
                        lines.push(line);
                    }
                }
                index += 1;
            }
            if lines.len() >= tail {
                break;
            }
        }
        merge(lines, tail)
    }

    pub async fn prune(&self) {
        let keep = self.keep();
        let oldest = cutoff(keep);
        let mut segments: Vec<(Segment, PathBuf, u64)> = Vec::new();
        for (segment, path) in self.segments().await {
            let len = fs::metadata(&path).await.map_or(0, |m| m.len());
            segments.push((segment, path, len));
        }
        segments.sort_by(|a, b| a.0.2.cmp(&b.0.2));
        let mut total: u64 = segments.iter().map(|s| s.2).sum();
        let mut gone = Vec::new();
        for ((service, source, hour), path, len) in segments {
            if hour >= oldest && total <= keep.bytes {
                break;
            }
            if fs::remove_file(&path).await.is_ok() {
                total -= len;
                gone.push((source, service, hour));
            }
        }
        if gone.is_empty() {
            return;
        }
        let mut state = self.state.lock().await;
        for segment in gone {
            state.sizes.remove(&segment);
        }
        drop(state);
        for (service, path) in listed(&self.dir).await {
            if !crate::services::valid_name(&service) {
                continue;
            }
            for (_, source) in listed(&path).await {
                let _ = fs::remove_dir(&source).await;
            }
            let _ = fs::remove_dir(&path).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now_at(seconds_ago: i64) -> String {
        fixed(
            jiff::Timestamp::now()
                .checked_sub(jiff::SignedDuration::from_secs(seconds_ago))
                .unwrap(),
        )
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("innos-logbook-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn checks_hours_sources_and_since() {
        assert!(valid_hour("2026-12-21T10"));
        assert!(!valid_hour("2026-12-21T1"));
        assert!(!valid_hour("../../../etc"));
        assert!(valid_source("12345") && valid_source(LOCAL));
        assert!(!valid_source("..") && !valid_source(""));
        assert_eq!(since("2026-12-21T10:00:00Z").unwrap(), "2026-12-21T10:00:00.000000000Z");
        assert_eq!(since("2026-12-21T10:00:00.5+01:00").unwrap(), "2026-12-21T09:00:00.500000000Z");
        assert!(since("10m").unwrap() < now_at(0));
        assert!(since("x").is_err() && since("10y").is_err());
    }

    #[tokio::test]
    async fn keeps_lines_once_and_reads_the_end_across_servers() {
        let dir = scratch("read");
        let book = Logbook::new(dir.clone());
        book.set_source("1".into());
        let (a, b, c) = (now_at(30), now_at(20), now_at(10));
        book.take("c1", "api", "innos-api-web-1", vec![format!("{a} one"), format!("{b} two")]).await;
        book.take("c1", "api", "innos-api-web-1", vec![format!("{b} two"), format!("{c} three"), "junk".into()]).await;
        let lines = book.read("api", None, 10).await;
        let texts: Vec<_> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["one", "two", "three"]);
        assert_eq!(lines[0].server, "1");
        assert_eq!(lines[0].container, "innos-api-web-1");
        assert_eq!(book.read("api", None, 2).await.len(), 2);
        assert_eq!(book.read("api", Some(&b), 10).await.len(), 2);

        let replica = Logbook::new(scratch("replica"));
        replica.set_source("2".into());
        let own = book.own("1").await;
        assert_eq!(own.len(), 1);
        let (service, hour, len) = own[0].clone();
        let text = book.chunk("1", &service, &hour, 0, 1 << 20).await.unwrap();
        assert_eq!(text.len() as u64, len);
        let sent = |offset, text: &str| Append { source: "1".into(), service: service.clone(), hour: hour.clone(), offset, text: text.into() };
        assert_eq!(replica.receive(sent(5, &text)).await.unwrap(), 0);
        assert_eq!(replica.receive(sent(0, &text)).await.unwrap(), len);
        assert_eq!(replica.receive(sent(0, &text)).await.unwrap(), len);
        assert_eq!(replica.have("1").await[&format!("{service}/{hour}")], len);
        assert_eq!(replica.read("api", None, 10).await, lines);
        assert!(replica.receive(Append { source: "2".into(), ..sent(0, "x") }).await.is_err());
        assert!(replica.receive(Append { hour: "../x".into(), ..sent(0, "x") }).await.is_err());
        let both = merge([lines.clone(), replica.read("api", None, 10).await].concat(), 10);
        assert_eq!(both, lines);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn prunes_old_segments_and_remembers_cursors() {
        let dir = scratch("prune");
        let book = Logbook::new(dir.clone());
        let old = dir.join("api").join(LOCAL).join("2000-01-01T00.log");
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::write(&old, "2000-01-01T00:00:00.000000000Z c x\n").unwrap();
        let at = now_at(5);
        book.take("c1", "api", "c", vec![format!("{at} fresh")]).await;
        book.save_cursors(&HashSet::from(["c1".to_owned()])).await;
        book.prune().await;
        assert!(!old.exists());
        assert_eq!(book.read("api", None, 10).await.len(), 1);
        let again = Logbook::new(dir.clone());
        again.load().await;
        assert_eq!(again.cursor("c1").await, Some(at));
        assert_eq!(again.own(LOCAL).await.len(), 1);

        again.set_keep(Keep { hours: 24 * 365 * 60, bytes: 4 << 30 }).await;
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::write(&old, "2000-01-01T00:00:00.000000000Z c x\n").unwrap();
        let later = Logbook::new(dir.clone());
        later.load().await;
        later.prune().await;
        assert!(old.exists(), "how long to keep them is known before the cluster is");
        later.set_keep(Keep { hours: 24 * 365 * 60, bytes: 1 }).await;
        later.prune().await;
        assert!(later.read("api", None, 10).await.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
