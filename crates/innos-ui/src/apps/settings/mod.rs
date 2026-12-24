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
mod pointer;
mod power;
mod servers;
mod sound;
mod system_updates;
mod tailscale;
mod alerts;
mod audit;
mod roles;
pub mod bluetooth;
mod updates;

use api::{ApiError, InnaticalIdLink, Remote, Status};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
    apps::sidebar::{self, nav_item, sidebar_heading, split},
    dialog,
    errors::{error_text, innatical_id_error},
    measure::Width,
    parts::problem,
    session::{Browser, Session, SignOut},
    theme::Theme,
    widgets::{Size, Variant, button},
};

use appearance::appearance;
use apps::Apps;
use backups::Backups;
use computer::{Computer, Page};
use defaults::Defaults;
use developer::Developer;
use displays::Displays;
use network::Network;
use people::People;
use permissions::Permissions;
use pointer::Pointer;
use power::Power;
use servers::Servers;
use sound::Sound;
use updates::Updates;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    About,
    Network,
    Bluetooth,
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    System,
    Input,
    Personal,
    Apps,
    Advanced,
}

impl Group {
    fn label(self) -> &'static str {
        match self {
            Group::System => "System",
            Group::Input => "Input and time",
            Group::Personal => "Personal",
            Group::Apps => "Apps and data",
            Group::Advanced => "Advanced",
        }
    }
}

type Entry = (Section, &'static str, &'static str, Group, bool, bool);

const SECTIONS: [Entry; 23] = [
    (Section::About, "About", "laptop", Group::System, false, true),
    (Section::Network, "Wi-Fi and network", "wifi", Group::System, false, true),
    (Section::Bluetooth, "Bluetooth", "bluetooth", Group::System, false, true),
    (Section::Sound, "Sound", "volume-high", Group::System, false, true),
    (Section::Displays, "Displays", "display", Group::System, false, true),
    (Section::Power, "Power", "battery-full", Group::System, false, true),
    (Section::Updates, "Updates", "arrows-rotate", Group::System, true, false),
    (Section::Pointer, "Mouse and trackpad", "computer-mouse", Group::Input, false, true),
    (Section::Keyboard, "Keyboard", "keyboard", Group::Input, true, true),
    (Section::Time, "Date and time", "clock", Group::Input, false, true),
    (Section::Account, "Account", "circle-user", Group::Personal, false, false),
    (Section::Appearance, "Appearance", "palette", Group::Personal, false, false),
    (Section::People, "People", "users", Group::Personal, true, false),
    (Section::Apps, "Services", "cube", Group::Apps, true, false),
    (Section::Defaults, "Default apps", "browser", Group::Apps, false, true),
    (Section::Permissions, "App permissions", "shield-check", Group::Apps, false, true),
    (Section::Backups, "Backups", "clock-rotate-left", Group::Apps, true, false),
    (Section::Servers, "Servers", "server", Group::System, true, false),
    (Section::Alerts, "Alerts", "triangle-exclamation", Group::System, true, false),
    (Section::Audit, "Audit log", "list", Group::System, true, false),
    (Section::Cloud, "innaticalCloud", "cloud", Group::Advanced, true, false),
    (Section::Tailscale, "Tailscale", "link", Group::Advanced, true, false),
    (Section::Developer, "Developer", "code", Group::Advanced, true, false),
];

const DESKTOP_ACCOUNT: Entry = (Section::Cloud, "innaticalID", "cloud", Group::Personal, false, false);

pub struct Settings {
    open: Option<Section>,
    on_desktop: bool,
    status: Option<Status>,
    pro: bool,
    remote: Option<Result<Remote, ApiError>>,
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
    sound: Option<Entity<Sound>>,
    displays: Option<Entity<Displays>>,
    power: Option<Entity<Power>>,
    pointer: Option<Entity<Pointer>>,
    defaults: Option<Entity<Defaults>>,
    permissions: Option<Entity<Permissions>>,
    account: Option<Entity<cloud::Account>>,
    cloud_link: Option<Entity<cloud_link::CloudLink>>,
    innatical_id: Option<InnaticalIdLink>,
    tailscale: Option<Entity<tailscale::Tailscale>>,
    alerts: Option<Entity<alerts::Alerts>>,
    audit: Option<Entity<audit::Audit>>,
    width: Width,
}

const LOCAL_PROBLEMS: [(&str, &str); 5] = [
    (
        "port_in_use",
        "Something else on the server is using port 443. Stop it, or move it to another port.",
    ),
    (
        "port_denied",
        "innaticalOS isn't allowed to use port 443 on the server.",
    ),
    ("port_failed", "Couldn't open port 443 on the server."),
    (
        "no_home_address",
        "Couldn't find the server's address on your home network.",
    ),
    (
        "publish_failed",
        "Couldn't reach innaticalCloud to publish the address. It'll try again in a few minutes.",
    ),
];

impl Settings {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let areas = &["account", "cloud", "edition", "remote", "people"];
        crate::sync::on(areas, cx, |this, cx| this.load(cx));
        let returned = crate::session::innatical_id_return(cx);
        let mut this = Self {
            open: returned.as_ref().map(|_| Section::Account),
            on_desktop: crate::compositor::present(cx),
            status: crate::data::query_ref::<crate::data::Status>(cx),
            pro: false,
            remote: None,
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
            sound: None,
            displays: None,
            power: None,
            pointer: None,
            defaults: None,
            permissions: None,
            account: None,
            cloud_link: None,
            innatical_id: None,
            tailscale: None,
            alerts: None,
            audit: None,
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
            let cloud = status.as_ref().is_some_and(|s| s.cloud);
            let remote = if cloud && admin {
                Some(api.remote().await)
            } else {
                None
            };
            let _ = this.update(cx, |this, cx| {
                this.status = status;
                this.pro = pro;
                this.remote = remote;
                this.load_innatical_id(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn show(&mut self, name: &str) {
        self.open = SECTIONS.iter().find(|entry| entry.1.eq_ignore_ascii_case(name)).map(|entry| entry.0);
    }

    fn admin(&self) -> bool {
        self.status
            .as_ref()
            .and_then(|s| s.user.as_ref())
            .is_none_or(|u| u.role == "admin")
    }

    /// Whether someone's roles let them into a section that's otherwise for admins.
    fn may_open(&self, section: Section) -> bool {
        let permission = match section {
            Section::People => "people",
            Section::Updates => "servers",
            Section::Audit => "audit",
            _ => return false,
        };
        self.status
            .as_ref()
            .and_then(|s| s.reach.as_ref())
            .is_some_and(|reach| reach.may(permission))
    }

    fn cloud(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.cloud)
    }

    fn server(&self) -> bool {
        self.status.as_ref().is_none_or(|s| s.server)
    }

    fn local(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.server && s.mode == "local")
    }

    fn load_innatical_id(&mut self, cx: &mut Context<Self>) {
        if !self.local() || !cx.has_global::<Browser>() {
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

    fn shown(&self) -> Vec<&'static Entry> {
        let server = self.server();
        let mut shown: Vec<&'static Entry> = SECTIONS
            .iter()
            .map(|entry| if entry.0 == Section::Cloud && !server { &DESKTOP_ACCOUNT } else { entry })
            .filter(|(section, _, _, _, admin, desktop_only)| {
                if (*admin && !self.admin() && !self.may_open(*section)) || (*desktop_only && !self.on_desktop) {
                    return false;
                }
                match section {
                    Section::Apps | Section::Backups | Section::Tailscale | Section::Alerts | Section::Audit if !server => false,
                    Section::Servers => server && self.pro,
                    Section::Cloud => self.cloud() || !server || self.local(),
                    Section::Account => !self.cloud() || !self.admin() || self.local(),
                    _ => true,
                }
            })
            .collect();
        shown.sort_by_key(|entry| match entry.3 {
            Group::Personal if server => 0,
            Group::Apps if server => 1,
            group => group as u8 + 2,
        });
        shown
    }

    fn reopen(&mut self, section: Section, cx: &mut Context<Self>) {
        match section {
            Section::Network => refresh(&self.network, cx, Network::refresh),
            Section::Bluetooth => refresh(&self.bluetooth, cx, bluetooth::Bluetooth::refresh),
            Section::Sound => refresh(&self.sound, cx, Sound::refresh),
            Section::Displays => refresh(&self.displays, cx, Displays::refresh),
            Section::Power => refresh(&self.power, cx, Power::refresh),
            Section::Pointer => refresh(&self.pointer, cx, Pointer::refresh),
            Section::Defaults => refresh(&self.defaults, cx, Defaults::refresh),
            Section::Permissions => refresh(&self.permissions, cx, Permissions::refresh),
            Section::Cloud => {
                refresh(&self.account, cx, cloud::Account::refresh);
                refresh(&self.cloud_link, cx, cloud_link::CloudLink::refresh);
            }
            Section::Account => self.load_innatical_id(cx),
            Section::Tailscale => refresh(&self.tailscale, cx, tailscale::Tailscale::refresh),
            Section::Alerts => refresh(&self.alerts, cx, alerts::Alerts::refresh),
            Section::Audit => refresh(&self.audit, cx, audit::Audit::refresh),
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

    fn run(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api) -> Result<(), ApiError> + 'static,
    ) {
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                }
                cx.notify();
            });
        })
        .detach();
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
            if let Some(done) = done {
                let _ = cx.update(|window, cx| done(window, cx));
            }
        })
        .detach();
    }

    fn row(
        title: impl IntoElement,
        detail: impl IntoElement,
        actions: impl IntoElement,
        theme: &Theme,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(
                        div()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child(detail),
                    ),
            )
            .child(actions)
    }

    fn account(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let name = self
            .status
            .as_ref()
            .and_then(|s| s.user.as_ref())
            .map(|u| u.username.clone())
            .unwrap_or_default();
        let host = cx.global::<Session>().host.clone();
        let out = button("sign-out", "Sign out", Variant::Ghost, Size::Default, theme)
            .border_1()
            .border_color(theme.border)
            .when(self.pending, |el| el.opacity(0.5))
            .on_click(cx.listener(|this, _, window, cx| this.sign_out(false, window, cx)));
        div()
            .flex()
            .flex_col()
            .gap_5()
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(Self::row(name, format!("Signed in on {host}"), out, theme))
            .children(self.innatical_id_row(theme, cx))
            .into_any_element()
    }

    fn cloud_link(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.cloud_link.is_none() {
            let link = cx.new(cloud_link::CloudLink::new);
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

    fn innatical_id_row(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let found = self.innatical_id.filter(|found| found.cloud)?;
        if found.linked {
            let this = cx.entity().downgrade();
            let unlink = button("innatical-id-unlink", "Unlink", Variant::Ghost, Size::Default, theme)
                .border_1()
                .border_color(theme.border)
                .when(self.pending, |el| el.opacity(0.5))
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
            return Some(
                Self::row("innaticalID", "Linked. You can sign in here with it or with your password.", unlink, theme)
                    .into_any_element(),
            );
        }
        let link = button("innatical-id-link", "Link innaticalID", Variant::Primary, Size::Default, theme)
            .when(self.pending, |el| el.opacity(0.5))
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
        Some(
            Self::row("innaticalID", "Link your innaticalID to sign in here with it too.", link, theme)
                .into_any_element(),
        )
    }

    fn cloud_page(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut page = div().flex().flex_col().gap_5();
        let trouble = self.problem.clone().or_else(|| match &self.remote {
            Some(Err(error)) => Some(error_text(error).into()),
            _ => None,
        });
        page = page.children(trouble.map(|p| problem(p, theme)));
        let Some(Ok(remote)) = &self.remote else {
            return page.into_any_element();
        };
        let Some(link) = remote.link.clone() else {
            return page.into_any_element();
        };
        let linked = jiff::Timestamp::from_second(link.linked_at)
            .map(|t| {
                t.to_zoned(jiff::tz::TimeZone::system())
                    .strftime("%b %-d, %Y")
                    .to_string()
            })
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        let unlink = button("unlink", "Unlink", Variant::Ghost, Size::Small, theme).text_color(theme.mist).on_click(move |_, _, cx| {
            let this = this.clone();
            dialog::confirm(
                "Unlink this server?",
                "You'll lose this page and have to set up the server again on its own network. Your apps keep running.",
                "Unlink",
                move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.sign_out(true, window, cx));
                },
                cx,
            );
        });
        let out = button(
            "cloud-sign-out",
            "Sign out",
            Variant::Ghost,
            Size::Default,
            theme,
        )
        .border_1()
        .border_color(theme.border)
        .on_click(cx.listener(|this, _, window, cx| this.sign_out(false, window, cx)));
        let detail = if link.local {
            if remote.local {
                "Direct at home, with no speed limit.".to_owned()
            } else if let Some(code) = &remote.local_problem {
                LOCAL_PROBLEMS
                    .iter()
                    .find(|(c, _)| c == code)
                    .map(|(_, t)| (*t).to_owned())
                    .unwrap_or_default()
            } else {
                "Setting it up. This needs port 443 on the server.".to_owned()
            }
        } else {
            "Direct at home, with no speed limit. Puts this server's home network address in public DNS.".to_owned()
        };
        let on = link.local;
        let toggle = button(
            "local",
            if on { "Turn off" } else { "Turn on" },
            Variant::Ghost,
            Size::Default,
            theme,
        )
        .border_1()
        .border_color(theme.border)
        .when(self.pending, |el| el.opacity(0.5))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.run(cx, async move |api| {
                api.set_local(!on).await?;
                Ok(())
            });
            let api = cx.global::<Session>().api.clone();
            cx.spawn(async move |this, cx| {
                let remote = api.remote().await;
                let _ = this.update(cx, |this, cx| {
                    this.remote = Some(remote);
                    cx.notify();
                });
            })
            .detach();
        }));
        page.child(Self::row(
            link.address.clone(),
            format!("Linked to {} on {linked}", link.account_email),
            div().flex().gap_2().child(unlink).child(out),
            theme,
        ))
        .child(Self::row(
            div()
                .when(remote.local, |el| el.text_color(theme.primary))
                .child(format!("local.{}", link.address)),
            detail,
            toggle,
            theme,
        ))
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

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let shown = self.shown();
        let open = self
            .open
            .filter(|o| shown.iter().any(|e| e.0 == *o))
            .or(shown.first().map(|e| e.0));
        let mut nav = Vec::new();
        let mut group = None;
        for &&(section, name, glyph, in_group, ..) in &shown {
            if group != Some(in_group) {
                nav.push(sidebar_heading(in_group.label(), group.is_none(), &theme));
                group = Some(in_group);
            }
            nav.push(
                nav_item(cx.entity_id(), name, glyph, open == Some(section), &theme, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        sidebar::show(cx.entity_id(), name, cx);
                        if this.open != Some(section) {
                            this.reopen(section, cx);
                        }
                        this.open = Some(section);
                        this.problem = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        let body = match open {
            None => div().into_any_element(),
            Some(Section::About) => self.computer(Page::About, cx),
            Some(Section::Time) => self.computer(Page::Time, cx),
            Some(Section::Keyboard) => self.computer(Page::Keyboard, cx),
            Some(Section::Network) => page(&mut self.network, cx, Network::new),
            Some(Section::Bluetooth) => page(&mut self.bluetooth, cx, bluetooth::Bluetooth::new),
            Some(Section::Sound) => page(&mut self.sound, cx, Sound::new),
            Some(Section::Displays) => page(&mut self.displays, cx, Displays::new),
            Some(Section::Power) => page(&mut self.power, cx, Power::new),
            Some(Section::Pointer) => page(&mut self.pointer, cx, Pointer::new),
            Some(Section::Defaults) => page(&mut self.defaults, cx, Defaults::new),
            Some(Section::Permissions) => page(&mut self.permissions, cx, Permissions::new),
            Some(Section::Appearance) => appearance(self.width.get() + 40.0, &theme, cx),
            Some(Section::Account) => self.account(&theme, cx),
            Some(Section::Cloud) if !self.server() => page(&mut self.account, cx, cloud::Account::new),
            Some(Section::Cloud) if self.local() => self.cloud_link(cx),
            Some(Section::Cloud) => self.cloud_page(&theme, cx),
            Some(Section::Tailscale) => page(&mut self.tailscale, cx, tailscale::Tailscale::new),
            Some(Section::Alerts) => page(&mut self.alerts, cx, alerts::Alerts::new),
            Some(Section::Audit) => page(&mut self.audit, cx, audit::Audit::new),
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
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .child(self.width.probe(cx.entity_id()))
            .child(split(cx.entity_id(), "settings", nav, body, &theme, cx))
    }
}
