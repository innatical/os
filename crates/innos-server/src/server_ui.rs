use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use aws_lc_rs::{
    digest,
    signature::{ML_DSA_65, UnparsedPublicKey},
};
use axum::{
    Router,
    extract::{Path as UrlPath, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use http_body_util::{BodyExt, Limited};
use hyper::{Uri, body::Bytes};
use serde::Deserialize;
use tokio::time::{interval, timeout};

use crate::port::host_name;

use innos::{
    cloud::{Http, allowed_url, http_client},
    error::{AppError, Result},
    revoke::Revocations,
    store::{Mode, Store},
    update::{self, Channel},
};

const CONTEXT: &[u8] = b"innatical desktop\n";
const MAX_MANIFEST: usize = 256 * 1024;
const MAX_SIGNATURE: usize = 8 * 1024;
const MAX_FILE: usize = 32 * 1024 * 1024;
const MAX_TOTAL: usize = 128 * 1024 * 1024;
const MAX_FILES: usize = 1000;
const TIMEOUT: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_secs(60);
const FRESH: Duration = Duration::from_secs(6 * 3600);
const ENTRY: &str = "boot.js";
const CDN: &str = "https://cdn.os.innatical.com";
pub const BUNDLED: &str = "/usr/local/share/innos/server-ui";

#[derive(Deserialize)]
struct Build {
    base: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    built: u64,
    files: BTreeMap<String, String>,
}

struct Bundle {
    built: u64,
    channel: Channel,
    files: HashMap<String, Bytes>,
    tag: String,
}

fn tag(stamp: impl std::fmt::Display) -> String {
    format!("\"{stamp}\"")
}

pub struct ServerUi {
    url: String,
    local: bool,
    dir: PathBuf,
    revocations: Arc<Revocations>,
    data_dir: PathBuf,
    http: Http,
    store: Store,
    bundle: RwLock<Option<Arc<Bundle>>>,
    checked: Mutex<Option<Instant>>,
}

impl ServerUi {
    pub fn new(
        url: &str,
        local: Option<&Path>,
        extra_ca: Option<&[u8]>,
        store: Store,
        data_dir: &Path,
        bundled: Option<&Path>,
        revocations: Arc<Revocations>,
    ) -> Result<Arc<Self>, String> {
        let url = url.trim_end_matches('/').to_owned();
        if !allowed_url(&url) {
            return Err(format!("desktop_url: {url} must use https"));
        }
        let local = local
            .map(unsigned)
            .transpose()
            .map_err(|e| format!("desktop_local: {e}"))?;
        if local.is_some() {
            tracing::warn!("loading the desktop unsigned from a local build");
        }
        let dir = data_dir.join("desktop");
        let withdrawn = |bundle: &Bundle| {
            revocations
                .known()
                .is_some_and(|revoked| revoked.desktop(bundle.built))
        };
        let usable = |found: Result<Option<Bundle>>, what: &str| match found {
            Ok(bundle) => bundle.filter(|bundle| !withdrawn(bundle)),
            Err(error) => {
                tracing::warn!(%error, "ignoring the {what} interface");
                None
            }
        };
        let saved = usable(load(&revocations.primary(), &dir), "saved");
        let shipped = bundled
            .and_then(|path| usable(load(&revocations.primary(), path), "bundled"))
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
                    .max_by_key(|bundle| bundle.built)
            })
            .map(Arc::new);
        Ok(Arc::new(Self {
            url,
            local: pinned,
            dir,
            revocations,
            data_dir: data_dir.to_owned(),
            http: http_client(extra_ca)?,
            store,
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

    pub fn shell(&self, frames: &str) -> Option<Response> {
        self.current().map(|_| page("/desktop", "'self'", frames))
    }

    pub fn file(&self, path: &str, seen: Option<&str>) -> Option<Response> {
        let bundle = self.current()?;
        let data = bundle.files.get(path)?.clone();
        let cache = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        let tag = &bundle.tag;
        let headers = [
            (header::CONTENT_TYPE, kind(path).to_owned()),
            (header::CACHE_CONTROL, cache.to_owned()),
            (header::ETAG, tag.clone()),
        ];
        if seen.is_some_and(|seen| seen.split(',').any(|t| t.trim() == tag)) {
            return Some((StatusCode::NOT_MODIFIED, headers).into_response());
        }
        Some((headers, data).into_response())
    }

    pub async fn keep_fresh(self: Arc<Self>) {
        if self.local {
            return;
        }
        let mut every = interval(TICK);
        loop {
            every.tick().await;
            let wait = if self.ready() && self.url.starts_with("https://") {
                FRESH
            } else {
                TICK
            };
            let due = self
                .checked
                .lock()
                .unwrap()
                .is_none_or(|at| at.elapsed() + TICK / 2 >= wait);
            if !due || !matches!(self.store.mode().await, Ok(Mode::Local | Mode::Setup)) {
                continue;
            }
            *self.checked.lock().unwrap() = Some(Instant::now());
            if let Err(error) = self.refresh().await {
                tracing::warn!(%error, "fetching the desktop");
            }
        }
    }

    async fn refresh(&self) -> Result<()> {
        let revoked = self
            .revocations
            .fresh()
            .await
            .map_err(AppError::Innatical)?;
        if self
            .current()
            .is_some_and(|bundle| revoked.desktop(bundle.built))
        {
            tracing::warn!("the saved desktop was withdrawn");
            *self.bundle.write().unwrap() = None;
        }
        let channel = update::channel(&self.data_dir);
        let base = self.base(channel).await?;
        let raw = self.fetch(&base, "manifest.json", MAX_MANIFEST).await?;
        let signature = self.fetch(&base, "manifest.sig", MAX_SIGNATURE).await?;
        let manifest = open(&self.revocations.primary(), &raw, &signature)?;
        if revoked.desktop(manifest.built) {
            return Err(AppError::Innatical(
                "the published desktop was withdrawn".into(),
            ));
        }
        if self
            .current()
            .is_some_and(|b| b.channel == channel && b.built >= manifest.built)
        {
            return Ok(());
        }
        let mut files = HashMap::new();
        let mut total = 0;
        for (name, hash) in &manifest.files {
            let data = self.fetch(&base, name, MAX_FILE).await?;
            total += data.len();
            if total > MAX_TOTAL {
                return Err(AppError::Innatical("desktop is too large".into()));
            }
            check(name, hash, &data)?;
            files.insert(name.clone(), data);
        }
        let dir = self.dir.clone();
        let (raw_copy, signature_copy, saved) = (raw.clone(), signature.clone(), files.clone());
        tokio::task::spawn_blocking(move || {
            save(&dir, &raw_copy, &signature_copy, &saved, channel)
        })
        .await
        .map_err(AppError::internal)??;
        let built = manifest.built;
        *self.bundle.write().unwrap() = Some(Arc::new(Bundle {
            built,
            channel,
            files,
            tag: tag(built),
        }));
        tracing::info!(built, ?channel, "desktop updated");
        Ok(())
    }

    async fn base(&self, channel: Channel) -> Result<String> {
        let url = match channel.segment() {
            "" => self.url.clone(),
            segment => format!("{}/{segment}", self.url),
        };
        let raw = self.fetch(&url, "build", MAX_MANIFEST).await?;
        let build: Build = serde_json::from_slice(&raw)
            .map_err(|e| AppError::Innatical(format!("desktop build: {e}")))?;
        let base = build.base.trim_end_matches('/').to_owned();
        if !allowed_url(&base) {
            return Err(AppError::Innatical(format!(
                "desktop build: {base} must use https"
            )));
        }
        Ok(base)
    }

    async fn fetch(&self, base: &str, name: &str, limit: usize) -> Result<Bytes> {
        let failed = |e: &dyn std::fmt::Display| AppError::Innatical(format!("{name}: {e}"));
        let uri: Uri = format!("{base}/{name}").parse().map_err(|e| failed(&e))?;
        let fetch = async {
            let response = self.http.get(uri).await.map_err(|e| failed(&e))?;
            if response.status() != StatusCode::OK {
                return Err(failed(&response.status()));
            }
            Limited::new(response.into_body(), limit)
                .collect()
                .await
                .map(|body| body.to_bytes())
                .map_err(|e| failed(&e))
        };
        timeout(TIMEOUT, fetch).await.map_err(|e| failed(&e))?
    }
}

pub fn routes(ui: Arc<ServerUi>) -> Router {
    Router::new()
        .route("/", get(home))
        .route("/welcome", get(welcome))
        .route("/desktop/{*file}", get(file))
        .with_state(ui)
}

async fn home(State(ui): State<Arc<ServerUi>>, headers: HeaderMap) -> Response {
    let frames = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(host_name)
        .map_or("'none'".to_owned(), |host| format!("https://{host}:*"));
    ui.shell(&frames).unwrap_or_else(waiting)
}

async fn welcome(State(ui): State<Arc<ServerUi>>) -> Response {
    ui.shell("'none'").unwrap_or_else(waiting)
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
        <meta http-equiv=\"refresh\" content=\"15\">\n<title>innatical</title>\n\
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

fn shell_page(title: &str, base: &str, sources: &str, frames: &str) -> Response {
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>{title}</title>
<style>{CANVAS}</style>
<script type="module" src="{base}/{ENTRY}"></script>
</head>
<body><div id="loading" role="status" aria-label="Loading"><i></i><p>innatical couldn't start. Reload the page to try again.</p></div></body>
</html>
"#
    );
    let connect = if sources == "'self'" {
        "'self'".to_owned()
    } else {
        format!("'self' {sources}")
    };
    let policy = format!(
        "default-src 'none'; script-src {sources} 'wasm-unsafe-eval'; style-src 'unsafe-inline'; \
         img-src 'self' data: blob:; media-src 'self' blob:; connect-src {connect}; worker-src {sources} blob:; \
         frame-src {frames}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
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

pub fn page(base: &str, sources: &str, frames: &str) -> Response {
    let title = format!("{} - innaticalOS", crate::dav::escape(&crate::cluster::host_name()));
    shell_page(&title, base, &format!("{sources} {CDN}"), frames)
}

pub fn cloud_base(origin: &str, channel: Channel) -> String {
    match channel.segment() {
        "" => format!("{origin}/desktop"),
        segment => format!("{origin}/desktop/{segment}"),
    }
}

fn open(key: &[u8], raw: &[u8], signature: &[u8]) -> Result<Manifest> {
    let invalid = |why: &str| AppError::Innatical(format!("desktop manifest: {why}"));
    let mut message = CONTEXT.to_vec();
    message.extend_from_slice(raw);
    UnparsedPublicKey::new(&ML_DSA_65, key)
        .verify(&message, signature)
        .map_err(|_| invalid("bad signature"))?;
    let manifest: Manifest = serde_json::from_slice(raw).map_err(|e| invalid(&e.to_string()))?;
    if manifest.files.len() > MAX_FILES {
        return Err(invalid("too many files"));
    }
    if !manifest.files.contains_key(ENTRY) {
        return Err(invalid("missing the entry files"));
    }
    for (name, hash) in &manifest.files {
        let hex = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
        if !safe(name) || !hex {
            return Err(invalid(name));
        }
    }
    Ok(manifest)
}

fn safe(name: &str) -> bool {
    name.len() <= 200
        && name.split('/').count() <= 2
        && name.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

fn check(name: &str, hash: &str, data: &[u8]) -> Result<()> {
    let actual = digest::digest(&digest::SHA256, data);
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
            files.insert(name.to_owned(), Bytes::from(fs::read(entry.path())?));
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
        built: u64::MAX,
        channel: Channel::Dev,
        files,
        tag: tag(started),
    })
}

fn load(key: &[u8], dir: &Path) -> Result<Option<Bundle>> {
    let raw = match fs::read(dir.join("manifest.json")) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let signature = fs::read(dir.join("manifest.sig"))?;
    let manifest = open(key, &raw, &signature)?;
    let mut files = HashMap::new();
    for (name, hash) in manifest.files {
        let data = fs::read(dir.join("files").join(&name))?;
        check(&name, &hash, &data)?;
        files.insert(name, Bytes::from(data));
    }
    let channel = match fs::read_to_string(dir.join("channel")).as_deref() {
        Ok("beta") => Channel::Beta,
        Ok("dev") => Channel::Dev,
        _ => Channel::Ga,
    };
    Ok(Some(Bundle {
        built: manifest.built,
        channel,
        files,
        tag: tag(manifest.built),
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
    for (name, data) in files {
        let path = fresh.join("files").join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, data)?;
    }
    fs::write(fresh.join("channel"), channel.segment())?;
    fs::write(fresh.join("manifest.sig"), signature)?;
    fs::write(fresh.join("manifest.json"), raw)?;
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
    use aws_lc_rs::signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair};

    use super::*;

    fn signed(raw: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let pair = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[7; 32]).unwrap();
        let mut message = CONTEXT.to_vec();
        message.extend_from_slice(raw);
        let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
        let len = pair.sign(&message, &mut signature).unwrap();
        signature.truncate(len);
        (pair.public_key().as_ref().to_vec(), signature)
    }

    fn hash(data: &[u8]) -> String {
        let digest = digest::digest(&digest::SHA256, data);
        digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn manifest(files: &[(&str, &[u8])]) -> Vec<u8> {
        let files: BTreeMap<_, _> = files.iter().map(|(n, d)| (*n, hash(d))).collect();
        serde_json::to_vec(&serde_json::json!({ "built": 5, "files": files })).unwrap()
    }

    #[test]
    fn opens_only_signed_manifests() {
        let raw = manifest(&[(ENTRY, b"js"), ("innos-server-ui_bg.wasm", b"wasm")]);
        let (key, signature) = signed(&raw);
        assert_eq!(open(&key, &raw, &signature).unwrap().built, 5);
        let mut tampered = raw.clone();
        tampered[2] ^= 1;
        assert!(open(&key, &tampered, &signature).is_err());
        let pinned = Revocations::new(None).unwrap().primary();
        assert!(open(&pinned, &raw, &signature).is_err());
    }

    #[test]
    fn refuses_unsafe_names() {
        for name in ["../x.js", "/x.js", "a/b/c.js", ".hidden", "a//b", "x y.js"] {
            let raw = manifest(&[
                (ENTRY, b"js"),
                ("innos-server-ui_bg.wasm", b"wasm"),
                (name, b"x"),
            ]);
            let (key, signature) = signed(&raw);
            assert!(open(&key, &raw, &signature).is_err(), "{name}");
        }
        assert!(safe("assets/index-Bx1_9.js"));
    }

    #[test]
    fn saves_and_loads_a_bundle() {
        let dir = std::env::temp_dir().join(format!("innos-desktop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let raw = manifest(&[
            (ENTRY, b"js"),
            ("innos-server-ui_bg.wasm", b"wasm"),
            ("assets/a.woff2", b"font"),
        ]);
        let (key, signature) = signed(&raw);
        let files: HashMap<_, _> = [
            (ENTRY, "js"),
            ("innos-server-ui_bg.wasm", "wasm"),
            ("assets/a.woff2", "font"),
        ]
        .into_iter()
        .map(|(n, d)| (n.to_owned(), Bytes::from(d)))
        .collect();
        let target = dir.join("desktop");
        save(&target, &raw, &signature, &files, Channel::Ga).unwrap();
        save(&target, &raw, &signature, &files, Channel::Dev).unwrap();
        let bundle = load(&key, &target).unwrap().unwrap();
        assert_eq!(bundle.files[ENTRY], Bytes::from("js"));
        assert_eq!(bundle.channel, Channel::Dev);
        fs::write(
            target.join("files").join("innos-server-ui_bg.wasm"),
            "changed",
        )
        .unwrap();
        assert!(load(&key, &target).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
