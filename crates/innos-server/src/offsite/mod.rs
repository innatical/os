pub mod s3;
pub mod seal;
pub mod whole;

use crate::node::{Hosted, Node};
use crate::store::{BackupTarget, Hosting as _};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use crate::copies::robot;
use innos::vault::{Item, Which};

pub const ACCESS_KEY: &str = "BACKUP_S3_ACCESS_KEY_ID";
pub const SECRET_KEY: &str = "BACKUP_S3_SECRET_ACCESS_KEY";
pub const BACKUP_KEY: &str = "INNOS_BACKUP_KEY";
const MARKER: &[u8] = b"innos backups v1";
const STALE: u64 = 30 * 60;

#[derive(Clone)]
pub struct Remote {
    pub bucket: s3::Bucket,
    pub prefix: String,
    pub key: seal::Key,
    pub server: String,
    fingerprint: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LockFile {
    exclusive: bool,
    at: u64,
    server: String,
}

pub struct Lock {
    key: String,
    exclusive: bool,
    at: u64,
}

pub fn prefix(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}/")
    }
}

impl Remote {
    pub fn new(target: &BackupTarget, access: &str, secret: &str, master: &[u8; 32]) -> Self {
        let key = seal::Key::new(master);
        let fingerprint = key.name(
            "target",
            &format!(
                "{}\n{}\n{}",
                target.endpoint,
                target.bucket,
                prefix(&target.prefix)
            ),
        );
        Self {
            bucket: s3::Bucket {
                endpoint: target.endpoint.clone(),
                region: target.region.clone(),
                bucket: target.bucket.clone(),
                path_style: target.path_style,
                access: access.to_owned(),
                secret: secret.to_owned(),
            },
            prefix: prefix(&target.prefix),
            server: key.name("server", &crate::cluster::host_name()),
            key,
            fingerprint,
        }
    }

    pub fn path(&self, rest: &str) -> String {
        format!("{}{rest}", self.prefix)
    }

    pub fn chunk(&self, chunk: &str) -> String {
        self.path(&format!("chunks/{}", self.key.name("chunk", chunk)))
    }

    pub fn service(&self, service: &str) -> String {
        self.key.name("app", service)
    }

    pub fn backups(&self) -> String {
        self.path("backups/")
    }

    pub fn backup(&self, service: &str, id: &str) -> String {
        self.path(&format!("backups/{}/{id}", self.service(service)))
    }

    pub fn logs(&self, service: &str) -> String {
        self.path(&format!("logs/{}/", self.service(service)))
    }

    pub fn log(&self, folder: &str, service: &str, identity: &str, file: &str, written: u64) -> String {
        format!("{}{folder}.{identity}/{written}-{file}", self.logs(service))
    }

    pub async fn put_sealed(&self, key: &str, data: &[u8]) -> Result<(), String> {
        self.bucket.put(key, self.key.seal(key, data)).await.map(|_| ())
    }

    pub async fn get_opened(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        match self.bucket.get(key).await? {
            Some(sealed) => self.key.open(key, &sealed).map(Some),
            None => Ok(None),
        }
    }

    pub async fn check(&self) -> Result<(), String> {
        let marker = self.path("key");
        let Some(sealed) = self.bucket.get(&marker).await? else {
            return self.put_sealed(&marker, MARKER).await;
        };
        match self.key.open(&marker, &sealed) {
            Ok(found) if found == MARKER => Ok(()),
            Ok(_) => Err("The bucket holds something innaticalOS doesn't recognise.".into()),
            Err(_) => Err(
                "This bucket already holds backups made with a different key. Enter that key's recovery key to use it."
                    .into(),
            ),
        }
    }

    pub async fn lock(&self, exclusive: bool) -> Result<Option<Lock>, String> {
        let now = innos::now();
        let others = self.locks(now).await?;
        if others.iter().any(|(_, l)| exclusive || l.exclusive) {
            return Ok(None);
        }
        let key = self.path(&format!("locks/{}", uuid::Uuid::new_v4().simple()));
        let lock = Lock {
            key,
            exclusive,
            at: now,
        };
        self.write_lock(&lock).await?;
        let others: Vec<_> = self
            .locks(now)
            .await?
            .into_iter()
            .filter(|(k, _)| *k != lock.key)
            .collect();
        if others.iter().any(|(_, l)| exclusive || l.exclusive) {
            self.bucket.delete(&lock.key).await?;
            return Ok(None);
        }
        Ok(Some(lock))
    }

    async fn write_lock(&self, lock: &Lock) -> Result<(), String> {
        let file = LockFile {
            exclusive: lock.exclusive,
            at: lock.at,
            server: self.server.clone(),
        };
        let written = self
            .bucket
            .put(&lock.key, serde_json::to_vec(&file).unwrap_or_default())
            .await?;
        match written {
            true => Ok(()),
            false => Err(
                "The bucket's lock rule covers the locks/ folder. Limit it to backups/, chunks/, logs/ and cluster/."
                    .into(),
            ),
        }
    }

    async fn locks(&self, now: u64) -> Result<Vec<(String, LockFile)>, String> {
        let mut found = Vec::new();
        for listed in self.bucket.list(&self.path("locks/")).await? {
            let Some(raw) = self.bucket.get(&listed.key).await? else {
                continue;
            };
            let Ok(file) = serde_json::from_slice::<LockFile>(&raw) else {
                continue;
            };
            if now.saturating_sub(file.at) < STALE {
                found.push((listed.key, file));
            } else if now.saturating_sub(file.at) > STALE * 4 {
                let _ = self.bucket.delete(&listed.key).await;
            }
        }
        Ok(found)
    }

    pub async fn refresh(&self, lock: &mut Lock) -> Result<(), String> {
        let now = innos::now();
        if now.saturating_sub(lock.at) >= 5 * 60 {
            lock.at = now;
            self.write_lock(lock).await?;
        }
        Ok(())
    }

    pub async fn unlock(&self, lock: Lock) {
        let _ = self.bucket.delete(&lock.key).await;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Indexed {
    pub service: String,
    pub kind: crate::services::BackupKind,
    pub created_at: u64,
    pub chunks: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct State {
    pub fingerprint: String,
    pub uploaded: BTreeSet<String>,
    pub shipped: BTreeSet<String>,
    #[serde(default)]
    pub sent: BTreeSet<String>,
    pub index: BTreeMap<String, Indexed>,
    #[serde(default)]
    folder: Option<String>,
}

impl State {
    /// Where this server's logs go in the bucket, which stays the same when the server is renamed.
    pub fn folder(&mut self, remote: &Remote) -> String {
        if let Some(folder) = &self.folder {
            return folder.clone();
        }
        let logs = remote.path("logs/");
        let mut used: BTreeMap<&str, usize> = BTreeMap::new();
        for key in &self.shipped {
            let place = key.strip_prefix(&logs).and_then(|rest| rest.split('/').nth(1));
            if let Some((folder, _)) = place.and_then(|place| place.split_once('.')) {
                *used.entry(folder).or_default() += 1;
            }
        }
        let folder = if used.contains_key(remote.server.as_str()) {
            remote.server.clone()
        } else if let Some((folder, _)) = used.into_iter().max_by_key(|(_, count)| *count) {
            folder.to_owned()
        } else {
            remote.key.name("server", &uuid::Uuid::new_v4().to_string())
        };
        self.folder.insert(folder).clone()
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Status {
    pub uploading: bool,
    pub last_upload: Option<u64>,
    pub last_log: Option<u64>,
    pub logs_shipped: BTreeMap<String, u64>,
    pub last_prune: Option<u64>,
    pub problem: Option<String>,
    pub waiting: usize,
    pub recovery: Option<whole::Recovery>,
}

pub struct Tracker {
    file: PathBuf,
    pub state: tokio::sync::Mutex<State>,
    pub status: Mutex<Status>,
    told: Mutex<Option<std::time::Instant>>,
}

impl Tracker {
    pub fn new(data_dir: &std::path::Path) -> Self {
        let file = data_dir.join("offsite.json");
        let state = std::fs::read(&file)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default();
        Self {
            file,
            state: tokio::sync::Mutex::new(state),
            status: Mutex::new(Status::default()),
            told: Mutex::default(),
        }
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn update(&self, change: impl FnOnce(&mut Status)) {
        let (before, after) = {
            let mut status = self.status.lock().unwrap();
            let before = status.clone();
            change(&mut status);
            (before, status.clone())
        };
        let settled = (before.uploading, &before.problem, before.last_upload, before.last_prune, before.waiting == 0)
            != (after.uploading, &after.problem, after.last_upload, after.last_prune, after.waiting == 0);
        let mut told = self.told.lock().unwrap();
        let due = told.is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(500));
        if settled || (before.waiting != after.waiting && due) {
            *told = Some(std::time::Instant::now());
            innos::changes::emit(&["backups"]);
        }
    }

    pub fn fit(&self, state: &mut State, remote: &Remote) {
        if state.fingerprint != remote.fingerprint {
            *state = State {
                fingerprint: remote.fingerprint.clone(),
                ..State::default()
            };
        }
    }

    pub async fn save(&self, state: &State) {
        let Ok(raw) = serde_json::to_vec(state) else {
            return;
        };
        let part = self.file.with_extension("part");
        if tokio::fs::write(&part, raw).await.is_ok() {
            let _ = tokio::fs::rename(part, &self.file).await;
        }
    }
}

async fn find_secret(server: &Hosted, name: &str) -> Result<Option<String>, String> {
    server
        .vaults
        .server_secret(name)
        .await
        .map_err(|_| "Unlock the server vault so backups can reach the bucket.".to_owned())
}

pub async fn remote(server: &Hosted) -> Result<Option<Remote>, String> {
    let Some(target) = server
        .services
        .backup_target()
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let missing = |name: &str| format!("Add {name} to the server vault.");
    let access = find_secret(server, ACCESS_KEY)
        .await?
        .ok_or_else(|| missing(ACCESS_KEY))?;
    let secret = find_secret(server, SECRET_KEY)
        .await?
        .ok_or_else(|| missing(SECRET_KEY))?;
    let key = find_secret(server, BACKUP_KEY).await?.ok_or(
        "The backup key is missing from the server vault. Enter the recovery key to restore it.",
    )?;
    let master = seal::parse_recovery(&key)?;
    Ok(Some(Remote::new(&target, &access, &secret, &master)))
}

pub async fn save(
    server: &Hosted,
    target: &BackupTarget,
    access: &str,
    secret: &str,
    master: &[u8; 32],
) -> innos::error::Result<()> {
    set_secret(server, ACCESS_KEY, access).await?;
    set_secret(server, SECRET_KEY, secret).await?;
    set_secret(server, BACKUP_KEY, &seal::recovery_text(master)).await?;
    server.services.store().set_backup_target(Some(target)).await?;
    server.services.backed_up.send_modify(|count| *count += 1);
    Ok(())
}

pub async fn set_secret(server: &Hosted, name: &str, value: &str) -> innos::error::Result<()> {
    let robot = robot();
    let existing = server
        .vaults
        .list(Which::Server, &robot)
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|listed| listed.name == name)
        .map(|listed| listed.id);
    server
        .vaults
        .save(
            Which::Server,
            &robot,
            existing.as_deref(),
            Item {
                name: name.to_owned(),
                value: value.to_owned(),
                ..Item::default()
            },
        )
        .await
        .map(drop)
}

const TICK: std::time::Duration = std::time::Duration::from_secs(60);
const UPLOAD_EVERY: u64 = 10 * 60;
const PRUNE_EVERY: u64 = 6 * 60 * 60;

pub async fn keep_offsite(server: Node) {
    let problems = std::sync::Arc::new(Mutex::new([None, None]));
    tokio::spawn(keep_shipping(server.clone(), problems.clone()));
    let mut backed_up = server.services.backed_up.subscribe();
    let mut checked = None;
    let mut uploaded_at = 0;
    let mut pruned_at = 0;
    let mut behind = false;
    let mut whole = whole::Last::default();
    loop {
        behind |= tokio::select! {
            _ = tokio::time::sleep(TICK) => false,
            changed = backed_up.changed() => changed.is_ok(),
        };
        let Some(remote) = checked_remote(&server, &problems, 1, &mut checked).await else {
            continue;
        };
        let mut problem = None;
        let now = innos::now();
        if behind || now.saturating_sub(uploaded_at) >= UPLOAD_EVERY {
            match server.services.upload_offsite(&remote).await {
                Ok(()) => {
                    uploaded_at = now;
                    behind = server.services.offsite.status().waiting > 0;
                }
                Err(error) => {
                    behind = true;
                    problem = Some(error);
                }
            }
        }
        let leads = !server.cluster.in_cluster() || server.cluster.leading().await;
        if leads && now.saturating_sub(pruned_at) >= PRUNE_EVERY {
            match server.services.prune_offsite(&remote).await {
                Ok(()) => pruned_at = now,
                Err(error) => problem = Some(error),
            }
        }
        if leads
            && !whole::recovering(&server)
            && let Err(error) = whole::save(&server, &remote, &mut whole).await
        {
            problem = Some(error);
        }
        report(&server, &problems, 1, problem).await;
    }
}

async fn keep_shipping(server: Node, problems: Problems) {
    let positions = tokio::sync::Mutex::new(std::collections::HashMap::new());
    let mut checked = None;
    loop {
        tokio::time::sleep(TICK).await;
        let Some(remote) = checked_remote(&server, &problems, 0, &mut checked).await else {
            continue;
        };
        let me = server.cluster.me().await;
        let written_elsewhere: BTreeSet<String> = server
            .cluster
            .deploy_state()
            .await
            .map(|state| state.writers)
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, writer)| me.is_some_and(|me| writer.server != me))
            .map(|(service, _)| service)
            .collect();
        let problem = server
            .services
            .ship_logs(&remote, &positions, &written_elsewhere)
            .await
            .err();
        report(&server, &problems, 0, problem).await;
    }
}

type Problems = std::sync::Arc<Mutex<[Option<String>; 2]>>;

async fn checked_remote(
    server: &Node,
    problems: &Problems,
    slot: usize,
    checked: &mut Option<String>,
) -> Option<Remote> {
    match remote(server).await {
        Ok(Some(remote)) => {
            if checked.as_deref() != Some(&remote.fingerprint) {
                if let Err(problem) = remote.check().await {
                    report(server, problems, slot, Some(problem)).await;
                    return None;
                }
                *checked = Some(remote.fingerprint.clone());
            }
            Some(remote)
        }
        Ok(None) => {
            *problems.lock().unwrap() = [None, None];
            server.services.offsite.update(|s| s.problem = None);
            noted(server, None).await;
            None
        }
        Err(problem) => {
            report(server, problems, slot, Some(problem)).await;
            None
        }
    }
}

async fn report(server: &Node, problems: &Problems, slot: usize, problem: Option<String>) {
    if let Some(error) = &problem {
        tracing::warn!(error, "keeping backups in the bucket");
    }
    let current = {
        let mut problems = problems.lock().unwrap();
        problems[slot] = problem;
        problems.iter().flatten().next().cloned()
    };
    noted(server, current.as_deref()).await;
    server.services.offsite.update(|s| s.problem = current);
}

async fn noted(server: &Node, problem: Option<&str>) {
    let alerts = &server.services.alerts;
    let noted = match problem {
        None => alerts.resolve("offsite").await,
        Some(problem) => {
            alerts
                .raise_after(
                    crate::alerts::Raise {
                        key: "offsite".into(),
                        kind: "backup",
                        severity: crate::alerts::Severity::Bad,
                        title: "Backups aren't reaching the bucket".into(),
                        text: problem.into(),
                        service: None,
                        server: None,
                    },
                    std::time::Duration::from_secs(30 * 60),
                )
                .await
        }
    };
    if let Err(error) = noted {
        tracing::warn!(%error, "noting an alert");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lays_objects_out_under_the_prefix_without_naming_services() {
        let target = BackupTarget {
            endpoint: "https://s3.example.com".into(),
            region: "auto".into(),
            bucket: "b".into(),
            prefix: "/team/innos/".into(),
            path_style: true,
        };
        let remote = Remote::new(&target, "a", "s", &[3; 32]);
        assert_eq!(remote.path("key"), "team/innos/key");
        let backup = remote.backup("billing", "1700000000000");
        assert!(backup.starts_with("team/innos/backups/"));
        assert!(!backup.contains("billing"));
        assert!(backup.ends_with("/1700000000000"));
        assert!(
            remote
                .log("one", "billing", "7", "000000010000000000000003", 1_700_000_000)
                .starts_with(&remote.logs("billing"))
        );
        assert_ne!(remote.chunk("aa"), remote.chunk("bb"));
        assert_eq!(prefix(""), "");
        assert_eq!(prefix("x"), "x/");
    }

    #[test]
    fn a_renamed_server_keeps_its_folder() {
        let named = |name: &str| Remote {
            server: name.into(),
            ..remote_at("https://s3.example.com", 1)
        };
        let (before, after) = (named("before"), named("after"));

        let mut old = State::default();
        old.shipped.insert(before.log("before", "db", "7", "a", 1));
        assert_eq!(old.folder(&after), "before", "renamed while updating");
        let saved = serde_json::to_vec(&old).unwrap();
        assert_eq!(serde_json::from_slice::<State>(&saved).unwrap().folder(&named("again")), "before");

        let mut resent = State::default();
        resent.shipped.insert(before.log("before", "other", "8", "a", 1));
        resent.shipped.insert(before.log("before", "other", "8", "b", 2));
        resent.shipped.insert(after.log("after", "db", "7", "a", 1));
        assert_eq!(resent.folder(&after), "after", "already sent again under the new name");

        let (mut one, mut two) = (State::default(), State::default());
        let folder = one.folder(&before);
        assert_eq!(folder, one.folder(&after));
        assert_ne!(folder, two.folder(&before), "a new server can reuse an old name");
        assert!(!folder.contains('.'));
    }

    type Objects = std::sync::Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

    async fn fake_bucket() -> (String, Objects) {
        use axum::{
            body::Bytes,
            extract::{Query, State},
            http::{Method, StatusCode, Uri},
            response::IntoResponse,
        };
        let objects: Objects = Default::default();
        async fn serve(
            State(objects): State<Objects>,
            method: Method,
            uri: Uri,
            Query(query): Query<std::collections::HashMap<String, String>>,
            body: Bytes,
        ) -> axum::response::Response {
            let path = uri.path().trim_start_matches("/bucket/").to_owned();
            let mut objects = objects.lock().unwrap();
            match method {
                Method::GET if query.contains_key("list-type") => {
                    let prefix = query.get("prefix").cloned().unwrap_or_default();
                    let items: String = objects
                        .iter()
                        .filter(|(k, _)| k.starts_with(&prefix))
                        .map(|(k, v)| {
                            format!(
                                "<Contents><Key>{k}</Key><LastModified>2026-12-12T10:00:00Z</LastModified><Size>{}</Size></Contents>",
                                v.len()
                            )
                        })
                        .collect();
                    format!("<ListBucketResult><IsTruncated>false</IsTruncated>{items}</ListBucketResult>")
                        .into_response()
                }
                Method::GET | Method::HEAD => match objects.get(&path) {
                    Some(found) => found.clone().into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                },
                Method::PUT | Method::DELETE if path.contains("/logs/") && objects.contains_key(&path) => (
                    StatusCode::CONFLICT,
                    "<Error><Code>ObjectLockedByBucketPolicy</Code><Message>Locked</Message></Error>",
                )
                    .into_response(),
                Method::PUT => {
                    objects.insert(path, body.to_vec());
                    StatusCode::OK.into_response()
                }
                Method::DELETE => {
                    objects.remove(&path);
                    StatusCode::NO_CONTENT.into_response()
                }
                _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
            }
        }
        let service = axum::Router::new()
            .fallback(serve)
            .with_state(objects.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, service).await });
        (format!("http://{address}"), objects)
    }

    fn remote_at(endpoint: &str, master: u8) -> Remote {
        let target = BackupTarget {
            endpoint: endpoint.into(),
            region: "auto".into(),
            bucket: "bucket".into(),
            prefix: "innos".into(),
            path_style: true,
        };
        Remote::new(&target, "key", "secret", &[master; 32])
    }

    #[tokio::test]
    async fn keeps_sealed_objects_and_refuses_a_different_key() {
        let (endpoint, objects) = fake_bucket().await;
        let remote = remote_at(&endpoint, 1);
        remote.check().await.unwrap();
        remote.check().await.unwrap();
        assert!(remote_at(&endpoint, 2).check().await.unwrap_err().contains("different key"));
        assert!(!remote_at("http://127.0.0.1:1", 1).check().await.unwrap_err().contains("different key"));
        let key = remote.chunk("abc");
        remote.put_sealed(&key, b"data").await.unwrap();
        assert_ne!(objects.lock().unwrap()[&key], b"data");
        assert_eq!(remote.get_opened(&key).await.unwrap().unwrap(), b"data");
        assert!(remote.bucket.has(&key).await.unwrap());
        assert_eq!(
            remote.get_opened(&remote.chunk("nope")).await.unwrap(),
            None
        );
        let listed = remote.bucket.list(&remote.path("chunks/")).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].key, key);
        remote.bucket.delete(&key).await.unwrap();
        assert!(!remote.bucket.has(&key).await.unwrap());
    }

    #[tokio::test]
    async fn locked_objects_stay_without_failing() {
        let (endpoint, objects) = fake_bucket().await;
        let remote = remote_at(&endpoint, 1);
        let (locked, free) = (remote.log("one", "db", "a", "f", 1),remote.chunk("abc"));
        remote.put_sealed(&locked, b"first").await.unwrap();
        remote.put_sealed(&locked, b"second").await.unwrap();
        remote.put_sealed(&free, b"data").await.unwrap();
        assert_eq!(remote.get_opened(&locked).await.unwrap().unwrap(), b"first");
        assert!(!remote.bucket.delete(&locked).await.unwrap());
        assert!(remote.bucket.delete(&free).await.unwrap());
        assert_eq!(objects.lock().unwrap().keys().collect::<Vec<_>>(), [&locked]);
    }

    #[tokio::test]
    async fn pruning_waits_for_uploads_and_uploads_wait_for_pruning() {
        let (endpoint, _) = fake_bucket().await;
        let remote = remote_at(&endpoint, 1);
        let upload = remote.lock(false).await.unwrap().unwrap();
        let other_upload = remote.lock(false).await.unwrap().unwrap();
        assert!(remote.lock(true).await.unwrap().is_none());
        remote.unlock(upload).await;
        remote.unlock(other_upload).await;
        let prune = remote.lock(true).await.unwrap().unwrap();
        assert!(remote.lock(false).await.unwrap().is_none());
        assert!(remote.lock(true).await.unwrap().is_none());
        remote.unlock(prune).await;
        assert!(remote.lock(false).await.unwrap().is_some());
    }
}
