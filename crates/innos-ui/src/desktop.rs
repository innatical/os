use std::rc::Rc;

use gpui::{
    AnimationExt, AnyElement, AppContext, Context, DispatchPhase, Entity, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, MouseMoveEvent, ParentElement, Render, SharedString, Styled, Window, canvas, div,
    prelude::FluentBuilder,
};

use innos_desktop_protocol::Pin;

use crate::{
    FONT, apps, motion,
    backdrop::backdrop,
    bar::{Bar, BarState},
    control::{ControlCenter, ControlEvent, ControlState, Notice},
    dock::{self, Dock, DockEvent, DockState, DockWindow, SearchItem},
    home::{HomeScreen, editing_buttons},
    launch::{self, Go},
    session::{PageColor, Session, View},
    compositor,
    standalone::{FrameView, StandaloneWindow},
    installer::Installer,
    greeter::Greeter,
    server_setup::{ServerSetup, Start},
    signin::SignIn,
    new_key::NewKey,
    welcome::Welcome,
    screen::Screen,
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
    NewKey(Entity<NewKey>),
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
struct DesktopSystem {
    #[serde(default)]
    live_token: Option<String>,
    #[serde(default)]
    setup_code: Option<String>,
    #[serde(default)]
    keyboard: Option<String>,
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
        let compositor = cx.global::<Session>().compositor.clone();
        let save = persist.clone();
        cx.spawn_in(window, async move |this, cx| {
            let system = match compositor {
                Some(compositor) => compositor(id, serde_json::json!({ "type": "system" }))
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value::<DesktopSystem>(v).ok())
                    .unwrap_or_default(),
                None => DesktopSystem::default(),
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
                    Some(code) => this.welcome(code, system.keyboard, cx),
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

    fn welcome(&mut self, code: String, keyboard: Option<String>, cx: &mut Context<Self>) {
        crate::prefs::set_onboarding(true, cx);
        let persist = self.persist.clone();
        let this = cx.entity().downgrade();
        let screen = cx.new(|cx| {
            Welcome::new(
                code,
                keyboard.filter(|layout| !layout.is_empty()),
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
        crate::apps::passwords::lock_keyring(cx);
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
            if api.disk_sign_in().await.is_ok() {
                let _ = this.update_in(cx, |this, window, cx| this.signed_in(window, cx));
                return;
            }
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

    /// Goes to the home screen, after replacing the recovery key if someone used it.
    fn home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.view, View::Desktop) || !compositor::present(cx) {
            return self.enter(window, cx);
        }
        self.phase = Phase::Loading;
        cx.notify();
        let api = cx.global::<Session>().api.clone();
        let system = compositor::request(serde_json::json!({ "type": "system" }), cx);
        cx.spawn_in(window, async move |this, cx| {
            let locked = system.await.is_ok_and(|system| system["locked"] == true);
            let used = !locked && api.disk_encryption().await.is_ok_and(|disk| disk.used);
            let _ = this.update_in(cx, |this, window, cx| if used { this.new_key(window, cx) } else { this.enter(window, cx) });
        })
        .detach();
    }

    fn new_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::prefs::set_onboarding(true, cx);
        let this = cx.entity().downgrade();
        let screen = cx.new(|cx| {
            NewKey::new(
                move |window, cx| {
                    let this = this.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = this.update(cx, |this, cx| this.enter(window, cx));
                    });
                },
                cx,
            )
        });
        self.phase = Phase::NewKey(screen);
        cx.notify();
        let window = window.window_handle();
        compositor::listen(cx, move |this: &mut Self, event, cx| {
            if event["type"] != "locked" || event["locked"] != true || !matches!(this.phase, Phase::NewKey(_)) {
                return;
            }
            this.phase = Phase::Loading;
            cx.notify();
            let this = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        this.enter(window, cx);
                        if let Phase::Home(home) = &this.phase {
                            home.update(cx, |home, cx| home.set_locked(true, cx));
                        }
                    })
                });
            });
        });
    }

    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    /// Shows only these apps, each at a layout's name or a size like `560x700`, with the last in
    /// front. False until the home screen is up.
    pub fn arrange(&mut self, apps: &[(String, String)], window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Phase::Home(home) = &self.phase else { return false };
        let wm = home.read(cx).wm.clone();
        wm.update(cx, |wm, cx| wm.arrange_all(apps, window, cx));
        true
    }

    /// The open apps and where they are, as [`Self::arrange`] takes them.
    pub fn arranged(&self, cx: &gpui::App) -> Vec<(String, String)> {
        match &self.phase {
            Phase::Home(home) => home.read(cx).wm.read(cx).arranged(),
            _ => Vec::new(),
        }
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(page) = cx.try_global::<PageColor>() {
            let theme = cx.global::<Theme>();
            let app = matches!(&self.phase, Phase::Home(home) if home.read(cx).wm.read(cx).showing());
            let picture = matches!(self.phase, Phase::Home(_)).then(|| crate::palette::top_color(cx)).flatten();
            (page.0)(if app && Screen::of(window).compact() {
                theme.panel
            } else {
                picture.unwrap_or(theme.sky().0)
            });
        }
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
            Phase::NewKey(screen) => (7, screen.clone().into_any_element()),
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
    on_desktop: bool,
    lock: Option<Entity<crate::lock::LockScreen>>,
    ready: bool,
    saved: String,
    saving: Option<gpui::Task<()>>,
    control: Option<Entity<ControlCenter>>,
    covered: bool,
    reveal: bool,
    cleared: crate::motion::Change<bool>,
}

/// Has dialogs and menus open in the window that was last clicked or typed in. Every window in the process
/// asks for them in one place, which otherwise belongs to whichever window opened last.
pub(crate) fn claim_dialogs(
    el: gpui::Div,
    dialogs: &Entity<crate::dialog::Dialogs>,
    menus: &Entity<crate::context_menu::ContextMenus>,
) -> gpui::Div {
    let (dialogs, menus) = (dialogs.clone(), menus.clone());
    let claim = move |cx: &mut gpui::App| {
        crate::dialog::register(&dialogs, cx);
        crate::context_menu::register(&menus, cx);
    };
    let on_key = claim.clone();
    // An element's own listener isn't told about clicks on what covers it, which here is everything.
    let on_mouse = gpui::canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            window.on_mouse_event(move |_: &gpui::MouseDownEvent, phase, _, cx| {
                if phase == gpui::DispatchPhase::Capture {
                    claim(cx);
                }
            });
        },
    );
    el.child(on_mouse.absolute().size_0()).capture_key_down(move |_, _, cx| on_key(cx))
}

/// Tells the compositor the colors to frame windows in, and the look the dock should take.
fn follow_look(cx: &mut gpui::App) {
    let api = cx.global::<Session>().api.clone();
    cx.spawn(async move |cx| {
        if let Ok(Some(look)) = api.look().await {
            cx.update(|cx| {
                if cx.global::<crate::prefs::Prefs>().look != look {
                    crate::prefs::adopt_look(look, cx);
                } else {
                    crate::icon_pack::show(look.icon_pack, cx);
                }
            });
        }
    })
    .detach();
}

fn send_chrome(cx: &gpui::App) {
    let theme = *cx.global::<crate::theme::Theme>();
    let rgba = |c: crate::color::Color| [c.r, c.g, c.b, c.a];
    let accent = theme.accent.color;
    let look = &cx.global::<crate::prefs::Prefs>().look;
    compositor::send(
        serde_json::json!({
            "type": "chrome",
            "panel": rgba(theme.panel),
            "border": rgba(theme.foreground.alpha(0.1)),
            "look": {
                "accent": look.accent,
                "dark": theme.dark,
                "color": [accent.r, accent.g, accent.b],
                "icons": { "style": look.icons, "pack": look.icon_pack },
            },
        }),
        cx,
    );
}

/// Where the icon something is being opened from is, as the compositor takes it.
fn launch_area(cx: &mut gpui::App) -> Option<serde_json::Value> {
    crate::wm::take_launch_origin(cx).map(|r| {
        serde_json::json!({
            "x": f32::from(r.origin.x).round() as i32,
            "y": f32::from(r.origin.y).round() as i32,
            "w": f32::from(r.size.width).round() as i32,
            "h": f32::from(r.size.height).round() as i32,
        })
    })
}

fn open_window(key: &str, route: &str, from: Option<serde_json::Value>, cx: &gpui::App) {
    let url = compositor::view_url(key, route, cx);
    compositor::send(serde_json::json!({ "type": "open", "key": key, "url": url, "route": route, "from": from }), cx);
}

fn files_route(file: &crate::home::files::Kept) -> String {
    format!("{}:{}", if file.folder() { "folder" } else { "open" }, file.path)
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
            crate::data::Store,
            crate::data::HomeLayout
        );
        let this = cx.entity().downgrade();
        let dock = cx.new(|_| {
            Dock::new(DockState::default(), move |event, window, cx| {
                let _ = this.update(cx, |home, cx| home.on_dock(event, window, cx));
            })
        });
        if !compositor::present(cx) {
            screen.update(cx, |screen, _| screen.set_dock(dock.downgrade()));
        }
        cx.observe(&wm, |home, _, cx| home.sync(cx)).detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let dialogs = cx.new(|_| crate::dialog::Dialogs::default());
        crate::dialog::register(&dialogs, cx);
        let menus = cx.new(|_| crate::context_menu::ContextMenus::default());
        crate::context_menu::register(&menus, cx);
        crate::data::track_jobs(cx);
        crate::sync::start(cx);
        let control = (!compositor::present(cx)).then(|| {
            let this = cx.entity().downgrade();
            cx.new(|_| {
                ControlCenter::new(ControlState::default(), move |event, window, cx| {
                    let this = this.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = this.update(cx, |home, cx| home.on_control(event, window, cx));
                    });
                })
            })
        });
        let mut home = Self {
            wm,
            dock,
            bar,
            searching: false,
            focus,
            dialogs,
            menus,
            screen,
            on_desktop: compositor::present(cx),
            lock: None,
            ready: false,
            saved: String::new(),
            saving: None,
            control,
            covered: false,
            reveal: false,
            cleared: Default::default(),
        };
        if home.control.is_some() {
            let this = cx.entity().downgrade();
            home.bar.update(cx, |bar, _| {
                bar.on_status(move |cx| {
                    let _ = this.update(cx, |home, cx| home.set_control(true, cx));
                });
            });
            home.watch_alerts(cx);
            crate::sync::on(&["alerts"], cx, |home, cx| home.refresh_alerts(cx));
        }
        crate::sync::on(&["look"], cx, |_, cx| follow_look(cx));
        home.sync(cx);
        if home.on_desktop {
            home.start_desktop(cx);
        }
        if cx.try_global::<crate::session::Browser>().is_some_and(|b| b.innatical_id.is_some()) {
            let key = crate::icon::Builtin::Settings.key();
            home.wm.update(cx, |wm, cx| wm.open(key, window, cx));
        }
        crate::account_prompt::check(cx);
        listen_drops(cx, |home: &mut Self, x, y, picked, _, cx| {
            let view = home.wm.read(cx).window_at(x, y).map(|w| w.view.clone());
            if let Some(view) = view {
                apps::receive_files(&view, picked, cx);
            }
        }, window);
        home
    }

    fn start_desktop(&mut self, cx: &mut Context<Self>) {
        for name in ["bar", "dock", "control"] {
            compositor::send(serde_json::json!({ "type": "open_layer", "name": name }), cx);
        }
        send_chrome(cx);
        cx.observe_global::<crate::theme::Theme>(|_, cx| send_chrome(cx)).detach();
        let icons = |cx: &gpui::App| {
            let look = &cx.global::<crate::prefs::Prefs>().look;
            (look.icons.clone(), look.icon_pack.clone())
        };
        let mut sent = icons(cx);
        cx.observe_global::<crate::prefs::Prefs>(move |_, cx| {
            let now = icons(cx);
            if now != sent {
                sent = now;
                send_chrome(cx);
            }
        })
        .detach();
        let system = compositor::request(serde_json::json!({ "type": "system" }), cx);
        let windows = compositor::request(serde_json::json!({ "type": "windows" }), cx);
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let system = system.await.ok();
            let nvidia = system.as_ref().is_some_and(|s| s["nvidia_setup"].as_bool() == Some(true));
            let unsealed = system.as_ref().and_then(|s| s["disk_not_sealed"].as_str().map(SharedString::from));
            let update_didnt_start = system.as_ref().and_then(|s| s["update_didnt_start"].as_str().map(SharedString::from));
            if system.as_ref().is_some_and(|s| s["locked"].as_bool() == Some(true)) {
                let _ = this.update(cx, |home, cx| home.set_locked(true, cx));
            }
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
                            compositor::request(
                                serde_json::json!({
                                    "type": "open",
                                    "key": key,
                                    "url": compositor::view_url(&key, &route, cx),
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
                home.screen.update(cx, |screen, cx| {
                    screen.set_nvidia(nvidia, cx);
                    screen.set_unsealed(unsealed, cx);
                    screen.set_update_didnt_start(update_didnt_start, cx);
                });
                cx.notify();
            });
        })
        .detach();
        compositor::listen(cx, |home: &mut Self, event, cx| match event["type"].as_str() {
            Some("windows") => home.save_windows(event, cx),
            Some("locked") => home.set_locked(event["locked"].as_bool() == Some(true), cx),
            Some("appearance") => {
                let mode = if event["dark"].as_bool() == Some(true) { crate::prefs::Mode::Dark } else { crate::prefs::Mode::Light };
                crate::prefs::set_mode(mode, cx);
            }
            _ => {}
        });
    }

    fn set_locked(&mut self, locked: bool, cx: &mut Context<Self>) {
        if locked == self.lock.is_some() {
            return;
        }
        self.lock = locked.then(|| cx.new(crate::lock::LockScreen::new));
        cx.notify();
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
            .filter(|w| !w["key"].as_str().is_some_and(|k| k.starts_with("picker/") || k.starts_with("permission/")))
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
            Go::Window(key) if self.on_desktop => {
                let from = launch_area(cx);
                open_window(&key, "/", from, cx);
            }
            Go::Window(key) => self.wm.update(cx, |wm, cx| wm.open(&key, window, cx)),
            Go::At { key, route } if self.on_desktop => {
                let from = launch_area(cx);
                open_window(&key, &route, from, cx);
            }
            Go::At { key, route } => self.show_at(&key, &route, window, cx),
            Go::File(file) if self.on_desktop => {
                let from = launch_area(cx);
                let opened = compositor::request(serde_json::json!({ "type": "open_file", "path": file.path }), cx);
                cx.spawn(async move |_, cx| {
                    if opened.await.ok().and_then(|opened| opened.as_bool()) != Some(true) {
                        cx.update(|cx| open_window(crate::icon::Builtin::Files.key(), &files_route(&file), from, cx));
                    }
                })
                .detach();
            }
            Go::File(file) => self.show_in_files(&files_route(&file), window, cx),
            Go::Files(route) if self.on_desktop => open_window(crate::icon::Builtin::Files.key(), &route, None, cx),
            Go::Files(route) => self.show_in_files(&route, window, cx),
            Go::Url(url) => cx.open_url(&url),
            Go::Launch(id) => crate::linux::launch(&id, cx),
            Go::Nothing => {}
        }
        self.sync(cx);
    }

    fn show_in_files(&mut self, route: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_at(crate::icon::Builtin::Files.key(), route, window, cx);
    }

    fn show_at(&mut self, key: &str, route: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.wm.update(cx, |wm, cx| wm.open(key, window, cx));
        let view = self.wm.read(cx).windows.iter().find(|w| w.key == key).map(|w| w.view.clone());
        if let Some(view) = view {
            apps::show(&view, route, cx);
        }
    }

    fn leave_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.searching = false;
        window.focus(&self.focus, cx);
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
            DockEvent::CloseSearch => self.leave_search(window, cx),
            DockEvent::OpenAt { key, route } => {
                self.leave_search(window, cx);
                self.go(Go::At { key, route }, window, cx);
            }
            DockEvent::OpenFile { path } => {
                self.leave_search(window, cx);
                let folder = crate::home::files::pins(cx)
                    .iter()
                    .any(|pin| pin.folder() && matches!(pin, Pin::File { path: kept, .. } if *kept == path));
                self.go(Go::File(crate::home::files::Kept::new(path, folder, "")), window, cx);
            }
            DockEvent::ShowInFiles { path } => {
                self.leave_search(window, cx);
                self.go(Go::Files(format!("reveal:{path}")), window, cx);
            }
            DockEvent::Open { key } => {
                self.leave_search(window, cx);
                let target = launch::launchers(cx)
                    .into_iter()
                    .find(|l| l.key == key)
                    .map(|l| launch::target(&l, cx))
                    .unwrap_or(Go::Window(key));
                self.go(target, window, cx);
            }
            DockEvent::Pin { pins, before } => self.screen.update(cx, |screen, cx| screen.pin(pins, before, cx)),
            DockEvent::Unpin { pin } => self.screen.update(cx, |screen, cx| screen.unpin(&pin, cx)),
            DockEvent::Close { key } => self.wm.update(cx, |wm, cx| wm.close(&key, cx)),
            DockEvent::Menu { open: false } => window.focus(&self.focus, cx),
            DockEvent::Install
            | DockEvent::CloseClipboard
            | DockEvent::UseClip { .. }
            | DockEvent::PinClip { .. }
            | DockEvent::RemoveClip { .. }
            | DockEvent::ClearClips
            | DockEvent::Menu { .. } => {}
        }
        self.sync(cx);
    }

    fn set_control(&mut self, open: bool, cx: &mut Context<Self>) {
        let Some(control) = self.control.clone() else { return };
        let dark = cx.global::<Theme>().dark;
        control.update(cx, |c, cx| {
            let mut state = c.state().clone();
            state.open = open;
            state.dark = dark;
            c.set_state(state, cx);
        });
        self.bar.update(cx, |bar, cx| {
            let mut state = bar.state().clone();
            state.control_open = open;
            bar.set_state(state, cx);
        });
        if open {
            self.refresh_alerts(cx);
        }
    }

    fn watch_alerts(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |home, cx| home.refresh_alerts(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(std::time::Duration::from_secs(30)).await;
            }
        })
        .detach();
    }

    fn refresh_alerts(&mut self, cx: &mut Context<Self>) {
        let Some(control) = self.control.clone() else { return };
        let bar = self.bar.clone();
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |_, cx| {
            let Ok(found) = api.alerts().await else { return };
            let notices: Vec<Notice> = found
                .alerts
                .into_iter()
                .filter(|alert| alert.dismissed_at.is_none())
                .take(50)
                .map(|alert| Notice {
                    active: alert.active() && !alert.event(),
                    urgent: alert.severity == "bad",
                    at: alert.raised_at,
                    place: (!alert.server_name.is_empty()).then(|| alert.server_name.clone().into()),
                    source: alert.server_id.into(),
                    id: alert.id.into(),
                    title: alert.title.into(),
                    text: alert.text.into(),
                    phone: None,
                })
                .collect();
            let attention = notices.iter().any(|n| n.active);
            let _ = cx.update(|cx| {
                control.update(cx, |c, cx| {
                    let mut state = c.state().clone();
                    state.notices = notices;
                    c.set_state(state, cx);
                });
                bar.update(cx, |bar, cx| {
                    let mut state = bar.state().clone();
                    state.attention = attention;
                    bar.set_state(state, cx);
                });
            });
        })
        .detach();
    }

    fn dismiss(&mut self, all: bool, source: SharedString, id: SharedString, cx: &mut Context<Self>) {
        let Some(control) = self.control.clone() else { return };
        let mut gone = Vec::new();
        control.update(cx, |c, cx| {
            let mut state = c.state().clone();
            state.notices.retain(|n| {
                let drop = all || (n.source == source && n.id == id);
                if drop {
                    gone.push((n.source.clone(), n.id.clone()));
                }
                !drop
            });
            c.set_state(state, cx);
        });
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            for (source, id) in gone {
                let _ = api.dismiss_alert(&source, &id).await;
            }
            let _ = this.update(cx, |home, cx| home.refresh_alerts(cx));
        })
        .detach();
    }

    fn on_control(&mut self, event: ControlEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ControlEvent::Close => {
                self.set_control(false, cx);
                window.focus(&self.focus, cx);
            }
            ControlEvent::Dark(dark) => {
                let mode = if dark { crate::prefs::Mode::Dark } else { crate::prefs::Mode::Light };
                crate::prefs::set_mode(mode, cx);
                self.set_control(true, cx);
            }
            ControlEvent::Settings => {
                self.set_control(false, cx);
                let key = crate::icon::Builtin::Settings.key().to_owned();
                self.go(Go::Window(key.into()), window, cx);
            }
            ControlEvent::Dismiss { source, id } => self.dismiss(false, source, id, cx),
            ControlEvent::ClearAll => self.dismiss(true, SharedString::default(), SharedString::default(), cx),
            _ => {}
        }
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let items = items(cx);
        let covered = self.wm.read(cx).covered();
        if covered != self.covered {
            self.covered = covered;
            self.reveal = false;
            cx.notify();
        }
        let wm = self.wm.read(cx);
        let front = wm.front();
        let windows = wm
            .windows
            .iter()
            .map(|w| DockWindow {
                pin: items.iter().any(|i| i.key == w.key).then(|| Pin::App { key: w.key.to_string() }),
                ..DockWindow::window(w.key.clone(), w.title.clone(), w.icon.clone(), w.minimized)
            })
            .collect();
        let pins = crate::home::files::pins(cx);
        let state = DockState {
            windows: dock::dock_buttons(&pins, windows, &items, |path, mime| Some(dock::file_icon(path, mime))),
            pinning: true,
            items,
            front: front.map(|w| w.key.clone()),
            hidden: front.is_some_and(|w| w.layout == Layout::Max || w.fullscreen),
            live: false,
            searching: self.searching,
            ..Default::default()
        };
        let showing = wm.showing();
        let mut bar_state = self.bar.read(cx).state().clone();
        bar_state.under_bar = covered;
        bar_state.app = showing;
        if let Some(status) = crate::data::query::<crate::data::Status>(cx).read(cx).data.as_ref() {
            let (host, at_home) = bar_host(&cx.global::<Session>().host, status);
            bar_state.host = (status.server || host != "localhost").then_some(host);
            bar_state.at_home = at_home;
        }
        self.dock.update(cx, |dock, cx| dock.set_state(state, cx));
        self.bar.update(cx, |bar, cx| bar.set_state(bar_state, cx));
    }

    fn track_reveal(&mut self, y: f32, cx: &mut Context<Self>) {
        let control_open = self.bar.read(cx).state().control_open;
        let reveal = y <= 6.0 || (self.reveal && (y < crate::wm::TOP + 8.0 || control_open));
        if reveal != self.reveal {
            self.reveal = reveal;
            cx.notify();
        }
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.key == "escape" && self.screen.read(cx).editing() {
            self.screen.update(cx, |screen, cx| {
                if screen.adding() { screen.set_adding(false, cx) } else { screen.set_editing(false, cx) }
            });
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
        if let Some(lock) = self.lock.clone() {
            return div().size_full().child(lock).into_any_element();
        }
        let theme = *cx.global::<Theme>();
        let covered = self.covered;
        let this = cx.entity().downgrade();
        let watch = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if !covered {
                    return;
                }
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = this.update(cx, |home, cx| home.track_reveal(f32::from(event.position.y), cx));
                    }
                });
            },
        )
        .absolute()
        .size_0();
        let screen = Screen::of(window);
        // iPhones put a see-through bar over their keyboard, which icons behind it would show through.
        let cleared = self.searching && screen.compact();
        self.cleared.track(cleared);
        let home = div().absolute().inset_0().child(self.screen.clone());
        let home = crate::bar::fade("home-cleared", home, !cleared, &self.cleared);
        div()
            .size_full()
            .relative()
            .map(|el| claim_dialogs(el, &self.dialogs, &self.menus))
            .child(watch)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .text_color(theme.foreground)
            .child(crate::wallpaper::wallpaper(window, cx))
            .child(home)
            .when(!self.on_desktop, |el| {
                el.child(div().absolute().inset_0().child(self.wm.clone()))
                    .when(cleared, |el| el.child(div().absolute().inset_0().occlude()))
                    .when(!covered, |el| el.child(inside(window).child(self.dock.clone())))
                    .when(!covered || self.reveal, |el| {
                        let tall = gpui::px(screen.top + 40.);
                        el.child(div().absolute().top_0().left_0().right_0().h(tall).child(self.bar.clone()))
                    })
                    .children(self.control.clone().map(|control| div().absolute().inset_0().child(control)))
                    .children(
                        self.screen.read(cx).lifted().map(|(icon, at)| dock::lifted(&icon, at, &theme, cx)),
                    )
            })
            .when(self.screen.read(cx).editing(), |el| {
                let compact = screen.compact();
                let (left, right) = (gpui::px(screen.left), gpui::px(screen.right));
                let (top, bottom) = (gpui::px(screen.top + 4.), gpui::px(screen.bottom + crate::wm::DOCK + 8.));
                el.child(
                    div()
                        .absolute()
                        .left(left)
                        .right(right)
                        .flex()
                        .justify_center()
                        .map(|el| if compact { el.bottom(bottom) } else { el.top(top) })
                        .child(editing_buttons(&self.screen, compact, &theme, window, cx)),
                )
            })
            .child(div().absolute().inset_0().child(self.menus.clone()))
            .child(div().absolute().inset_0().bottom(gpui::px(screen.keyboard)).child(self.dialogs.clone()))
            .into_any_element()
    }
}

/// A full-screen page's content, kept clear of the insets and the keyboard.
pub(crate) fn inside(window: &Window) -> gpui::Div {
    let open = Screen::of(window).open();
    div().absolute().left(open.origin.x).top(open.origin.y).w(open.size.width).h(open.size.height)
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

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, px};
    use http_client::{FakeHttpClient, Response};

    use super::*;

    fn open_home(cx: &mut TestAppContext) -> (Entity<Home>, &mut VisualTestContext) {
        let http = FakeHttpClient::create(|request| {
            let path = request.uri().path().to_owned();
            async move {
                let (status, body) = match path {
                    path if path.ends_with("/home") => (200, "{}".to_owned()),
                    path if path.ends_with("/files/places") => (200, r#"{"home":"home"}"#.to_owned()),
                    path if path.ends_with("/files") => {
                        let entry = |n| serde_json::json!({ "name": format!("{n}.txt"), "kind": "file", "type": "text/plain" });
                        let entries: Vec<_> = (0..200).map(entry).collect();
                        (200, serde_json::json!({ "path": "home", "entries": entries }).to_string())
                    }
                    _ => (404, r#"{"error":"not_found"}"#.to_owned()),
                };
                Ok(Response::builder().status(status).body(body.into())?)
            }
        });
        cx.update(|cx| {
            let prefs = crate::prefs::Prefs::new(Default::default(), crate::prefs::Mode::Light, false, false, Rc::new(|_, _| {}));
            crate::init(cx, prefs).unwrap();
            cx.set_global(Session {
                api: api::Api::new("http://test.example", http),
                host: "test.example".into(),
                reauth: None,
                pick_file: None,
                reload: None,
                compositor: None,
                compositor_on: None,
                drops: None,
                view: View::Desktop,
            });
        });
        let (home, cx) = cx.add_window_view(Home::new);
        cx.run_until_parked();
        (home, cx)
    }

    fn drag(from: Point<Pixels>, to: Point<Pixels>, cx: &mut VisualTestContext) {
        let none = Modifiers::default();
        cx.simulate_mouse_move(from, None, none);
        cx.simulate_mouse_down(from, MouseButton::Left, none);
        for step in 1..=4 {
            let t = step as f32 / 4.;
            let at = point(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            cx.simulate_mouse_move(at, MouseButton::Left, none);
            cx.run_until_parked();
        }
        cx.simulate_mouse_up(to, MouseButton::Left, none);
        cx.run_until_parked();
    }

    fn kept(home: &Entity<Home>, cx: &mut VisualTestContext) -> Vec<String> {
        home.read_with(cx, |home, cx| {
            let windows = &home.dock.read(cx).state().windows;
            windows.iter().filter(|w| w.pinned).map(|w| w.key.to_string()).collect()
        })
    }

    fn icon(home: &Entity<Home>, key: &str, cx: &mut VisualTestContext) -> Point<Pixels> {
        home.read_with(cx, |home, cx| home.screen.read(cx).icon_at(key)).unwrap()
    }

    fn button(home: &Entity<Home>, n: usize, cx: &mut VisualTestContext) -> Point<Pixels> {
        home.read_with(cx, |home, cx| home.dock.read(cx).button_at(n)).unwrap()
    }

    #[gpui::test]
    fn dragging_from_the_home_screen_keeps_apps_in_the_dock(cx: &mut TestAppContext) {
        let (home, cx) = open_home(cx);
        let screen = cx.update(|window, _| window.viewport_size());
        let dock = point(screen.width / 2., screen.height - px(40.));
        let (files, settings) = (icon(&home, "files", cx), icon(&home, "settings", cx));

        drag(files, dock, cx);
        assert_eq!(kept(&home, cx), ["files"]);
        assert_eq!(icon(&home, "files", cx), files);
        assert!(!home.read_with(cx, |home, cx| home.screen.read(cx).editing()));

        let first = button(&home, 0, cx);
        drag(settings, point(first.x - px(10.), first.y), cx);
        assert_eq!(kept(&home, cx), ["settings", "files"]);

        let (first, last) = (button(&home, 0, cx), button(&home, 1, cx));
        drag(first, point(last.x + px(10.), last.y), cx);
        assert_eq!(kept(&home, cx), ["files", "settings"]);
    }

    #[gpui::test]
    fn dragging_from_search_keeps_apps_in_the_dock(cx: &mut TestAppContext) {
        let (home, cx) = open_home(cx);
        home.update_in(cx, |home, window, cx| home.on_dock(DockEvent::Search, window, cx));
        cx.run_until_parked();
        let screen = cx.update(|window, _| window.viewport_size());
        let result = home.read_with(cx, |home, cx| home.dock.read(cx).result_at(0)).unwrap();
        let first = home.read_with(cx, |home, cx| home.dock.read(cx).state().items[0].key.to_string());
        drag(result, point(screen.width / 2., screen.height - px(40.)), cx);
        assert_eq!(kept(&home, cx), [first]);
    }

    #[gpui::test]
    fn dragging_from_files_keeps_files_in_the_dock(cx: &mut TestAppContext) {
        let (home, cx) = open_home(cx);
        home.update_in(cx, |home, window, cx| home.on_dock(DockEvent::Open { key: "files".into() }, window, cx));
        cx.run_until_parked();
        let screen = cx.update(|window, _| {
            window.refresh();
            window.viewport_size()
        });
        cx.run_until_parked();
        let middle = screen.width / 2.;
        drag(point(middle, screen.height / 2.), point(middle, screen.height - px(40.)), cx);
        let kept = kept(&home, cx);
        assert!(matches!(&kept[..], [file] if file.starts_with("file:~/") && file.ends_with(".txt")), "{kept:?}");
    }

    #[gpui::test]
    fn a_kept_app_opens_closes_and_leaves_the_dock(cx: &mut TestAppContext) {
        let (home, cx) = open_home(cx);
        let pin = Pin::App { key: "settings".into() };
        let send = |event: DockEvent, cx: &mut VisualTestContext| {
            home.update_in(cx, |home, window, cx| home.on_dock(event, window, cx));
            cx.run_until_parked();
        };
        let open = |cx: &mut VisualTestContext| {
            home.read_with(cx, |home, cx| home.dock.read(cx).state().windows.iter().map(|w| w.open).collect::<Vec<_>>())
        };
        send(DockEvent::Pin { pins: vec![pin.clone()], before: None }, cx);
        assert_eq!(open(cx), [false]);
        send(DockEvent::Open { key: "settings".into() }, cx);
        assert_eq!(open(cx), [true]);
        send(DockEvent::Close { key: "settings".into() }, cx);
        assert_eq!(open(cx), [false]);
        send(DockEvent::Unpin { pin }, cx);
        assert!(open(cx).is_empty());
    }
}
