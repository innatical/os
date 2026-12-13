use std::{cell::RefCell, collections::HashMap, rc::Rc};

use anyhow::Result;
use gpui::{
    App, AppContext, Bounds, Entity, Pixels, WindowBackgroundAppearance,
    WindowDecorations, WindowOptions, prelude::*,
};
use gpui_platform::application;
use innos_desktop_protocol::{
    Area, Clip, DockSpot, Event, Keys, Layout, Look, Outgoing, Primary, Request, WindowState,
};
use serde::Deserialize;
use serde_json::{Value, json};
use ui::{
    Accent, Assets, Bar, BarState, Builtin, Dock, DockEvent, DockIcon, DockState, DockWindow,
    SearchItem, Theme,
};

use crate::bridge::Bridge;

const TOP: i32 = 36;
const LINUX: &str = "linux/";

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
}

enum Waiting {
    Apps,
    System,
    Keys,
    Clips,
    Picture(u64),
}

struct Live {
    bridge: Bridge,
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
    /// Where the dock last drew each window's button, by window key.
    dock_spots: Vec<(gpui::SharedString, Bounds<Pixels>)>,
    apps: Vec<(String, String, DockIcon)>,
    /// Apps installed from Flathub or installing, which show their progress and can be managed.
    linux: Vec<ui::linux::LinuxApp>,
    builtins: Vec<Builtin>,
    system: System,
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
                icon: icon.clone(),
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
            (None, Some((.., icon))) => icon.clone(),
            (None, None) => DockIcon::Letter(
                name.chars()
                    .next()
                    .unwrap_or('?')
                    .to_uppercase()
                    .collect::<String>()
                    .into(),
            ),
        };
        DockWindow {
            key: w.key.clone().into(),
            name: name.into(),
            icon,
            minimized: w.minimized,
        }
    }

    fn dock_state(&self) -> DockState {
        let mut sorted: Vec<&WindowState> = self.windows.iter().filter(|w| !w.key.starts_with("picker/")).collect();
        sorted.sort_by_key(|w| w.id);
        let front = self
            .focused
            .and_then(|id| self.windows.iter().find(|w| w.id == id));
        DockState {
            windows: sorted.into_iter().map(|w| self.dock_window(w)).collect(),
            items: self.items(),
            front: front.map(|w| w.key.clone().into()),
            hidden: front.is_some_and(|w| w.layout == Layout::Max),
            live: self.system.live,
            searching: self.searching,
            clipboard: self.clipboard,
            clips: if self.clipboard { self.clip_items() } else { Vec::new() },
            clip_history: self.keys.clipboard_history,
            search_key: Some(ui::super_shortcut("Space").into()),
        }
    }

    fn bar_state(&self) -> BarState {
        let under_bar = self
            .windows
            .iter()
            .any(|w| !w.minimized && w.frame.is_some_and(|f| f.y < TOP));
        BarState {
            under_bar,
            ..Default::default()
        }
    }

    fn open(&mut self, key: &str, from: Option<Area>) {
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
        let url = format!("{origin}/?window={key}");
        self.bridge.send(
            None,
            Request::Open {
                key: key.to_owned(),
                url,
                route: None,
                state: None,
                from,
            },
        );
    }
}

fn apply_look(look: &Look, cx: &mut App) {
    let theme = Theme::new(Accent::named(&look.accent), look.dark);
    if cx.global::<Theme>() != &theme {
        cx.set_global(theme);
        cx.refresh_windows();
    }
}

fn layer_window(name: &str) -> WindowOptions {
    WindowOptions {
        titlebar: None,
        focus: false,
        app_id: Some(format!("innatical-{name}")),
        window_background: WindowBackgroundAppearance::Transparent,
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    }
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
}

impl Views {
    fn refresh(&self, cx: &mut App) {
        let (dock, bar) = {
            let l = self.live.borrow();
            (l.dock_state(), l.bar_state())
        };
        self.dock.update(cx, |d, cx| d.set_state(dock, cx));
        self.bar.update(cx, |b, cx| b.set_state(bar, cx));
    }

    fn on_dock(&self, event: DockEvent, cx: &mut App) {
        {
            let mut l = self.live.borrow_mut();
            match event {
                DockEvent::Activate { key, front } => {
                    let from = ui::take_launch_origin(cx).map(|r| Area {
                        x: f32::from(r.origin.x).round() as i32,
                        y: f32::from(r.origin.y).round() as i32,
                        w: f32::from(r.size.width).round() as i32,
                        h: f32::from(r.size.height).round() as i32,
                    });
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
                    let from = ui::take_launch_origin(cx).map(|r| Area {
                        x: f32::from(r.origin.x).round() as i32,
                        y: f32::from(r.origin.y).round() as i32,
                        w: f32::from(r.size.width).round() as i32,
                        h: f32::from(r.size.height).round() as i32,
                    });
                    l.open(&key, from);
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
                    Some(Waiting::Apps) => self.got_apps(ok),
                    Some(Waiting::System) => self.got_system(ok, cx),
                    Some(Waiting::Keys) => match serde_json::from_value::<Keys>(ok) {
                        Ok(keys) => return self.on_event(Event::Keys(keys), cx),
                        Err(_) => return,
                    },
                    Some(Waiting::Clips) => match serde_json::from_value::<Vec<Clip>>(ok) {
                        Ok(clips) => return self.on_event(Event::Clipboard { clips }, cx),
                        Err(_) => return,
                    },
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
                self.live.borrow_mut().waiting.remove(&seq);
                log::warn!("compositor said no: {error}");
                return;
            }
            Outgoing::Command { .. } => return,
        };
        self.on_event(event, cx);
    }

    fn got_apps(&self, value: Value) {
        let Ok(apps) = serde_json::from_value::<Vec<LinuxApp>>(value) else {
            return;
        };
        let mut l = self.live.borrow_mut();
        let known: HashMap<String, DockIcon> =
            l.apps.drain(..).map(|(id, _, icon)| (id, icon)).collect();
        l.apps = apps
            .into_iter()
            .map(|app| {
                let icon = known
                    .get(&app.id)
                    .cloned()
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
        if let Some(look) = &system.look {
            apply_look(look, cx);
        }
        self.live.borrow_mut().system = system;
    }

    fn on_event(&self, event: Event, cx: &mut App) {
        {
            let mut l = self.live.borrow_mut();
            match event {
                Event::Windows { windows, focused } => {
                    l.windows = windows;
                    l.focused = focused;
                    // Windows' ids can change under the same key, so their dock spots follow.
                    l.send_dock_spots();
                }
                Event::Layer { name, id } => {
                    log::info!("compositor mapped layer {name} as {id}");
                    l.layers.insert(name.clone(), id);
                    match name.as_str() {
                        "bar" => l.send_input(
                            "bar",
                            vec![Area {
                                x: 0,
                                y: 0,
                                w: 1 << 15,
                                h: TOP,
                            }],
                        ),
                        "dock" => {
                            let rects = l.dock_input.clone().unwrap_or_default();
                            l.send_input("dock", rects);
                        }
                        _ => {}
                    }
                }
                Event::Shortcut { name } if name == "search" => {
                    l.searching = true;
                    l.clipboard = false;
                    l.ask(Request::Apps, Waiting::Apps);
                }
                Event::Shortcut { name } if name == "clipboard" => {
                    if l.clipboard {
                        l.set_clipboard(false);
                    } else {
                        l.searching = false;
                        l.clipboard = true;
                        l.ask(Request::Clipboard, Waiting::Clips);
                    }
                }
                Event::Clipboard { clips } => l.got_clips(clips),
                Event::Keys(keys) => {
                    ui::set_keys(keys.primary == Primary::Super, keys.apple_keyboard);
                    l.keys = keys;
                    drop(l);
                    cx.refresh_windows();
                    return self.refresh(cx);
                }
                Event::Look(look) => {
                    drop(l);
                    apply_look(&look, cx);
                    self.live.borrow_mut().system.look = Some(look);
                    return;
                }
                _ => return,
            }
        }
        self.refresh(cx);
    }
}

pub fn run() -> Result<()> {
    let (bridge, inbox) = Bridge::from_env()?;
    let live = Rc::new(RefCell::new(Live {
        bridge,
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
        dock_spots: Vec::new(),
        apps: Vec::new(),
        linux: Vec::new(),
        builtins: Vec::new(),
        system: System::default(),
    }));
    #[cfg(target_os = "linux")]
    let http = innos_http();
    #[cfg(not(target_os = "linux"))]
    let http: Option<std::sync::Arc<dyn http_client::HttpClient>> = None;
    let mut app = application().with_assets(Assets);
    if let Some(http) = http.clone() {
        app = app.with_http_client(http);
    }
    app.run(move |cx: &mut App| {
        ui::set_keys(true, false);
        let dark = std::env::var("INNATICAL_THEME").map_or(true, |t| t != "light");
        let mode = if dark {
            ui::prefs::Mode::Dark
        } else {
            ui::prefs::Mode::Light
        };
        if let Err(error) = ui::init(
            cx,
            ui::prefs::Prefs::new(
                Default::default(),
                mode,
                dark,
                true,
                Rc::new(|_: &str, _: Option<String>| {}),
            ),
        ) {
            log::error!("fonts didn't load: {error}");
        }
        let bar = cx.new(|cx| Bar::new(BarState::default(), cx));
        let dock = cx.new(|_| Dock::new(DockState::default(), |_, _, _| {}));
        let views = Rc::new(Views {
            live: live.clone(),
            dock: dock.clone(),
            bar: bar.clone(),
        });
        live.borrow_mut().builtins = ui::builtins(cx);
        #[cfg(target_os = "linux")]
        if let Some(http) = http.clone() {
            follow_installs(http, live.clone(), views.clone(), cx);
        }

        let for_dock = views.clone();
        let for_bounds = live.clone();
        dock.update(cx, |d, _| {
            *d = Dock::new(DockState::default(), move |event, _, cx| {
                for_dock.on_dock(event, cx)
            });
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

        let (bar_view, dock_view) = (bar.clone(), dock.clone());
        cx.open_window(layer_window("bar"), move |_, _| bar_view)
            .detach_and_log_err(cx);
        cx.open_window(layer_window("dock"), move |_, _| dock_view)
            .detach_and_log_err(cx);

        {
            let mut l = live.borrow_mut();
            l.bridge.send(None, Request::Windows);
            l.ask(Request::System, Waiting::System);
            l.ask(Request::Apps, Waiting::Apps);
            l.ask(Request::Keys, Waiting::Keys);
        }
        cx.spawn(async move |cx| {
            while let Ok(message) = inbox.recv().await {
                cx.update(|cx| views.on_message(message, cx));
            }
        })
        .detach();
    });
    Ok(())
}

#[cfg(target_os = "linux")]
fn innos_http() -> Option<std::sync::Arc<dyn http_client::HttpClient>> {
    match innos_desktop_protocol::channel::Channel::from_env()? {
        Ok(channel) => Some(std::sync::Arc::new(crate::host::ChannelHttp { channel: std::sync::Arc::new(channel) })),
        Err(error) => {
            log::warn!("couldn't use the channel to innos, so installs won't show in the dock: {error}");
            None
        }
    }
}

/// Talks to innos for what's installing, so the dock's apps show their progress and can be paused,
/// stopped or uninstalled; asking the compositor again for its apps whenever what's installed changes.
#[cfg(target_os = "linux")]
fn follow_installs(http: std::sync::Arc<dyn http_client::HttpClient>, live: Rc<RefCell<Live>>, views: Rc<Views>, cx: &mut App) {
    let for_shell = live.clone();
    cx.set_global(ui::Session {
        api: api::Api::new(&format!("http://{}", crate::host::HOST), http),
        host: "localhost".into(),
        reauth: None,
        pick_file: None,
        reload: None,
        shell: Some(Rc::new(move |view, body| {
            if let Ok(request) = serde_json::from_value::<Request>(body) {
                for_shell.borrow().bridge.send(view, request);
            }
            Box::pin(async { Ok(Value::Null) })
        })),
        shell_on: None,
        drops: None,
        view: ui::session::View::Desktop,
    });
    let (for_builtins, refresh) = (live.clone(), views.clone());
    ui::keep_builtins(cx, move |cx| {
        for_builtins.borrow_mut().builtins = ui::builtins(cx);
        refresh.refresh(cx);
    });
    ui::linux::keep(cx, move |cx| {
        let apps = ui::linux::apps(cx);
        let settled = |apps: &[ui::linux::LinuxApp]| apps.iter().filter(|a| a.busy.is_none()).map(|a| a.id.clone()).collect::<Vec<_>>();
        let mut l = live.borrow_mut();
        let changed = settled(&l.linux) != settled(&apps);
        l.linux = apps;
        if changed {
            l.ask(Request::Apps, Waiting::Apps);
        }
        drop(l);
        views.refresh(cx);
    });
}
