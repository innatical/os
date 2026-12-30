use std::{
    collections::BTreeMap,
    fmt::Debug,
    io::{self, Cursor},
    ops::{Bound, RangeBounds},
    path::Path,
    sync::Arc,
    time::Duration,
};

use futures_util::{Stream, TryStreamExt};
use openraft::{
    EntryPayload, LogState, OptionalSend, RaftLogReader, RaftSnapshotBuilder,
    entry::RaftEntry,
    storage::{EntryResponder, IOFlushed, RaftLogStorage, RaftStateMachine},
    type_config::alias::{LogIdOf, SnapshotMetaOf, SnapshotOf, StoredMembershipOf, VoteOf},
};
use serde::{Serialize, de::DeserializeOwned};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use tokio::sync::{Mutex, watch};

use super::{Command, Entry, Reply, Shared, Types, rows::Mirror};
use crate::events::{self, Owners};

fn names(membership: &StoredMembershipOf<Types>) -> BTreeMap<u64, String> {
    let nodes = membership.membership().nodes();
    nodes.map(|(id, member)| (*id, member.name.clone())).collect()
}

fn io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

pub async fn open(path: &Path) -> Result<SqlitePool, sqlx::Error> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Full)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await?;
    for sql in [
        "CREATE TABLE IF NOT EXISTS raft_log (idx INTEGER PRIMARY KEY, entry TEXT NOT NULL) STRICT",
        "CREATE TABLE IF NOT EXISTS raft_meta (name TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT",
        "CREATE TABLE IF NOT EXISTS raft_snapshot (id INTEGER PRIMARY KEY CHECK (id = 1), meta TEXT NOT NULL, data BLOB NOT NULL) STRICT",
        events::TABLES[0],
        events::TABLES[1],
    ] {
        sqlx::query(sql).execute(&pool).await?;
    }
    Ok(pool)
}

async fn read_meta<T: DeserializeOwned>(pool: &SqlitePool, name: &str) -> io::Result<Option<T>> {
    let value: Option<String> = sqlx::query_scalar("SELECT value FROM raft_meta WHERE name = $1")
        .bind(name)
        .fetch_optional(pool)
        .await
        .map_err(io_error)?;
    value
        .map(|v| serde_json::from_str(&v).map_err(io_error))
        .transpose()
}

async fn write_meta<T: Serialize>(pool: &SqlitePool, name: &str, value: &T) -> io::Result<()> {
    let value = serde_json::to_string(value).map_err(io_error)?;
    sqlx::query(
        "INSERT INTO raft_meta (name, value) VALUES ($1, $2)
         ON CONFLICT (name) DO UPDATE SET value = $2",
    )
    .bind(name)
    .bind(value)
    .execute(pool)
    .await
    .map_err(io_error)?;
    Ok(())
}

fn bounds(range: &impl RangeBounds<u64>) -> (i64, i64) {
    let start = match range.start_bound() {
        Bound::Included(&n) => n as i64,
        Bound::Excluded(&n) => n as i64 + 1,
        Bound::Unbounded => 0,
    };
    let end = match range.end_bound() {
        Bound::Included(&n) => n as i64,
        Bound::Excluded(&n) => n as i64 - 1,
        Bound::Unbounded => i64::MAX,
    };
    (start, end)
}

#[derive(Clone)]
pub struct LogStore {
    pool: SqlitePool,
}

impl LogStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

impl RaftLogReader<Types> for LogStore {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> io::Result<Vec<Entry>> {
        let (start, end) = bounds(&range);
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT entry FROM raft_log WHERE idx >= $1 AND idx <= $2 ORDER BY idx",
        )
        .bind(start)
        .bind(end)
        .fetch_all(&self.pool)
        .await
        .map_err(io_error)?;
        rows.iter()
            .map(|row| serde_json::from_str(row).map_err(io_error))
            .collect()
    }

    async fn read_vote(&mut self) -> io::Result<Option<VoteOf<Types>>> {
        read_meta(&self.pool, "vote").await
    }
}

impl RaftLogStorage<Types> for LogStore {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> io::Result<LogState<Types>> {
        let purged: Option<LogIdOf<Types>> = read_meta(&self.pool, "purged").await?;
        let last: Option<String> =
            sqlx::query_scalar("SELECT entry FROM raft_log ORDER BY idx DESC LIMIT 1")
                .fetch_optional(&self.pool)
                .await
                .map_err(io_error)?;
        let last = match last {
            Some(row) => Some(
                serde_json::from_str::<Entry>(&row)
                    .map_err(io_error)?
                    .log_id(),
            ),
            None => purged,
        };
        Ok(LogState {
            last_purged_log_id: purged,
            last_log_id: last,
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<Types>) -> io::Result<()> {
        write_meta(&self.pool, "vote", vote).await
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<Types>>) -> io::Result<()> {
        write_meta(&self.pool, "committed", &committed).await
    }

    async fn read_committed(&mut self) -> io::Result<Option<LogIdOf<Types>>> {
        Ok(read_meta::<Option<LogIdOf<Types>>>(&self.pool, "committed")
            .await?
            .flatten())
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<Types>) -> io::Result<()>
    where
        I: IntoIterator<Item = Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let rows = entries
            .into_iter()
            .map(|entry| {
                Ok((
                    entry.index() as i64,
                    serde_json::to_string(&entry).map_err(io_error)?,
                ))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mut tx = self.pool.begin().await.map_err(io_error)?;
        for (idx, entry) in rows {
            sqlx::query("INSERT OR REPLACE INTO raft_log (idx, entry) VALUES ($1, $2)")
                .bind(idx)
                .bind(entry)
                .execute(&mut *tx)
                .await
                .map_err(io_error)?;
        }
        tx.commit().await.map_err(io_error)?;
        callback.io_completed(Ok(()));
        Ok(())
    }

    async fn truncate_after(&mut self, last: Option<LogIdOf<Types>>) -> io::Result<()> {
        let after = last.map_or(-1, |id| id.index() as i64);
        sqlx::query("DELETE FROM raft_log WHERE idx > $1")
            .bind(after)
            .execute(&self.pool)
            .await
            .map_err(io_error)?;
        Ok(())
    }

    async fn purge(&mut self, log_id: LogIdOf<Types>) -> io::Result<()> {
        write_meta(&self.pool, "purged", &log_id).await?;
        sqlx::query("DELETE FROM raft_log WHERE idx <= $1")
            .bind(log_id.index() as i64)
            .execute(&self.pool)
            .await
            .map_err(io_error)?;
        Ok(())
    }
}

struct Saved {
    meta: SnapshotMetaOf<Types>,
    data: Vec<u8>,
}

impl Saved {
    async fn read(pool: &SqlitePool) -> io::Result<Option<Self>> {
        let row: Option<(String, Vec<u8>)> =
            sqlx::query_as("SELECT meta, data FROM raft_snapshot WHERE id = 1")
                .fetch_optional(pool)
                .await
                .map_err(io_error)?;
        row.map(|(meta, data)| {
            let meta = serde_json::from_str(&meta).map_err(io_error)?;
            Ok(Self { meta, data })
        })
        .transpose()
    }

    async fn write(&self, pool: &SqlitePool) -> io::Result<()> {
        sqlx::query("INSERT OR REPLACE INTO raft_snapshot (id, meta, data) VALUES (1, $1, $2)")
            .bind(serde_json::to_string(&self.meta).map_err(io_error)?)
            .bind(&self.data)
            .execute(pool)
            .await
            .map_err(io_error)?;
        Ok(())
    }
}

impl From<Saved> for SnapshotOf<Types, Cursor<Vec<u8>>> {
    fn from(saved: Saved) -> Self {
        Self {
            meta: saved.meta,
            snapshot: Cursor::new(saved.data),
        }
    }
}

struct Inner {
    applied: Option<LogIdOf<Types>>,
    membership: StoredMembershipOf<Types>,
    shared: Shared,
    owners: Owners,
}

#[derive(Clone)]
pub struct StateMachine {
    pool: SqlitePool,
    mirror: Option<Mirror>,
    me: u64,
    inner: Arc<Mutex<Inner>>,
    changed: Arc<watch::Sender<Shared>>,
    leases: Arc<super::lease::LeaseBook>,
}

impl StateMachine {
    pub async fn load(
        pool: SqlitePool,
        mirror: Option<Mirror>,
        me: u64,
        leases: Arc<super::lease::LeaseBook>,
    ) -> io::Result<Self> {
        let saved = Saved::read(&pool).await?;
        if saved.is_none()
            && read_meta::<LogIdOf<Types>>(&pool, "purged")
                .await?
                .is_some()
        {
            return Err(io::Error::other("the cluster's snapshot is missing"));
        }
        let mut inner = Inner {
            applied: None,
            membership: StoredMembershipOf::<Types>::default(),
            shared: Shared::default(),
            owners: Owners::default(),
        };
        if let Some(saved) = saved {
            inner.applied = saved.meta.last_log_id;
            inner.membership = saved.meta.last_membership;
            inner.shared = serde_json::from_slice(&saved.data).map_err(io_error)?;
        }
        let changed = Arc::new(watch::channel(inner.shared.clone()).0);
        Ok(Self {
            pool,
            mirror,
            me,
            inner: Arc::new(Mutex::new(inner)),
            changed,
            leases,
        })
    }

    pub fn shared(&self) -> watch::Receiver<Shared> {
        self.changed.subscribe()
    }
}

impl RaftSnapshotBuilder<Types> for StateMachine {
    type SnapshotData = Cursor<Vec<u8>>;

    async fn build_snapshot(&mut self) -> io::Result<SnapshotOf<Types, Cursor<Vec<u8>>>> {
        let inner = self.inner.lock().await;
        let data = serde_json::to_vec(&inner.shared).map_err(io_error)?;
        let meta = SnapshotMetaOf::<Types> {
            last_log_id: inner.applied,
            last_membership: inner.membership.clone(),
        };
        let saved = Saved { meta, data };
        saved.write(&self.pool).await?;
        Ok(saved.into())
    }
}

impl RaftStateMachine<Types> for StateMachine {
    type SnapshotData = Cursor<Vec<u8>>;
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> io::Result<(Option<LogIdOf<Types>>, StoredMembershipOf<Types>)> {
        let inner = self.inner.lock().await;
        Ok((inner.applied, inner.membership.clone()))
    }

    async fn apply<S>(&mut self, mut entries: S) -> io::Result<()>
    where
        S: Stream<Item = io::Result<EntryResponder<Types>>> + Unpin + OptionalSend,
    {
        let mut inner = self.inner.lock().await;
        let mut answered = Vec::new();
        let mut touched = false;
        let mut happened = Vec::new();
        while let Some((entry, responder)) = entries.try_next().await? {
            inner.applied = Some(entry.log_id);
            match &entry.payload {
                EntryPayload::Blank => touched = true,
                EntryPayload::Normal(Command::Lease { service, server }) => {
                    let writing = inner
                        .shared
                        .deploy
                        .writers
                        .get(service)
                        .is_some_and(|writer| writer.server == *server);
                    if writing {
                        self.leases.renewed(service, entry.log_id.index);
                    }
                }
                EntryPayload::Normal(command) => {
                    touched = true;
                    if let Command::Deploy(super::deploy::DeployChange::Writer {
                        service, ..
                    }) = command
                    {
                        self.leases.writer_changed(service);
                    }
                    let seeded: Vec<String> = match command {
                        Command::Seed(tables) | Command::SeedFrom { tables, .. } => tables
                            .keys()
                            .filter(|table| !inner.shared.rows.contains_key(*table))
                            .cloned()
                            .collect(),
                        _ => Vec::new(),
                    };
                    if matches!(command, Command::Deploy(_) | Command::Noted(_)) {
                        let Inner { shared, membership, owners, .. } = &mut *inner;
                        let name = |id: u64| {
                            let member = membership.membership().get_node(&id);
                            member.map_or_else(|| format!("server {id}"), |member| member.name.clone())
                        };
                        let notes = events::of(&shared.deploy, command, owners, &name);
                        happened.extend(events::numbered(entry.log_id.index, notes));
                    }
                    let own = match command {
                        Command::RowsFrom { changes, node, .. } if *node == self.me => {
                            Some(super::rows::over(&inner.shared.rows, changes))
                        }
                        _ => None,
                    };
                    let replaced = inner.shared.apply(command);
                    innos::changes::emit(&command.areas());
                    let own_seed =
                        matches!(command, Command::SeedFrom { node, .. } if *node == self.me);
                    if let (
                        Command::Seed(tables) | Command::SeedFrom { tables, .. },
                        Some(mirror),
                        false,
                    ) = (command, &self.mirror, own_seed)
                    {
                        let fresh: super::rows::Rows = tables
                            .iter()
                            .filter(|(table, _)| seeded.contains(table))
                            .map(|(table, rows)| (table.clone(), rows.clone()))
                            .collect();
                        mirror
                            .apply(&super::rows::everything_as_changes(fresh))
                            .await
                            .map_err(io_error)?;
                    }
                    match (command, &self.mirror) {
                        (Command::Rows(changes), Some(mirror)) => {
                            let replaced = replaced.unwrap_or_default();
                            mirror
                                .apply(&[changes.as_slice(), &replaced].concat())
                                .await
                                .map_err(io_error)?;
                        }
                        (Command::AddFirst(changes), Some(mirror)) if replaced.is_some() => {
                            mirror.apply(changes).await.map_err(io_error)?;
                        }
                        (
                            Command::RowsFrom {
                                changes,
                                generation,
                                ..
                            },
                            Some(mirror),
                        ) => {
                            let replaced = replaced.unwrap_or_default();
                            match own {
                                Some(_) if mirror.now() > *generation => {}
                                Some(own) => {
                                    mirror.mend(own).await.map_err(io_error)?;
                                    mirror.apply(&replaced).await.map_err(io_error)?;
                                }
                                None => {
                                    mirror
                                        .apply(&[changes.as_slice(), &replaced].concat())
                                        .await
                                        .map_err(io_error)?;
                                }
                            }
                        }
                        (Command::Restore(shared), Some(mirror)) => {
                            mirror.reset(&shared.rows).await.map_err(io_error)?;
                        }
                        _ => {}
                    }
                }
                EntryPayload::Membership(membership) => {
                    touched = true;
                    let before = names(&inner.membership);
                    inner.membership =
                        StoredMembershipOf::<Types>::new(Some(entry.log_id), membership.clone());
                    let notes = events::members_changed(&before, &names(&inner.membership));
                    happened.extend(events::numbered(entry.log_id.index, notes));
                }
            }
            answered.extend(responder);
        }
        if let Err(error) = events::keep(&self.pool, &happened).await {
            tracing::warn!(%error, "keeping what happened in the cluster");
        }
        if touched {
            self.changed.send_replace(inner.shared.clone());
        }
        for responder in answered {
            responder.send(Reply::default());
        }
        Ok(())
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<Types>,
        snapshot: Cursor<Vec<u8>>,
    ) -> io::Result<()> {
        self.leases.restored();
        let data = snapshot.into_inner();
        let shared: Shared = serde_json::from_slice(&data).map_err(io_error)?;
        let saved = Saved {
            meta: meta.clone(),
            data,
        };
        saved.write(&self.pool).await?;
        if let Some(last) = &meta.last_log_id
            && let Err(error) = events::skip_to(&self.pool, last.index).await
        {
            tracing::warn!(%error, "starting the cluster's events over");
        }
        let mut inner = self.inner.lock().await;
        inner.applied = meta.last_log_id;
        inner.membership = meta.last_membership.clone();
        if let Some(mirror) = &self.mirror {
            mirror.reset(&shared.rows).await.map_err(io_error)?;
        }
        inner.shared = shared;
        self.changed.send_replace(inner.shared.clone());
        Ok(())
    }

    async fn get_current_snapshot(
        &mut self,
    ) -> io::Result<Option<SnapshotOf<Types, Cursor<Vec<u8>>>>> {
        Ok(Saved::read(&self.pool).await?.map(Into::into))
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::{super::rows::Cell, *};

    async fn load(pool: &SqlitePool) -> io::Result<StateMachine> {
        StateMachine::load(pool.clone(), None, 1, Arc::default()).await
    }

    #[tokio::test]
    async fn a_snapshot_is_whole_after_a_restart() {
        let dir = std::env::temp_dir().join(format!("innos-snapshot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pool = open(&dir.join("cluster.db")).await.unwrap();
        let row = [("sealed".to_owned(), Cell::Blob((0..=255).collect()))];
        let table = [("one".to_owned(), Arc::new(row.into_iter().collect()))];

        let mut first = load(&pool).await.unwrap();
        assert!(first.get_current_snapshot().await.unwrap().is_none());
        first.inner.lock().await.shared.rows =
            [("vaults".to_owned(), Arc::new(table.into_iter().collect()))]
                .into_iter()
                .collect();
        let built = first.build_snapshot().await.unwrap();

        let mut again = load(&pool).await.unwrap();
        assert_eq!(
            again.shared().borrow().rows,
            first.inner.lock().await.shared.rows
        );
        let kept = again.get_current_snapshot().await.unwrap().unwrap();
        assert_eq!(kept.meta, built.meta);
        assert_eq!(kept.snapshot.get_ref(), built.snapshot.get_ref());

        let purged = LogIdOf::<Types>::new(VoteOf::<Types>::new(1, 1).leader_id, 5);
        write_meta(&pool, "purged", &purged).await.unwrap();
        assert!(load(&pool).await.is_ok());
        sqlx::query("DELETE FROM raft_snapshot")
            .execute(&pool)
            .await
            .unwrap();
        assert!(load(&pool).await.is_err(), "rows would be wiped");

        pool.close().await;
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
