//! A copy of the whole cluster in the bucket, for when every server is lost.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
};

use axum::http::StatusCode;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::Serialize;

use super::{Remote, find_secret, set_secret};
use crate::{
    cluster::saved::{Saved, VERSION},
    deploy::disks::{self, Disk},
    node::{Hosted, Node},
    services::policy,
};
use innos::error::{AppError, Result};

/// Which cluster a copy is from. It stays the same when the cluster comes back on other servers.
const ORIGIN: &str = "INNOS_BACKUP_CLUSTER";
const NEWEST: usize = 20;
const DAYS: u16 = 30;

#[derive(Default)]
pub struct Last {
    digest: Vec<u8>,
    services: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Recovery {
    pub name: String,
    pub step: Step,
    pub service: Option<String>,
    pub done: usize,
    pub total: usize,
    pub failed: BTreeMap<String, String>,
    pub problem: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    #[default]
    People,
    Data,
    Deploys,
    Stopped,
    Done,
}

#[derive(Serialize)]
pub struct Found {
    pub id: String,
    pub at: u64,
    pub name: String,
    pub servers: Vec<String>,
    pub services: BTreeSet<String>,
    pub projects: BTreeSet<String>,
    pub people: usize,
    /// Whether this cluster made it.
    pub mine: bool,
    pub earlier: Vec<Earlier>,
}

#[derive(Serialize)]
pub struct Earlier {
    pub id: String,
    pub at: u64,
}

fn failed(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn place(remote: &Remote, origin: &str) -> String {
    remote.path(&format!("cluster/{}/", remote.key.name("cluster", origin)))
}

fn packed(saved: &Saved) -> std::result::Result<Vec<u8>, String> {
    let mut packed = GzEncoder::new(Vec::new(), Compression::default());
    packed.write_all(&serde_json::to_vec(saved).map_err(failed)?).map_err(failed)?;
    packed.finish().map_err(failed)
}

fn unpacked(raw: &[u8]) -> std::result::Result<Saved, String> {
    let mut text = Vec::new();
    GzDecoder::new(raw).read_to_end(&mut text).map_err(failed)?;
    let version = serde_json::from_slice::<serde_json::Value>(&text).map_err(failed)?["version"].as_u64();
    if version.is_none_or(|version| version > u64::from(VERSION)) {
        return Err("A newer version of innaticalOS made this copy. Update this server first.".into());
    }
    serde_json::from_slice(&text).map_err(failed)
}

fn valid(id: &str) -> bool {
    id.split_once('/').is_some_and(|(origin, at)| {
        !origin.is_empty() && origin.bytes().all(|b| b.is_ascii_alphanumeric()) && at.parse::<u64>().is_ok()
    })
}

/// The copies to drop: all but the newest few and one from each of the last days.
fn doomed(mut times: Vec<u64>) -> Vec<u64> {
    times.sort_unstable_by(|a, b| b.cmp(a));
    let daily = policy::Keep { daily: DAYS, hourly: 0, weekly: 0, monthly: 0 };
    let kept = policy::keep(&times, daily);
    times.into_iter().skip(NEWEST).filter(|at| !kept.contains(at)).collect()
}

/// Saves what the cluster is like now, if it's different from the last copy.
pub async fn save(server: &Hosted, remote: &Remote, last: &mut Last) -> std::result::Result<(), String> {
    let services = match server.cluster.in_cluster() {
        true => crate::deploy::run::installed(server).await.map_err(failed)?,
        false => {
            let all = server.services.list().await.map_err(failed)?;
            Some(all.iter().map(|service| service.name().to_owned()).collect())
        }
    };
    match services {
        Some(now) => last.services = now,
        None if last.services.is_empty() => return Ok(()),
        None => {}
    }
    let origin = match find_secret(server, ORIGIN).await? {
        Some(origin) => origin,
        None => {
            let origin = crate::visits::random().map_err(failed)?;
            set_secret(server, ORIGIN, &origin).await.map_err(failed)?;
            origin
        }
    };
    let keys = server.vaults.keys_to_copy().await.map_err(failed)?;
    let mut services = last.services.clone();
    // A service that's starting or moving isn't installed anywhere for a moment.
    if let Some(state) = server.cluster.deploy_state().await
        && let Some(file) = server.cluster.deploy_file(&state)
    {
        services.extend(file.services.keys().cloned());
    }
    let saved = server.cluster.save_all(keys, services).await.map_err(failed)?;
    let digest = saved.digest();
    if digest == last.digest {
        return Ok(());
    }
    let dir = place(remote, &origin);
    remote.put_sealed(&format!("{dir}{}", saved.at), &packed(&saved)?).await?;
    last.digest = digest;
    let listed = remote.bucket.list(&dir).await?;
    let times = listed.iter().filter_map(|one| one.key.strip_prefix(&dir)?.parse().ok()).collect();
    for at in doomed(times) {
        remote.bucket.delete(&format!("{dir}{at}")).await?;
    }
    Ok(())
}

async fn read(remote: &Remote, id: &str) -> std::result::Result<Option<Saved>, String> {
    let raw = remote.get_opened(&remote.path(&format!("cluster/{id}"))).await?;
    raw.map(|raw| unpacked(&raw)).transpose()
}

/// The clusters in the bucket, the newest first and empty ones last.
pub async fn list(server: &Hosted, remote: &Remote) -> std::result::Result<Vec<Found>, String> {
    let root = remote.path("cluster/");
    let mut copies: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for listed in remote.bucket.list(&root).await? {
        let place = listed.key.strip_prefix(&root).and_then(|rest| rest.split_once('/'));
        if let Some((origin, at)) = place
            && let Ok(at) = at.parse()
        {
            copies.entry(origin.to_owned()).or_default().push(at);
        }
    }
    let mine = find_secret(server, ORIGIN).await?.map(|origin| remote.key.name("cluster", &origin));
    let mut found = Vec::new();
    for (origin, mut times) in copies {
        times.sort_unstable_by(|a, b| b.cmp(a));
        let id = format!("{origin}/{}", times[0]);
        let Some(saved) = read(remote, &id).await? else {
            continue;
        };
        let people = saved.people();
        let deployed = saved.cluster.as_ref().and_then(|state| state.deploy.deployed.as_ref());
        let empty = deployed.is_none() && saved.services.is_empty();
        found.push((empty, Found {
            id,
            at: times[0],
            projects: deployed.map(|deployed| deployed.projects.keys().cloned().collect()).unwrap_or_default(),
            name: saved.name,
            servers: saved.servers,
            services: saved.services,
            people,
            mine: mine.as_ref() == Some(&origin),
            earlier: times[1..].iter().map(|at| Earlier { id: format!("{origin}/{at}"), at: *at }).collect(),
        }));
    }
    // A new cluster saves itself too, and nobody should bring back an empty one by mistake.
    found.sort_by_key(|(empty, one)| (*empty, std::cmp::Reverse(one.at)));
    Ok(found.into_iter().map(|(_, one)| one).collect())
}

pub fn recovering(server: &Hosted) -> bool {
    let recovery = server.services.offsite.status().recovery;
    recovery.is_some_and(|now| !matches!(now.step, Step::Stopped | Step::Done))
}

fn tell(server: &Hosted, change: impl FnOnce(&mut Recovery)) {
    server.services.offsite.update(|status| change(status.recovery.get_or_insert_default()));
    innos::changes::emit(&["backups"]);
}

/// Checks that a copy can be brought back here, and starts doing it.
pub async fn start(server: &Node, remote: Remote, id: &str, anyway: bool) -> Result<()> {
    if recovering(server) {
        return Err(AppError::Api(StatusCode::CONFLICT, "busy"));
    }
    if server.cluster.deploy_state().await.is_some_and(|state| state.deployed.is_some()) {
        return Err(AppError::Api(StatusCode::CONFLICT, "already_deployed"));
    }
    if !valid(id) {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "no_copy"));
    }
    let saved = read(&remote, id).await.map_err(crate::failed::compose)?;
    let saved = saved.ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_copy"))?;
    let deployed = saved.cluster.as_ref().and_then(|state| state.deploy.deployed.as_ref());
    if deployed.is_some_and(|deployed| crate::deploy::parse_toml(&deployed.source).is_err()) {
        let text = "This server can't read the deploy file in this copy. Update it first.";
        return Err(crate::failed::compose(text.into()));
    }
    let name = saved.name.clone();
    server.services.offsite.update(|status| status.recovery = Some(Recovery { name, ..Recovery::default() }));
    let server = server.clone();
    tokio::spawn(async move {
        let brought = bring(&server, &remote, saved, anyway).await;
        tell(&server, |now| match brought {
            Ok(true) => now.step = Step::Done,
            Ok(false) => now.step = Step::Stopped,
            Err(error) => {
                tracing::warn!(%error, "bringing a cluster back from the bucket");
                now.problem = Some(error.to_string());
                now.step = Step::Stopped;
            }
        });
    });
    Ok(())
}

async fn bring(server: &Node, remote: &Remote, mut saved: Saved, anyway: bool) -> Result<bool> {
    if saved.cluster.is_some() && !server.cluster.in_cluster() {
        server.cluster.set_edition(innos::edition::Edition::Pro).await?;
        server.cluster.create(&saved.name).await?;
    }
    let origin = bring_people(server, &saved).await?;
    let failed = bring_data(server, remote, &mut saved).await?;
    if !failed.is_empty() && !anyway {
        return Ok(false);
    }
    tell(server, |now| {
        now.step = Step::Deploys;
        now.service = None;
    });
    if let Some(state) = saved.cluster {
        server.cluster.rename(&saved.name).await?;
        server.cluster.bring_state(state).await?;
    }
    if let Some(origin) = origin {
        set_secret(server, ORIGIN, &origin).await?;
    }
    Ok(true)
}

/// Puts back people, roles, secrets and settings. The bucket's own keys stay the ones it was just connected with.
async fn bring_people(server: &Node, saved: &Saved) -> Result<Option<String>> {
    let secret = |name: &'static str| server.vaults.server_secret(name);
    let (access, key) = (secret(super::ACCESS_KEY).await?, secret(super::SECRET_KEY).await?);
    let master = secret(super::BACKUP_KEY).await?;
    let now = server.cluster.local_rows().await?;
    let (changes, moved) = saved.changes(&now, server.vaults.wrap_copied(&saved.keys)?);
    let pool = server.vaults.pool();
    type Session = (Vec<u8>, String, i64, Option<Vec<u8>>, Option<String>, Option<i64>);
    let sessions: Vec<Session> = sqlx::query_as("SELECT token_hash, user_id, expires_at, media_hash, device, created_at FROM sessions")
        .fetch_all(pool)
        .await?;
    server.cluster.bring_rows(changes).await?;
    for (token, user, expires, media, device, created) in sessions {
        let Some(user) = moved.get(&user) else {
            continue;
        };
        sqlx::query(
            "INSERT OR IGNORE INTO sessions (token_hash, user_id, expires_at, media_hash, device, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
            .bind(token)
            .bind(user)
            .bind(expires)
            .bind(media)
            .bind(device)
            .bind(created)
            .execute(pool)
            .await?;
    }
    server.vaults.reopen().await?;
    let origin = secret(ORIGIN).await?;
    // Until everything is back, copies of this cluster mustn't take the place of the one it came from.
    set_secret(server, ORIGIN, &crate::visits::random()?).await?;
    for (name, value) in [(super::ACCESS_KEY, access), (super::SECRET_KEY, key), (super::BACKUP_KEY, master)] {
        if let Some(value) = value {
            set_secret(server, name, &value).await?;
        }
    }
    innos::changes::emit(&[innos::changes::EVERYTHING]);
    Ok(origin)
}

/// Which services still have their data on cloud disks, and which disks to forget because they're gone.
///
/// A service comes back from the bucket when all its disks are gone. With only some of its volumes left it stays as it was,
/// so nothing starts with half its data.
fn left_on_disks(
    disks: &BTreeMap<String, Disk>,
    gone: &BTreeSet<String>,
    backed_up: &BTreeSet<&String>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut services: BTreeMap<&String, BTreeMap<&String, bool>> = BTreeMap::new();
    for (name, disk) in disks.iter().filter(|(_, disk)| disk.filled) {
        *services.entry(&disk.service).or_default().entry(&disk.volume).or_default() |= !gone.contains(name);
    }
    let lost = |service: &String| {
        let volumes = services.get(service);
        volumes.is_none_or(|volumes| volumes.values().all(|left| !left)) && backed_up.contains(service)
    };
    let whole = |service: &String| services.get(service).is_some_and(|volumes| volumes.values().all(|left| *left));
    let kept = services.keys().filter(|service| !lost(service)).map(|service| (*service).clone()).collect();
    let forget = gone.iter().filter(|name| disks.get(*name).is_some_and(|disk| lost(&disk.service) || whole(&disk.service)));
    (kept, forget.cloned().collect())
}

async fn bring_data(server: &Node, remote: &Remote, saved: &mut Saved) -> Result<BTreeMap<String, String>> {
    let backups = server.services.offsite_backups(remote).await.map_err(crate::failed::compose)?;
    let mut failed = BTreeMap::new();
    let mut on_disks = BTreeSet::new();
    if let Some(state) = &mut saved.cluster {
        let mut gone = BTreeSet::new();
        for (name, disk) in &state.deploy.disks {
            match disks::exists(server, name, disk).await {
                Ok(true) => {}
                Ok(false) => {
                    gone.insert(name.clone());
                }
                Err(problem) => {
                    failed.insert(disk.service.clone(), format!("Its disk couldn't be checked. {problem}"));
                }
            }
        }
        let backed_up = backups.iter().map(|backup| &backup.service).collect();
        let (kept, forget) = left_on_disks(&state.deploy.disks, &gone, &backed_up);
        state.deploy.disks.retain(|name, _| !forget.contains(name));
        on_disks = kept;
        tell(server, |now| now.failed = failed.clone());
    }
    let mut wanted = Vec::new();
    for service in &saved.services {
        let kept = backups.iter().any(|backup| backup.service == *service);
        if kept && !on_disks.contains(service) && !server.services.exists(service).await {
            wanted.push(service);
        }
    }
    tell(server, |now| {
        now.step = Step::Data;
        now.total = wanted.len();
    });
    for (done, service) in wanted.into_iter().enumerate() {
        tell(server, |now| {
            now.service = Some(service.clone());
            now.done = done;
        });
        if let Err(error) = restore(server, remote, service, None, Some(innos::now())).await {
            tracing::warn!(%error, service, "bringing a service back from the bucket");
            failed.insert(service.clone(), crate::failed::told(&error));
            tell(server, |now| now.failed = failed.clone());
        }
    }
    Ok(failed)
}

/// Puts a service back to a backup in the bucket, or to a moment if it's a database that can.
pub async fn restore(
    server: &Hosted,
    remote: &Remote,
    service: &str,
    id: Option<String>,
    at: Option<u64>,
) -> Result<()> {
    let installed = server.services.exists(service).await;
    let began = (!installed).then(innos::now);
    let base = match (&id, at) {
        (Some(id), _) => Some(id.clone()),
        (None, Some(at)) if !installed => {
            server.services.newest_offsite_base(remote, service, at).await.map(|b| b.id)
        }
        (None, Some(_)) => None,
        (None, None) => server
            .services
            .offsite_backups(remote)
            .await
            .map_err(crate::failed::compose)?
            .into_iter()
            .filter(|b| b.service == service)
            .max_by_key(|b| b.created_at)
            .map(|b| b.id),
    };
    if let Some(id) = base {
        let job = server.services.begin(service, "restore")?;
        server.services.restore_offsite(job, remote, service, &id).await?;
    }
    if let (None, Some(at)) = (&id, at)
        && let Some(database) = server.services.database(service).await.filter(|d| d.rewinds())
    {
        if !installed && !server.services.wait_for_database(service, &database).await {
            return Err(crate::failed::compose("The database didn't start after its backup was put back.".into()));
        }
        let job = server.services.begin(service, "restore")?;
        server.services.rewind(job, service, at, Some(remote.clone()), began).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_thin_out_with_age() {
        let day = 86_400;
        let now = 1_700_000_000_u64;
        let busy: Vec<u64> = (0..200).map(|n| now - n * 600).chain((2..60).map(|n| now - n * day)).collect();
        let gone = doomed(busy.clone());
        let left: Vec<u64> = busy.iter().copied().filter(|at| !gone.contains(at)).collect();
        assert!(left.contains(&now) && left.contains(&(now - 19 * 600)));
        assert!(left.len() >= 30 && left.len() <= NEWEST + usize::from(DAYS) + 1, "{} left", left.len());
        assert!(left.iter().all(|at| *at >= now - 32 * day));
        assert!(doomed(vec![now - 90 * day]).is_empty(), "the only copy was dropped");
    }

    #[test]
    fn data_comes_from_the_bucket_when_its_disks_are_gone() {
        let disk = |service: &str, volume: &str, filled| Disk { service: service.into(), volume: volume.into(), filled, ..Disk::default() };
        let disks = BTreeMap::from([
            ("a1".to_owned(), disk("main", "data", true)),
            ("a2".to_owned(), disk("main", "data", true)),
            ("b1".to_owned(), disk("shop", "files", true)),
            ("b2".to_owned(), disk("shop", "queue", true)),
            ("c1".to_owned(), disk("moving", "data", false)),
        ]);
        let names = |all: &[&str]| all.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
        let backed_up = names(&["main", "shop", "moving"]);
        let look = |gone: &[&str]| left_on_disks(&disks, &names(gone), &backed_up.iter().collect());
        assert_eq!(look(&[]), (names(&["main", "shop"]), names(&[])));
        assert_eq!(look(&["a1"]), (names(&["main", "shop"]), names(&["a1"])));
        assert_eq!(look(&["a1", "a2"]), (names(&["shop"]), names(&["a1", "a2"])));
        assert_eq!(look(&["b1"]), (names(&["main", "shop"]), names(&[])), "it would start with half its data");
        assert_eq!(look(&["b1", "b2"]), (names(&["main"]), names(&["b1", "b2"])));
        assert_eq!(look(&["c1"]), (names(&["main", "shop"]), names(&["c1"])));
        let none = left_on_disks(&disks, &names(&["a1", "a2"]), &BTreeSet::new());
        assert_eq!(none, (names(&["main", "shop"]), names(&[])), "it would start empty without a backup");
    }

    #[test]
    fn only_copies_can_be_asked_for() {
        assert!(valid("0a1b/1700000000"));
        for wrong in ["", "0a1b", "../key", "0a1b/x", "0a/1/2", "/1"] {
            assert!(!valid(wrong), "{wrong}");
        }
    }
}
