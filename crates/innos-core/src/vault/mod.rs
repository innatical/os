pub mod cli;
pub mod hybrid;
pub mod protect;
pub mod socket;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex, RwLock},
    time::Duration,
    time::Instant,
};

use aws_lc_rs::{constant_time, hmac, rand};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::{sync::Notify, time::sleep};
use uuid::Uuid;

use self::{
    hybrid::{Keys, Public},
    protect::{Protection, Protector},
};
#[cfg(not(feature = "server"))]
use crate::cloud::Cloud;
use crate::cloud::{GrantedKeys, VaultGrant, VaultWrap};
use crate::{
    auth::ADMIN,
    error::{AppError, Result},
    store::{Store, User},
};
#[cfg(feature = "server")]
use crate::{
    cluster::Cluster,
    remote::{AccountKey, Remote},
};

const TICK: Duration = Duration::from_secs(15);
const CLOUD_EVERY: Duration = Duration::from_secs(600);
const MAX_NAME: usize = 200;
const MAX_VALUE: usize = 64 * 1024;
const MAX_NOTE: usize = 4 * 1024;
const MAX_ATTRIBUTES: usize = 8 * 1024;
const PERSON: &str = "person";
const SERVER: &str = "server";
const SERVICE: &str = "service";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Which {
    Mine,
    Server,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub note: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
}

#[derive(Serialize)]
pub struct Listed {
    pub id: String,
    pub name: String,
    pub note: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Named {
    pub name: String,
    pub updated_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Service,
    Server,
}

#[derive(Serialize)]
pub struct VaultView {
    pub which: &'static str,
    pub exists: bool,
    pub unlocked: bool,
    pub secrets: usize,
    pub recovering: Option<String>,
}

#[derive(Serialize)]
pub struct Status {
    pub protection: Option<Protection>,
    pub holder: Option<String>,
    pub vaults: Vec<VaultView>,
}

#[derive(sqlx::FromRow)]
struct VaultRow {
    id: String,
    kind: String,
    owner: String,
}

struct Key([u8; 32]);

impl Key {
    fn random() -> Result<Self> {
        let mut key = [0; 32];
        rand::fill(&mut key).map_err(AppError::internal)?;
        Ok(Self(key))
    }

    fn sub(&self, label: &str) -> Result<[u8; 32]> {
        hybrid::derive(&self.0, &format!("innos-vault/{label}"), &[])
    }

    fn check(&self, vault: &str) -> Result<[u8; 32]> {
        self.sub(&format!("check/{vault}"))
    }

    fn lookup(&self, vault: &str, name: &str) -> Result<Vec<u8>> {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &self.sub(&format!("lookup/{vault}"))?);
        Ok(hmac::sign(&key, name.as_bytes()).as_ref().to_vec())
    }

    fn seal_item(&self, vault: &str, id: &str, item: &Item) -> Result<Vec<u8>> {
        let plain = serde_json::to_vec(item).map_err(AppError::internal)?;
        hybrid::seal_box(&self.sub("items")?, &plain, &item_context(vault, id))
    }

    fn open_item(&self, vault: &str, id: &str, sealed: &[u8]) -> Result<Item> {
        let plain = hybrid::open_box(&self.sub("items")?, sealed, &item_context(vault, id))?;
        serde_json::from_slice(&plain).map_err(AppError::internal)
    }
}

fn item_context(vault: &str, id: &str) -> String {
    format!("innos-vault/item/{vault}/{id}")
}

pub fn holder_context(vault: &str, holder: &str) -> String {
    format!("innos-vault/{vault}/holder/{holder}")
}

pub fn account_context(vault: &str, account: &str) -> String {
    format!("innos-vault/{vault}/account/{account}")
}

fn now() -> i64 {
    crate::now() as i64
}

fn locked() -> AppError {
    AppError::Api(StatusCode::LOCKED, "vault_locked")
}

fn bad(code: &'static str) -> AppError {
    AppError::Api(StatusCode::BAD_REQUEST, code)
}

pub struct Vaults {
    store: Store,
    pool: SqlitePool,
    #[cfg(feature = "server")]
    remote: std::sync::OnceLock<Arc<Remote>>,
    protector: Protector,
    me: RwLock<Option<(Arc<Keys>, Protection)>>,
    open: RwLock<HashMap<String, Arc<Key>>>,
    recovering: Mutex<BTreeMap<String, String>>,
    cloud_synced: Mutex<Option<Instant>>,
    #[cfg(feature = "server")]
    cluster: std::sync::OnceLock<Arc<Cluster>>,
    #[cfg(not(feature = "server"))]
    cloud: std::sync::OnceLock<Arc<Cloud>>,
    #[cfg(not(feature = "server"))]
    seen_sign_ins: std::sync::atomic::AtomicU64,
    rotating: tokio::sync::Mutex<()>,
    wake: Notify,
}

impl Vaults {
    pub fn new(store: Store, data_dir: &std::path::Path) -> Arc<Self> {
        Arc::new(Self {
            pool: store.pool(),
            store,
            #[cfg(feature = "server")]
            remote: std::sync::OnceLock::new(),
            protector: Protector::new(data_dir),
            me: RwLock::default(),
            open: RwLock::default(),
            recovering: Mutex::default(),
            cloud_synced: Mutex::default(),
            #[cfg(feature = "server")]
            cluster: std::sync::OnceLock::new(),
            #[cfg(not(feature = "server"))]
            cloud: std::sync::OnceLock::new(),
            #[cfg(not(feature = "server"))]
            seen_sign_ins: Default::default(),
            rotating: tokio::sync::Mutex::new(()),
            wake: Notify::new(),
        })
    }

    pub async fn start(self: &Arc<Self>) -> Result<()> {
        let (keys, protection) = match self.protector.load().await {
            Ok(Some((bytes, protection))) => (Keys::from_bytes(&bytes)?, protection),
            Ok(None) => self.new_holder().await?,
            Err(error) => {
                tracing::error!(%error, "couldn't unseal this server's vault key; it needs a new one");
                self.protector.set_aside()?;
                self.new_holder().await?
            }
        };
        tracing::info!(?protection, "vault key ready");
        let keys = Arc::new(keys);
        self.save_holder(&keys.public).await?;
        *self.me.write().unwrap() = Some((keys, protection));
        self.unlock_shared().await?;
        let vaults = self.clone();
        tokio::spawn(async move {
            loop {
                if let Err(error) = vaults.tend().await {
                    tracing::warn!(%error, "vault upkeep failed");
                }
                tokio::select! {
                    () = sleep(TICK) => {}
                    () = vaults.wake.notified() => {}
                }
            }
        });
        Ok(())
    }

    async fn new_holder(&self) -> Result<(Keys, Protection)> {
        let keys = Keys::generate()?;
        let protection = self.protector.save(&keys.to_bytes()?).await?;
        Ok((keys, protection))
    }

    fn keys(&self) -> Result<Arc<Keys>> {
        self.me
            .read()
            .unwrap()
            .as_ref()
            .map(|(keys, _)| keys.clone())
            .ok_or_else(locked)
    }

    async fn save_holder(&self, public: &Public) -> Result<()> {
        let id = public.id();
        sqlx::query(
            "INSERT INTO vault_holders (id, name, public_key, added_at) VALUES ($1, $2, $3, $4)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(&id)
        .bind(crate::cloud::host_name("Server"))
        .bind(public.bytes())
        .bind(now())
        .execute(&self.pool)
        .await?;
        self.store.touched("vault_holders", "id", id.as_str());
        Ok(())
    }

    async fn vault_row(&self, which: Which, user: &User) -> Result<Option<VaultRow>> {
        let (kind, owner) = scope(which, user)?;
        self.row_for(kind, &owner).await
    }

    async fn row_for(&self, kind: &str, owner: &str) -> Result<Option<VaultRow>> {
        Ok(sqlx::query_as(
            "SELECT id, kind, owner FROM vaults WHERE kind = $1 AND owner = $2
             ORDER BY created_at, id LIMIT 1",
        )
        .bind(kind)
        .bind(owner)
        .fetch_optional(&self.pool)
        .await?)
    }

    fn opened(&self, vault: &str) -> Option<Arc<Key>> {
        self.open.read().unwrap().get(vault).cloned()
    }

    async fn vault(&self, which: Which, user: &User, create: bool) -> Result<(String, Arc<Key>)> {
        let (kind, owner) = scope(which, user)?;
        self.vault_for(kind, owner, create).await
    }

    async fn vault_for(
        &self,
        kind: &'static str,
        owner: String,
        create: bool,
    ) -> Result<(String, Arc<Key>)> {
        if let Some(row) = self.row_for(kind, &owner).await? {
            return self
                .opened(&row.id)
                .map(|key| (row.id, key))
                .ok_or_else(locked);
        }
        if !create {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "no_vault"));
        }
        let id = Uuid::new_v4().to_string();
        let key = Arc::new(Key::random()?);
        let me = self.keys()?;
        let holder = me.public.id();
        let sealed = hybrid::seal(&me.public, &key.0, &holder_context(&id, &holder))?;
        let admins = if kind == PERSON {
            None
        } else {
            Some(admin_list(&self.admin_ids().await?))
        };
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO vaults (id, kind, owner, check_hash, created_at, admins)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&id)
        .bind(kind)
        .bind(owner)
        .bind(&key.check(&id)?[..])
        .bind(now())
        .bind(admins)
        .execute(&mut *tx)
        .await?;
        insert_wrap(&mut *tx, &id, &holder, &sealed).await?;
        tx.commit().await?;
        self.open.write().unwrap().insert(id.clone(), key.clone());
        self.store.touched("vaults", "id", id.as_str());
        self.store.touched("vault_keys", "vault_id", id.as_str());
        self.sync_soon();
        Ok((id, key))
    }

    pub async fn status(&self, user: &User) -> Result<Status> {
        let (protection, holder) = match &*self.me.read().unwrap() {
            Some((keys, protection)) => (Some(*protection), Some(keys.public.id())),
            None => (None, None),
        };
        let mut vaults = Vec::new();
        let mut kinds = vec![Which::Mine];
        if user.role == ADMIN {
            kinds.push(Which::Server);
        }
        for which in kinds {
            let row = self.vault_row(which, user).await?;
            let count: i64 = match &row {
                Some(row) => {
                    sqlx::query_scalar("SELECT count(*) FROM secrets WHERE vault_id = $1")
                        .bind(&row.id)
                        .fetch_one(&self.pool)
                        .await?
                }
                None => 0,
            };
            let recovering = row
                .as_ref()
                .and_then(|row| self.recovering.lock().unwrap().get(&row.id).cloned());
            vaults.push(VaultView {
                which: match which {
                    Which::Mine => "mine",
                    Which::Server => "server",
                },
                exists: row.is_some(),
                unlocked: row
                    .as_ref()
                    .is_some_and(|row| self.opened(&row.id).is_some()),
                secrets: count as usize,
                recovering,
            });
        }
        Ok(Status {
            protection,
            holder,
            vaults,
        })
    }

    pub async fn list(&self, which: Which, user: &User) -> Result<Vec<Listed>> {
        let Some(row) = self.vault_row(which, user).await? else {
            return Ok(Vec::new());
        };
        let key = self.opened(&row.id).ok_or_else(locked)?;
        let rows: Vec<(String, Vec<u8>, i64, i64)> = sqlx::query_as(
            "SELECT id, sealed, created_at, updated_at FROM secrets WHERE vault_id = $1",
        )
        .bind(&row.id)
        .fetch_all(&self.pool)
        .await?;
        let mut listed = rows
            .into_iter()
            .filter_map(|(id, sealed, created_at, updated_at)| {
                let item = key.open_item(&row.id, &id, &sealed).ok()?;
                Some(Listed {
                    id,
                    name: item.name,
                    note: item.note,
                    attributes: item.attributes,
                    created_at,
                    updated_at,
                })
            })
            .collect::<Vec<_>>();
        listed.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(listed)
    }

    pub async fn get(&self, which: Which, user: &User, id: &str) -> Result<Item> {
        let (vault, key) = self.vault(which, user, false).await?;
        let sealed: Vec<u8> =
            sqlx::query_scalar("SELECT sealed FROM secrets WHERE id = $1 AND vault_id = $2")
                .bind(id)
                .bind(&vault)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_found"))?;
        key.open_item(&vault, id, &sealed)
    }

    async fn find(&self, vault: &str, key: &Key, name: &str) -> Result<Option<(String, Item)>> {
        let found: Option<(String, Vec<u8>)> =
            sqlx::query_as("SELECT id, sealed FROM secrets WHERE vault_id = $1 AND lookup = $2")
                .bind(vault)
                .bind(key.lookup(vault, name)?)
                .fetch_optional(&self.pool)
                .await?;
        found
            .map(|(id, sealed)| key.open_item(vault, &id, &sealed).map(|item| (id, item)))
            .transpose()
    }

    async fn names_in(&self, kind: &str, owner: &str) -> Result<Option<Vec<Named>>> {
        let Some(row) = self.row_for(kind, owner).await? else {
            return Ok(None);
        };
        let key = self.opened(&row.id).ok_or_else(locked)?;
        let rows: Vec<(String, Vec<u8>, i64)> =
            sqlx::query_as("SELECT id, sealed, updated_at FROM secrets WHERE vault_id = $1")
                .bind(&row.id)
                .fetch_all(&self.pool)
                .await?;
        let mut named: Vec<Named> = rows
            .into_iter()
            .filter_map(|(id, sealed, updated_at)| {
                let item = key.open_item(&row.id, &id, &sealed).ok()?;
                Some(Named {
                    name: item.name,
                    updated_at,
                })
            })
            .collect();
        named.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Some(named))
    }

    pub async fn service_secrets(&self, service: &str) -> Result<Option<Vec<Named>>> {
        self.names_in(SERVICE, service).await
    }

    pub async fn shared_secrets(&self) -> Result<Option<Vec<Named>>> {
        self.names_in(SERVER, "").await
    }

    pub async fn service_vaults(&self) -> Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT DISTINCT owner FROM vaults WHERE kind = $1 ORDER BY owner")
                .bind(SERVICE)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn set_service_secret(&self, service: &str, name: &str, value: &str) -> Result<()> {
        if value.len() > MAX_VALUE {
            return Err(bad("value_too_long"));
        }
        let (vault, key) = self.vault_for(SERVICE, service.to_owned(), true).await?;
        let id = match self.find(&vault, &key, name).await? {
            Some((id, _)) => id,
            None => Uuid::new_v4().to_string(),
        };
        let item = Item {
            name: name.to_owned(),
            value: value.to_owned(),
            ..Item::default()
        };
        sqlx::query(
            "INSERT INTO secrets (id, vault_id, lookup, sealed, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $5)
             ON CONFLICT (id) DO UPDATE SET sealed = $4, updated_at = $5
             WHERE secrets.vault_id = $2",
        )
        .bind(&id)
        .bind(&vault)
        .bind(key.lookup(&vault, name)?)
        .bind(key.seal_item(&vault, &id, &item)?)
        .bind(now())
        .execute(&self.pool)
        .await?;
        self.store.touched("secrets", "id", id.as_str());
        Ok(())
    }

    pub async fn delete_service_secret(&self, service: &str, name: &str) -> Result<bool> {
        let Some(row) = self.row_for(SERVICE, service).await? else {
            return Ok(false);
        };
        let key = self.opened(&row.id).ok_or_else(locked)?;
        let Some((id, _)) = self.find(&row.id, &key, name).await? else {
            return Ok(false);
        };
        sqlx::query("DELETE FROM secrets WHERE id = $1")
            .bind(&id)
            .execute(&self.pool)
            .await?;
        self.store.touched("secrets", "id", id.as_str());
        Ok(true)
    }

    pub async fn forget_service(&self, service: &str) -> Result<()> {
        let vaults: Vec<String> =
            sqlx::query_scalar("SELECT id FROM vaults WHERE kind = $1 AND owner = $2")
                .bind(SERVICE)
                .bind(service)
                .fetch_all(&self.pool)
                .await?;
        for vault in vaults {
            let secrets: Vec<String> =
                sqlx::query_scalar("SELECT id FROM secrets WHERE vault_id = $1")
                    .bind(&vault)
                    .fetch_all(&self.pool)
                    .await?;
            let synced: Vec<String> =
                sqlx::query_scalar("SELECT id FROM vault_cloud WHERE vault_id = $1")
                    .bind(&vault)
                    .fetch_all(&self.pool)
                    .await?;
            let mut tx = self.pool.begin().await?;
            for sql in [
                "DELETE FROM secrets WHERE vault_id = $1",
                "DELETE FROM vault_keys WHERE vault_id = $1",
                "DELETE FROM vault_cloud WHERE vault_id = $1",
            ] {
                sqlx::query(sql).bind(&vault).execute(&mut *tx).await?;
            }
            sqlx::query("DELETE FROM vaults WHERE id = $1")
                .bind(&vault)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            for id in secrets {
                self.store.touched("secrets", "id", id.as_str());
            }
            for id in synced {
                self.store.touched("vault_cloud", "id", id.as_str());
            }
            self.store.touched("vault_keys", "vault_id", vault.as_str());
            self.store.touched("vaults", "id", vault.as_str());
            self.open.write().unwrap().remove(&vault);
        }
        Ok(())
    }

    pub async fn resolve(
        &self,
        service: &str,
        names: &[String],
    ) -> Result<BTreeMap<String, (String, Place)>> {
        let mut found = BTreeMap::new();
        if names.is_empty() {
            return Ok(found);
        }
        for (kind, owner, from) in [
            (SERVICE, service, Place::Service),
            (SERVER, "", Place::Server),
        ] {
            let Some(row) = self.row_for(kind, owner).await? else {
                continue;
            };
            let key = self.opened(&row.id).ok_or_else(locked)?;
            for name in names {
                if found.contains_key(name) {
                    continue;
                }
                if let Some((_, item)) = self.find(&row.id, &key, name).await? {
                    found.insert(name.clone(), (item.value, from));
                }
            }
        }
        Ok(found)
    }

    pub async fn server_secret(&self, name: &str) -> Result<Option<String>> {
        let vault: Option<String> = sqlx::query_scalar(
            "SELECT id FROM vaults WHERE kind = $1 ORDER BY created_at, id LIMIT 1",
        )
        .bind(SERVER)
        .fetch_optional(&self.pool)
        .await?;
        let Some(vault) = vault else {
            return Ok(None);
        };
        let key = self.opened(&vault).ok_or_else(locked)?;
        let found: Option<(String, Vec<u8>)> =
            sqlx::query_as("SELECT id, sealed FROM secrets WHERE vault_id = $1 AND lookup = $2")
                .bind(&vault)
                .bind(key.lookup(&vault, name)?)
                .fetch_optional(&self.pool)
                .await?;
        found
            .map(|(id, sealed)| key.open_item(&vault, &id, &sealed).map(|item| item.value))
            .transpose()
    }

    pub async fn save(
        &self,
        which: Which,
        user: &User,
        id: Option<&str>,
        item: Item,
    ) -> Result<String> {
        let item = Item {
            name: item.name.trim().to_owned(),
            ..item
        };
        if item.name.is_empty()
            || item.name.chars().count() > MAX_NAME
            || item.name.chars().any(char::is_control)
        {
            return Err(bad("invalid_name"));
        }
        if item.value.len() > MAX_VALUE {
            return Err(bad("value_too_long"));
        }
        if item.note.len() > MAX_NOTE {
            return Err(bad("note_too_long"));
        }
        let attributes: usize = item.attributes.iter().map(|(k, v)| k.len() + v.len()).sum();
        if attributes > MAX_ATTRIBUTES
            || item
                .content_type
                .as_ref()
                .is_some_and(|kind| kind.len() > 200)
        {
            return Err(bad("attributes_too_long"));
        }
        let (vault, key) = self.vault(which, user, id.is_none()).await?;
        let new_id;
        let id = match id {
            Some(id) => id,
            None => {
                new_id = Uuid::new_v4().to_string();
                &new_id
            }
        };
        let lookup = lookup_for(&key, &vault, id, &item)?;
        if item.attributes.is_empty() {
            let taken: Option<String> =
                sqlx::query_scalar("SELECT id FROM secrets WHERE vault_id = $1 AND lookup = $2")
                    .bind(&vault)
                    .bind(&lookup)
                    .fetch_optional(&self.pool)
                    .await?;
            if taken.is_some_and(|taken| taken != id) {
                return Err(AppError::Api(StatusCode::CONFLICT, "name_taken"));
            }
        }
        let id = id.to_owned();
        let sealed = key.seal_item(&vault, &id, &item)?;
        let changed = sqlx::query(
            "INSERT INTO secrets (id, vault_id, lookup, sealed, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $5)
             ON CONFLICT (id) DO UPDATE SET lookup = $3, sealed = $4, updated_at = $5
             WHERE secrets.vault_id = $2",
        )
        .bind(&id)
        .bind(&vault)
        .bind(&lookup)
        .bind(&sealed)
        .bind(now())
        .execute(&self.pool)
        .await?;
        if changed.rows_affected() == 0 {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "not_found"));
        }
        self.store.touched("secrets", "id", id.as_str());
        Ok(id)
    }

    pub async fn delete(&self, which: Which, user: &User, id: &str) -> Result<bool> {
        let (vault, _) = self.vault(which, user, false).await?;
        let done = sqlx::query("DELETE FROM secrets WHERE id = $1 AND vault_id = $2")
            .bind(id)
            .bind(&vault)
            .execute(&self.pool)
            .await?;
        self.store.touched("secrets", "id", id);
        Ok(done.rows_affected() == 1)
    }

    pub async fn recover(self: &Arc<Self>, which: Which, user: &User) -> Result<String> {
        let row = self
            .vault_row(which, user)
            .await?
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_vault"))?;
        if self.opened(&row.id).is_some() {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_unlocked"));
        }
        let me = self.keys()?;
        let grant = self.start_request(&user.id, &me.public, &row.id).await?;
        let url = format!("{}#holder={}", grant.url, me.public.id());
        self.recovering
            .lock()
            .unwrap()
            .insert(row.id.clone(), url.clone());
        let vaults = self.clone();
        let user = user.id.clone();
        tokio::spawn(async move { vaults.await_grant(row.id, user, grant).await });
        Ok(url)
    }

    #[cfg(feature = "server")]
    async fn start_request(&self, user: &str, holder: &Public, vault: &str) -> Result<VaultGrant> {
        self.remote()?
            .start_vault_request(user, holder, &[vault.to_owned()])
            .await
    }

    #[cfg(not(feature = "server"))]
    async fn start_request(&self, user: &str, holder: &Public, vault: &str) -> Result<VaultGrant> {
        self.cloud()?
            .start_vault_request(user, holder, &[vault.to_owned()])
            .await
    }

    #[cfg(feature = "server")]
    async fn request_status(&self, _: &str, id: &str) -> Result<Option<GrantedKeys>> {
        self.remote()?.vault_request_status(id).await
    }

    #[cfg(not(feature = "server"))]
    async fn request_status(&self, user: &str, id: &str) -> Result<Option<GrantedKeys>> {
        self.cloud()?.vault_request_status(user, id).await
    }

    async fn await_grant(self: Arc<Self>, vault: String, user: String, grant: VaultGrant) {
        let result = async {
            loop {
                sleep(Duration::from_secs(3)).await;
                match self.request_status(&user, &grant.id).await? {
                    Some(keys) => return self.accept(keys).await,
                    None if crate::now() > grant.expires_at => return Ok(()),
                    None => {}
                }
            }
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "vault recovery failed");
        }
        self.recovering.lock().unwrap().remove(&vault);
    }

    async fn accept(&self, keys: Vec<(String, Vec<u8>)>) -> Result<()> {
        let me = self.keys()?;
        let holder = me.public.id();
        for (vault, sealed) in keys {
            let opened = me.open(&sealed, &holder_context(&vault, &holder))?;
            let key = self.verified(&vault, &opened).await?;
            insert_wrap(&self.pool, &vault, &holder, &sealed).await?;
            self.store.touched("vault_keys", "vault_id", vault.as_str());
            self.open.write().unwrap().insert(vault, Arc::new(key));
        }
        self.sync_soon();
        Ok(())
    }

    async fn verified(&self, vault: &str, opened: &[u8]) -> Result<Key> {
        let key = Key(opened.try_into().map_err(|_| bad("invalid_sealed_key"))?);
        let check: Vec<u8> = sqlx::query_scalar("SELECT check_hash FROM vaults WHERE id = $1")
            .bind(vault)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_vault"))?;
        if !constant_time::verify_slices_are_equal(&check, &key.check(vault)?).is_ok() {
            return Err(bad("wrong_vault_key"));
        }
        Ok(key)
    }

    async fn unlock_shared(&self) -> Result<()> {
        let me = self.keys()?;
        let holder = me.public.id();
        let wraps: Vec<(String, Vec<u8>)> =
            sqlx::query_as("SELECT vault_id, sealed FROM vault_keys WHERE holder_id = $1")
                .bind(&holder)
                .fetch_all(&self.pool)
                .await?;
        for (vault, sealed) in wraps {
            if self.opened(&vault).is_some() {
                continue;
            }
            match me.open(&sealed, &holder_context(&vault, &holder)) {
                Ok(opened) => match self.verified(&vault, &opened).await {
                    Ok(key) => {
                        self.open.write().unwrap().insert(vault, Arc::new(key));
                    }
                    Err(error) => tracing::warn!(%error, vault, "vault key doesn't match"),
                },
                Err(error) => tracing::warn!(%error, vault, "couldn't open vault key"),
            }
        }
        Ok(())
    }

    pub fn nudge(&self) {
        self.wake.notify_one();
    }

    fn sync_soon(&self) {
        *self.cloud_synced.lock().unwrap() = None;
        self.wake.notify_one();
    }

    #[cfg(not(feature = "server"))]
    pub fn use_cloud(&self, cloud: Arc<Cloud>) {
        let _ = self.cloud.set(cloud);
    }

    #[cfg(not(feature = "server"))]
    fn cloud(&self) -> Result<&Arc<Cloud>> {
        self.cloud
            .get()
            .ok_or(AppError::Api(StatusCode::CONFLICT, "not_signed_in"))
    }

    #[cfg(feature = "server")]
    pub fn use_remote(&self, remote: Arc<Remote>) {
        let _ = self.remote.set(remote);
    }

    #[cfg(feature = "server")]
    pub fn use_cluster(&self, cluster: Arc<Cluster>) {
        let _ = self.cluster.set(cluster);
    }

    #[cfg(feature = "server")]
    fn remote(&self) -> Result<&Arc<Remote>> {
        self.remote
            .get()
            .ok_or(AppError::Api(StatusCode::CONFLICT, "no_pairing"))
    }

    #[cfg(feature = "server")]
    async fn duty(&self) -> Duty {
        let Some(cluster) = self.cluster.get() else {
            return Duty::Alone;
        };
        match cluster.view().await {
            Ok(None) => Duty::Alone,
            Ok(Some(view)) if view.servers.iter().any(|s| s.me && s.leader) => {
                Duty::Lead(view.servers.into_iter().map(|s| s.id).collect())
            }
            _ => Duty::Follow,
        }
    }

    #[cfg(feature = "server")]
    async fn mark_node(&self) -> Result<()> {
        let Some(node) = futures_util::future::OptionFuture::from(
            self.cluster.get().map(|cluster| cluster.me()),
        )
        .await
        .flatten() else {
            return Ok(());
        };
        let holder = self.keys()?.public.id();
        let marked =
            sqlx::query("UPDATE vault_holders SET node = $2 WHERE id = $1 AND node IS NOT $2")
                .bind(&holder)
                .bind(node.to_string())
                .execute(&self.pool)
                .await?;
        if marked.rows_affected() > 0 {
            self.store.touched("vault_holders", "id", holder.as_str());
        }
        Ok(())
    }

    #[cfg(feature = "server")]
    async fn forget_departed(&self, members: &BTreeSet<String>) -> Result<()> {
        let marked: Vec<(String, String)> =
            sqlx::query_as("SELECT id, node FROM vault_holders WHERE node IS NOT NULL")
                .fetch_all(&self.pool)
                .await?;
        let gone: Vec<String> = marked
            .into_iter()
            .filter(|(_, node)| !members.contains(node))
            .map(|(holder, _)| holder)
            .collect();
        if gone.is_empty() {
            return Ok(());
        }
        for holder in &gone {
            sqlx::query("DELETE FROM vault_keys WHERE holder_id = $1")
                .bind(holder)
                .execute(&self.pool)
                .await?;
            sqlx::query("DELETE FROM vault_holders WHERE id = $1")
                .bind(holder)
                .execute(&self.pool)
                .await?;
            self.store
                .touched("vault_keys", "holder_id", holder.as_str());
            self.store.touched("vault_holders", "id", holder.as_str());
        }
        tracing::info!(
            servers = gone.len(),
            "a server left; changing every vault's key"
        );
        let _rotating = self.rotating.lock().await;
        let open: Vec<String> = self.open.read().unwrap().keys().cloned().collect();
        for vault in open {
            if let Err(error) = self.rotate(&vault).await {
                tracing::warn!(%error, vault, "couldn't change a vault's key");
            }
        }
        Ok(())
    }

    async fn admin_ids(&self) -> Result<BTreeSet<String>> {
        let mut ids: BTreeSet<String> =
            sqlx::query_scalar::<_, String>("SELECT id FROM users WHERE role = $1")
                .bind(ADMIN)
                .fetch_all(&self.pool)
                .await?
                .into_iter()
                .map(|id| format!("user:{id}"))
                .collect();
        if let Some(link) = self.store.link().await? {
            ids.insert(format!("account:{}", link.account_id));
        }
        for member in self.store.members().await? {
            if member.role == ADMIN {
                ids.insert(format!("member:{}", member.email.to_lowercase()));
            }
        }
        Ok(ids)
    }

    pub async fn check_admins(&self) -> Result<()> {
        let _rotating = self.rotating.lock().await;
        let current = self.admin_ids().await?;
        let rows: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT id, admins FROM vaults WHERE kind <> $1")
                .bind(PERSON)
                .fetch_all(&self.pool)
                .await?;
        for (vault, admins) in rows {
            let recorded: Option<BTreeSet<String>> =
                admins.and_then(|admins| serde_json::from_str(&admins).ok());
            let vault = match recorded {
                Some(recorded) if !recorded.is_subset(&current) => {
                    if self.opened(&vault).is_none() {
                        tracing::warn!(vault, "an admin was removed but this vault is locked here");
                        continue;
                    }
                    tracing::info!(vault, "an admin was removed; changing the vault's key");
                    self.rotate(&vault).await?
                }
                Some(recorded) if recorded == current => continue,
                _ => vault,
            };
            sqlx::query("UPDATE vaults SET admins = $2 WHERE id = $1")
                .bind(&vault)
                .bind(admin_list(&current))
                .execute(&self.pool)
                .await?;
            self.store.touched("vaults", "id", vault.as_str());
        }
        Ok(())
    }

    async fn rotate(&self, old: &str) -> Result<String> {
        let old_key = self.opened(old).ok_or_else(locked)?;
        let (kind, owner, admins): (String, String, Option<String>) =
            sqlx::query_as("SELECT kind, owner, admins FROM vaults WHERE id = $1")
                .bind(old)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_vault"))?;
        let id = Uuid::new_v4().to_string();
        let key = Arc::new(Key::random()?);
        let holders: Vec<(String, Vec<u8>)> =
            sqlx::query_as("SELECT id, public_key FROM vault_holders")
                .fetch_all(&self.pool)
                .await?;
        let secrets: Vec<(String, Vec<u8>)> =
            sqlx::query_as("SELECT id, sealed FROM secrets WHERE vault_id = $1")
                .bind(old)
                .fetch_all(&self.pool)
                .await?;
        let mut tx = self.pool.begin().await?;
        let claimed = sqlx::query("DELETE FROM vaults WHERE id = $1")
            .bind(old)
            .execute(&mut *tx)
            .await?;
        if claimed.rows_affected() == 0 {
            return Err(AppError::Api(StatusCode::CONFLICT, "vault_changed"));
        }
        sqlx::query(
            "INSERT INTO vaults (id, kind, owner, check_hash, created_at, admins)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&id)
        .bind(&kind)
        .bind(&owner)
        .bind(&key.check(&id)?[..])
        .bind(now())
        .bind(admins)
        .execute(&mut *tx)
        .await?;
        for (holder, public_key) in holders {
            let Ok(public) = Public::new(public_key) else {
                continue;
            };
            if public.id() != holder {
                continue;
            }
            let sealed = hybrid::seal(&public, &key.0, &holder_context(&id, &holder))?;
            insert_wrap(&mut *tx, &id, &holder, &sealed).await?;
        }
        for (secret, sealed) in &secrets {
            let item = old_key.open_item(old, secret, sealed)?;
            sqlx::query("UPDATE secrets SET vault_id = $2, lookup = $3, sealed = $4 WHERE id = $1")
                .bind(secret)
                .bind(&id)
                .bind(lookup_for(&key, &id, secret, &item)?)
                .bind(key.seal_item(&id, secret, &item)?)
                .execute(&mut *tx)
                .await?;
        }
        for table in ["vault_keys", "vault_cloud"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE vault_id = $1"
            )))
            .bind(old)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        {
            let mut open = self.open.write().unwrap();
            open.remove(old);
            open.insert(id.clone(), key);
        }
        for vault in [old, id.as_str()] {
            self.store.touched("vaults", "id", vault);
            self.store.touched("vault_keys", "vault_id", vault);
        }
        self.store.touched("vault_cloud", "vault_id", old);
        for (secret, _) in &secrets {
            self.store.touched("secrets", "id", secret.as_str());
        }
        #[cfg(feature = "server")]
        if self.store.link().await?.is_some()
            && let Err(error) = self.remote()?.forget_vault_wraps(&[old.to_owned()]).await
        {
            tracing::warn!(%error, "couldn't remove the old vault key from innatical Cloud");
        }
        #[cfg(not(feature = "server"))]
        self.forget_in_accounts(&[old.to_owned()]).await?;
        self.sync_soon();
        Ok(id)
    }

    async fn tend(&self) -> Result<()> {
        let public = self.keys()?.public.clone();
        self.save_holder(&public).await?;
        self.unlock_shared().await?;
        #[cfg(feature = "server")]
        self.mark_node().await?;
        #[cfg(not(feature = "server"))]
        self.check_admins().await?;
        #[cfg(feature = "server")]
        match self.duty().await {
            Duty::Alone => self.check_admins().await?,
            Duty::Lead(members) => {
                self.forget_departed(&members).await?;
                self.check_admins().await?;
            }
            Duty::Follow => {}
        }
        self.share_with_holders().await?;
        #[cfg(not(feature = "server"))]
        if let Some(cloud) = self.cloud.get() {
            let sign_ins = cloud.sign_ins();
            let seen = self
                .seen_sign_ins
                .swap(sign_ins, std::sync::atomic::Ordering::Relaxed);
            if seen != sign_ins {
                *self.cloud_synced.lock().unwrap() = None;
            }
        }
        let due = self
            .cloud_synced
            .lock()
            .unwrap()
            .is_none_or(|at| at.elapsed() >= CLOUD_EVERY);
        if due {
            if let Err(error) = self.sync_cloud().await {
                tracing::debug!(%error, "couldn't sync vault keys with innatical Cloud");
            }
            *self.cloud_synced.lock().unwrap() = Some(Instant::now());
        }
        Ok(())
    }

    async fn share_with_holders(&self) -> Result<()> {
        let open: Vec<(String, Arc<Key>)> = self
            .open
            .read()
            .unwrap()
            .iter()
            .map(|(id, key)| (id.clone(), key.clone()))
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        let holders: Vec<(String, Vec<u8>)> =
            sqlx::query_as("SELECT id, public_key FROM vault_holders")
                .fetch_all(&self.pool)
                .await?;
        for (holder, public_key) in holders {
            let Ok(public) = Public::new(public_key) else {
                continue;
            };
            if public.id() != holder {
                continue;
            }
            for (vault, key) in &open {
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM vault_keys WHERE vault_id = $1 AND holder_id = $2)",
                )
                .bind(vault)
                .bind(&holder)
                .fetch_one(&self.pool)
                .await?;
                if exists {
                    continue;
                }
                let sealed = hybrid::seal(&public, &key.0, &holder_context(vault, &holder))?;
                insert_wrap(&self.pool, vault, &holder, &sealed).await?;
                self.store.touched("vault_keys", "vault_id", vault.as_str());
            }
        }
        Ok(())
    }

    #[cfg(feature = "server")]
    async fn sync_cloud(&self) -> Result<()> {
        let Some(link) = self.store.link().await? else {
            return Ok(());
        };
        let rows: Vec<VaultRow> = sqlx::query_as("SELECT id, kind, owner FROM vaults")
            .fetch_all(&self.pool)
            .await?;
        let admins: Vec<String> = std::iter::once(link.account_id.clone())
            .chain(
                self.store
                    .members()
                    .await?
                    .into_iter()
                    .filter(|member| member.role == ADMIN)
                    .filter_map(|member| member.account_id),
            )
            .collect();
        let mut wanted: Vec<(String, String, Arc<Key>)> = Vec::new();
        for row in rows {
            let Some(key) = self.opened(&row.id) else {
                continue;
            };
            let accounts = match row.kind.as_str() {
                PERSON => vec![row.owner.clone()],
                _ => admins.clone(),
            };
            for account in accounts {
                if !self.synced(&row.id, &account).await? {
                    wanted.push((row.id.clone(), account, key.clone()));
                }
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        let mut accounts: Vec<String> = wanted.iter().map(|(_, a, _)| a.clone()).collect();
        accounts.sort();
        accounts.dedup();
        let keys: HashMap<String, AccountKey> = self
            .remote()?
            .account_keys(&accounts)
            .await?
            .into_iter()
            .map(|key| (key.account_id.clone(), key))
            .collect();
        let mut wraps = Vec::new();
        let mut pins = Vec::new();
        for (vault, account, key) in wanted {
            let Some(account_key) = keys.get(&account) else {
                continue;
            };
            let Ok(public) = Public::new(account_key.xwing_public_key.clone()) else {
                continue;
            };
            let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, public.bytes());
            if !self.pinned(&account, hash.as_ref()).await? {
                tracing::warn!(
                    account,
                    "account encryption key changed; not syncing vault keys to it"
                );
                continue;
            }
            wraps.push(VaultWrap {
                vault_id: vault.clone(),
                account_id: account.clone(),
                key_set_id: account_key.key_set_id.clone(),
                sealed: hybrid::seal(&public, &key.0, &account_context(&vault, &account))?,
            });
            pins.push((vault, account, hash.as_ref().to_vec()));
        }
        if wraps.is_empty() {
            return Ok(());
        }
        self.remote()?.put_vault_wraps(&wraps).await?;
        for (vault, account, hash) in pins {
            self.pin(&vault, &account, &hash).await?;
        }
        Ok(())
    }

    #[cfg(not(feature = "server"))]
    async fn sync_cloud(&self) -> Result<()> {
        let Some(cloud) = self.cloud.get() else {
            return Ok(());
        };
        let people: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT c.user_id, c.id, u.role FROM cloud_accounts c JOIN users u ON u.id = c.user_id",
        )
        .fetch_all(&self.pool)
        .await?;
        let rows: Vec<VaultRow> = sqlx::query_as("SELECT id, kind, owner FROM vaults")
            .fetch_all(&self.pool)
            .await?;
        let mut failed = None;
        for (user, account, role) in people {
            let mut wanted = Vec::new();
            for row in &rows {
                let theirs = match row.kind.as_str() {
                    PERSON => row.owner == user,
                    _ => role == ADMIN,
                };
                if let Some(key) = self.opened(&row.id).filter(|_| theirs)
                    && !self.synced(&row.id, &account).await?
                {
                    wanted.push((row.id.clone(), key));
                }
            }
            if wanted.is_empty() {
                continue;
            }
            if let Err(error) = self.sync_account(cloud, &user, &account, &wanted).await {
                failed = Some(error);
            }
        }
        failed.map_or(Ok(()), Err)
    }

    #[cfg(not(feature = "server"))]
    async fn sync_account(
        &self,
        cloud: &Cloud,
        user: &str,
        account: &str,
        wanted: &[(String, Arc<Key>)],
    ) -> Result<()> {
        let account_key = cloud.account_key(user).await?;
        if account_key.account_id != account {
            return Err(AppError::Innatical("signed in to another account".into()));
        }
        let public = Public::new(account_key.xwing_public_key)?;
        let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, public.bytes());
        if !self.pinned(account, hash.as_ref()).await? {
            tracing::warn!("account encryption key changed; not syncing vault keys to it");
            return Ok(());
        }
        let wraps = wanted
            .iter()
            .map(|(vault, key)| {
                Ok(VaultWrap {
                    vault_id: vault.clone(),
                    account_id: account.to_owned(),
                    key_set_id: account_key.key_set_id.clone(),
                    sealed: hybrid::seal(&public, &key.0, &account_context(vault, account))?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        cloud.put_vault_wraps(user, &wraps, &[]).await?;
        for (vault, _) in wanted {
            self.pin(vault, account, hash.as_ref()).await?;
        }
        Ok(())
    }

    #[cfg(not(feature = "server"))]
    async fn forget_in_accounts(&self, vaults: &[String]) -> Result<()> {
        let Some(cloud) = self.cloud.get() else {
            return Ok(());
        };
        let users: Vec<String> = sqlx::query_scalar("SELECT user_id FROM cloud_accounts")
            .fetch_all(&self.pool)
            .await?;
        for user in users {
            if let Err(error) = cloud.put_vault_wraps(&user, &[], vaults).await {
                tracing::warn!(%error, "couldn't remove an old vault key from an innatical account");
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "server"))]
    pub async fn forget_account(&self, user: &str) -> Result<()> {
        let Some(account) = self.store.cloud_account(user).await? else {
            return Ok(());
        };
        let vaults: Vec<String> =
            sqlx::query_scalar("SELECT vault_id FROM vault_cloud WHERE account_id = $1")
                .bind(&account.id)
                .fetch_all(&self.pool)
                .await?;
        if let (false, Some(cloud)) = (vaults.is_empty(), self.cloud.get())
            && let Err(error) = cloud.put_vault_wraps(user, &[], &vaults).await
        {
            tracing::warn!(%error, "couldn't remove vault keys from the innatical account");
        }
        sqlx::query("DELETE FROM vault_cloud WHERE account_id = $1")
            .bind(&account.id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn synced(&self, vault: &str, account: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM vault_cloud WHERE vault_id = $1 AND account_id = $2)",
        )
        .bind(vault)
        .bind(account)
        .fetch_one(&self.pool)
        .await?)
    }

    async fn pin(&self, vault: &str, account: &str, hash: &[u8]) -> Result<()> {
        let id = format!("{vault}:{account}");
        sqlx::query(
            "INSERT INTO vault_cloud (id, vault_id, account_id, key_hash, synced_at)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT (id) DO NOTHING",
        )
        .bind(&id)
        .bind(vault)
        .bind(account)
        .bind(hash)
        .bind(now())
        .execute(&self.pool)
        .await?;
        self.store.touched("vault_cloud", "id", id.as_str());
        Ok(())
    }

    async fn pinned(&self, account: &str, hash: &[u8]) -> Result<bool> {
        let known: Vec<Vec<u8>> =
            sqlx::query_scalar("SELECT DISTINCT key_hash FROM vault_cloud WHERE account_id = $1")
                .bind(account)
                .fetch_all(&self.pool)
                .await?;
        Ok(known.iter().all(|known| known == hash))
    }
}

#[cfg(feature = "server")]
enum Duty {
    Alone,
    Lead(BTreeSet<String>),
    Follow,
}

fn admin_list(admins: &BTreeSet<String>) -> String {
    serde_json::to_string(admins).expect("strings serialize")
}

fn lookup_for(key: &Key, vault: &str, id: &str, item: &Item) -> Result<Vec<u8>> {
    if item.attributes.is_empty() {
        key.lookup(vault, &item.name)
    } else {
        key.lookup(vault, &format!("\0item\0{id}"))
    }
}

fn scope(which: Which, user: &User) -> Result<(&'static str, String)> {
    match which {
        Which::Mine => Ok((PERSON, user.id.clone())),
        Which::Server if user.role == ADMIN => Ok((SERVER, String::new())),
        Which::Server => Err(AppError::Api(StatusCode::FORBIDDEN, "forbidden")),
    }
}

async fn insert_wrap<'e>(
    db: impl sqlx::SqliteExecutor<'e>,
    vault: &str,
    holder: &str,
    sealed: &[u8],
) -> Result<()> {
    sqlx::query(
        "INSERT INTO vault_keys (id, vault_id, holder_id, sealed, created_at)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (id) DO UPDATE SET sealed = $4",
    )
    .bind(format!("{vault}:{holder}"))
    .bind(vault)
    .bind(holder)
    .bind(sealed)
    .bind(now())
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_bound_to_their_place() {
        let key = Key::random().unwrap();
        let item = Item {
            name: "STRIPE_KEY".into(),
            value: "sk_live".into(),
            ..Item::default()
        };
        let sealed = key.seal_item("v1", "s1", &item).unwrap();
        assert_eq!(key.open_item("v1", "s1", &sealed).unwrap().value, "sk_live");
        assert!(key.open_item("v1", "s2", &sealed).is_err());
        assert!(key.open_item("v2", "s1", &sealed).is_err());
        assert_eq!(
            key.lookup("v1", "a").unwrap(),
            key.lookup("v1", "a").unwrap()
        );
        assert_ne!(
            key.lookup("v1", "a").unwrap(),
            key.lookup("v2", "a").unwrap()
        );
    }
}
