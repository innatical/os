use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result};
use futures::{AsyncReadExt, FutureExt, channel::oneshot, future::BoxFuture};
use http_client::{AsyncBody, HttpClient, Request, Response, Url, http::HeaderValue};
use serde_json::{Value, json};

use crate::{
    catalog, icons,
    passwords::Passwords,
    scene::{Scene, Screen},
};

const COMMON: &str = include_str!("../data/common.json");
const DESKTOP: &str = include_str!("../data/desktop.json");
const SERVER: &str = include_str!("../data/server.json");

struct State {
    server: bool,
    screen: Screen,
    saved: HashMap<String, Value>,
    /// The IDs of the store's apps that are installed, in the order they were.
    installed: Vec<String>,
    missing: BTreeSet<String>,
    /// Set once someone has signed in to the desktop or out of it, to the screen that shows next.
    session: Option<Screen>,
}

/// Answers the interface's requests with the made-up data in `data/` and the real store. It keeps
/// the look, home screen and edition people save, the switches in the control center and which of
/// the store's apps are installed, and accepts every other change without making it.
pub struct Fake {
    state: Mutex<State>,
    online: bool,
    store: Value,
    services: OnceLock<Option<Value>>,
    apps: Vec<api::LinuxApp>,
    common: Value,
    desktop: Value,
    server: Value,
    /// The answers from `--data`, which come before the others.
    given: Value,
    passwords: Passwords,
    icon_pack: Option<Vec<u8>>,
    agent: ureq::Agent,
    /// Whether downloads finish before the request returns, for pictures.
    wait: bool,
}

const PACK: &str = "icon-pack.json";
pub const RECOVERY_KEY: &str = "stadium-candle-violet-silver-lantern-garden-harbor-ribbon";

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn counted(rate: &str) -> Option<u64> {
    let passed = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs_f64();
    Some((rate.parse::<u32>().ok()? as f64 * passed) as u64)
}

/// Turns times written as `"@-3600"` into that many seconds from now, and `"@500/s"` into a count
/// that grows that fast.
fn dated(value: Value) -> Value {
    match value {
        Value::String(text) => {
            let Some(rest) = text.strip_prefix('@') else { return text.into() };
            if let Some(count) = rest.strip_suffix("/s").and_then(counted) {
                return count.into();
            }
            match rest.parse::<i64>() {
                Ok(offset) => (now() + offset).into(),
                Err(_) => text.into(),
            }
        }
        Value::Array(items) => items.into_iter().map(dated).collect(),
        Value::Object(fields) => fields.into_iter().map(|(k, v)| (k, dated(v))).collect(),
        other => other,
    }
}

fn decode(text: &str) -> String {
    let mut bytes = text.bytes();
    let mut out = Vec::new();
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'+' => b' ',
            b'%' => {
                let hex: String = bytes.by_ref().take(2).map(char::from).collect();
                u8::from_str_radix(&hex, 16).unwrap_or(b'?')
            }
            byte => byte,
        });
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A made-up picture of hills at dusk, upright if it's called a portrait.
fn picture(name: &str) -> Vec<u8> {
    const HILLS: [([f32; 3], f32, f32, f32); 3] =
        [([122., 84., 128.], 0.52, 7., 0.), ([76., 56., 104.], 0.66, 5., 2.), ([34., 30., 66.], 0.82, 4., 4.)];
    let (width, height) = if name.contains("portrait") { (480, 640) } else { (720, 480) };
    let image = image::RgbImage::from_fn(width, height, |x, y| {
        let (x, y) = (x as f32 / width as f32, y as f32 / height as f32);
        let mix = |a: f32, b: f32| a + (b - a) * (y / 0.6).min(1.);
        let mut color = [mix(64., 255.), mix(62., 168.), mix(132., 118.)];
        let (dx, dy) = ((x - 0.68) * width as f32 / height as f32, y - 0.4);
        if dx * dx + dy * dy < 0.008 {
            color = [255., 232., 190.];
        }
        for (hill, top, bends, from) in HILLS {
            if y > top + 0.06 * (x * bends + from).sin() + 0.02 * (x * bends * 3. + from).sin() {
                color = hill;
            }
        }
        image::Rgb(color.map(|c| c as u8))
    });
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png).expect("encoding a picture");
    png.into_inner()
}

fn usual(desktop: &Value) -> Vec<String> {
    serde_json::from_value(desktop["/linux"]["installed"].clone()).unwrap_or_default()
}

fn wave(i: usize, speed: f64, low: f64, high: f64) -> f64 {
    let at = i as f64 * speed;
    low + (high - low) * (0.5 + 0.3 * at.sin() + 0.2 * (at * 2.7 + 1.).sin())
}

fn stats(day: bool) -> Value {
    let step = if day { 720 } else { 30 };
    let history: Vec<Value> = (0..120)
        .map(|i| {
            json!({
                "t": (now() - (119 - i as i64) * step) * 1000,
                "cpu": wave(i, 0.21, 6., 48.), "mem": wave(i, 0.05, 11.6e9, 14.4e9), "swap": 0,
                "rx": wave(i, 0.33, 2e4, 4e6), "tx": wave(i, 0.27, 1e4, 9e5),
                "read": wave(i, 0.4, 0., 6e6), "write": wave(i, 0.31, 1e5, 9e6),
            })
        })
        .collect();
    json!({
        "hostname": "studio", "os": "innaticalOS", "arch": "x86_64", "version": "1.0.0", "uptime": 273_600, "step": step,
        "cpu": { "brand": "AMD Ryzen 7 7840U", "cores": (0..16).map(|i| wave(i, 1.3, 4., 60.)).collect::<Vec<_>>(), "physical": 8, "frequency": 3300, "load": [1.2, 0.9, 0.8] },
        "memory": { "used": 13_400_000_000u64, "available": 18_600_000_000u64, "total": 32_000_000_000u64, "swap_used": 0, "swap_total": 8_000_000_000u64 },
        "disks": [{ "name": "nvme0n1", "mount": "/", "fs": "btrfs", "kind": "SSD", "used": 412_000_000_000u64, "total": 1_000_000_000_000u64, "read": 1.2e6, "write": 3.4e6, "data": true }],
        "networks": [{ "name": "wlan0", "rx": 1.4e6, "tx": 2.1e5, "total_rx": 84_000_000_000u64, "total_tx": 9_000_000_000u64 }],
        "history": history,
    })
}

impl Fake {
    pub fn new(scene: &Scene, wait: bool) -> Result<Arc<Self>> {
        let read = |text: &str| dated(serde_json::from_str(text).expect("the demo's data is JSON"));
        let (common, desktop) = (read(COMMON), read(DESKTOP));
        let agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build().into();
        let store = scene.online.then(|| catalog::desktop(&agent)).flatten().unwrap_or_else(|| common["/store/desktop"].clone());
        let apps: Vec<api::LinuxApp> = serde_json::from_value(store["linux"].clone()).context("the store's apps can't be read")?;
        let find = |wanted: &String| {
            let app = apps.iter().find(|a| a.id == *wanted || a.name.to_lowercase() == wanted.to_lowercase());
            app.map(|a| a.id.clone()).with_context(|| format!("the store has no app called {wanted}"))
        };
        let installed = match &scene.installed {
            Some(wanted) => wanted.iter().map(find).collect::<Result<_>>()?,
            None => usual(&desktop),
        };
        let mut given = json!({});
        for file in &scene.data {
            let text = std::fs::read_to_string(file).with_context(|| format!("{file} can't be read"))?;
            let answers: serde_json::Map<String, Value> = serde_json::from_str(&text).with_context(|| format!("{file} isn't a JSON object"))?;
            given.as_object_mut().unwrap().extend(answers);
        }
        let entries: Vec<_> = serde_json::from_value(common["passwords"].clone()).context("the passwords can't be read")?;
        let fake = Self {
            state: Mutex::new(State {
                server: scene.server,
                screen: scene.screen,
                saved: HashMap::new(),
                installed,
                missing: BTreeSet::new(),
                session: None,
            }),
            online: scene.online,
            store,
            services: OnceLock::new(),
            apps,
            common,
            desktop,
            server: read(SERVER),
            given,
            passwords: Passwords::new(&entries)?,
            icon_pack: scene.icon_pack.as_ref().map(std::fs::read).transpose().context("the icon pack can't be read")?,
            agent,
            wait,
        };
        let mode = if scene.dark { "dark" } else { "light" };
        let icons = if scene.vivid { "duo" } else { "paper" };
        let pack = scene.icon_pack.as_ref().map(|_| json!({ "path": PACK }));
        let look = json!({
            "accent": scene.accent, "wallpaper": "", "icons": icons, "mode": mode,
            "icon_pack": pack,
        });
        fake.state.lock().unwrap().saved.insert("/look".into(), look);
        Ok(Arc::new(fake))
    }

    pub fn show(&self, scene: &Scene) {
        let mut state = self.state.lock().unwrap();
        (state.server, state.screen) = (scene.server, scene.screen);
        state.saved.retain(|path, _| ["/look", "/home"].contains(&path.as_str()));
    }

    pub fn screen(&self) -> Screen {
        self.state.lock().unwrap().screen
    }

    /// Starts over at another screen.
    pub fn go(&self, screen: Screen) {
        self.state.lock().unwrap().session = Some(screen);
    }

    pub fn take_session(&self) -> Option<Screen> {
        self.state.lock().unwrap().session.take()
    }

    /// Every app in the store.
    pub fn apps(&self) -> &[api::LinuxApp] {
        &self.apps
    }

    pub fn installed(&self) -> Vec<String> {
        self.state.lock().unwrap().installed.clone()
    }

    /// The installed apps, unless they're the usual ones.
    pub fn chosen(&self) -> Option<Vec<String>> {
        Some(self.installed()).filter(|installed| *installed != usual(&self.desktop))
    }

    pub fn install(&self, id: &str, wanted: bool) {
        let installed = &mut self.state.lock().unwrap().installed;
        installed.retain(|app| app != id);
        if wanted && self.apps.iter().any(|app| app.id == id) {
            installed.push(id.to_owned());
        }
    }

    /// The installed apps, as the compositor lists them.
    pub fn linux_apps(&self) -> Value {
        let installed = self.installed();
        let apps = installed.iter().filter_map(|id| self.apps.iter().find(|app| app.id == *id));
        apps.map(|app| {
            let version = app.download.as_ref().map_or("1.0", |d| &d.version);
            json!({ "id": app.id, "name": app.name, "icon": app.icon, "version": version })
        })
        .collect()
    }

    pub fn look(&self) -> api::LookPrefs {
        serde_json::from_value(self.state.lock().unwrap().saved["/look"].clone()).unwrap_or_default()
    }

    /// What was asked for and isn't in `data/`.
    pub fn missing(&self) -> Vec<String> {
        self.state.lock().unwrap().missing.iter().cloned().collect()
    }

    fn data(&self, path: &str) -> Option<Value> {
        let own = if self.state.lock().unwrap().server { &self.server } else { &self.desktop };
        self.given.get(path).or_else(|| own.get(path)).or_else(|| self.common.get(path)).cloned().map(dated)
    }

    /// Where a server's interface says it is.
    pub fn host(&self) -> String {
        self.given["host"].as_str().unwrap_or("demo.local").to_owned()
    }

    /// What apps are allowed, if `--data` says.
    pub fn permissions(&self) -> Option<Vec<innos_desktop_protocol::AppPermissions>> {
        serde_json::from_value(dated(self.given["permissions"].clone())).ok()
    }

    fn status(&self) -> Value {
        let mut status = self.data("/status").unwrap_or_default();
        let state = self.state.lock().unwrap();
        match state.screen {
            Screen::Home | Screen::Lock | Screen::RecoveryKey | Screen::Unlock | Screen::UnlockKey | Screen::Installer => {}
            Screen::SignIn => status["user"] = Value::Null,
            Screen::Setup => {
                status["user"] = Value::Null;
                status["setup_required"] = true.into();
                if state.server {
                    status["mode"] = "setup".into();
                }
            }
        }
        status
    }

    /// Makes a change that shows, and answers with anything the interface needs back.
    fn write(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let mut reply = json!({});
        match (method, path) {
            ("POST", "/search/open") => reply = json!({ "picks": [] }),
            ("PUT", "/look" | "/home" | "/edition" | "/search/settings") => {
                self.state.lock().unwrap().saved.insert(path.to_owned(), body);
            }
            ("PUT", "/network/wifi") => self.change("/network", |network| {
                let on = body["enabled"] == true;
                network["wifi"]["enabled"] = on.into();
                if !on {
                    (network["connection"], network["networks"]) = (Value::Null, json!([]));
                }
            }),
            ("PUT", "/bluetooth") => self.change("/bluetooth", |bluetooth| {
                bluetooth["powered"] = body["enabled"].clone();
                for device in bluetooth["devices"].as_array_mut().into_iter().flatten() {
                    device["connected"] = false.into();
                }
            }),
            ("POST", "/tailscale/connect" | "/tailscale/disconnect") => {
                let on = path == "/tailscale/connect";
                let (phase, name) = if on { ("running", json!("studio.example.ts.net")) } else { ("off", Value::Null) };
                self.change("/tailscale", |tailscale| {
                    (tailscale["on"], tailscale["phase"], tailscale["name"]) = (on.into(), phase.into(), name);
                    reply = tailscale.clone();
                });
            }
            ("POST", "/login" | "/setup") => {
                reply = json!({ "token": "demo" });
                let mut state = self.state.lock().unwrap();
                if state.server {
                    state.screen = Screen::Home;
                }
            }
            ("POST", "/keyring/open") => reply = self.passwords.open(),
            ("POST", "/disk/recovery-key/next") => {
                reply = json!({ "id": "demo", "key": RECOVERY_KEY });
            }
            ("PUT", "/disk/recovery-key/next") => self.state.lock().unwrap().screen = Screen::Home,
            ("POST", "/desktop/disk-password") => return (404, json!({ "error": "not_found" })),
            ("POST", "/desktop/session") => self.state.lock().unwrap().session = Some(Screen::Home),
            ("DELETE", "/desktop/session") => self.state.lock().unwrap().session = Some(Screen::SignIn),
            ("POST", path) if path.starts_with("/native/") => match self.given.get(path) {
                Some(screen) => reply = screen.clone(),
                None => return (404, json!({ "error": "not_found" })),
            },
            ("POST" | "DELETE", path) => {
                if let Some(id) = path.strip_prefix("/linux/").map(decode).filter(|id| self.apps.iter().any(|app| app.id == *id)) {
                    self.install(&id, method == "POST");
                }
            }
            _ => {}
        }
        (200, reply)
    }

    /// Changes what `path` answers. Turning something off and on again brings back what it had.
    fn change(&self, path: &str, make: impl FnOnce(&mut Value)) {
        let mut value = self.data(path).unwrap_or_default();
        make(&mut value);
        self.state.lock().unwrap().saved.insert(path.to_owned(), value);
    }

    fn files_named(&self, wanted: &str) -> Vec<Value> {
        let wanted = wanted.to_lowercase();
        let folders = self.data("folders").unwrap_or_default();
        let found = folders.as_object().into_iter().flatten().flat_map(|(folder, entries)| {
            entries.as_array().into_iter().flatten().map(move |entry| {
                let mut entry = entry.clone();
                entry["path"] = format!("{folder}/{}", entry["name"].as_str().unwrap_or_default()).into();
                entry
            })
        });
        found.filter(|e| e["name"].as_str().is_some_and(|n| n.to_lowercase().contains(&wanted))).collect()
    }

    fn read(&self, path: &str, query: &str) -> Option<Value> {
        let field = |name: &str| {
            query.split('&').find_map(|pair| pair.split_once('=').filter(|(key, _)| *key == name).map(|(_, value)| decode(value)))
        };
        if let Some(saved) = self.state.lock().unwrap().saved.get(path) {
            return Some(saved.clone());
        }
        let worked_out = ["/status", "/linux", "/disk/recovery-key"].contains(&path);
        if let Some(given) = self.given.get(path).filter(|_| !worked_out) {
            return Some(dated(given.clone()));
        }
        if !self.state.lock().unwrap().server
            && let Some(answer) = self.passwords.read(path)
        {
            return Some(answer);
        }
        if let Some((_, rest)) = path.strip_prefix("/servers/").and_then(|rest| rest.split_once('/')) {
            return match rest {
                "services" | "jobs" | "backups" | "terminals" => Some(json!([])),
                rest => self.read(&format!("/{rest}"), query),
            };
        }
        match path {
            "/status" => Some(self.status()),
            "/disk/recovery-key" => {
                let mut disk = self.data(path)?;
                disk["used"] = (self.screen() == Screen::RecoveryKey).into();
                Some(disk)
            }
            "/linux" => {
                let mut linux = self.data(path)?;
                if linux["available"] == true {
                    linux["installed"] = self.linux_apps();
                }
                Some(linux)
            }
            "/native" => Some(if self.state.lock().unwrap().server { json!([]) } else { icons::all() }),
            "/wallpapers" => Some(if self.state.lock().unwrap().server { json!([]) } else { photos() }),
            "/store/desktop" => Some(self.store.clone()),
            "/store/services" if self.online => {
                self.services.get_or_init(|| catalog::services(&self.agent)).clone().or_else(|| self.data(path))
            }
            "/stats" => {
                let mut stats = stats(field("range").as_deref() == Some("day"));
                stats["hostname"] = self.data("/system")?["hostname"].clone();
                Some(stats)
            }
            "/files" => {
                let folder = field("path").unwrap_or_default();
                let entries = self.data("folders")?.get(&folder).cloned().unwrap_or_else(|| json!([]));
                Some(json!({ "path": folder, "entries": entries }))
            }
            "/files/search" => Some(self.files_named(&field("q").unwrap_or_default()).into()),
            "/search" => {
                let wanted = field("q").unwrap_or_default().to_lowercase();
                let notes = [("Packing list", "Charger, rain jacket, book"), ("Tomato soup", "Roast the tomatoes first")];
                let items = notes.iter().filter(|(title, text)| format!("{title} {text}").to_lowercase().contains(&wanted));
                let items = items.map(|(title, text)| {
                    json!({ "app": "notes", "title": title, "detail": text, "route": format!("/note/{title}.md") })
                });
                let found = self.files_named(&wanted);
                let files = found.iter().filter_map(|entry| {
                    let path = entry["path"].as_str()?.strip_prefix("home/sam/")?;
                    let (folder, kind) = (entry["kind"] == "folder", entry["type"].as_str().unwrap_or_default());
                    Some(json!({ "path": format!("~/{path}"), "name": entry["name"], "folder": folder, "type": kind }))
                });
                Some(json!({ "ready": true, "files": files.collect::<Vec<_>>(), "items": items.collect::<Vec<_>>() }))
            }
            "/search/settings" => Some(json!({ "files": true, "apps": [{ "id": "notes", "name": "Notes", "on": true }] })),
            path => match path.strip_prefix("/linux/app/") {
                Some(id) => self.store["linux"].as_array()?.iter().find(|app| app["id"] == decode(id)).cloned(),
                None => self.data(path),
            },
        }
    }

    fn download(&self, url: String) -> BoxFuture<'static, Result<Response<AsyncBody>>> {
        let agent = self.agent.clone();
        let fetch = move || -> Result<Response<AsyncBody>> {
            let (kind, body) = catalog::get(&agent, &url)?;
            let mut response = Response::builder().status(200);
            if let Some(kind) = kind {
                response = response.header("content-type", kind);
            }
            Ok(response.body(body.into())?)
        };
        if self.wait {
            return futures::future::ready(fetch()).boxed();
        }
        let (send, receive) = oneshot::channel();
        std::thread::spawn(move || {
            let _ = send.send(fetch());
        });
        async move { receive.await? }.boxed()
    }
}

const PHOTOS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../image/layer/usr/share/innos/wallpapers");

fn photos() -> Value {
    let files = std::fs::read_dir(PHOTOS).into_iter().flatten().flatten();
    let mut photos: Vec<String> =
        files.filter_map(|file| file.file_name().to_str()?.strip_suffix(".jpg").map(str::to_owned)).collect();
    photos.sort();
    json!(photos)
}

fn reply(status: u16, body: &Value) -> Result<Response<AsyncBody>> {
    Ok(Response::builder().status(status).header("content-type", "application/json").body(body.to_string().into())?)
}

impl HttpClient for Fake {
    fn user_agent(&self) -> Option<&HeaderValue> {
        None
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(&self, request: Request<AsyncBody>) -> BoxFuture<'static, Result<Response<AsyncBody>>> {
        let (parts, mut body) = request.into_parts();
        if parts.uri.host() != Some("demo.innos") {
            return match self.online {
                true => self.download(parts.uri.to_string()),
                false => async { reply(404, &json!({ "error": "offline" })) }.boxed(),
            };
        }
        let path = parts.uri.path().strip_prefix("/api").unwrap_or_default().to_owned();
        if path.ends_with("/changes") {
            return futures::future::pending().boxed();
        }
        if parts.method == "GET" {
            // Apps that aren't from Flathub may not be published yet, so what's listed has to do for those.
            let flathub = path.strip_prefix("/linux/app/").is_some_and(|id| self.apps.iter().all(|a| a.id != id || a.download.is_none()));
            if self.online && (flathub || path == "/linux/search") {
                let query = parts.uri.query().map_or(String::new(), |query| format!("?{query}"));
                return self.download(format!("{}{path}{query}", catalog::STORE));
            }
            let query = parts.uri.query().unwrap_or_default();
            if let Some(name) = query.strip_prefix("path=").filter(|name| path == "/files/content" && name.ends_with(".png")) {
                return futures::future::ready(Ok(Response::new(picture(name).into()))).boxed();
            }
            if let Some(pack) = self.icon_pack.as_ref().filter(|_| path == "/files/content" && query.ends_with(PACK)) {
                return futures::future::ready(Ok(Response::new(pack.clone().into()))).boxed();
            }
            let style = query.strip_prefix("style=").and_then(|query| query.split('&').next()).filter(|_| path == "/wallpaper");
            let size = if query.contains("&width=480") { "small/" } else { "" };
            if let Some(photo) = style.and_then(|style| std::fs::read(format!("{PHOTOS}/{size}{style}.jpg")).ok()) {                return futures::future::ready(Ok(Response::new(photo.into()))).boxed();
            }
            let found = self.read(&path, query);
            // The interface draws its own wallpaper when it can't get one.
            if found.is_none() && path != "/wallpaper" {
                self.state.lock().unwrap().missing.insert(path);
            }
            let status = if found.is_some() { 200 } else { 404 };
            return async move { reply(status, &found.unwrap_or_else(|| json!({ "error": "not_found" }))) }.boxed();
        }
        let mut bytes = Vec::new();
        let _ = futures::executor::block_on(body.read_to_end(&mut bytes));
        let sent = serde_json::from_slice(&bytes).unwrap_or_default();
        let (status, answer) = self.write(parts.method.as_str(), &path, sent);
        async move { reply(status, &answer) }.boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check<T: for<'a> serde::Deserialize<'a>>(fake: &Fake, path: &str) {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let value = fake.read(path, query).unwrap_or_else(|| panic!("no data for {path}"));
        if let Err(error) = serde_json::from_value::<T>(value) {
            panic!("{path}: {error}");
        }
    }

    #[test]
    fn the_data_is_what_the_interface_expects() {
        for server in [false, true] {
            let fake = Fake::new(&Scene { server, ..Default::default() }, true).unwrap();
            check::<api::Status>(&fake, "/status");
            check::<api::EditionState>(&fake, "/edition");
            check::<Vec<api::Server>>(&fake, "/servers");
            check::<Vec<api::Service>>(&fake, "/services");
            check::<Vec<api::Job>>(&fake, "/jobs");
            check::<Vec<api::NativeApp>>(&fake, "/native");
            check::<api::Store>(&fake, "/store/desktop");
            check::<api::Store>(&fake, "/store/services");
            check::<api::LinuxStatus>(&fake, "/linux");
            check::<api::SecretsStatus>(&fake, "/secrets");
            check::<Vec<api::SecretSummary>>(&fake, "/secrets/personal");
            check::<api::Secret>(&fake, "/secrets/personal/wifi");
            check::<api::Stats>(&fake, "/stats?range=hour");
            check::<api::Processes>(&fake, "/stats/processes");
            check::<api::System>(&fake, "/system");
            check::<api::People>(&fake, "/people");
            check::<api::Remote>(&fake, "/remote");
            check::<api::AccountView>(&fake, "/account");
            check::<api::InnaticalIdLink>(&fake, "/account/innatical-id");
            check::<Vec<api::SignedInDevice>>(&fake, "/account/sessions");
            check::<api::CloudAccount>(&fake, "/cloud/account");
            check::<api::Alerts>(&fake, "/alerts");
            check::<api::Update>(&fake, "/update");
            check::<api::Places>(&fake, "/files/places");
            check::<Option<api::FilesUsage>>(&fake, "/files/usage");
            check::<api::Listing>(&fake, "/files?path=home%2Fsam");
            check::<api::SearchAnswer>(&fake, "/search?q=a");
            check::<api::SearchSettings>(&fake, "/search/settings");
        }
        let desktop = Fake::new(&Scene::default(), true).unwrap();
        check::<api::LinuxDetail>(&desktop, "/linux/app/org.blender.Blender");
        check::<api::NetworkStatus>(&desktop, "/network");
        check::<api::Bluetooth>(&desktop, "/bluetooth");
        check::<api::Power>(&desktop, "/power");
        check::<api::DiskEncryption>(&desktop, "/disk/recovery-key");
        check::<Vec<api::DesktopPerson>>(&desktop, "/desktop/people");
        check::<api::Tailscale>(&desktop, "/tailscale");
        let server = Fake::new(&Scene { server: true, ..Default::default() }, true).unwrap();
        check::<api::Deployment>(&server, "/deploy");
        check::<api::ClusterState>(&server, "/cluster");
        check::<Vec<api::Backup>>(&server, "/backups");
    }

    #[test]
    fn switches_stay_where_they_are_put() {
        let fake = Fake::new(&Scene::default(), true).unwrap();
        fake.write("PUT", "/network/wifi", json!({ "enabled": false }));
        assert_eq!(fake.read("/network", "").unwrap()["wifi"]["enabled"], false);
        fake.write("PUT", "/network/wifi", json!({ "enabled": true }));
        assert_eq!(fake.read("/network", "").unwrap()["connection"]["name"], "Studio");
        fake.write("DELETE", "/desktop/session", Value::Null);
        assert_eq!(fake.take_session(), Some(Screen::SignIn));
        assert_eq!(fake.take_session(), None);
    }

    #[test]
    fn apps_can_be_chosen_and_installed() {
        let with = |apps: &[&str]| {
            let installed = Some(apps.iter().map(|app| app.to_string()).collect());
            Fake::new(&Scene { installed, ..Default::default() }, true)
        };
        assert!(with(&["Notepad"]).is_err());
        let fake = with(&["vlc", "org.blender.Blender"]).unwrap();
        assert_eq!(fake.installed(), ["org.videolan.VLC", "org.blender.Blender"]);
        fake.write("DELETE", "/linux/org.videolan.VLC", Value::Null);
        fake.write("POST", "/linux/org.mozilla.firefox", Value::Null);
        fake.write("POST", "/linux/check", Value::Null);
        assert_eq!(fake.read("/linux", "").unwrap()["installed"][1]["name"], "Firefox");
        assert_eq!(fake.chosen(), Some(vec!["org.blender.Blender".into(), "org.mozilla.firefox".into()]));
        fake.install("org.blender.Blender", false);
        fake.install("org.blender.Blender", true);
        assert_eq!(fake.chosen(), None);
    }

    #[test]
    fn times_are_relative_to_now() {
        let then = dated(json!({ "at": "@-60", "name": "@sam", "count": "@500/s" }));
        assert!(then["count"].as_u64().is_some_and(|c| c > 0));
        assert!((now() - 60 - then["at"].as_i64().unwrap()).abs() <= 1);
        assert_eq!(then["name"], "@sam");
    }
}
