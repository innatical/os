use std::{cmp::Ordering, fmt, time::Duration};

use ::aws_lc_rs::signature::{ML_DSA_65, UnparsedPublicKey};
use base64::{Engine, engine::general_purpose::STANDARD};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, Uri, body::Bytes, header};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::{client::legacy::Client, rt::TokioExecutor};
use rustls::crypto::aws_lc_rs;
use serde::Deserialize;
use tokio::time::timeout;

use crate::revoke::Revocations;

const RELEASES: &str = "https://api.github.com/repos/innatical/os/releases?per_page=100";
pub const DOWNLOAD: &str = "https://github.com/innatical/os/releases/download";
const CONTEXT: &[u8] = b"innos/release/v1\n";
const KEY: &str = include_str!("os.pub");
const MAX_BODY: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    Server,
    Desktop,
}

impl Flavor {
    fn name(self) -> &'static str {
        match self {
            Flavor::Server => "server",
            Flavor::Desktop => "desktop",
        }
    }
}

/// A release version. `+targets` (like `26.50.0+server`) limits which machines it's for and doesn't affect ordering.
#[derive(Clone, Debug)]
pub struct Version {
    core: [u64; 3],
    pre: Vec<String>,
    targets: Vec<String>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().strip_prefix('v').unwrap_or(text.trim());
        let (text, targets) = match text.split_once('+') {
            Some((text, targets)) => (text, targets.split('.').map(str::to_owned).collect()),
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
        (pre.iter().all(valid) && targets.iter().all(valid)).then_some(Self { core, pre, targets })
    }

    pub fn is_beta(&self) -> bool {
        !self.pre.is_empty()
    }

    pub fn is_dev(&self) -> bool {
        self.pre.first().is_some_and(|id| id == "dev")
    }

    pub fn is_for(&self, flavor: Flavor) -> bool {
        self.targets.is_empty() || self.targets.iter().any(|target| target == flavor.name())
    }

    pub fn tag(&self) -> String {
        if self.targets.is_empty() {
            format!("v{self}")
        } else {
            format!("v{self}+{}", self.targets.join("."))
        }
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

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
}

pub async fn versions(
    flavor: Flavor,
    beta: bool,
    revocations: &Revocations,
) -> Result<Vec<Version>, String> {
    let revoked = revocations.fresh().await?;
    let body = get(RELEASES).await?;
    let releases: Vec<Release> = serde_json::from_slice(&body)
        .map_err(|e| format!("couldn't read the list of releases: {e}"))?;
    let mut versions = published(releases, flavor, beta);
    versions.retain(|version| !revoked.os(version));
    Ok(versions)
}

fn published(releases: Vec<Release>, flavor: Flavor, beta: bool) -> Vec<Version> {
    let mut versions: Vec<_> = releases
        .into_iter()
        .filter(|release| !release.draft)
        .filter(|release| {
            release
                .assets
                .iter()
                .any(|asset| asset.name == "install.sh.sig")
        })
        .filter(|release| release.tag_name.starts_with('v'))
        .filter_map(|release| Version::parse(&release.tag_name))
        .filter(|version| version.is_for(flavor))
        .filter(|version| beta || !version.is_beta())
        .collect();
    versions.sort_by(|a, b| b.cmp(a));
    versions
}

pub async fn choose(
    flavor: Flavor,
    wanted: Option<&str>,
    beta: bool,
    revocations: &Revocations,
) -> Result<Version, String> {
    let versions = versions(flavor, true, revocations).await?;
    match wanted {
        Some(text) => {
            let wanted = Version::parse(text).ok_or_else(|| format!("{text} isn't a version"))?;
            if revocations
                .known()
                .is_some_and(|revoked| revoked.os(&wanted))
            {
                return Err(format!("{wanted} was withdrawn and can't be installed"));
            }
            versions
                .into_iter()
                .find(|version| *version == wanted)
                .ok_or_else(|| format!("there's no release {wanted}. See: inn os versions --beta"))
        }
        None => versions
            .into_iter()
            .find(|version| beta || !version.is_beta())
            .ok_or_else(|| {
                if beta {
                    "there are no releases yet".into()
                } else {
                    "there's no stable release yet. Add --beta for pre-releases.".into()
                }
            }),
    }
}

pub async fn installer(version: &Version) -> Result<String, String> {
    let tag = version.tag();
    let body = get(&format!("{DOWNLOAD}/{tag}/install.sh")).await?;
    let signature = get(&format!("{DOWNLOAD}/{tag}/install.sh.sig")).await?;
    if !signed(KEY, &body, &signature) {
        return Err(format!(
            "the installer for {version} isn't signed by innatical"
        ));
    }
    let script = String::from_utf8(body.to_vec())
        .map_err(|_| format!("the installer for {version} isn't a script"))?;
    if !script.contains(&format!("\nRELEASES={DOWNLOAD}/{tag}\n")) {
        return Err(format!(
            "the installer for {version} isn't for that release"
        ));
    }
    Ok(script)
}

fn signed(key: &str, script: &[u8], signature: &[u8]) -> bool {
    let Ok(key) = STANDARD.decode(key.trim()) else {
        return false;
    };
    let mut message = CONTEXT.to_vec();
    message.extend_from_slice(script);
    UnparsedPublicKey::new(&ML_DSA_65, &key)
        .verify(&message, signature)
        .is_ok()
}

pub async fn get(url: &str) -> Result<Bytes, String> {
    timeout(TIMEOUT, follow(url))
        .await
        .map_err(|_| format!("{url} took too long"))?
}

async fn follow(url: &str) -> Result<Bytes, String> {
    let connector = HttpsConnectorBuilder::new()
        .with_provider_and_webpki_roots(aws_lc_rs::default_provider())
        .map_err(|e| e.to_string())?
        .https_only()
        .enable_http1()
        .build();
    let client = Client::builder(TokioExecutor::new()).build(connector);
    let mut uri: Uri = url.parse().map_err(|_| format!("{url} isn't a URL"))?;
    for _ in 0..5 {
        let request = Request::get(&uri)
            .header(header::USER_AGENT, "innos")
            .body(Empty::<Bytes>::new())
            .map_err(|e| e.to_string())?;
        let response = client
            .request(request)
            .await
            .map_err(|e| format!("couldn't reach {}: {e}", uri.host().unwrap_or_default()))?;
        let status = response.status();
        if status.is_redirection() {
            uri = response
                .headers()
                .get(header::LOCATION)
                .and_then(|location| location.to_str().ok())
                .and_then(|location| location.parse().ok())
                .ok_or_else(|| format!("{url} redirected nowhere"))?;
            continue;
        }
        if !status.is_success() {
            let limited = response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|remaining| remaining == "0");
            return Err(if limited {
                "GitHub's rate limit for this network is used up. Try again in an hour.".into()
            } else {
                format!("{url} returned {status}")
            });
        }
        return Limited::new(response.into_body(), MAX_BODY)
            .collect()
            .await
            .map(|body| body.to_bytes())
            .map_err(|e| format!("couldn't download {url}: {e}"));
    }
    Err(format!("{url} redirected too many times"))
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
    fn lists_only_finished_releases() {
        let release = |tag: &str, draft: bool, built: bool| Release {
            tag_name: tag.into(),
            draft,
            assets: [
                "install.sh",
                if built {
                    "install.sh.sig"
                } else {
                    "innos.tar.gz"
                },
            ]
            .map(|name| Asset { name: name.into() })
            .into(),
        };
        let releases = || {
            vec![
                release("v0.1.0", false, true),
                release("v0.3.0", false, false),
                release("v0.2.0-beta.1", false, true),
                release("v0.2.1", true, true),
                release("v0.2.0", false, true),
                release("nightly", false, true),
            ]
        };
        let names =
            |versions: Vec<Version>| versions.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            names(published(releases(), Flavor::Server, false)),
            ["0.2.0", "0.1.0"]
        );
        assert_eq!(
            names(published(releases(), Flavor::Desktop, true)),
            ["0.2.0", "0.2.0-beta.1", "0.1.0"]
        );
    }

    #[test]
    fn lists_only_releases_for_this_flavor() {
        let release = |tag: &str| Release {
            tag_name: tag.into(),
            draft: false,
            assets: ["install.sh", "install.sh.sig"]
                .map(|name| Asset { name: name.into() })
                .into(),
        };
        let releases = || {
            vec![
                release("v0.4.0+installer"),
                release("v0.3.0+desktop"),
                release("v0.2.0+server.installer"),
                release("v0.1.0"),
            ]
        };
        let names =
            |versions: Vec<Version>| versions.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            names(published(releases(), Flavor::Server, false)),
            ["0.2.0", "0.1.0"]
        );
        assert_eq!(
            names(published(releases(), Flavor::Desktop, false)),
            ["0.3.0", "0.1.0"]
        );
    }

    #[test]
    fn keeps_targets_out_of_ordering_but_in_the_tag() {
        assert_eq!(v("26.50.0-beta.3+server"), v("26.50.0-beta.3"));
        assert!(v("26.50.0+desktop") > v("26.50.0-beta.3+server"));
        assert_eq!(v("26.50.0-beta.3+server").to_string(), "26.50.0-beta.3");
        assert_eq!(
            v("26.50.0-beta.3+server.installer").tag(),
            "v26.50.0-beta.3+server.installer"
        );
        assert_eq!(v("26.50.0").tag(), "v26.50.0");
        assert!(Version::parse("26.50.0+").is_none());
        assert!(Version::parse("26.50.0+ser-ver").is_none());
    }

    #[test]
    fn trusts_only_installers_signed_with_the_os_key() {
        use ::aws_lc_rs::signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair};

        let pair = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[7; 32]).unwrap();
        let key = STANDARD.encode(pair.public_key().as_ref());
        let script = b"#!/bin/sh\nRELEASES=x\n";
        let mut message = CONTEXT.to_vec();
        message.extend_from_slice(script);
        let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
        let len = pair.sign(&message, &mut signature).unwrap();
        signature.truncate(len);

        assert!(signed(&key, script, &signature));
        assert!(!signed(&key, b"#!/bin/sh\nRELEASES=y\n", &signature));
        assert!(!signed(KEY, script, &signature));
        assert_eq!(STANDARD.decode(KEY.trim()).unwrap().len(), 1952);
    }
}
