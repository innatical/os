use std::{
    cmp::Ordering,
    fs,
    path::PathBuf,
    sync::RwLock,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::{Manager, compare_versions};
use innos::ship::{self, Manifest, Project};

const FILE: &str = "packages.json";
const LIMIT: u64 = 4 << 20;
const RECHECK: Duration = Duration::from_secs(3600);
const RETRY: Duration = Duration::from_secs(5 * 60);
const SKEW: u64 = 24 * 3600;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct List {
    pub kind: String,
    pub issued: u64,
    pub expires: u64,
    #[serde(default)]
    pub entries: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub about: String,
    #[serde(default)]
    pub managers: Vec<Manager>,
    pub names: Vec<String>,
    #[serde(default)]
    pub versions: Vec<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub before: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Flag {
    pub name: String,
    pub version: String,
    pub id: String,
    pub about: String,
}

pub fn plain(version: &str) -> &str {
    version.strip_prefix("0:").unwrap_or(version)
}

impl Entry {
    pub fn matches(&self, manager: Manager, name: &str, version: &str) -> bool {
        if !self.managers.is_empty() && !self.managers.contains(&manager) {
            return false;
        }
        if !self.names.iter().any(|n| n == name) {
            return false;
        }
        let version = plain(version);
        if self.versions.iter().any(|v| plain(v) == version) {
            return true;
        }
        if self.from.is_none() && self.before.is_none() {
            return false;
        }
        let from = self
            .from
            .as_deref()
            .is_none_or(|from| compare_versions(version, plain(from)) != Ordering::Less);
        let before = self
            .before
            .as_deref()
            .is_none_or(|before| compare_versions(version, plain(before)) == Ordering::Less);
        from && before
    }
}

impl List {
    pub fn find(&self, manager: Manager, name: &str, version: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.matches(manager, name, version))
    }

    pub fn flags(&self, manager: Manager, installed: &[(String, String)]) -> Vec<Flag> {
        installed
            .iter()
            .filter_map(|(name, version)| {
                let entry = self.find(manager, name, version)?;
                Some(Flag {
                    name: name.clone(),
                    version: version.clone(),
                    id: entry.id.clone(),
                    about: entry.about.clone(),
                })
            })
            .collect()
    }
}

pub fn parse_installed(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?;
            let version = words.next()?;
            Some((name.to_owned(), plain(version).to_owned()))
        })
        .collect()
}

pub struct Blocklist {
    data_dir: PathBuf,
    dir: PathBuf,
    list: RwLock<Option<List>>,
    checked: Mutex<Option<Instant>>,
}

/// The release that carries a list: its signed manifest, the signature and the list itself.
pub struct Published {
    pub manifest: Vec<u8>,
    pub signature: Vec<u8>,
    pub list: Vec<u8>,
}

impl Blocklist {
    pub fn new(dir: PathBuf, data_dir: PathBuf) -> Self {
        let blocklist = Self {
            data_dir,
            dir,
            list: RwLock::new(None),
            checked: Mutex::default(),
        };
        let read = |name: &str| fs::read(blocklist.dir.join(name));
        if let (Ok(manifest), Ok(signature), Ok(list)) = (read("manifest.json"), read("manifest.json.sig"), read(FILE)) {
            let saved = Published { manifest, signature, list };
            match blocklist.open(&saved, innos::now()) {
                Ok(list) => *blocklist.list.write().unwrap() = Some(list),
                Err(error) => tracing::warn!(error, "ignoring the saved package blocklist"),
            }
        }
        blocklist
    }

    pub fn list(&self) -> Option<List> {
        self.list.read().unwrap().clone()
    }

    fn open(&self, published: &Published, now: u64) -> Result<List, String> {
        let updater = Project::Packages.updater("stable", Some(&self.data_dir))?;
        if !updater.trusted(&published.manifest, &published.signature) {
            return Err("package blocklist: bad signature".into());
        }
        let manifest = Manifest::parse(&published.manifest).map_err(|e| format!("package blocklist: {e}"))?;
        let signed = manifest
            .files
            .get(FILE)
            .filter(|_| manifest.name == Project::Packages.name())
            .ok_or("package blocklist: not a package blocklist")?;
        let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &published.list);
        let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        if !hex.eq_ignore_ascii_case(&signed.sha256) {
            return Err("package blocklist: the list doesn't match its manifest".into());
        }
        let list: List =
            serde_json::from_slice(&published.list).map_err(|e| format!("package blocklist: {e}"))?;
        if list.kind != "packages" {
            return Err("package blocklist: not a package blocklist".into());
        }
        if list.issued > now + SKEW || list.expires <= list.issued {
            return Err("package blocklist: impossible dates".into());
        }
        Ok(list)
    }

    pub fn accept(&self, published: &Published, now: u64) -> Result<bool, String> {
        let list = self.open(published, now)?;
        if let Some(known) = self.list() {
            if list.issued < known.issued {
                return Err("package blocklist: older than the list already seen".into());
            }
            if list.issued == known.issued {
                return Ok(false);
            }
        }
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        for (name, data) in [
            ("manifest.json.sig", &published.signature),
            (FILE, &published.list),
            ("manifest.json", &published.manifest),
        ] {
            let part = self.dir.join(format!("{name}.part"));
            fs::write(&part, data).map_err(|e| e.to_string())?;
            fs::rename(part, self.dir.join(name)).map_err(|e| e.to_string())?;
        }
        *self.list.write().unwrap() = Some(list);
        Ok(true)
    }

    pub async fn refresh(&self) -> Result<bool, String> {
        let mut checked = self.checked.lock().await;
        let wait = if self.list().is_some() {
            RECHECK
        } else {
            RETRY
        };
        if checked.is_some_and(|at| at.elapsed() < wait) {
            return Ok(false);
        }
        *checked = Some(Instant::now());
        let data_dir = self.data_dir.clone();
        let published = ship::blocking(move || {
            let updater = Project::Packages.updater("stable", Some(&data_dir))?;
            let pointer = updater.pointer().map_err(|e| e.to_string())?;
            let signed = updater.signed(&pointer.version).map_err(|e| e.to_string())?;
            let list = ship::fetch(&updater, &signed.manifest, FILE, LIMIT)?;
            Ok(Published {
                manifest: signed.bytes,
                signature: signed.signature,
                list,
            })
        })
        .await?;
        self.accept(&published, innos::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Entry {
        Entry {
            id: "xz".into(),
            about: "Backdoor in liblzma.".into(),
            managers: vec![Manager::Apt],
            names: vec!["xz-utils".into(), "liblzma5".into()],
            versions: vec!["5.6.0-0.1".into()],
            from: Some("5.6.0".into()),
            before: Some("5.6.2".into()),
        }
    }

    #[test]
    fn matches_listed_versions_and_ranges() {
        let entry = entry();
        assert!(entry.matches(Manager::Apt, "liblzma5", "5.6.0-0.1"));
        assert!(entry.matches(Manager::Apt, "xz-utils", "5.6.1-1"));
        assert!(!entry.matches(Manager::Apt, "xz-utils", "5.4.5-0.3"));
        assert!(!entry.matches(Manager::Apt, "xz-utils", "5.6.2-1"));
        assert!(!entry.matches(Manager::Dnf, "xz-utils", "5.6.1-1"));
        assert!(!entry.matches(Manager::Apt, "xz", "5.6.1-1"));
        let named_only = Entry {
            versions: vec![],
            from: None,
            before: None,
            ..entry
        };
        assert!(!named_only.matches(Manager::Apt, "xz-utils", "5.6.1-1"));
    }

    #[test]
    fn flags_installed_packages() {
        let list = List {
            kind: "packages".into(),
            issued: 1,
            expires: 2,
            entries: vec![entry()],
        };
        let installed = parse_installed("bash 5.2.15-2\nliblzma5 5.6.1-1\nxz-utils 0:5.4.1-0.2\n");
        let flags = list.flags(Manager::Apt, &installed);
        assert_eq!(flags.len(), 1);
        assert_eq!(flags[0].name, "liblzma5");
        assert_eq!(flags[0].id, "xz");
    }
}
