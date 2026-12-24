use std::{
    collections::HashMap,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    sync::oneshot,
};

use crate::{
    cloud::Cloud,
    downloads,
    error::{AppError, Result},
};

const REMOTE: &str = "flathub";
const RECHECK: Duration = Duration::from_secs(60 * 60);
const TAIL: usize = 8192;
const ICON_PREFIXES: [&str; 3] = [
    "data:image/png;base64,",
    "data:image/jpeg;base64,",
    "data:image/webp;base64,",
];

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
    Update,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Update {
    pub id: String,
    pub version: String,
}

#[derive(Serialize, Clone)]
pub struct Busy {
    pub id: String,
    pub action: Action,
    pub error: Option<String>,
    pub progress: Option<f32>,
    pub paused: bool,
    pub name: Option<String>,
    pub icon: Option<String>,
    pub download: bool,
}

#[derive(Serialize)]
pub struct Status {
    pub available: bool,
    pub arch: Option<String>,
    pub installed: Vec<Installed>,
    pub busy: Vec<Busy>,
    pub updates: Vec<Update>,
    pub checking: bool,
}

#[derive(Deserialize, Default)]
pub struct Meta {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    /// Whether the store lists it as a download from its developer.
    #[serde(default)]
    pub download: bool,
}

impl Meta {
    pub fn clean(self) -> Meta {
        let name = self
            .name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty() && n.chars().count() <= 200);
        let icon = self.icon.filter(|i| {
            i.len() <= 400_000
                && ICON_PREFIXES
                    .iter()
                    .any(|p| i.len() > p.len() && i.starts_with(p))
        });
        Meta { name, icon, download: self.download }
    }
}

type Stop = oneshot::Sender<oneshot::Sender<()>>;
type Jobs = Arc<Mutex<HashMap<String, Job>>>;

struct Job {
    busy: Busy,
    generation: u64,
    stop: Option<Stop>,
}

#[derive(Default)]
struct Checked {
    at: Option<Instant>,
    running: bool,
    updates: Vec<Update>,
}

type Updates = Arc<Mutex<Checked>>;

pub struct Linux {
    cloud: Arc<Cloud>,
    jobs: Jobs,
    generation: AtomicU64,
    updates: Updates,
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

pub fn unit_name(id: &str) -> String {
    let id: String = id.chars().take(200).map(|c| if c == '.' { '_' } else { c }).collect();
    format!("innos-flatpak-{id}")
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

fn piped(program: &str, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

// Flatpak's sandbox can't start inside innos's hardened service, so changes run as their own unit.
fn spawn_outside(unit: &str, args: &[&str]) -> std::io::Result<(Child, Option<String>)> {
    let unit_arg = format!("--unit={unit}");
    let mut wrapped = vec![
        "--quiet",
        "--wait",
        "--pipe",
        "--collect",
        unit_arg.as_str(),
        "--setenv=LANG=C.UTF-8",
        "flatpak",
    ];
    wrapped.extend_from_slice(args);
    match piped("systemd-run", &wrapped).spawn() {
        Ok(child) => Ok((child, Some(unit.to_owned()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut command = piped("flatpak", args);
            command.env("LANG", "C.UTF-8");
            command.spawn().map(|child| (child, None))
        }
        Err(error) => Err(error),
    }
}

fn finish(out: std::process::Output) -> std::result::Result<String, String> {
    if !out.status.success() {
        return Err(last_line(&out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn last_line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.split(['\r', '\n'])
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("flatpak failed")
        .trim()
        .trim_start_matches("error: ")
        .to_owned()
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

pub fn parse_updates(text: &str) -> Vec<Update> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let id = fields.next()?.trim();
            valid_id(id).then(|| Update {
                id: id.to_owned(),
                version: fields.next().unwrap_or("").trim().to_owned(),
            })
        })
        .collect()
}

async fn find_updates() -> std::result::Result<Vec<Update>, String> {
    let args = ["remote-ls", "--system", "--updates", "--app", "--columns=application,version"];
    let (child, _) = spawn_outside("innos-flatpak-updates", &args).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
    finish(out).map(|text| parse_updates(&text))
}

fn check_updates(updates: &Updates, cloud: &Arc<Cloud>) {
    {
        let mut checked = updates.lock().unwrap();
        if checked.running {
            return;
        }
        checked.running = true;
    }
    let (updates, cloud) = (updates.clone(), cloud.clone());
    tokio::spawn(async move {
        let (found, downloads) = tokio::join!(find_updates(), downloads::find_updates(&cloud));
        let mut checked = updates.lock().unwrap();
        checked.running = false;
        checked.at = Some(Instant::now());
        for (found, download) in [(found, false), (downloads, true)] {
            match found {
                Ok(found) => {
                    checked.updates.retain(|u| downloads::has(&u.id) != download);
                    checked.updates.extend(found);
                }
                Err(error) => tracing::warn!(error, download, "checking for app updates"),
            }
        }
        crate::changes::emit(&["linux"]);
    });
}

fn digits_before(bytes: &[u8], end: usize) -> Option<u32> {
    let start = bytes[..end]
        .iter()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&bytes[start..end]).ok()?.parse().ok()
}

fn digits_after(bytes: &[u8], start: usize) -> Option<u32> {
    let end = bytes[start..]
        .iter()
        .position(|b| !b.is_ascii_digit())
        .map_or(bytes.len(), |i| start + i);
    std::str::from_utf8(&bytes[start..end]).ok()?.parse().ok()
}

fn step(segment: &str) -> Option<(u32, u32)> {
    let bytes = segment.as_bytes();
    bytes.iter().enumerate().find_map(|(i, &b)| {
        if b != b'/' {
            return None;
        }
        let index = digits_before(bytes, i)?;
        let count = digits_after(bytes, i + 1)?;
        (index >= 1 && count >= 1 && index <= count).then_some((index, count))
    })
}

fn percent(segment: &str) -> Option<u32> {
    let bytes = segment.as_bytes();
    bytes
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, &b)| if b == b'%' { digits_before(bytes, i) } else { None })
}

pub fn parse_progress(text: &str) -> Option<f32> {
    let mut found = false;
    let mut op = (1, 1);
    let mut pct = 0;
    for segment in text.split(['\r', '\n']) {
        if let Some(s) = step(segment) {
            found = true;
            op = s;
            pct = 0;
        }
        if let Some(p) = percent(segment) {
            found = true;
            pct = p.min(100);
        }
    }
    if !found {
        return None;
    }
    let (index, count) = op;
    let value = ((index - 1) as f32 + pct as f32 / 100.0) / count as f32;
    Some(value.clamp(0.0, 1.0))
}

fn not_found() -> AppError {
    AppError::Api(StatusCode::NOT_FOUND, "not_found")
}

fn conflict(code: &'static str) -> AppError {
    AppError::Api(StatusCode::CONFLICT, code)
}

async fn halt(stop: Stop) {
    let (done, stopped) = oneshot::channel();
    if stop.send(done).is_ok() {
        let _ = stopped.await;
    }
}

impl Linux {
    pub fn new(cloud: Arc<Cloud>) -> Self {
        Self {
            cloud,
            jobs: Jobs::default(),
            generation: AtomicU64::default(),
            updates: Updates::default(),
        }
    }

    pub async fn status(&self) -> Status {
        let Ok(arch) = flatpak(&["--default-arch"]).await else {
            return Status {
                available: false,
                arch: None,
                installed: Vec::new(),
                busy: Vec::new(),
                updates: Vec::new(),
                checking: false,
            };
        };
        let mut installed = flatpak(&[
            "list",
            "--system",
            "--app",
            "--columns=application,name,version",
        ])
        .await
        .map(|text| parse_list(&text))
        .unwrap_or_default();
        installed.extend(downloads::installed());
        let stale = {
            let checked = self.updates.lock().unwrap();
            !checked.running && checked.at.is_none_or(|at| at.elapsed() > RECHECK)
        };
        if stale {
            check_updates(&self.updates, &self.cloud);
        }
        let (updates, checking) = {
            let checked = self.updates.lock().unwrap();
            let updates = checked
                .updates
                .iter()
                .filter(|u| installed.iter().any(|i| i.id == u.id))
                .cloned()
                .collect();
            (updates, checked.running)
        };
        Status {
            available: true,
            arch: Some(arch.trim().to_owned()),
            installed,
            busy: self
                .jobs
                .lock()
                .unwrap()
                .values()
                .map(|job| job.busy.clone())
                .collect(),
            updates,
            checking,
        }
    }

    pub fn check(&self) {
        check_updates(&self.updates, &self.cloud);
    }

    pub fn start(&self, id: &str, action: Action, meta: Meta) -> Result<()> {
        if !valid_id(id) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
        }
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.get(id).is_some_and(|j| j.busy.error.is_none()) {
            return Err(conflict("busy"));
        }
        let meta = meta.clean();
        let download = match action {
            Action::Install => meta.download,
            Action::Update | Action::Remove => downloads::has(id),
        };
        self.launch(
            &mut jobs,
            Busy {
                id: id.to_owned(),
                action,
                error: None,
                progress: None,
                paused: false,
                name: meta.name,
                icon: meta.icon,
                download,
            },
        );
        Ok(())
    }

    fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn launch(&self, jobs: &mut HashMap<String, Job>, busy: Busy) {
        let generation = self.next_generation();
        let (stop, stopped) = oneshot::channel();
        let id = busy.id.clone();
        let (action, download) = (busy.action.clone(), busy.download);
        jobs.insert(
            id.clone(),
            Job {
                busy,
                generation,
                stop: Some(stop),
            },
        );
        let (jobs, updates) = (self.jobs.clone(), self.updates.clone());
        if download {
            tokio::spawn(run_download(self.cloud.clone(), jobs, updates, id, action, generation, stopped));
        } else {
            tokio::spawn(run(jobs, updates, id, action, generation, stopped));
        }
    }

    pub async fn pause(&self, id: &str) -> Result<()> {
        let (stop, generation) = {
            let mut jobs = self.jobs.lock().unwrap();
            let job = jobs.get_mut(id).ok_or_else(not_found)?;
            if !matches!(job.busy.action, Action::Install)
                || job.busy.paused
                || job.busy.error.is_some()
            {
                return Err(conflict("not_running"));
            }
            let stop = job.stop.take().ok_or_else(|| conflict("not_running"))?;
            job.generation = self.next_generation();
            (stop, job.generation)
        };
        halt(stop).await;
        if let Some(job) = self.jobs.lock().unwrap().get_mut(id)
            && job.generation == generation
        {
            job.busy.paused = true;
        }
        Ok(())
    }

    pub fn resume(&self, id: &str) -> Result<()> {
        let mut jobs = self.jobs.lock().unwrap();
        let job = jobs.get(id).ok_or_else(not_found)?;
        if !job.busy.paused {
            return Err(conflict("not_paused"));
        }
        let mut busy = job.busy.clone();
        busy.paused = false;
        self.launch(&mut jobs, busy);
        Ok(())
    }

    pub async fn cancel(&self, id: &str) -> Result<()> {
        let (stop, download) = {
            let mut jobs = self.jobs.lock().unwrap();
            let job = jobs.get(id).ok_or_else(not_found)?;
            let download = job.busy.download;
            if !matches!(job.busy.action, Action::Install | Action::Update) || job.busy.error.is_some() {
                return Err(conflict("not_running"));
            }
            (jobs.remove(id).and_then(|job| job.stop), download)
        };
        if let Some(stop) = stop {
            halt(stop).await;
        }
        if download {
            downloads::discard(id, None);
        }
        Ok(())
    }

    pub fn dismiss(&self, id: &str) {
        let job = self.jobs.lock().unwrap().remove(id);
        if let Some(job) = job
            && job.busy.download
        {
            match job.stop {
                Some(stop) => drop(stop),
                None => downloads::discard(id, None),
            }
        }
    }
}

async fn run(
    jobs: Jobs,
    updates: Updates,
    id: String,
    action: Action,
    generation: u64,
    mut stop: oneshot::Receiver<oneshot::Sender<()>>,
) {
    let args = match action {
        Action::Install => vec!["install", "--system", "--noninteractive", "-y", REMOTE, &id],
        Action::Remove => vec!["uninstall", "--system", "--noninteractive", "-y", &id],
        Action::Update => vec!["update", "--system", "--noninteractive", "-y", &id],
    };
    let (mut child, unit) = match spawn_outside(&unit_name(&id), &args) {
        Ok(spawned) => spawned,
        Err(error) => return settle(&jobs, &id, generation, Err(error.to_string())).await,
    };
    let output = tokio::spawn(watch(child.stdout.take(), jobs.clone(), id.clone(), generation));
    let errors = tokio::spawn(watch(child.stderr.take(), jobs.clone(), id.clone(), generation));
    tokio::select! {
        status = child.wait() => {
            output.abort();
            let tail = tokio::time::timeout(Duration::from_secs(5), errors)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default();
            let result = match status {
                Ok(status) if status.success() => Ok(()),
                Ok(_) => Err(last_line(&tail)),
                Err(error) => Err(error.to_string()),
            };
            if result.is_ok() && matches!(action, Action::Update | Action::Remove) {
                updates.lock().unwrap().updates.retain(|u| u.id != id);
            }
            settle(&jobs, &id, generation, result).await;
        }
        Ok(done) = &mut stop => {
            if let Some(unit) = &unit {
                let _ = Command::new("systemctl")
                    .args(["stop", unit])
                    .stdin(Stdio::null())
                    .output()
                    .await;
            }
            let _ = child.kill().await;
            output.abort();
            errors.abort();
            let _ = done.send(());
        }
    }
}

async fn run_download(
    cloud: Arc<Cloud>,
    jobs: Jobs,
    updates: Updates,
    id: String,
    action: Action,
    generation: u64,
    mut stop: oneshot::Receiver<oneshot::Sender<()>>,
) {
    let result = if matches!(action, Action::Remove) {
        let removed = downloads::remove(&id);
        if removed.is_ok() {
            crate::app_services::removed(&id).await;
        }
        removed
    } else {
        let progress = |progress| {
            if let Some(job) = jobs.lock().unwrap().get_mut(&id)
                && job.generation == generation
            {
                job.busy.progress = Some(progress);
            }
        };
        let arrived = tokio::select! {
            arrived = downloads::download(&cloud, &id, progress) => arrived,
            Ok(done) = &mut stop => {
                let _ = done.send(());
                return;
            }
        };
        match arrived {
            Ok(arrived) => {
                let placed = downloads::place(arrived).await;
                if placed.is_ok() {
                    crate::app_services::updated(&id).await;
                }
                placed
            }
            Err(error) => Err(error),
        }
    };
    if result.is_ok() {
        updates.lock().unwrap().updates.retain(|u| u.id != id);
        // It may have been paused or cancelled too late to stop.
        if let Ok(done) = stop.try_recv() {
            jobs.lock().unwrap().remove(&id);
            crate::changes::emit(&["linux"]);
            let _ = done.send(());
            return;
        }
    }
    settle(&jobs, &id, generation, result).await;
}

async fn watch<R: AsyncRead + Unpin>(
    reader: Option<R>,
    jobs: Jobs,
    id: String,
    generation: u64,
) -> Vec<u8> {
    let mut tail = Vec::new();
    let Some(mut reader) = reader else {
        return tail;
    };
    let mut buf = [0u8; 4096];
    loop {
        let n = match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        tail.extend_from_slice(&buf[..n]);
        if tail.len() > TAIL {
            tail.drain(..tail.len() - TAIL);
        }
        let Some(progress) = parse_progress(&String::from_utf8_lossy(&tail)) else {
            continue;
        };
        if let Some(job) = jobs.lock().unwrap().get_mut(&id)
            && job.generation == generation
        {
            job.busy.progress = Some(job.busy.progress.map_or(progress, |p| p.max(progress)));
        }
    }
    tail
}

async fn settle(jobs: &Jobs, id: &str, generation: u64, result: std::result::Result<(), String>) {
    let result = match result {
        Err(error) if out_of_space(&error).await => {
            Err("There isn't enough free space for this app.".to_owned())
        }
        other => other,
    };
    let mut jobs = jobs.lock().unwrap();
    if jobs.get(id).is_none_or(|job| job.generation != generation) {
        return;
    }
    match result {
        Ok(()) => {
            jobs.remove(id);
        }
        Err(error) => {
            tracing::warn!(id, error, "an app's install, update or removal failed");
            if let Some(job) = jobs.get_mut(id) {
                job.busy.error = Some(error);
                job.stop = None;
            }
        }
    }
    crate::changes::emit(&["linux"]);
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
    fn reads_flatpak_updates() {
        let text = "org.mozilla.firefox\t148.0\nnot-an-id\t1\ncom.valvesoftware.Steam\t\n";
        assert_eq!(
            parse_updates(text),
            vec![
                Update { id: "org.mozilla.firefox".into(), version: "148.0".into() },
                Update { id: "com.valvesoftware.Steam".into(), version: String::new() },
            ]
        );
    }

    #[test]
    fn encodes_queries() {
        assert_eq!(encode("vs code"), "vs%20code");
        assert_eq!(encode("a&b=c"), "a%26b%3Dc");
    }

    fn close(a: Option<f32>, b: f32) -> bool {
        a.is_some_and(|a| (a - b).abs() < 1e-4)
    }

    #[test]
    fn parses_progress() {
        assert_eq!(parse_progress(""), None);
        assert_eq!(parse_progress("Looking for matches…\n"), None);
        let text = "Installing 1/2… ████                 20%  2.1 MB/s  00:12\rInstalling 1/2… ██████████           45%  2.1 MB/s  00:05";
        assert!(close(parse_progress(text), 0.225));
        let text = "Installing 1/2… ████████████████████ 100%  3.0 MB/s  00:00\nInstalling 2/2… ████                 10%  1.2 MB/s  00:30\r";
        assert!(close(parse_progress(text), 0.55));
        assert!(close(parse_progress("Installing 2/2…\r ██████   50%"), 0.75));
        assert!(close(parse_progress("Uninstalling 1/1…\n"), 0.0));
        assert!(close(parse_progress("Installing 1/1… ██ 4"), 0.0));
        assert!(close(parse_progress("Installing 1/1… 100%\nChanges complete.\n"), 1.0));
        assert!(close(parse_progress("Installing 3/2… 250%"), 1.0));
    }

    #[test]
    fn names_units() {
        assert_eq!(unit_name("org.mozilla.firefox"), "innos-flatpak-org_mozilla_firefox");
    }

    #[test]
    fn cleans_meta() {
        let meta = Meta {
            name: Some("  Firefox ".into()),
            icon: Some("data:image/png;base64,AAAA".into()),
            download: false,
        }
        .clean();
        assert_eq!(meta.name.as_deref(), Some("Firefox"));
        assert!(meta.icon.is_some());
        let meta = Meta {
            name: Some("x".repeat(201)),
            icon: Some("https://example.com/a.png".into()),
            download: false,
        }
        .clean();
        assert!(meta.name.is_none() && meta.icon.is_none());
        let meta = Meta {
            name: None,
            icon: Some(format!("data:image/webp;base64,{}", "A".repeat(400_000))),
            download: false,
        }
        .clean();
        assert!(meta.icon.is_none());
    }
}
