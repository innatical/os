use std::time::Duration;

use innos::{
    error::Result,
    store::{Store, User},
};
use uuid::Uuid;
use serde::{Deserialize, Serialize};

pub async fn open(path: &std::path::Path) -> Result<Store> {
    let store = Store::open(path).await?;
    migrate(&store).await?;
    Ok(store)
}

pub async fn migrate(store: &Store) -> Result<()> {
    let mut migrator = sqlx::migrate!();
    migrator.set_ignore_missing(true);
    migrator
        .run(&store.pool())
        .await
        .map_err(innos::error::AppError::internal)?;
    store.person_table("file_passwords");
    Ok(())
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Member {
    pub email: String,
    #[serde(skip)]
    pub account_id: Option<String>,
    pub role: String,
    pub linux_user: String,
    pub invited_at: i64,
    pub via_org: bool,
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

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct DevToken {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    /// The one project it's for, or `BY_ROLES`.
    pub project: Option<String>,
}

/// Saved as the project of a token that has roles. It isn't a valid project, so older servers refuse the token.
pub const BY_ROLES: &str = "*";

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
pub struct ServiceAccess {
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct DeployedService {
    pub name: String,
    pub background: bool,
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

pub trait Hosting {
    fn delete_visit(&self, token_hash: &[u8]) -> impl Future<Output = Result<()>> + Send;
    fn prune_visits(&self) -> impl Future<Output = Result<()>> + Send;
    fn add_member(&self, email: &str, role: &str, linux_user: &str) -> impl Future<Output = Result<bool>> + Send;
    fn add_org_member(
        &self,
        email: &str,
        role: &str,
        linux_user: &str,
        account_id: &str,
    ) -> impl Future<Output = Result<bool>> + Send;
    fn save_link(
        &self,
        server_id: &str,
        account_id: &str,
        email: &str,
        address: &str,
    ) -> impl Future<Output = Result<()>> + Send;
    fn delete_link(&self) -> impl Future<Output = Result<()>> + Send;
    fn set_access(&self, on: bool) -> impl Future<Output = Result<()>> + Send;
    fn set_local(&self, on: bool) -> impl Future<Output = Result<()>> + Send;
    fn visit(
        &self,
        token_hash: &[u8],
        host: &str,
    ) -> impl Future<Output = Result<Option<(String, Option<i64>)>>> + Send;
    fn save_visit(
        &self,
        token_hash: &[u8],
        host: &str,
        ttl: Duration,
        account_id: &str,
        auth_at: Option<i64>,
    ) -> impl Future<Output = Result<()>> + Send;
    fn service_access(&self) -> impl Future<Output = Result<Vec<ServiceAccess>>> + Send;
    fn secure_port(&self, name: &str) -> impl Future<Output = Result<Option<u16>>> + Send;
    fn set_secure_port(&self, name: &str, port: u16) -> impl Future<Output = Result<()>> + Send;
    fn set_service_access(&self, service: &ServiceAccess) -> impl Future<Output = Result<()>> + Send;
    fn backup_target(&self) -> impl Future<Output = Result<Option<BackupTarget>>> + Send;
    fn set_backup_target(&self, target: Option<&BackupTarget>) -> impl Future<Output = Result<()>> + Send;
    fn backup_copies(&self) -> impl Future<Output = Result<u8>> + Send;
    fn set_backup_copies(&self, copies: u8) -> impl Future<Output = Result<()>> + Send;
    fn forget_service(&self, name: &str) -> impl Future<Output = Result<()>> + Send;
    fn deployed(&self) -> impl Future<Output = Result<Vec<DeployedService>>> + Send;
    fn set_deployed(&self, deployed: &DeployedService) -> impl Future<Output = Result<()>> + Send;
    fn installs(&self) -> impl Future<Output = Result<Vec<Install>>> + Send;
    fn save_install(&self, install: &Install) -> impl Future<Output = Result<()>> + Send;
    fn forget_origin(&self, name: &str, install: bool, deployed: bool) -> impl Future<Output = Result<()>> + Send;
    fn dev_tokens(&self) -> impl Future<Output = Result<Vec<DevToken>>> + Send;
    fn add_dev_token(&self, name: &str, token_hash: &[u8], project: Option<&str>) -> impl Future<Output = Result<DevToken>> + Send;
    fn use_dev_token(&self, token_hash: &[u8]) -> impl Future<Output = Result<Option<DevToken>>> + Send;
    fn dev_token(&self, id: &str) -> impl Future<Output = Result<Option<DevToken>>> + Send;
    fn delete_dev_token(&self, id: &str) -> impl Future<Output = Result<bool>> + Send;
    fn file_passwords(&self, user_id: &str) -> impl Future<Output = Result<Vec<FilePassword>>> + Send;
    fn add_file_password(
        &self,
        user: &User,
        name: &str,
        password_hash: &[u8],
    ) -> impl Future<Output = Result<FilePassword>> + Send;
    fn file_login(&self, password_hash: &[u8]) -> impl Future<Output = Result<Option<FileLogin>>> + Send;
    fn used_file_password(&self, id: &str) -> impl Future<Output = Result<()>> + Send;
    fn delete_file_password(&self, user_id: &str, id: &str) -> impl Future<Output = Result<bool>> + Send;
    fn members(&self) -> impl Future<Output = Result<Vec<Member>>> + Send;
    fn remove_member(&self, email: &str) -> impl Future<Output = Result<bool>> + Send;
    fn set_member_role(&self, email: &str, role: &str) -> impl Future<Output = Result<bool>> + Send;
    fn set_member_account(&self, email: &str, linux_user: &str) -> impl Future<Output = Result<()>> + Send;
    fn member(&self, account_id: &str) -> impl Future<Output = Result<Option<Member>>> + Send;
    fn claim_member(&self, email: &str, account_id: &str) -> impl Future<Output = Result<Option<Member>>> + Send;
    fn link(&self) -> impl Future<Output = Result<Option<Link>>> + Send;
}

impl Hosting for Store {
    async fn prune_visits(&self) -> Result<()> {
        let pruned = sqlx::query("DELETE FROM visits WHERE expires_at <= unixepoch()")
            .execute(&self.pool())
            .await?;
        if pruned.rows_affected() > 0 {
            self.touched_all("visits");
        }
        sqlx::query(
            "DELETE FROM service_cookies WHERE expires_at <= unixepoch()
                OR visit_hash NOT IN (SELECT token_hash FROM visits)",
        )
        .execute(&self.pool())
        .await?;
        Ok(())
    }

    async fn delete_visit(&self, token_hash: &[u8]) -> Result<()> {
        sqlx::query("DELETE FROM visits WHERE token_hash = $1")
            .bind(token_hash)
            .execute(&self.pool())
            .await?;
        self.touched("visits", "token_hash", token_hash);
        sqlx::query("DELETE FROM service_cookies WHERE visit_hash = $1")
            .bind(token_hash)
            .execute(&self.pool())
            .await?;
        Ok(())
    }

    async fn add_member(&self, email: &str, role: &str, linux_user: &str) -> Result<bool> {
        let added = sqlx::query(
            "INSERT INTO members (email, role, linux_user, invited_at)
             VALUES ($1, $2, $3, unixepoch()) ON CONFLICT DO NOTHING",
        )
        .bind(email)
        .bind(role)
        .bind(linux_user)
        .execute(&self.pool())
        .await?
        .rows_affected()
            > 0;
        self.touched("members", "email", email);
        Ok(added)
    }

    async fn add_org_member(
        &self,
        email: &str,
        role: &str,
        linux_user: &str,
        account_id: &str,
    ) -> Result<bool> {
        let added = sqlx::query(
            "INSERT INTO members (email, role, linux_user, invited_at, account_id, via_org)
             VALUES ($1, $2, $3, unixepoch(), $4, 1) ON CONFLICT DO NOTHING",
        )
        .bind(email)
        .bind(role)
        .bind(linux_user)
        .bind(account_id)
        .execute(&self.pool())
        .await?
        .rows_affected()
            > 0;
        self.touched("members", "email", email);
        Ok(added)
    }

    async fn save_link(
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
        .execute(&self.pool())
        .await?;
        self.touched("link", "id", 1);
        Ok(())
    }

    async fn delete_link(&self) -> Result<()> {
        for sql in [
            "DELETE FROM link",
            "DELETE FROM visits",
            "DELETE FROM members",
            "DELETE FROM org_roles",
            "DELETE FROM org_people",
            "DELETE FROM grants WHERE subject LIKE 'org:%'",
        ] {
            sqlx::query(sql).execute(&self.pool()).await?;
        }
        self.touched("link", "id", 1);
        for table in ["members", "visits", "org_roles", "org_people", "grants"] {
            self.touched_all(table);
        }
        Ok(())
    }

    async fn set_access(&self, on: bool) -> Result<()> {
        sqlx::query("UPDATE link SET access = $1")
            .bind(on)
            .execute(&self.pool())
            .await?;
        if !on {
            sqlx::query("DELETE FROM visits WHERE host NOT LIKE '%.ts.net'")
                .execute(&self.pool())
                .await?;
            self.touched_all("visits");
        }
        self.touched("link", "id", 1);
        Ok(())
    }

    async fn set_local(&self, on: bool) -> Result<()> {
        sqlx::query("UPDATE link SET local = $1")
            .bind(on)
            .execute(&self.pool())
            .await?;
        self.touched("link", "id", 1);
        Ok(())
    }

    async fn visit(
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
        .fetch_optional(&self.pool())
        .await?)
    }

    async fn save_visit(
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
        .execute(&self.pool())
        .await?;
        self.touched("visits", "token_hash", token_hash);
        Ok(())
    }

    async fn service_access(&self) -> Result<Vec<ServiceAccess>> {
        Ok(
            sqlx::query_as("SELECT name, port, public, local, embed, screen FROM service_access")
                .fetch_all(&self.pool())
                .await?,
        )
    }

    async fn secure_port(&self, name: &str) -> Result<Option<u16>> {
        let port: Option<Option<u16>> =
            sqlx::query_scalar("SELECT secure_port FROM service_access WHERE name = $1")
                .bind(name)
                .fetch_optional(&self.pool())
                .await?;
        Ok(port.flatten())
    }

    async fn set_secure_port(&self, name: &str, port: u16) -> Result<()> {
        sqlx::query("UPDATE service_access SET secure_port = $2 WHERE name = $1")
            .bind(name)
            .bind(port)
            .execute(&self.pool())
            .await?;
        Ok(())
    }

    async fn set_service_access(&self, service: &ServiceAccess) -> Result<()> {
        sqlx::query(
            "INSERT INTO service_access (name, port, public, local, embed, screen)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (name) DO UPDATE
             SET port = $2, public = $3, local = $4, embed = $5, screen = $6",
        )
        .bind(&service.name)
        .bind(service.port)
        .bind(service.public)
        .bind(service.local)
        .bind(service.embed)
        .bind(service.screen)
        .execute(&self.pool())
        .await?;
        Ok(())
    }

    async fn backup_target(&self) -> Result<Option<BackupTarget>> {
        Ok(sqlx::query_as(
            "SELECT endpoint, region, bucket, prefix, path_style FROM backup_target",
        )
        .fetch_optional(&self.pool())
        .await?)
    }

    async fn set_backup_target(&self, target: Option<&BackupTarget>) -> Result<()> {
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
                .execute(&self.pool())
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM backup_target")
                    .execute(&self.pool())
                    .await?;
            }
        }
        self.touched("backup_target", "id", 1);
        Ok(())
    }

    async fn backup_copies(&self) -> Result<u8> {
        let saved: Option<i64> = sqlx::query_scalar("SELECT copies FROM backup_schedule")
            .fetch_optional(&self.pool())
            .await?;
        Ok(saved.map_or(2, |copies| copies.clamp(0, 10) as u8))
    }

    async fn set_backup_copies(&self, copies: u8) -> Result<()> {
        sqlx::query(
            "INSERT INTO backup_schedule (id, enabled, hour, copies) VALUES (1, 1, 3, $1)
             ON CONFLICT (id) DO UPDATE SET copies = $1",
        )
        .bind(i64::from(copies))
        .execute(&self.pool())
        .await?;
        self.touched("backup_schedule", "id", 1);
        Ok(())
    }

    async fn forget_service(&self, name: &str) -> Result<()> {
        for query in [
            "DELETE FROM service_access WHERE name = $1",
            "DELETE FROM service_installs WHERE name = $1",
            "DELETE FROM deployed WHERE name = $1",
        ] {
            sqlx::query(query).bind(name).execute(&self.pool()).await?;
        }
        Ok(())
    }

    async fn deployed(&self) -> Result<Vec<DeployedService>> {
        Ok(
            sqlx::query_as("SELECT name, background, revision FROM deployed")
                .fetch_all(&self.pool())
                .await?,
        )
    }

    async fn set_deployed(&self, deployed: &DeployedService) -> Result<()> {
        sqlx::query(
            "INSERT INTO deployed (name, background, revision) VALUES ($1, $2, $3)
             ON CONFLICT (name) DO UPDATE SET background = excluded.background, revision = excluded.revision",
        )
        .bind(&deployed.name)
        .bind(deployed.background)
        .bind(&deployed.revision)
        .execute(&self.pool())
        .await?;
        Ok(())
    }

    async fn installs(&self) -> Result<Vec<Install>> {
        Ok(
            sqlx::query_as("SELECT name, version, port, secrets, settings FROM service_installs")
                .fetch_all(&self.pool())
                .await?,
        )
    }

    async fn save_install(&self, install: &Install) -> Result<()> {
        sqlx::query(
            "INSERT INTO service_installs (name, version, port, secrets, settings)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (name) DO UPDATE
             SET version = $2, port = $3, secrets = $4, settings = $5",
        )
        .bind(&install.name)
        .bind(&install.version)
        .bind(install.port)
        .bind(&install.secrets)
        .bind(&install.settings)
        .execute(&self.pool())
        .await?;
        Ok(())
    }

    async fn forget_origin(&self, name: &str, install: bool, deployed: bool) -> Result<()> {
        if install {
            sqlx::query("DELETE FROM service_installs WHERE name = $1")
                .bind(name)
                .execute(&self.pool())
                .await?;
        }
        if deployed {
            sqlx::query("DELETE FROM deployed WHERE name = $1")
                .bind(name)
                .execute(&self.pool())
                .await?;
        }
        Ok(())
    }

    async fn dev_tokens(&self) -> Result<Vec<DevToken>> {
        Ok(sqlx::query_as(
            "SELECT id, name, created_at, last_used_at, project FROM dev_tokens ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool())
        .await?)
    }

    async fn add_dev_token(
        &self,
        name: &str,
        token_hash: &[u8],
        project: Option<&str>,
    ) -> Result<DevToken> {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO dev_tokens (id, name, token_hash, created_at, project) VALUES ($1, $2, $3, unixepoch(), $4)",
        )
        .bind(&id)
        .bind(name)
        .bind(token_hash)
        .bind(project)
        .execute(&self.pool())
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
                project: project.map(str::to_owned),
            }))
    }

    async fn use_dev_token(&self, token_hash: &[u8]) -> Result<Option<DevToken>> {
        let used = sqlx::query_as(
            "UPDATE dev_tokens SET last_used_at = unixepoch() WHERE token_hash = $1
             RETURNING id, name, created_at, last_used_at, project",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool())
        .await?;
        self.touched("dev_tokens", "token_hash", token_hash);
        Ok(used)
    }

    async fn dev_token(&self, id: &str) -> Result<Option<DevToken>> {
        Ok(sqlx::query_as(
            "SELECT id, name, created_at, last_used_at, project FROM dev_tokens WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool())
        .await?)
    }

    async fn delete_dev_token(&self, id: &str) -> Result<bool> {
        let done = sqlx::query("DELETE FROM dev_tokens WHERE id = $1")
            .bind(id)
            .execute(&self.pool())
            .await?;
        self.touched("dev_tokens", "id", id);
        Ok(done.rows_affected() == 1)
    }

    async fn file_passwords(&self, user_id: &str) -> Result<Vec<FilePassword>> {
        Ok(sqlx::query_as(
            "SELECT id, name, created_at, last_used_at FROM file_passwords
             WHERE user_id = $1 ORDER BY created_at DESC",
        )
        .bind(user_id)
        .fetch_all(&self.pool())
        .await?)
    }

    async fn add_file_password(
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
        .fetch_one(&self.pool())
        .await
        .inspect(|_| self.touched("file_passwords", "id", id.as_str()))?)
    }

    async fn file_login(&self, password_hash: &[u8]) -> Result<Option<FileLogin>> {
        Ok(sqlx::query_as(
            "SELECT id, user_id, username FROM file_passwords WHERE password_hash = $1",
        )
        .bind(password_hash)
        .fetch_optional(&self.pool())
        .await?)
    }

    async fn used_file_password(&self, id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE file_passwords SET last_used_at = unixepoch()
             WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < unixepoch() - 60)",
        )
        .bind(id)
        .execute(&self.pool())
        .await?;
        self.touched("file_passwords", "id", id);
        Ok(())
    }

    async fn delete_file_password(&self, user_id: &str, id: &str) -> Result<bool> {
        let done = sqlx::query("DELETE FROM file_passwords WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool())
            .await?;
        self.touched("file_passwords", "id", id);
        Ok(done.rows_affected() == 1)
    }

    async fn members(&self) -> Result<Vec<Member>> {
        Ok(sqlx::query_as(
            "SELECT email, account_id, role, linux_user, invited_at, via_org FROM members
             ORDER BY invited_at",
        )
        .fetch_all(&self.pool())
        .await?)
    }

    async fn remove_member(&self, email: &str) -> Result<bool> {
        let mut tx = self.pool().begin().await?;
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
                "DELETE FROM org_people WHERE account_id = $1",
            ] {
                sqlx::query(sql).bind(account).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        self.touched("members", "email", email);
        if let Some(Some(account)) = &account {
            self.touched_person(account);
            self.touched("visits", "account_id", account.as_str());
            self.touched("org_people", "account_id", account.as_str());
        }
        Ok(account.is_some())
    }

    async fn set_member_role(&self, email: &str, role: &str) -> Result<bool> {
        let changed = sqlx::query("UPDATE members SET role = $2 WHERE email = $1")
            .bind(email)
            .bind(role)
            .execute(&self.pool())
            .await?
            .rows_affected()
            > 0;
        self.touched("members", "email", email);
        Ok(changed)
    }

    async fn set_member_account(&self, email: &str, linux_user: &str) -> Result<()> {
        sqlx::query("UPDATE members SET linux_user = $2 WHERE email = $1")
            .bind(email)
            .bind(linux_user)
            .execute(&self.pool())
            .await?;
        self.touched("members", "email", email);
        Ok(())
    }

    async fn member(&self, account_id: &str) -> Result<Option<Member>> {
        Ok(sqlx::query_as(
            "SELECT email, account_id, role, linux_user, invited_at, via_org FROM members
             WHERE account_id = $1",
        )
        .bind(account_id)
        .fetch_optional(&self.pool())
        .await?)
    }

    async fn claim_member(&self, email: &str, account_id: &str) -> Result<Option<Member>> {
        Ok(sqlx::query_as(
            "UPDATE members SET account_id = $2 WHERE email = $1 AND account_id IS NULL
             RETURNING email, account_id, role, linux_user, invited_at, via_org",
        )
        .bind(email)
        .bind(account_id)
        .fetch_optional(&self.pool())
        .await
        .inspect(|_| self.touched("members", "email", email))?)
    }

    async fn link(&self) -> Result<Option<Link>> {
        Ok(sqlx::query_as(
            "SELECT server_id, account_id, account_email, address, linked_at, access, local FROM link",
        )
        .fetch_optional(&self.pool())
        .await?)
    }

}

#[cfg(test)]
mod tests {
    #[test]
    fn server_migrations_stay_clear_of_core_ones() {
        let versions = |dir: &str| -> Vec<i64> {
            std::fs::read_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir))
                .unwrap()
                .map(|entry| {
                    let name = entry.unwrap().file_name().into_string().unwrap();
                    name.split('_').next().unwrap().parse().unwrap()
                })
                .collect()
        };
        assert!(versions("../innos-core/migrations").iter().all(|v| *v < 1000));
        assert!(versions("migrations").iter().all(|v| *v > 1000));
    }
}
