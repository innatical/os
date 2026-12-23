//! Who made an app. An AppImage's update information names a GitHub repository or a website, and that
//! place is asked whether this exact file is its own. See `docs/desktop/verified-apps.md`.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, ErrorKind, Read},
    os::unix::fs::FileExt,
};

use base64::{Engine, prelude::BASE64_STANDARD};
use innship_core::PublicKey;
use serde::Deserialize;

const LONGEST_CLAIM: u64 = 4096;
const CONTEXT: &[u8] = b"innos-app/v1\n";

#[derive(Clone, Debug, PartialEq)]
pub enum Claim {
    GitHub { owner: String, repo: String },
    Site(String),
}

impl std::fmt::Display for Claim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GitHub { owner, repo } => write!(f, "github.com/{owner}/{repo}"),
            Self::Site(host) => f.write_str(host),
        }
    }
}

impl Claim {
    fn github(owner: &str, repo: &str) -> Option<Self> {
        let plain = |name: &str| {
            !name.is_empty()
                && name.len() <= 100
                && !name.starts_with('.')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        (plain(owner) && plain(repo)).then(|| Self::GitHub {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
        })
    }

    /// Reads AppImage update information, like `gh-releases-zsync|acme|editor|latest|…` or `zsync|https://acme.com/…`.
    fn parse(text: &str) -> Option<Self> {
        let parts: Vec<&str> = text.split('|').collect();
        match parts[..] {
            ["gh-releases-zsync" | "gh-releases-direct", owner, repo, ..] => {
                Self::github(owner, repo)
            }
            ["zsync", url] => {
                let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
                let host = host.to_ascii_lowercase();
                if host == "github.com" {
                    let mut path = path.split('/');
                    return Self::github(path.next()?, path.next()?);
                }
                is_domain(&host).then_some(Self::Site(host))
            }
            _ => None,
        }
    }
}

fn is_domain(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    let label = |l: &&str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    host.len() <= 180
        && labels.len() >= 2
        && labels.iter().all(label)
        && !labels[labels.len() - 1].starts_with(|c: char| c.is_ascii_digit())
}

/// Who the program says made it, which anyone could have written there.
pub fn claim(program: &File) -> Option<Claim> {
    let text = section(program, b".upd_info").ok()??;
    Claim::parse(text.split('\0').next()?.trim())
}

fn number(bytes: &[u8]) -> u64 {
    bytes.iter().rev().fold(0, |n, &b| n << 8 | u64::from(b))
}

fn section(program: &File, wanted: &[u8]) -> io::Result<Option<String>> {
    let mut head = [0; 64];
    program.read_exact_at(&mut head, 0)?;
    // 64-bit and little-endian, like every computer innos runs on.
    if !head.starts_with(b"\x7fELF\x02\x01") {
        return Ok(None);
    }
    let (table, size) = (number(&head[40..48]), number(&head[58..60]));
    let (count, names) = (number(&head[60..62]), number(&head[62..64]));
    let entry = |n: u64| -> io::Result<[u8; 64]> {
        let mut entry = [0; 64];
        let at = table.checked_add(n * size).ok_or(ErrorKind::InvalidData)?;
        program.read_exact_at(&mut entry, at)?;
        Ok(entry)
    };
    if size != 64 {
        return Ok(None);
    }
    let names = number(&entry(names)?[24..32]);
    for n in 0..count {
        let entry = entry(n)?;
        let mut name = vec![0; wanted.len() + 1];
        let at = names
            .checked_add(number(&entry[..4]))
            .ok_or(ErrorKind::InvalidData)?;
        if program.read_exact_at(&mut name, at).is_err()
            || !name.starts_with(wanted)
            || name[wanted.len()] != 0
        {
            continue;
        }
        let mut text = vec![0; number(&entry[32..40]).min(LONGEST_CLAIM) as usize];
        program.read_exact_at(&mut text, number(&entry[24..32]))?;
        return Ok(String::from_utf8(text).ok());
    }
    Ok(None)
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Theirs {
        id: String,
        name: String,
        keys: Vec<String>,
    },
    NotTheirs,
    /// They don't say either way.
    Silent,
}

#[derive(Deserialize)]
struct Repository {
    id: u64,
    full_name: String,
}

#[derive(Deserialize)]
struct Release {
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    size: u64,
    digest: Option<String>,
}

#[derive(Deserialize)]
struct Site {
    apps: Vec<App>,
}

#[derive(Deserialize)]
struct App {
    id: String,
    #[serde(default)]
    keys: Vec<String>,
    /// Each file's SHA-256, with its signatures if the app has keys.
    releases: BTreeMap<String, Vec<String>>,
}

pub const PAGE: usize = 100;
const PAGES: usize = 3;

/// `fetch` answers with nothing if there's no such page.
pub fn ask(
    claim: &Claim,
    sha256: &str,
    size: u64,
    known: impl Fn(&str) -> Vec<String>,
    fetch: impl Fn(&str) -> io::Result<Option<Vec<u8>>>,
) -> io::Result<Verdict> {
    match claim {
        Claim::GitHub { owner, repo } => {
            let Some(found) = fetch(&format!("https://api.github.com/repos/{owner}/{repo}"))?
            else {
                return Ok(Verdict::NotTheirs);
            };
            let found: Repository = serde_json::from_slice(&found)?;
            let mut unsure = false;
            for page in 1..=PAGES {
                let url = format!(
                    "https://api.github.com/repositories/{}/releases?per_page={PAGE}&page={page}",
                    found.id
                );
                let Some(releases) = fetch(&url)? else { break };
                let releases: Vec<Release> = serde_json::from_slice(&releases)?;
                let digest = format!("sha256:{sha256}");
                let mut assets = releases.iter().flat_map(|r| &r.assets);
                if assets.any(|a| a.digest.as_ref() == Some(&digest)) {
                    return Ok(Verdict::Theirs {
                        id: format!("github-{}", found.id),
                        name: format!("github.com/{}", found.full_name),
                        keys: Vec::new(),
                    });
                }
                // GitHub has no hashes for files from before June 2025.
                let mut assets = releases.iter().flat_map(|r| &r.assets);
                unsure |= assets.any(|a| a.digest.is_none() && a.size == size);
                if releases.len() < PAGE {
                    return Ok(if unsure {
                        Verdict::Silent
                    } else {
                        Verdict::NotTheirs
                    });
                }
            }
            Ok(Verdict::Silent)
        }
        Claim::Site(host) => {
            let url = format!("https://{host}/.well-known/innos-apps.json");
            let Some(site) = fetch(&url)? else {
                return Ok(Verdict::Silent);
            };
            let Ok(site) = serde_json::from_slice::<Site>(&site) else {
                return Ok(Verdict::Silent);
            };
            Ok(on_site(&site, host, sha256, known))
        }
    }
}

fn on_site(site: &Site, host: &str, sha256: &str, known: impl Fn(&str) -> Vec<String>) -> Verdict {
    let mut backwards: Vec<&str> = host.split('.').collect();
    backwards.reverse();
    let prefix = format!("{}.", backwards.join("."));
    for app in &site.apps {
        let Some(signatures) = app.releases.get(sha256) else {
            continue;
        };
        let named = app.id.len() <= 190
            && app
                .id
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(&prefix));
        let id = format!("web-{}", app.id);
        if !named || !crate::policy::valid_id(&id) {
            continue;
        }
        let message = format!("{}\n{sha256}", app.id);
        let signed = |key: &&String| {
            PublicKey::parse(key).is_ok_and(|key| {
                signatures.iter().any(|signature| {
                    BASE64_STANDARD
                        .decode(signature)
                        .is_ok_and(|s| key.verify(CONTEXT, message.as_bytes(), &s))
                })
            })
        };
        let keys: Vec<String> = app.keys.iter().filter(signed).cloned().collect();
        let known = known(&id);
        let unsigned = !app.keys.is_empty() && keys.is_empty();
        let strange = !known.is_empty() && !keys.iter().any(|k| known.contains(k));
        if unsigned || strange {
            continue;
        }
        return Verdict::Theirs {
            id,
            name: host.to_owned(),
            keys,
        };
    }
    Verdict::NotTheirs
}

/// Fetches a page as nobody, so what comes back never meets root's own privileges on the way.
pub fn fetch(url: &str) -> io::Result<Option<Vec<u8>>> {
    const MOST: u64 = 16 << 20;
    let mut curl = std::process::Command::new("setpriv")
        .args(["--reuid=65534", "--regid=65534", "--clear-groups"])
        .args(["--no-new-privs", "--inh-caps=-all", "curl", "-q"])
        .args(["--silent", "--location", "--max-redirs", "3"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args(["--connect-timeout", "4", "--max-time", "10"])
        .args(["--max-filesize", &MOST.to_string()])
        .args(["--write-out", "%{stderr}%{http_code}", "--", url])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let mut page = Vec::new();
    let body = curl.stdout.take().expect("piped");
    let read = body.take(MOST).read_to_end(&mut page);
    let ended = curl.wait_with_output()?;
    read?;
    let status = String::from_utf8_lossy(&ended.stderr).trim().to_owned();
    match status.as_str() {
        "200" if ended.status.success() => Ok(Some(page)),
        "404" | "410" | "451" => Ok(None),
        _ => Err(io::Error::other(format!("{url} answered {status}"))),
    }
}

#[cfg(test)]
mod tests {
    use innship_core::SecretKey;

    use super::*;

    const FILE: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

    fn parse(text: &str) -> Option<String> {
        Claim::parse(text).map(|c| c.to_string())
    }

    #[test]
    fn reads_who_an_app_says_made_it() {
        let github = Some("github.com/acme/editor".to_owned());
        assert_eq!(
            parse("gh-releases-zsync|acme|editor|latest|Editor-*.zsync"),
            github
        );
        assert_eq!(
            parse("zsync|https://github.com/acme/editor/releases/a.zsync"),
            github
        );
        assert_eq!(
            parse("zsync|https://Acme.com/a.zsync"),
            Some("acme.com".into())
        );
        for bad in [
            "",
            "zsync|http://acme.com/a",
            "zsync|https://127.0.0.1/a",
            "zsync|https://localhost/a",
            "zsync|https://acme.com:8443/a",
            "zsync|https://me@acme.com/a",
            "gh-releases-zsync|acme|../x|latest|a",
            "gh-releases-zsync|acme|a?b|latest|a",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    fn github(assets: &str, releases: usize) -> Verdict {
        let claim = Claim::github("acme", "editor").unwrap();
        ask(
            &claim,
            FILE,
            7,
            |_| Vec::new(),
            |url| {
                Ok(Some(if url.contains("/repos/") {
                    br#"{"id": 5, "full_name": "Acme/Editor"}"#.to_vec()
                } else {
                    let release = format!("{{\"assets\": [{assets}]}}");
                    format!("[{}]", vec![release; releases].join(",")).into_bytes()
                }))
            },
        )
        .unwrap()
    }

    #[test]
    fn github_knows_its_own_files() {
        let theirs = github(&format!(r#"{{"size": 7, "digest": "sha256:{FILE}"}}"#), 1);
        assert!(matches!(theirs, Verdict::Theirs { id, .. } if id == "github-5"));
        let other = r#"{"size": 7, "digest": "sha256:00"}"#;
        assert_eq!(github(other, 1), Verdict::NotTheirs);
        assert_eq!(github(other, PAGE), Verdict::Silent);
        assert_eq!(github(r#"{"size": 7, "digest": null}"#, 1), Verdict::Silent);
        assert_eq!(
            github(r#"{"size": 8, "digest": null}"#, 1),
            Verdict::NotTheirs
        );
    }

    fn site(id: &str, keys: &[&SecretKey], signers: &[&SecretKey], known: &[&SecretKey]) -> bool {
        let sign = |k: &&SecretKey| {
            BASE64_STANDARD.encode(k.sign(CONTEXT, format!("{id}\n{FILE}").as_bytes()))
        };
        let site = Site {
            apps: vec![App {
                id: id.into(),
                keys: keys.iter().map(|k| k.public().encode()).collect(),
                releases: BTreeMap::from([(FILE.into(), signers.iter().map(sign).collect())]),
            }],
        };
        let known: Vec<String> = known.iter().map(|k| k.public().encode()).collect();
        on_site(&site, "acme.com", FILE, |_| known.clone()) != Verdict::NotTheirs
    }

    #[test]
    fn a_site_vouches_only_for_its_own_apps() {
        assert!(site("com.acme.Editor", &[], &[], &[]));
        for id in [
            "com.other.Editor",
            "com.acmeX.Editor",
            "com.acme",
            "com.acme.a/b",
        ] {
            assert!(!site(id, &[], &[], &[]), "{id}");
        }
    }

    #[test]
    fn a_key_has_to_be_approved_by_the_last_one() {
        let [old, new] = [1, 2].map(|n| SecretKey::from_seed([n; 32]));
        let id = "com.acme.Editor";
        assert!(site(id, &[&old], &[&old], &[]));
        assert!(!site(id, &[&old], &[], &[]));
        assert!(!site(id, &[&old], &[&new], &[]));
        assert!(!site(id, &[&new], &[&new], &[&old]));
        assert!(!site(id, &[], &[], &[&old]));
        assert!(site(id, &[&old, &new], &[&old, &new], &[&old]));
        assert!(site(id, &[&new], &[&new], &[&old, &new]));
    }
}
