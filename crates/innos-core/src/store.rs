use std::{path::Path, pin::Pin, time::Duration};

use serde::{Deserialize, Serialize};
use sqlx::{
    Sqlite, SqlitePool, Transaction,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use uuid::Uuid;

use crate::error::Result;

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct User {
    pub id: String,
    pub username: String,
    pub role: String,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct SignedInDevice {
    pub id: String,
    pub device: Option<String>,
    pub created_at: Option<i64>,
    pub seen_at: Option<i64>,
    pub current: bool,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Local {
    pub id: String,
    pub username: String,
    pub role: String,
    pub created_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(rename_all = "lowercase")]
pub enum Mode {
    Setup,
    Local,
    Cloud,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct CloudAccount {
    #[serde(skip)]
    pub id: String,
    pub name: String,
    pub email: String,
    pub picture: Option<String>,
    pub signed_in_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    #[serde(with = "encoded")]
    Blob(Vec<u8>),
}

mod encoded {
    use base64::{Engine, display::Base64Display, prelude::BASE64_STANDARD};
    use std::fmt;

    use serde::{
        Deserializer, Serializer,
        de::{Error, SeqAccess, Visitor},
    };

    pub fn serialize<S: Serializer>(bytes: &[u8], to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(&Base64Display::new(bytes, &BASE64_STANDARD))
    }

    struct Bytes;

    impl<'de> Visitor<'de> for Bytes {
        type Value = Vec<u8>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("base64 text or a list of bytes")
        }

        fn visit_str<E: Error>(self, text: &str) -> Result<Vec<u8>, E> {
            BASE64_STANDARD.decode(text).map_err(E::custom)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
            let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(byte) = seq.next_element()? {
                bytes.push(byte);
            }
            Ok(bytes)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<u8>, D::Error> {
        from.deserialize_any(Bytes)
    }
}

impl From<&str> for Cell {
    fn from(text: &str) -> Self {
        Cell::Text(text.to_owned())
    }
}

impl From<String> for Cell {
    fn from(text: String) -> Self {
        Cell::Text(text)
    }
}

impl From<i64> for Cell {
    fn from(n: i64) -> Self {
        Cell::Int(n)
    }
}

impl From<&[u8]> for Cell {
    fn from(bytes: &[u8]) -> Self {
        Cell::Blob(bytes.to_vec())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Touched {
    pub table: &'static str,
    pub column: &'static str,
    pub value: Cell,
}


impl Touched {
    pub fn new(table: &'static str, column: &'static str, value: impl Into<Cell>) -> Self {
        Self {
            table,
            column,
            value: value.into(),
        }
    }
}

/// A cluster that settles which of several servers adds something first.
pub trait Sharer: Send + Sync {
    /// Offers what `tx` wrote to the cluster, or hands `tx` back if there isn't one.
    fn offer<'a>(
        &'a self,
        tx: Transaction<'static, Sqlite>,
        touched: &'a [Touched],
    ) -> Pin<Box<dyn Future<Output = Result<Option<Transaction<'static, Sqlite>>>> + Send + 'a>>;
}

#[derive(Clone)]
pub struct Store(
    SqlitePool,
    std::sync::Arc<std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<Touched>>>,
    std::sync::Arc<std::sync::atomic::AtomicU64>,
    std::sync::Arc<std::sync::RwLock<Vec<&'static str>>>,
    std::sync::Arc<std::sync::OnceLock<Box<dyn Sharer>>>,
);

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct UpdateSchedule {
    pub enabled: bool,
    pub days: u8,
    pub hour: u8,
    pub wait_days: u8,
    pub rolling_wait_days: u8,
    pub security_only: bool,
    pub security_daily: bool,
    pub reboot: bool,
}

impl Default for UpdateSchedule {
    fn default() -> Self {
        Self {
            enabled: true,
            days: 1 << 1,
            hour: 4,
            wait_days: 2,
            rolling_wait_days: 7,
            security_only: false,
            security_daily: true,
            reboot: true,
        }
    }
}

impl Store {
    pub async fn open(path: &Path) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await?;
        let mut migrator = sqlx::migrate!();
        migrator.set_ignore_missing(true);
        migrator
            .run(&pool)
            .await
            .map_err(crate::error::AppError::internal)?;
        Ok(Self(
            pool,
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
        ))
    }

    pub fn pool(&self) -> SqlitePool {
        self.0.clone()
    }

    pub fn watch_changes(&self) -> Option<tokio::sync::mpsc::UnboundedReceiver<Touched>> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        self.1.set(sender).ok().map(|()| receiver)
    }

    pub fn generation(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        self.2.clone()
    }

    pub fn touched(
        &self,
        table: &'static str,
        column: &'static str,
        value: impl Into<Cell>,
    ) {
        if let Some(sender) = self.1.get() {
            self.2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = sender.send(Touched {
                table,
                column,
                value: value.into(),
            });
        }
    }

    pub fn share_through(&self, sharer: Box<dyn Sharer>) {
        let _ = self.4.set(sharer);
    }

    /// Saves what `tx` wrote, unless another server in the cluster got there first.
    pub async fn save_first(
        &self,
        tx: Transaction<'static, Sqlite>,
        touched: Vec<Touched>,
    ) -> Result<()> {
        let tx = match self.4.get() {
            Some(sharer) => sharer.offer(tx, &touched).await?,
            None => Some(tx),
        };
        if let Some(tx) = tx {
            tx.commit().await?;
            for touched in touched {
                self.touched(touched.table, touched.column, touched.value);
            }
        }
        Ok(())
    }

    pub fn touched_all(&self, table: &'static str) {
        self.touched(table, "", Cell::Null);
    }

    /// Has `table`'s rows, keyed by `user_id`, removed along with the person they belong to.
    pub fn person_table(&self, table: &'static str) {
        let mut tables = self.3.write().unwrap();
        if !tables.contains(&table) {
            tables.push(table);
        }
    }

    fn person_tables(&self) -> Vec<&'static str> {
        let mut tables = vec!["home_layouts", "windows", "looks", "keyrings", "locked_keys"];
        tables.extend(self.3.read().unwrap().iter().copied());
        tables
    }

    pub fn touched_person(&self, id: &str) {
        for table in self.person_tables() {
            self.touched(table, "user_id", id);
        }
    }

    pub async fn look(&self, user: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT look FROM looks WHERE user_id = $1")
                .bind(user)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    pub async fn set_look(&self, user: &str, look: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO looks (user_id, look) VALUES ($1, $2)
             ON CONFLICT (user_id) DO UPDATE SET look = $2",
        )
        .bind(user)
        .bind(look)
        .execute(&self.0)
        .await?;
        self.touched("looks", "user_id", user);
        Ok(())
    }

    pub async fn mode(&self) -> Result<Mode> {
        let saved: Option<Mode> = sqlx::query_scalar("SELECT mode FROM settings")
            .fetch_optional(&self.0)
            .await?;
        match saved {
            Some(mode) => Ok(mode),
            None if self.has_users().await? => Ok(Mode::Local),
            None => Ok(Mode::Setup),
        }
    }

    pub async fn set_mode(&self, mode: Mode) -> Result<()> {
        sqlx::query(
            "INSERT INTO settings (id, mode) VALUES (1, $1) ON CONFLICT (id) DO UPDATE SET mode = $1",
        )
        .bind(mode)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    pub async fn has_users(&self) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users)")
            .fetch_one(&self.0)
            .await?)
    }

    pub async fn create_first_user(
        &self,
        username: &str,
        password_hash: &str,
        role: &str,
    ) -> Result<Option<User>> {
        Ok(sqlx::query_as(
            "INSERT INTO users (id, username, password_hash, role, created_at)
             SELECT $1, $2, $3, $4, unixepoch() WHERE NOT EXISTS (SELECT 1 FROM users)
             RETURNING id, username, role",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(username)
        .bind(password_hash)
        .bind(role)
        .fetch_optional(&self.0)
        .await
        .inspect(|user: &Option<User>| {
            if let Some(user) = user {
                self.touched("users", "id", user.id.as_str());
            }
        })?)
    }

    pub async fn locals(&self) -> Result<Vec<Local>> {
        Ok(sqlx::query_as(
            "SELECT id, username, role, created_at FROM users ORDER BY created_at, username",
        )
        .fetch_all(&self.0)
        .await?)
    }

    pub async fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        role: &str,
    ) -> Result<Option<User>> {
        Ok(sqlx::query_as(
            "INSERT INTO users (id, username, password_hash, role, created_at)
             VALUES ($1, $2, $3, $4, unixepoch()) ON CONFLICT DO NOTHING
             RETURNING id, username, role",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(username)
        .bind(password_hash)
        .bind(role)
        .fetch_optional(&self.0)
        .await
        .inspect(|user: &Option<User>| {
            if let Some(user) = user {
                self.touched("users", "id", user.id.as_str());
            }
        })?)
    }

    pub async fn delete_user(&self, id: &str) -> Result<bool> {
        let mut tx = self.0.begin().await?;
        for table in self.person_tables() {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE user_id = $1")))
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        let gone = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            > 0;
        tx.commit().await?;
        self.touched("users", "id", id);
        self.touched_person(id);
        Ok(gone)
    }

    pub async fn set_role(&self, id: &str, role: &str) -> Result<bool> {
        let changed = sqlx::query("UPDATE users SET role = $2 WHERE id = $1")
            .bind(id)
            .bind(role)
            .execute(&self.0)
            .await?
            .rows_affected()
            > 0;
        self.touched("users", "id", id);
        Ok(changed)
    }

    pub async fn password(&self, username: &str) -> Result<Option<(String, Option<String>)>> {
        Ok(
            sqlx::query_as("SELECT id, password_hash FROM users WHERE username = $1")
                .bind(username)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    pub async fn password_of(&self, id: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.0)
                .await?
                .flatten()
                .filter(|hash: &String| !hash.is_empty()),
        )
    }

    pub async fn set_password(&self, id: &str, password_hash: &str) -> Result<()> {
        sqlx::query("UPDATE users SET password_hash = $2 WHERE id = $1")
            .bind(id)
            .bind(password_hash)
            .execute(&self.0)
            .await?;
        self.touched("users", "id", id);
        Ok(())
    }

    pub async fn linux_user(&self) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT linux_user FROM settings")
            .fetch_optional(&self.0)
            .await?
            .flatten())
    }

    pub async fn set_linux_user(&self, name: &str) -> Result<()> {
        let mode = self.mode().await?;
        sqlx::query(
            "INSERT INTO settings (id, mode, linux_user) VALUES (1, $1, $2)
             ON CONFLICT (id) DO UPDATE SET linux_user = $2",
        )
        .bind(mode)
        .bind(name)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    /// Changes a password and ends every session but the one with the token `keep`.
    pub async fn change_password(&self, id: &str, password_hash: &str, keep: Option<&[u8]>) -> Result<()> {
        let mut tx = self.0.begin().await?;
        sqlx::query("UPDATE users SET password_hash = $2 WHERE id = $1")
            .bind(id)
            .bind(password_hash)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND token_hash IS NOT $2")
            .bind(id)
            .bind(keep)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE sessions SET password_hash = $2 WHERE user_id = $1")
            .bind(id)
            .bind(password_hash)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.touched("users", "id", id);
        Ok(())
    }

    /// Remembers the password it was made with, so changing that on another server ends it too.
    pub async fn create_session(
        &self,
        token_hash: &[u8],
        media_hash: &[u8],
        user: &str,
        device: Option<&str>,
        ttl: Duration,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO sessions (token_hash, media_hash, user_id, device, expires_at, created_at, seen_at, password_hash)
             VALUES ($1, $2, $3, $4, unixepoch() + $5, unixepoch(), unixepoch(),
                     (SELECT NULLIF(password_hash, '') FROM users WHERE id = $3))",
        )
        .bind(token_hash)
        .bind(media_hash)
        .bind(user)
        .bind(device)
        .bind(ttl.as_secs().cast_signed())
        .execute(&self.0)
        .await?;
        Ok(())
    }

    pub async fn session_user(&self, token_hash: &[u8]) -> Result<Option<User>> {
        let found: Option<(String, String, String, bool)> = sqlx::query_as(
            "SELECT u.id, u.username, u.role, COALESCE(s.seen_at, 0) < unixepoch() - 600
             FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.token_hash = $1 AND s.expires_at > unixepoch()
               AND (s.password_hash IS NULL OR s.password_hash IS u.password_hash)",
        )
        .bind(token_hash)
        .fetch_optional(&self.0)
        .await?;
        let Some((id, username, role, stale)) = found else {
            return Ok(None);
        };
        if stale
            && let Err(error) = sqlx::query("UPDATE sessions SET seen_at = unixepoch() WHERE token_hash = $1")
                .bind(token_hash)
                .execute(&self.0)
                .await
        {
            tracing::warn!(%error, "noting when a session was last used");
        }
        Ok(Some(User { id, username, role }))
    }

    pub async fn sessions(&self, user: &str, current: Option<&[u8]>) -> Result<Vec<SignedInDevice>> {
        Ok(sqlx::query_as(
            "SELECT lower(hex(s.token_hash)) AS id, s.device, s.created_at, s.seen_at, s.token_hash IS $2 AS current
             FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.user_id = $1 AND s.expires_at > unixepoch()
               AND (s.password_hash IS NULL OR s.password_hash IS u.password_hash)
             ORDER BY current DESC, s.seen_at DESC, s.expires_at DESC",
        )
        .bind(user)
        .bind(current)
        .fetch_all(&self.0)
        .await?)
    }

    pub async fn end_session(&self, user: &str, id: &str) -> Result<bool> {
        let ended = sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND lower(hex(token_hash)) = $2")
            .bind(user)
            .bind(id)
            .execute(&self.0)
            .await?;
        Ok(ended.rows_affected() > 0)
    }

    pub async fn end_other_sessions(&self, user: &str, keep: Option<&[u8]>) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND token_hash IS NOT $2")
            .bind(user)
            .bind(keep)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn media_user(&self, media_hash: &[u8]) -> Result<Option<User>> {
        Ok(sqlx::query_as(
            "SELECT u.id, u.username, u.role FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.media_hash = $1 AND s.expires_at > unixepoch()
               AND (s.password_hash IS NULL OR s.password_hash IS u.password_hash)",
        )
        .bind(media_hash)
        .fetch_optional(&self.0)
        .await?)
    }

    pub async fn delete_session(&self, token_hash: &[u8]) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = $1")
            .bind(token_hash)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn home(&self, user: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT layout FROM home_layouts WHERE user_id = $1")
                .bind(user)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    pub async fn set_home(&self, user: &str, layout: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO home_layouts (user_id, layout) VALUES ($1, $2)
             ON CONFLICT (user_id) DO UPDATE SET layout = $2",
        )
        .bind(user)
        .bind(layout)
        .execute(&self.0)
        .await?;
        self.touched("home_layouts", "user_id", user);
        Ok(())
    }

    pub async fn windows(&self, user: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT session FROM windows WHERE user_id = $1")
                .bind(user)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    pub async fn set_windows(&self, user: &str, session: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO windows (user_id, session) VALUES ($1, $2)
             ON CONFLICT (user_id) DO UPDATE SET session = $2",
        )
        .bind(user)
        .bind(session)
        .execute(&self.0)
        .await?;
        self.touched("windows", "user_id", user);
        Ok(())
    }

    pub async fn cloud_account(&self, user: &str) -> Result<Option<CloudAccount>> {
        Ok(sqlx::query_as(
            "SELECT id, name, email, picture, signed_in_at FROM cloud_accounts WHERE user_id = $1",
        )
        .bind(user)
        .fetch_optional(&self.0)
        .await?)
    }

    pub async fn save_cloud_account(
        &self,
        user: &str,
        account: &CloudAccount,
        refresh_token: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT OR REPLACE INTO cloud_accounts
             (user_id, id, name, email, picture, refresh_token, signed_in_at, refreshed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $7)",
        )
        .bind(user)
        .bind(&account.id)
        .bind(&account.name)
        .bind(&account.email)
        .bind(&account.picture)
        .bind(refresh_token)
        .bind(account.signed_in_at)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    pub async fn cloud_accounts_refreshed_before(&self, at: i64) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT user_id, refresh_token FROM cloud_accounts WHERE refreshed_at < $1",
        )
        .bind(at)
        .fetch_all(&self.0)
        .await?)
    }

    pub async fn cloud_refresh_token(&self, user: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT refresh_token FROM cloud_accounts WHERE user_id = $1")
                .bind(user)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    pub async fn replace_cloud_token(&self, user: &str, old: &str, new: &str) -> Result<bool> {
        let replaced = sqlx::query(
            "UPDATE cloud_accounts SET refresh_token = $3, refreshed_at = unixepoch()
             WHERE user_id = $1 AND refresh_token = $2",
        )
        .bind(user)
        .bind(old)
        .bind(new)
        .execute(&self.0)
        .await?;
        Ok(replaced.rows_affected() == 1)
    }

    pub async fn update_cloud_profile(&self, user: &str, name: &str, email: &str) -> Result<()> {
        sqlx::query("UPDATE cloud_accounts SET name = $2, email = $3 WHERE user_id = $1")
            .bind(user)
            .bind(name)
            .bind(email)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn forget_cloud_token(&self, user: &str, token: &str) -> Result<()> {
        sqlx::query("DELETE FROM cloud_accounts WHERE user_id = $1 AND refresh_token = $2")
            .bind(user)
            .bind(token)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn delete_cloud_account(&self, user: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "DELETE FROM cloud_accounts WHERE user_id = $1 RETURNING refresh_token",
        )
        .bind(user)
        .fetch_optional(&self.0)
        .await?)
    }

    pub async fn user_by_cloud_id(&self, cloud_id: &str) -> Result<Option<User>> {
        Ok(
            sqlx::query_as("SELECT id, username, role FROM users WHERE cloud_id = $1")
                .bind(cloud_id)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    pub async fn cloud_id_of(&self, id: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar::<_, Option<String>>("SELECT cloud_id FROM users WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.0)
                .await?
                .flatten(),
        )
    }

    pub async fn set_cloud_id(&self, id: &str, cloud_id: Option<&str>) -> Result<bool> {
        let done = sqlx::query("UPDATE users SET cloud_id = $2 WHERE id = $1")
            .bind(id)
            .bind(cloud_id)
            .execute(&self.0)
            .await?
            .rows_affected()
            > 0;
        if done {
            self.touched("users", "id", id);
        }
        Ok(done)
    }

    pub async fn create_linked_user(
        &self,
        username: &str,
        role: &str,
        cloud_id: &str,
    ) -> Result<Option<User>> {
        Ok(sqlx::query_as(
            "INSERT INTO users (id, username, password_hash, role, created_at, cloud_id)
             VALUES ($1, $2, '', $3, unixepoch(), $4) ON CONFLICT DO NOTHING
             RETURNING id, username, role",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(username)
        .bind(role)
        .bind(cloud_id)
        .fetch_optional(&self.0)
        .await
        .inspect(|user: &Option<User>| {
            if let Some(user) = user {
                self.touched("users", "id", user.id.as_str());
            }
        })?)
    }

    pub async fn user_named(&self, username: &str) -> Result<Option<User>> {
        Ok(
            sqlx::query_as("SELECT id, username, role FROM users WHERE username = $1")
                .bind(username)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    pub async fn user(&self, id: &str) -> Result<Option<User>> {
        Ok(
            sqlx::query_as("SELECT id, username, role FROM users WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    pub async fn prune_sessions(&self) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE expires_at <= unixepoch()")
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn update_schedule(&self) -> Result<UpdateSchedule> {
        let saved: Option<UpdateSchedule> = sqlx::query_as(
            "SELECT enabled, days, hour, wait_days, rolling_wait_days, security_only, security_daily, reboot
             FROM update_schedule",
        )
        .fetch_optional(&self.0)
        .await?;
        Ok(saved.map_or_else(UpdateSchedule::default, |s| UpdateSchedule {
            days: s.days & 0x7f,
            hour: s.hour.min(23),
            wait_days: s.wait_days.min(30),
            rolling_wait_days: s.rolling_wait_days.min(30),
            ..s
        }))
    }

    pub async fn set_update_schedule(&self, schedule: UpdateSchedule) -> Result<()> {
        sqlx::query(
            "INSERT INTO update_schedule
             (id, enabled, days, hour, wait_days, rolling_wait_days, security_only, security_daily, reboot)
             VALUES (1, $1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (id) DO UPDATE SET enabled = $1, days = $2, hour = $3, wait_days = $4,
             rolling_wait_days = $5, security_only = $6, security_daily = $7, reboot = $8",
        )
        .bind(schedule.enabled)
        .bind(i64::from(schedule.days & 0x7f))
        .bind(i64::from(schedule.hour.min(23)))
        .bind(i64::from(schedule.wait_days.min(30)))
        .bind(i64::from(schedule.rolling_wait_days.min(30)))
        .bind(schedule.security_only)
        .bind(schedule.security_daily)
        .bind(schedule.reboot)
        .execute(&self.0)
        .await?;
        self.touched("update_schedule", "id", 1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Cell;

    #[test]
    fn binary_cells_travel_as_short_text() {
        let every_byte: Vec<u8> = (0..=255).collect();
        for bytes in [vec![], vec![0], vec![0, 255], every_byte] {
            let cell = Cell::Blob(bytes.clone());
            let text = serde_json::to_string(&cell).unwrap();
            assert!(text.len() <= bytes.len().div_ceil(3) * 4 + 11);
            assert_eq!(serde_json::from_str::<Cell>(&text).unwrap(), cell);
        }
        assert!(serde_json::from_str::<Cell>(r#"{"blob":"not base64!"}"#).is_err());
        assert_eq!(
            serde_json::from_str::<Cell>(r#"{"blob":[0,1,255]}"#).unwrap(),
            Cell::Blob(vec![0, 1, 255])
        );
        assert!(serde_json::from_str::<Cell>(r#"{"blob":[256]}"#).is_err());
    }
}
