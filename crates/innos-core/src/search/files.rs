//! A folder's modified time changes whenever something in it is added, renamed or removed. Checking
//! those times finds what changed, so nothing has to be watched and only changed folders are read.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use serde::Serialize;
use sqlx::{Sqlite, Transaction};

use super::{Index, LONGEST_QUERY, ROOT, text};
use crate::{
    error::Result,
    files::{self, Files},
};

const AT_ONCE: usize = 256;
const MOST_FILES: i64 = 1_000_000;
const CANDIDATES: i64 = 200;
const SCORED: usize = 40;
const LOOK_AGAIN: i64 = 0;
/// A folder that changed this recently could change again without its time moving.
const SETTLED: i64 = 2_000_000_000;
const SKIPPED: [&str; 4] = ["node_modules", "bower_components", "__pycache__", "venv"];
const CACHE: &str = "CACHEDIR.TAG";

type Row = (i64, i64, String);

#[derive(Debug, PartialEq, Serialize)]
pub struct Found {
    /// Starts with `~/`.
    pub path: String,
    pub name: String,
    pub folder: bool,
    #[serde(rename = "type")]
    pub mime: String,
}

struct Folder {
    id: i64,
    path: String,
    stamp: i64,
}

enum Seen {
    Same,
    Gone,
    Changed { stamp: i64, entries: Vec<(String, bool)> },
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") }
}

fn look(home: &Path, device: u64, folder: &Folder) -> Seen {
    let at = home.join(&folder.path);
    let meta = if folder.id == ROOT { fs::metadata(&at) } else { fs::symlink_metadata(&at) };
    let Some(meta) = meta.ok().filter(|m| m.is_dir()) else { return Seen::Gone };
    let changed = meta.mtime().saturating_mul(1_000_000_000).saturating_add(meta.mtime_nsec());
    if changed == folder.stamp && changed != LOOK_AGAIN {
        return Seen::Same;
    }
    let now = super::now().saturating_mul(1_000_000_000);
    let stamp = if now.saturating_sub(changed) < SETTLED { LOOK_AGAIN } else { changed };
    if meta.dev() != device {
        return Seen::Changed { stamp, entries: Vec::new() };
    }
    let Ok(read) = fs::read_dir(&at) else { return Seen::Gone };
    let mut entries = Vec::new();
    for entry in read.flatten() {
        let (Ok(name), Ok(kind)) = (entry.file_name().into_string(), entry.file_type()) else { continue };
        if name == CACHE {
            return Seen::Changed { stamp, entries: Vec::new() };
        }
        let skipped = name.starts_with('.') || files::junk(&name) || kind.is_dir() && SKIPPED.contains(&name.as_str());
        if !skipped {
            entries.push((name, kind.is_dir()));
        }
    }
    Seen::Changed { stamp, entries }
}

async fn add(tx: &mut Transaction<'_, Sqlite>, parent: i64, inside: &str, name: &str, folder: bool) -> Result<i64> {
    let id = sqlx::query("INSERT INTO files (parent, name, stamp) VALUES ($1, $2, $3)")
        .bind(parent)
        .bind(name)
        .bind(folder.then_some(LOOK_AGAIN))
        .execute(&mut **tx)
        .await?
        .last_insert_rowid();
    sqlx::query("INSERT INTO words (rowid, name, inside) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(text::all_words(name))
        .bind(inside)
        .execute(&mut **tx)
        .await?;
    Ok(id)
}

/// Removes a file, or a folder and everything in it, and answers with how many that was.
async fn remove(tx: &mut Transaction<'_, Sqlite>, id: i64) -> Result<i64> {
    sqlx::query(
        "DELETE FROM words WHERE rowid IN (WITH RECURSIVE tree (id) AS \
         (SELECT $1 UNION ALL SELECT f.id FROM files f JOIN tree t ON f.parent = t.id) SELECT id FROM tree)",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    let gone = sqlx::query(
        "DELETE FROM files WHERE id IN (WITH RECURSIVE tree (id) AS \
         (SELECT $1 UNION ALL SELECT f.id FROM files f JOIN tree t ON f.parent = t.id) SELECT id FROM tree)",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(i64::try_from(gone.rows_affected()).unwrap_or(0))
}

/// Brings the index up to date with what's in a folder, and answers with the folders in it to look at next.
async fn update(
    tx: &mut Transaction<'_, Sqlite>,
    folder: &Folder,
    stamp: i64,
    entries: Vec<(String, bool)>,
    total: &mut i64,
) -> Result<Vec<Folder>> {
    let rows: Vec<(i64, String, Option<i64>)> = sqlx::query_as("SELECT id, name, stamp FROM files WHERE parent = $1")
        .bind(folder.id)
        .fetch_all(&mut **tx)
        .await?;
    let mut old: HashMap<String, (i64, Option<i64>)> =
        rows.into_iter().map(|(id, name, stamp)| (name, (id, stamp))).collect();
    let inside = text::all_words(folder.path.rsplit('/').next().unwrap_or_default());
    let mut next = Vec::new();
    for (name, is_folder) in entries {
        let path = join(&folder.path, &name);
        let replaced = match old.remove(&name) {
            Some((id, Some(stamp))) if is_folder => {
                next.push(Folder { id, path, stamp });
                continue;
            }
            Some((_, None)) if !is_folder => continue,
            other => other,
        };
        if let Some((id, _)) = replaced {
            *total -= remove(tx, id).await?;
        }
        if *total >= MOST_FILES {
            continue;
        }
        let id = add(tx, folder.id, &inside, &name, is_folder).await?;
        *total += 1;
        if is_folder {
            next.push(Folder { id, path, stamp: LOOK_AGAIN });
        }
    }
    for (id, _) in old.into_values() {
        *total -= remove(tx, id).await?;
    }
    sqlx::query("UPDATE files SET stamp = $1 WHERE id = $2").bind(stamp).bind(folder.id).execute(&mut **tx).await?;
    Ok(next)
}

impl Index {
    pub(super) async fn check(&self, files: &Files) -> Result<()> {
        let cleared = self.cleared.load(Ordering::Acquire);
        let rows: Vec<(i64, i64, String, i64)> =
            sqlx::query_as("SELECT id, parent, name, stamp FROM files WHERE stamp IS NOT NULL")
                .fetch_all(&self.pool)
                .await?;
        let mut total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM files").fetch_one(&self.pool).await?;
        let mut known: HashMap<i64, Vec<(i64, String, i64)>> = HashMap::new();
        let mut queue = VecDeque::new();
        for (id, parent, name, stamp) in rows {
            if id == ROOT {
                queue.push_back(Folder { id, path: String::new(), stamp });
            } else {
                known.entry(parent).or_default().push((id, name, stamp));
            }
        }
        while !queue.is_empty() {
            let started = Instant::now();
            let batch: Vec<Folder> = queue.drain(..queue.len().min(AT_ONCE)).collect();
            let seen = files
                .run(move |home, _| {
                    let device = fs::metadata(&**home)?.dev();
                    Ok(batch.into_iter().map(|folder| (look(home, device, &folder), folder)).collect::<Vec<_>>())
                })
                .await?;
            let mut changed = Vec::new();
            for (seen, folder) in seen {
                match seen {
                    Seen::Gone => {}
                    Seen::Same => {
                        let inside = known.remove(&folder.id).unwrap_or_default();
                        queue.extend(inside.into_iter().map(|(id, name, stamp)| Folder {
                            id,
                            path: join(&folder.path, &name),
                            stamp,
                        }));
                    }
                    Seen::Changed { stamp, entries } => changed.push((folder, stamp, entries)),
                }
            }
            if changed.is_empty() {
                continue;
            }
            let writing = self.writing.lock().await;
            if self.cleared.load(Ordering::Acquire) != cleared || !self.files_on().await? {
                return Ok(());
            }
            let mut tx = self.pool.begin().await?;
            for (folder, stamp, entries) in changed {
                queue.extend(update(&mut tx, &folder, stamp, entries, &mut total).await?);
            }
            tx.commit().await?;
            drop(writing);
            tokio::time::sleep(started.elapsed().min(Duration::from_secs(1)) / 2).await;
        }
        let _writing = self.writing.lock().await;
        if self.cleared.load(Ordering::Acquire) == cleared && self.files_on().await? && !self.ready().await? {
            sqlx::query("INSERT INTO words (words) VALUES ('optimize')").execute(&self.pool).await?;
            self.set("looked", "yes").await?;
        }
        Ok(())
    }

    /// The files that fit `query`, best first, leaving out any that are gone or that the person can't see.
    pub async fn find(&self, files: &Files, query: &str, limit: usize) -> Result<Vec<Found>> {
        let typed: String = query.trim().to_lowercase().chars().take(LONGEST_QUERY).collect();
        let words = text::words(&typed);
        if words.is_empty() || typed.len() < 2 || !self.files_on().await? {
            return Ok(Vec::new());
        }
        let mut seen = HashSet::new();
        let mut scored: Vec<(i32, Row)> = self
            .candidates(&typed, &words)
            .await?
            .into_iter()
            .filter(|(id, ..)| seen.insert(*id))
            .map(|row| (text::score(&row.2, &typed, &words), row))
            .collect();
        scored.sort_by(|(a, x), (b, y)| b.cmp(a).then(y.0.cmp(&x.0)));
        scored.truncate(SCORED);
        let mut folders: HashMap<i64, String> = HashMap::new();
        let mut placed = Vec::new();
        for (score, (id, parent, name)) in scored {
            if !folders.contains_key(&parent) {
                folders.insert(parent, self.path_of(parent).await?);
            }
            let path = join(&folders[&parent], &name);
            let depth = i32::try_from(path.matches('/').count().min(5)).unwrap_or(5);
            placed.push((score - depth * 2, id, path, name));
        }
        placed.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        files
            .run(move |home, _| {
                let still_there = placed.into_iter().filter_map(|(_, _, path, name)| {
                    let at = home.join(&path);
                    let meta = fs::metadata(&at).or_else(|_| fs::symlink_metadata(&at)).ok()?;
                    let folder = meta.is_dir();
                    let mime = if folder { String::new() } else { files::mime(&name) };
                    Some(Found { path: format!("~/{path}"), name, folder, mime })
                });
                Ok(still_there.take(limit).collect())
            })
            .await
    }

    /// Names that start with what was typed, then ones with its words, both the oldest and the newest.
    async fn candidates(&self, typed: &str, words: &[String]) -> Result<Vec<Row>> {
        let mut rows: Vec<Row> = sqlx::query_as(
            "SELECT id, parent, name FROM files WHERE name >= $1 COLLATE NOCASE AND name < $2 COLLATE NOCASE \
             AND parent != 0 LIMIT $3",
        )
        .bind(typed)
        .bind(format!("{typed}\u{10FFFF}"))
        .bind(CANDIDATES)
        .fetch_all(&self.pool)
        .await?;
        let matching = text::matching(words);
        for statement in [
            "SELECT f.id, f.parent, f.name FROM words w JOIN files f ON f.id = w.rowid \
             WHERE words MATCH $1 ORDER BY w.rowid LIMIT $2",
            "SELECT f.id, f.parent, f.name FROM words w JOIN files f ON f.id = w.rowid \
             WHERE words MATCH $1 ORDER BY w.rowid DESC LIMIT $2",
        ] {
            let more: Vec<Row> =
                sqlx::query_as(statement).bind(&matching).bind(CANDIDATES).fetch_all(&self.pool).await?;
            let all = i64::try_from(more.len()).is_ok_and(|n| n < CANDIDATES);
            rows.extend(more);
            if all {
                break;
            }
        }
        Ok(rows)
    }

    async fn path_of(&self, folder: i64) -> Result<String> {
        let names: Vec<String> = sqlx::query_scalar(
            "WITH RECURSIVE up (parent, name, depth) AS (SELECT parent, name, 0 FROM files WHERE id = $1 \
             UNION ALL SELECT f.parent, f.name, depth + 1 FROM files f JOIN up ON f.id = up.parent) \
             SELECT name FROM up WHERE parent != 0 ORDER BY depth DESC",
        )
        .bind(folder)
        .fetch_all(&self.pool)
        .await?;
        Ok(names.join("/"))
    }
}
