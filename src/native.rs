use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use axum::http::StatusCode;
use base64::{Engine as _, engine::general_purpose::STANDARD};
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
    store::User,
};

wasmtime::component::bindgen!({
    path: "sdk/wit",
    world: "native-app",
    imports: { default: async },
    exports: { default: async },
});

use exports::innatical::os::{app, widgets};
use innatical::os::{daemon, identity, log, notify, schedule, settings, storage, ui};

const MANIFEST: &str = "innatical.toml";
const MAX_MEMORY: usize = 256 * 1024 * 1024;
const TICK: Duration = Duration::from_millis(100);
const CALL_TICKS: u64 = 50;
const MAX_ROWS: usize = 10_000;
pub const MAX_BUNDLE: usize = 64 * 1024 * 1024;
const MAX_UNPACKED: u64 = 128 * 1024 * 1024;
const MAX_FILES: usize = 32;
const INCOMING: &str = ".incoming-";
const PREVIOUS: &str = ".previous-";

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

#[derive(Clone, Debug, Deserialize)]
struct Manifest {
    id: String,
    name: String,
    version: String,
    icon: Option<String>,
    #[serde(default = "default_component")]
    component: String,
    #[serde(default)]
    settings: Vec<SettingSpec>,
    #[serde(default)]
    widgets: Vec<WidgetSpec>,
    #[serde(default)]
    actions: Vec<ActionSpec>,
}

#[derive(Serialize)]
pub struct Listing {
    id: String,
    name: String,
    version: String,
    icon: Option<String>,
    widgets: Vec<WidgetSpec>,
    actions: Vec<ActionSpec>,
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
    settings: BTreeMap<String, String>,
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
    dir: PathBuf,
    data: PathBuf,
    apps: RwLock<HashMap<String, Arc<Loaded>>>,
    installing: tokio::sync::Mutex<()>,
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
        let mut config = Config::new();
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(failed)?;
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
            dir,
            data,
            apps: RwLock::default(),
            installing: tokio::sync::Mutex::default(),
        })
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
        if !valid_actions(&manifest.actions) {
            return Err(failed("the manifest's actions are invalid"));
        }
        let icon = match manifest.icon.as_deref().filter(|i| plain_file(i)) {
            Some(icon) => {
                let kind = match icon.rsplit('.').next() {
                    Some("svg") => "image/svg+xml",
                    Some("png") => "image/png",
                    Some("webp") => "image/webp",
                    _ => return Err(failed("icon must be svg, png or webp")),
                };
                let bytes = fs::read(folder.join(icon)).await?;
                Some(format!("data:{kind};base64,{}", STANDARD.encode(bytes)))
            }
            None => None,
        };
        let engine = self.engine.clone();
        let path = folder.join(&manifest.component);
        let component = tokio::task::spawn_blocking(move || Component::from_file(&engine, path))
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
                .innatical_os_app()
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
        let text = files
            .get(MANIFEST)
            .and_then(|m| std::str::from_utf8(m).ok())
            .ok_or_else(|| invalid("the app has no innatical.toml"))?;
        let manifest: Manifest =
            toml::from_str(text).map_err(|e| invalid(format!("innatical.toml: {e}")))?;
        if !valid_id(&manifest.id) {
            return Err(invalid(
                "the app's id must be lowercase letters, numbers and hyphens",
            ));
        }
        if !valid_actions(&manifest.actions) {
            return Err(invalid(format!(
                "an app can have up to {MAX_ACTIONS} actions, each with a short title and a route starting with /"
            )));
        }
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
                widgets: app.manifest.widgets.clone(),
                actions: app.manifest.actions.clone(),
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
        person: Option<User>,
    ) -> Result<(Store<Host>, NativeApp)> {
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
            settings,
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
        person: User,
        route: String,
        state: Option<String>,
        event: Option<Event>,
    ) -> Result<Json> {
        let loaded = self.get(id)?;
        let (mut store, bindings) = self.instance(&loaded, Some(person)).await?;
        let context = app::Context { route, state };
        let app = bindings.innatical_os_app();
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

    pub async fn widget(&self, id: &str, person: User, name: &str, size: &str) -> Result<Json> {
        let loaded = self.get(id)?;
        if !loaded.manifest.widgets.iter().any(|w| w.name == name) {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "widget_not_found"));
        }
        let size = match size {
            "small" => widgets::Size::Small,
            "large" => widgets::Size::Large,
            _ => widgets::Size::Medium,
        };
        let (mut store, bindings) = self.instance(&loaded, Some(person)).await?;
        let widget = bindings
            .innatical_os_widgets()
            .call_render(&mut store, name, size)
            .await
            .map_err(failed)?
            .map_err(failed)?;
        Ok(json!({ "tree": tree(&widget.tree), "refresh_seconds": widget.refresh_seconds }))
    }

    pub async fn widget_event(
        &self,
        id: &str,
        person: User,
        name: &str,
        event: Event,
    ) -> Result<Json> {
        let loaded = self.get(id)?;
        let (mut store, bindings) = self.instance(&loaded, Some(person)).await?;
        let route = bindings
            .innatical_os_widgets()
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
            "type": "button", "label": b.label, "action": b.action, "tone": tone(b.tone), "disabled": b.disabled,
        }),
        ui::Node::Row(r) => json!({
            "type": "row", "title": r.title, "detail": r.detail, "icon": r.icon,
            "action": r.action, "trailing": r.trailing,
        }),
        ui::Node::Stat(s) => json!({
            "type": "stat", "label": s.label, "value": s.value, "fraction": s.fraction,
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
    if chrome.tint.as_deref().is_some_and(|color| !tint(color)) {
        return Err(invalid("a tint is a colour like #3b82f6"));
    }
    let short = |text: &str| !text.trim().is_empty() && text.chars().count() <= 40;
    if chrome.sidebar.len() > MAX_SIDEBAR
        || chrome.sidebar.iter().any(|item| !short(&item.label) || item.action.is_empty())
    {
        return Err(invalid(format!(
            "a sidebar can have up to {MAX_SIDEBAR} items, each with a short label and an action"
        )));
    }
    Ok(json!({
        "title_style": chrome.title_style.map(|style| match style {
            ui::TitleStyle::Large => "large",
            ui::TitleStyle::Collapsed => "collapsed",
        }),
        "tint": chrome.tint,
        "toolbar_start": chrome.toolbar_start,
        "toolbar_end": chrome.toolbar_end,
        "sidebar": chrome.sidebar.iter().map(|item| json!({
            "label": item.label, "icon": item.icon, "action": item.action, "current": item.current,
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

    fn plain() -> ui::Chrome {
        ui::Chrome {
            title_style: None,
            tint: None,
            toolbar_start: vec![],
            toolbar_end: vec![],
            sidebar: vec![],
        }
    }

    #[test]
    fn chrome_points_only_at_the_screens_nodes() {
        assert!(chrome(&ui::Chrome { toolbar_end: vec![1], ..plain() }, 2).is_ok());
        assert!(chrome(&ui::Chrome { toolbar_end: vec![2], ..plain() }, 2).is_err());
        assert!(chrome(&ui::Chrome { toolbar_start: vec![0; MAX_TOOLBAR + 1], ..plain() }, 2).is_err());
    }

    #[test]
    fn chrome_tints_are_plain_colours() {
        let with = |tint: &str| chrome(&ui::Chrome { tint: Some(tint.into()), ..plain() }, 1);
        assert!(with("#3b82f6").is_ok());
        for bad in ["#3b82f", "blue", "#3b82f6;background:url(x)", "url(#abcdef)"] {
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
        };
        let with = |items| chrome(&ui::Chrome { sidebar: items, ..plain() }, 1);
        assert!(with(vec![item("Inbox", "inbox")]).is_ok());
        assert!(with(vec![item(" ", "inbox")]).is_err());
        assert!(with(vec![item("Inbox", "")]).is_err());
        assert!(with(vec![item(&"x".repeat(41), "inbox")]).is_err());
    }
}
