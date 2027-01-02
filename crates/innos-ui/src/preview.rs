use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, Styled, Window, div, linear_color_stop, linear_gradient,
};

use crate::{
    FONT,
    bar::{Bar, BarState},
    dock::{Dock, DockEvent, DockIcon, DockState, DockWindow, SearchItem},
    icon::Builtin,
    theme::{Accent, Theme},
};

const ACCENTS: [Accent; 5] = [
    Accent::INNDIGO,
    Accent::EMBER,
    Accent::MOSS,
    Accent::PLUM,
    Accent::GRAPHITE,
];

pub struct Preview {
    bar: Entity<Bar>,
    dock: Entity<Dock>,
    focus: FocusHandle,
    accent: usize,
}

fn sample_windows() -> Vec<DockWindow> {
    [
        Builtin::Files,
        Builtin::Store,
        Builtin::System,
        Builtin::Settings,
    ]
    .into_iter()
    .map(|icon| DockWindow::window(icon.key().into(), icon.name().into(), DockIcon::Builtin(icon), false))
    .collect()
}

impl Preview {
    pub fn new(host: Option<&str>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let bar = cx.new(|cx| {
            Bar::new(
                BarState {
                    host: host.map(Into::into),
                    at_home: true,
                    ..Default::default()
                },
                cx,
            )
        });
        let windows = sample_windows();
        let items = Builtin::ALL
            .into_iter()
            .map(|app| SearchItem {
                key: app.key().into(),
                name: app.name().into(),
                icon: DockIcon::Builtin(app),
                linux: None,
            })
            .collect();
        let state = DockState {
            front: Some(windows[0].key.clone()),
            windows,
            items,
            ..Default::default()
        };
        let dock = cx.new(|_| Dock::new(state, |_, _, _| {}));
        let handle = dock.downgrade();
        dock.update(cx, |dock, _| {
            *dock = Dock::new(dock.state().clone(), move |event, _, cx| {
                let _ = handle.update(cx, |dock, cx| {
                    let mut state = dock.state().clone();
                    match event {
                        DockEvent::Activate { key, front } => {
                            if let Some(win) = state.windows.iter_mut().find(|w| w.key == key) {
                                win.minimized = front;
                            }
                            state.front = if front { None } else { Some(key) };
                        }
                        DockEvent::Search => state.searching = true,
                        DockEvent::CloseSearch => state.searching = false,
                        DockEvent::Open { key } => {
                            state.searching = false;
                            if !state.windows.iter().any(|w| w.key == key) {
                                if let Some(item) = state.items.iter().find(|i| i.key == key) {
                                    state.windows.push(DockWindow::window(
                                        key.clone(),
                                        item.name.clone(),
                                        item.icon.clone(),
                                        false,
                                    ));
                                }
                            }
                            state.front = Some(key);
                        }
                        DockEvent::Install => state.live = false,
                        DockEvent::CloseClipboard | DockEvent::UseClip { .. } => state.clipboard = false,
                        DockEvent::PinClip { id, pinned } => {
                            if let Some(clip) = state.clips.iter_mut().find(|c| c.id == id) {
                                clip.pinned = pinned;
                            }
                        }
                        DockEvent::RemoveClip { id } => state.clips.retain(|c| c.id != id),
                        DockEvent::ClearClips => state.clips.retain(|c| c.pinned),
                        DockEvent::Pin { .. }
                        | DockEvent::Unpin { .. }
                        | DockEvent::OpenAt { .. }
                        | DockEvent::OpenFile { .. }
                        | DockEvent::ShowInFiles { .. }
                        | DockEvent::Close { .. }
                        | DockEvent::Menu { .. } => {}
                    }
                    dock.set_state(state, cx);
                });
            });
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            bar,
            dock,
            focus,
            accent: 0,
        }
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "d" | "a" => {
                let theme = *cx.global::<Theme>();
                if key == "a" {
                    self.accent = (self.accent + 1) % ACCENTS.len();
                }
                let dark = if key == "d" { !theme.dark } else { theme.dark };
                crate::theme::set(Theme::new(ACCENTS[self.accent], dark), cx);
                cx.refresh_windows();
            }
            "h" | "l" | "w" => self.dock.update(cx, |dock, cx| {
                let mut state = dock.state().clone();
                match key {
                    "h" => state.hidden = !state.hidden,
                    "l" => state.live = !state.live,
                    _ if state.windows.is_empty() => state.windows = sample_windows(),
                    _ => state.windows.clear(),
                }
                dock.set_state(state, cx);
            }),
            "v" => self.dock.update(cx, |dock, cx| {
                let mut state = dock.state().clone();
                state.clipboard = !state.clipboard;
                state.searching = false;
                state.clip_history = true;
                if state.clips.is_empty() {
                    state.clips = sample_clips();
                }
                dock.set_state(state, cx);
            }),
            "u" => self.bar.update(cx, |bar, cx| {
                let mut state = bar.state().clone();
                state.under_bar = !state.under_bar;
                bar.set_state(state, cx);
            }),
            _ => {}
        }
    }
}

fn sample_clips() -> Vec<crate::ClipItem> {
    let now = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let files = Some(("Files".into(), DockIcon::Builtin(Builtin::Files)));
    let clip = |id, text: &str, minutes: u64, pinned, app: Option<(gpui::SharedString, DockIcon)>| crate::ClipItem {
        id,
        text: Some(text.to_owned().into()),
        image: None,
        picture: None,
        pinned,
        copied: now - minutes * 60_000,
        app,
    };
    vec![
        clip(1, "https://innatical.com/docs/desktop/clipboard", 0, false, None),
        crate::ClipItem {
            id: 2,
            text: None,
            image: Some((1920, 1080)),
            picture: None,
            pinned: false,
            copied: now - 4 * 60_000,
            app: None,
        },
        clip(3, "fn main() {\n    println!(\"hello from the clipboard\");\n}", 12, false, files.clone()),
        clip(4, "Wi-Fi password for the studio: ask Sam", 60 * 3, true, None),
        clip(5, "Meeting notes\n- ship the clipboard\n- shortcut key setting\n- test on the PC", 60 * 30, false, files),
    ]
}

impl Focusable for Preview {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let (top, bottom) = theme.sky();
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .relative()
            .font_family(FONT)
            .bg(linear_gradient(
                180.,
                linear_color_stop(top, 0.),
                linear_color_stop(bottom, 1.),
            ))
            .child(div().absolute().inset_0().child(self.dock.clone()))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h_10()
                    .child(self.bar.clone()),
            )
    }
}
