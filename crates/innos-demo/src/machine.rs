use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use innos_desktop_protocol::{
    AppChoice, AppPermissions, Brightness, Clip, DefaultApp, Display, DisplayMode, Event, Keys, Pin, PointerSettings, Primary,
    Phone, Phones, Publisher, Request, Sound, SoundDevice, SoundLevel, layout::settle,
};
use serde::Serialize;
use serde_json::{Value, json};

/// The made-up computer the desktop runs on: what the compositor says about its sound, screen and so on.
pub struct Machine {
    sound: Sound,
    brightness: f32,
    displays: Vec<Display>,
    pointer: PointerSettings,
    keys: Keys,
    defaults: Vec<DefaultApp>,
    permissions: Vec<AppPermissions>,
    clips: Vec<Clip>,
    pins: Vec<Pin>,
    phones: Phones,
}

pub type Answer = Result<Value, String>;

fn json_of(value: impl Serialize) -> Answer {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

fn device(id: u32, name: &str, default: bool) -> SoundDevice {
    SoundDevice { id, name: name.into(), default }
}

fn choose(devices: &mut [SoundDevice], id: Option<u32>) {
    if let Some(id) = id {
        for device in devices {
            device.default = device.id == id;
        }
    }
}

/// The modes of a screen that has room for `size` at this scale.
fn modes((width, height): (f32, f32), scale: f64) -> Vec<DisplayMode> {
    let mode = |part: f64| DisplayMode {
        width: (width as f64 * scale * part).round() as u32,
        height: (height as f64 * scale * part).round() as u32,
        refresh: 60_000,
    };
    vec![mode(1.), mode(0.8)]
}

fn laptop(size: (f32, f32)) -> Display {
    let scale = 1.5;
    let modes = modes(size, scale);
    Display {
        name: "eDP-1".into(),
        make: Some("BOE".into()),
        model: None,
        width: modes[0].width,
        height: modes[0].height,
        refresh: modes[0].refresh,
        scale,
        modes,
        builtin: true,
        hdr: None,
        sdr_white: 203,
        x: 0,
        y: 0,
        primary: true,
    }
}

fn clips() -> Vec<Clip> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    [("Tent, stove and the big torch", 4, false), ("https://innatical.com", 38, false), ("14 Harbour Lane", 60 * 26, true)]
        .into_iter()
        .enumerate()
        .map(|(id, (text, minutes, pinned))| Clip {
            id: id as u64 + 1,
            text: Some(text.into()),
            image: None,
            pinned,
            copied: now - minutes * 60_000,
            app: Some("files".into()),
        })
        .collect()
}

impl Machine {
    pub fn new(size: (f32, f32)) -> Self {
        let choice = |id: &str, name: &str| AppChoice { id: id.into(), name: name.into() };
        let firefox = choice("org.mozilla.firefox", "Firefox");
        let kinds = ["browser", "mail", "files", "text", "image", "video", "music", "pdf"];
        let defaults = kinds
            .into_iter()
            .map(|kind| {
                let choices = if matches!(kind, "browser" | "pdf") { vec![firefox.clone()] } else { Vec::new() };
                DefaultApp { kind: kind.into(), current: choices.first().map(|c| c.id.clone()), choices }
            })
            .collect();
        let editor = AppPermissions {
            id: "com.acme.editor".into(),
            name: "Acme Editor".into(),
            publisher: Some(Publisher { name: "acme.com".into(), vouched: true }),
            answers: BTreeMap::from([("Documents".into(), true), ("Downloads".into(), false)]),
            running: false,
            kept: Vec::new(),
        };
        Self {
            sound: Sound {
                available: true,
                volume: 0.6,
                muted: false,
                outputs: vec![device(1, "Built-in speakers", true), device(2, "Desk speakers", false)],
                input: Some(SoundLevel { volume: 0.7, muted: false }),
                inputs: vec![device(3, "Built-in microphone", true)],
            },
            brightness: 0.8,
            displays: vec![laptop(size)],
            pointer: PointerSettings { speed: 0., natural: true, tap: true, touchpad: true },
            keys: Keys { primary: Primary::Super, clipboard_history: true, apple_keyboard: false },
            defaults,
            permissions: vec![editor],
            clips: clips(),
            pins: Vec::new(),
            phones: Phones {
                phones: vec![Phone {
                    id: "1".into(),
                    name: "Sam’s iPhone".into(),
                    connected: true,
                    new: false,
                    key: "phone".into(),
                    account: true,
                    reads: Some(true),
                    asking: false,
                    read_at: None,
                }],
                code: None,
            },
        }
    }

    /// Has the phone want to read what's copied.
    pub fn ask_to_read(&mut self) {
        self.phones.phones.iter_mut().for_each(|phone| (phone.reads, phone.asking) = (None, true));
    }

    /// Has the person's innaticalID add their phone just now.
    pub fn add_phone(&mut self) {
        self.phones.phones.iter_mut().for_each(|phone| phone.new = true);
    }

    pub fn set_permissions(&mut self, permissions: Vec<AppPermissions>) {
        self.permissions = permissions;
    }

    /// How much room the screen has at its resolution and scale.
    pub fn size(&self) -> (f32, f32) {
        let display = &self.displays[0];
        let room = |pixels: u32| (pixels as f64 / display.scale).round() as f32;
        (room(display.width), room(display.height))
    }

    /// Swaps the screen for one with this much room at the same scale.
    pub fn resize(&mut self, size: (f32, f32)) {
        let display = &mut self.displays[0];
        display.modes = modes(size, display.scale);
        (display.width, display.height) = (display.modes[0].width, display.modes[0].height);
    }

    pub fn keys(&self) -> Keys {
        self.keys
    }

    /// Answers what's asked about the computer itself, with what changed for everyone else to hear.
    pub fn answer(&mut self, request: &Request) -> Option<(Answer, Option<Event>)> {
        let mut event = None;
        let answer = match request {
            Request::Sound => json_of(&self.sound),
            Request::SetSound { volume, muted, output, input_volume, input_muted, input } => {
                self.sound.volume = volume.unwrap_or(self.sound.volume);
                self.sound.muted = muted.unwrap_or(self.sound.muted);
                choose(&mut self.sound.outputs, *output);
                choose(&mut self.sound.inputs, *input);
                if let Some(level) = self.sound.input.as_mut() {
                    level.volume = input_volume.unwrap_or(level.volume);
                    level.muted = input_muted.unwrap_or(level.muted);
                }
                Ok(Value::Null)
            }
            Request::Brightness => json_of(Brightness { available: true, level: self.brightness }),
            Request::SetBrightness { level } => {
                self.brightness = *level;
                Ok(Value::Null)
            }
            Request::Displays => json_of(&self.displays),
            Request::SetDisplay { name, mode, scale, hdr, sdr_white } => {
                if let Some(display) = self.displays.iter_mut().find(|d| d.name == *name) {
                    if let Some(mode) = mode {
                        (display.width, display.height, display.refresh) = (mode.width, mode.height, mode.refresh);
                    }
                    display.scale = scale.unwrap_or(display.scale);
                    display.hdr = display.hdr.map(|on| hdr.unwrap_or(on));
                    display.sdr_white = sdr_white.unwrap_or(display.sdr_white);
                }
                json_of(&self.displays)
            }
            Request::SetLayout { primary, screens } => {
                self.displays.sort_by_key(|d| d.name != *primary);
                let size = |d: &Display| ((d.width as f64 / d.scale).round() as i32, (d.height as f64 / d.scale).round() as i32);
                let sizes: Vec<_> = self.displays.iter().map(size).collect();
                let wanted: Vec<_> = self
                    .displays
                    .iter()
                    .map(|d| screens.iter().find(|p| p.name == d.name).map_or((d.x, d.y), |p| (p.x, p.y)))
                    .collect();
                for (i, (display, at)) in self.displays.iter_mut().zip(settle(&sizes, &wanted)).enumerate() {
                    (display.x, display.y) = at;
                    display.primary = i == 0;
                }
                json_of(&self.displays)
            }
            Request::Pointer => json_of(self.pointer),
            Request::SetPointer { speed, natural, tap } => {
                self.pointer.speed = speed.unwrap_or(self.pointer.speed);
                self.pointer.natural = natural.unwrap_or(self.pointer.natural);
                self.pointer.tap = tap.unwrap_or(self.pointer.tap);
                Ok(Value::Null)
            }
            Request::Keys => json_of(self.keys),
            Request::SetKeys { primary, clipboard_history } => {
                self.keys.primary = primary.unwrap_or(self.keys.primary);
                self.keys.clipboard_history = clipboard_history.unwrap_or(self.keys.clipboard_history);
                event = Some(Event::Keys(self.keys));
                Ok(Value::Null)
            }
            Request::DefaultApps => json_of(&self.defaults),
            Request::SetDefaultApp { kind, id } => {
                if let Some(app) = self.defaults.iter_mut().find(|d| d.kind == *kind) {
                    app.current = Some(id.clone());
                }
                Ok(Value::Null)
            }
            Request::Permissions => json_of(&self.permissions),
            Request::SetPermission { app, what, allow } => {
                if let Some(app) = self.permissions.iter_mut().find(|a| a.id == *app) {
                    match allow {
                        Some(allow) => app.answers.insert(what.clone(), *allow),
                        None => app.answers.remove(what),
                    };
                }
                json_of(&self.permissions)
            }
            Request::ForgetApp { app } => {
                self.permissions.retain(|a| a.id != *app);
                json_of(&self.permissions)
            }
            Request::Clipboard => json_of(&self.clips),
            Request::ClipboardUse { id } => {
                if let Some(at) = self.clips.iter().position(|c| c.id == *id) {
                    let clip = self.clips.remove(at);
                    self.clips.insert(0, clip);
                }
                event = Some(Event::Clipboard { clips: self.clips.clone() });
                Ok(Value::Null)
            }
            Request::ClipboardPin { id, pinned } => {
                if let Some(clip) = self.clips.iter_mut().find(|c| c.id == *id) {
                    clip.pinned = *pinned;
                }
                event = Some(Event::Clipboard { clips: self.clips.clone() });
                Ok(Value::Null)
            }
            Request::ClipboardRemove { id } => {
                self.clips.retain(|c| c.id != *id);
                event = Some(Event::Clipboard { clips: self.clips.clone() });
                Ok(Value::Null)
            }
            Request::ClipboardClear => {
                self.clips.retain(|c| c.pinned);
                event = Some(Event::Clipboard { clips: self.clips.clone() });
                Ok(Value::Null)
            }
            Request::Pins => json_of(&self.pins),
            Request::AddPin { pin, at } => {
                self.pin(pin.clone(), *at);
                event = Some(Event::Pins { pins: self.pins.clone() });
                Ok(Value::Null)
            }
            Request::RemovePin { pin } => {
                self.pins.retain(|p| !p.same(pin));
                event = Some(Event::Pins { pins: self.pins.clone() });
                Ok(Value::Null)
            }
            Request::Phones => json_of(&self.phones),
            Request::SignOutPhone { .. } => Ok(Value::Null),
            Request::AllowPhone { id, reads } => {
                for phone in self.phones.phones.iter_mut().filter(|phone| phone.id == *id) {
                    (phone.reads, phone.asking) = (Some(*reads), false);
                }
                event = Some(Event::Phones(self.phones.clone()));
                Ok(Value::Null)
            }
            Request::PairPhone { on } => {
                self.phones.code = on.then(|| format!("innatical://pair/{}", "demo".repeat(50)));
                event = Some(Event::Phones(self.phones.clone()));
                Ok(json!(on))
            }
            Request::ForgetPhone { id } => {
                self.phones.phones.retain(|phone| phone.id != *id);
                event = Some(Event::Phones(self.phones.clone()));
                Ok(Value::Null)
            }
            Request::SeenPhone { id } => {
                for phone in self.phones.phones.iter_mut().filter(|phone| phone.id == *id) {
                    (phone.new, phone.asking) = (false, false);
                }
                event = Some(Event::Phones(self.phones.clone()));
                Ok(Value::Null)
            }
            Request::OpenFile { .. } => Ok(json!(false)),
            _ => return None,
        };
        Some((answer, event))
    }

    pub fn pin(&mut self, pin: Pin, at: Option<usize>) {
        let pin = match pin {
            Pin::File { path, .. } => {
                let file = path.rsplit('/').next().is_some_and(|name| name.contains('.'));
                Pin::File { mime: if file { "application/octet-stream" } else { Pin::FOLDER }.into(), path }
            }
            app => app,
        };
        let kept = self.pins.iter().position(|p| p.same(&pin));
        let at = at.or(kept);
        self.pins.retain(|p| !p.same(&pin));
        self.pins.insert(at.unwrap_or(self.pins.len()).min(self.pins.len()), pin);
    }

    pub fn pins(&self) -> Vec<Pin> {
        self.pins.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_and_resolution_change_the_room() {
        let mut machine = Machine::new((1280., 800.));
        let set = |machine: &mut Machine, change: Value| {
            let mut request = json!({ "type": "set_display", "name": "eDP-1" });
            request.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            machine.answer(&serde_json::from_value(request).unwrap()).unwrap().0.unwrap();
            machine.size()
        };
        assert_eq!(machine.size(), (1280., 800.));
        assert_eq!(set(&mut machine, json!({ "scale": 1.0 })), (1920., 1200.));
        assert_eq!(set(&mut machine, json!({ "mode": { "width": 1536, "height": 960, "refresh": 60_000 } })), (1536., 960.));
        machine.resize((1366., 768.));
        assert_eq!(set(&mut machine, json!({ "scale": 2.0 })), (683., 384.));
    }

    #[test]
    fn pins_keep_their_order() {
        let app = |key: &str| Pin::App { key: key.into() };
        let mut machine = Machine::new((1280., 800.));
        for key in ["files", "store", "settings"] {
            machine.pin(app(key), None);
        }
        machine.pin(app("settings"), Some(0));
        machine.pin(app("files"), None);
        assert_eq!(machine.pins(), [app("settings"), app("files"), app("store")]);
    }
}
