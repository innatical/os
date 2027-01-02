pub mod copy;
pub mod hybrid;
pub mod locked;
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
use crate::cloud::{AccountKey, GrantedKeys, VaultGrant, VaultWrap};
use crate::{
    auth::ADMIN,
    error::{AppError, Result},
    store::{Store, Touched, User},
};

const TICK: Duration = Duration::from_secs(15);
const CREATE_TRIES: usize = 5;
const CLOUD_EVERY: Duration = Duration::from_secs(600);
const MAX_NAME: usize = 200;
const MAX_VALUE: usize = 64 * 1024;
const MAX_NOTE: usize = 4 * 1024;
const MAX_ATTRIBUTES: usize = 8 * 1024;
pub const PERSON: &str = "person";
pub const SERVER: &str = "server";
pub const NAMED: &str = "named";
const MAX_TITLE: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Which {
    Mine,
    Server,
    Named(String),
}

impl<'de> Deserialize<'de> for Which {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Ok(match text.as_str() {
            "mine" => Self::Mine,
            "server" => Self::Server,
            _ => Self::Named(text),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, sqlx::FromRow)]
pub struct NamedVault {
    pub name: String,
    pub title: String,
    #[sqlx(try_from = "String")]
    pub members: Members,
    pub deploys: bool,
    pub created_by: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Members(pub BTreeSet<String>);

impl TryFrom<String> for Members {
    type Error = serde_json::Error;

    fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
        serde_json::from_str(&text).map(Self)
    }
}

impl std::ops::Deref for Members {
    type Target = BTreeSet<String>;

    fn deref(&self) -> &BTreeSet<String> {
        &self.0
    }
}

#[derive(Default, Deserialize)]
pub struct NamedChange {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub members: Option<BTreeSet<String>>,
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

#[derive(Serialize)]
pub struct VaultView {
    pub which: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub members: Option<BTreeSet<String>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deploys: bool,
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

#[derive(Clone, sqlx::FromRow)]
pub struct VaultRow {
    pub id: String,
    pub kind: String,
    pub owner: String,
}

type Sealed = (String, Vec<u8>);

/// The vaults and their secrets as they are in the database, still sealed.
#[derive(Default)]
struct Rows {
    changes: i64,
    vaults: Vec<VaultRow>,
    secrets: HashMap<String, HashMap<Vec<u8>, Vec<Sealed>>>,
}

impl Rows {
    fn vault(&self, kind: &str, owner: &str) -> Option<&VaultRow> {
        self.vaults.iter().find(|row| row.kind == kind && row.owner == owner)
    }

    fn named(&self, vault: &str, key: &Key, name: &str) -> Result<&[Sealed]> {
        let Some(secrets) = self.secrets.get(vault) else {
            return Ok(&[]);
        };
        Ok(secrets.get(&key.lookup(vault, name)?).map_or(&[], Vec::as_slice))
    }

    fn find(&self, vault: &str, key: &Key, name: &str) -> Result<Option<(String, Item)>> {
        self.named(vault, key, name)?
            .first()
            .map(|(id, sealed)| Ok((id.clone(), key.open_item(vault, id, sealed)?)))
            .transpose()
    }
}

type Relock = ([u8; 16], [u8; 32]);

pub struct Key([u8; 32]);

pub type Boxed<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

pub trait Link: Send + Sync {
    fn start_request<'a>(
        &'a self,
        user: &'a str,
        holder: &'a Public,
        vault: &'a str,
    ) -> Boxed<'a, Result<VaultGrant>>;

    fn request_status<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Boxed<'a, Result<Option<GrantedKeys>>>;

    fn tend<'a>(&'a self, vaults: &'a Vaults) -> Boxed<'a, Result<()>> {
        Box::pin(vaults.check_admins())
    }

    fn cloud_changed(&self) -> bool {
        false
    }

    fn sync_cloud<'a>(&'a self, vaults: &'a Vaults) -> Boxed<'a, Result<()>>;

    fn forget_wraps<'a>(&'a self, vaults: &'a Vaults, old: &'a [String]) -> Boxed<'a, Result<()>>;

    fn forget_account<'a>(&'a self, _: &'a Vaults, _: &'a str) -> Boxed<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn admins(&self) -> Boxed<'_, Result<BTreeSet<String>>> {
        Box::pin(async { Ok(BTreeSet::new()) })
    }

    fn people(&self) -> Boxed<'_, Result<Option<Vec<(String, String)>>>> {
        Box::pin(async { Ok(None) })
    }

    fn account_key<'a>(&'a self, _: &'a str) -> Boxed<'a, Result<Option<AccountKey>>> {
        Box::pin(async { Ok(None) })
    }

    fn put_wrap<'a>(&'a self, _: &'a str, _: VaultWrap) -> Boxed<'a, Result<()>> {
        Box::pin(async { Err(AppError::Api(StatusCode::CONFLICT, "not_signed_in")) })
    }
}

impl Key {
    pub fn seal_for(&self, public: &Public, vault: &str, account: &str) -> Result<Vec<u8>> {
        hybrid::seal(public, &self.0, &account_context(vault, account))
    }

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
    protector: Protector,
    me: RwLock<Option<(Arc<Keys>, Protection)>>,
    open: RwLock<HashMap<String, Arc<Key>>>,
    rows: RwLock<Option<Arc<Rows>>>,
    recovering: Mutex<BTreeMap<String, String>>,
    unlocks: Mutex<HashMap<String, (String, String)>>,
    person_sealed: std::sync::atomic::AtomicBool,
    rings: Mutex<HashMap<String, [u8; 32]>>,
    relocks: Mutex<HashMap<String, Relock>>,
    cloud_synced: Mutex<Option<Instant>>,
    link: std::sync::OnceLock<Arc<dyn Link>>,
    rotating: tokio::sync::Mutex<()>,
    creating: tokio::sync::Mutex<()>,
    saving: tokio::sync::Mutex<()>,
    wake: Notify,
}

impl Vaults {
    pub fn new(store: Store, data_dir: &std::path::Path) -> Arc<Self> {
        Arc::new(Self {
            pool: store.pool(),
            store,
            protector: Protector::new(data_dir),
            me: RwLock::default(),
            open: RwLock::default(),
            rows: RwLock::default(),
            recovering: Mutex::default(),
            unlocks: Mutex::default(),
            person_sealed: std::sync::atomic::AtomicBool::new(false),
            rings: Mutex::default(),
            relocks: Mutex::default(),
            cloud_synced: Mutex::default(),
            link: std::sync::OnceLock::new(),
            rotating: tokio::sync::Mutex::new(()),
            creating: tokio::sync::Mutex::new(()),
            saving: tokio::sync::Mutex::new(()),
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

    pub fn keys(&self) -> Result<Arc<Keys>> {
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
        let (kind, owner) = self.scope(which, user).await?;
        self.row_for(kind, &owner).await
    }

    async fn scope(&self, which: Which, user: &User) -> Result<(&'static str, String)> {
        match which {
            Which::Mine => Ok((PERSON, user.id.clone())),
            Which::Server if user.role == ADMIN => Ok((SERVER, String::new())),
            Which::Server => Err(AppError::Api(StatusCode::FORBIDDEN, "forbidden")),
            Which::Named(name) => match self.named(&name).await? {
                Some(vault) if vault.members.contains(&user.id) && !vault.deploys => {
                    Err(AppError::Api(StatusCode::CONFLICT, "locked_vault"))
                }
                Some(vault) if vault.members.contains(&user.id) => Ok((NAMED, name)),
                _ => Err(AppError::Api(StatusCode::NOT_FOUND, "no_vault")),
            },
        }
    }

    pub async fn named(&self, name: &str) -> Result<Option<NamedVault>> {
        Ok(sqlx::query_as(
            "SELECT name, title, members, deploys, created_by, created_at FROM named_vaults WHERE name = $1",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn named_vaults(&self) -> Result<Vec<NamedVault>> {
        Ok(sqlx::query_as(
            "SELECT name, title, members, deploys, created_by, created_at FROM named_vaults ORDER BY title, name",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn create_named(&self, user: &User, title: &str, deploys: bool) -> Result<NamedVault> {
        if deploys && user.role != ADMIN {
            return Err(AppError::Api(StatusCode::FORBIDDEN, "forbidden"));
        }
        let title = check_title(title)?;
        let base: String = title
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let base = match base.as_str() {
            "" | "mine" | "server" => "vault".to_owned(),
            _ => base.chars().take(40).collect::<String>().trim_end_matches('-').to_owned(),
        };
        let vault = self
            .add_named(
                &base,
                NamedVault {
                    name: base.clone(),
                    title,
                    members: Members(BTreeSet::from([user.id.clone()])),
                    deploys,
                    created_by: user.id.clone(),
                    created_at: now(),
                },
            )
            .await?;
        if deploys && let Err(error) = self.vault_for(NAMED, vault.name.clone(), true).await {
            sqlx::query("DELETE FROM named_vaults WHERE name = $1")
                .bind(&vault.name)
                .execute(&self.pool)
                .await?;
            self.store
                .touched("named_vaults", "name", vault.name.as_str());
            return Err(error);
        }
        Ok(vault)
    }

    async fn add_named(&self, base: &str, mut vault: NamedVault) -> Result<NamedVault> {
        let _creating = self.creating.lock().await;
        let mut n = 1;
        for _ in 0..CREATE_TRIES {
            while self.named(&vault.name).await?.is_some() {
                n += 1;
                vault.name = format!("{base}-{n}");
            }
            let mut tx = self.pool.begin().await?;
            let added = sqlx::query(
                "INSERT INTO named_vaults (name, title, members, deploys, created_by, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (name) DO NOTHING",
            )
            .bind(&vault.name)
            .bind(&vault.title)
            .bind(serde_json::to_string(&vault.members).map_err(AppError::internal)?)
            .bind(vault.deploys)
            .bind(&vault.created_by)
            .bind(vault.created_at)
            .execute(&mut *tx)
            .await?;
            if added.rows_affected() == 0 {
                continue;
            }
            let mut wrote = vec![Touched::new("named_vaults", "name", vault.name.as_str())];
            if !vault.deploys {
                let id = locked::insert_named(&mut *tx, &vault.name).await?;
                wrote.push(Touched::new("locked_vaults", "id", id));
            }
            self.store.save_first(tx, wrote).await?;
            for _ in 0..10 {
                match self.named(&vault.name).await? {
                    Some(saved) if saved == vault => return Ok(vault),
                    Some(_) => break,
                    None => sleep(Duration::from_millis(100)).await,
                }
            }
        }
        Err(AppError::Api(StatusCode::CONFLICT, "vault_changed"))
    }

    pub async fn change_named(&self, user: &User, name: &str, change: NamedChange) -> Result<NamedVault> {
        let mut vault = self
            .named(name)
            .await?
            .filter(|vault| vault.members.contains(&user.id))
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_vault"))?;
        if let Some(title) = change.title {
            vault.title = check_title(&title)?;
        }
        if let Some(members) = change.members {
            if members.is_empty() {
                return Err(bad("no_members"));
            }
            let people: BTreeSet<String> =
                self.people().await?.into_iter().map(|(id, _)| id).collect();
            if members
                .iter()
                .any(|member| !people.contains(member) && !vault.members.contains(member))
            {
                return Err(bad("unknown_person"));
            }
            vault.members = Members(members);
        }
        sqlx::query("UPDATE named_vaults SET title = $2, members = $3 WHERE name = $1")
            .bind(name)
            .bind(&vault.title)
            .bind(serde_json::to_string(&vault.members).map_err(AppError::internal)?)
            .execute(&self.pool)
            .await?;
        self.store.touched("named_vaults", "name", name);
        if !vault.deploys {
            self.locked_members_changed(name, &vault.members).await?;
        }
        self.sync_soon();
        Ok(vault)
    }

    pub async fn delete_named(&self, user: &User, name: &str) -> Result<()> {
        self.named(name)
            .await?
            .filter(|vault| vault.members.contains(&user.id))
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "no_vault"))?;
        self.forget_owner(NAMED, name).await?;
        self.delete_locked_named(name).await?;
        sqlx::query("DELETE FROM named_vaults WHERE name = $1")
            .bind(name)
            .execute(&self.pool)
            .await?;
        self.store.touched("named_vaults", "name", name);
        Ok(())
    }

    pub async fn people(&self) -> Result<Vec<(String, String)>> {
        if let Some(link) = self.link.get()
            && let Some(people) = link.people().await?
        {
            return Ok(people);
        }
        Ok(sqlx::query_as("SELECT id, username FROM users ORDER BY created_at, username")
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn deploy_secret(&self, vault: &str, name: &str) -> Result<Option<String>> {
        if !self.named(vault).await?.is_some_and(|v| v.deploys) {
            return Ok(None);
        }
        Ok(self
            .resolve(&[(NAMED, vault)], &[name.to_owned()])
            .await?
            .remove(name)
            .map(|(value, _)| value))
    }

    /// Triggers count every write, so the copy in memory is used until something changed.
    async fn sealed(&self) -> Result<Arc<Rows>> {
        let changes: i64 = sqlx::query_scalar("SELECT count FROM vault_changes")
            .fetch_one(&self.pool)
            .await?;
        let held = self.rows.read().unwrap().clone();
        if let Some(rows) = held.filter(|rows| rows.changes == changes) {
            return Ok(rows);
        }
        let vaults = sqlx::query_as("SELECT id, kind, owner FROM vaults ORDER BY created_at, id")
            .fetch_all(&self.pool)
            .await?;
        let listed: Vec<(String, Vec<u8>, String, Vec<u8>)> =
            sqlx::query_as("SELECT vault_id, lookup, id, sealed FROM secrets ORDER BY created_at, id")
                .fetch_all(&self.pool)
                .await?;
        let mut rows = Rows { changes, vaults, ..Rows::default() };
        for (vault, lookup, id, sealed) in listed {
            rows.secrets.entry(vault).or_default().entry(lookup).or_default().push((id, sealed));
        }
        let rows = Arc::new(rows);
        *self.rows.write().unwrap() = Some(rows.clone());
        Ok(rows)
    }

    async fn row_for(&self, kind: &str, owner: &str) -> Result<Option<VaultRow>> {
        Ok(self.sealed().await?.vault(kind, owner).cloned())
    }

    pub fn opened(&self, vault: &str) -> Option<Arc<Key>> {
        self.open.read().unwrap().get(vault).cloned()
    }

    async fn vault(&self, which: Which, user: &User, create: bool) -> Result<(String, Arc<Key>)> {
        let (kind, owner) = self.scope(which, user).await?;
        self.vault_for(kind, owner, create).await
    }

    async fn vault_for(
        &self,
        kind: &'static str,
        owner: String,
        create: bool,
    ) -> Result<(String, Arc<Key>)> {
        if let Some(row) = self.row_for(kind, &owner).await? {
            return self.unlocked(row.id).await;
        }
        if !create {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "no_vault"));
        }
        let _creating = self.creating.lock().await;
        for _ in 0..CREATE_TRIES {
            if let Some(row) = self.row_for(kind, &owner).await? {
                return self.unlocked(row.id).await;
            }
            let (id, key) = self.add_vault(kind, &owner).await?;
            for _ in 0..10 {
                match self.row_for(kind, &owner).await? {
                    Some(row) if row.id == id => {
                        self.open.write().unwrap().insert(id.clone(), key.clone());
                        self.sync_soon();
                        return Ok((id, key));
                    }
                    Some(_) => break,
                    None => sleep(Duration::from_millis(100)).await,
                }
            }
        }
        Err(AppError::Api(StatusCode::CONFLICT, "vault_changed"))
    }

    async fn unlocked(&self, id: String) -> Result<(String, Arc<Key>)> {
        if self.opened(&id).is_none() {
            self.unlock_shared().await?;
        }
        self.opened(&id).map(|key| (id, key)).ok_or_else(locked)
    }

    async fn add_vault(&self, kind: &'static str, owner: &str) -> Result<(String, Arc<Key>)> {
        let id = Uuid::new_v4().to_string();
        let key = Arc::new(Key::random()?);
        let keyring = if self.held(kind) {
            None
        } else {
            Some(self.keyring_public(owner).await?.ok_or_else(locked)?)
        };
        let me = self.keys()?;
        let mut holders = self.holders().await?;
        if !holders.iter().any(|holder| holder.id() == me.public.id()) {
            holders.push(me.public.clone());
        }
        let admins = match kind {
            PERSON => None,
            NAMED => Some(admin_list(&self.members_of(owner).await?)),
            _ => Some(admin_list(&self.admin_ids().await?)),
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
        let mut wrote = vec![Touched::new("vaults", "id", id.as_str())];
        if let Some(public) = &keyring {
            insert_keyring_wrap(&mut *tx, &id, owner, public, &key).await?;
            wrote.push(Touched::new("locked_keys", "vault_id", id.as_str()));
        } else {
            for public in &holders {
                let holder = public.id();
                let sealed = hybrid::seal(public, &key.0, &holder_context(&id, &holder))?;
                insert_wrap(&mut *tx, &id, &holder, &sealed).await?;
            }
            wrote.push(Touched::new("vault_keys", "vault_id", id.as_str()));
        }
        self.store.save_first(tx, wrote).await?;
        Ok((id, key))
    }

    async fn holders(&self) -> Result<Vec<Public>> {
        let rows: Vec<(String, Vec<u8>)> =
            sqlx::query_as("SELECT id, public_key FROM vault_holders")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, key)| Public::new(key).ok().filter(|public| public.id() == id))
            .collect())
    }

    pub async fn status(&self, user: &User) -> Result<Status> {
        let (protection, holder) = match &*self.me.read().unwrap() {
            Some((keys, protection)) => (Some(*protection), Some(keys.public.id())),
            None => (None, None),
        };
        let mut vaults = Vec::new();
        let mut kinds = vec![(Which::Mine, None)];
        if user.role == ADMIN {
            kinds.push((Which::Server, None));
        }
        for named in self.named_vaults().await? {
            if named.members.contains(&user.id) && named.deploys {
                kinds.push((Which::Named(named.name.clone()), Some(named)));
            }
        }
        for (which, named) in kinds {
            let row = self.vault_row(which.clone(), user).await?;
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
                    Which::Mine => "mine".into(),
                    Which::Server => "server".into(),
                    Which::Named(name) => name,
                },
                title: named.as_ref().map(|n| n.title.clone()),
                deploys: named.as_ref().is_some_and(|n| n.deploys),
                members: named.map(|n| n.members.0),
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
        self.sealed().await?.find(vault, key, name)
    }

    pub async fn names_in(&self, kind: &str, owner: &str) -> Result<Option<Vec<Named>>> {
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

    pub async fn shared_secrets(&self) -> Result<Option<Vec<Named>>> {
        self.names_in(SERVER, "").await
    }

    pub async fn owners(&self, kind: &str) -> Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT DISTINCT owner FROM vaults WHERE kind = $1 ORDER BY owner")
                .bind(kind)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn set_secret_in(
        &self,
        kind: &'static str,
        owner: &str,
        name: &str,
        value: &str,
    ) -> Result<()> {
        if value.len() > MAX_VALUE {
            return Err(bad("value_too_long"));
        }
        let (vault, key) = self.vault_for(kind, owner.to_owned(), true).await?;
        let _saving = self.saving.lock().await;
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

    pub async fn delete_secret_in(&self, kind: &str, owner: &str, name: &str) -> Result<bool> {
        let Some(row) = self.row_for(kind, owner).await? else {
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

    pub async fn forget_owner(&self, kind: &str, owner: &str) -> Result<()> {
        let vaults: Vec<String> =
            sqlx::query_scalar("SELECT id FROM vaults WHERE kind = $1 AND owner = $2")
                .bind(kind)
                .bind(owner)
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
                "DELETE FROM locked_keys WHERE vault_id = $1",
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
            self.store.touched("locked_keys", "vault_id", vault.as_str());
            self.store.touched("vaults", "id", vault.as_str());
            self.open.write().unwrap().remove(&vault);
        }
        Ok(())
    }

    /// Finds each name in the first of `sources` (vault kind and owner) that has it, with that source's index.
    pub async fn resolve(
        &self,
        sources: &[(&str, &str)],
        names: &[String],
    ) -> Result<BTreeMap<String, (String, usize)>> {
        let mut found = BTreeMap::new();
        if names.is_empty() {
            return Ok(found);
        }
        let rows = self.sealed().await?;
        for (from, &(kind, owner)) in sources.iter().enumerate() {
            let Some(row) = rows.vault(kind, owner) else {
                continue;
            };
            let key = self.opened(&row.id).ok_or_else(locked)?;
            for name in names {
                if found.contains_key(name) {
                    continue;
                }
                if let Some((_, item)) = rows.find(&row.id, &key, name)? {
                    found.insert(name.clone(), (item.value, from));
                }
            }
        }
        Ok(found)
    }

    pub async fn server_secret(&self, name: &str) -> Result<Option<String>> {
        let rows = self.sealed().await?;
        let Some(vault) = rows.vaults.iter().find(|row| row.kind == SERVER) else {
            return Ok(None);
        };
        let key = self.opened(&vault.id).ok_or_else(locked)?;
        Ok(rows.find(&vault.id, &key, name)?.map(|(_, item)| item.value))
    }

    pub async fn server_secrets(&self, name: &str) -> Result<Vec<(String, String)>> {
        let rows = self.sealed().await?;
        let Some(vault) = rows.vaults.iter().find(|row| row.kind == SERVER) else {
            return Ok(Vec::new());
        };
        let key = self.opened(&vault.id).ok_or_else(locked)?;
        rows.named(&vault.id, &key, name)?
            .iter()
            .map(|(id, sealed)| Ok((id.clone(), key.open_item(&vault.id, id, sealed)?.value)))
            .collect()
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
        let _saving = self.saving.lock().await;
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

    async fn start_request(&self, user: &str, holder: &Public, vault: &str) -> Result<VaultGrant> {
        self.link()?.start_request(user, holder, vault).await
    }

    async fn request_status(&self, user: &str, id: &str) -> Result<Option<GrantedKeys>> {
        self.link()?.request_status(user, id).await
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
        crate::changes::emit(&["secrets", "vaults"]);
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
            sqlx::query_as("SELECT vault_id, sealed FROM vault_keys WHERE holder_id = $1 AND vault_id IN (SELECT id FROM vaults)")
                .bind(&holder)
                .fetch_all(&self.pool)
                .await?;
        let sealed_vaults = self.sealed_vaults().await?;
        for (vault, sealed) in wraps {
            if self.opened(&vault).is_some() || sealed_vaults.contains(&vault) {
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

    pub fn use_link(&self, link: Arc<dyn Link>) {
        let _ = self.link.set(link);
    }

    fn link(&self) -> Result<&Arc<dyn Link>> {
        self.link
            .get()
            .ok_or(AppError::Api(StatusCode::CONFLICT, "not_signed_in"))
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub async fn rows(&self) -> Result<Vec<VaultRow>> {
        Ok(sqlx::query_as("SELECT id, kind, owner FROM vaults")
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn rotate_open(&self) {
        let _rotating = self.rotating.lock().await;
        let open: Vec<String> = self.open.read().unwrap().keys().cloned().collect();
        for vault in open {
            if let Err(error) = self.rotate(&vault).await {
                tracing::warn!(%error, vault, "couldn't change a vault's key");
            }
        }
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
        if let Some(link) = self.link.get() {
            ids.extend(link.admins().await?);
        }
        Ok(ids)
    }

    async fn members_of(&self, name: &str) -> Result<BTreeSet<String>> {
        Ok(self
            .named(name)
            .await?
            .map(|vault| vault.members.iter().map(|id| format!("user:{id}")).collect())
            .unwrap_or_default())
    }

    pub async fn check_admins(&self) -> Result<()> {
        let _rotating = self.rotating.lock().await;
        let admins_now = self.admin_ids().await?;
        let rows: Vec<(String, String, String, Option<String>)> =
            sqlx::query_as("SELECT id, kind, owner, admins FROM vaults WHERE kind <> $1")
                .bind(PERSON)
                .fetch_all(&self.pool)
                .await?;
        for (vault, kind, owner, admins) in rows {
            let current = if kind == NAMED {
                self.members_of(&owner).await?
            } else {
                admins_now.clone()
            };
            let recorded: Option<BTreeSet<String>> =
                admins.and_then(|admins| serde_json::from_str(&admins).ok());
            let vault = match recorded {
                Some(recorded) if !recorded.is_subset(&current) => {
                    if self.opened(&vault).is_none() {
                        tracing::warn!(vault, "an admin was removed but this vault is locked here");
                        continue;
                    }
                    tracing::info!(vault, "someone lost access; changing the vault's key");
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
        if self.held(&kind) {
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
        } else if let Some(public) = self.keyring_public(&owner).await? {
            insert_keyring_wrap(&mut *tx, &id, &owner, &public, &key).await?;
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
        for table in ["vault_keys", "vault_cloud", "locked_keys"] {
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
            self.store.touched("locked_keys", "vault_id", vault);
        }
        self.store.touched("vault_cloud", "vault_id", old);
        for (secret, _) in &secrets {
            self.store.touched("secrets", "id", secret.as_str());
        }
        if let Some(link) = self.link.get() {
            link.forget_wraps(self, &[old.to_owned()]).await?;
        }
        self.sync_soon();
        Ok(id)
    }

    async fn tend(&self) -> Result<()> {
        let public = self.keys()?.public.clone();
        self.save_holder(&public).await?;
        let opened = self.open.read().unwrap().len();
        self.unlock_shared().await?;
        if self.open.read().unwrap().len() != opened {
            crate::changes::emit(&["secrets", "vaults"]);
        }
        match self.link.get() {
            Some(link) => link.tend(self).await?,
            None => self.check_admins().await?,
        }
        self.share_with_holders().await?;
        if self.link.get().is_some_and(|link| link.cloud_changed()) {
            *self.cloud_synced.lock().unwrap() = None;
        }
        let due = self
            .cloud_synced
            .lock()
            .unwrap()
            .is_none_or(|at| at.elapsed() >= CLOUD_EVERY);
        if due {
            if let Err(error) = self.sync_cloud().await {
                tracing::debug!(%error, "couldn't sync vault keys with innaticalCloud");
            }
            *self.cloud_synced.lock().unwrap() = Some(Instant::now());
        }
        Ok(())
    }

    async fn share_with_holders(&self) -> Result<()> {
        let sealed = self.sealed_vaults().await?;
        let open: Vec<(String, Arc<Key>)> = self
            .open
            .read()
            .unwrap()
            .iter()
            .filter(|(id, _)| !sealed.contains(*id))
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

    async fn sync_cloud(&self) -> Result<()> {
        match self.link.get() {
            Some(link) => link.sync_cloud(self).await,
            None => Ok(()),
        }
    }

    pub async fn forget_account(&self, user: &str) -> Result<()> {
        match self.link.get() {
            Some(link) => link.forget_account(self, user).await,
            None => Ok(()),
        }
    }

    pub async fn synced(&self, vault: &str, account: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM vault_cloud WHERE vault_id = $1 AND account_id = $2)",
        )
        .bind(vault)
        .bind(account)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn pin(&self, vault: &str, account: &str, hash: &[u8]) -> Result<()> {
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

    pub async fn pinned(&self, account: &str, hash: &[u8]) -> Result<bool> {
        let known: Vec<Vec<u8>> =
            sqlx::query_scalar("SELECT DISTINCT key_hash FROM vault_cloud WHERE account_id = $1")
                .bind(account)
                .fetch_all(&self.pool)
                .await?;
        Ok(known.iter().all(|known| known == hash))
    }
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

fn check_title(title: &str) -> Result<String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE || title.chars().any(char::is_control) {
        return Err(bad("invalid_title"));
    }
    Ok(title.to_owned())
}

async fn insert_keyring_wrap<'e>(
    db: impl sqlx::SqliteExecutor<'e>,
    vault: &str,
    owner: &str,
    public: &Public,
    key: &Key,
) -> Result<()> {
    let sealed = hybrid::seal(public, &key.0, &locked::wrap_context(vault, owner))?;
    sqlx::query(
        "INSERT INTO locked_keys (id, vault_id, user_id, sealed) VALUES ($1, $2, $3, $4)
         ON CONFLICT (id) DO UPDATE SET sealed = excluded.sealed",
    )
    .bind(format!("{vault}:{owner}"))
    .bind(vault)
    .bind(owner)
    .bind(sealed)
    .execute(db)
    .await?;
    Ok(())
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

    #[tokio::test]
    async fn secrets_written_past_the_vaults_are_noticed() {
        let dir = std::env::temp_dir().join(format!("innos-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("innos.db")).await.unwrap();
        let vaults = Vaults::new(store.clone(), &dir);
        let key = Arc::new(Key::random().unwrap());
        vaults.open.write().unwrap().insert("v1".into(), key.clone());
        let sealed = |value: &str| {
            let item = Item { name: "TOKEN".into(), value: value.into(), ..Item::default() };
            key.seal_item("v1", "s1", &item).unwrap()
        };
        let read = async || vaults.server_secret("TOKEN").await.unwrap();
        assert_eq!(read().await, None);
        sqlx::query("INSERT INTO vaults (id, kind, owner, check_hash, created_at) VALUES ('v1', $1, '', x'00', 1)")
            .bind(SERVER)
            .execute(&store.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO secrets (id, vault_id, lookup, sealed, created_at, updated_at) VALUES ('s1', 'v1', $1, $2, 1, 1)")
            .bind(key.lookup("v1", "TOKEN").unwrap())
            .bind(sealed("first"))
            .execute(&store.pool())
            .await
            .unwrap();
        assert_eq!(read().await.as_deref(), Some("first"));
        assert!(Arc::ptr_eq(&vaults.sealed().await.unwrap(), &vaults.sealed().await.unwrap()));

        let mut tx = store.pool().begin().await.unwrap();
        sqlx::query("UPDATE secrets SET sealed = $1").bind(sealed("second")).execute(&mut *tx).await.unwrap();
        assert_eq!(read().await.as_deref(), Some("first"));
        tx.commit().await.unwrap();
        assert_eq!(read().await.as_deref(), Some("second"));

        vaults.open.write().unwrap().clear();
        assert!(vaults.server_secret("TOKEN").await.is_err());
        sqlx::query("DELETE FROM secrets").execute(&store.pool()).await.unwrap();
        vaults.open.write().unwrap().insert("v1".into(), key.clone());
        assert_eq!(read().await, None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
