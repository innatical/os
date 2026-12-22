use std::{collections::BTreeMap, sync::Arc};

use innos_seal::{Keys, Public, b64, context, open_box, password_key, random, seal, seal_box};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Api, ApiError, Result, ops::encode};

const MAX_HISTORY: usize = 20;

#[derive(Clone, Debug, Deserialize)]
pub struct KeyringView {
    pub person: String,
    pub keyring: Option<Keyring>,
    #[serde(default)]
    pub changed: bool,
    pub linked: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Keyring {
    pub public: Public,
    #[serde(with = "b64")]
    pub ring: Vec<u8>,
    pub password: Option<PasswordLock>,
    pub cloud: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PasswordLock {
    #[serde(with = "b64")]
    pub salt: Vec<u8>,
    #[serde(with = "b64")]
    pub sealed: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LockedVault {
    pub id: String,
    pub name: String,
    pub title: String,
    pub personal: bool,
    pub members: Vec<String>,
    #[serde(default, with = "opt_b64")]
    pub wrap: Option<Vec<u8>>,
    pub rotate: bool,
    pub keyed: bool,
    pub people: Vec<Waiting>,
    pub missing: Vec<String>,
    pub items: usize,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Waiting {
    pub person: String,
    pub public: Public,
}

#[derive(Clone, Debug, Deserialize)]
struct SealedItem {
    id: String,
    #[serde(with = "b64")]
    sealed: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CloudUnlock {
    pub id: String,
    pub url: String,
    pub cloud_id: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Login,
    Card,
    Note,
    SshKey,
    ApiKey,
    Identity,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    #[default]
    Text,
    Hidden,
    Totp,
    Multiline,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub kind: FieldKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Past {
    pub label: String,
    pub value: String,
    pub until: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(default)]
    pub kind: Kind,
    pub title: String,
    #[serde(default)]
    pub fields: Vec<Field>,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default)]
    pub history: Vec<Past>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Login,
        Kind::Card,
        Kind::Note,
        Kind::SshKey,
        Kind::ApiKey,
        Kind::Identity,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Login => "Login",
            Kind::Card => "Card",
            Kind::Note => "Secure note",
            Kind::SshKey => "SSH key",
            Kind::ApiKey => "API key",
            Kind::Identity => "Identity",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Kind::Login => "key",
            Kind::Card => "credit-card",
            Kind::Note => "note-sticky",
            Kind::SshKey => "terminal",
            Kind::ApiKey => "code",
            Kind::Identity => "id-card",
        }
    }

    pub fn template(self) -> Vec<Field> {
        let field = |key: &str, label: &str, kind| Field {
            key: key.into(),
            label: label.into(),
            value: String::new(),
            kind,
        };
        use FieldKind::*;
        match self {
            Kind::Login => vec![
                field("username", "Username", Text),
                field("password", "Password", Hidden),
                field("totp", "One-time code", Totp),
            ],
            Kind::Card => vec![
                field("holder", "Name on card", Text),
                field("number", "Number", Hidden),
                field("expires", "Expires", Text),
                field("code", "Security code", Hidden),
                field("pin", "PIN", Hidden),
            ],
            Kind::Note => Vec::new(),
            Kind::SshKey => vec![
                field("private", "Private key", Hidden),
                field("public", "Public key", Multiline),
                field("passphrase", "Passphrase", Hidden),
            ],
            Kind::ApiKey => vec![
                field("key", "Key", Hidden),
                field("account", "Account", Text),
                field("expires", "Expires", Text),
            ],
            Kind::Identity => vec![
                field("name", "Full name", Text),
                field("email", "Email", Text),
                field("phone", "Phone", Text),
                field("address", "Address", Multiline),
                field("birthday", "Birthday", Text),
            ],
        }
    }
}

impl Entry {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            fields: kind.template(),
            ..Self::default()
        }
    }

    pub fn value(&self, key: &str) -> &str {
        self.fields
            .iter()
            .find(|field| field.key == key)
            .map(|field| field.value.as_str())
            .unwrap_or("")
    }

    pub fn subtitle(&self) -> String {
        let first = match self.kind {
            Kind::Login => self.value("username").to_owned(),
            Kind::Card => {
                let number = self.value("number");
                let tail: String = number.chars().filter(char::is_ascii_digit).collect();
                match tail.len() {
                    0 => String::new(),
                    n => format!("•••• {}", &tail[n.saturating_sub(4)..]),
                }
            }
            Kind::Identity => self.value("email").to_owned(),
            Kind::ApiKey => self.value("account").to_owned(),
            Kind::SshKey => self
                .value("public")
                .split_whitespace()
                .nth(2)
                .unwrap_or("")
                .to_owned(),
            Kind::Note => self.notes.lines().next().unwrap_or("").to_owned(),
        };
        if first.is_empty() {
            self.urls.first().map(|url| host(url)).unwrap_or_default()
        } else {
            first
        }
    }

    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return true;
        }
        self.title.to_lowercase().contains(&query)
            || self.urls.iter().any(|url| url.to_lowercase().contains(&query))
            || self.fields.iter().any(|field| {
                field.kind == FieldKind::Text && field.value.to_lowercase().contains(&query)
            })
    }

    pub fn for_site(&self, url: &str) -> bool {
        let wanted = host(url);
        !wanted.is_empty()
            && self.urls.iter().any(|saved| {
                let saved = host(saved);
                saved == wanted || wanted.ends_with(&format!(".{saved}"))
            })
    }

    pub fn remember(&mut self, old: &Entry, now: i64) {
        for field in &old.fields {
            if !matches!(field.kind, FieldKind::Hidden | FieldKind::Totp) || field.value.is_empty() {
                continue;
            }
            let kept = self.fields.iter().find(|f| f.key == field.key);
            if kept.is_some_and(|kept| kept.value == field.value) {
                continue;
            }
            self.history.insert(
                0,
                Past {
                    label: field.label.clone(),
                    value: field.value.clone(),
                    until: now,
                },
            );
        }
        self.history.truncate(MAX_HISTORY);
    }
}

pub fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    let host = host.split(':').next().unwrap_or("");
    host.trim_start_matches("www.").to_lowercase()
}

#[derive(Clone)]
pub struct Unlocked {
    pub person: String,
    keys: Arc<Keys>,
    ring_key: [u8; 32],
}

#[derive(Clone)]
pub struct Opened {
    pub vault: LockedVault,
    key: [u8; 32],
    pub entries: Vec<(String, Entry)>,
}

fn failed(error: impl std::fmt::Display) -> ApiError {
    ApiError::new(error.to_string())
}

fn wrong_password() -> ApiError {
    ApiError::new("That password isn't right.".to_owned())
}

impl Unlocked {
    fn open_ring(person: &str, keyring: &Keyring, ring_key: [u8; 32]) -> Result<Self> {
        let opened = open_box(&ring_key, &keyring.ring, &context::ring(person)).map_err(failed)?;
        let keys = Keys::from_bytes(&opened).map_err(failed)?;
        if keys.public != keyring.public {
            return Err(failed("This keyring doesn't match its public key."));
        }
        Ok(Self {
            person: person.to_owned(),
            keys: Arc::new(keys),
            ring_key,
        })
    }

    pub fn with_password(view: &KeyringView, password: &str) -> Result<Self> {
        let keyring = view.keyring.as_ref().ok_or_else(|| failed("No keyring yet."))?;
        let lock = keyring
            .password
            .as_ref()
            .ok_or_else(|| failed("This keyring has no password. Unlock it with innaticalID."))?;
        let key = password_key(password, &lock.salt).map_err(failed)?;
        let ring_key: [u8; 32] = open_box(&key, &lock.sealed, &context::password(&view.person))
            .map_err(|_| wrong_password())?
            .try_into()
            .map_err(|_| wrong_password())?;
        Self::open_ring(&view.person, keyring, ring_key)
    }

    fn vault_key(&self, vault: &LockedVault) -> Option<[u8; 32]> {
        let wrap = vault.wrap.as_ref()?;
        self.keys
            .open(wrap, &context::wrap(&vault.id, &self.person))
            .ok()?
            .try_into()
            .ok()
    }

    fn password_lock(&self, password: &str) -> Result<PasswordLock> {
        let salt: [u8; innos_seal::SALT] = random().map_err(failed)?;
        let key = password_key(password, &salt).map_err(failed)?;
        Ok(PasswordLock {
            salt: salt.to_vec(),
            sealed: seal_box(&key, &self.ring_key, &context::password(&self.person))
                .map_err(failed)?,
        })
    }
}

impl Opened {
    pub fn seal(&self, id: &str, entry: &Entry) -> Result<Vec<u8>> {
        let plain = serde_json::to_vec(entry).map_err(failed)?;
        seal_box(&self.key, &plain, &context::item(&self.vault.id, id)).map_err(failed)
    }
}

fn wrap_for(vault: &str, person: &str, public: &Public, key: &[u8; 32]) -> Result<String> {
    Ok(b64::encode(
        &seal(public, key, &context::wrap(vault, person)).map_err(failed)?,
    ))
}

fn new_id() -> Result<String> {
    Ok(b64::encode(&random::<16>().map_err(failed)?).replace('_', "-"))
}

impl Api {
    pub async fn keyring(&self) -> Result<KeyringView> {
        self.get("/keyring").await
    }

    pub async fn create_keyring(&self, view: &KeyringView, password: Option<&str>) -> Result<Unlocked> {
        let keys = Keys::generate().map_err(failed)?;
        let ring_key: [u8; 32] = random().map_err(failed)?;
        let unlocked = Unlocked {
            person: view.person.clone(),
            keys: Arc::new(keys),
            ring_key,
        };
        let password = match password {
            Some(password) => Some(unlocked.password_lock(password)?),
            None => None,
        };
        let ring = seal_box(&ring_key, &unlocked.keys.to_bytes(), &context::ring(&view.person))
            .map_err(failed)?;
        let _: Value = self
            .post(
                "/keyring",
                json!({
                    "public": unlocked.keys.public,
                    "ring": b64::encode(&ring),
                    "password": password,
                }),
            )
            .await?;
        Ok(unlocked)
    }

    pub async fn set_keyring_password(&self, unlocked: &Unlocked, password: &str) -> Result<()> {
        let lock = unlocked.password_lock(password)?;
        self.put::<Value>("/keyring/password", lock).await.map(drop)
    }

    pub async fn remove_keyring_password(&self) -> Result<()> {
        self.delete::<Value>("/keyring/password").await.map(drop)
    }

    pub async fn reset_keyring(&self) -> Result<()> {
        self.delete::<Value>("/keyring").await.map(drop)
    }

    pub async fn enable_cloud_unlock(&self, unlocked: &Unlocked) -> Result<()> {
        #[derive(Deserialize)]
        struct CloudKey {
            account_id: String,
            public: Public,
            cloud_id: String,
        }
        let key: CloudKey = self.get("/keyring/cloud").await?;
        let sealed = seal(
            &key.public,
            &unlocked.ring_key,
            &context::account(&key.cloud_id, &key.account_id),
        )
        .map_err(failed)?;
        self.put::<Value>("/keyring/cloud", json!({ "sealed": b64::encode(&sealed) }))
            .await
            .map(drop)
    }

    pub async fn start_cloud_unlock(&self) -> Result<(Arc<Keys>, CloudUnlock)> {
        let holder = Keys::generate().map_err(failed)?;
        let started: CloudUnlock = self
            .post("/keyring/unlock", json!({ "holder": holder.public }))
            .await?;
        Ok((Arc::new(holder), started))
    }

    pub async fn cloud_unlock_status(
        &self,
        view: &KeyringView,
        holder: &Keys,
        started: &CloudUnlock,
    ) -> Result<Option<Unlocked>> {
        #[derive(Deserialize)]
        struct Status {
            status: String,
            #[serde(default, with = "opt_b64")]
            sealed: Option<Vec<u8>>,
        }
        let status: Status = self
            .get(&format!("/keyring/unlock/{}", encode(&started.id)))
            .await?;
        match (status.status.as_str(), status.sealed) {
            ("pending", _) => Ok(None),
            ("approved", Some(sealed)) => {
                let keyring = view.keyring.as_ref().ok_or_else(|| failed("No keyring yet."))?;
                let ring_key: [u8; 32] = holder
                    .open(&sealed, &context::holder(&started.cloud_id, &holder.public.id()))
                    .map_err(failed)?
                    .try_into()
                    .map_err(|_| failed("The unlock reply was damaged."))?;
                Unlocked::open_ring(&view.person, keyring, ring_key).map(Some)
            }
            _ => Err(failed("The unlock was denied.")),
        }
    }

    async fn ring_key(&self, path: &str, password: &str) -> Result<[u8; 32]> {
        #[derive(Deserialize)]
        struct Ring {
            #[serde(with = "b64")]
            ring_key: Vec<u8>,
        }
        let ring: Ring = self.post(path, json!({ "password": password })).await?;
        ring.ring_key
            .try_into()
            .map_err(|_| failed("The keyring reply was damaged."))
    }

    pub async fn open_keyring(&self, password: &str) -> Result<Unlocked> {
        let ring_key = self.ring_key("/keyring/open", password).await?;
        let view = self.keyring().await?;
        let keyring = view.keyring.as_ref().ok_or_else(|| failed("No keyring yet."))?;
        Unlocked::open_ring(&view.person, keyring, ring_key)
    }

    pub async fn previous_keyring_password(&self, view: &KeyringView, password: &str) -> Result<Unlocked> {
        let ring_key = self.ring_key("/keyring/previous", password).await?;
        let keyring = view.keyring.as_ref().ok_or_else(|| failed("No keyring yet."))?;
        Unlocked::open_ring(&view.person, keyring, ring_key)
    }

    pub async fn share_keyring_session(&self, unlocked: &Unlocked) -> Result<()> {
        self.post::<Value>(
            "/keyring/session",
            json!({ "ring_key": b64::encode(&unlocked.ring_key) }),
        )
        .await
        .map(drop)
    }

    pub async fn locked_vaults(&self) -> Result<Vec<LockedVault>> {
        self.get("/locked").await
    }

    async fn sealed_items(&self, vault: &str) -> Result<Vec<SealedItem>> {
        self.get(&format!("/locked/{}/items", encode(vault))).await
    }

    async fn rekey(&self, unlocked: &Unlocked, vault: &LockedVault, old: Option<[u8; 32]>) -> Result<[u8; 32]> {
        let key: [u8; 32] = random().map_err(failed)?;
        let mut wraps = BTreeMap::new();
        wraps.insert(
            unlocked.person.clone(),
            wrap_for(&vault.id, &unlocked.person, &unlocked.keys.public, &key)?,
        );
        for waiting in vault.people.iter().filter(|w| w.person != unlocked.person) {
            wraps.insert(
                waiting.person.clone(),
                wrap_for(&vault.id, &waiting.person, &waiting.public, &key)?,
            );
        }
        let mut items = BTreeMap::new();
        if let Some(old) = old {
            for item in self.sealed_items(&vault.id).await? {
                let plain = open_box(&old, &item.sealed, &context::item(&vault.id, &item.id))
                    .map_err(failed)?;
                let sealed = seal_box(&key, &plain, &context::item(&vault.id, &item.id))
                    .map_err(failed)?;
                items.insert(item.id, b64::encode(&sealed));
            }
        }
        let _: Value = self
            .post(
                &format!("/locked/{}/rotate", encode(&vault.id)),
                json!({ "wraps": wraps, "items": items }),
            )
            .await?;
        Ok(key)
    }

    pub async fn open_locked(&self, unlocked: &Unlocked, vault: &LockedVault) -> Result<Opened> {
        let key = match unlocked.vault_key(vault) {
            Some(key) if vault.rotate => self.rekey(unlocked, vault, Some(key)).await?,
            Some(key) => {
                let mut wraps = BTreeMap::new();
                let missing = vault.people.iter().filter(|w| {
                    w.person != unlocked.person && vault.missing.contains(&w.person)
                });
                for waiting in missing {
                    wraps.insert(
                        waiting.person.clone(),
                        wrap_for(&vault.id, &waiting.person, &waiting.public, &key)?,
                    );
                }
                if !wraps.is_empty() {
                    let _: Value = self
                        .post(
                            &format!("/locked/{}/keys", encode(&vault.id)),
                            json!({ "wraps": wraps }),
                        )
                        .await?;
                }
                key
            }
            None if !vault.keyed => self.rekey(unlocked, vault, None).await?,
            None => {
                return Err(failed(
                    "Someone who already has this vault needs to open it once to share it with you.",
                ));
            }
        };
        let mut entries = Vec::new();
        for item in self.sealed_items(&vault.id).await? {
            let Ok(plain) = open_box(&key, &item.sealed, &context::item(&vault.id, &item.id)) else {
                continue;
            };
            if let Ok(entry) = serde_json::from_slice::<Entry>(&plain) {
                entries.push((item.id, entry));
            }
        }
        entries.sort_by(|(_, a), (_, b)| {
            b.favorite
                .cmp(&a.favorite)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
        Ok(Opened {
            vault: vault.clone(),
            key,
            entries,
        })
    }

    pub async fn save_entry(&self, opened: &Opened, id: Option<&str>, entry: &Entry) -> Result<String> {
        let id = match id {
            Some(id) => id.to_owned(),
            None => new_id()?,
        };
        let sealed = opened.seal(&id, entry)?;
        let _: Value = self
            .put(
                &format!("/locked/{}/items/{}", encode(&opened.vault.id), encode(&id)),
                json!({ "sealed": b64::encode(&sealed) }),
            )
            .await?;
        Ok(id)
    }

    pub async fn delete_entry(&self, opened: &Opened, id: &str) -> Result<()> {
        self.delete::<Value>(&format!(
            "/locked/{}/items/{}",
            encode(&opened.vault.id),
            encode(id)
        ))
        .await
        .map(drop)
    }
}

mod opt_b64 {
    use serde::{Deserialize, Deserializer, de::Error};

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<u8>>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|text| innos_seal::b64::decode(&text).ok_or_else(|| D::Error::custom("invalid base64url")))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_old_secrets() {
        let mut old = Entry::new(Kind::Login);
        old.fields[0].value = "ada".into();
        old.fields[1].value = "first".into();
        let mut new = old.clone();
        new.fields[1].value = "second".into();
        new.fields[0].value = "ada2".into();
        new.remember(&old, 5);
        assert_eq!(new.history, vec![Past { label: "Password".into(), value: "first".into(), until: 5 }]);
        let unchanged = new.clone();
        new.remember(&unchanged, 6);
        assert_eq!(new.history.len(), 1);
    }

    #[test]
    fn finds_logins_for_a_site() {
        let mut entry = Entry::new(Kind::Login);
        entry.urls = vec!["https://www.example.com/login".into()];
        assert!(entry.for_site("https://accounts.example.com/"));
        assert!(entry.for_site("example.com"));
        assert!(!entry.for_site("https://example.org"));
        assert!(!entry.for_site("https://notexample.com"));
        assert_eq!(host("http://ada@Example.com:8080/x"), "example.com");
    }
}
