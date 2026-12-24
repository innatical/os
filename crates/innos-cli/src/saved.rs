use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::keychain::Keychain;

static KEYCHAIN: Keychain = Keychain::new("servers");

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Access {
    /// Signed in with an account on the server.
    Session { username: String, token: String },
    /// A developer token, which can only deploy, read logs and install apps.
    Developer { token: String },
    Cloud {
        id: String,
        #[serde(default)]
        visit: Option<Visit>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Visit {
    pub account: String,
    pub cookie: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub name: String,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    pub access: Access,
}

/// The servers this computer manages, and the one commands use when none is named.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Servers {
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub servers: Vec<Saved>,
}

#[derive(Deserialize)]
struct Older {
    address: String,
    token: String,
    fingerprint: Option<String>,
}

pub fn host(address: &str) -> &str {
    address.split_once("://").map_or(address, |(_, rest)| rest)
}

fn folder() -> Result<PathBuf> {
    let set = |name| {
        env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let base = set("XDG_CONFIG_HOME")
        .or_else(|| set("HOME").map(|home| home.join(".config")))
        .context("couldn't find your home folder")?;
    Ok(base.join("innos"))
}

fn read(path: &PathBuf) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("couldn't read {}", path.display())),
    }
}

impl Access {
    fn secret(&mut self) -> Option<&mut String> {
        match self {
            Access::Session { token, .. } | Access::Developer { token } => Some(token),
            Access::Cloud { visit, .. } => visit.as_mut().map(|visit| &mut visit.cookie),
        }
    }

    /// Whether the keychain lost what this server is opened with.
    pub fn lost(&self) -> bool {
        self.clone()
            .secret()
            .is_some_and(|secret| secret.is_empty())
    }
}

/// What's in the file. Tokens are sealed together, by address, unless there's no keychain.
#[derive(Default, Serialize, Deserialize)]
struct Kept {
    #[serde(flatten)]
    servers: Servers,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sealed: Option<String>,
}

impl Kept {
    fn open(self) -> Result<Servers> {
        let mut servers = self.servers;
        let Some(sealed) = self.sealed else {
            return Ok(servers);
        };
        let mut secrets: BTreeMap<String, String> = match KEYCHAIN.open(&sealed)? {
            Some(plain) => {
                serde_json::from_slice(&plain).context("the saved sign-ins aren't readable")?
            }
            None => BTreeMap::new(),
        };
        for saved in &mut servers.servers {
            if let (Some(secret), Some(kept)) =
                (saved.access.secret(), secrets.remove(&saved.address))
            {
                *secret = kept;
            }
        }
        Ok(servers)
    }

    /// Returns why the keychain couldn't be used, when the tokens stay readable.
    fn seal(mut servers: Servers) -> Result<(Self, Option<anyhow::Error>)> {
        let plain = servers.clone();
        let mut secrets = BTreeMap::new();
        for saved in &mut servers.servers {
            if let Some(secret) = saved.access.secret().filter(|secret| !secret.is_empty()) {
                secrets.insert(saved.address.clone(), std::mem::take(secret));
            }
        }
        if secrets.is_empty() {
            return Ok((
                Self {
                    servers,
                    sealed: None,
                },
                None,
            ));
        }
        Ok(match KEYCHAIN.seal(&serde_json::to_vec(&secrets)?) {
            Ok(sealed) => (
                Self {
                    servers,
                    sealed: Some(sealed),
                },
                None,
            ),
            Err(problem) => (
                Self {
                    servers: plain,
                    sealed: None,
                },
                Some(problem),
            ),
        })
    }
}

/// Whether a token is about to be saved that wasn't in the file before. Renewed visits don't count.
fn new_secret(before: &Servers, after: &Servers) -> bool {
    after.servers.iter().any(|saved| {
        let old = before
            .servers
            .iter()
            .find(|old| old.address == saved.address)
            .map(|old| &old.access);
        match (&saved.access, old) {
            (Access::Cloud { visit: Some(_), .. }, Some(Access::Cloud { visit: Some(_), .. })) => {
                false
            }
            (Access::Cloud { visit: None, .. }, _) => false,
            (access, old) => old != Some(access),
        }
    })
}

impl Servers {
    pub fn load() -> Result<Self> {
        let folder = folder()?;
        let path = folder.join("servers.json");
        if let Some(bytes) = read(&path)? {
            let kept: Kept = serde_json::from_slice(&bytes)
                .with_context(|| format!("{} isn't readable", path.display()))?;
            return kept.open();
        }
        // `inn os sdk login` used to keep one server in a file of its own.
        let older =
            read(&folder.join("cli.json"))?.and_then(|bytes| serde_json::from_slice(&bytes).ok());
        Ok(older.map_or_else(Self::default, |older: Older| Self {
            current: Some(older.address.clone()),
            servers: vec![Saved {
                name: host(&older.address).to_owned(),
                address: older.address,
                fingerprint: older.fingerprint,
                access: Access::Developer { token: older.token },
            }],
        }))
    }

    pub fn change<T>(change: impl FnOnce(&mut Self) -> T) -> Result<T> {
        let folder = folder()?;
        let path = folder.join("servers.json");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)
            .with_context(|| format!("couldn't make {}", folder.display()))?;
        let lock = File::options()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(folder.join("servers.lock"))?;
        lock.lock()?;
        let mut servers = Self::load()?;
        let before = servers.clone();
        let from_older = !path.exists();
        let result = change(&mut servers);
        let new = new_secret(&before, &servers);
        let empty = servers.servers.is_empty();
        let (kept, problem) = Kept::seal(servers)?;
        let staged = path.with_extension("json.new");
        let _ = fs::remove_file(&staged);
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged)
            .and_then(|mut file| {
                file.write_all(&serde_json::to_vec_pretty(&kept)?)?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&staged, &path))
            .with_context(|| format!("couldn't write {}", path.display()))?;
        if from_older {
            let _ = fs::remove_file(folder.join("cli.json"));
        }
        if empty && !before.servers.is_empty() {
            KEYCHAIN.forget();
        }
        if let Some(problem) = problem.filter(|_| new) {
            innterm::warn(format!(
                "Couldn't use this computer's keychain, so the sign-in is saved unencrypted in {}. Anyone who can \
                 read that file can use your servers. ({problem:#})",
                path.display()
            ));
        }
        Ok(result)
    }

    pub fn put(&mut self, saved: Saved) {
        self.servers.retain(|s| s.address != saved.address);
        self.servers.push(saved);
        self.servers.sort_by(|a, b| a.name.cmp(&b.name));
    }

    pub fn current(&self) -> Option<&Saved> {
        let current = self.current.as_ref()?;
        self.servers.iter().find(|s| &s.address == current)
    }

    pub fn find(&self, wanted: &str) -> Option<&Saved> {
        let address = |s: &&Saved| {
            let wanted = host(wanted.trim_end_matches('/'));
            host(&s.address).eq_ignore_ascii_case(wanted)
        };
        let named = |s: &&Saved| s.name.eq_ignore_ascii_case(wanted);
        self.servers
            .iter()
            .find(named)
            .or_else(|| self.servers.iter().find(address))
    }

    /// `name`, or `name-2` and so on when another server has it.
    pub fn free_name(&self, name: &str, address: &str) -> String {
        let taken = |name: &str| {
            self.servers
                .iter()
                .any(|s| s.address != address && s.name.eq_ignore_ascii_case(name))
        };
        if !taken(name) {
            return name.to_owned();
        }
        (2..)
            .map(|n| format!("{name}-{n}"))
            .find(|name| !taken(name))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(name: &str, address: &str) -> Saved {
        Saved {
            name: name.into(),
            address: address.into(),
            fingerprint: None,
            access: Access::Developer { token: "t".into() },
        }
    }

    #[test]
    fn finds_servers_by_name_and_address() {
        let mut servers = Servers::default();
        servers.put(saved("tower", "https://192.168.1.20:8090"));
        servers.put(saved("acme", "https://acme.innatical.cloud"));
        assert_eq!(servers.find("Tower").unwrap().name, "tower");
        assert_eq!(servers.find("192.168.1.20:8090").unwrap().name, "tower");
        assert_eq!(
            servers.find("https://acme.innatical.cloud/").unwrap().name,
            "acme"
        );
        assert!(servers.find("other").is_none());
        assert_eq!(servers.free_name("tower", "https://10.0.0.1"), "tower-2");
        assert_eq!(
            servers.free_name("tower", "https://192.168.1.20:8090"),
            "tower"
        );
        servers.put(saved("renamed", "https://192.168.1.20:8090"));
        assert_eq!(servers.servers.len(), 2);
    }

    #[test]
    fn tells_about_new_secrets_once() {
        let visit = |cookie: &str| {
            let mut server = saved("acme", "https://acme.innatical.cloud");
            let visit = (!cookie.is_empty()).then(|| Visit {
                account: "a@example.com".into(),
                cookie: cookie.into(),
            });
            server.access = Access::Cloud {
                id: "1".into(),
                visit,
            };
            Servers {
                current: None,
                servers: vec![server],
            }
        };
        assert!(!new_secret(&Servers::default(), &visit("")));
        assert!(new_secret(&visit(""), &visit("one")));
        assert!(!new_secret(&visit("one"), &visit("two")));
        let token = Servers {
            current: None,
            servers: vec![saved("tower", "https://10.0.0.1")],
        };
        assert!(new_secret(&Servers::default(), &token) && !new_secret(&token, &token));
    }

    #[test]
    fn keeps_every_kind_of_access() {
        let cloud = Access::Cloud {
            id: "1".into(),
            visit: Some(Visit {
                account: "a@example.com".into(),
                cookie: "c".into(),
            }),
        };
        let text = serde_json::to_string(&cloud).unwrap();
        assert_eq!(serde_json::from_str::<Access>(&text).unwrap(), cloud);
    }
}
