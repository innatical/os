//! The dock, top bar and control center, which ask the compositor for everything they do.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui::{App, AppContext, Bounds, Entity, Pixels, SharedString};
use innos_desktop_protocol::{
    Area, Backdrop, Brightness, Clip, DockSpot, Event, Keys, Layout, Look, Outgoing, Phone, Phones, Pin, Primary,
    Request, Sound, WindowState,
};
use serde::Deserialize;
use serde_json::{Value, json};
use ui::{
    Accent, Bar, BarState, Builtin, Dock, DockEvent, DockIcon, DockState, DockWindow,
    SearchItem, Theme,
    control::{self, ControlCenter, ControlEvent, ControlState, Notice, PhoneNews},
    theme::IconPack,
};

type Send = Rc<dyn Fn(Option<u32>, Request) -> u64>;

struct Bridge(Send);

impl Bridge {
    fn send(&self, view: Option<u32>, request: Request) -> u64 {
        (self.0)(view, request)
    }
}

const TOP: i32 = 36;
const LOGO: i32 = 48;
const LINUX: &str = "linux/";
/// How long a notice shows when it comes in.
const ARRIVED: std::time::Duration = std::time::Duration::from_secs(12);

#[derive(Deserialize)]
struct LinuxApp {
    id: String,
    name: String,
    icon: Option<String>,
}

#[derive(Deserialize, Default)]
struct System {
    #[serde(default)]
    live: bool,
    #[serde(default)]
    home: String,
    #[serde(default)]
    look: Option<Look>,
    #[serde(default)]
    live_token: Option<String>,
    #[serde(default)]
    can_lock: bool,
}

enum Waiting {
    Apps,
    System,
    Keys,
    Clips,
    Picture(u64),
    Sound,
    Brightness,
    Pins,
    Phones,
    SignOut { key: SharedString, name: SharedString },
    OpenFile { path: String, from: Option<Area> },
}

struct Live {
    bridge: Bridge,
    /// Whether the theme is left to someone else in this process.
    themed: bool,
    waiting: HashMap<u64, Waiting>,
    layers: HashMap<String, u32>,
    windows: Vec<WindowState>,
    focused: Option<u32>,
    searching: bool,
    clipboard: bool,
    clips: Vec<Clip>,
    /// Images on the clipboard, fetched once each since they can be large.
    pictures: HashMap<u64, Option<std::sync::Arc<gpui::Image>>>,
    keys: Keys,
    dock_input: Option<Vec<Area>>,
    /// What each layer last wanted blurred behind it.
    backdrops: HashMap<&'static str, Vec<Backdrop>>,
    /// Where the dock last drew each window's button, by window key.
    dock_spots: Vec<(gpui::SharedString, Bounds<Pixels>)>,
    apps: Vec<(String, String, DockIcon)>,
    /// Apps installed from Flathub or installing, which show their progress and can be managed.
    linux: Vec<ui::linux::LinuxApp>,
    builtins: Vec<Builtin>,
    system: System,
    control: ControlState,
    pins: Vec<Pin>,
    /// How each file or folder kept in the dock looks, by its path.
    pin_icons: HashMap<String, DockIcon>,
    locked: bool,
    phones: Vec<Phone>,
    /// Notices that have to show once the screen is free.
    arriving: Vec<Notice>,
}

impl Live {
    fn ask(&mut self, request: Request, waiting: Waiting) {
        let seq = self.bridge.send(None, request);
        self.waiting.insert(seq, waiting);
    }

    /// Tells the compositor where each window's dock button is, for it to minimize into.
    fn send_dock_spots(&self) {
        let spots = self
            .dock_spots
            .iter()
            .filter_map(|(key, bounds)| {
                let id = self.windows.iter().find(|w| *w.key == **key)?.id;
                Some(DockSpot { id, area: area(*bounds) })
            })
            .collect();
        self.bridge.send(None, Request::DockSpots { spots });
    }

    fn layer(&self, name: &str) -> Option<u32> {
        self.layers.get(name).copied()
    }

    fn send_input(&mut self, name: &str, rects: Vec<Area>) {
        if let Some(view) = self.layer(name) {
            self.bridge.send(Some(view), Request::Input { rects });
        }
    }

    fn send_backdrops(&self, name: &str) {
        if let (Some(view), Some(backdrops)) = (self.layer(name), self.backdrops.get(name)) {
            self.bridge.send(Some(view), Request::Backdrops { backdrops: backdrops.clone() });
        }
    }

    fn set_searching(&mut self, on: bool) {
        if self.searching != on {
            self.searching = on;
            if on {
                self.clipboard = false;
            }
            let view = self.layer("dock");
            self.bridge.send(view, Request::Keyboard { take: on });
        }
    }

    fn set_control(&mut self, open: bool) {
        if self.control.open == open {
            return;
        }
        if open {
            self.set_searching(false);
            self.set_clipboard(false);
            self.ask(Request::Sound, Waiting::Sound);
            self.ask(Request::Brightness, Waiting::Brightness);
        }
        self.control.open = open;
        if open {
            self.control.arrived = None;
            self.arriving.clear();
        }
        self.send_control_input();
        let view = self.layer("control");
        self.bridge.send(view, Request::Keyboard { take: open });
    }

    fn send_control_input(&mut self) {
        let rects = control_input(self.control.open, self.control.arrived.is_some());
        self.send_input("control", rects);
    }

    fn got_phones(&mut self, phones: Phones) {
        let before = std::mem::take(&mut self.control.notices);
        let removed = |notice: &&Notice| matches!(notice.phone, Some(PhoneNews::Removed { .. }));
        self.control.notices = before.iter().filter(removed).cloned().collect();
        for phone in &phones.phones {
            let id = SharedString::from(phone.id.clone());
            let news = [
                phone.new.then(|| PhoneNews::Added(id.clone())),
                phone.asking.then(|| PhoneNews::Asks(id.clone())),
            ];
            for notice in news.into_iter().flatten().map(|news| about(&phone.name, news)) {
                match before.iter().find(|known| known.id == notice.id) {
                    Some(known) => self.control.notices.push(known.clone()),
                    None => self.show(notice),
                }
            }
            let known = self.phones.iter().find(|known| known.id == phone.id);
            let read = known.is_some_and(|known| phone.read_at.is_some() && known.read_at != phone.read_at);
            let notice = about(&phone.name, PhoneNews::Read);
            let shown = self.control.arrived.iter().chain(&self.arriving).any(|waiting| waiting.id == notice.id);
            if read && !shown && !self.control.open {
                self.arriving.push(notice);
            }
        }
        self.phones = phones.phones;
        self.unlist();
    }

    /// Lists a notice, and has it show for a moment.
    fn show(&mut self, notice: Notice) {
        if !self.control.open {
            self.arriving.push(notice.clone());
        }
        self.control.notices.push(notice);
    }

    /// Stops showing notices that aren't listed anymore.
    fn unlist(&mut self) {
        let notices = &self.control.notices;
        let listed = |notice: &Notice| notice.phone == Some(PhoneNews::Read) || notices.iter().any(|n| n.id == notice.id);
        self.arriving.retain(listed);
        if self.control.arrived.as_ref().is_some_and(|notice| !listed(notice)) {
            self.control.arrived = None;
            self.send_control_input();
        }
    }

    fn drop_notice(&mut self, id: &str) {
        self.control.notices.retain(|notice| notice.id != id);
        if self.control.arrived.as_ref().is_some_and(|notice| notice.id == id) {
            self.control.arrived = None;
            self.send_control_input();
        }
        self.unlist();
    }

    fn seen(&mut self, id: &str) {
        let shown = self.control.notices.iter().chain(&self.control.arrived).find(|notice| notice.id == id);
        let phone = shown.and_then(|notice| match &notice.phone {
            Some(PhoneNews::Added(phone) | PhoneNews::Asks(phone)) => Some(phone.to_string()),
            _ => None,
        });
        self.drop_notice(id);
        if let Some(id) = phone {
            self.bridge.send(None, Request::SeenPhone { id });
        }
    }

    fn remove_phone(&mut self, id: &str) {
        let phone = self.phones.iter().find(|phone| phone.id == id).cloned();
        self.control.notices.retain(|notice| !matches!(&notice.phone, Some(PhoneNews::Added(of) | PhoneNews::Asks(of)) if *of == id));
        self.unlist();
        self.bridge.send(None, Request::ForgetPhone { id: id.to_owned() });
        if let Some(phone) = phone.filter(|phone| phone.account && !phone.key.is_empty()) {
            let (key, name) = (phone.key.into(), SharedString::from(phone.name));
            self.show(about(&name, PhoneNews::Removed { key, name: name.clone() }));
        }
    }

    fn control_state(&self) -> ControlState {
        ControlState {
            dark: self.system.look.as_ref().map_or(self.control.dark, |look| look.dark),
            can_lock: self.system.can_lock,
            power: self.system.live_token.is_some(),
            ..self.control.clone()
        }
    }

    fn set_clipboard(&mut self, on: bool) {
        if self.clipboard != on {
            self.clipboard = on;
            if on {
                self.searching = false;
                self.ask(Request::Clipboard, Waiting::Clips);
            }
            let view = self.layer("dock");
            self.bridge.send(view, Request::Keyboard { take: on });
        }
    }

    fn got_clips(&mut self, clips: Vec<Clip>) {
        self.pictures.retain(|id, _| clips.iter().any(|c| c.id == *id));
        for clip in &clips {
            if clip.image.is_some() && !self.pictures.contains_key(&clip.id) {
                self.pictures.insert(clip.id, None);
                self.ask(Request::ClipboardImage { id: clip.id }, Waiting::Picture(clip.id));
            }
        }
        self.clips = clips;
    }

    fn clip_items(&self) -> Vec<ui::ClipItem> {
        let items = self.items();
        self.clips
            .iter()
            .map(|clip| ui::ClipItem {
                id: clip.id,
                text: clip.text.clone().map(Into::into),
                image: clip.image.map(|i| (i.width, i.height)),
                picture: self.pictures.get(&clip.id).cloned().flatten(),
                pinned: clip.pinned,
                copied: clip.copied,
                app: clip.app.as_ref().and_then(|key| {
                    let item = items.iter().find(|item| *item.key == **key)?;
                    Some((item.name.clone(), item.icon.clone()))
                }),
            })
            .collect()
    }

    fn items(&self) -> Vec<SearchItem> {
        let ours = self.builtins.iter().map(|&app| SearchItem {
            key: app.key().into(),
            name: app.name().into(),
            icon: DockIcon::Builtin(app),
            linux: None,
        });
        let mut managed = self.linux.clone();
        let mut take = |id: &str| managed.iter().position(|a| a.id == id).map(|i| managed.remove(i));
        let linux: Vec<SearchItem> = self
            .apps
            .iter()
            .map(|(id, name, icon)| SearchItem {
                key: format!("{LINUX}{id}").into(),
                name: name.clone().into(),
                icon: ui::icon_set::app(id).unwrap_or_else(|| icon.clone()),
                linux: take(id),
            })
            .collect();
        let installing = managed.into_iter().map(|app| SearchItem {
            key: app.key(),
            name: app.name.clone(),
            icon: app.icon.clone(),
            linux: Some(app),
        });
        ours.chain(linux).chain(installing).collect()
    }

    fn dock_window(&self, w: &WindowState) -> DockWindow {
        let builtin = Builtin::ALL.into_iter().find(|b| b.key() == w.key);
        let linux = w
            .app
            .as_ref()
            .and_then(|app| self.apps.iter().find(|(id, ..)| id == app));
        let name = builtin
            .map(|b| b.name().to_owned())
            .or_else(|| linux.map(|(_, name, _)| name.clone()))
            .or_else(|| w.title.clone())
            .or_else(|| w.app_id.clone())
            .unwrap_or_else(|| w.key.clone());
        let icon = match (builtin, linux) {
            (Some(app), _) => DockIcon::Builtin(app),
            (None, Some((id, _, icon))) => ui::icon_set::app(id).unwrap_or_else(|| icon.clone()),
            (None, None) => DockIcon::Letter(
                name.chars()
                    .next()
                    .unwrap_or('?')
                    .to_uppercase()
                    .collect::<String>()
                    .into(),
            ),
        };
        let pin = match (builtin, w.app.as_ref()) {
            (Some(app), _) => Some(app.key().to_owned()),
            (None, Some(app)) if linux.is_some() => Some(format!("{LINUX}{app}")),
            _ => None,
        };
        DockWindow {
            pin: pin.map(|key| Pin::App { key }),
            ..DockWindow::window(w.key.clone().into(), name.into(), icon, w.minimized)
        }
    }

    fn set_pins(&mut self, pins: Vec<Pin>) {
        self.pin_icons = pins
            .iter()
            .filter_map(|pin| match pin {
                Pin::File { path, mime } => Some((path.clone(), ui::file_icon(path, mime))),
                Pin::App { .. } => None,
            })
            .collect();
        self.pins = pins;
    }

    /// What's kept in the dock, each with its window if it has one, then the other windows.
    fn dock_buttons(&self, items: &[SearchItem]) -> Vec<DockWindow> {
        let mut sorted: Vec<&WindowState> = self.windows.iter().filter(|w| !w.key.starts_with("picker/") && !w.key.starts_with("permission/")).collect();
        sorted.sort_by_key(|w| w.id);
        let windows: Vec<DockWindow> = sorted.into_iter().map(|w| self.dock_window(w)).collect();
        ui::dock_buttons(&self.pins, windows, items, |path, _| self.pin_icons.get(path).cloned())
    }

    fn dock_state(&self) -> DockState {
        let front = self
            .focused
            .and_then(|id| self.windows.iter().find(|w| w.id == id));
        let items = self.items();
        DockState {
            windows: self.dock_buttons(&items),
            items,
            front: front.map(|w| w.key.clone().into()),
            hidden: front.is_some_and(|w| w.layout == Layout::Max || w.fullscreen),
            live: self.system.live,
            searching: self.searching,
            clipboard: self.clipboard,
            clips: if self.clipboard { self.clip_items() } else { Vec::new() },
            clip_history: self.keys.clipboard_history,
            search_key: Some(ui::super_shortcut("Space").into()),
            pinning: true,
        }
    }

    fn bar_state(&self) -> BarState {
        let under_bar = self
            .windows
            .iter()
            .any(|w| !w.minimized && w.frame.is_some_and(|f| f.y < TOP));
        BarState {
            under_bar,
            control_open: self.control.open,
            attention: !self.control.notices.is_empty(),
            ..Default::default()
        }
    }

    fn open(&mut self, key: &str, from: Option<Area>) {
        self.open_at(key, None, from);
    }

    /// Opens Files at a file or folder, `how` saying what to do there.
    fn open_in_files(&mut self, how: &str, path: &str, from: Option<Area>) {
        self.open_at(Builtin::Files.key(), Some(format!("{how}:{path}")), from);
    }

    /// Shows a file or folder kept in the dock in Files, for when no app opens it.
    fn open_kept(&mut self, path: &str, from: Option<Area>) {
        let folder = self.pins.iter().any(|p| p.folder() && matches!(p, Pin::File { path: kept, .. } if kept == path));
        self.open_in_files(if folder { "folder" } else { "open" }, path, from);
    }

    fn open_at(&mut self, key: &str, route: Option<String>, from: Option<Area>) {
        if let Some(id) = key.strip_prefix(LINUX) {
            self.bridge
                .send(None, Request::Launch { id: id.to_owned() });
            return;
        }
        let home = &self.system.home;
        let origin = home
            .find("://")
            .and_then(|at| home[at + 3..].find('/').map(|end| &home[..at + 3 + end]))
            .unwrap_or(home);
        let mut url = format!("{origin}/?window={}", ui::session::encode(key));
        if let Some(route) = &route {
            url.push_str(&format!("&route={}", ui::session::encode(route)));
        }
        self.bridge.send(
            None,
            Request::Open {
                key: key.to_owned(),
                url,
                route,
                state: None,
                from,
            },
        );
    }
}

fn launch_origin(cx: &mut App) -> Option<Area> {
    ui::take_launch_origin(cx).map(|r| Area {
        x: f32::from(r.origin.x).round() as i32,
        y: f32::from(r.origin.y).round() as i32,
        w: f32::from(r.size.width).round() as i32,
        h: f32::from(r.size.height).round() as i32,
    })
}

fn apply_look(look: &Look, cx: &mut App) {
    let theme = Theme::new(Accent::named(&look.accent), look.dark).with_icons(IconPack::named(&look.icons.style));
    if cx.global::<Theme>() != &theme {
        ui::theme::set(theme, cx);
        cx.refresh_windows();
    }
    let pack = look.icons.pack.clone().map(|pack| api::WallpaperImage { server: pack.server, path: pack.path });
    ui::icon_pack::show(pack, cx);
}

/// Asks innos for what the control center shows about the network, Tailscale and the battery.
fn fetch_control(live: Rc<RefCell<Live>>, control: Entity<ControlCenter>, cx: &mut App) {
    let Some(api) = cx.try_global::<ui::Session>().map(|s| s.api.clone()) else {
        return;
    };
    cx.spawn(async move |cx| {
        let (network, tailscale, power, bluetooth) = futures::join!(api.network(), api.tailscale(), api.power(), api.bluetooth());
        cx.update(|cx| {
            let state = {
                let mut l = live.borrow_mut();
                l.control.wifi = network.ok().filter(|n| n.wifi.present).map(|n| {
                    let name = n.networks.into_iter().find(|w| w.connected).map(|w| w.ssid.into());
                    (n.wifi.enabled, name)
                });
                l.control.tailscale = tailscale.ok().map(|t| (t.on, t.name.map(Into::into)));
                l.control.bluetooth = bluetooth.ok().filter(|b| b.available).map(|b| {
                    let device = b.devices.into_iter().find(|d| d.connected).map(|d| d.name.into());
                    (b.powered, device)
                });
                l.control.battery = power
                    .ok()
                    .and_then(|p| p.batteries.into_iter().next())
                    .map(|b| (b.percent, b.state == "charging"));
                l.control_state()
            };
            control.update(cx, |c, cx| c.set_state(state, cx));
        });
    })
    .detach();
}

fn sound(volume: Option<f32>, muted: Option<bool>) -> Request {
    Request::SetSound { volume, muted, output: None, input_volume: None, input_muted: None, input: None }
}

fn about(name: &str, news: PhoneNews) -> Notice {
    let (id, title, text) = match &news {
        PhoneNews::Added(id) => (format!("added-{id}"), format!("{name} was added"), "It uses your innaticalID.".to_owned()),
        PhoneNews::Asks(id) => {
            (format!("asks-{id}"), "Share your clipboard?".to_owned(), format!("{name} wants to read what you copy."))
        }
        PhoneNews::Read => (format!("read-{name}"), format!("{name} read what you copied"), String::new()),
        PhoneNews::Removed { key, .. } => {
            (format!("removed-{key}"), format!("{name} was removed"), "It's still signed in to your innaticalID.".to_owned())
        }
    };
    Notice {
        id: id.into(),
        source: Default::default(),
        title: title.into(),
        text: text.into(),
        urgent: false,
        active: false,
        at: std::time::SystemTime::UNIX_EPOCH.elapsed().map_or(0, |at| at.as_secs() as i64),
        place: None,
        phone: Some(news),
    }
}

fn shown_for(notice: Option<&Notice>) -> std::time::Duration {
    match notice.and_then(|notice| notice.phone.as_ref()) {
        Some(PhoneNews::Read) => std::time::Duration::from_secs(4),
        _ => ARRIVED,
    }
}

fn control_input(open: bool, arrived: bool) -> Vec<Area> {
    match (open, arrived) {
        (true, _) => vec![Area { x: 0, y: 0, w: 1 << 15, h: 1 << 15 }],
        (false, true) => vec![Area {
            x: control::ARRIVED_LEFT as i32,
            y: control::ARRIVED_TOP as i32,
            w: control::WIDTH as i32,
            h: control::ARRIVED_HEIGHT as i32,
        }],
        (false, false) => Vec::new(),
    }
}

/// Only the logo, leaving the rest to the home screen's own buttons, unless the bar is over a full screen window.
fn bar_input(windows: &[WindowState]) -> Vec<Area> {
    let full = windows.iter().any(|w| w.fullscreen && !w.minimized);
    vec![Area { x: 0, y: 0, w: if full { 1 << 15 } else { LOGO }, h: TOP }]
}

fn area(bounds: Bounds<Pixels>) -> Area {
    let (x, y) = (
        f32::from(bounds.origin.x).floor(),
        f32::from(bounds.origin.y).floor(),
    );
    let (w, h) = (
        f32::from(bounds.size.width).ceil(),
        f32::from(bounds.size.height).ceil(),
    );
    Area {
        x: x as i32,
        y: y as i32,
        w: w as i32 + 1,
        h: h as i32 + 1,
    }
}

struct Views {
    live: Rc<RefCell<Live>>,
    dock: Entity<Dock>,
    bar: Entity<Bar>,
    control: Entity<ControlCenter>,
}

impl Views {
    fn refresh(&self, cx: &mut App) {
        let (dock, bar, control) = {
            let l = self.live.borrow();
            (l.dock_state(), l.bar_state(), l.control_state())
        };
        self.dock.update(cx, |d, cx| d.set_state(dock, cx));
        self.bar.update(cx, |b, cx| b.set_state(bar, cx));
        self.control.update(cx, |c, cx| c.set_state(control, cx));
    }

    fn set_control(&self, open: bool, cx: &mut App) {
        self.live.borrow_mut().set_control(open);
        if open {
            self.fetch_control(cx);
        }
        self.refresh(cx);
    }

    fn fetch_control(&self, cx: &mut App) {
        fetch_control(self.live.clone(), self.control.clone(), cx);
    }

    fn on_control(&self, event: ControlEvent, cx: &mut App) {
        if let ControlEvent::Close = event {
            return self.set_control(false, cx);
        }
        let api = cx.try_global::<ui::Session>().map(|s| s.api.clone());
        let mut l = self.live.borrow_mut();
        match event {
            ControlEvent::Close => {}
            ControlEvent::Dismiss { id, .. } => l.seen(&id),
            ControlEvent::ClearAll => {
                let all: Vec<_> = l.control.notices.iter().map(|notice| notice.id.clone()).collect();
                all.iter().for_each(|id| l.seen(id));
            }
            ControlEvent::RemovePhone(id) => {
                l.remove_phone(&id);
                drop(l);
                self.arrive(cx);
                return self.refresh(cx);
            }
            ControlEvent::AllowPhone { id, reads } => {
                l.drop_notice(&format!("asks-{id}"));
                l.bridge.send(None, Request::AllowPhone { id: id.to_string(), reads });
                drop(l);
                self.arrive(cx);
                return self.refresh(cx);
            }
            ControlEvent::SignOutPhone { key, name } => {
                l.drop_notice(&format!("removed-{key}"));
                l.ask(Request::SignOutPhone { key: key.to_string() }, Waiting::SignOut { key, name });
            }
            ControlEvent::Wifi(on) => {
                if let Some((enabled, _)) = l.control.wifi.as_mut() {
                    *enabled = on;
                }
                if let Some(api) = api {
                    self.after(async move { api.set_wifi(on).await.map(drop) }, cx);
                }
            }
            ControlEvent::Bluetooth(on) => {
                if let Some((powered, _)) = l.control.bluetooth.as_mut() {
                    *powered = on;
                }
                if let Some(api) = api {
                    self.after(async move { api.set_bluetooth(on).await }, cx);
                }
            }
            ControlEvent::Tailscale(on) => {
                if let Some((connected, _)) = l.control.tailscale.as_mut() {
                    *connected = on;
                }
                if let Some(api) = api {
                    self.after(
                        async move {
                            if on {
                                api.connect_tailscale(None).await.map(drop)
                            } else {
                                api.disconnect_tailscale().await.map(drop)
                            }
                        },
                        cx,
                    );
                }
            }
            ControlEvent::Dark(dark) => {
                l.control.dark = dark;
                if let Some(look) = l.system.look.as_mut() {
                    look.dark = dark;
                }
                l.bridge.send(None, Request::Appearance { dark });
            }
            ControlEvent::Volume(volume) => {
                l.control.sound = l.control.sound.map(|_| (volume, false));
                l.bridge.send(None, sound(Some(volume), Some(false)));
            }
            ControlEvent::Brightness(level) => {
                l.control.brightness = l.control.brightness.map(|_| level);
                l.bridge.send(None, Request::SetBrightness { level });
            }
            ControlEvent::Microphone(on) => {
                l.control.microphone = l.control.microphone.map(|_| on);
                l.bridge.send(None, Request::SetSound { volume: None, muted: None, output: None, input_volume: None, input_muted: Some(!on), input: None });
            }
            ControlEvent::Mute(muted) => {
                if let Some((_, was)) = l.control.sound.as_mut() {
                    *was = muted;
                }
                l.bridge.send(None, sound(None, Some(muted)));
            }
            ControlEvent::Settings => {
                l.set_control(false);
                l.open(Builtin::Settings.key(), None);
            }
            ControlEvent::Lock => {
                l.set_control(false);
                l.bridge.send(None, Request::Lock);
            }
        }
        drop(l);
        self.refresh(cx);
    }

    /// Runs a change to a setting, then asks for the control center's state again.
    fn after(&self, change: impl std::future::Future<Output = api::Result<()>> + 'static, cx: &mut App) {
        let (live, control) = (self.live.clone(), self.control.clone());
        cx.spawn(async move |cx| {
            if let Err(error) = change.await {
                log::warn!("control center couldn't change a setting: {error}");
            }
            cx.update(|cx| fetch_control(live, control, cx));
        })
        .detach();
    }

    fn on_dock(&self, event: DockEvent, cx: &mut App) {
        {
            let mut l = self.live.borrow_mut();
            match event {
                DockEvent::Activate { key, front } => {
                    let from = launch_origin(cx);
                    if let Some(id) = l.windows.iter().find(|w| *w.key == *key).map(|w| w.id) {
                        l.bridge.send(
                            None,
                            if front {
                                Request::Minimize { id: Some(id) }
                            } else {
                                Request::Focus { id: Some(id), from }
                            },
                        );
                    }
                }
                DockEvent::Search => {
                    l.set_searching(true);
                    l.ask(Request::Apps, Waiting::Apps);
                }
                DockEvent::CloseSearch => l.set_searching(false),
                DockEvent::Open { key } => {
                    l.set_searching(false);
                    let from = launch_origin(cx);
                    l.open(&key, from);
                }
                DockEvent::OpenAt { key, route } => {
                    l.set_searching(false);
                    let from = launch_origin(cx);
                    l.open_at(&key, Some(route), from);
                }
                DockEvent::CloseClipboard => l.set_clipboard(false),
                DockEvent::UseClip { id } => {
                    l.bridge.send(None, Request::ClipboardUse { id });
                    l.set_clipboard(false);
                }
                DockEvent::PinClip { id, pinned } => {
                    l.bridge.send(None, Request::ClipboardPin { id, pinned });
                }
                DockEvent::RemoveClip { id } => {
                    l.bridge.send(None, Request::ClipboardRemove { id });
                }
                DockEvent::ClearClips => {
                    l.bridge.send(None, Request::ClipboardClear);
                }
                DockEvent::Install => {
                    l.bridge.send(
                        None,
                        Request::Installer {
                            request: json!({ "type": "mode", "mode": "install" }),
                        },
                    );
                }
                DockEvent::Pin { pins, before } => {
                    let mut kept = l.pins.clone();
                    for pin in pins {
                        if let Some(at) = ui::keep_pin(&mut kept, pin.clone(), before.as_ref()) {
                            l.bridge.send(None, Request::AddPin { pin, at: Some(at) });
                        }
                    }
                }
                DockEvent::Unpin { pin } => {
                    l.bridge.send(None, Request::RemovePin { pin });
                }
                DockEvent::OpenFile { path } => {
                    l.set_searching(false);
                    let from = launch_origin(cx);
                    l.ask(Request::OpenFile { path: path.clone() }, Waiting::OpenFile { path, from });
                }
                DockEvent::ShowInFiles { path } => {
                    l.set_searching(false);
                    l.open_in_files("reveal", &path, None);
                }
                DockEvent::Menu { open } => {
                    let take = open || l.searching || l.clipboard;
                    let view = l.layer("dock");
                    l.bridge.send(view, Request::Keyboard { take });
                }
                DockEvent::Close { key } => {
                    if let Some(id) = l.windows.iter().find(|w| *w.key == *key).map(|w| w.id) {
                        l.bridge.send(None, Request::Close { id: Some(id) });
                    }
                }
            }
        }
        self.refresh(cx);
    }

    fn on_message(&self, message: Outgoing, cx: &mut App) {
        let event = match message {
            Outgoing::Event { event } | Outgoing::ViewEvent { event, .. } => event,
            Outgoing::Ok { seq, ok } => {
                let waiting = self.live.borrow_mut().waiting.remove(&seq);
                match waiting {
                    Some(Waiting::Apps) => self.got_apps(ok, cx),
                    Some(Waiting::System) => self.got_system(ok, cx),
                    Some(Waiting::Keys) => match serde_json::from_value::<Keys>(ok) {
                        Ok(keys) => return self.on_event(Event::Keys(keys), cx),
                        Err(_) => return,
                    },
                    Some(Waiting::Clips) => match serde_json::from_value::<Vec<Clip>>(ok) {
                        Ok(clips) => return self.on_event(Event::Clipboard { clips }, cx),
                        Err(_) => return,
                    },
                    Some(Waiting::Sound) => {
                        if let Ok(sound) = serde_json::from_value::<Sound>(ok) {
                            let mut l = self.live.borrow_mut();
                            l.control.sound = sound.available.then_some((sound.volume, sound.muted));
                            l.control.microphone = sound.input.filter(|_| sound.available).map(|input| !input.muted);
                        }
                    }
                    Some(Waiting::Brightness) => {
                        if let Ok(brightness) = serde_json::from_value::<Brightness>(ok) {
                            self.live.borrow_mut().control.brightness = brightness.available.then_some(brightness.level);
                        }
                    }
                    Some(Waiting::Pins) => {
                        if let Ok(pins) = serde_json::from_value::<Vec<Pin>>(ok) {
                            self.live.borrow_mut().set_pins(pins);
                        }
                    }
                    Some(Waiting::Phones) => match serde_json::from_value::<Phones>(ok) {
                        Ok(phones) => return self.on_event(Event::Phones(phones), cx),
                        Err(_) => return,
                    },
                    Some(Waiting::SignOut { .. }) => {}
                    Some(Waiting::OpenFile { path, from }) => {
                        if ok.as_bool() != Some(true) {
                            self.live.borrow_mut().open_kept(&path, from);
                        }
                    }
                    Some(Waiting::Picture(id)) => {
                        let picture = ok.as_str().and_then(ui::image_from_data_url);
                        let mut l = self.live.borrow_mut();
                        if let Some(slot) = l.pictures.get_mut(&id) {
                            *slot = picture;
                        }
                    }
                    None => match serde_json::from_value::<Event>(ok) {
                        Ok(event) => return self.on_event(event, cx),
                        Err(_) => return,
                    },
                }
                return self.refresh(cx);
            }
            Outgoing::Error { seq, error } => {
                let mut l = self.live.borrow_mut();
                match l.waiting.remove(&seq) {
                    Some(Waiting::OpenFile { path, from }) => {
                        log::info!("couldn't open {path} with an app, so Files shows it: {error}");
                        l.open_kept(&path, from);
                    }
                    Some(Waiting::SignOut { key, name }) => {
                        log::warn!("couldn't sign a phone out: {error}");
                        l.show(Notice {
                            title: format!("{name} couldn't be signed out").into(),
                            text: "Check your internet connection, then try again.".into(),
                            urgent: true,
                            active: true,
                            ..about(&name, PhoneNews::Removed { key, name: name.clone() })
                        });
                        drop(l);
                        self.arrive(cx);
                        self.refresh(cx);
                    }
                    _ => log::warn!("compositor said no: {error}"),
                }
                return;
            }
            Outgoing::Command { .. } => return,
        };
        self.on_event(event, cx);
    }

    /// Shows the next notice that came in for a moment. It stays in the control center after that.
    fn arrive(&self, cx: &mut App) {
        let mut showing = {
            let mut l = self.live.borrow_mut();
            if l.locked || l.control.open || l.control.arrived.is_some() || l.arriving.is_empty() {
                return;
            }
            l.control.arrived = Some(l.arriving.remove(0));
            l.send_control_input();
            l.control.arrived.clone()
        };
        let (live, control) = (self.live.clone(), self.control.clone());
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(shown_for(showing.as_ref())).await;
                showing = cx.update(|cx| {
                    let mut l = live.borrow_mut();
                    if l.control.arrived != showing {
                        return None;
                    }
                    l.control.arrived = (!l.locked && !l.arriving.is_empty()).then(|| l.arriving.remove(0));
                    l.send_control_input();
                    let (state, next) = (l.control_state(), l.control.arrived.clone());
                    drop(l);
                    control.update(cx, |c, cx| c.set_state(state, cx));
                    next
                });
                if showing.is_none() {
                    break;
                }
            }
        })
        .detach();
    }

    fn got_apps(&self, value: Value, cx: &App) {
        let Ok(apps) = serde_json::from_value::<Vec<LinuxApp>>(value) else {
            return;
        };
        let mut l = self.live.borrow_mut();
        let known: HashMap<String, DockIcon> =
            l.apps.drain(..).map(|(id, _, icon)| (id, icon)).collect();
        l.apps = apps
            .into_iter()
            .map(|app| {
                let icon = ui::linux::drawn(&app.id, cx)
                    .or_else(|| known.get(&app.id).cloned())
                    .unwrap_or_else(|| DockIcon::App {
                        name: app.name.clone().into(),
                        image: app.icon.clone().filter(|i| i.starts_with("data:image/")).map(Into::into),
                        glyph: false,
                        hue: None,
                    });
                (app.id, app.name, icon)
            })
            .collect();
    }

    fn got_system(&self, value: Value, cx: &mut App) {
        let system: System = serde_json::from_value(value).unwrap_or_default();
        if let (Some(token), Some(session)) = (&system.live_token, cx.try_global::<ui::Session>()) {
            session.api.set_token(Some(token.clone()));
        }
        if let Some(look) = &system.look
            && !self.live.borrow().themed
        {
            apply_look(look, cx);
        }
        self.live.borrow_mut().system = system;
    }

    fn on_event(&self, event: Event, cx: &mut App) {
        match event {
            Event::Locked { locked } => {
                let mut l = self.live.borrow_mut();
                l.locked = locked;
                if locked {
                    l.set_control(false);
                    l.set_searching(false);
                    l.set_clipboard(false);
                }
                drop(l);
                self.arrive(cx);
                return self.refresh(cx);
            }
            Event::Phones(phones) => {
                self.live.borrow_mut().got_phones(phones);
                self.arrive(cx);
                return self.refresh(cx);
            }
            _ => {}
        }
        {
            let mut l = self.live.borrow_mut();
            match event {
                Event::Windows { windows, focused } => {
                    let input = bar_input(&windows);
                    if input != bar_input(&l.windows) {
                        l.send_input("bar", input);
                    }
                    l.windows = windows;
                    l.focused = focused;
                    // Windows' ids can change under the same key, so their dock spots follow.
                    l.send_dock_spots();
                }
                Event::Layer { name, id } => {
                    log::info!("compositor mapped layer {name} as {id}");
                    l.layers.insert(name.clone(), id);
                    match name.as_str() {
                        "bar" => {
                            let input = bar_input(&l.windows);
                            l.send_input("bar", input);
                        }
                        "dock" => {
                            let rects = l.dock_input.clone().unwrap_or_default();
                            l.send_input("dock", rects);
                        }
                        "control" => {
                            l.send_control_input();
                        }
                        _ => {}
                    }
                    l.send_backdrops(&name);
                }
                Event::Shortcut { name } if name == "search" => {
                    l.set_control(false);
                    l.searching = true;
                    l.clipboard = false;
                    l.ask(Request::Apps, Waiting::Apps);
                }
                Event::Shortcut { name } if name == "clipboard" => {
                    if l.clipboard {
                        l.set_clipboard(false);
                    } else {
                        l.set_control(false);
                        l.searching = false;
                        l.clipboard = true;
                        l.ask(Request::Clipboard, Waiting::Clips);
                    }
                }
                Event::Clipboard { clips } => l.got_clips(clips),
                Event::Pins { pins } => l.set_pins(pins),
                Event::Keys(keys) => {
                    ui::set_keys(keys.primary == Primary::Super, keys.apple_keyboard);
                    l.keys = keys;
                    drop(l);
                    cx.refresh_windows();
                    return self.refresh(cx);
                }
                Event::Look(look) => {
                    let themed = l.themed;
                    drop(l);
                    if !themed {
                        apply_look(&look, cx);
                    }
                    self.live.borrow_mut().system.look = Some(look);
                }
                _ => return,
            }
        }
        self.refresh(cx);
    }
}

pub struct Layers {
    pub bar: Entity<Bar>,
    pub dock: Entity<Dock>,
    pub control: Entity<ControlCenter>,
    views: Rc<Views>,
}

impl Layers {
    /// `send` passes a request to the compositor and answers with its number, which the reply given to
    /// [`Self::receive`] carries. `themed` leaves the theme to someone else in this process.
    pub fn new(send: Send, dark: bool, themed: bool, cx: &mut App) -> Self {
        let live = Rc::new(RefCell::new(Live {
            bridge: Bridge(send),
            themed,
            waiting: HashMap::new(),
            layers: HashMap::new(),
            windows: Vec::new(),
            focused: None,
            searching: false,
            clipboard: false,
            clips: Vec::new(),
            pictures: HashMap::new(),
            keys: Keys { primary: Primary::Super, clipboard_history: true, apple_keyboard: false },
            dock_input: None,
            backdrops: HashMap::new(),
            dock_spots: Vec::new(),
            apps: Vec::new(),
            linux: Vec::new(),
            builtins: ui::builtins(cx),
            system: System::default(),
            pins: Vec::new(),
            pin_icons: HashMap::new(),
            locked: false,
            phones: Vec::new(),
            arriving: Vec::new(),
            control: ControlState { dark, ..Default::default() },
        }));
        let bar = cx.new(|cx| Bar::new(BarState::default(), cx));
        let dock = cx.new(|_| Dock::new(DockState::default(), |_, _, _| {}));
        let control = cx.new(|_| ControlCenter::new(ControlState::default(), |_, _, _| {}));
        let views = Rc::new(Views { live: live.clone(), dock: dock.clone(), bar: bar.clone(), control: control.clone() });

        let blurs = |name: &'static str| {
            let live = live.clone();
            move |backdrops: Vec<Backdrop>, _: &mut App| {
                let mut l = live.borrow_mut();
                l.backdrops.insert(name, backdrops);
                l.send_backdrops(name);
            }
        };

        let for_status = Rc::downgrade(&views);
        bar.update(cx, |b, _| {
            b.on_status(move |cx| {
                let Some(views) = for_status.upgrade() else { return };
                let open = views.live.borrow().control.open;
                views.set_control(!open, cx);
            });
        });

        let for_control = Rc::downgrade(&views);
        control.update(cx, |c, _| {
            *c = ControlCenter::new(ControlState::default(), move |event, _, cx| {
                let Some(views) = for_control.upgrade() else { return };
                cx.defer(move |cx| views.on_control(event, cx));
            });
            c.on_blur(blurs("control"));
        });

        let for_dock = Rc::downgrade(&views);
        let for_bounds = live.clone();
        dock.update(cx, |d, _| {
            *d = Dock::new(DockState::default(), move |event, _, cx| {
                if let Some(views) = for_dock.upgrade() {
                    views.on_dock(event, cx);
                }
            });
            d.on_blur(blurs("dock"));
            let for_spots = for_bounds.clone();
            d.on_spots(move |spots, _| {
                let mut l = for_spots.borrow_mut();
                l.dock_spots = spots;
                l.send_dock_spots();
            });
            d.on_bounds(move |bounds, _| {
                let rects: Vec<Area> = bounds.into_iter().map(area).collect();
                let mut l = for_bounds.borrow_mut();
                if l.dock_input.as_ref() != Some(&rects) {
                    l.dock_input = Some(rects.clone());
                    l.send_input("dock", rects);
                }
            });
        });

        {
            let mut l = live.borrow_mut();
            l.bridge.send(None, Request::Windows);
            l.ask(Request::System, Waiting::System);
            l.ask(Request::Apps, Waiting::Apps);
            l.ask(Request::Keys, Waiting::Keys);
            l.ask(Request::Pins, Waiting::Pins);
            l.ask(Request::Phones, Waiting::Phones);
        }
        Self { bar, dock, control, views }
    }

    pub fn receive(&self, message: Outgoing, cx: &mut App) {
        self.views.on_message(message, cx);
    }

    /// Talks to innos for what's installing, so the dock's apps show their progress and can be paused,
    /// stopped or uninstalled; asking the compositor again for its apps whenever what's installed changes.
    pub fn follow_installs(&self, cx: &mut App) {
        let views = Rc::downgrade(&self.views);
        ui::keep_builtins(cx, move |cx| {
            let Some(views) = views.upgrade() else { return };
            let builtins = ui::builtins(cx);
            views.live.borrow_mut().builtins = builtins;
            views.refresh(cx);
        });
        let views = Rc::downgrade(&self.views);
        ui::icon_pack::on_change(cx, move |cx| {
            if let Some(views) = views.upgrade() {
                views.refresh(cx);
            }
        });
        let views = Rc::downgrade(&self.views);
        ui::linux::keep(cx, move |cx| {
            let Some(views) = views.upgrade() else { return };
            let apps = ui::linux::apps(cx);
            let settled = |apps: &[ui::linux::LinuxApp]| apps.iter().filter(|a| a.busy.is_none()).map(|a| a.id.clone()).collect::<Vec<_>>();
            let mut l = views.live.borrow_mut();
            let changed = settled(&l.linux) != settled(&apps);
            l.linux = apps;
            for (id, _, icon) in &mut l.apps {
                if let Some(drawn) = ui::linux::drawn(id, cx) {
                    *icon = drawn;
                }
            }
            if changed {
                l.ask(Request::Apps, Waiting::Apps);
            }
            drop(l);
            views.refresh(cx);
        });
    }
}
