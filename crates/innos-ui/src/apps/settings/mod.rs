mod account;
pub(crate) mod appearance;
pub(crate) mod apps;
pub(crate) mod backups;
mod backup_policy;
mod cloud;
mod cloud_link;
mod computer;
mod defaults;
mod developer;
mod displays;
pub(crate) mod kit;
mod network;
mod offsite;
mod people;
mod permissions;
mod phones;
mod pointer;
mod power;
mod servers;
mod sound;
mod fleet_updates;
mod system_updates;
mod tailscale;
mod alerts;
mod audit;
mod roles;
mod search;
pub mod bluetooth;
mod updates;

use api::{InnaticalIdLink, Status};
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
    apps::sidebar::{self, nav_item, sidebar_heading, split_with},
    dialog,
    errors::{error_text, innatical_id_error},
    measure::Width,
    parts::problem,
    session::{Browser, Session, SignOut},
    theme::Theme,
    widgets::{Disable, Size, Variant, button, icon},
};

/// The widest a page gets, so a row's name and its control stay close together.
const PAGE: f32 = 880.;

use appearance::appearance;
use apps::Apps;
use backups::Backups;
use computer::{Computer, Page};
use defaults::Defaults;
use developer::Developer;
use displays::Displays;
use account::{SigningIn, id_card, main_button, manage, side_button};
use kit::{avatar, hero};
use network::Network;
use people::People;
use permissions::Permissions;
use pointer::Pointer;
use power::Power;
use servers::Servers;
pub(crate) use servers::tag;
use sound::Sound;
use updates::Updates;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    About,
    Wifi,
    Network,
    Bluetooth,
    Devices,
    Sound,
    Displays,
    Power,
    Pointer,
    Time,
    Keyboard,
    Defaults,
    Permissions,
    Apps,
    Servers,
    People,
    Backups,
    Updates,
    Appearance,
    Cloud,
    Tailscale,
    Alerts,
    Audit,
    Account,
    Developer,
    Search,
}

type Group = (Option<&'static str>, &'static [Section]);

const DESKTOP: &[Group] = &[
    (None, &[Section::Account, Section::Appearance]),
    (Some("Connections"), &[Section::Wifi, Section::Bluetooth, Section::Network, Section::Devices]),
    (Some("Device"), &[Section::Sound, Section::Displays, Section::Power, Section::Keyboard, Section::Pointer]),
    (Some("Apps"), &[Section::Search, Section::Defaults, Section::Permissions]),
    (Some("System"), &[Section::Updates, Section::People, Section::Time, Section::Developer, Section::About]),
];

const SERVER: &[Group] = &[
    (None, &[Section::Account, Section::Appearance, Section::Search]),
    (Some("Server"), &[Section::Apps, Section::Backups, Section::Servers, Section::Updates]),
    (Some("Access"), &[Section::People, Section::Cloud, Section::Tailscale, Section::Developer]),
    (Some("Activity"), &[Section::Alerts, Section::Audit]),
];

impl Section {
    fn name(self) -> &'static str {
        match self {
            Section::About => "About",
            Section::Wifi => "Wi-Fi",
            Section::Network => "Network",
            Section::Bluetooth => "Bluetooth",
            Section::Devices => "Devices",
            Section::Sound => "Sound",
            Section::Displays => "Displays",
            Section::Power => "Power",
            Section::Pointer => "Mouse and trackpad",
            Section::Time => "Date and time",
            Section::Keyboard => "Keyboard",
            Section::Defaults => "Default apps",
            Section::Permissions => "App permissions",
            Section::Apps => "Services",
            Section::Servers => "Servers",
            Section::People => "People",
            Section::Backups => "Backups",
            Section::Updates => "Updates",
            Section::Appearance => "Appearance",
            Section::Cloud => "Cloud",
            Section::Tailscale => "Tailscale",
            Section::Alerts => "Alerts",
            Section::Audit => "Audit log",
            Section::Account => "Account",
            Section::Developer => "Developer",
            Section::Search => "Search",
        }
    }

    /// What else someone may type to find it.
    fn also(self) -> &'static [&'static str] {
        match self {
            Section::About => &["hostname", "computer name", "version", "hardware", "restart"],
            Section::Wifi => &["wireless", "internet", "wlan"],
            Section::Network => &["internet", "ethernet", "ip address", "dns"],
            Section::Bluetooth => &["headphones", "pair"],
            Section::Devices => &["phones", "iphone", "mobile", "pair", "companion"],
            Section::Sound => &["volume", "speakers", "microphone", "audio"],
            Section::Displays => &["screen", "monitor", "resolution", "scale", "brightness", "hdr", "refresh rate"],
            Section::Power => &["battery", "sleep"],
            Section::Pointer => &["touchpad", "scrolling", "cursor", "speed"],
            Section::Time => &["clock", "timezone", "time zone"],
            Section::Keyboard => &["layout", "language", "shortcuts"],
            Section::Defaults => &["browser"],
            Section::Permissions => &["privacy", "camera", "microphone", "access"],
            Section::Apps => &["containers"],
            Section::Servers => &["cluster", "nodes"],
            Section::People => &["users", "accounts", "roles"],
            Section::Backups => &["restore"],
            Section::Updates => &["upgrade", "version"],
            Section::Appearance => &["wallpaper", "background", "photo", "theme", "dark mode", "light mode", "accent", "color", "icons"],
            Section::Cloud => &["innaticalcloud", "remote access"],
            Section::Tailscale => &["vpn"],
            Section::Alerts => &["notifications", "webhook"],
            Section::Audit => &["history"],
            Section::Account => &["password", "sign out", "sign in", "fingerprint", "innaticalid"],
            Section::Developer => &["ssh", "tokens", "api"],
            Section::Search => &["index"],
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Section::About => "laptop",
            Section::Wifi => "wifi",
            Section::Network => "globe",
            Section::Bluetooth => "bluetooth",
            Section::Devices => "mobile",
            Section::Sound => "volume-high",
            Section::Displays => "display",
            Section::Power => "battery-full",
            Section::Pointer => "computer-mouse",
            Section::Time => "clock",
            Section::Keyboard => "keyboard",
            Section::Defaults => "browser",
            Section::Permissions => "shield-check",
            Section::Apps => "cube",
            Section::Servers => "server",
            Section::People => "users",
            Section::Backups => "clock-rotate-left",
            Section::Updates => "arrows-rotate",
            Section::Appearance => "palette",
            Section::Cloud => "cloud",
            Section::Tailscale => "link",
            Section::Alerts => "triangle-exclamation",
            Section::Audit => "list",
            Section::Account => "circle-user",
            Section::Developer => "code",
            Section::Search => "magnifying-glass",
        }
    }
}

/// Who's looking and at what, which decides the sections there are.
struct Viewer<'a> {
    status: Option<&'a Status>,
    on_desktop: bool,
    pro: bool,
}

impl Viewer<'_> {
    fn role(&self, role: &str) -> Option<bool> {
        self.status.and_then(|s| s.user.as_ref()).map(|u| u.role == role)
    }

    fn admin(&self) -> bool {
        self.role("admin").unwrap_or(true)
    }

    /// Whether someone's roles let them into a section that's otherwise for admins.
    fn may_open(&self, section: Section) -> bool {
        let permission = match section {
            Section::People => "people",
            Section::Updates => "servers",
            Section::Audit => "audit",
            _ => return false,
        };
        self.status.and_then(|s| s.reach.as_ref()).is_some_and(|reach| reach.may(permission))
    }

    fn cloud(&self) -> bool {
        self.status.is_some_and(|s| s.cloud)
    }

    fn server(&self) -> bool {
        self.status.map_or(!self.on_desktop, |s| s.server)
    }

    fn local(&self) -> bool {
        self.status.is_some_and(|s| s.server && s.mode == "local")
    }

    fn allowed(&self, section: Section) -> bool {
        match section {
            Section::Account | Section::Appearance => true,
            Section::Search => !self.role("limited").unwrap_or(false),
            Section::Keyboard => self.on_desktop && self.admin(),
            Section::About
            | Section::Wifi
            | Section::Network
            | Section::Bluetooth
            | Section::Devices
            | Section::Sound
            | Section::Displays
            | Section::Power
            | Section::Pointer
            | Section::Time
            | Section::Defaults
            | Section::Permissions => self.on_desktop,
            Section::Servers => self.admin() && self.pro,
            Section::Cloud => self.admin() && (self.cloud() || self.local()),
            section => self.admin() || self.may_open(section),
        }
    }

    fn shown(&self) -> Vec<(Option<&'static str>, Vec<Section>)> {
        let groups = if self.server() { SERVER } else { DESKTOP };
        groups
            .iter()
            .map(|&(name, sections)| (name, sections.iter().copied().filter(|s| self.allowed(*s)).collect::<Vec<_>>()))
            .filter(|(_, sections)| !sections.is_empty())
            .collect()
    }
}

/// The sections someone can open, and what else each can be found by.
pub(crate) fn pages(cx: &App) -> Vec<(&'static str, &'static [&'static str])> {
    let Some(status) = crate::data::query_ref::<crate::data::Status>(cx) else { return Vec::new() };
    let viewer = Viewer { status: Some(&status), on_desktop: !status.server, pro: crate::launch::pro(cx) };
    viewer.shown().into_iter().flat_map(|(_, sections)| sections).map(|s| (s.name(), s.also())).collect()
}

pub struct Settings {
    /// The compositor's window it's in, if it's in one.
    window: Option<u32>,
    open: Option<Section>,
    on_desktop: bool,
    status: Option<Status>,
    pro: bool,
    pending: bool,
    problem: Option<SharedString>,
    updates: Option<Entity<Updates>>,
    people: Option<Entity<People>>,
    servers: Option<Entity<Servers>>,
    apps: Option<Entity<Apps>>,
    backups: Option<Entity<Backups>>,
    developer: Option<Entity<Developer>>,
    computer: Option<Entity<Computer>>,
    network: Option<Entity<Network>>,
    bluetooth: Option<Entity<bluetooth::Bluetooth>>,
    phones: Option<Entity<phones::Phones>>,
    sound: Option<Entity<Sound>>,
    displays: Option<Entity<Displays>>,
    power: Option<Entity<Power>>,
    pointer: Option<Entity<Pointer>>,
    defaults: Option<Entity<Defaults>>,
    permissions: Option<Entity<Permissions>>,
    account: Option<Entity<cloud::Account>>,
    signing_in: Option<Entity<SigningIn>>,
    cloud_link: Option<Entity<cloud_link::CloudLink>>,
    innatical_id: Option<InnaticalIdLink>,
    tailscale: Option<Entity<tailscale::Tailscale>>,
    alerts: Option<Entity<alerts::Alerts>>,
    audit: Option<Entity<audit::Audit>>,
    search: Option<Entity<search::Search>>,
    width: Width,
}

impl Settings {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let areas = &["account", "cloud", "edition", "remote", "people"];
        crate::sync::on(areas, cx, |this, cx| this.load(cx));
        let returned = crate::session::innatical_id_return(cx);
        let mut this = Self {
            window: None,
            open: returned.as_ref().map(|_| Section::Account),
            on_desktop: crate::compositor::present(cx),
            status: crate::data::query_ref::<crate::data::Status>(cx),
            pro: false,
            pending: false,
            problem: match returned {
                Some(Err(code)) => Some(innatical_id_error(&code).into()),
                _ => None,
            },
            updates: None,
            people: None,
            servers: None,
            apps: None,
            backups: None,
            developer: None,
            computer: None,
            network: None,
            bluetooth: None,
            phones: None,
            sound: None,
            displays: None,
            power: None,
            pointer: None,
            defaults: None,
            permissions: None,
            account: None,
            signing_in: None,
            cloud_link: None,
            innatical_id: None,
            tailscale: None,
            alerts: None,
            audit: None,
            search: None,
            width: Width::default(),
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let status = api.status().await.ok();
            if let Some(status) = &status {
                crate::place::remember(status);
            }
            let admin = status
                .as_ref()
                .and_then(|s| s.user.as_ref())
                .is_none_or(|u| u.role == "admin");
            let pro = if admin {
                api.edition().await.is_ok_and(|e| e.edition != "home")
            } else {
                false
            };
            let _ = this.update(cx, |this, cx| {
                this.status = status;
                this.pro = pro;
                this.load_innatical_id(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn show(&mut self, name: &str, cx: &mut Context<Self>) {
        let mut all = DESKTOP.iter().chain(SERVER).flat_map(|group| group.1.iter().copied());
        match all.find(|section| section.name().eq_ignore_ascii_case(name)) {
            Some(section) => self.open(section, cx),
            None => {
                self.open = None;
                cx.notify();
            }
        }
    }

    fn viewer(&self) -> Viewer<'_> {
        Viewer { status: self.status.as_ref(), on_desktop: self.on_desktop, pro: self.pro }
    }

    fn admin(&self) -> bool {
        self.viewer().admin()
    }

    fn cloud(&self) -> bool {
        self.viewer().cloud()
    }

    fn server(&self) -> bool {
        self.viewer().server()
    }

    fn local(&self) -> bool {
        self.viewer().local()
    }

    fn load_innatical_id(&mut self, cx: &mut Context<Self>) {
        if !self.local() {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let found = api.innatical_id().await.ok();
            let _ = this.update(cx, |this, cx| {
                this.innatical_id = found;
                cx.notify();
            });
        })
        .detach();
    }

    fn linked(&self) -> bool {
        self.cloud() || !self.local() || self.innatical_id.as_ref().is_some_and(|id| id.cloud)
    }

    fn shown(&self) -> Vec<(Option<&'static str>, Vec<Section>)> {
        let mut shown = self.viewer().shown();
        if !self.linked() && self.open != Some(Section::Cloud) {
            for (_, sections) in &mut shown {
                sections.retain(|section| *section != Section::Cloud);
            }
        }
        shown
    }

    fn current(&self, shown: &[(Option<&'static str>, Vec<Section>)]) -> Section {
        self.open
            .filter(|open| shown.iter().any(|(_, sections)| sections.contains(open)))
            .unwrap_or(Section::Appearance)
    }

    fn reopen(&mut self, section: Section, cx: &mut Context<Self>) {
        match section {
            Section::Wifi | Section::Network => refresh(&self.network, cx, Network::refresh),
            Section::Bluetooth => refresh(&self.bluetooth, cx, bluetooth::Bluetooth::refresh),
            Section::Devices => refresh(&self.phones, cx, phones::Phones::refresh),
            Section::Sound => refresh(&self.sound, cx, Sound::refresh),
            Section::Displays => refresh(&self.displays, cx, Displays::refresh),
            Section::Power => refresh(&self.power, cx, Power::refresh),
            Section::Pointer => refresh(&self.pointer, cx, Pointer::refresh),
            Section::Defaults => refresh(&self.defaults, cx, Defaults::refresh),
            Section::Permissions => refresh(&self.permissions, cx, Permissions::refresh),
            Section::Cloud => refresh(&self.cloud_link, cx, cloud_link::CloudLink::refresh),
            Section::Account => {
                refresh(&self.account, cx, cloud::Account::refresh);
                refresh(&self.signing_in, cx, SigningIn::refresh);
                self.load_innatical_id(cx);
            }
            Section::Tailscale => refresh(&self.tailscale, cx, tailscale::Tailscale::refresh),
            Section::Alerts => refresh(&self.alerts, cx, alerts::Alerts::refresh),
            Section::Audit => refresh(&self.audit, cx, audit::Audit::refresh),
            Section::Search => refresh(&self.search, cx, search::Search::refresh),
            _ => {}
        }
    }

    fn computer(&mut self, page: Page, cx: &mut Context<Self>) -> AnyElement {
        let computer = self
            .computer
            .get_or_insert_with(|| cx.new(|cx| Computer::new(page, cx)))
            .clone();
        computer.update(cx, |c, cx| {
            if c.page != page {
                c.page = page;
                cx.notify();
            }
        });
        computer.into_any_element()
    }

    fn network(&mut self, page: network::Page, cx: &mut Context<Self>) -> AnyElement {
        if self.network.is_none() {
            let network = cx.new(|cx| Network::new(page, cx));
            cx.subscribe(&network, |this, _, _: &network::OpenWifi, cx| this.open(Section::Wifi, cx)).detach();
            self.network = Some(network);
        }
        let Some(network) = self.network.clone() else {
            return div().into_any_element();
        };
        network.update(cx, |n, cx| {
            if n.page != page {
                n.page = page;
                cx.notify();
            }
        });
        network.into_any_element()
    }

    fn sign_out(&mut self, unlink: bool, window: &mut Window, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        let done = cx.try_global::<SignOut>().map(|s| s.0.clone());
        self.pending = true;
        cx.notify();
        cx.spawn_in(window, async move |_, cx| {
            if unlink {
                let _ = api.unlink().await;
            }
            api.sign_out().await;
            let _ = cx.update(|_, cx| crate::prefs::remember_wallpaper(None, cx));
            if let Some(done) = done {
                let _ = cx.update(|window, cx| done(window, cx));
            }
        })
        .detach();
    }

    fn username(&self) -> String {
        self.status.as_ref().and_then(|s| s.user.as_ref()).map(|u| u.username.clone()).unwrap_or_default()
    }

    fn account(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let name = self.username();
        let kind = match self.status.as_ref().and_then(|s| s.user.as_ref()).map(|u| u.role.as_str()) {
            Some("admin") => "Admin",
            Some("limited") => "Limited",
            _ => "Standard",
        };
        let host = cx.global::<Session>().host.clone();
        let out = button("sign-out", "Sign out", Variant::Outline, Size::Default, theme)
            .disabled(self.pending)
            .on_click(cx.listener(|_, _, _, cx| {
                let this = cx.entity().downgrade();
                dialog::confirm(
                    "Sign out?",
                    crate::place::pick("You'll have to sign in again.", "Open apps will close."),
                    "Sign out",
                    move |window, cx| {
                        let _ = this.update(cx, |this, cx| this.sign_out(false, window, cx));
                    },
                    cx,
                );
            }));
        let server = self.server();
        let detail = if server { format!("{kind} on {host}") } else { kind.to_owned() };
        let id = if server {
            self.innatical_id_card(theme, cx)
        } else {
            Some(page(&mut self.account, cx, cloud::Account::new))
        };
        let known = self.status.is_some();
        let signing_in = known.then(|| self.signing_in.get_or_insert_with(|| cx.new(|cx| SigningIn::new(server, cx))).clone());
        div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(hero(avatar(&name, 64., theme), name, detail, theme).child(out))
            .children(id)
            .children(signing_in)
            .into_any_element()
    }

    fn cloud_link(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.cloud_link.is_none() {
            let leave: Option<cloud_link::Leave> = (!self.local()).then(|| {
                let this = cx.entity().downgrade();
                std::rc::Rc::new(move |window: &mut Window, cx: &mut gpui::App| {
                    let _ = this.update(cx, |this, cx| this.sign_out(true, window, cx));
                }) as cloud_link::Leave
            });
            let link = cx.new(|cx| cloud_link::CloudLink::new(leave, cx));
            cx.subscribe(&link, |this, _, _: &cloud_link::Confirmed, cx| this.load_innatical_id(cx))
                .detach();
            self.cloud_link = Some(link);
        }
        self.cloud_link.clone().map_or_else(|| div().into_any_element(), |link| link.into_any_element())
    }

    fn unlink_innatical_id(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.unlink_innatical_id().await;
            let found = api.innatical_id().await.ok();
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                }
                if found.is_some() {
                    this.innatical_id = found;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn innatical_id_card(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.cloud() && !self.local() {
            return Some(id_card(self.username(), None, vec![manage(theme)]).into_any_element());
        }
        let found = self.innatical_id.clone()?;
        if found.linked {
            let this = cx.entity().downgrade();
            let unlink = side_button("innatical-id-unlink", "Unlink", theme)
                .disabled(self.pending)
                .on_click(move |_, _, cx| {
                    let this = this.clone();
                    dialog::confirm(
                        "Unlink your innaticalID?",
                        "You'll sign in here with your username and password only.",
                        "Unlink",
                        move |_, cx| {
                            let _ = this.update(cx, |this, cx| this.unlink_innatical_id(cx));
                        },
                        cx,
                    );
                });
            let email = found.email.unwrap_or_else(|| "Linked".into());
            return Some(id_card(email, None, vec![manage(theme), unlink.into_any_element()]).into_any_element());
        }
        if !found.cloud {
            let start = main_button("innatical-id-cloud", "Set up", theme)
                .on_click(cx.listener(|this, _, _, cx| this.open(Section::Cloud, cx)));
            let detail = Some("Connect this server to innaticalCloud first");
            return self
                .admin()
                .then(|| id_card("Not linked", detail, vec![start.into_any_element()]).into_any_element());
        }
        let link = main_button("innatical-id-link", "Link", theme)
            .disabled(self.pending)
            .on_click(cx.listener(|this, _, _, cx| {
                if this.pending {
                    return;
                }
                let api = cx.global::<Session>().api.clone();
                this.pending = true;
                this.problem = None;
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let result = api.link_innatical_id().await;
                    let _ = this.update(cx, |this, cx| {
                        this.pending = false;
                        match result {
                            Ok(url) => {
                                if let Some(browser) = cx.try_global::<Browser>() {
                                    (browser.go)(&url);
                                }
                            }
                            Err(error) => this.problem = Some(error_text(&error).into()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }));
        let detail = Some("Sign in here without a password");
        Some(id_card("Not linked", detail, vec![link.into_any_element()]).into_any_element())
    }

    fn open(&mut self, section: Section, cx: &mut Context<Self>) {
        sidebar::show(cx.entity_id(), section.name(), cx);
        if self.open != Some(section) {
            if self.open == Some(Section::Devices) {
                refresh(&self.phones, cx, phones::Phones::leave);
            }
            self.reopen(section, cx);
            if self.window.is_some() {
                let route = serde_json::json!({ "type": "route", "route": section.name() });
                crate::compositor::send_as(self.window, route, cx);
            }
        }
        self.open = Some(section);
        self.problem = None;
        cx.notify();
    }

    /// The person signed in, above the sections.
    fn person(&self, current: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let name = self.username();
        let listing = sidebar::listing(cx.entity_id(), cx);
        let (current, hover) = (current && !listing, theme.foreground.alpha(0.05));
        div()
            .id("person")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .min_w_0()
            .mb_1()
            .h(px(52.))
            .px(px(8.))
            .rounded_full()
            .cursor_pointer()
            .when(current, |el| el.bg(theme.primary.mix_oklch(12.0, theme.panel)))
            .when(!current, |el| el.hover(move |s| s.bg(hover)))
            .on_click(cx.listener(|this, _, _, cx| this.open(Section::Account, cx)))
            .child(avatar(&name, 36., theme))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().line_height(px(20.)).font_weight(FontWeight::SEMIBOLD).child(name))
                    .child(div().truncate().text_size(px(13.)).line_height(px(16.)).text_color(theme.mist).child("Account")),
            )
            .when(listing, |el| {
                el.child(icon("chevron-right").size_3().mr(px(6.)).flex_none().text_color(theme.mist))
            })
            .into_any_element()
    }
}

fn page<V: Render>(slot: &mut Option<Entity<V>>, cx: &mut Context<Settings>, new: fn(&mut Context<V>) -> V) -> AnyElement {
    slot.get_or_insert_with(|| cx.new(new)).clone().into_any_element()
}

fn refresh<V: 'static>(slot: &Option<Entity<V>>, cx: &mut Context<Settings>, run: fn(&mut V, &mut Context<V>)) {
    if let Some(entity) = slot {
        entity.update(cx, run);
    }
}

/// Settings at `route`, and the name of its page for the window's bar.
pub fn open(window: Option<u32>, route: &str, cx: &mut App) -> (AnyView, AnyView) {
    let settings = cx.new(|cx| Settings { window, ..Settings::new(cx) });
    if !route.is_empty() {
        settings.update(cx, |settings, cx| settings.show(route, cx));
    }
    let bar = cx.new(|cx| {
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        Bar(settings.clone())
    });
    (settings.into(), bar.into())
}

struct Bar(Entity<Settings>);

impl Render for Bar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lined = sidebar::line(self.0.entity_id(), cx).is_some();
        let settings = self.0.read(cx);
        let name = settings.current(&settings.shown()).name();
        div().flex_1().min_w_0().when(lined, |el| el.child(sidebar::heading(name, None, None, cx.global::<Theme>())))
    }
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let shown = self.shown();
        let open = Some(self.current(&shown));
        let mut nav = Vec::new();
        for (group, sections) in &shown {
            if let Some(group) = group {
                nav.push(sidebar_heading(group, false, &theme));
            }
            for &section in sections {
                let current = open == Some(section);
                if section == Section::Account {
                    nav.push(self.person(current, &theme, cx));
                    continue;
                }
                nav.push(
                    nav_item(cx.entity_id(), section.name(), section.glyph(), current, &theme, cx)
                        .on_click(cx.listener(move |this, _, _, cx| this.open(section, cx)))
                        .into_any_element(),
                );
            }
        }
        let body = match open {
            None => div().into_any_element(),
            Some(Section::About) => self.computer(Page::About, cx),
            Some(Section::Time) => self.computer(Page::Time, cx),
            Some(Section::Keyboard) => self.computer(Page::Keyboard, cx),
            Some(Section::Wifi) => self.network(network::Page::Wifi, cx),
            Some(Section::Network) => self.network(network::Page::Network, cx),
            Some(Section::Bluetooth) => page(&mut self.bluetooth, cx, bluetooth::Bluetooth::new),
            Some(Section::Devices) => page(&mut self.phones, cx, phones::Phones::new),
            Some(Section::Sound) => page(&mut self.sound, cx, Sound::new),
            Some(Section::Displays) => page(&mut self.displays, cx, Displays::new),
            Some(Section::Power) => page(&mut self.power, cx, Power::new),
            Some(Section::Pointer) => page(&mut self.pointer, cx, Pointer::new),
            Some(Section::Defaults) => page(&mut self.defaults, cx, Defaults::new),
            Some(Section::Permissions) => page(&mut self.permissions, cx, Permissions::new),
            Some(Section::Appearance) => appearance(self.width.get() + 40.0, &theme, cx),
            Some(Section::Account) => self.account(&theme, cx),
            Some(Section::Cloud) => self.cloud_link(cx),
            Some(Section::Tailscale) => page(&mut self.tailscale, cx, tailscale::Tailscale::new),
            Some(Section::Alerts) => page(&mut self.alerts, cx, alerts::Alerts::new),
            Some(Section::Audit) => page(&mut self.audit, cx, audit::Audit::new),
            Some(Section::Search) => page(&mut self.search, cx, search::Search::new),
            Some(Section::Updates) => self
                .updates
                .get_or_insert_with(|| cx.new(Updates::new))
                .clone()
                .into_any_element(),
            Some(Section::Apps) => self
                .apps
                .get_or_insert_with(|| cx.new(Apps::new))
                .clone()
                .into_any_element(),
            Some(Section::Servers) => self
                .servers
                .get_or_insert_with(|| cx.new(Servers::new))
                .clone()
                .into_any_element(),
            Some(Section::People) => self
                .people
                .get_or_insert_with(|| cx.new(People::new))
                .clone()
                .into_any_element(),
            Some(Section::Backups) => self
                .backups
                .get_or_insert_with(|| cx.new(Backups::new))
                .clone()
                .into_any_element(),
            Some(Section::Developer) => self
                .developer
                .get_or_insert_with(|| cx.new(Developer::new))
                .clone()
                .into_any_element(),
        };
        let lined = sidebar::line(cx.entity_id(), cx).is_some();
        let body = div().w_full().max_w(px(PAGE)).when(!lined, |el| el.mx_auto()).child(body).into_any_element();
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .child(self.width.probe(cx.entity_id()))
            .child(split_with(cx.entity_id(), "settings", nav, body, false, &theme, cx))
    }
}
