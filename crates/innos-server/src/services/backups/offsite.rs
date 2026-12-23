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

pub fn chain(logs: &[RemoteLog], engine: Engine, base: u64, at: u64) -> Vec<RemoteLog> {
    let after_base = |log: &&RemoteLog| log.modified + HOUR >= base;
    if engine == Engine::Postgres {
        let mut seen = HashSet::new();
        let mut picked: Vec<RemoteLog> = logs
            .iter()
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
        for service in self.list().await.map_err(|e| e.to_string())? {
            if !service.is_up() || !overrides.get(&service.name).unwrap_or(&fallback).offsite {
                continue;
            }
            let Some(database) = self.database(&service.name).await.filter(Database::rewinds) else {
                continue;
            };
            if database.engine == Engine::Postgres && written_elsewhere.contains(&service.name) {
                continue;
            }
            self.flush_when_written(&service.name, &database, positions)
                .await;
            let Ok(listing) = self
                .database_exec(&service.name, &database.closed_logs_script())
                .await
            else {
                continue;
            };
            let files: Vec<String> = String::from_utf8_lossy(&listing)
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .filter(|f| {
                    !f.is_empty() && f.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
                })
                .map(str::to_owned)
                .collect();
            let fresh: Vec<String> = {
                let mut state = self.offsite.state.lock().await;
                self.offsite.fit(&mut state, remote);
                let wanted: HashSet<String> =
                    files.iter().map(|f| remote.log(&service.name, f)).collect();
                let prefix = remote.logs(&service.name);
                state
                    .shipped
                    .retain(|k| !k.starts_with(&prefix) || wanted.contains(k));
                let sent_prefix = format!("{}/", service.name);
                state.sent.retain(|k| {
                    k.strip_prefix(&sent_prefix)
                        .is_none_or(|file| files.iter().any(|f| f == file))
                });
                files
                    .into_iter()
                    .filter(|f| !state.shipped.contains(&remote.log(&service.name, f)))
                    .collect()
            };
            for file in fresh {
                let key = remote.log(&service.name, &file);
                let sent = async {
                    let raw = self
                        .database_exec(&service.name, &database.read_log_script(&file))
                        .await
                        .map_err(|e| e.to_string())?;
                    if segment(&file).is_some() && raw.len() != crate::databases::WAL_SEGMENT {
                        return Err(format!("the saved change log {file} is damaged"));
                    }
                    let packed = gz(&raw).map_err(|e| e.to_string())?;
                    remote.put_sealed(&key, &packed).await
                }
                .await;
                if let Err(error) = sent {
                    failed.get_or_insert(format!("{}: {error}", service.name));
                    break;
                }
                let mut state = self.offsite.state.lock().await;
                state.shipped.insert(key);
                state.sent.insert(format!("{}/{file}", service.name));
                self.offsite.save(&state).await;
                shipped_any = true;
                self.offsite.update(|s| {
                    s.logs_shipped.insert(service.name.clone(), innos::now());
                });
            }
        }
        if shipped_any {
            self.offsite.update(|s| s.last_log = Some(innos::now()));
        }
        failed.map_or(Ok(()), Err)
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
            for key in &doomed {
                remote.bucket.delete(key).await?;
            }
            let referenced: HashSet<String> = {
                let mut state = self.offsite.state.lock().await;
                for key in &doomed {
                    state.index.remove(key);
                }
                let gone: HashSet<&String> = doomed.iter().collect();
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
                if now.saturating_sub(listed.modified) > u64::from(days) * DAY {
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
        if self.read_meta(service, id).await.is_ok() {
            return Ok(());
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
                .into_iter()
                .map(|chunk| async move {
                    if self.chunks.has(&chunk).await {
                        return Ok(());
                    }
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
        .await?;
        let dir = self.incoming_backup(service, id).await?;
        let text = serde_json::to_string_pretty(&meta).map_err(AppError::internal)?;
        write_private(&dir.join(META), &text).await?;
        self.finish_incoming(service, id).await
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
            self.restore_backup_now(&job, service, id).await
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
                let (server, file) = rest.split_once('/')?;
                Some(RemoteLog {
                    key: listed.key.clone(),
                    server: server.to_owned(),
                    file: file.to_owned(),
                    modified: listed.modified,
                })
            })
            .collect())
    }

    pub async fn offsite_window(&self, remote: &Remote, service: &str) -> Option<(u64, u64)> {
        let backups = self.offsite_backups(remote).await.ok()?;
        let logs = self.remote_logs(remote, service).await.ok()?;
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
        let Some((before, after)) = gaps(&logs)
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
        base: u64,
        at: u64,
    ) -> Result<PathBuf> {
        let logs = self
            .remote_logs(remote, service)
            .await
            .map_err(crate::failed::compose)?;
        let picked = chain(&logs, engine, base, at);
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
                        let raw = gunzip(&packed)?;
                        fs::write(dir.join(&log.file), raw).await?;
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
        Ok(dir)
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

    fn log(server: &str, file: &str, modified: u64) -> RemoteLog {
        RemoteLog {
            key: format!("{server}/{file}"),
            server: server.into(),
            file: file.into(),
            modified,
        }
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
        let picked = chain(&logs, Engine::Mysql, 4_000, 8_000);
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
        let picked = chain(&logs, Engine::Postgres, 4_000, 8_000);
        let files: Vec<&str> = picked.iter().map(|l| l.file.as_str()).collect();
        assert_eq!(files, ["000000010000000000000002", "00000002.history"]);
    }
}
