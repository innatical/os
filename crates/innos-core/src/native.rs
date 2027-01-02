use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use axum::http::StatusCode;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sqlx::{
    Column, Row, TypeInfo, ValueRef,
    sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow},
};
use tokio::fs;
use wasmtime::{
    Config, Engine, Store, StoreLimits, StoreLimitsBuilder,
    component::{Component, Linker, ResourceTable},
};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::{
    error::{AppError, Result},
    files::{self, Files, Kind, Replace},
    search::{Index, Item},
    store::User,
};

wasmtime::component::bindgen!({
    path: "../innos-sdk/wit",
    world: "native-app",
    imports: { default: async },
    exports: { default: async },
});

use self::innos::os::{
    daemon, files as folder, identity, locale, log, notify, schedule, search, settings, storage, ui,
};
use exports::innos::os::{app, widgets};

#[derive(RustEmbed)]
#[folder = "../../builtin"]
#[allow_missing = true]
struct Builtin;

const MANIFEST: &str = "innapp.toml";
const COMPILED: &str = ".compiled";
pub const COMPILE: &str = "compile-app";
const MAX_MEMORY: usize = 256 * 1024 * 1024;
const TICK: Duration = Duration::from_millis(100);
const CALL_TICKS: u64 = 50;
const SEARCH_TICKS: u64 = 600;
const MAX_ROWS: usize = 10_000;
pub const MAX_BUNDLE: usize = 64 * 1024 * 1024;
const MAX_UNPACKED: u64 = 128 * 1024 * 1024;
const MAX_FILES: usize = 32;
const INCOMING: &str = ".incoming-";
const PREVIOUS: &str = ".previous-";
const MAX_READ: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WidgetSpec {
    pub name: String,
    pub title: String,
    #[serde(default)]
    pub sizes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ActionSpec {
    pub title: String,
    pub route: String,
}

const MAX_ACTIONS: usize = 6;

fn valid_actions(actions: &[ActionSpec]) -> bool {
    actions.len() <= MAX_ACTIONS
        && actions.iter().all(|a| {
            !a.title.trim().is_empty() && a.title.chars().count() <= 40 && a.route.starts_with('/')
        })
}

#[derive(Clone, Debug, Deserialize)]
struct SettingSpec {
    id: String,
    default: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum IconStyle {
    Glyph,
    #[default]
    Full,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Permissions {
    files: Option<String>,
    #[serde(default)]
    search: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct Manifest {
    id: String,
    name: String,
    version: String,
    icon: Option<String>,
    #[serde(default)]
    icon_style: IconStyle,
    hue: Option<String>,
    #[serde(default = "default_component")]
    component: String,
    #[serde(default)]
    settings: Vec<SettingSpec>,
    #[serde(default)]
    widgets: Vec<WidgetSpec>,
    #[serde(default)]
    actions: Vec<ActionSpec>,
    #[serde(default)]
    permissions: Permissions,
}

impl Manifest {
    fn check(&self) -> std::result::Result<(), String> {
        if !valid_id(&self.id) {
            return Err("the app's id must be lowercase letters, numbers and hyphens".into());
        }
        if !valid_actions(&self.actions) {
            return Err(format!(
                "an app can have up to {MAX_ACTIONS} actions, each with a short title and a route starting with /"
            ));
        }
        if self
            .icon
            .as_deref()
            .is_some_and(|f| image_type(f).is_none())
        {
            return Err("icon must be a png or webp file".into());
        }
        if self.hue.as_deref().is_some_and(|h| !tint(h)) {
            return Err("hue must be a color like #f59e0b".into());
        }
        if self
            .permissions
            .files
            .as_deref()
            .is_some_and(|name| !files::valid_name(name))
        {
            return Err("permissions.files must be the name of one folder".into());
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub struct Listing {
    id: String,
    name: String,
    version: String,
    icon: Option<String>,
    icon_style: IconStyle,
    hue: Option<String>,
    widgets: Vec<WidgetSpec>,
    actions: Vec<ActionSpec>,
    builtin: bool,
}

pub struct Home {
    pub files: Files,
    pub base: String,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Viewer {
    offset: i32,
    #[serde(default)]
    hour12: bool,
}

pub struct Caller {
    pub person: User,
    pub home: Option<Home>,
    pub viewer: Option<Viewer>,
    pub search: Option<Arc<Index>>,
}

struct Folder {
    files: Files,
    name: String,
    base: String,
    ready: bool,
}

/// An app that adds to search.
pub struct Searchable {
    pub id: String,
    pub name: String,
}

struct Loaded {
    manifest: Manifest,
    icon: Option<String>,
    pre: NativeAppPre<Host>,
    db: SqlitePool,
}

pub struct Host {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    app: String,
    db: SqlitePool,
    person: Option<User>,
    viewer: Option<Viewer>,
    settings: BTreeMap<String, String>,
    folder: Option<Folder>,
    search: Option<Arc<Index>>,
}

impl WasiView for Host {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

pub struct Native {
    engine: Engine,
    linker: Linker<Host>,
    compiler: Option<PathBuf>,
    dir: PathBuf,
    data: PathBuf,
    apps: RwLock<HashMap<String, Arc<Loaded>>>,
    installing: tokio::sync::Mutex<()>,
    builtin: BTreeSet<String>,
}

fn default_component() -> String {
    "app.wasm".into()
}

fn invalid(reason: impl Into<String>) -> AppError {
    AppError::Native(reason.into())
}

fn unpack(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    use std::io::Read;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    let mut files = BTreeMap::new();
    let mut total = 0;
    let broken = |e: std::io::Error| invalid(format!("this isn't a valid .inapp file: {e}"));
    for entry in archive.entries().map_err(broken)? {
        let mut entry = entry.map_err(broken)?;
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            continue;
        }
        let path = entry.path().map_err(broken)?.to_string_lossy().into_owned();
        let name = path.trim_start_matches("./").to_owned();
        if !kind.is_file() || !plain_file(&name) || name.starts_with('.') {
            return Err(invalid(format!("{name} can't be in an app")));
        }
        let mut content = Vec::new();
        (&mut entry)
            .take(MAX_UNPACKED - total + 1)
            .read_to_end(&mut content)
            .map_err(broken)?;
        total += content.len() as u64;
        if total > MAX_UNPACKED || files.len() >= MAX_FILES {
            return Err(invalid("the app is too big"));
        }
        files.insert(name, content);
    }
    Ok(files)
}

fn image_type(name: &str) -> Option<&'static str> {
    match name.rsplit_once('.')?.1 {
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

async fn picture(folder: &Path, name: Option<&str>) -> Result<Option<String>> {
    let Some(name) = name.filter(|n| plain_file(n)) else {
        return Ok(None);
    };
    let kind = image_type(name).ok_or_else(|| failed("pictures must be png or webp"))?;
    let bytes = fs::read(folder.join(name)).await?;
    Ok(Some(format!(
        "data:{kind};base64,{}",
        STANDARD.encode(bytes)
    )))
}

fn valid_id(id: &str) -> bool {
    (1..=63).contains(&id.len())
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn plain_file(name: &str) -> bool {
    !name.is_empty() && !name.contains('/') && !name.contains("..")
}

fn failed(error: impl std::fmt::Display) -> AppError {
    AppError::Native(error.to_string())
}

fn engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config.epoch_interruption(true);
    Engine::new(&config)
}

pub fn compile(folder: &Path, name: &str) -> wasmtime::Result<()> {
    let bytes = Component::from_file(&engine()?, folder.join(name))?.serialize()?;
    let fresh = folder.join(format!("{COMPILED}.new"));
    std::fs::write(&fresh, bytes)?;
    std::fs::rename(&fresh, folder.join(COMPILED))?;
    Ok(())
}

/// Compiling leaves megabytes of heap behind, so the daemon does it in a process that ends.
fn compile_apart(program: &Path, folder: &Path, name: &str) -> wasmtime::Result<()> {
    let done = std::process::Command::new(program)
        .arg(COMPILE)
        .arg(folder)
        .arg(name)
        .stdin(std::process::Stdio::null())
        .status()?;
    wasmtime::ensure!(done.success(), "the compiler stopped with {done}");
    Ok(())
}

fn component(
    engine: &Engine,
    compiler: Option<&Path>,
    folder: &Path,
    name: &str,
) -> wasmtime::Result<Component> {
    let compiled = folder.join(COMPILED);
    // SAFETY: only innos can write here, and wasmtime refuses files from another version or configuration.
    if let Ok(component) = unsafe { Component::deserialize_file(engine, &compiled) } {
        return Ok(component);
    }
    let made = match compiler {
        Some(program) => compile_apart(program, folder, name),
        None => compile(folder, name),
    };
    match made.and_then(|()| unsafe { Component::deserialize_file(engine, &compiled) }) {
        Ok(component) => Ok(component),
        Err(error) => {
            tracing::warn!(%error, "saving a compiled app");
            Component::from_file(engine, folder.join(name))
        }
    }
}

async fn open_db(path: &Path) -> Result<SqlitePool> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _| {
            Box::pin(async move {
                let mut handle = conn.lock_handle().await?;
                // ATTACH and VACUUM INTO could reach files outside the app's own database.
                unsafe {
                    libsqlite3_sys::sqlite3_limit(
                        handle.as_raw_handle().as_ptr(),
                        libsqlite3_sys::SQLITE_LIMIT_ATTACHED,
                        0,
                    );
                }
                Ok(())
            })
        })
        .connect_with(options)
        .await?;
    Ok(pool)
}

impl Native {
    pub fn new(dir: PathBuf, data: PathBuf) -> Result<Self> {
        let engine = engine().map_err(failed)?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker).map_err(failed)?;
        NativeApp::add_to_linker::<_, wasmtime::component::HasSelf<_>>(&mut linker, |h| h)
            .map_err(failed)?;
        let ticker = engine.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(TICK);
                ticker.increment_epoch();
            }
        });
        Ok(Self {
            engine,
            linker,
            compiler: None,
            dir,
            data,
            apps: RwLock::default(),
            installing: tokio::sync::Mutex::default(),
            builtin: Builtin::iter()
                .filter_map(|path| Some(path.split_once('/')?.0.to_owned()))
                .collect(),
        })
    }

    pub fn compile_with(mut self, program: PathBuf) -> Self {
        self.compiler = Some(program);
        self
    }

    pub async fn load_all(&self) {
        let Ok(mut entries) = fs::read_dir(&self.dir).await else {
            return;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(INCOMING) {
                let _ = fs::remove_dir_all(entry.path()).await;
            } else if let Some(id) = name.strip_prefix(PREVIOUS) {
                let live = self.dir.join(id);
                if valid_id(id) && !fs::try_exists(&live).await.unwrap_or(true) {
                    let _ = fs::rename(entry.path(), live).await;
                } else {
                    let _ = fs::remove_dir_all(entry.path()).await;
                }
            }
        }
        let Ok(mut entries) = fs::read_dir(&self.dir).await else {
            return;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let id = entry.file_name().to_string_lossy().into_owned();
            if !valid_id(&id) {
                continue;
            }
            if let Err(error) = self.load(&id).await {
                tracing::warn!(app = id, %error, "loading a native app");
            }
        }
    }

    async fn load(&self, id: &str) -> Result<()> {
        let folder = self.dir.join(id);
        let text = fs::read_to_string(folder.join(MANIFEST)).await?;
        let manifest: Manifest = toml::from_str(&text).map_err(failed)?;
        if manifest.id != id || !plain_file(&manifest.component) {
            return Err(failed(
                "the manifest's id or component doesn't match its folder",
            ));
        }
        manifest.check().map_err(failed)?;
        let icon = picture(&folder, manifest.icon.as_deref()).await?;
        let engine = self.engine.clone();
        let name = manifest.component.clone();
        let compiler = self.compiler.clone();
        let component = tokio::task::spawn_blocking(move || {
            component(&engine, compiler.as_deref(), &folder, &name)
        })
        .await
        .map_err(AppError::internal)?
        .map_err(failed)?;
        let pre = self.linker.instantiate_pre(&component).map_err(failed)?;
        let pre = NativeAppPre::new(pre).map_err(failed)?;
        let data = self.data.join(id);
        fs::create_dir_all(&data).await?;
        let db = open_db(&data.join("app.db")).await?;
        let loaded = Arc::new(Loaded {
            manifest,
            icon,
            pre,
            db,
        });
        let version_file = data.join("version");
        let previous = fs::read_to_string(&version_file).await.ok();
        if previous.as_deref() != Some(loaded.manifest.version.as_str()) {
            let (mut store, bindings) = self.instance(&loaded, None).await?;
            bindings
                .innos_os_app()
                .call_upgrade(&mut store, previous.as_deref())
                .await
                .map_err(failed)?
                .map_err(failed)?;
            fs::write(&version_file, &loaded.manifest.version).await?;
        }
        self.apps.write().unwrap().insert(id.to_owned(), loaded);
        Ok(())
    }

    pub async fn install(&self, bytes: Vec<u8>) -> Result<Listing> {
        let _guard = self.installing.lock().await;
        let files = tokio::task::spawn_blocking(move || unpack(&bytes))
            .await
            .map_err(AppError::internal)??;
        self.put(files).await
    }

    pub async fn install_builtin(&self) {
        let _guard = self.installing.lock().await;
        for id in &self.builtin {
            let prefix = format!("{id}/");
            let files: BTreeMap<String, Vec<u8>> = Builtin::iter()
                .filter_map(|path| {
                    let name = path.strip_prefix(&prefix)?.to_owned();
                    Some((name, Builtin::get(&path)?.data.into_owned()))
                })
                .collect();
            let loaded = self.apps.read().unwrap().contains_key(id);
            let mut same = loaded;
            for (name, bytes) in &files {
                if !same {
                    break;
                }
                same = fs::read(self.dir.join(id).join(name))
                    .await
                    .is_ok_and(|on_disk| &on_disk == bytes);
            }
            if same {
                continue;
            }
            if let Err(error) = self.put(files).await {
                tracing::warn!(app = id, %error, "installing a built-in app");
            }
        }
    }

    async fn put(&self, files: BTreeMap<String, Vec<u8>>) -> Result<Listing> {
        let text = files
            .get(MANIFEST)
            .and_then(|m| std::str::from_utf8(m).ok())
            .ok_or_else(|| invalid("the app has no innapp.toml"))?;
        let manifest: Manifest =
            toml::from_str(text).map_err(|e| invalid(format!("innapp.toml: {e}")))?;
        manifest.check().map_err(invalid)?;
        if !files.contains_key(&manifest.component) {
            return Err(invalid(format!("the app has no {}", manifest.component)));
        }
        fs::create_dir_all(&self.dir).await?;
        let id = manifest.id.clone();
        let incoming = self.dir.join(format!("{INCOMING}{}", uuid::Uuid::new_v4()));
        fs::create_dir(&incoming).await?;
        for (name, content) in &files {
            fs::write(incoming.join(name), content).await?;
        }
        let live = self.dir.join(&id);
        let previous = self.dir.join(format!("{PREVIOUS}{id}"));
        if fs::try_exists(&previous).await? {
            fs::remove_dir_all(&previous).await?;
        }
        let replacing = fs::try_exists(&live).await?;
        if replacing {
            fs::rename(&live, &previous).await?;
        }
        fs::rename(&incoming, &live).await?;
        if let Err(error) = self.load(&id).await {
            fs::remove_dir_all(&live).await?;
            if replacing {
                fs::rename(&previous, &live).await?;
                if let Err(error) = self.load(&id).await {
                    tracing::warn!(app = id, %error, "going back to the app's previous version");
                }
            }
            return Err(error);
        }
        if replacing {
            fs::remove_dir_all(&previous).await?;
        }
        self.list()
            .into_iter()
            .find(|app| app.id == id)
            .ok_or_else(|| AppError::internal("the app didn't load"))
    }

    pub async fn uninstall(&self, id: &str, delete_data: bool) -> Result<()> {
        let _guard = self.installing.lock().await;
        if self.builtin.contains(id) {
            return Err(AppError::Api(StatusCode::CONFLICT, "builtin_app"));
        }
        let removed = self.apps.write().unwrap().remove(id);
        let removed = removed.ok_or(AppError::Api(StatusCode::NOT_FOUND, "app_not_found"))?;
        removed.db.close().await;
        fs::remove_dir_all(self.dir.join(id)).await?;
        let data = self.data.join(id);
        if delete_data && fs::try_exists(&data).await? {
            fs::remove_dir_all(data).await?;
        }
        Ok(())
    }

    pub fn list(&self) -> Vec<Listing> {
        let mut list: Vec<_> = self
            .apps
            .read()
            .unwrap()
            .values()
            .map(|app| Listing {
                id: app.manifest.id.clone(),
                name: app.manifest.name.clone(),
                version: app.manifest.version.clone(),
                icon: app.icon.clone(),
                icon_style: app.manifest.icon_style,
                hue: app.manifest.hue.clone(),
                widgets: app.manifest.widgets.clone(),
                actions: app.manifest.actions.clone(),
                builtin: self.builtin.contains(&app.manifest.id),
            })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    fn get(&self, id: &str) -> Result<Arc<Loaded>> {
        self.apps
            .read()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "app_not_found"))
    }

    async fn instance(
        &self,
        loaded: &Loaded,
        caller: Option<Caller>,
    ) -> Result<(Store<Host>, NativeApp)> {
        let (person, home, viewer, search) = match caller {
            Some(c) => (Some(c.person), c.home, c.viewer, c.search),
            None => (None, None, None, None),
        };
        let search = search.filter(|_| loaded.manifest.permissions.search);
        let folder = loaded
            .manifest
            .permissions
            .files
            .as_ref()
            .zip(home)
            .map(|(name, home)| Folder {
                base: [home.base.as_str(), name]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join("/"),
                files: home.files,
                name: name.clone(),
                ready: false,
            });
        let settings = loaded
            .manifest
            .settings
            .iter()
            .filter_map(|s| Some((s.id.clone(), s.default.clone()?)))
            .collect();
        let host = Host {
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new().memory_size(MAX_MEMORY).build(),
            app: loaded.manifest.id.clone(),
            db: loaded.db.clone(),
            person,
            viewer,
            settings,
            folder,
            search,
        };
        let mut store = Store::new(&self.engine, host);
        store.limiter(|host| &mut host.limits);
        store.set_epoch_deadline(CALL_TICKS);
        store.epoch_deadline_trap();
        let bindings = loaded
            .pre
            .instantiate_async(&mut store)
            .await
            .map_err(failed)?;
        Ok((store, bindings))
    }

    pub async fn view(
        &self,
        id: &str,
        caller: Caller,
        route: String,
        state: Option<String>,
        event: Option<Event>,
    ) -> Result<Json> {
        let loaded = self.get(id)?;
        let (mut store, bindings) = self.instance(&loaded, Some(caller)).await?;
        let context = app::Context { route, state };
        let app = bindings.innos_os_app();
        let screen = match event {
            None => app.call_view(&mut store, &context).await,
            Some(event) => app.call_handle(&mut store, &context, &event.into()).await,
        }
        .map_err(failed)?
        .map_err(failed)?;
        Ok(json!({
            "tree": tree(&screen.tree),
            "chrome": chrome(&screen.chrome, screen.tree.nodes.len())?,
            "state": screen.state,
            "route": screen.route,
        }))
    }

    pub fn searchable(&self) -> Vec<Searchable> {
        let apps = self.apps.read().unwrap();
        let mut found: Vec<_> = apps
            .values()
            .filter(|app| app.manifest.permissions.search)
            .map(|app| Searchable { id: app.manifest.id.clone(), name: app.manifest.name.clone() })
            .collect();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        found
    }

    /// Has an app catch up on what it adds to the caller's search.
    pub async fn update_search(&self, id: &str, caller: Caller) -> Result<()> {
        let loaded = self.get(id)?;
        if let Some(index) = &caller.search {
            index.app_version(id, &loaded.manifest.version).await?;
        }
        let (mut store, bindings) = self.instance(&loaded, Some(caller)).await?;
        store.set_epoch_deadline(SEARCH_TICKS);
        // Opening search shouldn't leave an empty folder in the home of someone who never used the app.
        if let Some(folder) = &mut store.data_mut().folder {
            folder.ready = true;
        }
        bindings
            .innos_os_events()
            .call_on_search(&mut store)
            .await
            .map_err(failed)?
            .map_err(failed)
    }

    pub async fn widget(&self, id: &str, caller: Caller, name: &str, size: &str) -> Result<Json> {
        let loaded = self.get(id)?;
        if !loaded.manifest.widgets.iter().any(|w| w.name == name) {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "widget_not_found"));
        }
        let size = match size {
            "small" => widgets::Size::Small,
            "large" => widgets::Size::Large,
            _ => widgets::Size::Medium,
        };
        let (mut store, bindings) = self.instance(&loaded, Some(caller)).await?;
        let widget = bindings
            .innos_os_widgets()
            .call_render(&mut store, name, size)
            .await
            .map_err(failed)?
            .map_err(failed)?;
        Ok(json!({ "tree": tree(&widget.tree), "refresh_seconds": widget.refresh_seconds }))
    }

    pub async fn widget_event(
        &self,
        id: &str,
        caller: Caller,
        name: &str,
        event: Event,
    ) -> Result<Json> {
        let loaded = self.get(id)?;
        let (mut store, bindings) = self.instance(&loaded, Some(caller)).await?;
        let route = bindings
            .innos_os_widgets()
            .call_handle(&mut store, name, &event.into())
            .await
            .map_err(failed)?
            .map_err(failed)?;
        Ok(json!({ "route": route }))
    }
}

#[derive(Deserialize)]
pub struct Event {
    action: String,
    #[serde(default)]
    values: BTreeMap<String, String>,
}

impl From<Event> for ui::Event {
    fn from(event: Event) -> Self {
        ui::Event {
            action: event.action,
            values: event.values.into_iter().collect(),
        }
    }
}

fn tone(tone: ui::Tone) -> &'static str {
    match tone {
        ui::Tone::Normal => "normal",
        ui::Tone::Muted => "muted",
        ui::Tone::Primary => "primary",
        ui::Tone::Good => "good",
        ui::Tone::Warning => "warning",
        ui::Tone::Danger => "danger",
    }
}

fn size(size: ui::Size) -> &'static str {
    match size {
        ui::Size::Small => "small",
        ui::Size::Medium => "medium",
        ui::Size::Large => "large",
    }
}

fn field_kind(kind: &ui::FieldKind) -> Json {
    match kind {
        ui::FieldKind::Text => json!({ "type": "text" }),
        ui::FieldKind::Multiline => json!({ "type": "multiline" }),
        ui::FieldKind::Email => json!({ "type": "email" }),
        ui::FieldKind::Url => json!({ "type": "url" }),
        ui::FieldKind::Password => json!({ "type": "password" }),
        ui::FieldKind::Number((min, max)) => json!({ "type": "number", "min": min, "max": max }),
        ui::FieldKind::Switch => json!({ "type": "switch" }),
        ui::FieldKind::Choice(choices) => json!({
            "type": "choice",
            "choices": choices.iter().map(|(value, label)| json!({ "value": value, "label": label })).collect::<Vec<_>>(),
        }),
    }
}

const MAX_POINTS: usize = 240;

fn fraction(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

const MAX_MENU: usize = 12;

fn icon(icon: &Option<ui::Icon>) -> Json {
    match icon {
        Some(ui::Icon::Symbol(name)) => json!({ "symbol": name }),
        Some(ui::Icon::Image(source)) => json!({ "image": source }),
        None => Json::Null,
    }
}

fn menu(items: &[ui::MenuItem]) -> Json {
    items
        .iter()
        .take(MAX_MENU)
        .map(|item| {
            json!({
                "label": item.label, "icon": icon(&item.icon), "action": item.action,
                "tone": tone(item.tone),
            })
        })
        .collect()
}

fn shortcut(keys: &str) -> bool {
    let parts: Vec<&str> = keys.split('+').collect();
    let Some((key, mods)) = parts.split_last() else {
        return false;
    };
    let key_ok = matches!(key.len(), 1) && key.chars().all(|c| c.is_ascii_alphanumeric())
        || matches!(
            *key,
            "enter" | "backspace" | "delete" | "escape" | "comma" | "period" | "slash"
        );
    key_ok
        && mods.iter().any(|m| matches!(*m, "mod" | "ctrl" | "alt"))
        && mods
            .iter()
            .all(|m| matches!(*m, "mod" | "ctrl" | "alt" | "shift"))
}

fn node(node: &ui::Node) -> Json {
    match node {
        ui::Node::Stack(s) => json!({
            "type": "stack", "horizontal": s.horizontal, "gap": size(s.gap), "children": s.children,
        }),
        ui::Node::Heading(text) => json!({ "type": "heading", "text": text }),
        ui::Node::Text(t) => json!({
            "type": "text", "text": t.value, "tone": tone(t.tone), "size": size(t.size), "strong": t.strong,
        }),
        ui::Node::Markdown(text) => json!({ "type": "markdown", "text": text }),
        ui::Node::Button(b) => json!({
            "type": "button", "label": b.label, "icon": icon(&b.icon), "icon_only": b.icon_only && b.icon.is_some(),
            "action": b.action, "tone": tone(b.tone), "disabled": b.disabled,
            "shortcut": b.shortcut.as_deref().filter(|keys| shortcut(keys)), "menu": menu(&b.menu),
        }),
        ui::Node::Row(r) => json!({
            "type": "row", "title": r.title, "detail": r.detail, "icon": icon(&r.icon),
            "action": r.action, "selected": r.selected, "trailing": r.trailing, "menu": menu(&r.menu),
        }),
        ui::Node::Stat(s) => json!({
            "type": "stat", "label": s.label, "value": s.value, "fraction": s.fraction,
        }),
        ui::Node::Gauge(g) => json!({
            "type": "gauge", "label": g.label, "detail": g.detail, "fraction": fraction(g.fraction),
        }),
        ui::Node::Sparkline(s) => json!({
            "type": "sparkline",
            "points": s.points.iter().rev().take(MAX_POINTS).rev().copied().map(fraction).collect::<Vec<_>>(),
        }),
        ui::Node::Image(i) => json!({ "type": "image", "source": i.source, "alt": i.alt }),
        ui::Node::Empty(e) => json!({
            "type": "empty", "title": e.title, "detail": e.detail, "action": e.action,
        }),
        ui::Node::Field(f) => json!({
            "type": "field", "name": f.name, "label": f.label, "description": f.description,
            "kind": field_kind(&f.kind), "value": f.value, "required": f.required,
        }),
        ui::Node::Form(f) => json!({ "type": "form", "fields": f.fields, "submit": f.submit }),
        ui::Node::Editor(e) => json!({
            "type": "editor", "name": e.name, "value": e.value, "placeholder": e.placeholder,
            "action": e.action,
        }),
        ui::Node::Section(s) => {
            json!({ "type": "section", "title": s.title, "children": s.children })
        }
        ui::Node::Search(s) => json!({
            "type": "search", "name": s.name, "value": s.value, "placeholder": s.placeholder,
            "action": s.action,
        }),
        ui::Node::Split(s) => json!({
            "type": "split", "items": s.items, "detail": s.detail,
            "focus": match s.focus { ui::Pane::Items => "items", ui::Pane::Detail => "detail" },
            "back": s.back,
        }),
        ui::Node::Divider => json!({ "type": "divider" }),
    }
}

fn tree(tree: &ui::Tree) -> Json {
    json!({
        "title": tree.title,
        "nodes": tree.nodes.iter().map(node).collect::<Vec<_>>(),
    })
}

const MAX_TOOLBAR: usize = 12;
const MAX_SIDEBAR: usize = 24;

fn tint(color: &str) -> bool {
    color.len() == 7 && color.starts_with('#') && color[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn chrome(chrome: &ui::Chrome, nodes: usize) -> Result<Json> {
    let toolbar = chrome.toolbar_start.iter().chain(&chrome.toolbar_end);
    if toolbar.clone().count() > MAX_TOOLBAR || toolbar.clone().any(|&id| id as usize >= nodes) {
        return Err(invalid(format!(
            "a toolbar can hold up to {MAX_TOOLBAR} nodes from the screen's tree"
        )));
    }
    if [&chrome.tint, &chrome.accent]
        .into_iter()
        .any(|color| color.as_deref().is_some_and(|color| !tint(color)))
    {
        return Err(invalid("tints and accents are colors like #3b82f6"));
    }
    let short = |text: &str| !text.trim().is_empty() && text.chars().count() <= 40;
    if chrome.sidebar.len() > MAX_SIDEBAR
        || chrome
            .sidebar
            .iter()
            .any(|item| !short(&item.label) || item.action.is_empty())
    {
        return Err(invalid(format!(
            "a sidebar can have up to {MAX_SIDEBAR} items, each with a short label and an action"
        )));
    }
    Ok(json!({
        "layout": match chrome.layout {
            ui::Layout::Page => "page",
            ui::Layout::Fixed => "fixed",
        },
        "title_style": chrome.title_style.map(|style| match style {
            ui::TitleStyle::Large => "large",
            ui::TitleStyle::Collapsed => "collapsed",
        }),
        "tint": chrome.tint,
        "accent": chrome.accent,
        "toolbar_start": chrome.toolbar_start,
        "toolbar_end": chrome.toolbar_end,
        "sidebar": chrome.sidebar.iter().map(|item| json!({
            "label": item.label, "icon": icon(&item.icon), "action": item.action, "current": item.current,
            "count": item.count,
        })).collect::<Vec<_>>(),
    }))
}

fn bind<'q>(
    mut query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
    params: Vec<storage::Value>,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments> {
    for param in params {
        query = match param {
            storage::Value::Null => query.bind(None::<i64>),
            storage::Value::Integer(n) => query.bind(n),
            storage::Value::Real(n) => query.bind(n),
            storage::Value::Text(s) => query.bind(s),
            storage::Value::Blob(b) => query.bind(b),
        };
    }
    query
}

fn read(row: &SqliteRow, index: usize) -> storage::Value {
    let Ok(raw) = row.try_get_raw(index) else {
        return storage::Value::Null;
    };
    if raw.is_null() {
        return storage::Value::Null;
    }
    match raw.type_info().name() {
        "INTEGER" | "BOOLEAN" => row.try_get(index).map(storage::Value::Integer),
        "REAL" => row.try_get(index).map(storage::Value::Real),
        "BLOB" => row.try_get(index).map(storage::Value::Blob),
        _ => row.try_get(index).map(storage::Value::Text),
    }
    .unwrap_or(storage::Value::Null)
}

impl storage::Host for Host {
    async fn query(
        &mut self,
        sql: String,
        params: Vec<storage::Value>,
    ) -> std::result::Result<storage::Rows, String> {
        let rows = bind(sqlx::query(sqlx::AssertSqlSafe(sql)), params)
            .fetch_all(&self.db)
            .await
            .map_err(|e| e.to_string())?;
        if rows.len() > MAX_ROWS {
            return Err(format!("more than {MAX_ROWS} rows, use LIMIT"));
        }
        let columns = rows
            .first()
            .map(|row| row.columns().iter().map(|c| c.name().to_owned()).collect())
            .unwrap_or_default();
        let rows = rows
            .iter()
            .map(|row| (0..row.columns().len()).map(|i| read(row, i)).collect())
            .collect();
        Ok(storage::Rows { columns, rows })
    }

    async fn execute(
        &mut self,
        sql: String,
        params: Vec<storage::Value>,
    ) -> std::result::Result<u64, String> {
        bind(sqlx::query(sqlx::AssertSqlSafe(sql)), params)
            .execute(&self.db)
            .await
            .map(|done| done.rows_affected())
            .map_err(|e| e.to_string())
    }
}

impl identity::Host for Host {
    async fn current(&mut self) -> Option<identity::Person> {
        self.person.as_ref().map(|user| identity::Person {
            id: user.id.clone(),
            name: user.username.clone(),
            email: user.username.clone(),
            admin: user.role == crate::auth::ADMIN,
        })
    }
}

impl settings::Host for Host {
    async fn get(&mut self, name: String) -> Option<String> {
        self.settings.get(&name).cloned()
    }
}

impl notify::Host for Host {
    async fn send(
        &mut self,
        title: String,
        _body: String,
        _urgency: notify::Urgency,
        _action: Option<String>,
    ) {
        tracing::info!(app = self.app, title, "notifications aren't available yet");
    }
}

impl schedule::Host for Host {
    async fn after(&mut self, name: String, _seconds: u64) {
        tracing::info!(app = self.app, name, "timers aren't available yet");
    }

    async fn cancel(&mut self, _name: String) {}
}

impl daemon::Host for Host {
    async fn call(
        &mut self,
        _request: daemon::Request,
    ) -> std::result::Result<daemon::Response, String> {
        Err("daemons aren't available yet".into())
    }

    async fn status(&mut self) -> daemon::State {
        daemon::State::Stopped
    }
}

impl Host {
    async fn folder(&mut self, path: &str) -> std::result::Result<(Files, String), String> {
        let folder = self
            .folder
            .as_mut()
            .ok_or("this app can't use files, or the person has no home folder")?;
        if !folder.ready {
            match folder.files.create_folder(folder.base.clone()).await {
                Ok(()) | Err(AppError::Api(_, "file_exists")) => folder.ready = true,
                Err(error) => return Err(error.to_string()),
            }
        }
        let parts = files::parts(path).map_err(|e| e.to_string())?;
        let full = std::iter::once(folder.base.as_str())
            .chain(parts)
            .collect::<Vec<_>>()
            .join("/");
        Ok((folder.files.clone(), full))
    }
}

fn entry(entry: files::Entry) -> folder::Entry {
    folder::Entry {
        folder: entry.kind == Kind::Folder,
        name: entry.name,
        size: entry.size,
        modified: entry.modified,
    }
}

impl folder::Host for Host {
    async fn list(&mut self, path: String) -> std::result::Result<Vec<folder::Entry>, String> {
        let (files, path) = self.folder(&path).await?;
        let list = files.list(path).await.map_err(|e| e.to_string())?;
        Ok(list.into_iter().map(entry).collect())
    }

    async fn stat(&mut self, path: String) -> std::result::Result<Option<folder::Entry>, String> {
        let (files, path) = self.folder(&path).await?;
        let found = files.stat(path).await.map_err(|e| e.to_string())?;
        Ok(found.map(entry))
    }

    async fn read(&mut self, path: String) -> std::result::Result<Vec<u8>, String> {
        let (files, path) = self.folder(&path).await?;
        files.read(path, MAX_READ).await.map_err(|e| e.to_string())
    }

    async fn write(
        &mut self,
        path: String,
        contents: Vec<u8>,
        unchanged_since: Option<i64>,
    ) -> std::result::Result<i64, String> {
        if contents.len() as u64 > MAX_READ {
            return Err("too_large".into());
        }
        let (files, path) = self.folder(&path).await?;
        files
            .write(path, contents, unchanged_since)
            .await
            .map_err(|e| e.to_string())
    }

    async fn create_folder(&mut self, path: String) -> std::result::Result<(), String> {
        let (files, path) = self.folder(&path).await?;
        files.create_folder(path).await.map_err(|e| e.to_string())
    }

    async fn rename(&mut self, path: String, to: String) -> std::result::Result<(), String> {
        let (files, from) = self.folder(&path).await?;
        let (_, to) = self.folder(&to).await?;
        files
            .move_to(from, to, Replace::Never)
            .await
            .map(drop)
            .map_err(|e| e.to_string())
    }

    async fn trash(&mut self, path: String) -> std::result::Result<(), String> {
        let (files, path) = self.folder(&path).await?;
        files.trash(path).await.map_err(|e| e.to_string())
    }
}

impl Host {
    fn index(&self) -> std::result::Result<Arc<Index>, String> {
        self.search.clone().ok_or_else(|| "this app can't add to search".into())
    }
}

impl search::Host for Host {
    async fn added(&mut self) -> std::result::Result<Vec<search::Known>, String> {
        let added = self.index()?.added(&self.app).await.map_err(|e| e.to_string())?;
        Ok(added.into_iter().map(|a| search::Known { id: a.id, modified: a.modified }).collect())
    }

    async fn add(&mut self, items: Vec<search::Item>) -> std::result::Result<(), String> {
        let folder = self.folder.as_ref().map(|folder| folder.name.as_str());
        let items = items
            .into_iter()
            .map(|item| Item {
                file: item.file.zip(folder).map(|(file, folder)| format!("~/{folder}/{file}")),
                id: item.id,
                title: item.title,
                detail: item.detail,
                text: item.text,
                route: item.route,
                modified: item.modified,
            })
            .collect();
        self.index()?.add(&self.app, items).await.map_err(|e| e.to_string())
    }

    async fn remove(&mut self, ids: Vec<String>) -> std::result::Result<(), String> {
        self.index()?.remove(&self.app, &ids).await.map_err(|e| e.to_string())
    }
}

impl locale::Host for Host {
    async fn utc_offset(&mut self, at: i64) -> i32 {
        if let Some(viewer) = self.viewer {
            return viewer.offset.clamp(-16 * 60, 16 * 60);
        }
        let mut local = unsafe { std::mem::zeroed::<libc::tm>() };
        // SAFETY: localtime_r only writes the struct it's given.
        if unsafe { libc::localtime_r(&(at as _), &mut local) }.is_null() {
            return 0;
        }
        (local.tm_gmtoff / 60) as i32
    }

    async fn hour12(&mut self) -> bool {
        self.viewer.is_some_and(|v| v.hour12)
    }
}

impl log::Host for Host {
    async fn write(&mut self, level: log::Level, message: String) {
        let message = message.chars().take(2000).collect::<String>();
        match level {
            log::Level::Debug => tracing::debug!(app = self.app, "{message}"),
            log::Level::Info => tracing::info!(app = self.app, "{message}"),
            log::Level::Warn => tracing::warn!(app = self.app, "{message}"),
            log::Level::Error => tracing::error!(app = self.app, "{message}"),
        }
    }
}

impl ui::Host for Host {}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn apps_cannot_open_other_databases() {
        let dir = std::env::temp_dir().join(format!("innos-native-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = open_db(&dir.join("app.db")).await.unwrap();
        let outside = dir.join("other.db");
        for sql in [
            format!("ATTACH DATABASE '{}' AS other", outside.display()),
            format!("VACUUM INTO '{}'", outside.display()),
        ] {
            assert!(
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&db)
                    .await
                    .is_err()
            );
        }
        assert!(!outside.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn notes_keeps_markdown_files_in_the_home_folder() {
        if Builtin::get("notes/app.wasm").is_none() {
            eprintln!("skipped: run apps/build.sh first");
            return;
        }
        let dir = std::env::temp_dir().join(format!("innos-notes-{}", uuid::Uuid::new_v4()));
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let native = Native::new(dir.join("native"), dir.join("native-data")).unwrap();
        native.install_builtin().await;
        assert!(
            native
                .list()
                .iter()
                .any(|app| app.id == "notes" && app.builtin)
        );
        assert!(native.uninstall("notes", false).await.is_err());

        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let files = Files::scoped(home.clone(), uid, gid).await.unwrap();
        let person = User {
            id: "1".into(),
            username: "sam".into(),
            role: "member".into(),
        };
        let mut route = "/".to_owned();
        let mut state: Option<String> = None;
        let mut act = async |action: &str, values: &[(&str, &str)]| {
            let event = Event {
                action: action.into(),
                values: values
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            };
            let caller = Caller {
                person: person.clone(),
                home: Some(Home {
                    files: files.clone(),
                    base: String::new(),
                }),
                viewer: Some(Viewer {
                    offset: 60,
                    hour12: false,
                }),
                search: None,
            };
            let screen = native
                .view("notes", caller, route.clone(), state.clone(), Some(event))
                .await
                .unwrap();
            if let Some(next) = screen["route"].as_str() {
                route = next.to_owned();
            }
            state = screen["state"].as_str().map(str::to_owned);
            screen
        };

        act("new", &[]).await;
        assert!(home.join("Notes/Untitled.md").exists());
        act("save", &[("body", "# Groceries\n- milk\n")]).await;
        assert_eq!(
            std::fs::read_to_string(home.join("Notes/Groceries.md")).unwrap(),
            "# Groceries\n- milk\n"
        );
        assert!(!home.join("Notes/Untitled.md").exists());
        let list = act("back", &[]).await;
        assert!(list.to_string().contains("Groceries"));
        act("open:Groceries.md", &[]).await;
        let original = home.join("Notes/Groceries.md");
        std::fs::write(&original, "# Groceries\n- bread\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&original)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        let copied = act("save", &[("body", "# Groceries\n- milk\n- jam\n")]).await;
        assert_eq!(copied["route"], "/note/Groceries%202.md");
        assert_eq!(
            std::fs::read_to_string(&original).unwrap(),
            "# Groceries\n- bread\n"
        );
        assert_eq!(
            std::fs::read_to_string(home.join("Notes/Groceries 2.md")).unwrap(),
            "# Groceries\n- milk\n- jam\n"
        );
        act("save", &[("body", "# Groceries\n- milk\n- jam\n- tea\n")]).await;
        assert!(home.join("Notes/Groceries 2.md").exists());
        let pinned = act("pin", &[]).await;
        assert!(pinned.to_string().contains("Unpin"));
        let found = act("search", &[("query", "milk")]).await;
        assert!(found.to_string().contains("Groceries"));
        let missing = act("search", &[("query", "zebra")]).await;
        assert!(missing.to_string().contains("No results"));
        act("search", &[("query", "")]).await;
        act("new-folder", &[]).await;
        let made = act("create-folder", &[("name", "Work")]).await;
        assert_eq!(made["route"], "/");
        assert!(made.to_string().contains("Work"));
        assert!(home.join("Notes/Work").is_dir());
        act("new-folder", &[]).await;
        let again = act("create-folder", &[("name", "Work")]).await;
        assert!(again.to_string().contains("already a folder"));
        act("move:Work\u{1f}Groceries 2.md", &[]).await;
        assert!(home.join("Notes/Work/Groceries 2.md").exists());
        act("open:Work/Groceries 2.md", &[]).await;
        act("trash", &[]).await;
        assert!(!home.join("Notes/Work/Groceries 2.md").exists());
        assert!(original.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn notes_can_be_found_from_search() {
        if Builtin::get("notes/app.wasm").is_none() {
            eprintln!("skipped: run apps/build.sh first");
            return;
        }
        let dir = std::env::temp_dir().join(format!("innos-notes-{}", uuid::Uuid::new_v4()));
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let native = Native::new(dir.join("native"), dir.join("native-data")).unwrap();
        native.install_builtin().await;
        assert!(native.searchable().iter().any(|app| app.id == "notes" && app.name == "Notes"));
        // SAFETY: these only read the process credentials.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let files = Files::scoped(home.clone(), uid, gid).await.unwrap();
        let index = crate::search::Search::new(&dir).of("1").await.unwrap();
        let catch_up = async || {
            let caller = Caller {
                person: User { id: "1".into(), username: "sam".into(), role: "member".into() },
                home: Some(Home { files: files.clone(), base: String::new() }),
                viewer: None,
                search: Some(index.clone()),
            };
            native.update_search("notes", caller).await.unwrap();
        };
        let find = async |query: &str| {
            let found = index.find_items("notes", query, 10).await.unwrap();
            found.into_iter().map(|f| (f.route, f.detail.unwrap_or_default(), f.file.unwrap_or_default())).collect::<Vec<_>>()
        };

        catch_up().await;
        assert!(!home.join("Notes").exists());

        std::fs::create_dir_all(home.join("Notes/Work")).unwrap();
        std::fs::write(home.join("Notes/Groceries.md"), "# Groceries\n- bread\n- oat milk\n").unwrap();
        std::fs::write(home.join("Notes/Work/Q4 plan.md"), "Hire two people\n").unwrap();
        catch_up().await;
        let groceries = ("/note/Groceries.md".to_owned(), "oat milk".to_owned(), "~/Notes/Groceries.md".to_owned());
        assert_eq!(find("milk").await, [groceries]);
        assert_eq!(find("plan").await[0].0, "/note/Work/Q4%20plan.md");

        std::fs::rename(home.join("Notes/Groceries.md"), home.join("Notes/Shopping.md")).unwrap();
        std::fs::remove_file(home.join("Notes/Work/Q4 plan.md")).unwrap();
        catch_up().await;
        assert_eq!(find("milk").await[0].0, "/note/Shopping.md");
        assert!(find("plan").await.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shortcuts_need_a_modifier_and_one_key() {
        for good in ["mod+alt+n", "ctrl+shift+enter", "alt+1"] {
            assert!(shortcut(good), "{good}");
        }
        for bad in ["n", "shift+n", "mod+", "mod+alt+nn", "mod+super+n", "mod+<"] {
            assert!(!shortcut(bad), "{bad}");
        }
    }

    fn plain() -> ui::Chrome {
        ui::Chrome {
            layout: ui::Layout::Page,
            title_style: None,
            tint: None,
            accent: None,
            toolbar_start: vec![],
            toolbar_end: vec![],
            sidebar: vec![],
        }
    }

    #[test]
    fn chrome_points_only_at_the_screens_nodes() {
        assert!(
            chrome(
                &ui::Chrome {
                    toolbar_end: vec![1],
                    ..plain()
                },
                2
            )
            .is_ok()
        );
        assert!(
            chrome(
                &ui::Chrome {
                    toolbar_end: vec![2],
                    ..plain()
                },
                2
            )
            .is_err()
        );
        assert!(
            chrome(
                &ui::Chrome {
                    toolbar_start: vec![0; MAX_TOOLBAR + 1],
                    ..plain()
                },
                2
            )
            .is_err()
        );
    }

    #[test]
    fn chrome_keeps_the_screens_layout() {
        let layout = |layout| chrome(&ui::Chrome { layout, ..plain() }, 0).unwrap()["layout"].clone();
        assert_eq!(layout(ui::Layout::Page), "page");
        assert_eq!(layout(ui::Layout::Fixed), "fixed");
    }

    #[test]
    fn chrome_tints_are_plain_colors() {
        let with = |tint: &str| {
            chrome(
                &ui::Chrome {
                    tint: Some(tint.into()),
                    ..plain()
                },
                1,
            )
        };
        assert!(with("#3b82f6").is_ok());
        for bad in [
            "#3b82f",
            "blue",
            "#3b82f6;background:url(x)",
            "url(#abcdef)",
        ] {
            assert!(with(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sidebar_items_need_a_label_and_an_action() {
        let item = |label: &str, action: &str| ui::SidebarItem {
            label: label.into(),
            icon: None,
            action: action.into(),
            current: false,
            count: None,
        };
        let with = |items| {
            chrome(
                &ui::Chrome {
                    sidebar: items,
                    ..plain()
                },
                1,
            )
        };
        assert!(with(vec![item("Inbox", "inbox")]).is_ok());
        assert!(with(vec![item(" ", "inbox")]).is_err());
        assert!(with(vec![item("Inbox", "")]).is_err());
        assert!(with(vec![item(&"x".repeat(41), "inbox")]).is_err());
    }
}
