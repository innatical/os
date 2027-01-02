use std::rc::Rc;

use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, SharedString, Styled, StyledImage, Window,
    div, prelude::FluentBuilder, px,
};
use serde_json::{Value, json};

use crate::{
    FONT, apps, data,
    dialog::Dialogs,
    dock::DockIcon,
    compositor,
    wm::{BAR, Chrome, Opened, RADIUS, Standalone, WindowManager},
};

fn standalone(view: Option<u32>) -> Standalone {
    Standalone { max: false, square: false, fullscreen: false, child: false, mac: false, tint: None, act: Rc::new(move |body, cx| compositor::send_as(view, body, cx)) }
}

const REPORTING: [&str; 3] = ["files", "settings", "manual"];

pub struct StandaloneWindow {
    wm: Entity<WindowManager>,
    dialogs: Entity<Dialogs>,
    menus: Entity<crate::context_menu::ContextMenus>,
    key: String,
    route: String,
    ready_sent: bool,
    view: Option<u32>,
}

impl StandaloneWindow {
    pub fn new(key: String, route: String, view: Option<u32>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        compositor::set_view(window, view, cx);
        let wm = cx.new(|_| {
            let mut wm = WindowManager::new(Rc::new(apps::open));
            wm.standalone = Some(standalone(view));
            wm
        });
        let dialogs = cx.new(|_| Dialogs::default());
        crate::dialog::register(&dialogs, cx);
        let menus = cx.new(|_| crate::context_menu::ContextMenus::default());
        crate::context_menu::register(&menus, cx);
        crate::data::track_jobs(cx);
        crate::sync::start(cx);
        let native = data::query::<data::Native>(cx);
        cx.observe_in(&native, window, |this, _, window, cx| this.open(window, cx)).detach();
        compositor::listen_as(view, cx, |this: &mut Self, event: &Value, cx| match event["type"].as_str() {
            Some("state") => {
                this.wm.update(cx, |wm, cx| {
                    if let Some(standalone) = wm.standalone.as_mut() {
                        standalone.adopt(event);
                    }
                    cx.notify();
                });
            }
            Some("route") => {
                let route = event["route"].as_str().unwrap_or("/").to_owned();
                // These report where they are, so opening one plainly just brings it forward.
                if REPORTING.contains(&this.key.as_str()) && route == "/" {
                    return;
                }
                this.route = route;
                crate::dialog::register(&this.dialogs, cx);
                crate::context_menu::register(&this.menus, cx);
                this.wm.update(cx, |wm, cx| {
                    wm.windows.clear();
                    cx.notify();
                });
                cx.notify();
            }
            _ => {}
        });
        crate::desktop::listen_drops(
            cx,
            |this: &mut Self, _, _, picked, _, cx| {
                let view = this.wm.read(cx).windows.first().map(|w| w.view.clone());
                if let Some(view) = view {
                    apps::receive_files(&view, picked, cx);
                }
            },
            window,
        );
        let mut this = Self { wm, dialogs, menus, key, route, ready_sent: false, view };
        this.open(window, cx);
        this
    }

    fn target(&self) -> String {
        if self.key == "picker" || self.key == "permission" {
            return format!("{}#{}", self.key, self.route);
        }
        if (self.key.starts_with("app/") || REPORTING.contains(&self.key.as_str())) && self.route != "/" {
            format!("{}#{}", self.key, self.route)
        } else {
            self.key.clone()
        }
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.wm.read(cx).windows.is_empty() {
            return;
        }
        let target = self.target();
        self.wm.update(cx, |wm, cx| wm.open(&target, window, cx));
        let opened = !self.wm.read(cx).windows.is_empty();
        let waiting = self.key.starts_with("app/") && data::query_ref::<data::Native>(cx).is_none();
        if !opened && !waiting {
            compositor::send_as(self.view, json!({ "type": "close" }), cx);
        }
    }
}

impl Render for StandaloneWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.wm.read(cx).windows.is_empty() {
            self.open(window, cx);
        }
        // The compositor holds the window back until it has drawn its app, then animates it in.
        if !self.ready_sent && !self.wm.read(cx).windows.is_empty() {
            self.ready_sent = true;
            let view = self.view;
            window.on_next_frame(move |_, cx| compositor::send_as(view, json!({ "type": "ready" }), cx));
        }
        div()
            .size_full()
            .relative()
            .font_family(FONT)
            .map(|el| crate::desktop::claim_dialogs(el, &self.dialogs, &self.menus))
            .child(div().absolute().inset_0().child(self.wm.clone()))
            .child(div().absolute().inset_0().child(self.menus.clone()))
            .child(div().absolute().inset_0().child(self.dialogs.clone()))
    }
}

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub struct FrameView {
    wm: Entity<WindowManager>,
    reported: Option<(f32, f32, bool)>,
    view: Option<u32>,
}

impl FrameView {
    pub fn new(view: Option<u32>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let blank = cx.new(|_| Blank);
        let wm = cx.new(|_| {
            let opened = Rc::new(move |_: &str, _: &mut Window, _: &mut gpui::App| {
                Some(Opened {
                    title: "App".into(),
                    icon: DockIcon::App { name: "App".into(), image: None, glyph: false, hue: None },
                    view: blank.clone().into(),
                    chrome: Some(Chrome { toolbar: blank.clone().into(), scrolls: Vec::new(), stacks: false }),
                    tools: None,
                })
            });
            let mut wm = WindowManager::new(opened);
            wm.standalone = Some(standalone(view));
            wm
        });
        wm.update(cx, |wm, cx| wm.open("frame", window, cx));
        cx.observe(&wm, |_, _, cx| cx.notify()).detach();
        let frame = compositor::request_as(view, json!({ "type": "frame" }), cx);
        cx.spawn(async move |this, cx| {
            if let Ok(now) = frame.await {
                let _ = this.update(cx, |this, cx| this.adopt(&now, cx));
            }
        })
        .detach();
        compositor::listen_as(view, cx, |this: &mut Self, event: &Value, cx| {
            if event["type"].as_str() == Some("frame") {
                this.adopt(event, cx);
            }
        });
        Self { wm, reported: None, view }
    }

    fn adopt(&mut self, frame: &Value, cx: &mut Context<Self>) {
        if !frame.is_object() {
            return;
        }
        let text = |key: &str| frame[key].as_str().filter(|t| !t.is_empty());
        let title: SharedString = text("name")
            .or_else(|| text("title"))
            .or_else(|| text("app_id"))
            .unwrap_or("App")
            .to_owned()
            .into();
        self.wm.update(cx, |wm, cx| {
            if let Some(win) = wm.windows.first_mut() {
                win.title = title;
            }
            if let Some(standalone) = wm.standalone.as_mut() {
                standalone.adopt(frame);
            }
            cx.notify();
        });
    }
}

impl Render for FrameView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let size = (f32::from(viewport.width), f32::from(viewport.height));
        if size.0 <= 0.0 {
            window.request_animation_frame();
        } else {
            let arranging = self.wm.read(cx).arrange.is_some();
            if self.reported != Some((size.0, size.1, arranging)) {
                self.reported = Some((size.0, size.1, arranging));
                let h = if arranging { size.1 } else { BAR };
                compositor::send_as(self.view, json!({ "type": "input", "rects": [{ "x": 0, "y": 0, "w": size.0.ceil() as i32, "h": h.ceil() as i32 }] }), cx);
            }
        }
        div().size_full().font_family(FONT).child(self.wm.clone())
    }
}

const MAC: bool = cfg!(target_os = "macos");

pub struct MockWindow {
    wm: Entity<WindowManager>,
    dialogs: Entity<Dialogs>,
    menus: Entity<crate::context_menu::ContextMenus>,
}

impl MockWindow {
    pub fn new(key: &str, section: Option<&str>, act: Rc<dyn Fn(Value, &mut gpui::App)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let wm = cx.new(|_| {
            let mut wm = WindowManager::new(Rc::new(apps::open));
            wm.standalone = Some(Standalone { mac: MAC, square: MAC, act, ..standalone(None) });
            wm
        });
        wm.update(cx, |wm, cx| wm.open(key, window, cx));
        if let Some(section) = section
            && let Some(settings) = wm.read(cx).windows.first().and_then(|w| w.view.clone().downcast::<apps::settings::Settings>().ok())
        {
            settings.update(cx, |settings, cx| settings.show(section, cx));
        }
        let dialogs = cx.new(|_| Dialogs::default());
        crate::dialog::register(&dialogs, cx);
        data::track_jobs(cx);
        crate::sync::start(cx);
        let menus = cx.new(|_| crate::context_menu::ContextMenus::default());
        crate::context_menu::register(&menus, cx);
        Self { wm, dialogs, menus }
    }
}

impl Render for MockWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<crate::theme::Theme>();
        let (max, fullscreen) = (window.is_maximized(), window.is_fullscreen());
        self.wm.update(cx, |wm, _| {
            if let Some(standalone) = wm.standalone.as_mut() {
                standalone.max = max;
                standalone.fullscreen = fullscreen;
            }
        });
        let root = div().size_full().relative().font_family(FONT);
        let root = if MAC {
            root.bg(theme.panel)
        } else {
            let wallpaper = crate::wallpaper::thumbnail(cx);
            root.child(gpui::img(wallpaper).absolute().inset_0().size_full().object_fit(gpui::ObjectFit::Cover)).child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(RADIUS))
                    .circular_corners()
                    .bg(theme.panel)
                    .border_1()
                    .border_color(theme.foreground.alpha(0.1)),
            )
        };
        root
            .child(div().absolute().inset_0().child(self.wm.clone()))
            .child(div().absolute().inset_0().child(self.menus.clone()))
            .child(div().absolute().inset_0().child(self.dialogs.clone()))
    }
}
