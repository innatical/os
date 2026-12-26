use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context as _;
use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, DispatchPhase, Entity, FocusHandle, HitboxBehavior, InputEvent, InteractiveElement,
    IntoElement, KeyDownEvent, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, PlatformInput, Pixels, Point, Render,
    ScrollEvent, SharedString, StatefulInteractiveElement, Styled, Window, canvas, div, point, prelude::FluentBuilder, px, size,
};
use ui::{
    Builtin, DockIcon, FONT, Theme, icon_element,
    parts::{pills, problem, segment, segments},
    prefs::{self, Mode},
    store_icon,
    theme::IconPack,
    widgets::{Size, TextInput, Variant, button, icon_button},
};

use crate::{
    compose,
    fake::Fake,
    scene::{ACCENTS, Scene, Screen, app_of, default_accent},
    stage::Stage,
};

pub const WIDTH: f32 = 320.;
pub const MARGIN: f32 = 24.;
const RAIL: f32 = 52.;
const FRAME: Duration = Duration::from_millis(16);
const REST: Duration = Duration::from_millis(3);

const SIZES: [[(f32, f32); 3]; 2] = [[(620., 900.), (1024., 768.), (1280., 800.)], [(1366., 768.), (1440., 900.), (1920., 1080.)]];
const PLACES: [(&str, &str); 4] = [("default", "Normal"), ("left", "Left"), ("right", "Right"), ("max", "Fill")];
const FOUND: usize = 8;
const WIDTHS: [f32; 5] = [400., 560., 592., 720., 960.];

/// The demo's window: the desktop, zoomed to fit, with its controls beside it.
pub struct Panel {
    scene: Scene,
    /// How big the screen is in the window before zooming, whatever its resolution and scale.
    glass: (f32, f32),
    fake: Arc<Fake>,
    stage: Entity<Stage>,
    search: Entity<TextInput>,
    focus: FocusHandle,
    open: bool,
    waiting: bool,
    /// Whether the mouse is over the desktop, or was when its button went down.
    inside: bool,
    held: bool,
    saved: Option<PathBuf>,
    copied: bool,
    problem: Option<SharedString>,
}

impl Panel {
    pub fn new(scene: Scene, fake: Arc<Fake>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.spawn_in(window, async move |this, cx| {
            let mut start = Instant::now();
            while this.update_in(cx, |this, window, cx| this.tick(window, cx)).is_ok() {
                cx.background_executor().timer(FRAME.saturating_sub(start.elapsed()).max(REST)).await;
                start = Instant::now();
            }
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let this = cx.entity().downgrade();
        let search = cx.new(|cx| {
            let mut field = TextInput::new(cx).placeholder("Find an app").leading("magnifying-glass");
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            });
            field
        });
        Self {
            waiting: !scene.apps.is_empty(),
            stage: cx.new(|cx| Stage::new(&scene, fake.clone(), false, cx)),
            fake,
            search,
            glass: scene.sizes[0],
            scene,
            focus,
            open: true,
            inside: false,
            held: false,
            saved: None,
            copied: false,
            problem: None,
        }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (changed, stale, screen, size, problem) = self.stage.update(cx, |stage, cx| {
            let changed = stage.tick(false, cx);
            (changed, stage.stale(), stage.screen, stage.size, stage.problem.take())
        });
        for picture in stale {
            let _ = window.drop_image(picture);
        }
        if let Some(problem) = problem {
            self.problem = Some(problem);
        }
        if size != self.scene.sizes[0] {
            self.scene.sizes = vec![size];
            cx.notify();
        }
        if screen != self.scene.screen {
            let signed_in = screen == Screen::Home && self.scene.screen != Screen::Lock;
            self.waiting |= signed_in && !self.scene.apps.is_empty();
            self.scene.screen = screen;
            cx.notify();
        }
        self.scene.dark = cx.global::<Theme>().dark;
        self.scene.vivid = cx.global::<Theme>().icons == IconPack::Duo;
        let chosen = self.fake.chosen();
        if chosen != self.scene.installed {
            self.scene.installed = chosen;
            cx.notify();
        }
        if self.waiting {
            let apps = self.scene.apps.clone();
            self.waiting = screen == Screen::Home && !self.stage.update(cx, |stage, cx| stage.arrange(&apps, cx));
        } else if matches!(screen, Screen::Home | Screen::Lock) {
            let apps = self.stage.read(cx).arranged(cx);
            if apps != self.scene.apps {
                self.scene.apps = apps;
                cx.notify();
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn arrange(&self, cx: &mut Context<Self>) {
        self.stage.update(cx, |stage, cx| stage.arrange(&self.scene.apps, cx));
    }

    fn zoom(&self, window: &Window) -> f32 {
        let room = window.viewport_size();
        let (width, height) = self.glass;
        let beside = if self.open { WIDTH } else { RAIL };
        let across = (f32::from(room.width) - beside - MARGIN * 2.) / width;
        let down = (f32::from(room.height) - MARGIN * 2.) / height;
        across.min(down).clamp(0.1, 1.) * width / self.scene.sizes[0].0
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        cx.notify();
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.waiting = self.scene.screen == Screen::Home;
        self.stage.update(cx, |stage, cx| stage.restart(&self.scene, cx));
        cx.notify();
    }

    fn show(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.scene.screen = screen;
        self.waiting = screen == Screen::Home;
        self.stage.update(cx, |stage, cx| stage.show(&self.scene, cx));
        cx.notify();
    }

    fn resize(&mut self, to: (f32, f32), cx: &mut Context<Self>) {
        self.scene.sizes = vec![to];
        self.glass = to;
        self.stage.update(cx, |stage, cx| stage.resize(to, cx));
        cx.notify();
    }

    /// Opens an app, brings it to the front, or closes it when it's already there.
    fn press(&mut self, app: Builtin, cx: &mut Context<Self>) {
        let apps = &mut self.scene.apps;
        match apps.iter().position(|(key, _)| app_of(key) == app.key()) {
            None => apps.push((app.key().to_owned(), "default".to_owned())),
            Some(at) if at + 1 == apps.len() => {
                apps.pop();
            }
            Some(at) => {
                let app = apps.remove(at);
                apps.push(app);
            }
        }
        self.arrange(cx);
        cx.notify();
    }

    fn install(&mut self, id: &str, wanted: bool, cx: &mut Context<Self>) {
        self.fake.install(id, wanted);
        ui::linux::refresh(cx);
        cx.notify();
    }

    fn place(&mut self, place: String, cx: &mut Context<Self>) {
        if let Some((_, at)) = self.scene.apps.last_mut() {
            *at = place;
            self.arrange(cx);
            cx.notify();
        }
    }

    fn widen(&mut self, width: f32, cx: &mut Context<Self>) {
        let (across, down) = self.scene.sizes[0];
        self.place(format!("{}x{}", width.min(across).max(380.), (down - 180.).max(320.)), cx);
    }

    /// How wide the app in front is, once it has a size of its own.
    fn front_width(&self) -> Option<f32> {
        self.scene.apps.last()?.1.split_once('x')?.0.parse().ok()
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.problem = None;
        let stage = self.stage.clone();
        cx.spawn(async move |this, cx| {
            let image = compose::picture(stage, cx).await;
            let save = cx.background_spawn(async move {
                let home = std::env::var_os("HOME").context("there's no home folder to save in")?;
                let name = jiff::Zoned::now().strftime("innos %Y-%m-%d %H.%M.%S.png").to_string();
                let path = PathBuf::from(home).join("Desktop").join(name);
                image?.save(&path)?;
                anyhow::Ok(path)
            });
            let done = save.await;
            let _ = this.update(cx, |this, cx| {
                match done {
                    Ok(path) => this.saved = Some(path),
                    Err(error) => this.problem = Some(format!("{error:#}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.scene.command()));
        self.copied = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn mouse(&self, event: impl InputEvent, cx: &mut Context<Self>) {
        let event = event.to_platform_input();
        self.stage.update(cx, |stage, cx| stage.mouse(event, cx));
    }

    fn desktop(&self, zoom: f32, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (width, height) = self.scene.sizes[0];
        let screen = self.stage.read(cx).element(zoom, cx);
        let (this, focus) = (cx.entity(), self.focus.clone());
        let mouse = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, _| {
                let real = move |at: Point<Pixels>| point((at.x - bounds.origin.x) / zoom, (at.y - bounds.origin.y) / zoom);
                window.on_mouse_event({
                    let (this, hitbox) = (this.clone(), hitbox.clone());
                    move |event: &MouseDownEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                            window.focus(&focus, cx);
                            let event = MouseDownEvent { position: real(event.position), ..event.clone() };
                            this.update(cx, |this, cx| {
                                this.held = true;
                                this.mouse(event, cx);
                            });
                        }
                    }
                });
                window.on_mouse_event({
                    let (this, hitbox) = (this.clone(), hitbox.clone());
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        let over = hitbox.is_hovered(window);
                        if phase == DispatchPhase::Bubble {
                            let event = MouseMoveEvent { position: real(event.position), ..event.clone() };
                            this.update(cx, |this, cx| {
                                let left = this.inside && !over && !this.held;
                                this.inside = over;
                                if left {
                                    this.stage.update(cx, |stage, cx| stage.leave(cx));
                                } else if over || this.held {
                                    this.mouse(event, cx);
                                }
                            });
                        }
                    }
                });
                window.on_mouse_event({
                    let this = this.clone();
                    move |event: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            let event = MouseUpEvent { position: real(event.position), ..event.clone() };
                            this.update(cx, |this, cx| {
                                if std::mem::take(&mut this.held) {
                                    this.mouse(event, cx);
                                }
                            });
                        }
                    }
                });
                window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                        let event = ScrollEvent { position: real(event.position), ..event.clone() };
                        this.update(cx, |this, cx| this.mouse(event, cx));
                    }
                });
            },
        );
        div()
            .id("desktop")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                cx.stop_propagation();
                this.stage.update(cx, |stage, cx| stage.press(event.keystroke.clone(), cx));
            }))
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, cx| {
                this.stage.update(cx, |stage, cx| stage.send_keys(PlatformInput::KeyUp(event.clone()), cx))
            }))
            .on_modifiers_changed(cx.listener(|this, event: &gpui::ModifiersChangedEvent, _, cx| {
                this.stage.update(cx, |stage, cx| stage.send_keys(PlatformInput::ModifiersChanged(event.clone()), cx))
            }))
            .relative()
            .flex_none()
            .w(px(width * zoom))
            .h(px(height * zoom))
            .bg(theme.panel)
            .shadow_lg()
            .child(screen)
            .child(mouse.absolute().inset_0().size_full())
    }

    fn sizes(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut all = div().w_full().flex().flex_col().gap_1();
        for row in SIZES {
            let mut line = segments(theme).w_full();
            for (width, height) in row {
                let name = SharedString::from(format!("{width} × {height}"));
                line = line.child(
                    segment(name.clone(), self.scene.sizes[0] == (width, height), true, theme)
                        .flex_1()
                        .px_0()
                        .text_center()
                        .text_size(px(12.))
                        .on_click(cx.listener(move |this, _, _, cx| this.resize((width, height), cx)))
                        .child(name),
                );
            }
            all = all.child(line);
        }
        all
    }

    fn apps(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let front = self.scene.apps.last().map(|(key, _)| app_of(key).to_owned());
        let mut grid = div().flex().flex_wrap().gap_1();
        for app in Builtin::ALL.into_iter().filter(|app| self.scene.server || *app != Builtin::Deploy) {
            let key = app.key();
            let open = self.scene.apps.iter().any(|(k, _)| app_of(k) == key);
            let first = front.as_deref() == Some(key);
            let hover = theme.hover;
            grid = grid.child(
                div()
                    .id(key)
                    .w(px(66.))
                    .py_2()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .rounded(px(14.))
                    .cursor_pointer()
                    .when(first, |el| el.bg(theme.primary.alpha(0.2)))
                    .when(!first, |el| el.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.press(app, cx)))
                    .child(icon_element(&DockIcon::Builtin(app), 36., theme, cx))
                    .child(div().text_size(px(12.)).text_color(if open { theme.foreground } else { theme.mist }).child(app.name()))
                    .child(div().size(px(4.)).rounded_full().when(open, |el| el.bg(theme.primary))),
            );
        }
        grid
    }

    /// The store's apps that are installed, or the ones that match what's typed. Clicking one
    /// installs or removes it.
    fn installed(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let fake = self.fake.clone();
        let installed = fake.installed();
        let wanted = self.search.read(cx).value().trim().to_lowercase();
        let shown: Vec<&api::LinuxApp> = if wanted.is_empty() {
            installed.iter().filter_map(|id| fake.apps().iter().find(|app| app.id == *id)).collect()
        } else {
            let mut found: Vec<_> = fake.apps().iter().filter(|app| app.name.to_lowercase().contains(&wanted)).collect();
            found.sort_by_key(|app| !app.name.to_lowercase().starts_with(&wanted));
            found.truncate(FOUND);
            found
        };
        let note = match (shown.is_empty(), wanted.is_empty()) {
            (true, true) => "Find an app to install it.",
            (true, false) => "The store has no app like that.",
            (false, true) => "Click an app to remove it.",
            (false, false) => "Click an app to install or remove it.",
        };
        let mut grid = div().flex().flex_wrap().gap_1();
        for app in shown {
            let on = installed.contains(&app.id);
            let (id, hover) = (app.id.clone(), theme.hover);
            grid = grid.child(
                div()
                    .id(SharedString::from(app.id.clone()))
                    .w(px(66.))
                    .py_2()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .rounded(px(14.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.install(&id, !on, cx)))
                    .child(store_icon(app, 36., None, theme, cx))
                    .child(
                        div()
                            .w_full()
                            .px_1()
                            .text_center()
                            .text_size(px(12.))
                            .text_color(if on { theme.foreground } else { theme.mist })
                            .truncate()
                            .child(app.name.clone()),
                    )
                    .child(div().size(px(4.)).rounded_full().when(on, |el| el.bg(theme.primary))),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.search.clone())
            .child(grid)
            .child(div().text_size(px(13.)).text_color(theme.mist).child(note))
    }

    fn front(&self, place: &str, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut places = segments(theme).id("places");
        for (at, name) in PLACES {
            places = places.child(
                segment(name, place == at, true, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.place(at.to_owned(), cx)))
                    .child(name),
            );
        }
        let width = self.front_width();
        let mut widths = segments(theme).id("widths");
        for at in WIDTHS {
            widths = widths.child(
                segment(SharedString::from(at.to_string()), width == Some(at), true, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.widen(at, cx)))
                    .child(at.to_string()),
            );
        }
        let nudge = |label: &'static str, by: f32| {
            button(label, label, Variant::Outline, Size::Small, theme)
                .px_2()
                .on_click(cx.listener(move |this, _, _, cx| this.widen(this.front_width().unwrap_or(720.) + by, cx)))
        };
        let exact = div()
            .flex()
            .items_center()
            .gap_1()
            .child(nudge("−10", -10.))
            .child(nudge("−1", -1.))
            .child(div().w(px(72.)).text_center().text_size(px(14.)).child(width.map_or("Auto".to_owned(), |w| format!("{w} px"))))
            .child(nudge("+1", 1.))
            .child(nudge("+10", 10.));
        div().flex().flex_col().items_start().gap_2().child(places).child(widths).child(exact)
    }

    fn controls(&self, zoom: f32, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity().downgrade();
        let edition = pills("edition", self.scene.server, &[(false, "Desktop"), (true, "Server")], theme, {
            let this = this.clone();
            move |server, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.scene.server = server;
                    if server && this.scene.screen.desktop_only() {
                        this.scene.screen = Screen::Home;
                    }
                    this.restart(cx);
                });
            }
        });
        let show = {
            let this = this.clone();
            move |screen, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| this.show(screen, cx));
            }
        };
        let screens = [(Screen::Home, "Home"), (Screen::SignIn, "Sign in"), (Screen::Setup, "Setup")];
        let own = [(Screen::Lock, "Lock"), (Screen::RecoveryKey, "New recovery key")];
        let unlock = [(Screen::Unlock, "Disk password"), (Screen::UnlockKey, "Recovery key")];
        let hint = match self.scene.screen {
            Screen::Unlock => Some("The password is “demo”. Get it wrong five times to be offered the recovery key."),
            Screen::UnlockKey => Some("Any eight different words from our list work. Use one twice to see it fail."),
            _ => None,
        };
        let screen = div()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .child(pills("screen", self.scene.screen, &screens, theme, show.clone()))
            .when(!self.scene.server, |el| {
                el.child(pills("desktop-screen", self.scene.screen, &own, theme, show.clone()))
                    .child(pills("unlock-screen", self.scene.screen, &unlock, theme, show))
            })
            .children(hint.map(|hint| div().text_size(px(13.)).text_color(theme.mist).child(hint)));

        let (width, height) = self.scene.sizes[0];
        let note = format!("{width} × {height}, shown at {}%", (zoom * 100.).round());
        let size = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.sizes(theme, cx))
            .child(div().text_size(px(13.)).text_color(theme.mist).child(note));

        let mode = pills("mode", theme.dark, &[(true, "Dark"), (false, "Light")], theme, {
            let this = this.clone();
            move |dark, _, cx| {
                prefs::set_mode(if dark { Mode::Dark } else { Mode::Light }, cx);
                let _ = this.update(cx, |this, _| this.scene.dark = dark);
            }
        });
        let packs = [(IconPack::Paper, "Default icons"), (IconPack::Duo, "Vivid icons")];
        let icons = pills("icons", theme.icons, &packs, theme, |pack, _, cx| {
            prefs::set_look(|look| look.icons = if pack == IconPack::Duo { "duo" } else { "paper" }.into(), cx);
        });
        let accent = if self.scene.accent.is_empty() { default_accent(self.scene.server) } else { &self.scene.accent };
        let mut accents = div().flex().gap(px(6.));
        for name in ACCENTS {
            let this = this.clone();
            accents = accents.child(
                div()
                    .id(name)
                    .size(px(22.))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(ui::Accent::named(name).color)
                    .border_2()
                    .border_color(theme.foreground.alpha(if name == accent { 1. } else { 0. }))
                    .on_click(move |_, _, cx| {
                        prefs::set_look(|look| look.accent = name.into(), cx);
                        let _ = this.update(cx, |this, _| this.scene.accent = name.into());
                    }),
            );
        }
        let look = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().flex().items_center().justify_between().child(mode).child(accents))
            .child(div().flex().child(icons));

        let home = self.scene.screen == Screen::Home;
        let installed = (home && !self.scene.server).then(|| group("Installed from the store", theme, self.installed(theme, cx)));
        let apps = home.then(|| group("Apps", theme, self.apps(theme, cx)));
        let front = self.scene.apps.last().filter(|_| home).and_then(|(key, place)| {
            let app = Builtin::ALL.into_iter().find(|app| app.key() == app_of(key))?;
            Some(group(app.name(), theme, self.front(place, theme, cx)))
        });
        div()
            .id("controls")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_5()
            .pb_5()
            .flex()
            .flex_col()
            .gap_5()
            .child(group("Edition", theme, div().flex().child(edition)))
            .child(group("Screen", theme, div().flex().child(screen)))
            .child(group("Size", theme, size))
            .child(group("Look", theme, look))
            .children(apps)
            .children(front)
            .children(installed)
    }

    fn side(&self, zoom: f32, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let side = div()
            .w(px(if self.open { WIDTH } else { RAIL }))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(theme.panel)
            .border_l_1()
            .border_color(theme.foreground.alpha(0.1));
        let glyph = if self.open { "chevron-right" } else { "chevron-left" };
        let toggle = icon_button("toggle", glyph, theme).on_click(cx.listener(|this, _, _, cx| this.toggle(cx)));
        if !self.open {
            return side.items_center().py_3().child(toggle).into_any_element();
        }
        let save = button("save", "Save picture", Variant::Primary, Size::Default, theme).on_click(cx.listener(|this, _, _, cx| this.save(cx)));
        let copy = button("copy", if self.copied { "Copied" } else { "Copy command" }, Variant::Outline, Size::Default, theme)
            .on_click(cx.listener(|this, _, _, cx| this.copy(cx)));
        let saved = self.saved.clone().map(|path| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .text_size(px(13.))
                .text_color(theme.mist)
                .child("Saved to your desktop.")
                .child(ui::parts::link("reveal", "Show it", theme).on_click(move |_, _, cx| cx.reveal_path(&path)))
        });
        let head = div()
            .flex_none()
            .pl_5()
            .pr_3()
            .py_3()
            .flex()
            .items_center()
            .justify_between()
            .child(ui::parts::display(20., 28.).child("Controls"))
            .child(toggle);
        let foot = div()
            .flex_none()
            .px_5()
            .py_3()
            .flex()
            .flex_col()
            .gap_2()
            .border_t_1()
            .border_color(theme.foreground.alpha(0.1))
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .children(saved)
            .child(div().flex().gap_2().child(save).child(copy));
        side.child(head).child(self.controls(zoom, theme, cx)).child(foot).into_any_element()
    }
}

fn group<E: IntoElement>(title: &'static str, theme: &Theme, body: E) -> impl IntoElement + use<E> {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_size(px(12.)).text_color(theme.mist).child(title.to_uppercase()))
        .child(body)
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let zoom = self.zoom(window);
        div()
            .size_full()
            .flex()
            .font_family(FONT)
            .text_color(theme.foreground)
            .bg(theme.panel)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .bg(theme.foreground.alpha(0.06))
                    .child(self.desktop(zoom, &theme, cx)),
            )
            .child(self.side(zoom, &theme, cx))
    }
}

/// The smallest window that still has room for the controls.
pub fn smallest() -> gpui::Size<Pixels> {
    size(px(WIDTH * 2. + MARGIN * 2.), px(480.))
}

#[cfg(test)]
mod tests {
    use gpui::{HeadlessAppContext, Keystroke, Modifiers, MouseButton, WindowHandle};

    use super::*;

    fn settle(cx: &mut HeadlessAppContext, window: WindowHandle<Panel>) {
        for _ in 0..12 {
            cx.run_until_parked();
            cx.advance_clock(Duration::from_millis(100));
            cx.update_window(window.into(), |_, window, _| window.refresh()).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        cx.run_until_parked();
    }

    fn click(cx: &mut HeadlessAppContext, window: WindowHandle<Panel>, x: f32, y: f32) {
        let (position, button, modifiers) = (point(px(x), px(y)), MouseButton::Left, Modifiers::default());
        for event in [
            MouseMoveEvent { position, modifiers, pressed_button: None }.to_platform_input(),
            MouseDownEvent { position, modifiers, button, click_count: 1, first_mouse: false }.to_platform_input(),
            MouseUpEvent { position, modifiers, button, click_count: 1 }.to_platform_input(),
        ] {
            cx.update_window(window.into(), |_, window, cx| window.dispatch_event(event, cx)).unwrap();
            cx.run_until_parked();
        }
        settle(cx, window);
    }

    #[test]
    fn clicks_land_on_the_zoomed_desktop() {
        let apps = vec![("files".into(), "left".into()), ("secrets".into(), "right".into())];
        let scene = Scene { apps, ..Default::default() };
        let fake = Fake::new(&scene, true).unwrap();
        let text = Arc::new(gpui::NoopTextSystem::new());
        let mut cx = HeadlessAppContext::with_platform(text, Arc::new(ui::Assets), gpui_platform::current_headless_renderer);
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::scene::setup(&scene, &fake, cx)
        })
        .unwrap();
        let (width, height) = (640. + WIDTH + MARGIN * 2., 400. + MARGIN * 2.);
        let window =
            cx.open_window(size(px(width), px(height)), |window, cx| cx.new(|cx| Panel::new(scene, fake, window, cx))).unwrap();
        settle(&mut cx, window);
        let open = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| window.update(cx, |panel, _, _| panel.scene.apps.iter().map(|(app, _)| app.clone()).collect::<Vec<_>>()).unwrap())
        };
        assert_eq!(open(&mut cx), ["files", "secrets"]);

        let (close_x, close_y) = (1241., 65.);
        click(&mut cx, window, MARGIN + close_x / 2., MARGIN + close_y / 2.);
        assert_eq!(open(&mut cx), ["files"]);

        let on_home = |cx: &mut HeadlessAppContext| cx.update(|cx| ui::linux::apps(cx).into_iter().map(|app| app.id).collect::<Vec<_>>());
        assert_eq!(on_home(&mut cx), ["org.mozilla.firefox", "org.blender.Blender"]);
        cx.update(|cx| {
            window.update(cx, |panel, _, cx| {
                panel.install("org.mozilla.firefox", false, cx);
                panel.install("org.videolan.VLC", true, cx);
            })
        })
        .unwrap();
        settle(&mut cx, window);
        assert_eq!(on_home(&mut cx), ["org.blender.Blender", "org.videolan.VLC"]);
        cx.update(|cx| prefs::set_look(|look| look.icons = "duo".into(), cx));
        settle(&mut cx, window);
        let command = cx.update(|cx| window.update(cx, |panel, _, _| panel.scene.command()).unwrap());
        assert!(command.contains("--vivid"), "{command}");
        assert!(command.contains("--installed org.blender.Blender,org.videolan.VLC"), "{command}");

        cx.update(|cx| window.update(cx, |panel, _, cx| panel.resize((1920., 1080.), cx)).unwrap());
        settle(&mut cx, window);
        let seen = cx.update(|cx| window.update(cx, |panel, _, cx| panel.stage.read(cx).home.picture.clone().unwrap()).unwrap()).size(0);
        assert_eq!(seen.width.0 * 1080, seen.height.0 * 1920);

        let shown = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| window.update(cx, |panel, window, _| (panel.scene.sizes[0], panel.zoom(window) * panel.scene.sizes[0].0)).unwrap())
        };
        let (_, before) = shown(&mut cx);
        cx.update(|cx| {
            let ask = cx.global::<ui::session::Session>().compositor.clone().unwrap();
            drop(ask(None, serde_json::json!({ "type": "set_display", "name": "eDP-1", "scale": 1.0 })));
        });
        settle(&mut cx, window);
        let (size, after) = shown(&mut cx);
        assert_eq!(size, (2880., 1620.));
        assert!((before - after).abs() < 0.01);

        cx.update(|cx| window.update(cx, |panel, _, cx| panel.show(Screen::Lock, cx)).unwrap());
        settle(&mut cx, window);
        assert!(cx.update(|cx| window.update(cx, |panel, _, cx| panel.stage.read(cx).locked).unwrap()));
        cx.update(|cx| window.update(cx, |panel, _, cx| panel.show(Screen::Home, cx)).unwrap());
        settle(&mut cx, window);
        assert_eq!(open(&mut cx), ["files"]);

        let screen = |cx: &mut HeadlessAppContext| cx.update(|cx| window.update(cx, |panel, _, _| panel.scene.screen).unwrap());
        cx.update(|cx| window.update(cx, |panel, _, cx| panel.show(Screen::RecoveryKey, cx)).unwrap());
        settle(&mut cx, window);
        assert_eq!(screen(&mut cx), Screen::RecoveryKey);
        for up in 0..20 {
            if screen(&mut cx) == Screen::RecoveryKey {
                click(&mut cx, window, MARGIN + 320., MARGIN + 300. - up as f32 * 8.);
            }
        }
        assert_eq!(screen(&mut cx), Screen::Home, "“Not now” didn't go to the home screen");

        let enter = |cx: &mut HeadlessAppContext, text: &str| {
            let letters = text.chars().map(|c| Keystroke { key: c.to_string(), key_char: Some(c.to_string()), ..Default::default() });
            for key in letters.chain([Keystroke { key: "enter".into(), ..Default::default() }]) {
                cx.update(|cx| window.update(cx, |panel, _, cx| panel.stage.update(cx, |stage, cx| stage.press(key, cx))).unwrap());
            }            for _ in 0..3 {
                settle(cx, window);
            }
        };
        cx.update(|cx| window.update(cx, |panel, _, cx| panel.show(Screen::UnlockKey, cx)).unwrap());
        settle(&mut cx, window);
        enter(&mut cx, &["candle"; 8].join(" "));
        assert_eq!(screen(&mut cx), Screen::UnlockKey);
        cx.update(|cx| window.update(cx, |panel, _, cx| panel.show(Screen::UnlockKey, cx)).unwrap());
        settle(&mut cx, window);
        enter(&mut cx, crate::fake::RECOVERY_KEY);
        assert_eq!(screen(&mut cx), Screen::RecoveryKey);
        cx.update(|cx| window.update(cx, |panel, _, cx| panel.show(Screen::Unlock, cx)).unwrap());
        settle(&mut cx, window);
        enter(&mut cx, "demo");
        assert_eq!(screen(&mut cx), Screen::Home);
        settle(&mut cx, window);
        assert_eq!(open(&mut cx), ["files"]);
    }
}
