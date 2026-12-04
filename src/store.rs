use std::{path::Path, time::Duration};

use serde::{Deserialize, Serialize};
use sqlx::{
    SqlitePool,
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
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct Schedule {
    pub enabled: bool,
    pub hour: u8,
    #[serde(default, skip_deserializing)]
    #[sqlx(skip)]
    pub chosen: bool,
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

#[derive(Clone)]
pub struct Store(SqlitePool);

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
        Ok(Self(pool))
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
        .await?)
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
        Ok(())
    }

    pub async fn delete_link(&self) -> Result<()> {
        sqlx::query("DELETE FROM link").execute(&self.0).await?;
        sqlx::query("DELETE FROM visits").execute(&self.0).await?;
        Ok(())
    }

    pub async fn set_access(&self, on: bool) -> Result<()> {
        sqlx::query("UPDATE link SET access = $1")
            .bind(on)
            .execute(&self.0)
            .await?;
        if !on {
            sqlx::query("DELETE FROM visits").execute(&self.0).await?;
        }
        Ok(())
    }

    pub async fn set_local(&self, on: bool) -> Result<()> {
        sqlx::query("UPDATE link SET local = $1")
            .bind(on)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn visit(&self, token_hash: &[u8], host: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM visits
             WHERE token_hash = $1 AND host = $2 AND expires_at > unixepoch())",
        )
        .bind(token_hash)
        .bind(host)
        .fetch_one(&self.0)
        .await?)
    }

    pub async fn save_visit(&self, token_hash: &[u8], host: &str, ttl: Duration) -> Result<()> {
        sqlx::query(
            "INSERT INTO visits (token_hash, host, expires_at) VALUES ($1, $2, unixepoch() + $3)",
        )
        .bind(token_hash)
        .bind(host)
        .bind(ttl.as_secs().cast_signed())
        .execute(&self.0)
        .await?;
        Ok(())
    }

    pub async fn app_access(&self) -> Result<Vec<AppAccess>> {
        Ok(
            sqlx::query_as("SELECT name, port, public, local FROM app_access")
                .fetch_all(&self.0)
                .await?,
        )
    }

    pub async fn set_app_access(&self, app: &AppAccess) -> Result<()> {
        sqlx::query(
            "INSERT INTO app_access (name, port, public, local) VALUES ($1, $2, $3, $4)
             ON CONFLICT (name) DO UPDATE SET port = $2, public = $3, local = $4",
        )
        .bind(&app.name)
        .bind(app.port)
        .bind(app.public)
        .bind(app.local)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    pub async fn backup_schedule(&self) -> Result<Schedule> {
        let saved: Option<(bool, i64)> =
            sqlx::query_as("SELECT enabled, hour FROM backup_schedule")
                .fetch_optional(&self.0)
                .await?;
        Ok(saved.map_or(
            Schedule {
                enabled: true,
                hour: 3,
                chosen: false,
            },
            |(enabled, hour)| Schedule {
                enabled,
                hour: hour.clamp(0, 23) as u8,
                chosen: true,
            },
        ))
    }

    pub async fn set_backup_schedule(&self, schedule: Schedule) -> Result<()> {
        sqlx::query(
            "INSERT INTO backup_schedule (id, enabled, hour) VALUES (1, $1, $2)
             ON CONFLICT (id) DO UPDATE SET enabled = $1, hour = $2",
        )
        .bind(schedule.enabled)
        .bind(i64::from(schedule.hour.min(23)))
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
        Ok(())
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
        Ok(done.rows_affected() == 1)
    }

    pub async fn delete_dev_token(&self, id: &str) -> Result<bool> {
        let done = sqlx::query("DELETE FROM dev_tokens WHERE id = $1")
            .bind(id)
            .execute(&self.0)
            .await?;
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
        .await?)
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
        Ok(())
    }

    pub async fn delete_file_password(&self, user_id: &str, id: &str) -> Result<bool> {
        let done = sqlx::query("DELETE FROM file_passwords WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user_id)
            .execute(&self.0)
            .await?;
        Ok(done.rows_affected() == 1)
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
        ] {
            sqlx::query(query).bind(name).execute(&self.0).await?;
        }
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
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE expires_at <= unixepoch()"
            )))
            .execute(&self.0)
            .await?;
        }
        Ok(())
    }
}
