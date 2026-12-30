use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, Column, Row as _, SqlitePool, TypeInfo, ValueRef, sqlite::SqliteRow};

use innos::{
    accounts::Accounts,
    error::{AppError, Result},
    store::Store,
};

pub use innos::store::{Cell, Touched};

use crate::deploy::reading::{ORG_ROLES, ROLES};

// A server that doesn't know a table or column stops following the cluster. Don't add columns to these, and add new
// tables to `LATER` as well.
pub const TABLES: [(&str, &str); 28] = [
    ("link", "id"),
    ("users", "id"),
    ("members", "email"),
    ("home_layouts", "user_id"),
    ("windows", "user_id"),
    ("looks", "user_id"),
    ("file_passwords", "id"),
    ("backup_schedule", "id"),
    ("dev_tokens", "id"),
    ("visits", "token_hash"),
    ("vaults", "id"),
    ("vault_holders", "id"),
    ("vault_keys", "id"),
    ("secrets", "id"),
    ("vault_cloud", "id"),
    ("named_vaults", "name"),
    ("keyrings", "user_id"),
    ("locked_vaults", "id"),
    ("locked_keys", "id"),
    ("locked_items", "id"),
    ("update_schedule", "id"),
    ("backup_service_policies", "service"),
    ("backup_target", "id"),
    ("alert_settings", "id"),
    ("roles", "name"),
    ("grants", "id"),
    ("org_roles", "id"),
    ("org_people", "account_id"),
];

/// Tables that are only shared once every server has a feature.
const LATER: [(&str, &str); 4] = [
    ("roles", ROLES),
    ("grants", ROLES),
    ("org_roles", ORG_ROLES),
    ("org_people", ORG_ROLES),
];

pub fn feature_for(table: &str) -> Option<&'static str> {
    LATER
        .iter()
        .find(|(name, _)| *name == table)
        .map(|(_, feature)| *feature)
}

/// The API areas whose views read `table`.
pub fn areas(table: &str) -> &'static [&'static str] {
    match table {
        "link" => &["cloud", "remote", "account", "people"],
        "users" | "members" => &["people", "account"],
        "home_layouts" => &["home"],
        "windows" => &["windows"],
        "looks" => &["look"],
        "file_passwords" => &["files"],
        "backup_schedule" | "backup_service_policies" | "backup_target" => &["backups", "services"],
        "dev_tokens" => &["dev"],
        "vaults" | "vault_holders" | "vault_keys" | "secrets" | "vault_cloud" | "named_vaults" => {
            &["secrets", "vaults"]
        }
        "keyrings" | "locked_vaults" | "locked_keys" | "locked_items" => &["keyring", "locked"],
        "update_schedule" => &["update", "system"],
        "alert_settings" => &["alerts"],
        "roles" | "grants" | "org_roles" | "org_people" => {
            &["people", "roles", "deploy", "services"]
        }
        _ => &[],
    }
}

pub type Row = BTreeMap<String, Cell>;
pub type Table = BTreeMap<String, Arc<Row>>;
pub type Rows = BTreeMap<String, Arc<Table>>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub table: String,
    pub key: String,
    pub row: Option<Row>,
}

fn primary(table: &str) -> Option<&'static str> {
    TABLES
        .iter()
        .find(|(name, _)| *name == table)
        .map(|(_, key)| *key)
}

pub fn touch_everything(store: &Store) {
    for (table, _) in TABLES {
        store.touched_all(table);
    }
}

pub fn key_of(cell: &Cell) -> String {
    serde_json::to_string(cell).expect("cells serialize")
}

fn cell(row: &SqliteRow, index: usize) -> Result<Cell> {
    let raw = row.try_get_raw(index).map_err(AppError::internal)?;
    if raw.is_null() {
        return Ok(Cell::Null);
    }
    let kind = raw.type_info().name().to_ascii_uppercase();
    Ok(match kind.as_str() {
        "INTEGER" | "BOOLEAN" => Cell::Int(row.try_get(index).map_err(AppError::internal)?),
        "REAL" => Cell::Real(row.try_get(index).map_err(AppError::internal)?),
        "BLOB" => Cell::Blob(row.try_get(index).map_err(AppError::internal)?),
        _ => Cell::Text(row.try_get(index).map_err(AppError::internal)?),
    })
}

fn to_row(row: &SqliteRow) -> Result<Row> {
    (0..row.columns().len())
        .map(|i| Ok((row.columns()[i].name().to_owned(), cell(row, i)?)))
        .collect()
}

fn bind<'q>(
    query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
    cell: &'q Cell,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments> {
    match cell {
        Cell::Null => query.bind(None::<String>),
        Cell::Int(n) => query.bind(*n),
        Cell::Real(n) => query.bind(*n),
        Cell::Text(text) => query.bind(text.as_str()),
        Cell::Blob(bytes) => query.bind(bytes.as_slice()),
    }
}

fn safe(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_')
}

pub async fn matching(
    db: impl sqlx::SqliteExecutor<'_>,
    touched: &Touched,
) -> Result<BTreeMap<String, Row>> {
    let key = primary(touched.table).ok_or_else(|| AppError::internal("unknown table"))?;
    let rows = if touched.column.is_empty() {
        sqlx::query(AssertSqlSafe(format!("SELECT * FROM {}", touched.table)))
            .fetch_all(db)
            .await?
    } else {
        let sql = format!(
            "SELECT * FROM {} WHERE {} = $1",
            touched.table, touched.column
        );
        bind(sqlx::query(AssertSqlSafe(sql)), &touched.value)
            .fetch_all(db)
            .await?
    };
    rows.iter()
        .map(|row| {
            let row = to_row(row)?;
            let id = row.get(key).map(key_of).unwrap_or_default();
            Ok((id, row))
        })
        .collect()
}

pub async fn everything(pool: &SqlitePool) -> Result<Rows> {
    let mut all = Rows::new();
    for (table, key) in TABLES {
        let rows = sqlx::query(AssertSqlSafe(format!("SELECT * FROM {table}")))
            .fetch_all(pool)
            .await?;
        let rows = rows
            .iter()
            .map(|row| {
                let row = to_row(row)?;
                Ok((row.get(key).map(key_of).unwrap_or_default(), Arc::new(row)))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        all.insert(table.to_owned(), Arc::new(rows));
    }
    Ok(all)
}

pub fn diff(touched: &Touched, local: BTreeMap<String, Row>, shared: &Rows) -> Vec<Change> {
    let mut changes: Vec<Change> = Vec::new();
    let known = shared.get(touched.table);
    if let Some(known) = known {
        for (key, row) in known.iter() {
            let in_scope =
                touched.column.is_empty() || row.get(touched.column) == Some(&touched.value);
            if in_scope && !local.contains_key(key) {
                changes.push(Change {
                    table: touched.table.to_owned(),
                    key: key.clone(),
                    row: None,
                });
            }
        }
    }
    for (key, row) in local {
        if known.and_then(|known| known.get(&key)).map(|row| &**row) != Some(&row) {
            changes.push(Change {
                table: touched.table.to_owned(),
                key,
                row: Some(row),
            });
        }
    }
    changes
}

/// A local row that differs from the cluster's, with what it held.
#[derive(Debug, Clone, PartialEq)]
pub struct Drift {
    pub change: Change,
    pub held: Option<Row>,
}

/// `changes`, with what the cluster held before them.
pub fn over(rows: &Rows, changes: &[Change]) -> Vec<Drift> {
    let held = |change: &Change| rows.get(&change.table)?.get(&change.key).map(|row| Row::clone(row));
    let known = changes.iter().filter(|change| primary(&change.table).is_some());
    known.map(|change| Drift { held: held(change), change: change.clone() }).collect()
}

fn agrees(shared: Option<&Row>, local: Option<&Row>) -> bool {
    match (shared, local) {
        (Some(shared), Some(local)) => same(shared, local),
        (None, None) => true,
        _ => false,
    }
}

fn same(shared: &Row, local: &Row) -> bool {
    shared
        .iter()
        .all(|(column, cell)| local.get(column) == Some(cell))
}

pub fn drift(shared: &Rows, local: &Rows) -> Vec<Drift> {
    let mut found = Vec::new();
    for (table, rows) in shared {
        let Some(mine) = local.get(table) else {
            continue;
        };
        let mut add = |key: &String, row: Option<&Arc<Row>>, held: Option<&Arc<Row>>| {
            found.push(Drift {
                change: Change {
                    table: table.clone(),
                    key: key.clone(),
                    row: row.map(|row| Row::clone(row)),
                },
                held: held.map(|row| Row::clone(row)),
            });
        };
        for (key, row) in rows.iter() {
            let held = mine.get(key);
            if !held.is_some_and(|held| same(row, held)) {
                add(key, Some(row), held);
            }
        }
        for (key, held) in mine.iter().filter(|(key, _)| !rows.contains_key(*key)) {
            add(key, None, Some(held));
        }
    }
    found
}

pub fn everything_as_changes(all: Rows) -> Vec<Change> {
    all.into_iter()
        .flat_map(|(table, rows)| {
            Arc::unwrap_or_clone(rows)
                .into_iter()
                .map(move |(key, row)| Change {
                    table: table.clone(),
                    key,
                    row: Some(Arc::unwrap_or_clone(row)),
                })
        })
        .collect()
}

pub fn apply_to(rows: &mut Rows, changes: &[Change]) {
    for change in changes {
        let table = Arc::make_mut(rows.entry(change.table.clone()).or_default());
        match &change.row {
            Some(row) => {
                table.insert(change.key.clone(), Arc::new(row.clone()));
            }
            None => {
                table.remove(&change.key);
            }
        }
    }
}

/// Whether something `changes` adds is already there, or someone it adds a vault for has one.
pub fn taken(rows: &Rows, changes: &[Change]) -> bool {
    let place = |row: &Row| (row.get("kind").cloned(), row.get("owner").cloned());
    changes.iter().any(|change| {
        let Some(known) = rows.get(&change.table) else {
            return false;
        };
        known.contains_key(&change.key)
            || (change.table == "vaults"
                && change
                    .row
                    .as_ref()
                    .is_some_and(|new| known.values().any(|row| place(row) == place(new))))
    })
}

/// Removals of the secrets whose names `changes` gives to others.
pub fn replaced(rows: &Rows, changes: &[Change]) -> Vec<Change> {
    fn name(row: &Row) -> Option<(&str, &[u8])> {
        match (row.get("vault_id")?, row.get("lookup")?) {
            (Cell::Text(vault), Cell::Blob(lookup)) => Some((vault, lookup)),
            _ => None,
        }
    }
    let mut latest = HashMap::new();
    let mut changed = HashSet::new();
    let mut lost: Vec<&String> = Vec::new();
    for change in changes.iter().filter(|change| change.table == "secrets") {
        changed.insert(&change.key);
        if let Some(name) = change.row.as_ref().and_then(name) {
            lost.extend(
                latest
                    .insert(name, &change.key)
                    .filter(|key| *key != &change.key),
            );
        }
    }
    if let Some(known) = rows.get("secrets").filter(|_| !latest.is_empty()) {
        lost.extend(known.iter().filter_map(|(key, row)| {
            let named = name(row).is_some_and(|name| latest.contains_key(&name));
            (named && !changed.contains(key)).then_some(key)
        }));
    }
    lost.into_iter()
        .map(|key| Change {
            table: "secrets".into(),
            key: key.clone(),
            row: None,
        })
        .collect()
}

#[derive(Clone)]
pub struct Mirror {
    pub pool: SqlitePool,
    pub accounts: Option<Accounts>,
    pub generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl Mirror {
    pub fn now(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Mirror {
    pub async fn apply(&self, changes: &[Change]) -> Result<()> {
        let changes: Vec<&Change> = changes
            .iter()
            .filter(|change| {
                let known = primary(&change.table).is_some();
                if !known {
                    tracing::warn!(table = change.table, "a newer server shared something this one doesn't know");
                }
                known
            })
            .collect();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut before = Vec::with_capacity(changes.len());
        for change in &changes {
            before.push(previous_account(&mut tx, change).await?);
            write(&mut tx, change).await?;
        }
        tx.commit().await?;
        for (change, before) in changes.into_iter().zip(before) {
            self.ensure_account(change, before.as_deref()).await;
        }
        Ok(())
    }

    pub async fn reset(&self, rows: &Rows) -> Result<()> {
        let local = everything(&self.pool).await?;
        let mut changes = Vec::new();
        for (table, _) in TABLES {
            let Some(wanted) = rows.get(table) else {
                continue;
            };
            let wanted = Some(&**wanted);
            for key in local.get(table).into_iter().flat_map(|rows| rows.keys()) {
                if wanted.is_none_or(|wanted| !wanted.contains_key(key)) {
                    changes.push(Change {
                        table: table.to_owned(),
                        key: key.clone(),
                        row: None,
                    });
                }
            }
            for (key, row) in wanted.into_iter().flatten() {
                if local.get(table).and_then(|rows| rows.get(key)) != Some(row) {
                    changes.push(Change {
                        table: table.to_owned(),
                        key: key.clone(),
                        row: Some(Row::clone(row)),
                    });
                }
            }
        }
        self.apply(&changes).await
    }

    /// Puts right the rows that still hold what they did when `drift` was found. Any other was changed here since.
    pub async fn mend(&self, drift: Vec<Drift>) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut done = Vec::with_capacity(drift.len());
        for Drift { change, held } in drift {
            let now = one(&mut tx, &change).await?;
            if !agrees(held.as_ref(), now.as_ref()) && !agrees(change.row.as_ref(), now.as_ref()) {
                continue;
            }
            let before = previous_account(&mut tx, &change).await?;
            write(&mut tx, &change).await?;
            done.push((change, before));
        }
        tx.commit().await?;
        for (change, before) in done {
            self.ensure_account(&change, before.as_deref()).await;
        }
        Ok(())
    }

    pub async fn clear(&self) -> Result<()> {
        let empty = TABLES
            .iter()
            .map(|(table, _)| ((*table).to_owned(), Arc::default()))
            .collect();
        self.reset(&empty).await
    }

    async fn ensure_account(&self, change: &Change, before: Option<&str>) {
        let (Some(accounts), Some(row)) = (&self.accounts, &change.row) else {
            return;
        };
        let column = match change.table.as_str() {
            "users" => "username",
            "members" => "linux_user",
            _ => return,
        };
        let Some(Cell::Text(name)) = row.get(column) else {
            return;
        };
        if accounts.find(name).is_some() {
            return;
        }
        if let Some(old) = before.filter(|old| *old != name && accounts.find(old).is_some()) {
            match accounts.rename(old, name).await {
                Ok(()) => return,
                Err(error) => {
                    tracing::warn!(%error, old, name, "renaming a cluster person's account")
                }
            }
        }
        if let Err(error) = accounts.create(name, name, None).await {
            tracing::warn!(%error, name, "making the account for a cluster person");
        }
    }
}

async fn one(tx: &mut sqlx::SqliteConnection, change: &Change) -> Result<Option<Row>> {
    let key = primary(&change.table).ok_or_else(|| AppError::internal("unknown table"))?;
    let id: Cell = serde_json::from_str(&change.key).map_err(AppError::internal)?;
    let sql = format!("SELECT * FROM {} WHERE {key} = $1", change.table);
    bind(sqlx::query(AssertSqlSafe(sql)), &id)
        .fetch_optional(&mut *tx)
        .await?
        .as_ref()
        .map(to_row)
        .transpose()
}

async fn previous_account(
    tx: &mut sqlx::SqliteConnection,
    change: &Change,
) -> Result<Option<String>> {
    if change.table != "members" || change.row.is_none() {
        return Ok(None);
    }
    let Some(key) = primary("members") else {
        return Ok(None);
    };
    let id: Cell = serde_json::from_str(&change.key).map_err(AppError::internal)?;
    let sql = format!("SELECT linux_user FROM members WHERE {key} = $1");
    Ok(bind(sqlx::query(AssertSqlSafe(sql)), &id)
        .fetch_optional(&mut *tx)
        .await?
        .map(|row| row.get::<String, _>(0)))
}

async fn write(tx: &mut sqlx::SqliteConnection, change: &Change) -> Result<()> {
    let key = primary(&change.table).ok_or_else(|| AppError::internal("unknown table"))?;
    let table = change.table.as_str();
    let Some(row) = &change.row else {
        let id: Cell = serde_json::from_str(&change.key).map_err(AppError::internal)?;
        let sql = format!("DELETE FROM {table} WHERE {key} = $1");
        bind(sqlx::query(AssertSqlSafe(sql)), &id)
            .execute(&mut *tx)
            .await?;
        return Ok(());
    };
    if !row.keys().all(|column| safe(column)) || !row.contains_key(key) {
        return Err(AppError::internal("unexpected row"));
    }
    let columns: Vec<&String> = row.keys().collect();
    let names = columns
        .iter()
        .map(|c| c.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let slots = (1..=columns.len())
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let updates = columns
        .iter()
        .filter(|c| c.as_str() != key)
        .map(|c| format!("{c} = excluded.{c}"))
        .collect::<Vec<_>>();
    let conflict = if updates.is_empty() {
        "DO NOTHING".to_owned()
    } else {
        format!("DO UPDATE SET {}", updates.join(", "))
    };
    let sql =
        format!("INSERT INTO {table} ({names}) VALUES ({slots}) ON CONFLICT ({key}) {conflict}");
    let mut query = sqlx::query(AssertSqlSafe(sql));
    for column in &columns {
        query = bind(query, &row[*column]);
    }
    query.execute(&mut *tx).await?;
    Ok(())
}
