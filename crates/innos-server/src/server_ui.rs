use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use aws_lc_rs::digest;
use axum::{
    Router,
    body::Body,
    extract::{Path as UrlPath, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use hyper::body::Bytes;
use tokio::time::interval;

use crate::port::host_name;

use innos::{
    error::{AppError, Result},
    ship::{self, Manifest, Project, Version},
    update::{self, Channel},
};

const MAX_FILE: u64 = 32 * 1024 * 1024;
const MAX_TOTAL: u64 = 128 * 1024 * 1024;
const MAX_FILES: usize = 100;
const CHUNK: usize = 256 * 1024;
const TICK: Duration = Duration::from_secs(60);
const FRESH: Duration = Duration::from_secs(6 * 3600);
const ENTRY: &str = "boot.js";
const CDN: &str = "https://cdn.innatical.com";
const MANIFEST: &str = "manifest.json";
const SIGNATURE: &str = "manifest.json.sig";
pub const BUNDLED: &str = "/usr/local/share/innos/server-ui";

#[derive(Clone)]
struct Stored {
    file: Arc<File>,
    size: u64,
}

impl Stored {
    fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        Ok(Self { file: Arc::new(file), size })
    }

    fn body(self) -> Body {
        Body::from_stream(futures_util::stream::try_unfold(0, move |offset| {
            let Self { file, size } = self.clone();
            async move {
                if offset >= size {
                    return Ok::<_, io::Error>(None);
                }
                let chunk = tokio::task::spawn_blocking(move || {
                    let mut chunk = vec![0; (size - offset).min(CHUNK as u64) as usize];
                    file.read_exact_at(&mut chunk, offset).map(|()| chunk)
                })
                .await
                .map_err(io::Error::other)??;
                let next = offset + chunk.len() as u64;
                Ok(Some((Bytes::from(chunk), next)))
            }
        }))
    }
}

struct Bundle {
    version: Version,
    channel: Channel,
    files: HashMap<String, Stored>,
    tag: String,
}

/// Only interfaces from this server's release line (the `YY.WW` of `YY.WW.N`) speak its API.
fn on_this_line(version: &Version) -> bool {
    Version::parse(innos::VERSION).is_some_and(|server| server.core[..2] == version.core[..2])
}

fn tag(stamp: impl std::fmt::Display) -> String {
    format!("\"{stamp}\"")
}

pub struct ServerUi {
    local: bool,
    dir: PathBuf,
    data_dir: PathBuf,
    bundle: RwLock<Option<Arc<Bundle>>>,
    checked: Mutex<Option<Instant>>,
}

impl ServerUi {
    pub fn new(local: Option<&Path>, data_dir: &Path, bundled: Option<&Path>) -> Result<Arc<Self>, String> {
        let local = local
            .map(unsigned)
            .transpose()
            .map_err(|e| format!("desktop_local: {e}"))?;
        if local.is_some() {
            tracing::warn!("loading the desktop unsigned from a local build");
        }
        let dir = data_dir.join("desktop");
        let usable = |found: Result<Option<Bundle>>, what: &str| match found {
            Ok(bundle) => bundle,
            Err(error) => {
                tracing::warn!(%error, "ignoring the {what} interface");
                None
            }
        };
        let saved = usable(load(data_dir, &dir), "saved").filter(|bundle| on_this_line(&bundle.version));
        let shipped = bundled
            .and_then(|path| usable(load(data_dir, path), "bundled"))
            .map(|bundle| Bundle {
                channel: update::channel(data_dir),
                ..bundle
            });
        let pinned = local.is_some();
        let bundle = local
            .or_else(|| {
                [saved, shipped]
                    .into_iter()
                    .flatten()
                    .max_by(|a, b| a.version.cmp(&b.version))
            })
            .map(Arc::new);
        Ok(Arc::new(Self {
            local: pinned,
            dir,
            data_dir: data_dir.to_owned(),
            bundle: RwLock::new(bundle),
            checked: Mutex::default(),
        }))
    }

    fn current(&self) -> Option<Arc<Bundle>> {
        self.bundle.read().unwrap().clone()
    }

    pub fn ready(&self) -> bool {
        self.current().is_some()
    }

    pub fn local(&self) -> bool {
        self.local
    }

    /// Where the release this server serves is published, for pages loaded through the relay.
    pub fn published(&self) -> Option<String> {
        let bundle = self.current()?;
        (!self.local).then(|| format!("{}/{}", Project::ServerUi.url(), bundle.version))
    }

    pub fn serve(&self, frames: &str) -> Option<Response> {
        self.current().map(|_| page("/desktop", "'self'", frames, false))
    }

    pub fn file(&self, path: &str, seen: Option<&str>) -> Option<Response> {
        let bundle = self.current()?;
        let stored = bundle.files.get(path)?.clone();
        let tag = &bundle.tag;
        let headers = [
            (header::CONTENT_TYPE, kind(path).to_owned()),
            (header::CACHE_CONTROL, "no-cache".to_owned()),
            (header::ETAG, tag.clone()),
        ];
        if seen.is_some_and(|seen| seen.split(',').any(|t| t.trim() == tag)) {
            return Some((StatusCode::NOT_MODIFIED, headers).into_response());
        }
        let length = [(header::CONTENT_LENGTH, stored.size)];
        Some((headers, length, stored.body()).into_response())
    }

    pub async fn keep_fresh(self: Arc<Self>) {
        if self.local {
            return;
        }
        let mut every = interval(TICK);
        loop {
            every.tick().await;
            let wait = if self.ready() { FRESH } else { TICK };
            let due = self
                .checked
                .lock()
                .unwrap()
                .is_none_or(|at| at.elapsed() + TICK / 2 >= wait);
            if !due {
                continue;
            }
            *self.checked.lock().unwrap() = Some(Instant::now());
            if let Err(error) = self.refresh().await {
                tracing::warn!(%error, "fetching the desktop");
            }
        }
    }

    async fn refresh(&self) -> Result<()> {
        let channel = update::channel(&self.data_dir);
        let current = self.current();
        let following = current
            .as_ref()
            .filter(|bundle| bundle.channel == channel)
            .map(|bundle| bundle.version.to_string());
        let held = current.as_ref().map(|bundle| bundle.version.to_string());
        let (data_dir, dir) = (self.data_dir.clone(), self.dir.clone());
        let found = ship::blocking(move || {
            let updater = Project::ServerUi
                .updater(ship::channel_name(channel), Some(&data_dir))?
                .accept(|release| release.parsed_version().is_ok_and(|version| on_this_line(&version)))
                .current(following.as_deref());
            let pointer = updater.pointer().map_err(|e| e.to_string())?;
            let revoked = held
                .as_deref()
                .and_then(Version::parse)
                .is_some_and(|held| pointer.is_revoked(&held));
            let Some(release) = updater.newest().map_err(|e| e.to_string())? else {
                return Ok((revoked, None));
            };
            let signed = updater.signed(&release.version).map_err(|e| e.to_string())?;
            check_manifest(&signed.manifest)?;
            let mut files = HashMap::new();
            let mut total = 0;
            for name in signed.manifest.files.keys() {
                let data = ship::fetch(&updater, &signed.manifest, name, MAX_FILE)?;
                total += data.len() as u64;
                if total > MAX_TOTAL {
                    return Err("the desktop is too large".into());
                }
                files.insert(name.clone(), Bytes::from(data));
            }
            save(&dir, &signed.bytes, &signed.signature, &files, channel).map_err(|e| e.to_string())?;
            let bundle = load(&data_dir, &dir).map_err(|e| e.to_string())?;
            Ok((revoked, bundle))
        })
        .await
        .map_err(AppError::Innatical)?;
        let (revoked, fetched) = found;
        if revoked {
            tracing::warn!("the saved desktop was withdrawn");
            *self.bundle.write().unwrap() = None;
        }
        if let Some(bundle) = fetched {
            tracing::info!(version = %bundle.version, ?channel, "desktop updated");
            *self.bundle.write().unwrap() = Some(Arc::new(bundle));
        }
        Ok(())
    }
}

pub fn routes(ui: Arc<ServerUi>) -> Router {
    Router::new()
        .route("/", get(home))
        .route("/welcome", get(welcome))
        .route("/desktop/{*file}", get(file))
        .with_state(ui)
        .merge(crate::web_app::routes())
}

async fn home(State(ui): State<Arc<ServerUi>>, headers: HeaderMap) -> Response {
    let frames = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(host_name)
        .map_or("'none'".to_owned(), |host| format!("https://{host}:*"));
    ui.serve(&frames).unwrap_or_else(waiting)
}

async fn welcome(State(ui): State<Arc<ServerUi>>) -> Response {
    ui.serve("'none'").unwrap_or_else(waiting)
}

async fn file(
    State(ui): State<Arc<ServerUi>>,
    UrlPath(file): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    let seen = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok());
    ui.file(&file, seen)
        .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}

fn waiting() -> Response {
    let html = "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
        <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
        <meta http-equiv=\"refresh\" content=\"15\">\ntitle>/title>\n\
        </head>\n<body>\n<h1>Almost ready</h1>\n\
        <p>This server is still downloading its interface. This page reloads on its own once it's done.</p>\n\
        </body>\n</html>\n";
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    (StatusCode::SERVICE_UNAVAILABLE, headers, html).into_response()
}

const CANVAS: &str = "html, body { margin: 0; height: 100%; overflow: hidden; background: #0b0d12; } \
    canvas { display: block; width: 100%; height: 100%; outline: none; user-select: none; touch-action: none; } \
    #loading { position: fixed; inset: 0; z-index: 1; display: grid; place-items: center; background: #0b0d12; \
      color: #e6e8ee; font: 15px system-ui, sans-serif; transition: opacity .2s; } \
    #loading.done { opacity: 0; pointer-events: none; } \
    #loading i { width: 28px; height: 28px; border-radius: 50%; border: 3px solid #ffffff22; \
      border-top-color: #e6e8ee; animation: spin .8s linear infinite; } \
    #loading p { display: none; margin: 0; padding: 24px; text-align: center; } \
    #loading.failed i { display: none; } #loading.failed p { display: block; } \
    @keyframes spin { to { transform: rotate(360deg); } } \
    @media (prefers-reduced-motion: reduce) { #loading i { animation-duration: 3s; } }";

fn ui_page(title: &str, base: &str, sources: &str, frames: &str, direct: bool) -> Response {
    let direct = if direct {
        format!("<script src=\"{}\"></script>\n", crate::direct::SCRIPT)
    } else {
        String::new()
    };
    let app = crate::web_app::head();
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="color-scheme" content="light dark">
<title>{title}</title>
{app}
<style>{CANVAS}</style>
{direct}<script type="module" src="{base}/{ENTRY}"></script>
</head>
<body><div id="loading" role="status" aria-label="Loading"><i></i><p>innaticalOS couldn't start. Reload the page to try again.</p></div></body>
</html>
"#
    );
    let connect = if sources.starts_with("'self'") {
        sources.to_owned()
    } else {
        format!("'self' {sources}")
    };
    let policy = format!(
        "default-src 'none'; script-src {sources} 'wasm-unsafe-eval'; style-src 'unsafe-inline'; \
         img-src 'self' data: blob:; media-src 'self' blob:; connect-src {connect}; worker-src {sources} blob:; \
         frame-src {frames}; manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    );
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8".to_owned()),
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::CACHE_CONTROL, "no-store".to_owned()),
        (header::REFERRER_POLICY, "no-referrer".to_owned()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (header::X_FRAME_OPTIONS, "DENY".to_owned()),
        (
            header::HeaderName::from_static("cross-origin-opener-policy"),
            "same-origin".to_owned(),
        ),
        (
            header::HeaderName::from_static("cross-origin-embedder-policy"),
            "require-corp".to_owned(),
        ),
    ];
    (headers, html).into_response()
}

pub fn page(base: &str, sources: &str, frames: &str, direct: bool) -> Response {
    let title = format!("{} - innaticalOS", crate::dav::escape(&crate::cluster::host_name()));
    ui_page(&title, base, &format!("{sources} {CDN}"), frames, direct)
}

fn check_manifest(manifest: &Manifest) -> Result<(), String> {
    if manifest.name != Project::ServerUi.name() {
        return Err(format!("the desktop manifest is for {}", manifest.name));
    }
    if manifest.is_private() || manifest.files.len() > MAX_FILES || !manifest.files.contains_key(ENTRY) {
        return Err("the desktop manifest isn't a usable desktop".into());
    }
    Ok(())
}

fn check(name: &str, hash: &str, mut data: impl Read) -> Result<()> {
    let mut digest = digest::Context::new(&digest::SHA256);
    let mut buffer = vec![0; CHUNK];
    loop {
        match data.read(&mut buffer)? {
            0 => break,
            read => digest.update(&buffer[..read]),
        }
    }
    let actual = digest.finish();
    let actual: String = actual.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    if actual.eq_ignore_ascii_case(hash) {
        Ok(())
    } else {
        Err(AppError::Innatical(format!("desktop file {name} changed")))
    }
}

fn unsigned(dir: &Path) -> Result<Bundle> {
    let mut files = HashMap::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && let Some(name) = entry.file_name().to_str()
        {
            files.insert(name.to_owned(), Stored::open(&entry.path())?);
        }
    }
    if !files.contains_key(ENTRY) {
        return Err(AppError::Innatical(format!(
            "{} has no {ENTRY}",
            dir.display()
        )));
    }
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    Ok(Bundle {
        version: Version::parse("0.0.0-local").expect("a valid version"),
        channel: Channel::Dev,
        files,
        tag: tag(started),
    })
}

/// A saved or bundled copy: the release's signed manifest beside its files.
fn load(data_dir: &Path, dir: &Path) -> Result<Option<Bundle>> {
    let raw = match fs::read(dir.join(MANIFEST)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let signature = fs::read(dir.join(SIGNATURE))?;
    let updater = Project::ServerUi
        .updater("stable", Some(data_dir))
        .map_err(AppError::Innatical)?;
    if !updater.trusted(&raw, &signature) {
        return Err(AppError::Innatical("desktop manifest: bad signature".into()));
    }
    let manifest = Manifest::parse(&raw).map_err(AppError::Innatical)?;
    check_manifest(&manifest).map_err(AppError::Innatical)?;
    let mut files = HashMap::new();
    for (name, file) in &manifest.files {
        let stored = Stored::open(&dir.join("files").join(name))?;
        check(name, &file.sha256, &*stored.file)?;
        files.insert(name.clone(), stored);
    }
    let channel = match fs::read_to_string(dir.join("channel")).as_deref() {
        Ok("beta") => Channel::Beta,
        Ok("dev") => Channel::Dev,
        _ => Channel::Ga,
    };
    let version = manifest.parsed_version().map_err(AppError::Innatical)?;
    Ok(Some(Bundle {
        tag: tag(&version),
        version,
        channel,
        files,
    }))
}

fn save(
    dir: &Path,
    raw: &[u8],
    signature: &[u8],
    files: &HashMap<String, Bytes>,
    channel: Channel,
) -> Result<()> {
    let fresh = dir.with_extension("new");
    let old = dir.with_extension("old");
    for path in [&fresh, &old] {
        match fs::remove_dir_all(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    fs::create_dir_all(fresh.join("files"))?;
    for (name, data) in files {
        fs::write(fresh.join("files").join(name), data)?;
    }
    fs::write(fresh.join("channel"), channel.segment())?;
    fs::write(fresh.join(SIGNATURE), signature)?;
    fs::write(fresh.join(MANIFEST), raw)?;
    match fs::rename(dir, &old) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    fs::rename(&fresh, dir)?;
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

fn kind(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "json" => "application/json",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn hash(data: &[u8]) -> String {
        let digest = digest::digest(&digest::SHA256, data);
        digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn manifest(name: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let files: BTreeMap<_, _> = files
            .iter()
            .map(|(n, d)| (*n, serde_json::json!({ "sha256": hash(d), "size": d.len() })))
            .collect();
        serde_json::to_vec(&serde_json::json!({ "schema": 1, "name": name, "version": "26.50.1", "files": files })).unwrap()
    }

    #[test]
    fn refuses_unsigned_copies() {
        let root = std::env::temp_dir().join(format!("innos-server-ui-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let raw = manifest("innos-server-ui", &[(ENTRY, b"js")]);
        let files: HashMap<_, _> = [(ENTRY.to_owned(), Bytes::from("js"))].into();
        let target = root.join("desktop");
        save(&target, &raw, &[0; 3309], &files, Channel::Dev).unwrap();
        assert!(load(&root, &target).is_err());
        assert!(load(&root, &root.join("missing")).unwrap().is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn serves_files_whole_after_they_are_replaced() {
        let root = std::env::temp_dir().join(format!("innos-server-ui-body-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let data: Vec<u8> = (0..CHUNK * 2 + 7).map(|i| i as u8).collect();
        fs::write(root.join(ENTRY), &data).unwrap();
        let bundle = unsigned(&root).unwrap();
        fs::remove_dir_all(&root).unwrap();
        let stored = bundle.files[ENTRY].clone();
        assert_eq!(stored.size, data.len() as u64);
        let sent = axum::body::to_bytes(stored.body(), usize::MAX).await.unwrap();
        assert!(sent == data);
    }

    #[test]
    fn checks_what_a_manifest_holds() {
        let good = Manifest::parse(&manifest("innos-server-ui", &[(ENTRY, b"js")])).unwrap();
        assert!(check_manifest(&good).is_ok());
        let other = Manifest::parse(&manifest("innos-desktop-ui", &[(ENTRY, b"js")])).unwrap();
        assert!(check_manifest(&other).is_err());
        let empty = Manifest::parse(&manifest("innos-server-ui", &[("x.js", b"js")])).unwrap();
        assert!(check_manifest(&empty).is_err());
        assert!(check("boot.js", &hash(b"js"), &b"js"[..]).is_ok());
        assert!(check("boot.js", &hash(b"js"), &b"jz"[..]).is_err());
    }
}
