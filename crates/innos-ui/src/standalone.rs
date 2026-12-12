use std::rc::Rc;

use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, SharedString, Styled, Window,
    div,
};
use serde_json::{Value, json};

use crate::{
    FONT, apps, data,
    dialog::Dialogs,
    dock::DockIcon,
    shell,
    wm::{BAR, Chrome, Opened, Standalone, WindowManager},
};

fn standalone(view: Option<u32>, frame: bool) -> Standalone {
    Standalone { max: false, frame, act: Rc::new(move |body, cx| shell::send_as(view, body, cx)) }
}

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
        let wm = cx.new(|_| {
            let mut wm = WindowManager::new(Rc::new(apps::open));
            wm.standalone = Some(standalone(view, false));
            wm
        });
        let dialogs = cx.new(|_| Dialogs::default());
        crate::dialog::register(&dialogs, cx);
        let menus = cx.new(|_| crate::context_menu::ContextMenus::default());
        crate::context_menu::register(&menus, cx);
        crate::data::track_jobs(cx);
        let native = data::query::<data::Native>(cx);
        cx.observe_in(&native, window, |this, _, window, cx| this.open(window, cx)).detach();
        shell::listen_as(view, cx, |this: &mut Self, event: &Value, cx| match event["type"].as_str() {
            Some("state") => {
                let max = event["max"].as_bool().unwrap_or(false);
                this.wm.update(cx, |wm, cx| {
                    if let Some(standalone) = wm.standalone.as_mut() {
                        standalone.max = max;
                    }
                    cx.notify();
                });
            }
            Some("route") => {
                this.route = event["route"].as_str().unwrap_or("/").to_owned();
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
        if self.key == "picker" {
            return format!("picker#{}", self.route);
        }
        if self.key.starts_with("app/") && self.route != "/" {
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
            shell::send_as(self.view, json!({ "type": "close" }), cx);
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
            window.on_next_frame(move |_, cx| shell::send_as(view, json!({ "type": "ready" }), cx));
        }
        div()
            .size_full()
            .relative()
            .font_family(FONT)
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
                    chrome: Some(Chrome { toolbar: blank.clone().into(), scrolls: Vec::new() }),
                })
            });
            let mut wm = WindowManager::new(opened);
            wm.standalone = Some(standalone(view, true));
            wm
        });
        wm.update(cx, |wm, cx| wm.open("frame", window, cx));
        cx.observe(&wm, |_, _, cx| cx.notify()).detach();
        let frame = shell::request_as(view, json!({ "type": "frame" }), cx);
        cx.spawn(async move |this, cx| {
            if let Ok(now) = frame.await {
                let _ = this.update(cx, |this, cx| this.adopt(&now, cx));
            }
        })
        .detach();
        shell::listen_as(view, cx, |this: &mut Self, event: &Value, cx| {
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
        let title: SharedString = frame["title"]
            .as_str()
            .filter(|t| !t.is_empty())
            .or_else(|| frame["app_id"].as_str())
            .unwrap_or("App")
            .to_owned()
            .into();
        let max = frame["max"].as_bool().unwrap_or(false);
        self.wm.update(cx, |wm, cx| {
            if let Some(win) = wm.windows.first_mut() {
                win.title = title;
            }
            if let Some(standalone) = wm.standalone.as_mut() {
                standalone.max = max;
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
                shell::send_as(self.view, json!({ "type": "input", "rects": [{ "x": 0, "y": 0, "w": size.0.ceil() as i32, "h": h.ceil() as i32 }] }), cx);
            }
        }
        div().size_full().font_family(FONT).child(self.wm.clone())
    }
}
