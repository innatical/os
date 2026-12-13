use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use aws_lc_rs::signature::{ML_DSA_65, UnparsedPublicKey};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use tokio::sync::Mutex;

use crate::release::{self, Version};

const CONTEXT: &[u8] = b"innatical revocations\n";
const PRIMARY: &str = include_str!("ui.pub");
const BACKUP: &str = include_str!("backup.pub");
const URL: &str = "https://cloud.innatical.com/desktop/revoked";
const RECHECK: Duration = Duration::from_secs(3600);
const RETRY: Duration = Duration::from_secs(60);
const SKEW: u64 = 24 * 3600;
const SHELL_UI: &str = "/var/lib/innatical/shell-ui";

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct List {
    kind: String,
    issued: u64,
    expires: u64,
    #[serde(default)]
    os: Vec<String>,
    #[serde(default)]
    shell_ui: Vec<String>,
    #[serde(default)]
    desktop: Vec<u64>,
    #[serde(default)]
    floor: Floor,
    #[serde(default)]
    primary: Option<String>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
struct Floor {
    os: Option<String>,
    desktop: Option<u64>,
    shell_ui: Option<u64>,
}

impl List {
    pub fn os(&self, version: &Version) -> bool {
        self.os
            .iter()
            .any(|v| Version::parse(v).as_ref() == Some(version))
            || self
                .floor
                .os
                .as_deref()
                .and_then(Version::parse)
                .is_some_and(|floor| *version < floor)
    }

    pub fn desktop(&self, built: u64) -> bool {
        self.desktop.contains(&built) || self.floor.desktop.is_some_and(|floor| built < floor)
    }

    pub fn shell_ui(&self, build: &str, built: u64) -> bool {
        self.shell_ui.iter().any(|b| b == build)
            || self.floor.shell_ui.is_some_and(|floor| built < floor)
    }

    fn current(&self, now: u64) -> bool {
        now < self.expires
    }
}

#[derive(Clone)]
struct Keys {
    primary: Vec<u8>,
    backup: Vec<u8>,
}

struct Opened {
    list: List,
    primary: Option<Vec<u8>>,
}

fn decode(text: &str) -> Result<Vec<u8>, String> {
    let key = STANDARD
        .decode(text.trim())
        .map_err(|e| format!("signing key: {e}"))?;
    if key.len() != 1952 {
        return Err("signing key: not an ML-DSA-65 public key".into());
    }
    Ok(key)
}

fn open(keys: &Keys, raw: &[u8], signature: &[u8], now: u64) -> Result<Opened, String> {
    let mut message = CONTEXT.to_vec();
    message.extend_from_slice(raw);
    let signed_by = |key: &[u8]| {
        UnparsedPublicKey::new(&ML_DSA_65, key)
            .verify(&message, signature)
            .is_ok()
    };
    let by_backup = if signed_by(&keys.primary) {
        false
    } else if signed_by(&keys.backup) {
        true
    } else {
        return Err("revocations: bad signature".into());
    };
    let list: List = serde_json::from_slice(raw).map_err(|e| format!("revocations: {e}"))?;
    if list.kind != "revocations" {
        return Err("revocations: not a list of revocations".into());
    }
    if list.issued > now + SKEW || list.expires <= list.issued {
        return Err("revocations: impossible dates".into());
    }
    let primary = match (&list.primary, by_backup) {
        (Some(_), false) => {
            return Err("revocations: only the backup key can replace the signing key".into());
        }
        (Some(key), true) => Some(decode(key)?),
        (None, _) => None,
    };
    Ok(Opened { list, primary })
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

struct State {
    keys: Keys,
    list: Option<List>,
}

pub struct Revocations {
    url: String,
    dir: Option<PathBuf>,
    shell_ui: PathBuf,
    state: RwLock<State>,
    checked: Mutex<Option<Instant>>,
}

impl Revocations {
    pub fn new(dir: Option<&Path>) -> Result<Arc<Self>, String> {
        Self::with(URL, dir, Path::new(SHELL_UI))
    }

    fn with(url: &str, dir: Option<&Path>, shell_ui: &Path) -> Result<Arc<Self>, String> {
        let dir = dir.map(|dir| dir.join("revocations"));
        let mut keys = Keys {
            primary: decode(PRIMARY)?,
            backup: decode(BACKUP)?,
        };
        let mut list = None;
        if let Some(dir) = &dir {
            match fs::read_to_string(dir.join("primary.pub")) {
                Ok(text) => keys.primary = decode(&text)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("revocations: {e}")),
            }
            if let (Ok(raw), Ok(signature)) = (
                fs::read(dir.join("revoked.json")),
                fs::read(dir.join("revoked.sig")),
            ) {
                match open(&keys, &raw, &signature, now()) {
                    Ok(opened) => list = Some(opened.list),
                    Err(error) => tracing::warn!(%error, "ignoring the saved revocations"),
                }
            }
        }
        let revocations = Arc::new(Self {
            url: url.to_owned(),
            dir,
            shell_ui: shell_ui.to_owned(),
            state: RwLock::new(State { keys, list }),
            checked: Mutex::default(),
        });
        if let Some(list) = revocations.known() {
            revocations.tell_the_shell(&list);
        }
        Ok(revocations)
    }

    pub fn signed(&self, context: &[u8], raw: &[u8], signature: &[u8]) -> bool {
        let keys = self.state.read().unwrap().keys.clone();
        let mut message = context.to_vec();
        message.extend_from_slice(raw);
        [&keys.primary, &keys.backup].into_iter().any(|key| {
            UnparsedPublicKey::new(&ML_DSA_65, key)
                .verify(&message, signature)
                .is_ok()
        })
    }

    pub fn primary(&self) -> Vec<u8> {
        self.state.read().unwrap().keys.primary.clone()
    }

    pub fn known(&self) -> Option<List> {
        self.state.read().unwrap().list.clone()
    }

    fn unexpired(&self) -> Option<List> {
        self.known().filter(|list| list.current(now()))
    }

    pub async fn fresh(&self) -> Result<List, String> {
        let mut checked = self.checked.lock().await;
        if checked.is_some_and(|at| at.elapsed() < RECHECK)
            && let Some(list) = self.unexpired()
        {
            return Ok(list);
        }
        let fetched = self.fetch().await;
        let retry = if fetched.is_ok() { RECHECK } else { RETRY };
        *checked = Instant::now().checked_sub(RECHECK - retry);
        match (fetched, self.unexpired()) {
            (_, Some(list)) => Ok(list),
            (Err(error), None) => Err(format!(
                "couldn't get a current list of revoked builds: {error}"
            )),
            (Ok(()), None) => Err("the list of revoked builds has expired".into()),
        }
    }

    async fn fetch(&self) -> Result<(), String> {
        let raw = release::get(&format!("{}.json", self.url)).await?;
        let signature = release::get(&format!("{}.sig", self.url)).await?;
        self.accept(&raw, &signature, now())
    }

    fn accept(&self, raw: &[u8], signature: &[u8], now: u64) -> Result<(), String> {
        let keys = self.state.read().unwrap().keys.clone();
        let opened = open(&keys, raw, signature, now)?;
        if let Some(known) = self.known() {
            if opened.list.issued < known.issued {
                return Err("revocations: older than the list already seen".into());
            }
            if opened.list.issued == known.issued {
                return Ok(());
            }
        }
        if let Some(dir) = &self.dir {
            save(dir, raw, signature, opened.primary.as_deref())
                .map_err(|e| format!("revocations: {e}"))?;
        }
        let mut state = self.state.write().unwrap();
        if let Some(primary) = opened.primary {
            tracing::warn!("the backup key replaced the signing key");
            state.keys.primary = primary;
        }
        state.list = Some(opened.list.clone());
        drop(state);
        self.tell_the_shell(&opened.list);
        Ok(())
    }

    fn tell_the_shell(&self, list: &List) {
        if !self.shell_ui.is_dir() {
            return;
        }
        let mut revoked = list.shell_ui.clone();
        for build in installed_shell_ui(&self.shell_ui) {
            if list.shell_ui(&build.build, build.built) && !revoked.contains(&build.build) {
                revoked.push(build.build);
            }
        }
        let text: String = revoked.iter().map(|build| format!("{build}\n")).collect();
        if let Err(error) = write(&self.shell_ui, "revoked", text.as_bytes(), 0o644) {
            tracing::warn!(%error, "telling the shell which builds are revoked");
        }
    }
}

#[derive(Deserialize)]
struct ShellUiBuild {
    build: String,
    #[serde(default)]
    built: u64,
}

fn installed_shell_ui(dir: &Path) -> Vec<ShellUiBuild> {
    fs::read_dir(dir.join("builds"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| fs::read(entry.path().join("build.json")).ok())
        .filter_map(|raw| serde_json::from_slice(&raw).ok())
        .collect()
}

fn save(dir: &Path, raw: &[u8], signature: &[u8], primary: Option<&[u8]>) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    if let Some(primary) = primary {
        write(
            dir,
            "primary.pub",
            STANDARD.encode(primary).as_bytes(),
            0o600,
        )?;
    }
    write(dir, "revoked.sig", signature, 0o600)?;
    write(dir, "revoked.json", raw, 0o600)
}

fn write(dir: &Path, name: &str, data: &[u8], mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let part = dir.join(format!(".{name}.part"));
    fs::write(&part, data)?;
    fs::set_permissions(&part, fs::Permissions::from_mode(mode))?;
    fs::rename(part, dir.join(name))
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair};

    use super::*;

    fn pair(seed: u8) -> PqdsaKeyPair {
        PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[seed; 32]).unwrap()
    }

    fn sign(pair: &PqdsaKeyPair, raw: &[u8]) -> Vec<u8> {
        let mut message = CONTEXT.to_vec();
        message.extend_from_slice(raw);
        let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
        let len = pair.sign(&message, &mut signature).unwrap();
        signature.truncate(len);
        signature
    }

    fn public(pair: &PqdsaKeyPair) -> Vec<u8> {
        pair.public_key().as_ref().to_vec()
    }

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("innos-revoke-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn revocations(dir: &Path, primary: &PqdsaKeyPair, backup: &PqdsaKeyPair) -> Arc<Revocations> {
        let keys = Keys {
            primary: public(primary),
            backup: public(backup),
        };
        Arc::new(Revocations {
            url: String::new(),
            dir: Some(dir.join("revocations")),
            shell_ui: dir.join("shell-ui"),
            state: RwLock::new(State { keys, list: None }),
            checked: Mutex::default(),
        })
    }

    fn list(issued: u64, extra: &str) -> Vec<u8> {
        format!(
            r#"{{"kind":"revocations","issued":{issued},"expires":{}{extra}}}"#,
            issued + 1000
        )
        .into_bytes()
    }

    #[test]
    fn the_pinned_keys_parse() {
        decode(PRIMARY).unwrap();
        decode(BACKUP).unwrap();
        assert_ne!(decode(PRIMARY).unwrap(), decode(BACKUP).unwrap());
    }

    #[test]
    fn revokes_versions_builds_and_everything_below_a_floor() {
        let raw = br#"{"kind":"revocations","issued":1,"expires":2,"os":["26.50.1"],"shell_ui":["abc"],"desktop":[7],
            "floor":{"os":"26.49.0","desktop":5,"shell_ui":100}}"#;
        let list: List = serde_json::from_slice(raw).unwrap();
        let v = |text| Version::parse(text).unwrap();
        assert!(list.os(&v("26.50.1")));
        assert!(list.os(&v("26.48.3")));
        assert!(list.os(&v("26.49.0-beta.1")));
        assert!(!list.os(&v("26.49.0")));
        assert!(!list.os(&v("26.50.2")));
        assert!(list.desktop(7) && list.desktop(4) && !list.desktop(6));
        assert!(
            list.shell_ui("abc", 500) && list.shell_ui("def", 99) && !list.shell_ui("def", 100)
        );
        assert!(list.current(1) && !list.current(2));
    }

    #[test]
    fn keeps_only_newer_signed_lists() {
        let dir = temp();
        let (primary, backup, stranger) = (pair(1), pair(2), pair(3));
        let revocations = revocations(&dir, &primary, &backup);

        let first = list(100, r#","os":["26.50.1"]"#);
        assert!(
            revocations
                .accept(&first, &sign(&stranger, &first), 100)
                .is_err()
        );
        let mut tampered = first.clone();
        tampered[0] = b' ';
        assert!(
            revocations
                .accept(&tampered, &sign(&primary, &first), 100)
                .is_err()
        );
        revocations
            .accept(&first, &sign(&primary, &first), 100)
            .unwrap();
        assert!(
            revocations
                .known()
                .unwrap()
                .os(&Version::parse("26.50.1").unwrap())
        );

        let older = list(50, "");
        assert!(
            revocations
                .accept(&older, &sign(&primary, &older), 100)
                .is_err()
        );
        let future = list(100 + SKEW + 1, "");
        assert!(
            revocations
                .accept(&future, &sign(&primary, &future), 100)
                .is_err()
        );
        let wrong = br#"{"kind":"shell-ui","issued":200,"expires":300}"#;
        assert!(
            revocations
                .accept(wrong, &sign(&primary, wrong), 200)
                .is_err()
        );
        assert_eq!(revocations.known().unwrap().issued, 100);

        let reloaded = Revocations::with("", Some(&dir), &dir.join("shell-ui")).unwrap();
        assert_eq!(reloaded.known(), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_backup_key_can_replace_the_signing_key() {
        let dir = temp();
        let (primary, backup, next) = (pair(1), pair(2), pair(4));
        let revocations = revocations(&dir, &primary, &backup);
        let rotate = list(
            100,
            &format!(r#","primary":"{}""#, STANDARD.encode(public(&next))),
        );

        assert!(
            revocations
                .accept(&rotate, &sign(&primary, &rotate), 100)
                .is_err()
        );
        revocations
            .accept(&rotate, &sign(&backup, &rotate), 100)
            .unwrap();
        assert_eq!(revocations.primary(), public(&next));

        let later = list(200, "");
        assert!(
            revocations
                .accept(&later, &sign(&primary, &later), 200)
                .is_err()
        );
        revocations
            .accept(&later, &sign(&next, &later), 200)
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("revocations/primary.pub")).unwrap(),
            STANDARD.encode(public(&next))
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tells_the_shell_which_installed_builds_are_revoked() {
        let dir = temp();
        let (primary, backup) = (pair(1), pair(2));
        let revocations = revocations(&dir, &primary, &backup);
        for (build, built) in [("old", 10), ("new", 500), ("bad", 600)] {
            let path = dir.join("shell-ui/builds").join(build);
            fs::create_dir_all(&path).unwrap();
            fs::write(
                path.join("build.json"),
                format!(r#"{{"build":"{build}","protocol":1,"built":{built}}}"#),
            )
            .unwrap();
        }
        let raw = list(100, r#","shell_ui":["bad"],"floor":{"shell_ui":100}"#);
        revocations
            .accept(&raw, &sign(&primary, &raw), 100)
            .unwrap();
        let mut told: Vec<_> = fs::read_to_string(dir.join("shell-ui/revoked"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        told.sort();
        assert_eq!(told, ["bad", "old"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn other_signed_lists_need_their_own_context() {
        let dir = temp();
        let (primary, backup, stranger) = (pair(1), pair(2), pair(3));
        let revocations = revocations(&dir, &primary, &backup);
        let raw = br#"{"kind":"packages","issued":1,"expires":2}"#;
        let context = b"innatical packages\n";
        let signed = |pair: &PqdsaKeyPair, context: &[u8]| {
            let mut message = context.to_vec();
            message.extend_from_slice(raw);
            let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
            let len = pair.sign(&message, &mut signature).unwrap();
            signature.truncate(len);
            signature
        };
        assert!(revocations.signed(context, raw, &signed(&primary, context)));
        assert!(revocations.signed(context, raw, &signed(&backup, context)));
        assert!(!revocations.signed(context, raw, &signed(&stranger, context)));
        assert!(!revocations.signed(context, raw, &sign(&primary, raw)));
        fs::remove_dir_all(dir).unwrap();
    }
}
