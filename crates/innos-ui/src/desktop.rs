use std::rc::Rc;

use gpui::{
    AnimationExt, AnyElement, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, SharedString, Styled, Window, div, prelude::FluentBuilder,
};

use crate::{
    FONT, apps, motion,
    backdrop::backdrop,
    bar::{Bar, BarState},
    dock::{Dock, DockEvent, DockState, DockWindow, SearchItem},
    home::{HomeScreen, editing_buttons},
    launch::{self, Go},
    session::{Session, View},
    shell,
    standalone::{FrameView, StandaloneWindow},
    installer::Installer,
    greeter::Greeter,
    server_setup::{ServerSetup, Start},
    signin::SignIn,
    welcome::Welcome,
    theme::Theme,
    wm::{Layout, WindowManager},
};

type Persist = Rc<dyn Fn(Option<String>)>;

enum Phase {
    Loading,
    SignIn(Entity<SignIn>),
    Greeter(Entity<Greeter>),
    Welcome(Entity<Welcome>),
    ServerSetup(Entity<ServerSetup>),
    Installer(Entity<Installer>),
    Window(Entity<StandaloneWindow>),
    Frame(Entity<FrameView>),
    Home(Entity<Home>),
}

pub struct Desktop {
    phase: Phase,
    persist: Persist,
    cookie: bool,
    greeter: bool,
    view: View,
    id: Option<u32>,
}

#[derive(serde::Deserialize, Default)]
struct ShellSystem {
    #[serde(default)]
    live_token: Option<String>,
    #[serde(default)]
    setup_code: Option<String>,
    #[serde(default)]
    welcome: bool,
    #[serde(default)]
    greeter: bool,
}

impl Desktop {
    pub fn new(
        persist: impl Fn(Option<String>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = cx.global::<Session>().view.clone();
        Self::with_view(view, None, persist, window, cx)
    }

    /// A desktop for one of several windows in the same process: the home screen, an app window or a window header.
    pub fn with_view(
        view: View,
        id: Option<u32>,
        persist: impl Fn(Option<String>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let persist: Persist = Rc::new(persist);
        if matches!(view, View::Window { .. } | View::Frame) {
            window.set_background_appearance(gpui::WindowBackgroundAppearance::Transparent);
        }
        let early = match view {
            View::Install => {
                crate::prefs::set_onboarding(true, cx);
                Some(Phase::Installer(cx.new(Installer::new)))
            }
            View::Frame => Some(Phase::Frame(cx.new(|cx| FrameView::new(id, window, cx)))),
            _ => None,
        };
        if let Some(phase) = early {
            return Self {
                phase,
                persist,
                cookie: false,
                greeter: false,
                view,
                id,
            };
        }
        let api = cx.global::<Session>().api.clone();
        let shell = cx.global::<Session>().shell.clone();
        let save = persist.clone();
        cx.spawn_in(window, async move |this, cx| {
            let system = match shell {
                Some(shell) => shell(id, serde_json::json!({ "type": "system" }))
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value::<ShellSystem>(v).ok())
                    .unwrap_or_default(),
                None => ShellSystem::default(),
            };
            if system.greeter {
                api.set_token(None);
                save(None);
            }
            if let Some(token) = system.live_token.clone() {
                api.set_token(Some(token.clone()));
                save(Some(token));
            }
            let status = api.status().await.ok();
            if let Some(status) = &status {
                crate::place::remember(status);
            }
            let signed_in = status.as_ref().is_some_and(|s| s.cloud || s.user.is_some());
            let setup = status.as_ref().is_some_and(|s| s.setup_required);
            let welcome = (system.welcome || system.setup_code.is_some())
                .then(|| system.setup_code.unwrap_or_default())
                .filter(|_| !signed_in && setup);
            let server_setup = status.as_ref().filter(|s| s.server && !signed_in).and_then(|s| {
                match (s.mode.as_str(), &s.cluster) {
                    ("setup", Some(cluster)) => Some(Start::Member { name: cluster.name.clone(), home: cluster.home.clone() }),
                    ("setup", None) => Some(Start::Setup),
                    ("local", _) if setup => Some(Start::Account),
                    _ => None,
                }
                .map(|start| (start, s.edition.as_deref() == Some("pro")))
            });
            let cookie = signed_in && api.token().is_none();
            let _ = this.update_in(cx, |this, window, cx| {
                this.cookie = cookie;
                this.greeter = system.greeter;
                match welcome {
                    Some(code) => this.welcome(code, cx),
                    None if let Some((start, pro)) = server_setup => this.server_setup(start, pro, window, cx),
                    None if signed_in => this.home(window, cx),
                    None => this.sign_in(window, cx),
                }
            });
        })
        .detach();
        Self {
            phase: Phase::Loading,
            persist,
            cookie: false,
            greeter: false,
            view,
            id,
        }
    }

    fn welcome(&mut self, code: String, cx: &mut Context<Self>) {
        crate::prefs::set_onboarding(true, cx);
        let persist = self.persist.clone();
        let this = cx.entity().downgrade();
        let screen = cx.new(|cx| {
            Welcome::new(
                code,
                move |token| persist(Some(token)),
                move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.signed_in(window, cx));
                },
                cx,
            )
        });
        self.phase = Phase::Welcome(screen);
        cx.notify();
    }

    fn server_setup(&mut self, start: Start, pro: bool, window: &mut Window, cx: &mut Context<Self>) {
        crate::prefs::set_onboarding(true, cx);
        let persist = self.persist.clone();
        let this = cx.entity().downgrade();
        let screen = cx.new(|cx| {
            ServerSetup::new(
                start,
                pro,
                move |token, window, cx| {
                    persist(Some(token));
                    let _ = this.update(cx, |this, cx| this.signed_in(window, cx));
                },
                window,
                cx,
            )
        });
        self.phase = Phase::ServerSetup(screen);
        cx.notify();
    }

    fn signed_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.greeter {
            return self.home(window, cx);
        }
        self.phase = Phase::Loading;
        cx.notify();
        let api = cx.global::<Session>().api.clone();
        let persist = self.persist.clone();
        cx.spawn_in(window, async move |this, cx| {
            let started = api.start_desktop().await.is_ok();
            api.set_token(None);
            persist(None);
            if !started {
                let _ = this.update_in(cx, |this, window, cx| this.sign_in(window, cx));
            }
        })
        .detach();
    }

    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::prefs::set_onboarding(self.greeter, cx);
        let this = cx.entity().downgrade();
        cx.set_global(crate::session::SignOut(Rc::new(move |window, cx| {
            let _ = this.update(cx, |this, cx| this.sign_in(window, cx));
        })));
        (self.persist)(None);
        cx.global::<Session>().api.set_token(None);
        crate::data::reset(cx);
        if self.greeter {
            return self.choose_person(window, cx);
        }
        self.password_form(cx);
    }

    fn choose_person(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.phase = Phase::Loading;
        cx.notify();
        let api = cx.global::<Session>().api.clone();
        cx.spawn_in(window, async move |this, cx| {
            let people = api.desktop_people().await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if people.is_empty() {
                    return this.password_form(cx);
                }
                let desktop = cx.entity().downgrade();
                let screen = cx.new(|cx| {
                    Greeter::new(
                        people,
                        move |_, window, cx| {
                            let _ = desktop.update(cx, |this, cx| this.signed_in(window, cx));
                        },
                        cx,
                    )
                });
                this.phase = Phase::Greeter(screen);
                cx.notify();
            });
        })
        .detach();
    }

    fn password_form(&mut self, cx: &mut Context<Self>) {
        let host = cx.global::<Session>().host.clone();
        let this = cx.entity().downgrade();
        let persist = self.persist.clone();
        let screen = cx.new(|cx| {
            SignIn::new(
                host,
                move |token, window, cx| {
                    persist(Some(token));
                    let _ = this.update(cx, |this, cx| this.signed_in(window, cx));
                },
                cx,
            )
        });
        self.phase = Phase::SignIn(screen);
        cx.notify();
    }

    fn home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::prefs::set_onboarding(false, cx);
        let this = cx.entity().downgrade();
        let reload = cx
            .global::<Session>()
            .reload
            .clone()
            .filter(|_| self.cookie);
        cx.set_global(crate::session::SignOut(Rc::new(
            move |window, cx| match &reload {
                Some(reload) => reload(),
                None => {
                    let _ = this.update(cx, |this, cx| this.sign_in(window, cx));
                }
            },
        )));
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |_, cx| {
            if let Ok(Some(look)) = api.look().await {
                cx.update(|cx| {
                    let unsaved = look.mode.is_none();
                    crate::prefs::adopt_look(look, cx);
                    if unsaved {
                        let mode = cx.global::<crate::prefs::Prefs>().mode;
                        crate::prefs::set_look(|look| look.mode = Some(mode.name().into()), cx);
                    }
                });
            }
        })
        .detach();
        let id = self.id;
        self.phase = match self.view.clone() {
            View::Window { key, route } => {
                Phase::Window(cx.new(|cx| StandaloneWindow::new(key, route, id, window, cx)))
            }
            _ => Phase::Home(cx.new(|cx| Home::new(window, cx))),
        };
        crate::backdrop::release(cx);
        cx.notify();
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div().size_full().font_family(FONT);
        let (phase, screen): (usize, AnyElement) = match &self.phase {
            Phase::Loading if matches!(self.view, View::Window { .. } | View::Frame) => {
                (0, div().into_any_element())
            }
            Phase::Loading => (0, backdrop(window, cx).into_any_element()),
            Phase::SignIn(screen) => (1, screen.clone().into_any_element()),
            Phase::Greeter(screen) => (1, screen.clone().into_any_element()),
            Phase::Welcome(screen) => (2, screen.clone().into_any_element()),
            Phase::ServerSetup(screen) => (2, screen.clone().into_any_element()),
            Phase::Installer(screen) => (3, screen.clone().into_any_element()),
            Phase::Window(screen) => (4, screen.clone().into_any_element()),
            Phase::Frame(screen) => (5, screen.clone().into_any_element()),
            Phase::Home(home) => (6, home.clone().into_any_element()),
        };
        root.child(
            div()
                .size_full()
                .child(screen)
                .with_animation(("desktop-phase", phase), motion::ease(), |el, t| el.opacity(t)),
        )
    }
}

pub struct Home {
    wm: Entity<WindowManager>,
    dock: Entity<Dock>,
    bar: Entity<Bar>,
    searching: bool,
    focus: FocusHandle,
    dialogs: Entity<crate::dialog::Dialogs>,
    menus: Entity<crate::context_menu::ContextMenus>,
    screen: Entity<HomeScreen>,
    shell: bool,
    ready: bool,
    saved: String,
    saving: Option<gpui::Task<()>>,
}

/// Tells the compositor the colours to frame windows in, and the look the dock should take.
fn send_chrome(cx: &gpui::App) {
    let theme = *cx.global::<crate::theme::Theme>();
    let rgba = |c: crate::color::Color| [c.r, c.g, c.b, c.a];
    shell::send(
        serde_json::json!({
            "type": "chrome",
            "panel": rgba(theme.panel),
            "border": rgba(theme.foreground.alpha(0.1)),
            "look": { "accent": cx.global::<crate::prefs::Prefs>().look.accent, "dark": theme.dark },
        }),
        cx,
    );
}

fn openable(key: &str, cx: &gpui::App) -> bool {
    key.starts_with("app/")
        || key.starts_with("web/")
        || (key == crate::apps::gallery::KEY && crate::apps::gallery::enabled())
        || crate::icon::Builtin::ALL
            .into_iter()
            .any(|b| b.key() == key && launch::allowed(b, cx))
}

fn items(cx: &mut gpui::App) -> Vec<SearchItem> {
    launch::launchers(cx)
        .into_iter()
        .map(|l| SearchItem {
            linux: match l.kind {
                launch::Kind::Linux(app) => Some(app),
                _ => None,
            },
            key: l.key,
            name: l.name,
            icon: l.icon,
        })
        .collect()
}

impl Home {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let wm = cx.new(|_| WindowManager::new(Rc::new(apps::open)));
        let bar = cx.new(|cx| Bar::new(BarState::default(), cx));
        let this = cx.entity().downgrade();
        let screen = cx.new(|cx| {
            HomeScreen::new(
                move |go, window, cx| {
                    let _ = this.update(cx, |home, cx| home.go(go, window, cx));
                },
                cx,
            )
        });
        cx.observe(&screen, |_, _, cx| cx.notify()).detach();
        launch::watch(cx);
        macro_rules! resync {
            ($($key:ty),*) => {$(
                let query = crate::data::query::<$key>(cx);
                cx.observe(&query, |home: &mut Self, _, cx| home.sync(cx)).detach();
            )*};
        }
        resync!(
            crate::data::Apps,
            crate::data::Native,
            crate::data::Status,
            crate::data::Edition,
            crate::data::Store
        );
        let this = cx.entity().downgrade();
        let dock = cx.new(|_| {
            Dock::new(DockState::default(), move |event, window, cx| {
                let _ = this.update(cx, |home, cx| home.on_dock(event, window, cx));
            })
        });
        cx.observe(&wm, |home, _, cx| home.sync(cx)).detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let dialogs = cx.new(|_| crate::dialog::Dialogs::default());
        crate::dialog::register(&dialogs, cx);
        let menus = cx.new(|_| crate::context_menu::ContextMenus::default());
        crate::context_menu::register(&menus, cx);
        crate::data::track_jobs(cx);
        let mut home = Self {
            wm,
            dock,
            bar,
            searching: false,
            focus,
            dialogs,
            menus,
            screen,
            shell: shell::present(cx),
            ready: false,
            saved: String::new(),
            saving: None,
        };
        home.sync(cx);
        if home.shell {
            home.start_shell(cx);
        }
        crate::account_prompt::check(cx);
        listen_drops(cx, |home: &mut Self, x, y, picked, window, cx| {
            let viewport = window.viewport_size();
            let viewport = (f32::from(viewport.width), f32::from(viewport.height));
            let view = home.wm.read(cx).window_at(x, y, viewport).map(|w| w.view.clone());
            if let Some(view) = view {
                apps::receive_files(&view, picked, cx);
            }
        }, window);
        home
    }

    fn start_shell(&mut self, cx: &mut Context<Self>) {
        for name in ["bar", "dock"] {
            shell::send(serde_json::json!({ "type": "open_layer", "name": name }), cx);
        }
        send_chrome(cx);
        cx.observe_global::<crate::theme::Theme>(|_, cx| send_chrome(cx)).detach();
        let system = shell::request(serde_json::json!({ "type": "system" }), cx);
        let windows = shell::request(serde_json::json!({ "type": "windows" }), cx);
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let nvidia = system.await.ok().is_some_and(|s| s["nvidia_setup"].as_bool() == Some(true));
            let open = windows.await.ok().and_then(|w| w["windows"].as_array().cloned()).unwrap_or_default();
            if !open.iter().any(|w| w["view"].as_bool() == Some(true)) {
                let saved: serde_json::Value = api.get("/windows").await.unwrap_or_default();
                for row in saved["windows"].as_array().cloned().unwrap_or_default() {
                    let Some(key) = row["key"].as_str().map(str::to_owned) else { continue };
                    let route = row["route"].as_str().unwrap_or("/").to_owned();
                    let Ok(Some(request)) = this.update(cx, |_, cx| {
                        openable(&key, cx).then(|| {
                            let pick = |name: &str, fallback: serde_json::Value| {
                                row.get(name).filter(|v| !v.is_null() || fallback.is_null()).cloned().unwrap_or(fallback)
                            };
                            shell::request(
                                serde_json::json!({
                                    "type": "open",
                                    "key": key,
                                    "url": shell::view_url(&key, &route, cx),
                                    "route": route,
                                    "state": {
                                        "layout": pick("layout", "default".into()),
                                        "float": pick("float", "default".into()),
                                        "rect": pick("rect", serde_json::Value::Null),
                                        "back": pick("back", serde_json::Value::Null),
                                        "minimized": pick("minimized", false.into()),
                                    },
                                }),
                                cx,
                            )
                        })
                    }) else {
                        continue;
                    };
                    let _ = request.await;
                }
            }
            let _ = this.update(cx, |home, cx| {
                home.ready = true;
                home.screen.update(cx, |screen, cx| screen.set_nvidia(nvidia, cx));
                cx.notify();
            });
        })
        .detach();
        shell::listen(cx, |home: &mut Self, event, cx| {
            if event["type"].as_str() == Some("windows") {
                home.save_windows(event, cx);
            }
        });
    }

    fn save_windows(&mut self, event: &serde_json::Value, cx: &mut Context<Self>) {
        if !self.ready {
            return;
        }
        let rows: Vec<serde_json::Value> = event["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["view"].as_bool() == Some(true))
            .filter(|w| !w["key"].as_str().is_some_and(|k| k.starts_with("picker/")))
            .map(|w| {
                serde_json::json!({
                    "key": w["key"],
                    "route": w["route"].as_str().unwrap_or("/"),
                    "layout": w["layout"],
                    "float": w["float"],
                    "rect": w["rect"],
                    "back": w["back"],
                    "minimized": w["minimized"],
                    "order": w["id"],
                })
            })
            .collect();
        let body = serde_json::json!({ "windows": rows });
        let text = body.to_string();
        if text == self.saved {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
            let _: Result<serde_json::Value, _> = api.put("/windows", &body).await;
            let _ = this.update(cx, |home, _| home.saved = text);
        }));
    }

    fn go(&mut self, go: Go, window: &mut Window, cx: &mut Context<Self>) {
        match go {
            Go::Window(key) if self.shell => {
                let url = shell::view_url(&key, "/", cx);
                let from = crate::wm::take_launch_origin(cx).map(|r| {
                    serde_json::json!({
                        "x": f32::from(r.origin.x).round() as i32,
                        "y": f32::from(r.origin.y).round() as i32,
                        "w": f32::from(r.size.width).round() as i32,
                        "h": f32::from(r.size.height).round() as i32,
                    })
                });
                shell::send(serde_json::json!({ "type": "open", "key": key, "url": url, "route": "/", "from": from }), cx);
            }
            Go::Window(key) => self.wm.update(cx, |wm, cx| wm.open(&key, window, cx)),
            Go::Url(url) => cx.open_url(&url),
            Go::Launch(id) => crate::linux::launch(&id, cx),
            Go::Nothing => {}
        }
        self.sync(cx);
    }

    fn on_dock(&mut self, event: DockEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            DockEvent::Activate { key, front } => self.wm.update(cx, |wm, cx| {
                if front {
                    wm.minimize(&key, cx)
                } else {
                    let origin = crate::wm::take_launch_origin(cx);
                    wm.bring_back(&key, origin, cx)
                }
            }),
            DockEvent::Search => self.searching = true,
            DockEvent::CloseSearch => {
                self.searching = false;
                window.focus(&self.focus, cx);
            }
            DockEvent::Open { key } => {
                self.searching = false;
                window.focus(&self.focus, cx);
                let target = launch::launchers(cx)
                    .into_iter()
                    .find(|l| l.key == key)
                    .map(|l| launch::target(&l, cx))
                    .unwrap_or(Go::Window(key));
                self.go(target, window, cx);
            }
            DockEvent::Install
            | DockEvent::CloseClipboard
            | DockEvent::UseClip { .. }
            | DockEvent::PinClip { .. }
            | DockEvent::RemoveClip { .. }
            | DockEvent::ClearClips => {}
        }
        self.sync(cx);
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let items = items(cx);
        let wm = self.wm.read(cx);
        let front = wm.front();
        let state = DockState {
            windows: wm
                .windows
                .iter()
                .map(|w| DockWindow {
                    key: w.key.clone(),
                    name: w.title.clone(),
                    icon: w.icon.clone(),
                    minimized: w.minimized,
                })
                .collect(),
            items,
            front: front.map(|w| w.key.clone()),
            hidden: front.is_some_and(|w| w.layout == Layout::Max),
            live: false,
            searching: self.searching,
            ..Default::default()
        };
        let under_bar = wm.reaches_top(40.)
            || wm.windows.iter().any(|w| {
                !w.minimized
                    && matches!(
                        w.layout,
                        Layout::Max | Layout::Left | Layout::Right | Layout::TopLeft | Layout::TopRight
                    )
            });
        let mut bar_state = self.bar.read(cx).state().clone();
        bar_state.under_bar = under_bar;
        if let Some(status) = crate::data::query::<crate::data::Status>(cx).read(cx).data.as_ref() {
            let (host, at_home) = bar_host(&cx.global::<Session>().host, status);
            bar_state.host = Some(host);
            bar_state.at_home = at_home;
        }
        self.dock.update(cx, |dock, cx| dock.set_state(state, cx));
        self.bar.update(cx, |bar, cx| bar.set_state(bar_state, cx));
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.key == "escape" && self.screen.read(cx).editing() {
            self.screen
                .update(cx, |screen, cx| screen.set_editing(false, cx));
            return;
        }
        if keystroke.key == "k" && (keystroke.modifiers.platform || keystroke.modifiers.control) {
            self.searching = !self.searching;
            self.sync(cx);
        }
    }
}

fn bar_host(host: &SharedString, status: &api::Status) -> (SharedString, bool) {
    if !status.server {
        let at_home =
            host.starts_with("local.") || host.ends_with(".local") || host.as_ref() == "localhost";
        return (host.clone(), at_home);
    }
    if !status.cloud {
        return (host.clone(), true);
    }
    let (rest, at_home) = match host.strip_prefix("local.") {
        Some(rest) => (rest, true),
        None => (host.as_ref(), false),
    };
    let name = rest.split('.').next().unwrap_or(rest);
    (name.to_owned().into(), at_home)
}

impl Render for Home {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        div()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .text_color(theme.foreground)
            .child(crate::wallpaper::wallpaper(window, cx))
            .child(div().absolute().inset_0().child(self.screen.clone()))
            .when(!self.shell, |el| {
                el.child(div().absolute().inset_0().child(self.wm.clone()))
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
            })
            .when(self.screen.read(cx).editing(), |el| {
                el.child(
                    div()
                        .absolute()
                        .top(gpui::px(44.))
                        .right_5()
                        .child(editing_buttons(&self.screen, &theme)),
                )
            })
            .child(div().absolute().inset_0().child(self.menus.clone()))
            .child(div().absolute().inset_0().child(self.dialogs.clone()))
    }
}

pub(crate) fn listen_drops<V: 'static>(
    cx: &mut Context<V>,
    on: impl Fn(&mut V, f32, f32, crate::session::Picked, &mut Window, &mut Context<V>) + 'static,
    window: &mut Window,
) {
    use futures::StreamExt;
    let Some(subscribe) = cx.global::<Session>().drops.clone() else { return };
    let (sender, mut drops) = futures::channel::mpsc::unbounded();
    subscribe(Box::new(move |x, y, picked| {
        let _ = sender.unbounded_send((x, y, picked));
    }));
    cx.spawn_in(window, async move |this, cx| {
        while let Some((x, y, picked)) = drops.next().await {
            if this.update_in(cx, |this, window, cx| on(this, x, y, picked, window, cx)).is_err() {
                break;
            }
        }
    })
    .detach();
}
