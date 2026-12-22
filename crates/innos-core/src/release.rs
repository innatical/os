use std::{cmp::Ordering, fmt, path::PathBuf};

use crate::ship::{self, Index, Manifest, Project};

const INSTALLER_LIMIT: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    Server,
    Desktop,
}

impl Flavor {
    pub fn project(self) -> Project {
        match self {
            Flavor::Server => Project::Server,
            Flavor::Desktop => Project::Desktop,
        }
    }
}

/// A release version. `+targets` (like `26.50.0+server`) name which projects a tag publishes to and are ignored here.
#[derive(Clone, Debug)]
pub struct Version {
    core: [u64; 3],
    pre: Vec<String>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().strip_prefix('v').unwrap_or(text.trim());
        let (text, targets) = match text.split_once('+') {
            Some((text, targets)) => (text, targets.split('.').map(str::to_owned).collect::<Vec<_>>()),
            None => (text, Vec::new()),
        };
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
        let core = [parts.next()??, parts.next()??, parts.next()??];
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            Some(pre) => pre.split('.').map(str::to_owned).collect::<Vec<_>>(),
            None => Vec::new(),
        };
        let valid = |id: &String| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric());
        (pre.iter().all(valid) && targets.iter().all(valid)).then_some(Self { core, pre })
    }

    pub fn is_beta(&self) -> bool {
        !self.pre.is_empty()
    }

    pub fn is_dev(&self) -> bool {
        self.pre.first().is_some_and(|id| id == "dev")
    }

}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.core;
        write!(f, "{major}.{minor}.{patch}")?;
        if self.is_beta() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => compare_pre(&self.pre, &other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_pre(a: &[String], b: &[String]) -> Ordering {
    for (a, b) in a.iter().zip(b) {
        let order = match (a.parse::<u64>(), b.parse::<u64>()) {
            (Ok(a), Ok(b)) => a.cmp(&b),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => a.cmp(b),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

/// The signed list of a flavor's releases.
#[derive(Clone, Debug)]
pub struct Listing {
    index: Index,
}

impl Listing {
    pub fn new(index: Index) -> Self {
        Self { index }
    }

    /// Every release that isn't revoked, newest first, without pre-releases unless `beta`.
    pub fn versions(&self, beta: bool) -> Vec<Version> {
        let mut versions: Vec<Version> = self
            .index
            .available()
            .filter_map(|listed| Version::parse(&listed.release.version))
            .filter(|version| beta || !version.is_beta())
            .collect();
        versions.sort_by(|a, b| b.cmp(a));
        versions
    }

    pub fn revoked(&self, version: &Version) -> bool {
        innship_update::Version::parse(&version.to_string())
            .is_some_and(|version| self.index.revocations().contains(&version))
    }

    fn release(&self, version: &Version) -> Option<&Manifest> {
        let version = innship_update::Version::parse(&version.to_string())?;
        self.index.get(&version).map(|listed| &listed.release)
    }
}

/// The flavor's releases. With `data_dir`, a list older than one already trusted is refused.
pub async fn list(flavor: Flavor, data_dir: Option<PathBuf>) -> Result<Listing, String> {
    ship::blocking(move || {
        let updater = flavor.project().updater("stable", data_dir.as_deref())?;
        let index = updater.releases().map_err(|e| format!("couldn't read the list of releases: {e}"))?;
        Ok(Listing::new(index))
    })
    .await
}

pub async fn choose(
    flavor: Flavor,
    wanted: Option<&str>,
    beta: bool,
    data_dir: Option<PathBuf>,
) -> Result<Version, String> {
    let listing = list(flavor, data_dir).await?;
    match wanted {
        Some(text) => {
            let wanted = Version::parse(text).ok_or_else(|| format!("{text} isn't a version"))?;
            if listing.revoked(&wanted) {
                return Err(format!("{wanted} was withdrawn and can't be installed"));
            }
            listing
                .versions(true)
                .into_iter()
                .find(|version| *version == wanted)
                .ok_or_else(|| format!("there's no release {wanted}. See: inn os versions --beta"))
        }
        None => listing.versions(beta).into_iter().next().ok_or_else(|| {
            if beta {
                "there are no releases yet".into()
            } else {
                "there's no stable release yet. Add --beta for pre-releases.".into()
            }
        }),
    }
}

/// The release's install.sh, checked against its signed manifest and pinned to that release.
pub async fn installer(flavor: Flavor, version: &Version, data_dir: Option<PathBuf>) -> Result<String, String> {
    let version = version.clone();
    ship::blocking(move || {
        let updater = flavor.project().updater("stable", data_dir.as_deref())?;
        let index = updater.releases().map_err(|e| format!("couldn't read the list of releases: {e}"))?;
        let listing = Listing::new(index);
        let release = listing
            .release(&version)
            .ok_or_else(|| format!("there's no release {version}"))?;
        let body = ship::fetch(&updater, release, "install.sh", INSTALLER_LIMIT)?;
        let script = String::from_utf8(body).map_err(|_| format!("the installer for {version} isn't a script"))?;
        pinned(&script, flavor, &version)?;
        Ok(script)
    })
    .await
}

fn pinned(script: &str, flavor: Flavor, version: &Version) -> Result<(), String> {
    let releases = format!("\nRELEASES={}/{version}\n", flavor.project().url());
    if script.contains(&releases) {
        Ok(())
    } else {
        Err(format!("the installer for {version} isn't for that release"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn orders_versions_like_semver() {
        assert!(v("0.2.0") > v("0.2.0-beta.2"));
        assert!(v("0.2.0-beta.10") > v("0.2.0-beta.2"));
        assert!(v("0.2.0-beta.1") > v("0.2.0-beta"));
        assert!(v("0.2.0-beta") > v("0.2.0-alpha.5"));
        assert!(v("0.2.0-dev.abc") > v("0.2.0-beta.1"));
        assert!(v("0.10.0") > v("0.9.3"));
        assert_eq!(v("v1.2.3"), v("1.2.3"));
        assert_eq!(v("1.2.3-beta.1").to_string(), "1.2.3-beta.1");
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("1.2.3.4").is_none());
        assert!(Version::parse("1.2.3-").is_none());
        assert!(Version::parse("1.2.3-a..b").is_none());
    }

    #[test]
    fn ignores_targets() {
        assert_eq!(v("26.50.0-beta.3+server"), v("26.50.0-beta.3"));
        assert!(v("26.50.0+desktop") > v("26.50.0-beta.3+server"));
        assert_eq!(v("26.50.0-beta.3+server").to_string(), "26.50.0-beta.3");
        assert!(Version::parse("26.50.0+").is_none());
        assert!(Version::parse("26.50.0+ser-ver").is_none());
    }

    #[test]
    fn trusts_only_installers_pinned_to_their_release() {
        let url = Project::Server.url();
        let script = format!("#!/bin/sh\nRELEASES={url}/26.50.0\n");
        assert!(pinned(&script, Flavor::Server, &v("26.50.0")).is_ok());
        assert!(pinned(&script, Flavor::Server, &v("26.50.1")).is_err());
        assert!(pinned(&script, Flavor::Desktop, &v("26.50.0")).is_err());
    }
}
