use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::job::{Job, Phase};

const RELEASES: &str = "https://api.github.com/repos/innatical/os/releases?per_page=30";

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
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub arch: Arch,
    pub size: u64,
    url: String,
    sums: String,
}

#[derive(Deserialize)]
pub struct Published {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub html_url: String,
    pub assets: Vec<Asset>,
}

#[derive(Deserialize)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    pub browser_download_url: String,
}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .user_agent("innos-installer")
        .build()
        .into()
}

pub fn releases() -> Result<Vec<Published>> {
    let body = agent()
        .get(RELEASES)
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("Couldn't reach GitHub to find the latest version.")?
        .body_mut()
        .read_to_string()?;
    Ok(serde_json::from_str(&body)?)
}

/// The newest release with a USB image for `arch`, preferring full releases over betas.
pub fn latest(arch: Arch) -> Result<Release> {
    pick(releases()?, arch)
}

fn pick(published: Vec<Published>, arch: Arch) -> Result<Release> {
    let name = format!("innos-desktop-{}.iso", arch.name());
    let sums = format!("{name}.sha256");
    let usable = published.iter().filter(|p| !p.draft).filter_map(|p| {
        let find = |name: &str| p.assets.iter().find(|a| a.name == name);
        Some((p, find(&name)?, find(&sums)?))
    });
    let (published, image, sums) = usable
        .clone()
        .find(|(p, ..)| !p.prerelease)
        .or_else(|| usable.clone().next())
        .ok_or_else(|| anyhow!("No release has a USB image for this kind of computer yet."))?;
    Ok(Release {
        version: published.tag_name.trim_start_matches('v').split('+').next().unwrap_or_default().to_owned(),
        arch,
        size: image.size,
        url: image.browser_download_url.clone(),
        sums: sums.browser_download_url.clone(),
    })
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
    let sums = agent.get(&release.sums).call().context("Couldn't download the image's checksum.")?.body_mut().read_to_string()?;
    let want = sums.split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
    if want.len() != 64 || !want.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("The image's checksum isn't readable.");
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool, isos: bool) -> Published {
        let asset = |name: &str| Asset { name: name.into(), size: 1, browser_download_url: format!("https://x/{tag}/{name}") };
        Published {
            tag_name: tag.into(),
            draft: false,
            prerelease,
            html_url: String::new(),
            assets: if isos { vec![asset("innos-desktop-amd64.iso"), asset("innos-desktop-amd64.iso.sha256")] } else { Vec::new() },
        }
    }

    #[test]
    fn prefers_the_newest_full_release_with_an_image() {
        let found = pick(vec![release("v2-beta.1", true, true), release("v1", false, true)], Arch::Pc).unwrap();
        assert_eq!(found.version, "1");
    }

    #[test]
    fn falls_back_to_a_beta_and_skips_releases_without_images() {
        let found = pick(vec![release("v3", false, false), release("v2-beta.1", true, true)], Arch::Pc).unwrap();
        assert_eq!(found.version, "2-beta.1");
        assert!(pick(vec![release("v3", false, false)], Arch::Arm).is_err());
    }
}
