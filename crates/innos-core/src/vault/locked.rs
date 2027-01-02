use std::collections::{BTreeMap, BTreeSet};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Key, PERSON, Vaults, bad, hybrid::{self, Public, b64}, now};
use crate::{
    error::{AppError, Result},
    store::User,
};

const MAX_ITEM: usize = 256 * 1024;
const MAX_ITEMS: usize = 20_000;
const MAX_RING: usize = 16 * 1024;
const SALT: usize = 16;

#[derive(Clone, Serialize, Deserialize)]
pub struct PasswordLock {
    #[serde(with = "b64")]
    pub salt: Vec<u8>,
    #[serde(with = "b64")]
    pub sealed: Vec<u8>,
}

#[derive(Serialize)]
pub struct Keyring {
    pub public: Public,
    #[serde(with = "b64")]
    pub ring: Vec<u8>,
    pub password: Option<PasswordLock>,
    pub cloud: Option<String>,
}

#[derive(Serialize)]
pub struct KeyringView {
    pub person: String,
    pub keyring: Option<Keyring>,
    pub changed: bool,
    pub cloud_id: Option<String>,
    pub linked: bool,
}

#[derive(Deserialize)]
pub struct NewKeyring {
    pub public: Public,
    #[serde(with = "b64")]
    pub ring: Vec<u8>,
    #[serde(default)]
    pub password: Option<PasswordLock>,
}

#[derive(Serialize)]
pub struct CloudKey {
    pub account_id: String,
    pub public: Public,
    pub cloud_id: String,
}

#[derive(Serialize)]
pub struct Unlock {
    pub id: String,
    pub url: String,
    pub expires_at: u64,
    pub cloud_id: String,
}

#[derive(Serialize)]
pub struct UnlockStatus {
    pub status: &'static str,
    #[serde(with = "b64::option", skip_serializing_if = "Option::is_none")]
    pub sealed: Option<Vec<u8>>,
}

#[derive(Serialize)]
pub struct Waiting {
    pub person: String,
    pub public: Public,
}

#[derive(Serialize)]
pub struct LockedView {
    pub id: String,
    pub name: String,
    pub title: String,
    pub personal: bool,
    pub members: Vec<String>,
    #[serde(with = "b64::option")]
    pub wrap: Option<Vec<u8>>,
    pub rotate: bool,
    pub keyed: bool,
    pub people: Vec<Waiting>,
    pub missing: Vec<String>,
    pub items: usize,
}

#[derive(Deserialize)]
pub struct Wraps {
    pub wraps: BTreeMap<String, Sealed>,
}

#[derive(Deserialize)]
pub struct Rotation {
    pub wraps: BTreeMap<String, Sealed>,
    #[serde(default)]
    pub items: BTreeMap<String, Sealed>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sealed(#[serde(with = "b64")] pub Vec<u8>);

#[derive(Serialize, sqlx::FromRow)]
pub struct SealedItem {
    #[sqlx(rename = "item")]
    pub id: String,
    #[serde(with = "b64")]
    pub sealed: Vec<u8>,
    pub updated_at: i64,
    pub updated_by: String,
}

#[derive(sqlx::FromRow)]
struct KeyringRow {
    public_key: Vec<u8>,
    ring: Vec<u8>,
    password_salt: Option<Vec<u8>>,
    password_ring: Option<Vec<u8>>,
    cloud_id: String,
    cloud_account: Option<String>,
}

#[derive(sqlx::FromRow)]
struct LockedRow {
    id: String,
    owner: Option<String>,
    named: Option<String>,
    rotate: bool,
}

struct Access {
    row: LockedRow,
    title: String,
    members: BTreeSet<String>,
}

pub fn wrap_context(vault: &str, person: &str) -> String {
    innos_seal::context::wrap(vault, person)
}

fn not_found() -> AppError {
    AppError::Api(StatusCode::NOT_FOUND, "no_vault")
}

fn no_keyring() -> AppError {
    AppError::Api(StatusCode::CONFLICT, "no_keyring")
}

fn check_wrap(sealed: &[u8]) -> Result<()> {
    if sealed.len() < hybrid::MIN_SEALED || sealed.len() > 1024 + hybrid::MIN_SEALED {
        return Err(bad("invalid_sealed_key"));
    }
    Ok(())
}

fn check_item_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(bad("invalid_item"));
    }
    Ok(())
}

fn check_item(sealed: &[u8]) -> Result<()> {
    if sealed.len() < 28 || sealed.len() > MAX_ITEM {
        return Err(bad("invalid_item"));
    }
    Ok(())
}

fn check_lock(lock: &PasswordLock) -> Result<()> {
    if lock.salt.len() != SALT || lock.sealed.len() < 28 || lock.sealed.len() > 256 {
        return Err(bad("invalid_password_lock"));
    }
    Ok(())
}

pub(super) async fn insert_named<'e>(
    db: impl sqlx::SqliteExecutor<'e>,
    name: &str,
) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO locked_vaults (id, named, created_at) VALUES ($1, $2, $3)")
        .bind(&id)
        .bind(name)
        .bind(now())
        .execute(db)
        .await?;
    Ok(id)
}

impl Vaults {
    async fn keyring_row(&self, person: &str) -> Result<Option<KeyringRow>> {
        Ok(sqlx::query_as(
            "SELECT public_key, ring, password_salt, password_ring, cloud_id, cloud_account
             FROM keyrings WHERE user_id = $1",
        )
        .bind(person)
        .fetch_optional(self.pool())
        .await?)
    }

    pub async fn keyring(&self, user: &User) -> Result<KeyringView> {
        let row = self.keyring_row(&user.id).await?;
        let linked = match self.link.get() {
            Some(link) => link.account_key(&user.id).await.is_ok_and(|key| key.is_some()),
            None => false,
        };
        let keyring = match &row {
            Some(row) => Some(Keyring {
                public: Public::new(row.public_key.clone())?,
                ring: row.ring.clone(),
                password: match (&row.password_salt, &row.password_ring) {
                    (Some(salt), Some(sealed)) => Some(PasswordLock {
                        salt: salt.clone(),
                        sealed: sealed.clone(),
                    }),
                    _ => None,
                },
                cloud: row.cloud_account.as_ref().map(|_| row.cloud_id.clone()),
            }),
            None => None,
        };
        let changed = self.relocks.lock().unwrap().contains_key(&user.id);
        Ok(KeyringView {
            person: user.id.clone(),
            keyring,
            changed,
            cloud_id: row.map(|row| row.cloud_id),
            linked,
        })
    }

    pub async fn create_keyring(&self, user: &User, new: NewKeyring) -> Result<String> {
        if self.keyring_row(&user.id).await?.is_some() {
            return Err(AppError::Api(StatusCode::CONFLICT, "keyring_exists"));
        }
        if new.ring.len() < 28 || new.ring.len() > MAX_RING {
            return Err(bad("invalid_keyring"));
        }
        if let Some(lock) = &new.password {
            check_lock(lock)?;
        }
        let cloud_id = Uuid::new_v4().to_string();
        let at = now();
        let mut tx = self.pool().begin().await?;
        sqlx::query(
            "INSERT INTO keyrings (user_id, public_key, ring, password_salt, password_ring, cloud_id, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $7)",
        )
        .bind(&user.id)
        .bind(new.public.bytes())
        .bind(&new.ring)
        .bind(new.password.as_ref().map(|lock| lock.salt.clone()))
        .bind(new.password.as_ref().map(|lock| lock.sealed.clone()))
        .bind(&cloud_id)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        let personal: Option<String> =
            sqlx::query_scalar("SELECT id FROM locked_vaults WHERE owner = $1")
                .bind(&user.id)
                .fetch_optional(&mut *tx)
                .await?;
        let personal = match personal {
            Some(id) => id,
            None => {
                let id = Uuid::new_v4().to_string();
                sqlx::query("INSERT INTO locked_vaults (id, owner, created_at) VALUES ($1, $2, $3)")
                    .bind(&id)
                    .bind(&user.id)
                    .bind(at)
                    .execute(&mut *tx)
                    .await?;
                id
            }
        };
        tx.commit().await?;
        self.store().touched("keyrings", "user_id", user.id.as_str());
        self.store().touched("locked_vaults", "id", personal.as_str());
        if self.people_sealed() {
            self.seal_apps_vault(&user.id).await?;
        }
        Ok(cloud_id)
    }

    pub fn seal_people(&self) {
        self.person_sealed
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn seals_people(&self) -> bool {
        self.people_sealed()
    }

    pub(super) fn people_sealed(&self) -> bool {
        self.person_sealed.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(super) fn held(&self, kind: &str) -> bool {
        kind != PERSON || !self.people_sealed()
    }

    pub(super) async fn sealed_vaults(&self) -> Result<BTreeSet<String>> {
        if !self.people_sealed() {
            return Ok(BTreeSet::new());
        }
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM vaults WHERE kind = $1")
            .bind(PERSON)
            .fetch_all(self.pool())
            .await?;
        Ok(ids.into_iter().collect())
    }

    pub(super) async fn keyring_public(&self, person: &str) -> Result<Option<Public>> {
        match self.keyring_row(person).await? {
            Some(row) => Ok(Some(Public::new(row.public_key)?)),
            None => Ok(None),
        }
    }

    async fn seal_apps_vault(&self, person: &str) -> Result<()> {
        let public = self.keyring_public(person).await?.ok_or_else(no_keyring)?;
        let (id, key) = match self.vault_for(PERSON, person.to_owned(), true).await {
            Ok(found) => found,
            Err(_) => {
                self.forget_owner(PERSON, person).await?;
                self.vault_for(PERSON, person.to_owned(), true).await?
            }
        };
        super::insert_keyring_wrap(self.pool(), &id, person, &public, &key).await?;
        self.store().touched("locked_keys", "vault_id", id.as_str());
        Ok(())
    }

    pub async fn sign_in_keyring(&self, user: &User, password: &str) -> Result<()> {
        if !self.people_sealed() {
            return Ok(());
        }
        let Some(row) = self.keyring_row(&user.id).await? else {
            let keys = innos_seal::Keys::generate().map_err(AppError::internal)?;
            let ring: [u8; 32] = innos_seal::random().map_err(AppError::internal)?;
            let sealed = innos_seal::seal_box(&ring, &keys.to_bytes(), &innos_seal::context::ring(&user.id))
                .map_err(AppError::internal)?;
            let lock = self.password_lock(&user.id, password, &ring)?;
            self.create_keyring(
                user,
                NewKeyring {
                    public: Public::new(keys.public.bytes().to_vec())?,
                    ring: sealed,
                    password: Some(lock),
                },
            )
            .await?;
            self.rings.lock().unwrap().insert(user.id.clone(), ring);
            if let Err(error) = self.cloud_ring(user, &ring).await {
                tracing::debug!(%error, "innaticalID unlock wasn't turned on for a new keyring");
            }
            return Ok(());
        };
        let ring = match (&row.password_salt, &row.password_ring) {
            (Some(salt), Some(sealed)) => {
                let key = self.lock_key(password, salt)?;
                innos_seal::open_box(&key, sealed, &innos_seal::context::password(&user.id))
                    .ok()
                    .and_then(|ring| <[u8; 32]>::try_from(ring).ok())
            }
            _ => None,
        };
        match ring {
            Some(ring) => self.adopt_ring(user, ring).await,
            None => {
                let salt: [u8; 16] = innos_seal::random().map_err(AppError::internal)?;
                let key = self.lock_key(password, &salt)?;
                self.relocks.lock().unwrap().insert(user.id.clone(), (salt, key));
                Ok(())
            }
        }
    }

    pub async fn adopt_ring(&self, user: &User, ring: [u8; 32]) -> Result<()> {
        if !self.people_sealed() {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "no_keyring_session"));
        }
        let row = self.keyring_row(&user.id).await?.ok_or_else(no_keyring)?;
        let opened = innos_seal::open_box(&ring, &row.ring, &innos_seal::context::ring(&user.id))
            .map_err(|_| bad("wrong_keyring_key"))?;
        let keys = innos_seal::Keys::from_bytes(&opened).map_err(AppError::internal)?;
        let relock = self.relocks.lock().unwrap().remove(&user.id);
        if let Some((salt, key)) = relock {
            let sealed = innos_seal::seal_box(&key, &ring, &innos_seal::context::password(&user.id))
                .map_err(AppError::internal)?;
            self.set_keyring_password(
                user,
                Some(PasswordLock {
                    salt: salt.to_vec(),
                    sealed,
                }),
            )
            .await?;
        }
        self.rings.lock().unwrap().insert(user.id.clone(), ring);
        self.open_apps_with(&user.id, &keys).await
    }

    fn lock_key(&self, password: &str, salt: &[u8]) -> Result<[u8; 32]> {
        let stretched = innos_seal::password_key(password, salt).map_err(AppError::internal)?;
        let device = hybrid::derive(&self.keys()?.to_bytes()?, "innos-ring/device", b"")?;
        Ok(innos_seal::derive(
            &[stretched, device].concat(),
            "innos-ring/device-password",
            salt,
        ))
    }

    fn password_lock(&self, person: &str, password: &str, ring: &[u8; 32]) -> Result<PasswordLock> {
        let salt: [u8; 16] = innos_seal::random().map_err(AppError::internal)?;
        let key = self.lock_key(password, &salt)?;
        Ok(PasswordLock {
            salt: salt.to_vec(),
            sealed: innos_seal::seal_box(&key, ring, &innos_seal::context::password(person))
                .map_err(AppError::internal)?,
        })
    }

    pub async fn open_keyring(&self, user: &User, password: &str) -> Result<[u8; 32]> {
        if !self.people_sealed() {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "no_keyring_session"));
        }
        if self.session_ring(user).is_none() {
            self.sign_in_keyring(user, password).await?;
        }
        self.session_ring(user)
            .ok_or(AppError::Api(StatusCode::CONFLICT, "keyring_password_changed"))
    }

    pub async fn previous_password(&self, user: &User, password: &str) -> Result<[u8; 32]> {
        if !self.people_sealed() {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "no_keyring_session"));
        }
        let row = self.keyring_row(&user.id).await?.ok_or_else(no_keyring)?;
        let wrong = || AppError::Api(StatusCode::UNAUTHORIZED, "invalid_credentials");
        let (Some(salt), Some(sealed)) = (&row.password_salt, &row.password_ring) else {
            return Err(wrong());
        };
        let key = self.lock_key(password, salt)?;
        let ring: [u8; 32] = innos_seal::open_box(&key, sealed, &innos_seal::context::password(&user.id))
            .ok()
            .and_then(|ring| ring.try_into().ok())
            .ok_or_else(wrong)?;
        self.adopt_ring(user, ring).await?;
        Ok(ring)
    }

    /// Keeps the keyring opening with someone's sign-in password when they change it.
    pub async fn change_password(&self, user: &User, current: &str, password: &str) -> Result<()> {
        if !self.people_sealed() {
            return Ok(());
        }
        let Some(KeyringRow { password_salt: Some(salt), password_ring: Some(sealed), .. }) = self.keyring_row(&user.id).await? else {
            return Ok(());
        };
        let key = self.lock_key(current, &salt)?;
        let ring = innos_seal::open_box(&key, &sealed, &innos_seal::context::password(&user.id))
            .ok()
            .and_then(|ring| <[u8; 32]>::try_from(ring).ok());
        let Some(ring) = ring else {
            return Ok(());
        };
        let lock = self.password_lock(&user.id, password, &ring)?;
        self.set_keyring_password(user, Some(lock)).await
    }

    pub fn session_ring(&self, user: &User) -> Option<[u8; 32]> {
        self.rings.lock().unwrap().get(&user.id).copied()
    }

    async fn open_apps_with(&self, person: &str, keys: &innos_seal::Keys) -> Result<()> {
        let Some(row) = self.row_for(PERSON, person).await? else {
            return self.seal_apps_vault(person).await;
        };
        if self.opened(&row.id).is_some() {
            return Ok(());
        }
        let wrap: Option<Vec<u8>> = sqlx::query_scalar("SELECT sealed FROM locked_keys WHERE id = $1")
            .bind(format!("{}:{person}", row.id))
            .fetch_optional(self.pool())
            .await?;
        let opened = wrap.and_then(|wrap| keys.open(&wrap, &wrap_context(&row.id, person)).ok());
        match opened {
            Some(opened) => {
                let key: Key = self.verified(&row.id, &opened).await?;
                self.open
                    .write()
                    .unwrap()
                    .insert(row.id, std::sync::Arc::new(key));
                self.sync_soon();
                Ok(())
            }
            None => {
                self.forget_owner(PERSON, person).await?;
                self.seal_apps_vault(person).await
            }
        }
    }

    async fn cloud_ring(&self, user: &User, ring: &[u8; 32]) -> Result<()> {
        let key = self.cloud_key(user).await?;
        let public = innos_seal::Public::new(key.public.bytes().to_vec()).map_err(AppError::internal)?;
        let sealed = innos_seal::seal(&public, ring, &innos_seal::context::account(&key.cloud_id, &key.account_id))
            .map_err(AppError::internal)?;
        self.put_cloud_ring(user, sealed).await
    }

    pub async fn close_apps_vault(&self, person: &str) -> Result<()> {
        if !self.people_sealed() {
            return Ok(());
        }
        self.rings.lock().unwrap().remove(person);
        self.relocks.lock().unwrap().remove(person);
        if let Some(row) = self.row_for(PERSON, person).await? {
            self.open.write().unwrap().remove(&row.id);
        }
        Ok(())
    }

    pub async fn set_keyring_password(&self, user: &User, lock: Option<PasswordLock>) -> Result<()> {
        let row = self.keyring_row(&user.id).await?.ok_or_else(no_keyring)?;
        match &lock {
            Some(lock) => check_lock(lock)?,
            None if row.cloud_account.is_none() => {
                return Err(AppError::Api(StatusCode::CONFLICT, "only_unlock"));
            }
            None => {}
        }
        sqlx::query(
            "UPDATE keyrings SET password_salt = $2, password_ring = $3, updated_at = $4 WHERE user_id = $1",
        )
        .bind(&user.id)
        .bind(lock.as_ref().map(|lock| lock.salt.clone()))
        .bind(lock.as_ref().map(|lock| lock.sealed.clone()))
        .bind(now())
        .execute(self.pool())
        .await?;
        self.store().touched("keyrings", "user_id", user.id.as_str());
        Ok(())
    }

    pub async fn reset_keyring(&self, user: &User) -> Result<()> {
        let Some(row) = self.keyring_row(&user.id).await? else {
            return Ok(());
        };
        let personal: Option<String> =
            sqlx::query_scalar("SELECT id FROM locked_vaults WHERE owner = $1")
                .bind(&user.id)
                .fetch_optional(self.pool())
                .await?;
        let mut tx = self.pool().begin().await?;
        sqlx::query("DELETE FROM keyrings WHERE user_id = $1")
            .bind(&user.id)
            .execute(&mut *tx)
            .await?;
        let wraps: Vec<String> = sqlx::query_scalar("DELETE FROM locked_keys WHERE user_id = $1 RETURNING id")
            .bind(&user.id)
            .fetch_all(&mut *tx)
            .await?;
        let mut items: Vec<String> = Vec::new();
        if let Some(personal) = &personal {
            items = sqlx::query_scalar("DELETE FROM locked_items WHERE vault_id = $1 RETURNING id")
                .bind(personal)
                .fetch_all(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM locked_vaults WHERE id = $1")
                .bind(personal)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.store().touched("keyrings", "user_id", user.id.as_str());
        for id in wraps {
            self.store().touched("locked_keys", "id", id);
        }
        for id in items {
            self.store().touched("locked_items", "id", id);
        }
        if let Some(personal) = personal {
            self.store().touched("locked_vaults", "id", personal);
        }
        if self.people_sealed() {
            self.forget_owner(PERSON, &user.id).await?;
            self.rings.lock().unwrap().remove(&user.id);
            self.relocks.lock().unwrap().remove(&user.id);
        }
        if row.cloud_account.is_some()
            && let Some(link) = self.link.get()
        {
            link.forget_wraps(self, &[row.cloud_id]).await?;
        }
        Ok(())
    }

    pub async fn cloud_key(&self, user: &User) -> Result<CloudKey> {
        let row = self.keyring_row(&user.id).await?.ok_or_else(no_keyring)?;
        let key = self
            .link()?
            .account_key(&user.id)
            .await?
            .ok_or(AppError::Api(StatusCode::CONFLICT, "not_signed_in"))?;
        let public = Public::new(key.xwing_public_key.clone())?;
        if !self.pinned(&key.account_id, &key_hash(&public)).await? {
            return Err(AppError::Api(StatusCode::CONFLICT, "account_key_changed"));
        }
        Ok(CloudKey {
            account_id: key.account_id,
            public,
            cloud_id: row.cloud_id,
        })
    }

    pub async fn put_cloud_ring(&self, user: &User, sealed: Vec<u8>) -> Result<()> {
        check_wrap(&sealed)?;
        let row = self.keyring_row(&user.id).await?.ok_or_else(no_keyring)?;
        let link = self.link()?;
        let key = link
            .account_key(&user.id)
            .await?
            .ok_or(AppError::Api(StatusCode::CONFLICT, "not_signed_in"))?;
        let public = Public::new(key.xwing_public_key.clone())?;
        let hash = key_hash(&public);
        if !self.pinned(&key.account_id, &hash).await? {
            return Err(AppError::Api(StatusCode::CONFLICT, "account_key_changed"));
        }
        link.put_wrap(
            &user.id,
            crate::cloud::VaultWrap {
                vault_id: row.cloud_id.clone(),
                account_id: key.account_id.clone(),
                key_set_id: key.key_set_id.clone(),
                sealed,
            },
        )
        .await?;
        self.pin(&row.cloud_id, &key.account_id, &hash).await?;
        sqlx::query("UPDATE keyrings SET cloud_account = $2, updated_at = $3 WHERE user_id = $1")
            .bind(&user.id)
            .bind(&key.account_id)
            .bind(now())
            .execute(self.pool())
            .await?;
        self.store().touched("keyrings", "user_id", user.id.as_str());
        Ok(())
    }

    pub async fn start_unlock(&self, user: &User, holder: Public) -> Result<Unlock> {
        let row = self.keyring_row(&user.id).await?.ok_or_else(no_keyring)?;
        if row.cloud_account.is_none() {
            return Err(AppError::Api(StatusCode::CONFLICT, "no_cloud_unlock"));
        }
        let grant = self.link()?.start_request(&user.id, &holder, &row.cloud_id).await?;
        self.unlocks
            .lock()
            .unwrap()
            .insert(grant.id.clone(), (user.id.clone(), row.cloud_id.clone()));
        Ok(Unlock {
            id: grant.id,
            url: grant.url,
            expires_at: grant.expires_at,
            cloud_id: row.cloud_id,
        })
    }

    pub async fn unlock_status(&self, user: &User, id: &str) -> Result<UnlockStatus> {
        let cloud_id = match self.unlocks.lock().unwrap().get(id) {
            Some((owner, cloud_id)) if *owner == user.id => cloud_id.clone(),
            _ => return Err(AppError::Api(StatusCode::NOT_FOUND, "no_request")),
        };
        let status = match self.link()?.request_status(&user.id, id).await? {
            None => UnlockStatus {
                status: "pending",
                sealed: None,
            },
            Some(keys) => {
                self.unlocks.lock().unwrap().remove(id);
                match keys.into_iter().find(|(vault, _)| *vault == cloud_id) {
                    Some((_, sealed)) => UnlockStatus {
                        status: "approved",
                        sealed: Some(sealed),
                    },
                    None => UnlockStatus {
                        status: "denied",
                        sealed: None,
                    },
                }
            }
        };
        Ok(status)
    }

    async fn access(&self, user: &User, id: &str) -> Result<Access> {
        let row: LockedRow =
            sqlx::query_as("SELECT id, owner, named, rotate FROM locked_vaults WHERE id = $1")
                .bind(id)
                .fetch_optional(self.pool())
                .await?
                .ok_or_else(not_found)?;
        let (title, members) = match (&row.owner, &row.named) {
            (Some(owner), _) => ("Personal".to_owned(), BTreeSet::from([owner.clone()])),
            (None, Some(named)) => {
                let named = self.named(named).await?.ok_or_else(not_found)?;
                (named.title, named.members.0)
            }
            (None, None) => return Err(not_found()),
        };
        if !members.contains(&user.id) {
            return Err(not_found());
        }
        Ok(Access {
            row,
            title,
            members,
        })
    }

    async fn wraps_of(&self, vault: &str) -> Result<BTreeMap<String, Vec<u8>>> {
        let rows: Vec<(String, Vec<u8>)> =
            sqlx::query_as("SELECT user_id, sealed FROM locked_keys WHERE vault_id = $1")
                .bind(vault)
                .fetch_all(self.pool())
                .await?;
        Ok(rows.into_iter().collect())
    }

    async fn publics(&self, people: &BTreeSet<String>) -> Result<BTreeMap<String, Public>> {
        let mut out = BTreeMap::new();
        for person in people {
            if let Some(row) = self.keyring_row(person).await? {
                out.insert(person.clone(), Public::new(row.public_key)?);
            }
        }
        Ok(out)
    }

    async fn item_ids(&self, vault: &str) -> Result<BTreeSet<String>> {
        let ids: Vec<String> = sqlx::query_scalar("SELECT item FROM locked_items WHERE vault_id = $1")
            .bind(vault)
            .fetch_all(self.pool())
            .await?;
        Ok(ids.into_iter().collect())
    }

    pub async fn locked_vaults(&self, user: &User) -> Result<Vec<LockedView>> {
        let rows: Vec<LockedRow> = sqlx::query_as(
            "SELECT id, owner, named, rotate FROM locked_vaults ORDER BY owner IS NULL, created_at",
        )
        .fetch_all(self.pool())
        .await?;
        let mut out = Vec::new();
        for row in rows {
            let Ok(access) = self.access(user, &row.id).await else {
                continue;
            };
            let mut wraps = self.wraps_of(&row.id).await?;
            let publics = self.publics(&access.members).await?;
            let missing = publics
                .keys()
                .filter(|person| !wraps.contains_key(*person))
                .cloned()
                .collect();
            let people = publics
                .into_iter()
                .map(|(person, public)| Waiting { person, public })
                .collect();
            out.push(LockedView {
                name: match &row.named {
                    Some(named) => named.clone(),
                    None => "personal".into(),
                },
                personal: row.owner.is_some(),
                title: access.title,
                members: access.members.into_iter().collect(),
                keyed: !wraps.is_empty(),
                wrap: wraps.remove(&user.id),
                rotate: row.rotate,
                people,
                missing,
                items: self.item_ids(&row.id).await?.len(),
                id: row.id,
            });
        }
        Ok(out)
    }

    pub async fn add_locked_keys(&self, user: &User, id: &str, wraps: Wraps) -> Result<()> {
        let access = self.access(user, id).await?;
        let have = self.wraps_of(id).await?;
        if !have.contains_key(&user.id) {
            return Err(AppError::Api(StatusCode::CONFLICT, "no_vault_key"));
        }
        let publics = self.publics(&access.members).await?;
        for (person, sealed) in &wraps.wraps {
            check_wrap(&sealed.0)?;
            if !publics.contains_key(person) || have.contains_key(person) {
                return Err(bad("unknown_person"));
            }
        }
        for (person, sealed) in wraps.wraps {
            self.insert_locked_key(id, &person, &sealed.0).await?;
        }
        Ok(())
    }

    async fn insert_locked_key(&self, vault: &str, person: &str, sealed: &[u8]) -> Result<()> {
        let key = format!("{vault}:{person}");
        sqlx::query(
            "INSERT INTO locked_keys (id, vault_id, user_id, sealed) VALUES ($1, $2, $3, $4)
             ON CONFLICT (id) DO UPDATE SET sealed = excluded.sealed",
        )
        .bind(&key)
        .bind(vault)
        .bind(person)
        .bind(sealed)
        .execute(self.pool())
        .await?;
        self.store().touched("locked_keys", "id", key);
        Ok(())
    }

    pub async fn rotate_locked(&self, user: &User, id: &str, rotation: Rotation) -> Result<()> {
        let access = self.access(user, id).await?;
        let have = self.wraps_of(id).await?;
        if !have.is_empty() && !access.row.rotate {
            return Err(AppError::Api(StatusCode::CONFLICT, "no_rotation_needed"));
        }
        if !have.is_empty() && !have.contains_key(&user.id) {
            return Err(AppError::Api(StatusCode::CONFLICT, "no_vault_key"));
        }
        if !rotation.wraps.contains_key(&user.id) {
            return Err(bad("missing_own_key"));
        }
        let publics = self.publics(&access.members).await?;
        for (person, sealed) in &rotation.wraps {
            check_wrap(&sealed.0)?;
            if !publics.contains_key(person) {
                return Err(bad("unknown_person"));
            }
        }
        let items = self.item_ids(id).await?;
        if rotation.items.keys().cloned().collect::<BTreeSet<_>>() != items {
            return Err(AppError::Api(StatusCode::CONFLICT, "items_changed"));
        }
        for sealed in rotation.items.values() {
            check_item(&sealed.0)?;
        }
        let at = now();
        let mut tx = self.pool().begin().await?;
        let old: Vec<String> = sqlx::query_scalar("DELETE FROM locked_keys WHERE vault_id = $1 RETURNING id")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
        for (person, sealed) in &rotation.wraps {
            sqlx::query("INSERT INTO locked_keys (id, vault_id, user_id, sealed) VALUES ($1, $2, $3, $4)")
                .bind(format!("{id}:{person}"))
                .bind(id)
                .bind(person)
                .bind(&sealed.0)
                .execute(&mut *tx)
                .await?;
        }
        for (item, sealed) in &rotation.items {
            sqlx::query("UPDATE locked_items SET sealed = $3, updated_at = $4 WHERE vault_id = $1 AND item = $2")
                .bind(id)
                .bind(item)
                .bind(&sealed.0)
                .bind(at)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("UPDATE locked_vaults SET rotate = 0 WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        for key in old {
            self.store().touched("locked_keys", "id", key);
        }
        for person in rotation.wraps.keys() {
            self.store().touched("locked_keys", "id", format!("{id}:{person}"));
        }
        for item in rotation.items.keys() {
            self.store().touched("locked_items", "id", format!("{id}:{item}"));
        }
        self.store().touched("locked_vaults", "id", id);
        Ok(())
    }

    pub async fn locked_items(&self, user: &User, id: &str) -> Result<Vec<SealedItem>> {
        self.access(user, id).await?;
        Ok(sqlx::query_as(
            "SELECT item, sealed, updated_at, updated_by FROM locked_items WHERE vault_id = $1 ORDER BY updated_at DESC",
        )
        .bind(id)
        .fetch_all(self.pool())
        .await?)
    }

    pub async fn put_locked_item(&self, user: &User, id: &str, item: &str, sealed: Vec<u8>) -> Result<()> {
        check_item_id(item)?;
        check_item(&sealed)?;
        self.access(user, id).await?;
        if !self.wraps_of(id).await?.contains_key(&user.id) {
            return Err(AppError::Api(StatusCode::CONFLICT, "no_vault_key"));
        }
        let items = self.item_ids(id).await?;
        if !items.contains(item) && items.len() >= MAX_ITEMS {
            return Err(bad("too_many_items"));
        }
        let key = format!("{id}:{item}");
        sqlx::query(
            "INSERT INTO locked_items (id, vault_id, item, sealed, updated_at, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (id) DO UPDATE SET sealed = excluded.sealed,
                 updated_at = excluded.updated_at, updated_by = excluded.updated_by",
        )
        .bind(&key)
        .bind(id)
        .bind(item)
        .bind(&sealed)
        .bind(now())
        .bind(&user.id)
        .execute(self.pool())
        .await?;
        self.store().touched("locked_items", "id", key);
        Ok(())
    }

    pub async fn delete_locked_item(&self, user: &User, id: &str, item: &str) -> Result<bool> {
        self.access(user, id).await?;
        let key = format!("{id}:{item}");
        let gone = sqlx::query("DELETE FROM locked_items WHERE id = $1")
            .bind(&key)
            .execute(self.pool())
            .await?
            .rows_affected()
            > 0;
        self.store().touched("locked_items", "id", key);
        Ok(gone)
    }

    pub(super) async fn locked_members_changed(&self, name: &str, members: &BTreeSet<String>) -> Result<()> {
        let Some(id): Option<String> =
            sqlx::query_scalar("SELECT id FROM locked_vaults WHERE named = $1")
                .bind(name)
                .fetch_optional(self.pool())
                .await?
        else {
            return Ok(());
        };
        let mut removed = Vec::new();
        for person in self.wraps_of(&id).await?.into_keys() {
            if !members.contains(&person) {
                let key = format!("{id}:{person}");
                sqlx::query("DELETE FROM locked_keys WHERE id = $1")
                    .bind(&key)
                    .execute(self.pool())
                    .await?;
                removed.push(key);
            }
        }
        if removed.is_empty() {
            return Ok(());
        }
        sqlx::query("UPDATE locked_vaults SET rotate = 1 WHERE id = $1")
            .bind(&id)
            .execute(self.pool())
            .await?;
        for key in removed {
            self.store().touched("locked_keys", "id", key);
        }
        self.store().touched("locked_vaults", "id", id);
        Ok(())
    }

    pub(super) async fn delete_locked_named(&self, name: &str) -> Result<()> {
        let Some(id): Option<String> =
            sqlx::query_scalar("SELECT id FROM locked_vaults WHERE named = $1")
                .bind(name)
                .fetch_optional(self.pool())
                .await?
        else {
            return Ok(());
        };
        let mut tx = self.pool().begin().await?;
        let keys: Vec<String> = sqlx::query_scalar("DELETE FROM locked_keys WHERE vault_id = $1 RETURNING id")
            .bind(&id)
            .fetch_all(&mut *tx)
            .await?;
        let items: Vec<String> = sqlx::query_scalar("DELETE FROM locked_items WHERE vault_id = $1 RETURNING id")
            .bind(&id)
            .fetch_all(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM locked_vaults WHERE id = $1")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        for key in keys {
            self.store().touched("locked_keys", "id", key);
        }
        for item in items {
            self.store().touched("locked_items", "id", item);
        }
        self.store().touched("locked_vaults", "id", id);
        Ok(())
    }
}

fn key_hash(public: &Public) -> Vec<u8> {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, public.bytes())
        .as_ref()
        .to_vec()
}
