use std::{path::Path, time::Duration};

use serde::{Deserialize, Serialize};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use uuid::Uuid;

#[cfg(feature = "server")]
use crate::apps::policy::Policy;
use crate::error::Result;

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

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct User {
    pub id: String,
    pub username: String,
    pub role: String,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Local {
    pub id: String,
    pub username: String,
    pub role: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Member {
    pub email: String,
    #[serde(skip)]
    pub account_id: Option<String>,
    pub role: String,
    pub linux_user: String,
    pub invited_at: i64,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Link {
    pub server_id: String,
    pub account_id: String,
    pub account_email: String,
    pub address: String,
    pub linked_at: i64,
    pub access: bool,
    pub local: bool,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct AppAccess {
    pub name: String,
    pub port: Option<u16>,
    pub public: bool,
    pub local: bool,
    pub embed: bool,
    pub screen: Option<Screen>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
pub enum Screen {
    Page,
    Windows,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct Schedule {
    pub enabled: bool,
    pub hour: u8,
    #[serde(default, skip_deserializing)]
    #[sqlx(skip)]
    pub chosen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct BackupTarget {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct DevToken {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct FilePassword {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct FileLogin {
    pub id: String,
    pub user_id: String,
    pub username: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct DeployedApp {
    pub name: String,
    pub service: bool,
    pub revision: Option<String>,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Install {
    pub name: String,
    pub version: String,
    pub port: u16,
    pub secrets: String,
    pub settings: String,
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

pub mod rows;

pub use rows::{Cell, Touched};

#[derive(Clone)]
pub struct Store(
    SqlitePool,
    std::sync::Arc<std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<Touched>>>,
    std::sync::Arc<std::sync::atomic::AtomicU64>,
);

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
        sqlx::migrate!()
            .run(&pool)
            .await
            .map_err(crate::error::AppError::internal)?;
        Ok(Self(pool, Default::default(), Default::default()))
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

    pub fn touch_everything(&self) {
        for (table, _) in rows::TABLES {
            self.touched_all(table);
        }
    }

    pub(crate) fn touched(
        &self,
        table: &'static str,
        column: &'static str,
        value: impl Into<Cell>,
    ) {
        self.2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(sender) = self.1.get() {
            let _ = sender.send(Touched {
                table,
                column,
                value: value.into(),
            });
        }
    }

    fn touched_all(&self, table: &'static str) {
        self.touched(table, "", Cell::Null);
    }

    fn touched_person(&self, id: &str) {
        for table in ["home_layouts", "windows", "looks", "file_passwords"] {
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

    pub async fn delete_visit(&self, token_hash: &[u8]) -> Result<()> {
        sqlx::query("DELETE FROM visits WHERE token_hash = $1")
            .bind(token_hash)
            .execute(&self.0)
            .await?;
        self.touched("visits", "token_hash", token_hash);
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
        for sql in [
            "DELETE FROM home_layouts WHERE user_id = $1",
            "DELETE FROM windows WHERE user_id = $1",
            "DELETE FROM looks WHERE user_id = $1",
            "DELETE FROM file_passwords WHERE user_id = $1",
        ] {
            sqlx::query(sql).bind(id).execute(&mut *tx).await?;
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

    pub async fn members(&self) -> Result<Vec<Member>> {
        Ok(sqlx::query_as(
            "SELECT email, account_id, role, linux_user, invited_at FROM members ORDER BY invited_at",
        )
        .fetch_all(&self.0)
        .await?)
    }

    pub async fn add_member(&self, email: &str, role: &str, linux_user: &str) -> Result<bool> {
        let added = sqlx::query(
            "INSERT INTO members (email, role, linux_user, invited_at)
             VALUES ($1, $2, $3, unixepoch()) ON CONFLICT DO NOTHING",
        )
        .bind(email)
        .bind(role)
        .bind(linux_user)
        .execute(&self.0)
        .await?
        .rows_affected()
            > 0;
        self.touched("members", "email", email);
        Ok(added)
    }

    pub async fn remove_member(&self, email: &str) -> Result<bool> {
        let mut tx = self.0.begin().await?;
        let account: Option<Option<String>> =
            sqlx::query_scalar("DELETE FROM members WHERE email = $1 RETURNING account_id")
                .bind(email)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(Some(account)) = &account {
            for sql in [
                "DELETE FROM visits WHERE account_id = $1",
                "DELETE FROM home_layouts WHERE user_id = $1",
                "DELETE FROM windows WHERE user_id = $1",
                "DELETE FROM looks WHERE user_id = $1",
                "DELETE FROM file_passwords WHERE user_id = $1",
            ] {
                sqlx::query(sql).bind(account).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        self.touched("members", "email", email);
        if let Some(Some(account)) = &account {
            self.touched_person(account);
            self.touched("visits", "account_id", account.as_str());
        }
        Ok(account.is_some())
    }

    pub async fn set_member_role(&self, email: &str, role: &str) -> Result<bool> {
        let changed = sqlx::query("UPDATE members SET role = $2 WHERE email = $1")
            .bind(email)
            .bind(role)
            .execute(&self.0)
            .await?
            .rows_affected()
            > 0;
        self.touched("members", "email", email);
        Ok(changed)
    }

    pub async fn member(&self, account_id: &str) -> Result<Option<Member>> {
        Ok(sqlx::query_as(
            "SELECT email, account_id, role, linux_user, invited_at FROM members
             WHERE account_id = $1",
        )
        .bind(account_id)
        .fetch_optional(&self.0)
        .await?)
    }

    pub async fn claim_member(&self, email: &str, account_id: &str) -> Result<Option<Member>> {
        Ok(sqlx::query_as(
            "UPDATE members SET account_id = $2 WHERE email = $1 AND account_id IS NULL
             RETURNING email, account_id, role, linux_user, invited_at",
        )
        .bind(email)
        .bind(account_id)
        .fetch_optional(&self.0)
        .await
        .inspect(|_| self.touched("members", "email", email))?)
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
                .flatten(),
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

    pub async fn create_session(
        &self,
        token_hash: &[u8],
        media_hash: &[u8],
        user: &str,
        ttl: Duration,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO sessions (token_hash, media_hash, user_id, expires_at)
             VALUES ($1, $2, $3, unixepoch() + $4)",
        )
        .bind(token_hash)
        .bind(media_hash)
        .bind(user)
        .bind(ttl.as_secs().cast_signed())
        .execute(&self.0)
        .await?;
        Ok(())
    }

    pub async fn session_user(&self, token_hash: &[u8]) -> Result<Option<User>> {
        Ok(sqlx::query_as(
            "SELECT u.id, u.username, u.role FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.token_hash = $1 AND s.expires_at > unixepoch()",
        )
        .bind(token_hash)
        .fetch_optional(&self.0)
        .await?)
    }

    pub async fn media_user(&self, media_hash: &[u8]) -> Result<Option<User>> {
        Ok(sqlx::query_as(
            "SELECT u.id, u.username, u.role FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.media_hash = $1 AND s.expires_at > unixepoch()",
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

    pub async fn link(&self) -> Result<Option<Link>> {
        Ok(sqlx::query_as(
            "SELECT server_id, account_id, account_email, address, linked_at, access, local FROM link",
        )
        .fetch_optional(&self.0)
        .await?)
    }

    pub async fn save_link(
        &self,
        server_id: &str,
        account_id: &str,
        email: &str,
        address: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO link (id, server_id, account_id, account_email, address, linked_at)
             VALUES (1, $1, $2, $3, $4, unixepoch())",
        )
        .bind(server_id)
        .bind(account_id)
        .bind(email)
        .bind(address)
        .execute(&self.0)
        .await?;
        self.touched("link", "id", 1);
        Ok(())
    }

    pub async fn delete_link(&self) -> Result<()> {
        sqlx::query("DELETE FROM link").execute(&self.0).await?;
        sqlx::query("DELETE FROM visits").execute(&self.0).await?;
        sqlx::query("DELETE FROM members").execute(&self.0).await?;
        self.touched("link", "id", 1);
        self.touched_all("members");
        self.touched_all("visits");
        Ok(())
    }

    pub async fn set_access(&self, on: bool) -> Result<()> {
        sqlx::query("UPDATE link SET access = $1")
            .bind(on)
            .execute(&self.0)
            .await?;
        if !on {
            sqlx::query("DELETE FROM visits").execute(&self.0).await?;
            self.touched_all("visits");
        }
        self.touched("link", "id", 1);
        Ok(())
    }

    pub async fn set_local(&self, on: bool) -> Result<()> {
        sqlx::query("UPDATE link SET local = $1")
            .bind(on)
            .execute(&self.0)
            .await?;
        self.touched("link", "id", 1);
        Ok(())
    }

    pub async fn visit(
        &self,
        token_hash: &[u8],
        host: &str,
    ) -> Result<Option<(String, Option<i64>)>> {
        Ok(sqlx::query_as(
            "SELECT account_id, auth_at FROM visits WHERE token_hash = $1 AND host = $2
               AND expires_at > unixepoch() AND account_id IS NOT NULL",
        )
        .bind(token_hash)
        .bind(host)
        .fetch_optional(&self.0)
        .await?)
    }

    pub async fn save_visit(
        &self,
        token_hash: &[u8],
        host: &str,
        ttl: Duration,
        account_id: &str,
        auth_at: Option<i64>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO visits (token_hash, host, expires_at, account_id, auth_at)
             VALUES ($1, $2, unixepoch() + $3, $4, $5)",
        )
        .bind(token_hash)
        .bind(host)
        .bind(ttl.as_secs().cast_signed())
        .bind(account_id)
        .bind(auth_at)
        .execute(&self.0)
        .await?;
        self.touched("visits", "token_hash", token_hash);
        Ok(())
    }

    pub async fn app_access(&self) -> Result<Vec<AppAccess>> {
        Ok(
            sqlx::query_as("SELECT name, port, public, local, embed, screen FROM app_access")
                .fetch_all(&self.0)
                .await?,
        )
    }

    pub async fn secure_port(&self, name: &str) -> Result<Option<u16>> {
        let port: Option<Option<u16>> =
            sqlx::query_scalar("SELECT secure_port FROM app_access WHERE name = $1")
                .bind(name)
                .fetch_optional(&self.0)
                .await?;
        Ok(port.flatten())
    }

    pub async fn set_secure_port(&self, name: &str, port: u16) -> Result<()> {
        sqlx::query("UPDATE app_access SET secure_port = $2 WHERE name = $1")
            .bind(name)
            .bind(port)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn set_app_access(&self, app: &AppAccess) -> Result<()> {
        sqlx::query(
            "INSERT INTO app_access (name, port, public, local, embed, screen)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (name) DO UPDATE
             SET port = $2, public = $3, local = $4, embed = $5, screen = $6",
        )
        .bind(&app.name)
        .bind(app.port)
        .bind(app.public)
        .bind(app.local)
        .bind(app.embed)
        .bind(app.screen)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    #[cfg(feature = "server")]
    pub async fn backup_schedule(&self) -> Result<Schedule> {
        let (policy, chosen) = self.saved_backup_policy().await?;
        Ok(Schedule {
            enabled: policy.enabled,
            hour: policy.start,
            chosen,
        })
    }

    #[cfg(feature = "server")]
    async fn saved_backup_policy(&self) -> Result<(Policy, bool)> {
        let saved: Option<(bool, i64, Option<String>)> =
            sqlx::query_as("SELECT enabled, hour, policy FROM backup_schedule")
                .fetch_optional(&self.0)
                .await?;
        Ok(match saved {
            None => (Policy::default(), false),
            Some((_, _, Some(text))) => (
                serde_json::from_str::<Policy>(&text)
                    .ok()
                    .filter(Policy::valid)
                    .unwrap_or_default(),
                true,
            ),
            Some((enabled, hour, None)) => (
                Policy {
                    enabled,
                    start: hour.clamp(0, 23) as u8,
                    ..Policy::default()
                },
                true,
            ),
        })
    }

    #[cfg(feature = "server")]
    pub async fn backup_policy(&self) -> Result<Policy> {
        Ok(self.saved_backup_policy().await?.0)
    }

    #[cfg(feature = "server")]
    pub async fn set_backup_policy(&self, policy: &Policy) -> Result<()> {
        let text = serde_json::to_string(policy).map_err(crate::error::AppError::internal)?;
        sqlx::query(
            "INSERT INTO backup_schedule (id, enabled, hour, policy) VALUES (1, $1, $2, $3)
             ON CONFLICT (id) DO UPDATE SET enabled = $1, hour = $2, policy = $3",
        )
        .bind(policy.enabled)
        .bind(i64::from(policy.start.min(23)))
        .bind(text)
        .execute(&self.0)
        .await?;
        self.touched("backup_schedule", "id", 1);
        Ok(())
    }

    #[cfg(feature = "server")]
    pub async fn app_backup_policies(&self) -> Result<std::collections::BTreeMap<String, Policy>> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT app, policy FROM backup_app_policies")
                .fetch_all(&self.0)
                .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(app, text)| {
                let policy = serde_json::from_str::<Policy>(&text).ok()?;
                policy.valid().then_some((app, policy))
            })
            .collect())
    }

    #[cfg(feature = "server")]
    pub async fn set_app_backup_policy(&self, app: &str, policy: Option<&Policy>) -> Result<()> {
        match policy {
            Some(policy) => {
                let text =
                    serde_json::to_string(policy).map_err(crate::error::AppError::internal)?;
                sqlx::query(
                    "INSERT INTO backup_app_policies (app, policy) VALUES ($1, $2)
                     ON CONFLICT (app) DO UPDATE SET policy = $2",
                )
                .bind(app)
                .bind(text)
                .execute(&self.0)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM backup_app_policies WHERE app = $1")
                    .bind(app)
                    .execute(&self.0)
                    .await?;
            }
        }
        self.touched("backup_app_policies", "app", app);
        Ok(())
    }

    pub async fn backup_target(&self) -> Result<Option<BackupTarget>> {
        Ok(sqlx::query_as(
            "SELECT endpoint, region, bucket, prefix, path_style FROM backup_target",
        )
        .fetch_optional(&self.0)
        .await?)
    }

    pub async fn set_backup_target(&self, target: Option<&BackupTarget>) -> Result<()> {
        match target {
            Some(target) => {
                sqlx::query(
                    "INSERT INTO backup_target (id, endpoint, region, bucket, prefix, path_style)
                     VALUES (1, $1, $2, $3, $4, $5)
                     ON CONFLICT (id) DO UPDATE SET endpoint = $1, region = $2, bucket = $3,
                     prefix = $4, path_style = $5",
                )
                .bind(&target.endpoint)
                .bind(&target.region)
                .bind(&target.bucket)
                .bind(&target.prefix)
                .bind(target.path_style)
                .execute(&self.0)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM backup_target")
                    .execute(&self.0)
                    .await?;
            }
        }
        self.touched("backup_target", "id", 1);
        Ok(())
    }

    pub async fn backup_copies(&self) -> Result<u8> {
        let saved: Option<i64> = sqlx::query_scalar("SELECT copies FROM backup_schedule")
            .fetch_optional(&self.0)
            .await?;
        Ok(saved.map_or(2, |copies| copies.clamp(0, 10) as u8))
    }

    pub async fn set_backup_copies(&self, copies: u8) -> Result<()> {
        sqlx::query(
            "INSERT INTO backup_schedule (id, enabled, hour, copies) VALUES (1, 1, 3, $1)
             ON CONFLICT (id) DO UPDATE SET copies = $1",
        )
        .bind(i64::from(copies))
        .execute(&self.0)
        .await?;
        self.touched("backup_schedule", "id", 1);
        Ok(())
    }

    #[cfg(feature = "server")]
    pub async fn set_backup_schedule(&self, schedule: Schedule) -> Result<()> {
        let policy = Policy {
            enabled: schedule.enabled,
            start: schedule.hour.min(23),
            ..self.backup_policy().await?
        };
        self.set_backup_policy(&policy).await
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

    pub async fn dev_tokens(&self) -> Result<Vec<DevToken>> {
        Ok(sqlx::query_as(
            "SELECT id, name, created_at, last_used_at FROM dev_tokens ORDER BY created_at DESC",
        )
        .fetch_all(&self.0)
        .await?)
    }

    pub async fn add_dev_token(&self, name: &str, token_hash: &[u8]) -> Result<DevToken> {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO dev_tokens (id, name, token_hash, created_at) VALUES ($1, $2, $3, unixepoch())",
        )
        .bind(&id)
        .bind(name)
        .bind(token_hash)
        .execute(&self.0)
        .await?;
        self.touched("dev_tokens", "id", id.as_str());
        Ok(self
            .dev_tokens()
            .await?
            .into_iter()
            .find(|t| t.id == id)
            .unwrap_or(DevToken {
                id,
                name: name.to_owned(),
                created_at: 0,
                last_used_at: None,
            }))
    }

    pub async fn use_dev_token(&self, token_hash: &[u8]) -> Result<bool> {
        let done =
            sqlx::query("UPDATE dev_tokens SET last_used_at = unixepoch() WHERE token_hash = $1")
                .bind(token_hash)
                .execute(&self.0)
                .await?;
        self.touched("dev_tokens", "token_hash", token_hash);
        Ok(done.rows_affected() == 1)
    }

    pub async fn delete_dev_token(&self, id: &str) -> Result<bool> {
        let done = sqlx::query("DELETE FROM dev_tokens WHERE id = $1")
            .bind(id)
            .execute(&self.0)
            .await?;
        self.touched("dev_tokens", "id", id);
        Ok(done.rows_affected() == 1)
    }

    pub async fn file_passwords(&self, user_id: &str) -> Result<Vec<FilePassword>> {
        Ok(sqlx::query_as(
            "SELECT id, name, created_at, last_used_at FROM file_passwords
             WHERE user_id = $1 ORDER BY created_at DESC",
        )
        .bind(user_id)
        .fetch_all(&self.0)
        .await?)
    }

    pub async fn add_file_password(
        &self,
        user: &User,
        name: &str,
        password_hash: &[u8],
    ) -> Result<FilePassword> {
        let id = Uuid::new_v4().to_string();
        Ok(sqlx::query_as(
            "INSERT INTO file_passwords (id, user_id, username, name, password_hash, created_at)
             VALUES ($1, $2, $3, $4, $5, unixepoch())
             RETURNING id, name, created_at, last_used_at",
        )
        .bind(&id)
        .bind(&user.id)
        .bind(&user.username)
        .bind(name)
        .bind(password_hash)
        .fetch_one(&self.0)
        .await
        .inspect(|_| self.touched("file_passwords", "id", id.as_str()))?)
    }

    pub async fn file_login(&self, password_hash: &[u8]) -> Result<Option<FileLogin>> {
        Ok(sqlx::query_as(
            "SELECT id, user_id, username FROM file_passwords WHERE password_hash = $1",
        )
        .bind(password_hash)
        .fetch_optional(&self.0)
        .await?)
    }

    pub async fn used_file_password(&self, id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE file_passwords SET last_used_at = unixepoch()
             WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < unixepoch() - 60)",
        )
        .bind(id)
        .execute(&self.0)
        .await?;
        self.touched("file_passwords", "id", id);
        Ok(())
    }

    pub async fn delete_file_password(&self, user_id: &str, id: &str) -> Result<bool> {
        let done = sqlx::query("DELETE FROM file_passwords WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user_id)
            .execute(&self.0)
            .await?;
        self.touched("file_passwords", "id", id);
        Ok(done.rows_affected() == 1)
    }

    pub async fn first_admin(&self) -> Result<Option<User>> {
        Ok(sqlx::query_as(
            "SELECT id, username, role FROM users WHERE role = 'admin'
             ORDER BY created_at, id LIMIT 1",
        )
        .fetch_optional(&self.0)
        .await?)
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

    pub async fn forget_app(&self, name: &str) -> Result<()> {
        for query in [
            "DELETE FROM app_access WHERE name = $1",
            "DELETE FROM app_installs WHERE name = $1",
            "DELETE FROM deployed WHERE name = $1",
        ] {
            sqlx::query(query).bind(name).execute(&self.0).await?;
        }
        Ok(())
    }

    pub async fn deployed(&self) -> Result<Vec<DeployedApp>> {
        Ok(
            sqlx::query_as("SELECT name, service, revision FROM deployed")
                .fetch_all(&self.0)
                .await?,
        )
    }

    pub async fn set_deployed(&self, deployed: &DeployedApp) -> Result<()> {
        sqlx::query(
            "INSERT INTO deployed (name, service, revision) VALUES ($1, $2, $3)
             ON CONFLICT (name) DO UPDATE SET service = excluded.service, revision = excluded.revision",
        )
        .bind(&deployed.name)
        .bind(deployed.service)
        .bind(&deployed.revision)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    pub async fn installs(&self) -> Result<Vec<Install>> {
        Ok(
            sqlx::query_as("SELECT name, version, port, secrets, settings FROM app_installs")
                .fetch_all(&self.0)
                .await?,
        )
    }

    pub async fn save_install(&self, install: &Install) -> Result<()> {
        sqlx::query(
            "INSERT INTO app_installs (name, version, port, secrets, settings)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (name) DO UPDATE
             SET version = $2, port = $3, secrets = $4, settings = $5",
        )
        .bind(&install.name)
        .bind(&install.version)
        .bind(install.port)
        .bind(&install.secrets)
        .bind(&install.settings)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    pub async fn prune_sessions(&self) -> Result<()> {
        for table in ["sessions", "visits"] {
            let pruned = sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE expires_at <= unixepoch()"
            )))
            .execute(&self.0)
            .await?;
            if table == "visits" && pruned.rows_affected() > 0 {
                self.touched_all("visits");
            }
        }
        Ok(())
    }
}
