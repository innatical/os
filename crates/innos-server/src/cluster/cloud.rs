use std::{fs, io, path::Path};

use serde::{Deserialize, Serialize};

use crate::tls::write_private;
use innos::{
    accounts::Accounts,
    auth::remove,
    error::Result,
    store::{Mode, Store},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Certificate {
    pub address: String,
    pub key: String,
    pub chain: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Secrets {
    pub key: String,
    pub tls: Option<Certificate>,
    pub linux_user: Option<String>,
    #[serde(default)]
    pub origin: u64,
}

impl Secrets {
    /// What this server should share about the same link, or nothing when it should take what's shared.
    pub fn better(&self, shared: &Self, leads: bool, linked_it: bool) -> Option<Self> {
        let (first, second) = match (leads, linked_it) {
            (true, _) => (self, shared),
            (false, true) => (shared, self),
            (false, false) => return None,
        };
        let better = Self {
            tls: first.tls.clone().or_else(|| second.tls.clone()),
            linux_user: first.linux_user.clone().or_else(|| second.linux_user.clone()),
            ..shared.clone()
        };
        (better != *shared).then_some(better)
    }
}

const ADOPTED: &str = "device.key.cluster";

fn read(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub async fn local(data_dir: &Path, store: &Store) -> Result<Option<Secrets>> {
    let Some(key) = read(&data_dir.join("device.key"))? else {
        return Ok(None);
    };
    let dir = data_dir.join("tls");
    let tls = match (
        read(&dir.join("address"))?,
        read(&dir.join("key.pem"))?,
        read(&dir.join("chain.pem"))?,
    ) {
        (Some(address), Some(key), Some(chain)) => Some(Certificate {
            address,
            key,
            chain,
        }),
        _ => None,
    };
    Ok(Some(Secrets {
        key: key.trim().to_owned(),
        tls,
        linux_user: store.linux_user().await?,
        origin: 0,
    }))
}

pub async fn adopt(
    data_dir: &Path,
    store: &Store,
    accounts: Option<&Accounts>,
    secrets: &Secrets,
    local: bool,
) -> Result<()> {
    let key = data_dir.join("device.key");
    if let Some(old) = read(&key)?
        && old.trim() != secrets.key
    {
        write_private(&data_dir.join("device.key.old"), &old)?;
        tracing::warn!("kept this server's own link key in device.key.old");
    }
    write_private(&key, &secrets.key)?;
    write_private(&data_dir.join(ADOPTED), &secrets.key)?;
    if let Some(tls) = &secrets.tls {
        let dir = data_dir.join("tls");
        fs::create_dir_all(&dir)?;
        for (name, content) in [
            ("address", &tls.address),
            ("key.pem", &tls.key),
            ("chain.pem", &tls.chain),
        ] {
            write_private(&dir.join(name), content)?;
        }
    }
    if let Some(name) = &secrets.linux_user {
        if let Some(accounts) = accounts
            && accounts.find(name).is_none()
            && let Err(error) = accounts.create(name, name, None).await
        {
            tracing::warn!(%error, name, "making the owner's account");
        }
        if store.linux_user().await?.as_deref() != Some(name) {
            store.set_linux_user(name).await?;
        }
    }
    if store.mode().await? == Mode::Setup {
        store
            .set_mode(if local { Mode::Local } else { Mode::Cloud })
            .await?;
        remove(&data_dir.join("setup-code"))?;
        tracing::info!("using the cluster's innaticalCloud link");
    }
    Ok(())
}

pub async fn forget(data_dir: &Path, store: &Store) -> Result<()> {
    let key = data_dir.join("device.key");
    let adopted = read(&data_dir.join(ADOPTED))?;
    let current = read(&key)?;
    if adopted.is_none() || adopted != current {
        return Ok(());
    }
    fs::rename(&key, data_dir.join("device.key.old"))?;
    remove(&data_dir.join(ADOPTED))?;
    match fs::remove_dir_all(data_dir.join("tls")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    if store.mode().await? == Mode::Cloud {
        store.set_mode(Mode::Setup).await?;
    }
    Ok(())
}
