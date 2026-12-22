use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use innship_update::{STABLE, Updater};
use sha2::{Digest, Sha256};

use crate::job::{Job, Phase};

const KEY: &str = include_str!("../../../packaging/keys/release.pub");
const BACKUP: &str = include_str!("../../../packaging/keys/backup.pub");
const CONTEXT: &str = "innos-desktop/v1\n";
const RELEASES: &str = "https://cdn.innatical.com/releases/os/desktop";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arch {
    Pc,
    Arm,
}

impl Arch {
    fn name(self) -> &'static str {
        match self {
            Self::Pc => "amd64",
            Self::Arm => "arm64",
        }
    }

    fn image(self) -> String {
        format!("innos-desktop-{}.iso", self.name())
    }
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub arch: Arch,
    pub size: u64,
    url: String,
    sha256: String,
}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .user_agent("innos-installer")
        .build()
        .into()
}

/// The newest release with a USB image for `arch`, preferring full releases over betas.
pub fn latest(arch: Arch) -> Result<Release> {
    let name = arch.image();
    let find = |channel: &str| -> Result<Option<Release>> {
        let updater = Updater::new("innos-desktop", RELEASES, KEY, CONTEXT)?
            .backup_key(BACKUP)?
            .channel(channel)
            .asset(&name);
        let Some(release) = updater.newest()? else {
            return Ok(None);
        };
        let image = updater.update(&release, &name)?;
        Ok(Some(Release {
            version: release.version.clone(),
            arch,
            size: image.size(),
            url: image.url().to_owned(),
            sha256: image.sha256().to_owned(),
        }))
    };
    let found = find(STABLE).context("Couldn't find the latest version.")?;
    match found {
        Some(release) => Ok(release),
        None => find("beta")
            .context("Couldn't find the latest version.")?
            .ok_or_else(|| anyhow!("No release has a USB image for this kind of computer yet.")),
    }
}

pub fn cache() -> Result<PathBuf> {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Caches"))
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".cache")))
    };
    let dir = base.ok_or_else(|| anyhow!("There's nowhere to save the download."))?.join("innos-installer");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn hex(digest: impl AsRef<[u8]>) -> String {
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Downloads the release into the cache, or reuses an earlier download, and returns it with its SHA-256.
pub fn download(release: &Release, job: &Job) -> Result<(PathBuf, String)> {
    let agent = agent();
    let want = release.sha256.clone();
    let dir = cache()?;
    let name = format!("innos-desktop-{}-{}.iso", release.arch.name(), release.version);
    let path = dir.join(&name);
    let mark = dir.join(format!("{name}.sha256"));
    if fs::read_to_string(&mark).is_ok_and(|seen| seen.trim() == want)
        && fs::metadata(&path).is_ok_and(|m| m.len() == release.size)
    {
        return Ok((path, want));
    }
    for entry in fs::read_dir(&dir)?.flatten() {
        let _ = fs::remove_file(entry.path());
    }
    job.start(Phase::Download, release.size);
    let partial = dir.join(format!("{name}.part"));
    let mut out = File::create(&partial)?;
    let mut response = agent.get(&release.url).call().context("Couldn't start the download.")?;
    let mut body = response.body_mut().as_reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    let mut done = 0;
    loop {
        let n = body.read(&mut buf).context("The download stopped partway. Check your connection and try again.")?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
        done += n as u64;
        job.advance(done)?;
    }
    out.sync_all()?;
    drop(out);
    if hex(hasher.finalize()) != want {
        let _ = fs::remove_file(&partial);
        bail!("The download was damaged on the way. Try again.");
    }
    fs::rename(&partial, &path)?;
    fs::write(&mark, &want)?;
    Ok((path, want))
}

pub fn forget(image: &Path) {
    let _ = fs::remove_file(image);
    if let Some(name) = image.file_name() {
        let _ = fs::remove_file(image.with_file_name(format!("{}.sha256", name.to_string_lossy())));
    }
}
