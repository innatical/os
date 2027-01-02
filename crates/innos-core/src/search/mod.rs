//! What the desktop's search finds, in an index of each person's own that only root can open.

mod files;
mod items;
mod routes;
mod text;

use std::{
    collections::HashMap,
    fmt::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};

use crate::{error::Result, files::Files};

pub use files::Found;
pub use items::{Added, FoundItem, Item};
pub use routes::routes;

/// Goes up when the tables of files change, which has them looked through again.
const FORMAT: i64 = 1;
const ROOT: i64 = 1;
const CHECK_AGAIN: Duration = Duration::from_secs(3);
const PICKS_KEPT: i64 = 500;
const LONGEST_QUERY: usize = 100;
const LONGEST_KEY: usize = 5000;

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS files (
    id INTEGER PRIMARY KEY,
    parent INTEGER NOT NULL,
    name TEXT NOT NULL,
    stamp INTEGER,
    UNIQUE (parent, name)
);
CREATE INDEX IF NOT EXISTS files_name ON files (name COLLATE NOCASE);
CREATE VIRTUAL TABLE IF NOT EXISTS words USING fts5 (
    name, inside, content='', contentless_delete=1, tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
CREATE TABLE IF NOT EXISTS items (
    id INTEGER PRIMARY KEY,
    app TEXT NOT NULL,
    item TEXT NOT NULL,
    title TEXT NOT NULL,
    detail TEXT,
    text TEXT,
    route TEXT NOT NULL,
    file TEXT,
    modified INTEGER NOT NULL,
    UNIQUE (app, item)
);
CREATE VIRTUAL TABLE IF NOT EXISTS item_words USING fts5 (
    title, text, content='', contentless_delete=1, tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
CREATE TABLE IF NOT EXISTS picks (
    query TEXT NOT NULL,
    key TEXT NOT NULL,
    times INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (query, key)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS settings (name TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
INSERT OR IGNORE INTO files (id, parent, name, stamp) VALUES (1, 0, '', 0);
";

const CLEAR_FILES: &str = "
DROP TABLE IF EXISTS words;
DROP TABLE IF EXISTS files;
DELETE FROM settings WHERE name = 'looked';
";

pub struct Search {
    dir: PathBuf,
    open: tokio::sync::Mutex<HashMap<String, Arc<Index>>>,
}

pub struct Index {
    pool: SqlitePool,
    checking: AtomicBool,
    checked: std::sync::Mutex<Option<Instant>>,
    writing: tokio::sync::Mutex<()>,
    /// Goes up when the files are cleared, so a check that's underway stops.
    cleared: AtomicU64,
    asking: AtomicBool,
}

/// Something chosen from the results for a query, so it can come first the next time.
#[derive(Debug, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Pick {
    pub query: String,
    pub key: String,
}

fn now() -> i64 {
    i64::try_from(crate::now()).unwrap_or(i64::MAX)
}

fn file_of(user: &str) -> String {
    let mut name = String::new();
    for byte in &Sha256::digest(user.as_bytes())[..16] {
        let _ = write!(name, "{byte:02x}");
    }
    name + ".db"
}

impl Search {
    pub fn new(data_dir: &Path) -> Self {
        Self { dir: data_dir.join("search"), open: Default::default() }
    }

    pub async fn of(&self, user: &str) -> Result<Arc<Index>> {
        let mut open = self.open.lock().await;
        if let Some(index) = open.get(user) {
            return Ok(index.clone());
        }
        crate::daemon::private_dir(&self.dir)?;
        let index = Arc::new(Index::open(&self.dir.join(file_of(user))).await?);
        open.insert(user.to_owned(), index.clone());
        Ok(index)
    }

    pub async fn forget(&self, user: &str) -> Result<()> {
        let mut open = self.open.lock().await;
        if let Some(index) = open.remove(user) {
            index.pool.close().await;
        }
        let file = self.dir.join(file_of(user));
        for end in ["", "-wal", "-shm"] {
            let mut path = file.clone().into_os_string();
            path.push(end);
            match tokio::fs::remove_file(path).await {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Removes what an app added for everyone.
    pub async fn forget_app(&self, app: &str) -> Result<()> {
        let mut entries = match tokio::fs::read_dir(&self.dir).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        let _open = self.open.lock().await;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().is_some_and(|end| end == "db") {
                let index = Index::open(&path).await?;
                index.forget_app(app).await?;
                index.pool.close().await;
            }
        }
        Ok(())
    }
}

/// Held while apps catch up on what they've added.
pub struct Asking(Arc<Index>);

impl Drop for Asking {
    fn drop(&mut self) {
        self.0.asking.store(false, Ordering::Release);
    }
}

struct Checking(Arc<Index>);

impl Drop for Checking {
    fn drop(&mut self) {
        *self.0.checked.lock().unwrap() = Some(Instant::now());
        self.0.checking.store(false, Ordering::Release);
    }
}

impl Index {
    async fn open(path: &Path) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new().max_connections(3).connect_with(options).await?;
        let format: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&pool).await?;
        sqlx::raw_sql(TABLES).execute(&pool).await?;
        if format != FORMAT {
            sqlx::raw_sql(CLEAR_FILES).execute(&pool).await?;
            sqlx::raw_sql(TABLES).execute(&pool).await?;
            sqlx::raw_sql("PRAGMA user_version = 1").execute(&pool).await?;
        }
        Ok(Self {
            pool,
            checking: Default::default(),
            checked: Default::default(),
            writing: Default::default(),
            cleared: Default::default(),
            asking: Default::default(),
        })
    }

    async fn setting(&self, name: &str) -> Result<Option<String>> {
        let found = sqlx::query_scalar("SELECT value FROM settings WHERE name = $1").bind(name);
        Ok(found.fetch_optional(&self.pool).await?)
    }

    async fn set(&self, name: &str, value: &str) -> Result<()> {
        sqlx::query("INSERT INTO settings (name, value) VALUES ($1, $2) ON CONFLICT (name) DO UPDATE SET value = $2")
            .bind(name)
            .bind(value)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn files_on(&self) -> Result<bool> {
        Ok(self.setting("files").await?.as_deref() != Some("off"))
    }

    pub async fn set_files(&self, on: bool) -> Result<()> {
        let _writing = self.writing.lock().await;
        self.set("files", if on { "on" } else { "off" }).await?;
        if !on {
            self.cleared.fetch_add(1, Ordering::AcqRel);
            sqlx::raw_sql(CLEAR_FILES).execute(&self.pool).await?;
            sqlx::raw_sql(TABLES).execute(&self.pool).await?;
            sqlx::raw_sql("VACUUM").execute(&self.pool).await?;
        }
        *self.checked.lock().unwrap() = None;
        Ok(())
    }

    /// Whether all the files have been looked through at least once.
    pub async fn ready(&self) -> Result<bool> {
        Ok(self.setting("looked").await?.is_some())
    }

    /// Catches up with what changed in the person's files, in the background.
    pub fn freshen(self: &Arc<Self>, files: Files) {
        if self.checked.lock().unwrap().is_some_and(|at| at.elapsed() < CHECK_AGAIN)
            || self.checking.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let checking = Checking(self.clone());
        tokio::spawn(async move {
            if let Err(error) = checking.0.check(&files).await {
                tracing::warn!(%error, "looking through files for search");
            }
        });
    }

    /// Most used first.
    pub async fn picks(&self) -> Result<Vec<Pick>> {
        let picks = sqlx::query_as("SELECT query, key FROM picks ORDER BY times DESC, at DESC");
        Ok(picks.fetch_all(&self.pool).await?)
    }

    pub async fn pick(&self, pick: Pick) -> Result<()> {
        let query: String = pick.query.trim().to_lowercase().chars().take(LONGEST_QUERY).collect();
        if query.is_empty() || pick.key.is_empty() || pick.key.len() > LONGEST_KEY {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO picks (query, key, times, at) VALUES ($1, $2, 1, $3) \
             ON CONFLICT (query, key) DO UPDATE SET times = times + 1, at = $3",
        )
        .bind(query)
        .bind(pick.key)
        .bind(now())
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "DELETE FROM picks WHERE (query, key) IN \
             (SELECT query, key FROM picks ORDER BY at DESC LIMIT -1 OFFSET $1)",
        )
        .bind(PICKS_KEPT)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn forget_picks(&self) -> Result<()> {
        sqlx::query("DELETE FROM picks").execute(&self.pool).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
