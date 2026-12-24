//! Apps the store lists straight from their developers. innos downloads the exact file the store checked, and
//! `innos-confine` keeps the copy that runs.

use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use http_body_util::{BodyExt, Full};
use hyper::{Request, StatusCode, Uri, body::Bytes, header};
use innos_desktop_protocol::{StoreApp, service::StoreService};
use serde::Deserialize;
use tokio::{fs::OpenOptions, io::AsyncWriteExt, process::Command, time::timeout};

use crate::{
    cloud::{Cloud, Http, allowed_url},
    linux::{Installed, Update},
};

const PARTS: &str = "/var/lib/innos/downloads";
const PROGRAMS: &str = "/var/lib/innos/programs";
const CONFINE: &str = "/usr/local/bin/innos-confine";
const LARGEST: u64 = 4 << 30;
const REDIRECTS: usize = 5;
const STALLED: Duration = Duration::from_secs(60);
/// How much of the progress is the download. The rest is checking and sealing it.
const DOWNLOADING: f32 = 0.95;

type Outcome<T> = Result<T, String>;

#[derive(Deserialize)]
struct Listed {
    apps: Vec<Listing>,
}

#[derive(Deserialize)]
struct Listing {
    id: String,
    name: String,
    icon: Option<String>,
    download: Release,
}

#[derive(Deserialize)]
struct Release {
    version: String,
    publisher: String,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    mime: Vec<String>,
    /// Read only when it's installed, so one from the future can't stop the other apps' updates.
    #[serde(default)]
    service: Option<serde_json::Value>,
    /// What starts it, for a Debian package.
    #[serde(default)]
    program: Option<String>,
    files: BTreeMap<String, File>,
}

fn service(listed: Option<serde_json::Value>) -> Outcome<Option<StoreService>> {
    let read = |listed| serde_json::from_value(listed).ok().filter(StoreService::sound);
    listed.map(|l| read(l).ok_or("This app needs a newer version of innaticalOS.".to_owned())).transpose()
}

#[derive(Deserialize, Clone)]
struct File {
    url: String,
    sha256: String,
    size: u64,
}

impl File {
    fn sound(&self) -> bool {
        self.sha256.len() == 64
            && self.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && (1..=LARGEST).contains(&self.size)
            && allowed_url(&self.url)
    }
}

impl Listing {
    fn file(&self) -> Option<&File> {
        self.release_for(std::env::consts::ARCH)
    }

    fn release_for(&self, arch: &str) -> Option<&File> {
        self.download.files.get(arch).filter(|f| StoreApp::valid_id(&self.id) && f.sound())
    }
}

fn records() -> &'static Path {
    Path::new(StoreApp::FOLDER)
}

pub fn has(id: &str) -> bool {
    StoreApp::read(records(), id).is_ok()
}

pub fn installed() -> impl Iterator<Item = Installed> {
    StoreApp::list(records()).into_iter().map(|app| Installed { id: app.id, name: app.name, version: app.version })
}

async fn listed(cloud: &Cloud) -> Outcome<Vec<Listing>> {
    let found = cloud.linux_downloads().await.map_err(|_| "The store couldn't be reached.".to_owned())?;
    serde_json::from_slice::<Listed>(&found).map(|l| l.apps).map_err(|e| e.to_string())
}

pub async fn find_updates(cloud: &Cloud) -> Outcome<Vec<Update>> {
    let have = StoreApp::list(records());
    if have.is_empty() {
        return Ok(Vec::new());
    }
    Ok(newer(&have, &listed(cloud).await?, std::env::consts::ARCH))
}

fn newer(have: &[StoreApp], listed: &[Listing], arch: &str) -> Vec<Update> {
    have.iter()
        .filter_map(|app| {
            let listing = listed.iter().find(|l| l.id == app.id)?;
            let file = listing.release_for(arch)?;
            (file.sha256 != app.sha256).then(|| Update { id: app.id.clone(), version: listing.download.version.clone() })
        })
        .collect()
}

fn part(id: &str, sha256: &str) -> PathBuf {
    Path::new(PARTS).join(format!("{id}+{sha256}.part"))
}

/// Clears what's downloaded of an app, apart from the file in `keep`.
pub fn discard(id: &str, keep: Option<&Path>) {
    for file in fs::read_dir(PARTS).into_iter().flatten().flatten() {
        let theirs = file.file_name().to_str().is_some_and(|n| n.split_once('+').is_some_and(|(of, _)| of == id));
        if theirs && Some(file.path().as_path()) != keep {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// A file that has arrived, which only has to be put in place.
pub struct Arrived {
    app: StoreApp,
    part: PathBuf,
}

/// Can be dropped at any time, and picks up where it left off the next time.
pub async fn download(cloud: &Cloud, id: &str, progress: impl Fn(f32)) -> Outcome<Arrived> {
    let listing = listed(cloud).await?.into_iter().find(|l| l.id == id).ok_or("The store doesn't have this app any more.")?;
    let file = listing.file().cloned().ok_or("This app isn't made for this kind of computer.")?;
    let service = service(listing.download.service.clone())?;
    if listing.download.program.as_deref().is_some_and(|p| !StoreApp::valid_program(p)) {
        return Err("The store has a mistake in this app's listing.".to_owned());
    }
    let part = part(id, &file.sha256);
    fs::create_dir_all(PARTS).map_err(|e| e.to_string())?;
    discard(id, Some(&part));
    fetch(cloud.http(), &file, &part, |done| progress(done * DOWNLOADING)).await?;
    let Release { version, publisher, window, mime, program, .. } = listing.download;
    let (id, name, icon) = (listing.id, listing.name, listing.icon);
    Ok(Arrived { app: StoreApp { id, name, version, sha256: file.sha256, publisher, icon, window, mime, service, program }, part })
}

async fn fetch(http: &Http, file: &File, part: &Path, progress: impl Fn(f32)) -> Outcome<()> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let mut have = tokio::fs::metadata(part).await.map_or(0, |m| m.len());
    if have > file.size {
        tokio::fs::remove_file(part).await.map_err(|e| text(&e))?;
        have = 0;
    }
    if have == file.size {
        return Ok(());
    }
    let mut url = file.url.clone();
    let mut hops = 0;
    let response = loop {
        let request = Request::get(&url)
            .header(header::USER_AGENT, "innos")
            .header(header::RANGE, format!("bytes={have}-"))
            .body(Full::<Bytes>::default())
            .map_err(|e| text(&e))?;
        let response = timeout(STALLED, http.request(request))
            .await
            .map_err(|_| "The download took too long to start.")?
            .map_err(|_| "The download couldn't be reached.")?;
        if !response.status().is_redirection() {
            break response;
        }
        hops += 1;
        let next = response.headers().get(header::LOCATION).and_then(|l| l.to_str().ok());
        url = next.and_then(|next| follow(&url, next)).filter(|_| hops <= REDIRECTS).ok_or("The download led nowhere.")?;
    };
    let resumed = response.status() == StatusCode::PARTIAL_CONTENT && resumes_at(response.headers(), have);
    if !resumed && response.status() != StatusCode::OK {
        return Err(format!("The developer's site didn't have the file ({}).", response.status().as_u16()));
    }
    if !resumed {
        have = 0;
    }
    let mut options = OpenOptions::new();
    options.create(true).write(true).append(resumed).truncate(!resumed);
    let mut out = options.open(part).await.map_err(|e| text(&e))?;
    let mut body = response.into_body();
    while let Some(frame) = timeout(STALLED, body.frame()).await.map_err(|_| "The download stopped.")? {
        let Ok(data) = frame.map_err(|_| "The download was cut off.")?.into_data() else { continue };
        have += data.len() as u64;
        if have > file.size {
            drop(out);
            let _ = tokio::fs::remove_file(part).await;
            return Err(WRONG.to_owned());
        }
        out.write_all(&data).await.map_err(|e| text(&e))?;
        progress(have as f32 / file.size as f32);
    }
    out.flush().await.map_err(|e| text(&e))?;
    if have < file.size {
        return Err("The download was cut off.".to_owned());
    }
    Ok(())
}

const WRONG: &str = "The developer's site has a different file than the one the store checked. Try again later.";

fn resumes_at(headers: &hyper::HeaderMap, have: u64) -> bool {
    let range = headers.get(header::CONTENT_RANGE).and_then(|r| r.to_str().ok());
    range.and_then(|r| r.strip_prefix("bytes ")?.split_once('-')?.0.parse().ok()) == Some(have)
}

fn follow(from: &str, to: &str) -> Option<String> {
    let next = if to.starts_with('/') && !to.starts_with("//") {
        let from: Uri = from.parse().ok()?;
        format!("{}://{}{to}", from.scheme_str()?, from.authority()?)
    } else {
        to.to_owned()
    };
    let safe = allowed_url(&next) && (next.starts_with("https://") || from.starts_with("http://"));
    safe.then_some(next)
}

/// Not something to stop halfway.
pub async fn place(arrived: Arrived) -> Outcome<()> {
    let Arrived { app, part } = arrived;
    let added = Command::new(CONFINE)
        .arg("--add")
        .arg(&part)
        .arg(&app.sha256)
        .args(&app.program)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("innos-confine: {e}"))?;
    if !added.status.success() {
        let said = String::from_utf8_lossy(&added.stderr).trim().to_owned();
        let wrong = said.contains("isn't the expected program");
        let _ = fs::remove_file(&part);
        return Err(if wrong { WRONG.to_owned() } else { said });
    }
    let _ = fs::remove_file(&part);
    record(records(), &app).map_err(|e| e.to_string())
}

/// Other people's desktops read these, whatever innos's umask is.
fn record(folder: &Path, app: &StoreApp) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    fs::set_permissions(folder, fs::Permissions::from_mode(0o755))?;
    let before = StoreApp::read(folder, &app.id).ok();
    let new = folder.join(format!("{}.new", app.id));
    fs::write(&new, serde_json::to_vec(app)?)?;
    fs::set_permissions(&new, fs::Permissions::from_mode(0o644))?;
    fs::rename(new, folder.join(format!("{}.json", app.id)))?;
    if let Some(before) = before.filter(|b| b.sha256 != app.sha256) {
        clear_program(folder, &before.sha256);
    }
    Ok(())
}

pub fn remove(id: &str) -> Outcome<()> {
    let app = StoreApp::read(records(), id).map_err(|e| e.to_string())?;
    fs::remove_file(records().join(format!("{id}.json"))).map_err(|e| e.to_string())?;
    clear_program(records(), &app.sha256);
    discard(id, None);
    Ok(())
}

/// An app that's running keeps its copy until it ends.
fn clear_program(folder: &Path, sha256: &str) {
    let named = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
    if !named || StoreApp::list(folder).iter().any(|a| a.sha256 == sha256) {
        return;
    }
    if let Err(error) = fs::remove_dir_all(Path::new(PROGRAMS).join(sha256))
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(%error, sha256, "couldn't clear an app's old version");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, sha256: String) -> StoreApp {
        let text = |t: &str| t.to_owned();
        StoreApp { id: text(id), name: text("Acme"), version: text("1"), sha256, publisher: text("acme.com"), icon: None, window: None, mime: Vec::new(), service: None, program: None }
    }

    fn listing(sha256: &str, url: &str) -> Listing {
        serde_json::from_value(serde_json::json!({
            "id": "com.acme.editor", "name": "Acme", "icon": null,
            "download": { "version": "2", "publisher": "acme.com", "files": { "x86_64": { "url": url, "sha256": sha256, "size": 9 } } }
        }))
        .unwrap()
    }

    #[test]
    fn a_different_file_in_the_store_is_an_update() {
        let (old, new) = ("a".repeat(64), "b".repeat(64));
        let have = [app("com.acme.editor", old.clone()), app("com.acme.gone", old.clone())];
        let url = "https://acme.com/a";
        let found = newer(&have, &[listing(&new, url)], "x86_64");
        assert_eq!(found, [Update { id: "com.acme.editor".into(), version: "2".into() }]);
        assert!(newer(&have, &[listing(&old, url)], "x86_64").is_empty());
        assert!(newer(&have, &[listing(&new, url)], "aarch64").is_empty());
        assert!(newer(&have, &[listing("../../etc", url)], "x86_64").is_empty());
        assert!(newer(&have, &[listing(&new, "http://acme.com/a")], "x86_64").is_empty());
    }

    #[test]
    fn a_service_has_to_be_understood() {
        let listed = |powers: &[&str]| Some(serde_json::json!({ "program": "usr/bin/acmed", "powers": powers }));
        assert_eq!(service(None), Ok(None));
        assert!(service(listed(&["background", "network"])).unwrap().is_some());
        assert!(service(listed(&["background", "root"])).is_err());
        assert!(service(listed(&["network"])).is_err());
    }

    #[test]
    fn redirects_stay_on_https() {
        let from = "https://acme.com/a";
        assert_eq!(follow(from, "/b?c").as_deref(), Some("https://acme.com/b?c"));
        assert_eq!(follow(from, "https://cdn.acme.com/b").as_deref(), Some("https://cdn.acme.com/b"));
        for to in ["http://acme.com/b", "http://localhost/b", "//acme.com/b", "file:///etc/passwd"] {
            assert_eq!(follow(from, to), None, "{to}");
        }
    }

    #[test]
    fn everyone_can_read_a_record() {
        let folder = std::env::temp_dir().join(format!("innos-apps-{}", std::process::id()));
        let app = app("com.acme.editor", "a".repeat(64));
        record(&folder, &app).unwrap();
        assert_eq!(StoreApp::list(&folder), [app]);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&folder), mode(&folder.join("com.acme.editor.json"))), (0o755, 0o644));
        assert!(StoreApp::read(&folder, "../com.acme.editor").is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn a_download_picks_up_where_it_stopped() {
        use axum::{Router, http::HeaderMap, response::Redirect, routing::get};
        let app = Router::new().route("/old", get(async || Redirect::temporary("/new"))).route(
            "/new",
            get(async |headers: HeaderMap| {
                let from: usize = headers["range"].to_str().unwrap()[6..].trim_end_matches('-').parse().unwrap();
                (StatusCode::PARTIAL_CONTENT, [("content-range", format!("bytes {from}-8/9"))], &"123456789"[from..])
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let file = |size| File { url: format!("http://127.0.0.1:{}/old", listener.local_addr().unwrap().port()), sha256: String::new(), size };
        let (whole, short) = (file(9), file(5));
        tokio::spawn(async move { axum::serve(listener, app).await });
        let http = crate::cloud::http_client(None).unwrap();
        let part = std::env::temp_dir().join(format!("innos-part-{}", std::process::id()));
        fs::write(&part, "abc").unwrap();
        fetch(&http, &whole, &part, |_| {}).await.unwrap();
        assert_eq!(fs::read_to_string(&part).unwrap(), "abc456789");
        fs::remove_file(&part).unwrap();
        assert_eq!(fetch(&http, &short, &part, |_| {}).await.unwrap_err(), WRONG);
        assert!(!part.exists());
    }
}
