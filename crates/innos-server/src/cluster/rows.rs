use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, Column, Row as _, SqlitePool, TypeInfo, ValueRef, sqlite::SqliteRow};

use innos::{
    accounts::Accounts,
    error::{AppError, Result},
    store::Store,
};

pub use innos::store::{Cell, Touched};

pub const TABLES: [(&str, &str); 24] = [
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
];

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
        _ => &[],
    }
}

pub type Row = BTreeMap<String, Cell>;
pub type Rows = BTreeMap<String, BTreeMap<String, Row>>;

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

pub async fn matching(pool: &SqlitePool, touched: &Touched) -> Result<BTreeMap<String, Row>> {
    let key = primary(touched.table).ok_or_else(|| AppError::internal("unknown table"))?;
    let rows = if touched.column.is_empty() {
        sqlx::query(AssertSqlSafe(format!("SELECT * FROM {}", touched.table)))
            .fetch_all(pool)
            .await?
    } else {
        let sql = format!(
            "SELECT * FROM {} WHERE {} = $1",
            touched.table, touched.column
        );
        bind(sqlx::query(AssertSqlSafe(sql)), &touched.value)
            .fetch_all(pool)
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
                Ok((row.get(key).map(key_of).unwrap_or_default(), row))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        all.insert(table.to_owned(), rows);
    }
    Ok(all)
}

pub fn diff(touched: &Touched, local: BTreeMap<String, Row>, shared: &Rows) -> Vec<Change> {
    let mut changes: Vec<Change> = Vec::new();
    let known = shared.get(touched.table);
    if let Some(known) = known {
        for (key, row) in known {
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
        if known.and_then(|known| known.get(&key)) != Some(&row) {
            changes.push(Change {
                table: touched.table.to_owned(),
                key,
                row: Some(row),
            });
        }
    }
    changes
}

pub fn everything_as_changes(all: Rows) -> Vec<Change> {
    all.into_iter()
        .flat_map(|(table, rows)| {
            rows.into_iter().map(move |(key, row)| Change {
                table: table.clone(),
                key,
                row: Some(row),
            })
        })
        .collect()
}

pub fn apply_to(rows: &mut Rows, changes: &[Change]) {
    for change in changes {
        let table = rows.entry(change.table.clone()).or_default();
        match &change.row {
            Some(row) => {
                table.insert(change.key.clone(), row.clone());
            }
            None => {
                table.remove(&change.key);
            }
        }
    }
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
        let mut tx = self.pool.begin().await?;
        let mut before = Vec::with_capacity(changes.len());
        for change in changes {
            before.push(previous_account(&mut tx, change).await?);
            write(&mut tx, change).await?;
        }
        tx.commit().await?;
        for (change, before) in changes.iter().zip(before) {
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
            let wanted = Some(wanted);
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
                        row: Some(row.clone()),
                    });
                }
            }
        }
        self.apply(&changes).await
    }

    pub async fn clear(&self) -> Result<()> {
        let empty = TABLES
            .iter()
            .map(|(table, _)| ((*table).to_owned(), BTreeMap::new()))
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
