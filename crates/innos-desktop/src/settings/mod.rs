mod brightness;
mod defaults;
mod displays;
mod edid;
mod keys;
mod pointer;
mod sound;

use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

use innos_desktop_protocol::{DisplayMode, Primary, Request};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use smithay::{
    output::{Mode, Output},
    reexports::input::Device,
};

pub use displays::{display_mode, init, logical_size};
pub use edid::parse as edid;

use crate::state::State;

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub displays: BTreeMap<String, DisplayConfig>,
    pub pointer: PointerConfig,
    pub keys: KeysConfig,
}

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(default)]
pub struct KeysConfig {
    pub primary: Primary,
    pub clipboard_history: bool,
}

impl Default for KeysConfig {
    fn default() -> Self {
        Self { primary: Primary::Super, clipboard_history: true }
    }
}

#[derive(Serialize, Deserialize, Default, Clone, Copy)]
#[serde(default)]
pub struct DisplayConfig {
    pub mode: Option<DisplayMode>,
    pub scale: Option<f64>,
}

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(default)]
pub struct PointerConfig {
    pub speed: f64,
    pub natural: bool,
    pub tap: bool,
}

impl Default for PointerConfig {
    fn default() -> Self {
        Self { speed: 0.0, natural: true, tap: true }
    }
}

fn config_home() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

fn config_path() -> Option<PathBuf> {
    config_home().map(|dir| dir.join("innatical/compositor.json"))
}

impl Config {
    fn load() -> Self {
        let Some(text) = config_path().and_then(|path| fs::read_to_string(path).ok()) else { return Self::default() };
        serde_json::from_str(&text).unwrap_or_else(|error| {
            tracing::warn!(%error, "couldn't read the compositor's settings");
            Self::default()
        })
    }

    pub fn save(&self) {
        let Some(path) = config_path() else { return };
        let text = serde_json::to_vec_pretty(self).expect("settings serialize");
        if let Err(error) = write_atomically(&path, &text) {
            tracing::warn!(%error, "couldn't save the compositor's settings");
        }
    }

    pub fn mode(&self, name: &str) -> Option<DisplayMode> {
        self.displays.get(name).and_then(|d| d.mode)
    }
}

pub fn write_atomically(path: &Path, contents: &[u8]) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("couldn't write {}: {e}", path.display());
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(fail)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".new");
    let mut file = fs::File::create(&temporary).map_err(fail)?;
    file.write_all(contents).and_then(|()| file.sync_all()).map_err(fail)?;
    fs::rename(&temporary, path).map_err(fail)
}

pub type Modeset = Box<dyn FnMut(&Output, DisplayMode) -> Result<Mode, String>>;

pub struct Settings {
    pub config: Config,
    pub devices: Vec<Device>,
    pub modeset: Option<Modeset>,
    /// Whether an Apple keyboard was plugged in when last told.
    pub apple_keyboard: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { config: Config::load(), devices: Vec::new(), modeset: None, apple_keyboard: false }
    }
}

pub type Work = Box<dyn FnOnce() -> Result<Value, String> + Send>;

fn json(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

/// Requests that run programs or scan the disk, answered from a thread.
pub fn slow(request: &Request) -> Option<Work> {
    Some(match request {
        Request::Brightness => Box::new(|| json(brightness::get())),
        &Request::SetBrightness { level } => Box::new(move || brightness::set(level).map(|()| Value::Null)),
        Request::Sound => Box::new(|| json(sound::get())),
        &Request::SetSound { volume, muted, output, input_volume, input_muted, input } => {
            let change = sound::Change { volume, muted, output, input_volume, input_muted, input };
            Box::new(move || sound::set(change).map(|()| Value::Null))
        }
        Request::DefaultApps => Box::new(|| json(defaults::list(&crate::apps::scan()))),
        Request::SetDefaultApp { kind, id } => {
            let (kind, id) = (kind.clone(), id.clone());
            Box::new(move || defaults::set(&crate::apps::scan(), &kind, &id).map(|()| Value::Null))
        }
        _ => return None,
    })
}

impl State {
    pub fn settings_request(&mut self, request: Request) -> Result<Value, String> {
        match request {
            Request::Displays => json(self.displays()),
            Request::SetDisplay { name, mode, scale } => self.set_display(&name, mode, scale).map(|()| Value::Null),
            Request::Pointer => json(self.pointer()),
            Request::SetPointer { speed, natural, tap } => self.set_pointer(speed, natural, tap).map(|()| Value::Null),
            Request::Keys => json(self.keys()),
            Request::SetKeys { primary, clipboard_history } => {
                self.set_keys(primary, clipboard_history).map(|()| Value::Null)
            }
            _ => Err("that isn't a settings request".into()),
        }
    }
}
