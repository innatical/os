mod innos;

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use zbus::{
    ObjectPath, ObjectServer, OwnedObjectPath, OwnedVariant, Variant, connection, fdo, interface,
    object_server::SignalEmitter, zvariant::Type,
};

use innos::{Failure, Innos, Item, Listed};

const SERVICE: &str = "/org/freedesktop/secrets";
const COLLECTION: &str = "/org/freedesktop/secrets/collection/login";
const DEFAULT_ALIAS: &str = "/org/freedesktop/secrets/aliases/default";
const LABEL: &str = "org.freedesktop.Secret.Item.Label";
const ATTRIBUTES: &str = "org.freedesktop.Secret.Item.Attributes";

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.Secret.Error")]
enum SecretError {
    #[zbus(error)]
    ZBus(zbus::Error),
    IsLocked(String),
    NoSession(String),
    NoSuchObject(String),
}

impl From<Failure> for SecretError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Locked => Self::IsLocked("the vault is locked on this server".into()),
            Failure::Missing => Self::NoSuchObject("no such item".into()),
            Failure::Other(reason) => Self::ZBus(zbus::Error::Failure(reason)),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Type)]
struct Secret {
    session: OwnedObjectPath,
    parameters: Vec<u8>,
    value: Vec<u8>,
    content_type: String,
}

struct Keyring {
    innos: Innos,
    connection: std::sync::OnceLock<zbus::Connection>,
    sessions: Mutex<HashSet<String>>,
    registered: Mutex<HashSet<String>>,
    next_session: AtomicU64,
}

fn path(raw: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(raw.to_owned()).expect("valid object path")
}

fn root() -> OwnedObjectPath {
    path("/")
}

fn item_path(id: &str) -> OwnedObjectPath {
    path(&format!("{COLLECTION}/{}", id.replace('-', "_")))
}

fn item_id(path: &ObjectPath<'_>) -> Option<String> {
    let id = path.as_str().strip_prefix(COLLECTION)?.strip_prefix('/')?;
    let id = id.replace('_', "-");
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

fn matches(item: &Listed, wanted: &HashMap<String, String>) -> bool {
    wanted
        .iter()
        .all(|(key, value)| item.attributes.get(key) == Some(value))
}

fn encode(secret: &Secret) -> (String, bool) {
    match std::str::from_utf8(&secret.value) {
        Ok(text) => (text.to_owned(), false),
        Err(_) => (STANDARD.encode(&secret.value), true),
    }
}

fn decode(item: &Item) -> Vec<u8> {
    if item.binary {
        STANDARD.decode(&item.value).unwrap_or_default()
    } else {
        item.value.clone().into_bytes()
    }
}

impl Keyring {
    fn server(&self) -> fdo::Result<&ObjectServer> {
        self.connection
            .get()
            .map(zbus::Connection::object_server)
            .ok_or_else(|| fdo::Error::Failed("not connected yet".into()))
    }

    fn check_session(&self, session: &ObjectPath<'_>) -> Result<(), SecretError> {
        if self.sessions.lock().unwrap().contains(session.as_str()) {
            Ok(())
        } else {
            Err(SecretError::NoSession("open a session first".into()))
        }
    }

    async fn items(self: &Arc<Self>, server: &ObjectServer) -> Result<Vec<Listed>, SecretError> {
        let listed = self.innos.list().await?;
        let wanted: HashSet<String> = listed
            .iter()
            .map(|item| item_path(&item.id).to_string())
            .collect();
        let (added, removed) = {
            let registered = self.registered.lock().unwrap();
            let added: Vec<String> = wanted.difference(&registered).cloned().collect();
            let removed: Vec<String> = registered.difference(&wanted).cloned().collect();
            (added, removed)
        };
        for raw in &added {
            let object = ItemObject {
                keyring: self.clone(),
                path: path(raw),
            };
            server.at(raw.as_str(), object).await?;
        }
        for raw in &removed {
            server.remove::<ItemObject, _>(raw.as_str()).await?;
        }
        let mut registered = self.registered.lock().unwrap();
        registered.extend(added);
        for raw in removed {
            registered.remove(&raw);
        }
        Ok(listed)
    }

    async fn search(
        self: &Arc<Self>,
        server: &ObjectServer,
        wanted: &HashMap<String, String>,
    ) -> Result<Vec<OwnedObjectPath>, SecretError> {
        Ok(self
            .items(server)
            .await?
            .iter()
            .filter(|item| matches(item, wanted))
            .map(|item| item_path(&item.id))
            .collect())
    }

    async fn listed(
        self: &Arc<Self>,
        server: &ObjectServer,
        id: &str,
    ) -> Result<Listed, SecretError> {
        self.items(server)
            .await?
            .into_iter()
            .find(|item| item.id == id)
            .ok_or_else(|| SecretError::NoSuchObject("no such item".into()))
    }
}

struct Service {
    keyring: Arc<Keyring>,
}

#[interface(name = "org.freedesktop.Secret.Service")]
impl Service {
    async fn open_session(
        &self,
        algorithm: &str,
        _input: Variant<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<(OwnedVariant, OwnedObjectPath)> {
        if algorithm != "plain" {
            return Err(fdo::Error::NotSupported(format!(
                "{algorithm} isn't supported; secrets stay on this computer's session bus"
            )));
        }
        let number = self.keyring.next_session.fetch_add(1, Ordering::Relaxed);
        let session = path(&format!("{SERVICE}/session/s{number}"));
        server
            .at(
                session.as_str(),
                Session {
                    keyring: self.keyring.clone(),
                    path: session.clone(),
                },
            )
            .await?;
        self.keyring
            .sessions
            .lock()
            .unwrap()
            .insert(session.to_string());
        let output = OwnedVariant::try_from(Variant::from("")).map_err(zbus::Error::from)?;
        Ok((output, session))
    }

    async fn create_collection(
        &self,
        _properties: HashMap<String, OwnedVariant>,
        _alias: &str,
    ) -> (OwnedObjectPath, OwnedObjectPath) {
        (path(COLLECTION), root())
    }

    async fn search_items(
        &self,
        attributes: HashMap<String, String>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), SecretError> {
        Ok((self.keyring.search(server, &attributes).await?, Vec::new()))
    }

    async fn unlock(
        &self,
        objects: Vec<OwnedObjectPath>,
    ) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
        (objects, root())
    }

    async fn lock(
        &self,
        _objects: Vec<OwnedObjectPath>,
    ) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
        (Vec::new(), root())
    }

    async fn get_secrets(
        &self,
        items: Vec<OwnedObjectPath>,
        session: ObjectPath<'_>,
    ) -> Result<HashMap<OwnedObjectPath, Secret>, SecretError> {
        self.keyring.check_session(&session)?;
        let mut secrets = HashMap::new();
        for item in items {
            let Some(id) = item_id(&item) else { continue };
            let Ok(stored) = self.keyring.innos.get(&id).await else {
                continue;
            };
            secrets.insert(
                item,
                Secret {
                    session: session.clone().into(),
                    parameters: Vec::new(),
                    value: decode(&stored),
                    content_type: stored
                        .content_type
                        .clone()
                        .unwrap_or_else(|| "text/plain".into()),
                },
            );
        }
        Ok(secrets)
    }

    async fn read_alias(&self, name: &str) -> OwnedObjectPath {
        match name {
            "default" | "login" => path(COLLECTION),
            _ => root(),
        }
    }

    async fn set_alias(&self, name: &str, collection: ObjectPath<'_>) -> fdo::Result<()> {
        let ours = matches!(collection.as_str(), COLLECTION | DEFAULT_ALIAS);
        if matches!(name, "default" | "login") && ours {
            Ok(())
        } else {
            Err(fdo::Error::NotSupported(
                "there's only one collection".into(),
            ))
        }
    }

    #[zbus(property)]
    async fn collections(&self) -> Vec<OwnedObjectPath> {
        vec![path(COLLECTION)]
    }
}

struct Collection {
    keyring: Arc<Keyring>,
}

#[interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    async fn delete(&self) -> fdo::Result<OwnedObjectPath> {
        Err(fdo::Error::NotSupported(
            "this collection can't be deleted".into(),
        ))
    }

    async fn search_items(
        &self,
        attributes: HashMap<String, String>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> Result<Vec<OwnedObjectPath>, SecretError> {
        self.keyring.search(server, &attributes).await
    }

    async fn create_item(
        &self,
        properties: HashMap<String, OwnedVariant>,
        secret: Secret,
        replace: bool,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(OwnedObjectPath, OwnedObjectPath), SecretError> {
        self.keyring.check_session(&secret.session)?;
        let label = properties
            .get(LABEL)
            .and_then(|value| String::try_from(value.clone()).ok())
            .unwrap_or_default();
        let attributes: HashMap<String, String> = properties
            .get(ATTRIBUTES)
            .and_then(|value| HashMap::try_from(value.clone()).ok())
            .unwrap_or_default();
        let mut attributes = attributes;
        if attributes.is_empty() {
            attributes.insert("xdg:schema".into(), "org.freedesktop.Secret.Generic".into());
        }
        let (value, binary) = encode(&secret);
        let item = Item {
            name: if label.trim().is_empty() {
                "Untitled".into()
            } else {
                label
            },
            value,
            attributes: attributes.clone(),
            content_type: Some(secret.content_type.clone()).filter(|kind| !kind.is_empty()),
            binary,
            ..Item::default()
        };
        let existing = if replace {
            self.keyring
                .items(server)
                .await?
                .into_iter()
                .find(|listed| listed.attributes == attributes)
        } else {
            None
        };
        let (id, created) = match existing {
            Some(listed) => {
                self.keyring.innos.update(&listed.id, &item).await?;
                (listed.id, false)
            }
            None => (self.keyring.innos.create(&item).await?, true),
        };
        self.keyring.items(server).await?;
        let made = item_path(&id);
        if created {
            Self::item_created(&emitter, made.as_ref()).await?;
        } else {
            Self::item_changed(&emitter, made.as_ref()).await?;
        }
        Ok((made, root()))
    }

    #[zbus(property)]
    async fn items(&self) -> fdo::Result<Vec<OwnedObjectPath>> {
        self.keyring
            .search(self.keyring.server()?, &HashMap::new())
            .await
            .map_err(|error| fdo::Error::Failed(format!("{error:?}")))
    }

    #[zbus(property)]
    async fn label(&self) -> String {
        "Login".into()
    }

    #[zbus(property)]
    async fn locked(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn created(&self) -> u64 {
        0
    }

    #[zbus(property)]
    async fn modified(&self) -> u64 {
        0
    }

    #[zbus(signal)]
    async fn item_created(emitter: &SignalEmitter<'_>, item: ObjectPath<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn item_deleted(emitter: &SignalEmitter<'_>, item: ObjectPath<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn item_changed(emitter: &SignalEmitter<'_>, item: ObjectPath<'_>) -> zbus::Result<()>;
}

struct ItemObject {
    keyring: Arc<Keyring>,
    path: OwnedObjectPath,
}

impl ItemObject {
    fn id(&self) -> Result<String, SecretError> {
        item_id(&self.path).ok_or_else(|| SecretError::NoSuchObject("no such item".into()))
    }

    async fn change(&self, edit: impl FnOnce(&mut Item)) -> Result<(), SecretError> {
        let id = self.id()?;
        let mut item = self.keyring.innos.get(&id).await?;
        edit(&mut item);
        self.keyring.innos.update(&id, &item).await?;
        Ok(())
    }

    async fn property<T>(&self, read: impl FnOnce(Listed) -> T) -> fdo::Result<T> {
        let id = self
            .id()
            .map_err(|error| fdo::Error::Failed(format!("{error:?}")))?;
        self.keyring
            .listed(self.keyring.server()?, &id)
            .await
            .map(read)
            .map_err(|error| fdo::Error::Failed(format!("{error:?}")))
    }
}

#[interface(name = "org.freedesktop.Secret.Item")]
impl ItemObject {
    async fn delete(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<OwnedObjectPath, SecretError> {
        self.keyring.innos.delete(&self.id()?).await?;
        self.keyring.items(server).await?;
        let emitter = SignalEmitter::new(connection, COLLECTION)?;
        Collection::item_deleted(&emitter, self.path.as_ref()).await?;
        Ok(root())
    }

    async fn get_secret(&self, session: ObjectPath<'_>) -> Result<Secret, SecretError> {
        self.keyring.check_session(&session)?;
        let item = self.keyring.innos.get(&self.id()?).await?;
        Ok(Secret {
            session: session.into(),
            parameters: Vec::new(),
            value: decode(&item),
            content_type: item
                .content_type
                .clone()
                .unwrap_or_else(|| "text/plain".into()),
        })
    }

    async fn set_secret(&self, secret: Secret) -> Result<(), SecretError> {
        self.keyring.check_session(&secret.session)?;
        let (value, binary) = encode(&secret);
        self.change(|item| {
            item.value = value;
            item.binary = binary;
            item.content_type = Some(secret.content_type).filter(|kind| !kind.is_empty());
        })
        .await
    }

    #[zbus(property)]
    async fn locked(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn attributes(&self) -> fdo::Result<HashMap<String, String>> {
        self.property(|item| item.attributes).await
    }

    #[zbus(property)]
    async fn set_attributes(&mut self, attributes: HashMap<String, String>) -> zbus::Result<()> {
        self.change(|item| item.attributes = attributes)
            .await
            .map_err(|error| zbus::Error::Failure(format!("{error:?}")))
    }

    #[zbus(property)]
    async fn label(&self) -> fdo::Result<String> {
        self.property(|item| item.name).await
    }

    #[zbus(property)]
    async fn set_label(&mut self, label: String) -> zbus::Result<()> {
        self.change(|item| item.name = label)
            .await
            .map_err(|error| zbus::Error::Failure(format!("{error:?}")))
    }

    #[zbus(property)]
    async fn created(&self) -> fdo::Result<u64> {
        self.property(|item| item.created_at).await
    }

    #[zbus(property)]
    async fn modified(&self) -> fdo::Result<u64> {
        self.property(|item| item.updated_at).await
    }
}

struct Session {
    keyring: Arc<Keyring>,
    path: OwnedObjectPath,
}

#[interface(name = "org.freedesktop.Secret.Session")]
impl Session {
    async fn close(&self, #[zbus(object_server)] server: &ObjectServer) -> fdo::Result<()> {
        self.keyring
            .sessions
            .lock()
            .unwrap()
            .remove(self.path.as_str());
        server.remove::<Session, _>(self.path.as_str()).await?;
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let keyring = Arc::new(Keyring {
        innos: Innos::new(),
        connection: std::sync::OnceLock::new(),
        sessions: Mutex::default(),
        registered: Mutex::default(),
        next_session: AtomicU64::new(1),
    });
    let connection = connection::Builder::session()
        .name("org.freedesktop.secrets")
        .serve_at(
            SERVICE,
            Service {
                keyring: keyring.clone(),
            },
        )
        .serve_at(
            COLLECTION,
            Collection {
                keyring: keyring.clone(),
            },
        )
        .serve_at(
            DEFAULT_ALIAS,
            Collection {
                keyring: keyring.clone(),
            },
        )
        .build()
        .await?;
    let _ = keyring.connection.set(connection.clone());
    if let Err(error) = keyring.items(connection.object_server()).await {
        tracing::warn!(?error, "couldn't load secrets from innos yet");
    }
    tracing::info!("serving org.freedesktop.secrets");
    std::future::pending::<()>().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_paths_round_trip() {
        let id = "8d6f3c1e-2b4a-4c5d-9e7f-1a2b3c4d5e6f";
        let path = item_path(id);
        assert_eq!(item_id(&path.as_ref()).as_deref(), Some(id));
        assert_eq!(item_id(&ObjectPath::try_from(COLLECTION).unwrap()), None);
    }

    #[test]
    fn binary_values_survive() {
        let secret = Secret {
            session: root(),
            parameters: Vec::new(),
            value: vec![0, 159, 146, 150],
            content_type: "application/octet-stream".into(),
        };
        let (value, binary) = encode(&secret);
        assert!(binary);
        let item = Item {
            value,
            binary,
            ..Item::default()
        };
        assert_eq!(decode(&item), secret.value);
    }
}
