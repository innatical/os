use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Read, Write},
    path::PathBuf,
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::Serialize;
use tokio::{fs, sync::Mutex};

use super::{Kind, META, Meta, PARTIAL, valid_id, write_private};
use crate::store::BackupTarget;
use crate::store::Hosting as _;
use crate::services::policies::Policies as _;
use crate::{services::{Services, valid_name}, databases::{Database, Engine}, offsite::{Indexed, Remote}};
use innos::{
    error::{AppError, Result},
};

const PARALLEL: usize = 4;
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const GRACE: u64 = DAY;
const SENT_BY: u64 = 10 * 60;
const ZSTD: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

#[derive(Clone, Debug, Serialize)]
pub struct RemoteBackup {
    pub service: String,
    pub id: String,
    pub kind: Kind,
    pub created_at: u64,
}

#[derive(Clone, Debug)]
pub struct RemoteLog {
    pub key: String,
    pub server: String,
    pub file: String,
    pub modified: u64,
}

fn sent_elsewhere<'a>(
    logs: &'a [RemoteLog],
    identity: &'a str,
    here: impl Fn(&str) -> bool + 'a,
) -> impl Iterator<Item = &'a str> {
    logs.iter()
        .filter(move |log| log.server.rsplit_once('.').is_some_and(|(_, id)| id == identity))
        .map(|log| log.file.as_str())
        .filter(move |file| here(file))
}

fn gz(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut packed = GzEncoder::new(Vec::new(), Compression::fast());
    packed.write_all(data)?;
    packed.finish()
}

fn gunzip(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    GzDecoder::new(data).read_to_end(&mut raw)?;
    Ok(raw)
}

fn pack_log(log: Vec<u8>) -> std::io::Result<Vec<u8>> {
    if log.starts_with(&ZSTD) { Ok(log) } else { gz(&log) }
}

/// Leaves zstd as it is, because the restore script unpacks it.
fn unpack_log(packed: Vec<u8>) -> std::io::Result<Vec<u8>> {
    if packed.starts_with(&ZSTD) { Ok(packed) } else { gunzip(&packed) }
}

fn plain_identity(out: &[u8]) -> Option<String> {
    let identity = String::from_utf8_lossy(out).trim().to_owned();
    (!identity.is_empty() && identity.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(identity)
}

fn identified(out: &[u8]) -> Option<(String, Vec<u8>)> {
    let end = out.iter().position(|b| *b == b'\n')?;
    Some((plain_identity(&out[..end])?, out[end + 1..].to_vec()))
}

fn offsite_kind(kind: Kind) -> bool {
    matches!(kind, Kind::Scheduled | Kind::Manual)
}

fn segment(file: &str) -> Option<u64> {
    if file.len() != 24 || !file.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let log = u64::from_str_radix(&file[8..16], 16).ok()?;
    let seg = u64::from_str_radix(&file[16..24], 16).ok()?;
    Some(log * 0x100 + seg)
}

fn identity(log: &RemoteLog) -> &str {
    log.server.split_once('.').map_or("", |(_, identity)| identity)
}

pub fn timeline_of(file: &str) -> Option<u32> {
    match file.strip_suffix(".history") {
        Some(id) if id.len() == 8 => u32::from_str_radix(id, 16).ok(),
        Some(_) => None,
        None => segment(file).and_then(|_| u32::from_str_radix(&file[..8], 16).ok()),
    }
}

/// The timeline that was being written at a moment, and whether its log reaches that far.
pub fn timeline_at<'a>(
    logs: impl Iterator<Item = (&'a str, u64)>,
    at: u64,
) -> Option<(u32, bool)> {
    let mut first: BTreeMap<&str, u64> = BTreeMap::new();
    for (file, modified) in logs.filter(|(file, _)| segment(file).is_some()) {
        let seen = first.entry(file).or_insert(modified);
        *seen = (*seen).min(modified);
    }
    let dated: Vec<(u64, u32)> = first
        .into_iter()
        .filter_map(|(file, modified)| Some((modified, timeline_of(file)?)))
        .collect();
    let after = dated.iter().filter(|(modified, _)| *modified >= at).min();
    match after {
        Some((_, timeline)) => Some((*timeline, true)),
        None => dated.iter().max().map(|(_, timeline)| (*timeline, false)),
    }
}

fn written_at(name: &str) -> (Option<u64>, &str) {
    name.split_once('-')
        .and_then(|(at, file)| Some((Some(at.parse().ok()?), file)))
        .unwrap_or((None, name))
}

fn holes(logs: &[RemoteLog]) -> Vec<(u64, u64)> {
    let mut by_identity: BTreeMap<&str, Vec<RemoteLog>> = BTreeMap::new();
    for log in logs {
        by_identity.entry(identity(log)).or_default().push(log.clone());
    }
    let mut found: Vec<(u64, u64)> = by_identity.values().flat_map(|logs| gaps(logs)).collect();
    found.sort();
    found
}

pub fn gaps(logs: &[RemoteLog]) -> Vec<(u64, u64)> {
    let mut found: BTreeMap<u64, u64> = BTreeMap::new();
    for log in logs {
        if let Some(n) = segment(&log.file) {
            let at = found.entry(n).or_insert(log.modified);
            *at = (*at).min(log.modified);
        }
    }
    found
        .iter()
        .zip(found.iter().skip(1))
        .filter(|((a, _), (b, _))| **b > **a + 1)
        .map(|((_, before), (_, after))| (*before, *after))
        .collect()
}

pub fn chain(
    logs: &[RemoteLog],
    engine: Engine,
    from: Option<&str>,
    base: u64,
    at: u64,
) -> Vec<RemoteLog> {
    let after_base = |log: &&RemoteLog| log.modified + HOUR >= base;
    if engine == Engine::Postgres {
        let from = from.or_else(|| {
            logs.iter()
                .filter(|log| segment(&log.file).is_some())
                .min_by_key(|log| log.modified.abs_diff(base))
                .map(identity)
        });
        let mut seen = HashSet::new();
        let mut ours: Vec<&RemoteLog> = logs
            .iter()
            .filter(|log| identity(log).is_empty() || Some(identity(log)) == from)
            .collect();
        ours.sort_by_key(|log| (identity(log).is_empty(), log.modified));
        let mut picked: Vec<RemoteLog> = ours
            .into_iter()
            .filter(|log| {
                log.file.ends_with(".history") || (after_base(log) && log.modified <= at + HOUR)
            })
            .filter(|log| seen.insert(log.file.clone()))
            .cloned()
            .collect();
        picked.sort_by(|a, b| a.file.cmp(&b.file));
        return picked;
    }
    let mut by_server: BTreeMap<&str, Vec<&RemoteLog>> = BTreeMap::new();
    for log in logs {
        by_server.entry(&log.server).or_default().push(log);
    }
    let number = |log: &RemoteLog| {
        log.file
            .rsplit('.')
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
    };
    by_server.retain(|_, files| files.iter().any(|f| f.modified <= at.max(base + HOUR)));
    let covering = by_server
        .values()
        .filter(|files| files.iter().any(|f| f.modified >= at))
        .min_by_key(|files| files.iter().map(|f| f.modified).min().unwrap_or(u64::MAX));
    let Some(files) = covering.or_else(|| {
        by_server
            .values()
            .max_by_key(|files| files.iter().map(|f| f.modified).max().unwrap_or(0))
    }) else {
        return Vec::new();
    };
    let mut files: Vec<&RemoteLog> = files.iter().copied().filter(after_base).collect();
    files.sort_by_key(|f| number(f));
    let mut picked = Vec::new();
    for file in files {
        picked.push(file.clone());
        if file.modified >= at {
            break;
        }
    }
    picked
}

impl Services {
    pub async fn backup_target(&self) -> Result<Option<BackupTarget>> {
        self.store.backup_target().await
    }

    async fn ensure_indexed(&self, remote: &Remote, listed: &[String]) -> Result<(), String> {
        let missing: Vec<String> = {
            let state = self.offsite.state.lock().await;
            listed
                .iter()
                .filter(|key| !state.index.contains_key(*key))
                .cloned()
                .collect()
        };
        let found: Vec<(String, Indexed)> = stream::iter(
            missing
                .into_iter()
                .map(|key| async move {
                    let raw = remote.get_opened(&key).await?;
                    let Some(raw) = raw else {
                        return Ok::<_, String>(None);
                    };
                    let meta: Meta = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
                    let chunks = meta
                        .chunks
                        .values()
                        .flatten()
                        .map(|c| remote.chunk(c))
                        .collect::<HashSet<_>>()
                        .into_iter()
                        .collect();
                    Ok(Some((
                        key,
                        Indexed {
                            service: meta.service,
                            kind: meta.kind,
                            created_at: meta.created_at,
                            chunks,
                        },
                    )))
                })
                .collect::<Vec<_>>(),
        )
        .buffer_unordered(PARALLEL)
        .try_collect::<Vec<Option<(String, Indexed)>>>()
        .await?
        .into_iter()
        .flatten()
        .collect();
        let mut state = self.offsite.state.lock().await;
        state.index.retain(|key, _| listed.contains(key));
        state.index.extend(found);
        self.offsite.save(&state).await;
        Ok(())
    }

    pub async fn offsite_backups(&self, remote: &Remote) -> Result<Vec<RemoteBackup>, String> {
        let listed: Vec<String> = remote
            .bucket
            .list(&remote.backups())
            .await?
            .into_iter()
            .map(|l| l.key)
            .collect();
        {
            let mut state = self.offsite.state.lock().await;
            self.offsite.fit(&mut state, remote);
        }
        self.ensure_indexed(remote, &listed).await?;
        let state = self.offsite.state.lock().await;
        let mut found: Vec<RemoteBackup> = state
            .index
            .iter()
            .filter_map(|(key, indexed)| {
                Some(RemoteBackup {
                    service: indexed.service.clone(),
                    id: key.rsplit('/').next()?.to_owned(),
                    kind: indexed.kind,
                    created_at: indexed.created_at,
                })
            })
            .collect();
        found.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(found)
    }

    pub async fn upload_offsite(&self, remote: &Remote) -> Result<(), String> {
        let fallback = self
            .store
            .backup_policy()
            .await
            .map_err(|e| e.to_string())?;
        let overrides = self
            .store
            .service_backup_policies()
            .await
            .map_err(|e| e.to_string())?;
        let mut backups = self.backups().await.map_err(|e| e.to_string())?;
        backups
            .retain(|b| offsite_kind(b.kind) && overrides.get(&b.service).unwrap_or(&fallback).offsite);
        let waiting: Vec<_> = {
            let mut state = self.offsite.state.lock().await;
            self.offsite.fit(&mut state, remote);
            backups
                .into_iter()
                .filter(|b| !state.uploaded.contains(&format!("{}/{}", b.service, b.id)))
                .collect()
        };
        self.offsite.update(|s| s.waiting = waiting.len());
        if waiting.is_empty() {
            return Ok(());
        }
        let Some(lock) = remote.lock(false).await? else {
            return Ok(());
        };
        let lock = Mutex::new(lock);
        self.offsite.update(|s| s.uploading = true);
        let result = async {
            let present: HashSet<String> = remote
                .bucket
                .list(&remote.path("chunks/"))
                .await?
                .into_iter()
                .map(|l| l.key)
                .collect();
            let present = Mutex::new(present);
            for (left, backup) in waiting.iter().enumerate() {
                self.upload_one(remote, &backup.service, &backup.id, &present, &lock)
                    .await?;
                self.offsite.update(|s| {
                    s.waiting = waiting.len() - left - 1;
                    s.last_upload = Some(innos::now());
                });
            }
            Ok::<_, String>(())
        }
        .await;
        remote.unlock(lock.into_inner()).await;
        self.offsite.update(|s| s.uploading = false);
        result
    }

    async fn upload_one(
        &self,
        remote: &Remote,
        service: &str,
        id: &str,
        present: &Mutex<HashSet<String>>,
        lock: &Mutex<crate::offsite::Lock>,
    ) -> Result<(), String> {
        let (_, meta) = self.read_meta(service, id).await.map_err(|e| e.to_string())?;
        let label = format!("{service}/{id}");
        let object = remote.backup(service, id);
        if meta.chunks.is_empty() && !meta.volumes.is_empty() {
            let mut state = self.offsite.state.lock().await;
            state.uploaded.insert(label);
            self.offsite.save(&state).await;
            return Ok(());
        }
        let names: Vec<String> = meta
            .chunks
            .values()
            .flatten()
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        stream::iter(
            names
                .iter()
                .map(|chunk| async move {
                    let key = remote.chunk(chunk);
                    if present.lock().await.contains(&key) {
                        return Ok(());
                    }
                    let file = self.chunks.file(chunk).await.map_err(|e| e.to_string())?;
                    let packed = fs::read(file).await.map_err(|e| e.to_string())?;
                    remote.put_sealed(&key, &packed).await?;
                    present.lock().await.insert(key);
                    remote.refresh(&mut *lock.lock().await).await
                })
                .collect::<Vec<_>>(),
        )
        .buffer_unordered(PARALLEL)
        .try_collect::<()>()
        .await?;
        let raw = serde_json::to_vec(&meta).map_err(|e| e.to_string())?;
        remote.put_sealed(&object, &raw).await?;
        let mut state = self.offsite.state.lock().await;
        state.index.insert(
            object,
            Indexed {
                service: service.to_owned(),
                kind: meta.kind,
                created_at: meta.created_at,
                chunks: names.iter().map(|c| remote.chunk(c)).collect(),
            },
        );
        state.uploaded.insert(label);
        self.offsite.save(&state).await;
        Ok(())
    }

    pub async fn ship_logs(
        &self,
        remote: &Remote,
        positions: &Mutex<HashMap<String, (String, u64)>>,
        written_elsewhere: &std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        let fallback = self
            .store
            .backup_policy()
            .await
            .map_err(|e| e.to_string())?;
        let overrides = self
            .store
            .service_backup_policies()
            .await
            .map_err(|e| e.to_string())?;
        let mut shipped_any = false;
        let mut failed = None;
        for service in self.known_list().await.map_err(|e| e.to_string())? {
            if !service.is_up() || !overrides.get(&service.name).unwrap_or(&fallback).offsite {
                continue;
            }
            let Some(database) = self.running_database(&service.name).await.filter(Database::rewinds) else {
                continue;
            };
            if database.engine == Engine::Postgres && written_elsewhere.contains(&service.name) {
                if let Err(error) = self.note_sent_elsewhere(remote, &service.name, &database).await {
                    failed.get_or_insert(error);
                }
                continue;
            }
            let (identity, listing) = if let Some(script) = database.identified_logs_script() {
                let Ok(out) = self.database_exec(&service.name, &script).await else {
                    continue;
                };
                let Some(found) = identified(&out) else {
                    continue;
                };
                found
            } else {
                let Some(identity) = self.database_identity(&service.name, &database).await else {
                    continue;
                };
                self.flush_when_written(&service.name, &database, positions)
                    .await;
                let Ok(listing) = self
                    .database_exec(&service.name, &database.closed_logs_script())
                    .await
                else {
                    continue;
                };
                (identity, listing)
            };
            match self.ship_files(remote, &service.name, &database, &identity, &listing).await {
                Ok(any) => shipped_any |= any,
                Err(error) => {
                    failed.get_or_insert(error);
                }
            }
        }
        if shipped_any {
            self.offsite.update(|s| s.last_log = Some(innos::now()));
        }
        failed.map_or(Ok(()), Err)
    }

    async fn note_sent_elsewhere(&self, remote: &Remote, service: &str, database: &Database) -> Result<(), String> {
        let Ok(listing) = self.database_exec(service, &database.closed_logs_script()).await else {
            return Ok(());
        };
        let listing = String::from_utf8_lossy(&listing);
        let files: HashMap<&str, u64> = listing
            .lines()
            .filter_map(|line| {
                let (file, at) = line.trim().split_once(' ')?;
                Some((file, at.parse().ok()?))
            })
            .collect();
        let prefix = format!("{service}/");
        let now = innos::now();
        let waiting = {
            let mut state = self.offsite.state.lock().await;
            self.offsite.fit(&mut state, remote);
            state
                .sent
                .retain(|k| k.strip_prefix(&prefix).is_none_or(|file| files.contains_key(file)));
            files
                .iter()
                .any(|(file, at)| now.saturating_sub(*at) > SENT_BY && !state.sent.contains(&format!("{prefix}{file}")))
        };
        if !waiting {
            return Ok(());
        }
        let Some(identity) = self.database_identity(service, database).await else {
            return Ok(());
        };
        let logs = self.remote_logs(remote, service).await?;
        let mut state = self.offsite.state.lock().await;
        state.sent.extend(sent_elsewhere(&logs, &identity, |file| files.contains_key(file)).map(|file| format!("{prefix}{file}")));
        self.offsite.save(&state).await;
        Ok(())
    }

    async fn ship_files(
        &self,
        remote: &Remote,
        service: &str,
        database: &Database,
        identity: &str,
        listing: &[u8],
    ) -> Result<bool, String> {
        let mut any = false;
        let files: Vec<(String, u64)> = String::from_utf8_lossy(listing)
            .lines()
            .filter_map(|line| {
                let (file, written) = line.trim().split_once(' ')?;
                let plain = file.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.');
                (plain && !file.is_empty()).then_some((file.to_owned(), written.parse().ok()?))
            })
            .collect();
        let (folder, fresh): (String, Vec<(String, u64)>) = {
            let mut state = self.offsite.state.lock().await;
            self.offsite.fit(&mut state, remote);
            let folder = state.folder(remote);
            let wanted: HashSet<String> =
                files.iter().map(|(f, at)| remote.log(&folder, service, identity, f, *at)).collect();
            let prefix = remote.logs(service);
            state
                .shipped
                .retain(|k| !k.starts_with(&prefix) || wanted.contains(k));
            let sent_prefix = format!("{}/", service);
            state.sent.retain(|k| {
                k.strip_prefix(&sent_prefix)
                    .is_none_or(|file| files.iter().any(|(f, _)| f == file))
            });
            let fresh: Vec<(String, u64)> = files
                .into_iter()
                .filter(|(f, at)| !state.shipped.contains(&remote.log(&folder, service, identity, f, *at)))
                .collect();
            if !fresh.is_empty() {
                self.offsite.save(&state).await;
            }
            (folder, fresh)
        };
        for (file, written) in fresh {
            let key = remote.log(&folder, service, identity, &file, written);
            let sent = async {
                let size = segment(&file).map(|_| crate::databases::WAL_SEGMENT);
                let read = self
                    .database_exec(service, &database.read_log_script(&file, size))
                    .await
                    .map_err(|e| e.to_string())?;
                let packed = tokio::task::spawn_blocking(move || pack_log(read))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                remote.put_sealed(&key, &packed).await
            }
            .await;
            if let Err(error) = sent {
                return Err(format!("{service}: {error}"));
            }
            let mut state = self.offsite.state.lock().await;
            state.shipped.insert(key);
            state.sent.insert(format!("{}/{file}", service));
            self.offsite.save(&state).await;
            any = true;
            self.offsite.update(|s| {
                s.logs_shipped.insert(service.to_owned(), innos::now());
            });
        }
        Ok(any)
    }

    pub(super) async fn ship_rest(&self, remote: &Remote, service: &str, database: &Database) -> Result<(), String> {
        let Some(identity) = self.database_identity(service, database).await else {
            return Ok(());
        };
        let list = database.dated_logs_script().unwrap_or_else(|| database.closed_logs_script());
        let ready = async {
            self.database_exec(service, &database.flush_script()).await?;
            self.database_exec(service, &list).await
        };
        let listing = ready.await.map_err(|e| e.to_string())?;
        self.ship_files(remote, service, database, &identity, &listing).await.map(drop)
    }

    pub(super) async fn database_identity(&self, service: &str, database: &Database) -> Option<String> {
        let out = self.database_exec(service, &database.identity_script()?).await.ok()?;
        plain_identity(&out)
    }

    async fn flush_when_written(
        &self,
        service: &str,
        database: &Database,
        positions: &Mutex<HashMap<String, (String, u64)>>,
    ) {
        let Some(script) = database.log_position_script() else {
            return;
        };
        let Ok(out) = self.database_exec(service, &script).await else {
            return;
        };
        let position = String::from_utf8_lossy(&out).trim().to_owned();
        let now = innos::now();
        let mut positions = positions.lock().await;
        let Some((seen, at)) = positions.get(service).cloned() else {
            positions.insert(service.to_owned(), (position, now));
            return;
        };
        if seen == position || now.saturating_sub(at) < 60 {
            return;
        }
        if self
            .database_exec(service, &database.flush_script())
            .await
            .is_ok()
        {
            let after = self
                .database_exec(service, &script)
                .await
                .map(|o| String::from_utf8_lossy(&o).trim().to_owned())
                .unwrap_or(position);
            positions.insert(service.to_owned(), (after, now));
        }
    }

    pub async fn prune_offsite(&self, remote: &Remote) -> Result<(), String> {
        let fallback = self
            .store
            .backup_policy()
            .await
            .map_err(|e| e.to_string())?;
        let overrides = self
            .store
            .service_backup_policies()
            .await
            .map_err(|e| e.to_string())?;
        let policy = |service: &str| *overrides.get(service).unwrap_or(&fallback);
        self.offsite_backups(remote).await?;
        let Some(lock) = remote.lock(true).await? else {
            return Ok(());
        };
        let result = async {
            let doomed: Vec<String> = {
                let state = self.offsite.state.lock().await;
                let mut by_service: BTreeMap<&str, Vec<(&String, &Indexed)>> = BTreeMap::new();
                for (key, indexed) in &state.index {
                    by_service.entry(&indexed.service).or_default().push((key, indexed));
                }
                let mut doomed = Vec::new();
                for (service, mut items) in by_service {
                    items.sort_by_key(|(_, i)| std::cmp::Reverse(i.created_at));
                    let scheduled: Vec<u64> = items
                        .iter()
                        .filter(|(_, i)| i.kind == Kind::Scheduled)
                        .map(|(_, i)| i.created_at / 1000)
                        .collect();
                    let kept = crate::services::policy::keep(&scheduled, policy(service).offsite_keep);
                    let mut manual = 0;
                    for (key, indexed) in items {
                        let keep = match indexed.kind {
                            Kind::Scheduled => kept.contains(&(indexed.created_at / 1000)),
                            Kind::Manual => {
                                manual += 1;
                                manual <= Kind::Manual.keep()
                            }
                            _ => false,
                        };
                        if !keep {
                            doomed.push(key.clone());
                        }
                    }
                }
                doomed
            };
            // A locked backup stays in the index, so the chunks it needs stay too.
            let mut gone = HashSet::new();
            for key in doomed {
                if remote.bucket.delete(&key).await? {
                    gone.insert(key);
                }
            }
            let referenced: HashSet<String> = {
                let mut state = self.offsite.state.lock().await;
                for key in &gone {
                    state.index.remove(key);
                }
                state.uploaded.retain(|label| {
                    let (service, id) = label.split_once('/').unwrap_or_default();
                    !gone.contains(&remote.backup(service, id))
                });
                self.offsite.save(&state).await;
                state
                    .index
                    .values()
                    .flat_map(|i| i.chunks.iter().cloned())
                    .collect()
            };
            let now = innos::now();
            let chunk_dir = remote.path("chunks/");
            for listed in remote.bucket.list(&chunk_dir).await? {
                if !referenced.contains(&listed.key) && now.saturating_sub(listed.modified) > GRACE
                {
                    remote.bucket.delete(&listed.key).await?;
                }
            }
            let names: BTreeMap<String, String> = {
                let state = self.offsite.state.lock().await;
                state
                    .index
                    .values()
                    .map(|i| (remote.service(&i.service), i.service.clone()))
                    .collect()
            };
            let logs = remote.path("logs/");
            for listed in remote.bucket.list(&logs).await? {
                let service_name = listed
                    .key
                    .trim_start_matches(&logs)
                    .split('/')
                    .next()
                    .unwrap_or_default();
                let policy = names.get(service_name).map_or(fallback, |service| policy(service));
                let days = policy.log_days(policy.offsite_rewind_days);
                if !listed.key.ends_with(".history")
                    && now.saturating_sub(listed.modified) > u64::from(days) * DAY
                {
                    remote.bucket.delete(&listed.key).await?;
                }
            }
            Ok::<_, String>(())
        }
        .await;
        remote.unlock(lock).await;
        if result.is_ok() {
            self.offsite.update(|s| s.last_prune = Some(innos::now()));
        }
        result
    }

    pub async fn fetch_offsite(&self, remote: &Remote, service: &str, id: &str) -> Result<()> {
        if !valid_name(service) || !valid_id(id) {
            return Err(AppError::Api(
                axum::http::StatusCode::NOT_FOUND,
                "backup_not_found",
            ));
        }
        if let Ok((dir, _)) = self.read_meta(service, id).await {
            return self.fetch_missing(remote, &dir).await;
        }
        let raw = remote
            .get_opened(&remote.backup(service, id))
            .await
            .map_err(crate::failed::compose)?
            .ok_or(AppError::Api(
                axum::http::StatusCode::NOT_FOUND,
                "backup_not_found",
            ))?;
        let meta: Meta = serde_json::from_slice(&raw).map_err(AppError::internal)?;
        // It's listed before its pieces arrive, so a cleanup for another service doesn't take them.
        let dir = self.incoming_backup(service, id).await?;
        let text = serde_json::to_string_pretty(&meta).map_err(AppError::internal)?;
        write_private(&dir.join(META), &text).await?;
        if let Err(error) = self.fetch_missing(remote, &dir).await {
            let _ = fs::remove_dir_all(&dir).await;
            return Err(error);
        }
        self.finish_incoming(service, id).await
    }

    async fn fetch_missing(&self, remote: &Remote, dir: &std::path::Path) -> Result<()> {
        stream::iter(
            self.missing_chunks(dir)
                .await?
                .into_iter()
                .map(|chunk| async move {
                    let packed = remote
                        .get_opened(&remote.chunk(&chunk))
                        .await
                        .map_err(crate::failed::compose)?
                        .ok_or_else(|| {
                            crate::failed::compose(
                                "a piece of that backup is missing from the bucket".into(),
                            )
                        })?;
                    self.chunks.receive(&chunk, packed).await
                })
                .collect::<Vec<_>>(),
        )
        .buffer_unordered(PARALLEL)
        .try_collect::<()>()
        .await
    }

    pub async fn restore_offsite(
        &self,
        job: crate::jobs::Running,
        remote: &Remote,
        service: &str,
        id: &str,
    ) -> Result<()> {
        let result = async {
            self.fetch_offsite(remote, service, id).await?;
            self.restore_backup_now(&job, service, id, Some(remote)).await
        }
        .await;
        job.finish(&result);
        result
    }

    pub async fn remote_logs(&self, remote: &Remote, service: &str) -> Result<Vec<RemoteLog>, String> {
        let dir = remote.logs(service);
        Ok(remote
            .bucket
            .list(&dir)
            .await?
            .into_iter()
            .filter_map(|listed| {
                let rest = listed.key.strip_prefix(&dir)?;
                let (server, name) = rest.split_once('/')?;
                let (written, file) = written_at(name);
                Some(RemoteLog {
                    key: listed.key.clone(),
                    server: server.to_owned(),
                    file: file.to_owned(),
                    modified: written.unwrap_or(listed.modified),
                })
            })
            .collect())
    }

    pub async fn offsite_window(&self, remote: &Remote, service: &str) -> Option<(u64, u64)> {
        let backups = self.offsite_backups(remote).await.ok()?;
        let mut logs = self.remote_logs(remote, service).await.ok()?;
        logs.retain(|log| !log.file.ends_with(".history"));
        let oldest_log = logs.iter().map(|l| l.modified).min()?;
        let newest_log = logs.iter().map(|l| l.modified).max()?;
        let bases: Vec<u64> = backups
            .iter()
            .filter(|b| b.service == service)
            .map(|b| b.created_at / 1000)
            .collect();
        let oldest_base = bases
            .iter()
            .copied()
            .filter(|at| at + HOUR >= oldest_log)
            .min()?;
        let Some((before, after)) = holes(&logs)
            .into_iter()
            .rfind(|(_, after)| *after > oldest_base)
        else {
            return Some((oldest_base, newest_log));
        };
        match bases.iter().copied().filter(|at| *at >= after).min() {
            Some(base) => Some((base, newest_log)),
            None => Some((oldest_base, before.max(oldest_base))),
        }
    }

    pub(super) async fn download_logs(
        &self,
        remote: &Remote,
        service: &str,
        engine: Engine,
        from: Option<&str>,
        base: u64,
        at: u64,
        began: Option<u64>,
    ) -> Result<(PathBuf, Vec<RemoteLog>)> {
        let mut logs = self
            .remote_logs(remote, service)
            .await
            .map_err(crate::failed::compose)?;
        logs.retain(|log| began.is_none_or(|began| log.modified <= began));
        let picked = chain(&logs, engine, from, base, at);
        if engine == Engine::Postgres
            && let Some((before, _)) = gaps(&picked).first()
        {
            return Err(crate::failed::compose(format!(
                "the saved change log is missing a piece after {}, so pick a time before that",
                crate::databases::plain_time(*before)
            )));
        }
        let dir = self
            .backups_dir()
            .join(format!(".logs-{}{PARTIAL}", uuid::Uuid::new_v4().simple()));
        super::private_dir(&dir).await?;
        let written = stream::iter(
            picked
                .clone()
                .into_iter()
                .map(|log| {
                    let dir = dir.clone();
                    async move {
                        let packed = remote
                            .get_opened(&log.key)
                            .await
                            .map_err(crate::failed::compose)?
                            .ok_or_else(|| {
                                crate::failed::compose("a log went missing from the bucket".into())
                            })?;
                        let path = dir.join(&log.file);
                        fs::write(&path, unpack_log(packed)?).await?;
                        let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(log.modified);
                        std::fs::File::options().write(true).open(&path)?.set_modified(when)?;
                        Ok::<_, AppError>(())
                    }
                })
                .collect::<Vec<_>>(),
        )
        .buffer_unordered(PARALLEL)
        .try_collect::<()>()
        .await;
        if let Err(error) = written {
            let _ = fs::remove_dir_all(&dir).await;
            return Err(error);
        }
        Ok((dir, picked))
    }

    pub async fn newest_offsite_base(
        &self,
        remote: &Remote,
        service: &str,
        at: u64,
    ) -> Option<RemoteBackup> {
        self.offsite_backups(remote)
            .await
            .ok()?
            .into_iter()
            .filter(|b| b.service == service && b.created_at / 1000 <= at)
            .max_by_key(|b| b.created_at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archived_logs_travel_as_they_are_and_older_uploads_still_open() {
        let archived = [&ZSTD[..], b"frame"].concat();
        assert_eq!(pack_log(archived.clone()).unwrap(), archived);
        assert_eq!(unpack_log(archived.clone()).unwrap(), archived);
        let plain = b"\xfebin events".to_vec();
        let packed = pack_log(plain.clone()).unwrap();
        assert_ne!(packed, plain);
        assert_eq!(unpack_log(packed).unwrap(), plain);
    }

    #[test]
    fn reads_the_identity_before_the_logs() {
        assert_eq!(identified(b"74123\na 1\nb 2\n"), Some(("74123".into(), b"a 1\nb 2\n".to_vec())));
        assert_eq!(identified(b"74123\n"), Some(("74123".into(), Vec::new())));
        assert_eq!(identified(b"\na 1\n"), None);
        assert_eq!(identified(b"a 1\nb 2\n"), None);
        assert_eq!(identified(b""), None);
    }

    #[test]
    fn a_log_keeps_the_time_it_was_written() {
        assert_eq!(written_at("1700000000-00000002.history"), (Some(1_700_000_000), "00000002.history"));
        assert_eq!(written_at("binlog.000003"), (None, "binlog.000003"));
    }

    fn log(server: &str, file: &str, modified: u64) -> RemoteLog {
        RemoteLog {
            key: format!("{server}/{file}"),
            server: server.into(),
            file: file.into(),
            modified,
        }
    }

    #[test]
    fn a_standby_only_counts_its_own_databases_logs_as_sent() {
        let logs = vec![
            log("one.42", "000000010000000000000001", 100),
            log("one.42", "000000010000000000000002", 200),
            log("two.42", "000000010000000000000003", 300),
            log("one.7", "000000010000000000000004", 400),
        ];
        let here = |file: &str| !file.ends_with('1');
        assert_eq!(
            sent_elsewhere(&logs, "42", here).collect::<Vec<_>>(),
            ["000000010000000000000002", "000000010000000000000003"]
        );
    }

    #[test]
    fn picks_one_mysql_server_and_stops_after_the_target() {
        let logs = vec![
            log("a", "binlog.000001", 100),
            log("a", "binlog.000002", 5_000),
            log("a", "binlog.000003", 9_000),
            log("a", "binlog.000004", 20_000),
            log("b", "binlog.000001", 9_500),
        ];
        let picked = chain(&logs, Engine::Mysql, None, 4_000, 8_000);
        let files: Vec<&str> = picked.iter().map(|l| l.file.as_str()).collect();
        assert_eq!(files, ["binlog.000002", "binlog.000003"]);
        assert!(picked.iter().all(|l| l.server == "a"));
    }

    #[test]
    fn finds_holes_in_the_postgres_change_log() {
        let logs = vec![
            log("a", "000000010000000000000001", 100),
            log("b", "000000010000000000000002", 200),
            log("a", "0000000100000000000000FF", 300),
            log("a", "000000010000000100000000", 400),
            log("a", "000000020000000100000003", 900),
            log("a", "00000002.history", 10),
        ];
        assert_eq!(gaps(&logs), vec![(200, 300), (400, 900)]);
        assert!(gaps(&logs[..2]).is_empty());
    }

    #[test]
    fn takes_postgres_segments_from_any_server_once() {
        let logs = vec![
            log("a", "000000010000000000000001", 100),
            log("a", "000000010000000000000002", 5_000),
            log("b", "000000010000000000000002", 5_001),
            log("b", "00000002.history", 10),
            log("a", "000000010000000000000009", 50_000),
        ];
        let picked = chain(&logs, Engine::Postgres, None, 4_000, 8_000);
        let files: Vec<&str> = picked.iter().map(|l| l.file.as_str()).collect();
        assert_eq!(files, ["000000010000000000000002", "00000002.history"]);
    }

    #[test]
    fn never_mixes_the_logs_of_two_databases_with_the_same_name() {
        let logs = vec![
            log("a.7", "000000010000000000000002", 5_000),
            log("a.7", "000000010000000000000003", 6_000),
            log("a.9", "000000010000000000000002", 7_000),
            log("a.9", "000000010000000000000009", 7_100),
        ];
        let from = |identity| -> Vec<u64> {
            chain(&logs, Engine::Postgres, identity, 5_000, 7_500)
                .iter()
                .map(|l| l.modified)
                .collect()
        };
        assert_eq!(from(Some("7")), [5_000, 6_000]);
        assert_eq!(from(Some("9")), [7_000, 7_100]);
        assert_eq!(from(None), [5_000, 6_000], "without a name, the one closest to the backup");
        assert_eq!(holes(&logs), [(7_000, 7_100)]);
    }

    #[test]
    fn follows_the_timeline_that_was_live_at_the_time() {
        let logs = [
            ("000000010000000000000002", 100),
            ("000000010000000000000003", 200),
            ("00000002.history", 210),
            ("000000020000000000000003", 300),
        ];
        let at = |at| timeline_at(logs.iter().copied(), at);
        assert_eq!(at(150), Some((1, true)));
        assert_eq!(at(250), Some((2, true)));
        assert_eq!(at(400), Some((2, false)), "nothing was written by then");
        assert_eq!(timeline_at([("00000002.history", 1)].into_iter(), 1), None);
        assert_eq!(timeline_of("0000000A.history"), Some(10));
    }
}
