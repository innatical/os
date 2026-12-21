use std::{
    cmp::Ordering,
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use ml_dsa::{EncodedVerifyingKey, MlDsa65, Signature, Verifier, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::image::{self, Published};

const KEY: &str = include_str!("../../innos-core/src/os.pub");
const CONTEXT: &[u8] = b"innos/release/v1\n";
const MANIFEST: &str = "innos-installer.json";
const SIGNATURE: &str = "innos-installer.json.sig";

#[derive(Clone, Debug)]
pub struct Update {
    pub version: String,
    pub page: String,
    url: String,
    sha256: String,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    files: HashMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Version {
    core: [u64; 3],
    pre: Option<String>,
}

impl Version {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_start_matches('v');
        let text = text.split_once('+').map_or(text, |(text, _)| text);
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre.to_owned())),
            None => (text, None),
        };
        let mut parts = core.split('.').map(|part| part.parse().ok());
        let core = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(Self { core, pre })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => {
                    let number =
                        |text: &str| text.rsplit('.').next().and_then(|n| n.parse::<u64>().ok());
                    number(a).cmp(&number(b)).then_with(|| a.cmp(b))
                }
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub fn current() -> Option<&'static str> {
    option_env!("INNOS_INSTALLER_VERSION")
        .map(|v| v.trim_start_matches('v'))
        .map(|v| v.split('+').next().unwrap_or_default())
        .filter(|v| !v.is_empty())
}

fn asset() -> Option<&'static str> {
    if cfg!(windows) {
        Some("innos-installer-windows-x86_64.exe")
    } else if cfg!(target_os = "macos") {
        Some("innos-installer-macos.dmg")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("innos-installer-linux-x86_64.AppImage")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("innos-installer-linux-aarch64.AppImage")
    } else {
        None
    }
}

/// A newer, signed version of this app, if there is one. Builds without a release version never update.
pub fn check() -> Result<Option<Update>> {
    let (Some(current), Some(asset)) = (current(), asset()) else {
        return Ok(None);
    };
    if cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_none() {
        return Ok(None);
    }
    let current = Version::parse(current)
        .ok_or_else(|| anyhow!("this app's version {current} isn't readable"))?;
    let Some((version, release)) = newest(image::releases()?, &current, asset) else {
        return Ok(None);
    };
    let find = |name: &str| {
        release
            .assets
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.browser_download_url.clone())
    };
    let fetch = |name: &str| -> Result<Vec<u8>> {
        let url = find(name).ok_or_else(|| anyhow!("{name} is missing"))?;
        let mut body = Vec::new();
        image::agent()
            .get(&url)
            .call()?
            .body_mut()
            .as_reader()
            .take(1 << 20)
            .read_to_end(&mut body)?;
        Ok(body)
    };
    let manifest = fetch(MANIFEST)?;
    if !signed(KEY, &manifest, &fetch(SIGNATURE)?) {
        bail!(
            "the update for {} isn't signed by innatical",
            release.tag_name
        );
    }
    let manifest: Manifest = serde_json::from_slice(&manifest)?;
    if Version::parse(&manifest.version) != Some(version) {
        bail!(
            "the update's manifest is for {}, not {}",
            manifest.version,
            release.tag_name
        );
    }
    let sha256 = manifest
        .files
        .get(asset)
        .ok_or_else(|| anyhow!("the update has no {asset}"))?
        .to_ascii_lowercase();
    Ok(Some(Update {
        version: manifest.version,
        page: release.html_url.clone(),
        url: find(asset).ok_or_else(|| anyhow!("the release has no {asset}"))?,
        sha256,
    }))
}

fn newest(
    releases: Vec<Published>,
    current: &Version,
    asset: &str,
) -> Option<(Version, Published)> {
    let has = |release: &Published, name: &str| release.assets.iter().any(|a| a.name == name);
    releases
        .into_iter()
        .filter(|r| !r.draft && (current.pre.is_some() || !r.prerelease))
        .filter(|r| has(r, MANIFEST) && has(r, SIGNATURE) && has(r, asset))
        .filter_map(|r| Some((Version::parse(&r.tag_name)?, r)))
        .filter(|(version, _)| version > current)
        .max_by(|a, b| a.0.cmp(&b.0))
}

fn signed(key: &str, data: &[u8], signature: &[u8]) -> bool {
    let Ok(key) = STANDARD.decode(key.trim()) else {
        return false;
    };
    let Ok(key) = EncodedVerifyingKey::<MlDsa65>::try_from(key.as_slice()) else {
        return false;
    };
    let Ok(signature) = Signature::<MlDsa65>::try_from(signature) else {
        return false;
    };
    let message = [CONTEXT, data].concat();
    VerifyingKey::<MlDsa65>::decode(&key)
        .verify(&message, &signature)
        .is_ok()
}

fn download(update: &Update, to: &Path) -> Result<()> {
    let mut response = image::agent()
        .get(&update.url)
        .call()
        .context("Couldn't download the update.")?;
    let mut body = response.body_mut().as_reader();
    let mut out = File::create(to)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1 << 16];
    loop {
        let read = body.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hash.update(&buf[..read]);
        out.write_all(&buf[..read])?;
    }
    out.sync_all()?;
    if image::hex(hash.finalize()) != update.sha256 {
        let _ = fs::remove_file(to);
        bail!("The update didn't download correctly.");
    }
    Ok(())
}

fn swap(current: &Path, new: &Path, old: &Path) -> Result<()> {
    if old.is_dir() {
        fs::remove_dir_all(old)?;
    } else if old.exists() {
        fs::remove_file(old)?;
    }
    fs::rename(current, old)?;
    if let Err(error) = fs::rename(new, current) {
        let _ = fs::rename(old, current);
        return Err(error.into());
    }
    Ok(())
}

/// Replaces this app with the update and starts it. The caller should quit once this returns.
pub fn install(update: &Update) -> Result<()> {
    if cfg!(target_os = "macos") {
        return install_mac(update);
    }
    let current = if cfg!(target_os = "linux") {
        PathBuf::from(
            std::env::var_os("APPIMAGE")
                .ok_or_else(|| anyhow!("This copy can't update itself."))?,
        )
    } else {
        std::env::current_exe()?
    };
    let new = sibling(&current, "new")?;
    download(update, &new)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&new, fs::Permissions::from_mode(0o755))?;
    }
    let old = sibling(&current, "old")?;
    swap(&current, &new, &old)?;
    if cfg!(target_os = "linux") {
        let _ = fs::remove_file(&old);
    }
    Command::new(&current).spawn()?;
    Ok(())
}

fn sibling(path: &Path, kind: &str) -> Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("This copy can't update itself."))?
        .to_string_lossy();
    Ok(path.with_file_name(format!(".{name}.{kind}")))
}

/// Windows can't delete a running exe, so the last update's leftover goes on the next start.
#[cfg(windows)]
pub fn tidy() {
    if let Ok(current) = std::env::current_exe()
        && let Ok(old) = sibling(&current, "old")
    {
        let _ = fs::remove_file(old);
    }
}

fn run(command: &mut Command) -> Result<()> {
    let output = command.output()?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

fn install_mac(update: &Update) -> Result<()> {
    let exe = std::env::current_exe()?;
    let bundle = exe
        .ancestors()
        .nth(3)
        .filter(|path| path.extension().is_some_and(|e| e == "app"))
        .ok_or_else(|| anyhow!("This copy can't update itself."))?
        .to_owned();
    let work = std::env::temp_dir().join(format!("innos-installer-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;
    let dmg = work.join("update.dmg");
    let mount = work.join("mount");
    download(update, &dmg)?;
    run(Command::new("hdiutil")
        .args([
            "attach",
            "-nobrowse",
            "-readonly",
            "-noautoopen",
            "-mountpoint",
        ])
        .arg(&mount)
        .arg(&dmg))?;
    let staged = sibling(&bundle, "new")?;
    let copied = (|| {
        let app = fs::read_dir(&mount)?
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|e| e == "app"))
            .ok_or_else(|| anyhow!("The update has no app in it."))?;
        let _ = fs::remove_dir_all(&staged);
        run(Command::new("ditto")
            .args(["--noextattr", "--noqtn"])
            .arg(&app)
            .arg(&staged))
    })();
    let _ = run(Command::new("hdiutil")
        .args(["detach", "-quiet"])
        .arg(&mount));
    let _ = fs::remove_dir_all(&work);
    copied?;
    let team = "anchor apple generic and certificate leaf[subject.OU] = \"BB35NX5M25\"";
    if let Err(error) = run(Command::new("codesign")
        .args(["--verify", "--deep", "--strict", &format!("-R={team}")])
        .arg(&staged))
    {
        let _ = fs::remove_dir_all(&staged);
        bail!("The update isn't signed by innatical: {error}");
    }
    let old = sibling(&bundle, "old")?;
    swap(&bundle, &staged, &old)?;
    let _ = fs::remove_dir_all(&old);
    Command::new("open").arg("-n").arg(&bundle).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Asset;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn release(tag: &str, prerelease: bool, names: &[&str]) -> Published {
        Published {
            tag_name: tag.into(),
            draft: false,
            prerelease,
            html_url: String::new(),
            assets: names
                .iter()
                .map(|n| Asset {
                    name: (*n).into(),
                    size: 1,
                    browser_download_url: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn orders_versions() {
        assert!(v("26.51.0") > v("26.50.3"));
        assert!(v("26.50.0") > v("26.50.0-beta.2"));
        assert!(v("26.50.0-beta.10") > v("26.50.0-beta.9"));
        assert_eq!(Version::parse("26.50"), None);
        assert_eq!(Version::parse("v26.50.1+installer"), Version::parse("26.50.1"));
    }

    #[test]
    fn picks_the_newest_signed_release_with_this_platform() {
        let full = [MANIFEST, SIGNATURE, "app.dmg"];
        let releases = || {
            vec![
                release("v26.52.0-beta.1", true, &full),
                release("v26.51.1", false, &[MANIFEST, "app.dmg"]),
                release("v26.51.0", false, &full),
                release("v26.50.0", false, &full),
            ]
        };
        let found =
            |current: &str| newest(releases(), &v(current), "app.dmg").map(|(version, _)| version);
        assert_eq!(found("26.50.0"), Some(v("26.51.0")));
        assert_eq!(found("26.51.0"), None);
        assert_eq!(found("26.51.0-beta.3"), Some(v("26.52.0-beta.1")));
        assert_eq!(
            newest(releases(), &v("26.50.0"), "app.exe").map(|(version, _)| version),
            None
        );
    }

    #[test]
    fn trusts_only_manifests_signed_with_the_os_key() {
        #[derive(Deserialize)]
        struct Fixture {
            key: String,
            manifest: String,
            sig: String,
        }
        let fixture: Fixture =
            serde_json::from_str(include_str!("../testdata/signed.json")).unwrap();
        let sig = STANDARD.decode(&fixture.sig).unwrap();
        assert!(signed(&fixture.key, fixture.manifest.as_bytes(), &sig));
        assert!(!signed(
            &fixture.key,
            fixture.manifest.replace("26.51.0", "26.99.0").as_bytes(),
            &sig
        ));
        assert!(!signed(KEY, fixture.manifest.as_bytes(), &sig));
    }
}
