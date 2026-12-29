mod fields;
mod linux;

use std::collections::{HashMap, HashSet};

use api::{ApiError, Service, StoreService, StoreVersion};
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use serde_json::json;

use crate::{
    DISPLAY,
    apps::{
        settings::{apps::RemoveApp, backups::AppBackups},
        sidebar::{self, nav_item, sidebar_label},
    },
    data::{self, Query},
    dialog,
    errors::error_text,
    jobs::{job_problem, working},
    measure::Width,
    parts::problem,
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon},
};

use fields::{Fields, Setup, Values, all_fit, defaults, to_ask};

pub fn newest(versions: &[StoreVersion]) -> Option<&StoreVersion> {
    versions
        .iter()
        .find(|v| v.channel == "stable" && !v.fresh)
        .or_else(|| versions.iter().find(|v| v.channel == "stable"))
        .or(versions.first())
}

pub fn update_for<'a>(
    versions: &'a [StoreVersion],
    current: Option<&str>,
) -> Option<&'a StoreVersion> {
    let current = current?;
    let Some(at) = versions.iter().position(|v| v.version == current) else {
        return newest(versions);
    };
    let beta = versions[at].channel == "beta";
    versions[..at]
        .iter()
        .find(|v| !v.fresh && (beta || v.channel == "stable"))
}

fn released(date: &str) -> String {
    date.parse::<jiff::civil::Date>()
        .map(|d| d.strftime("%b %-d, %Y").to_string())
        .unwrap_or_else(|_| date.to_owned())
}

fn timezone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .unwrap_or("UTC")
        .to_owned()
}

const DOMAIN: &str = "domain";

fn domain_setting(app: &StoreService, required: bool) -> api::Setting {
    api::Setting {
        id: DOMAIN.into(),
        name: "Domain".into(),
        description: format!(
            "Where people reach {}, such as {}.example.com. Point its DNS at your entry.",
            app.name, app.id
        ),
        kind: "domain".into(),
        required,
        default: None,
        choices: Vec::new(),
        min: None,
        max: None,
        once: false,
    }
}

#[derive(Clone)]
enum AfterEntry {
    Install(String),
    Domain,
}

fn have(installed: Option<&Service>) -> Values {
    installed
        .and_then(|a| a.settings.clone())
        .unwrap_or_default()
}

fn digest(app: &StoreService, version: &str) -> String {
    app.versions
        .iter()
        .find(|v| v.version == version)
        .map(|v| v.digest.clone())
        .unwrap_or_default()
}

fn chip(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let mist = theme.mist;
    let foreground = theme.foreground;
    let raised = theme.raised;
    div()
        .id(id.into())
        .flex_none()
        .px_4()
        .py_2()
        .rounded_full()
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .cursor_pointer()
        .when(on, |el| el.bg(raised).text_color(foreground))
        .when(!on, |el| {
            el.text_color(mist).hover(move |s| s.text_color(foreground))
        })
        .child(label.into())
}

struct Detail {
    id: String,
    chosen: Option<String>,
    server: Option<String>,
    menu: Option<&'static str>,
    fields: Option<(Values, Entity<Fields>)>,
    backups: Entity<AppBackups>,
}

/// The height of a row of apps and the gap above it.
const ROW: f32 = 92.;

pub fn open(cx: &mut App) -> (AnyView, AnyView) {
    let store = cx.new(Store::new);
    let linux = store.read(cx).linux.clone();
    let search = cx.new(|cx| {
        cx.observe(&linux, |_, _, cx| cx.notify()).detach();
        SearchBar { linux }
    });
    (store.into(), search.into())
}

struct SearchBar {
    linux: Entity<linux::LinuxApps>,
}

impl Render for SearchBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.linux.update(cx, |linux, cx| linux.search_bar(window, cx));
        div().flex_1().min_w_0().child(bar)
    }
}

pub struct Store {
    store: Entity<Query<data::Store>>,
    apps: Entity<Query<data::Apps>>,
    search: Entity<TextInput>,
    category: Option<String>,
    detail: Option<Detail>,
    pending: HashSet<String>,
    problems: HashMap<String, SharedString>,
    width: Width,
    linux: Entity<linux::LinuxApps>,
    linux_status: Entity<Query<data::Linux>>,
    servers_tab: bool,
    /// Whether an empty row follows the page's apps.
    tail: bool,
}

impl Store {
    pub fn new(cx: &mut Context<Self>) -> Self {
        data::refresh::<data::Store>(cx);
        data::refresh::<data::Apps>(cx);
        data::watch::<data::Jobs, _>(cx);
        data::watch::<data::Remote, _>(cx);
        data::watch::<data::Servers, _>(cx);
        data::watch::<data::Backups, _>(cx);
        data::watch::<data::Status, _>(cx);
        let search = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Search services")
                .leading("magnifying-glass")
        });
        let this = cx.entity().downgrade();
        search.update(cx, |field, _| {
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            store: data::watch::<data::Store, _>(cx),
            apps: data::watch::<data::Apps, _>(cx),
            search,
            category: None,
            detail: None,
            pending: HashSet::new(),
            problems: HashMap::new(),
            width: Width::default(),
            linux: {
                let owner = cx.entity_id();
                let linux = cx.new(|cx| linux::LinuxApps::new(owner, cx));
                cx.observe(&linux, |this, linux, cx| {
                    if linux.update(cx, |l, _| std::mem::take(&mut l.jumped)) {
                        this.servers_tab = false;
                        this.detail = None;
                    }
                    cx.notify();
                })
                .detach();
                linux
            },
            linux_status: data::watch::<data::Linux, _>(cx),
            servers_tab: false,
            tail: false,
        }
    }

    /// A page only a little taller than the window would barely scroll, so any that overflows gets an empty row.
    fn measure_tail(&mut self, wanted: bool, window: &mut Window, cx: &Context<Self>) -> bool {
        let Some(scroll) = sidebar::scroll(cx.entity_id(), cx) else {
            return false;
        };
        let room = scroll.max_offset().y;
        self.tail = wanted && room > px(if self.tail { ROW } else { 0.5 });
        window.on_next_frame(move |window, _| {
            if scroll.max_offset().y != room {
                window.refresh();
            }
        });
        self.tail
    }

    fn nav(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let owner = cx.entity_id();
        let current = (!self.servers_tab).then(|| self.linux.read(cx).page.clone());
        let mut nav = Vec::new();
        let item = |page: linux::Page, name: SharedString, glyph: &'static str, cx: &mut Context<Self>| {
            let open = page.clone();
            nav_item(owner, name.clone(), glyph, current.as_ref() == Some(&page), theme, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.servers_tab {
                            sidebar::to_top(owner, cx);
                        }
                        this.servers_tab = false;
                        this.detail = None;
                        this.linux.update(cx, |l, cx| l.go(open.clone(), cx));
                        cx.notify();
                    }))
                    .into_any_element()
        };
        nav.push(item(linux::Page::Discover, "Discover".into(), "compass", cx));
        let updates = self.linux.read(cx).update_count(cx);
        let library = item(linux::Page::Library, "Library".into(), "grid-2", cx);
        nav.push(if updates == 0 {
            library
        } else {
            div()
                .relative()
                .child(library)
                .child(
                    div()
                        .absolute()
                        .right(px(10.))
                        .top_0()
                        .bottom_0()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .px(px(7.))
                                .rounded_full()
                                .bg(theme.primary)
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(crate::color::Color::WHITE)
                                .child(updates.to_string()),
                        ),
                )
                .into_any_element()
        });
        let categories = self.linux.read(cx).categories(cx);
        if !categories.is_empty() {
            nav.push(sidebar_label("Categories", theme));
        }
        for name in categories {
            let glyph = linux::glyph(&name);
            nav.push(item(linux::Page::Category(name.clone()), name.into(), glyph, cx));
        }
        nav.push(sidebar_label("Servers", theme));
        nav.push(
            nav_item(owner, "Services", "server", self.servers_tab, theme, cx)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.servers_tab {
                        sidebar::to_top(owner, cx);
                    }
                    sidebar::show(owner, "Services", cx);
                    this.servers_tab = true;
                    cx.notify();
                }))
                .into_any_element(),
        );
        nav
    }

    fn installed(&self, id: &str, cx: &gpui::App) -> Option<Service> {
        self.apps
            .read(cx)
            .data
            .iter()
            .flatten()
            .find(|a| a.name == id)
            .cloned()
    }

    fn job(&self, id: &str, cx: &mut gpui::App) -> Option<api::Job> {
        data::query::<data::Jobs>(cx)
            .read(cx)
            .data
            .iter()
            .flatten()
            .find(|j| j.name == id)
            .cloned()
    }

    fn busy(&self, id: &str, cx: &mut gpui::App) -> bool {
        self.pending.contains(id) || self.job(id, cx).is_some_and(|j| !j.done)
    }

    fn url(&self, app: &StoreService, installed: &Service, cx: &mut gpui::App) -> Option<String> {
        if let Some(domain) = &installed.domain {
            return Some(format!("https://{domain}"));
        }
        let cloud = data::query::<data::Status>(cx)
            .read(cx)
            .data
            .as_ref()
            .is_some_and(|s| s.cloud);
        if cloud {
            let address = data::query::<data::Remote>(cx)
                .read(cx)
                .data
                .as_ref()
                .and_then(|r| r.link.as_ref())
                .map(|l| l.address.clone())?;
            return Some(format!("https://{}.{address}", app.id));
        }
        let servers = data::query::<data::Servers>(cx)
            .read(cx)
            .data
            .clone()
            .unwrap_or_default();
        let host = servers
            .iter()
            .find(|s| Some(&s.id) == installed.server.as_ref() && !s.me)
            .and_then(|s| s.host.clone());
        let host = host.unwrap_or_else(|| cx.global::<Session>().host.to_string());
        installed.port.map(|port| format!("http://{host}:{port}"))
    }

    fn run(
        &mut self,
        id: String,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api) -> Result<(), ApiError> + 'static,
    ) {
        let api = cx.global::<Session>().api.clone();
        self.pending.insert(id.clone());
        self.problems.remove(&id);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api).await;
            let _ = this.update(cx, |this, cx| {
                this.pending.remove(&id);
                if let Some(detail) = this.detail.as_mut().filter(|d| d.id == id) {
                    detail.chosen = None;
                }
                if let Err(error) = result {
                    this.problems.insert(id, error_text(&error).into());
                }
                data::refresh::<data::Jobs>(cx);
                data::refresh::<data::Apps>(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn ask(
        &mut self,
        app: &StoreService,
        settings: Vec<api::Setting>,
        initial: Values,
        action: String,
        installing: bool,
        version: String,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let id = app.id.clone();
        let view = cx.new(|cx| {
            Setup::new(
                app,
                settings,
                initial,
                action,
                move |values, cx| {
                    let (id, version) = (id.clone(), version.clone());
                    let _ = this.update(cx, |this, cx| {
                        let Some(app) = this.find(&id, cx) else {
                            return;
                        };
                        if installing {
                            this.install(&app, version, Some(values), cx)
                        } else {
                            this.switch_to(&app, version, Some(values), cx)
                        }
                    });
                },
                cx,
            )
        });
        dialog::show(view, cx);
    }

    fn find(&self, id: &str, cx: &gpui::App) -> Option<StoreService> {
        self.store
            .read(cx)
            .data
            .as_ref()?
            .services
            .iter()
            .find(|a| a.id == id)
            .cloned()
    }

    fn target_server(&self, app: &StoreService, cx: &mut gpui::App) -> Option<String> {
        self.detail
            .as_ref()
            .filter(|d| d.id == app.id)
            .and_then(|d| d.server.clone())
            .or_else(|| self.preferred(cx))
    }

    fn with_entry(&mut self, app: &StoreService, then: AfterEntry, cx: &mut Context<Self>) {
        let server = self.target_server(app, cx);
        let api = cx.global::<Session>().api.clone();
        let id = app.id.clone();
        cx.spawn(async move |this, cx| {
            let entries = api.site_entries(server.as_deref()).await;
            let _ = this.update(cx, |this, cx| {
                let Some(app) = this.find(&id, cx) else {
                    return;
                };
                match entries {
                    Ok(entries) if entries.entry => this.after_entry(&app, then, cx),
                    Ok(_) => this.offer_entry(&app, then, server, cx),
                    Err(error) => {
                        this.problems.insert(id, error_text(&error).into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn offer_entry(
        &mut self,
        app: &StoreService,
        then: AfterEntry,
        server: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let id = app.id.clone();
        dialog::ask(
            format!("{} needs an entry", app.name),
            "People reach this service on a domain of your own, through an entry: a server in your cluster that answers on ports 80 and 443. Setting one up makes this server the entry. Then forward ports 80 and 443 on your router to it, or connect a Cloudflare Tunnel in Deploy.",
            "Set up entry",
            Variant::Primary,
            move |_, cx| {
                let (id, then, server) = (id.clone(), then.clone(), server.clone());
                let _ = this.update(cx, |this, cx| {
                    let api = cx.global::<Session>().api.clone();
                    this.pending.insert(id.clone());
                    this.problems.remove(&id);
                    cx.notify();
                    cx.spawn(async move |this, cx| {
                        let result = api.set_up_entry(server.as_deref()).await;
                        let _ = this.update(cx, |this, cx| {
                            this.pending.remove(&id);
                            match result {
                                Ok(_) => {
                                    if let Some(app) = this.find(&id, cx) {
                                        this.after_entry(&app, then, cx);
                                    }
                                }
                                Err(error) => {
                                    this.problems.insert(id, error_text(&error).into());
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                });
            },
            cx,
        );
    }

    fn after_entry(&mut self, app: &StoreService, then: AfterEntry, cx: &mut Context<Self>) {
        match then {
            AfterEntry::Install(version) => {
                let mut settings = to_ask(&app.settings, &Values::new(), true);
                settings.insert(0, domain_setting(app, true));
                self.ask(
                    app,
                    settings,
                    defaults(&app.settings, &Values::new()),
                    format!("Install {version}"),
                    true,
                    version,
                    cx,
                );
            }
            AfterEntry::Domain => self.ask_domain(app, cx),
        }
    }

    fn ask_domain(&mut self, app: &StoreService, cx: &mut Context<Self>) {
        let installed = self.installed(&app.id, cx);
        let current = installed.and_then(|i| i.domain);
        let required = app.domain.as_deref() == Some("required");
        let initial: Values = current
            .map(|d| [(DOMAIN.to_owned(), d)].into_iter().collect())
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        let id = app.id.clone();
        let view = cx.new(|cx| {
            Setup::new(
                app,
                vec![domain_setting(app, required)],
                initial,
                "Save".into(),
                move |mut values, cx| {
                    let domain = values.remove(DOMAIN).filter(|d| !d.is_empty());
                    let _ = this.update(cx, |this, cx| {
                        if let Some(app) = this.find(&id, cx) {
                            this.set_domain(&app, domain, cx);
                        }
                    });
                },
                cx,
            )
        });
        dialog::show(view, cx);
    }

    fn set_domain(&mut self, app: &StoreService, domain: Option<String>, cx: &mut Context<Self>) {
        let body = json!({ "compose": app.compose, "timezone": timezone(), "domain": domain });
        let name = app.id.clone();
        self.run(app.id.clone(), cx, async move |api| {
            api.change_domain(&name, body).await.map(drop)
        });
    }

    fn install(
        &mut self,
        app: &StoreService,
        version: String,
        values: Option<Values>,
        cx: &mut Context<Self>,
    ) {
        if values.is_none() && app.domain.as_deref() == Some("required") {
            self.with_entry(app, AfterEntry::Install(version), cx);
            return;
        }
        if values.is_none() && !to_ask(&app.settings, &Values::new(), true).is_empty() {
            self.ask(
                app,
                app.settings.clone(),
                defaults(&app.settings, &Values::new()),
                format!("Install {version}"),
                true,
                version,
                cx,
            );
            return;
        }
        let server = self.target_server(app, cx);
        let mut values = values.unwrap_or_else(|| defaults(&app.settings, &Values::new()));
        let domain = values.remove(DOMAIN);
        let body = json!({
            "name": app.id,
            "compose": app.compose,
            "local": app.home_network || !app.open_ports.is_empty(),
            "embed": app.embed,
            "screen": app.screen,
            "version": version,
            "digest": digest(app, &version),
            "timezone": timezone(),
            "web_port": app.web_port,
            "settings": values,
            "domain": domain,
        });
        self.run(app.id.clone(), cx, async move |api| {
            api.install(body, server.as_deref()).await.map(drop)
        });
    }

    fn when_settled(&mut self, app: &StoreService, version: &str, install: bool, cx: &mut Context<Self>) {
        let fresh = app.versions.iter().find(|v| v.version == version).filter(|v| v.fresh);
        let Some(fresh) = fresh else {
            if install {
                self.install(app, version.to_owned(), None, cx);
            } else {
                self.switch_to(app, version.to_owned(), None, cx);
            }
            return;
        };
        let this = cx.entity().downgrade();
        let (app, version) = (app.clone(), version.to_owned());
        dialog::ask(
            format!("Use {version}?"),
            format!(
                "{} released it on {}. New releases sometimes have problems that get fixed in the first few days, so the store waits a week before offering one as an update.",
                app.name,
                released(&fresh.released)
            ),
            if install { "Install anyway" } else { "Update anyway" },
            Variant::Primary,
            move |_, cx| {
                let _ = this.update(cx, |this, cx| {
                    if install {
                        this.install(&app, version.clone(), None, cx);
                    } else {
                        this.switch_to(&app, version.clone(), None, cx);
                    }
                });
            },
            cx,
        );
    }

    fn switch_to(
        &mut self,
        app: &StoreService,
        version: String,
        values: Option<Values>,
        cx: &mut Context<Self>,
    ) {
        let have = have(self.installed(&app.id, cx).as_ref());
        let missing = to_ask(&app.settings, &have, false);
        if values.is_none() && !missing.is_empty() {
            self.ask(
                app,
                missing,
                defaults(&app.settings, &have),
                format!("Update to {version}"),
                false,
                version,
                cx,
            );
            return;
        }
        let mut settings = defaults(&app.settings, &have);
        settings.extend(values.unwrap_or_default());
        let body = json!({ "compose": app.compose, "version": version, "digest": digest(app, &version), "timezone": timezone(), "settings": settings });
        let name = app.id.clone();
        self.run(app.id.clone(), cx, async move |api| {
            api.change_version(&name, body).await.map(drop)
        });
    }

    fn save_settings(&mut self, app: &StoreService, values: Values, cx: &mut Context<Self>) {
        let body = json!({ "compose": app.compose, "timezone": timezone(), "settings": values });
        let name = app.id.clone();
        self.run(app.id.clone(), cx, async move |api| {
            api.change_settings(&name, body).await.map(drop)
        });
    }

    fn uninstall(&mut self, app: &StoreService, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let id = app.id.clone();
        let view = cx.new(|_| {
            RemoveApp::new(app.name.clone(), move |volumes, cx| {
                let name = id.clone();
                let _ = this.update(cx, |this, cx| {
                    this.run(name.clone(), cx, async move |api| {
                        api.remove_service(&name, volumes).await.map(drop)
                    })
                });
            })
            .verb("Uninstall")
        });
        dialog::show(view, cx);
    }

    fn update_all(&mut self, updates: Vec<(StoreService, StoreVersion)>, cx: &mut Context<Self>) {
        let mut queued = Vec::new();
        for (app, update) in updates {
            let have = have(self.installed(&app.id, cx).as_ref());
            if !to_ask(&app.settings, &have, false).is_empty() {
                continue;
            }
            queued.push((app.id.clone(), json!({ "compose": app.compose, "version": update.version, "digest": update.digest, "timezone": timezone(), "settings": defaults(&app.settings, &have) })));
        }
        self.run("update-all".into(), cx, async move |api| {
            for (name, body) in queued {
                api.change_version(&name, body).await?;
            }
            Ok(())
        });
    }

    fn preferred(&self, cx: &mut gpui::App) -> Option<String> {
        let servers = data::query::<data::Servers>(cx)
            .read(cx)
            .data
            .clone()
            .unwrap_or_default();
        servers
            .iter()
            .find(|s| s.primary && s.health != "down")
            .or_else(|| servers.iter().find(|s| s.me))
            .map(|s| s.id.clone())
    }

    fn open(&mut self, app: &StoreService, cx: &mut Context<Self>) {
        let installed = self.installed(&app.id, cx);
        let backups = cx.new(|cx| {
            AppBackups::new(
                app.id.clone(),
                app.name.clone(),
                installed.is_some(),
                true,
                cx,
            )
        });
        self.detail = Some(Detail {
            id: app.id.clone(),
            chosen: None,
            server: None,
            menu: None,
            fields: None,
            backups,
        });
        cx.notify();
    }

    fn action(&self, app: &StoreService, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let installed = self.installed(&app.id, cx);
        let busy = self.busy(&app.id, cx);
        let id = |what: &str| SharedString::from(format!("{what}-{}", app.id));
        if busy {
            let job = self.job(&app.id, cx).filter(|j| !j.done);
            return button(id("working"), "", Variant::Primary, Size::Default, theme)
                .disabled(true)
                .child(working(job.as_ref(), crate::color::Color::WHITE))
                .into_any_element();
        }
        let update = installed
            .as_ref()
            .and_then(|i| update_for(&app.versions, i.version.as_deref()).cloned());
        let target = app.clone();
        if let Some(update) = update {
            return button(
                id("update"),
                "Update",
                Variant::Primary,
                Size::Default,
                theme,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.switch_to(&target, update.version.clone(), None, cx)
            }))
            .into_any_element();
        }
        if let Some(installed) = installed {
            let url = self.url(app, &installed, cx);
            return button(id("open"), "Open", Variant::Outline, Size::Default, theme)
                .disabled(url.is_none())
                .when_some(url, |el, url| {
                    el.on_click(move |_, _, cx| cx.open_url(&url))
                })
                .into_any_element();
        }
        let loading = self.apps.read(cx).data.is_none();
        let version = newest(&app.versions)
            .map(|v| v.version.clone())
            .unwrap_or_default();
        button(
            id("install"),
            "Install",
            Variant::Primary,
            Size::Default,
            theme,
        )
        .disabled(loading)
        .when(!loading, |el| {
            el.on_click(
                cx.listener(move |this, _, _, cx| this.install(&target, version.clone(), None, cx)),
            )
        })
        .into_any_element()
    }

    fn card(&self, app: &StoreService, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let installed = self.installed(&app.id, cx);
        let update = installed
            .as_ref()
            .and_then(|i| update_for(&app.versions, i.version.as_deref()));
        let line = match (update, installed.as_ref().and_then(|i| i.version.clone())) {
            (Some(u), _) => format!("Update to {}", u.version),
            (None, Some(v)) => format!("Version {v}"),
            _ => app.tagline.clone(),
        };
        let line_hover = theme.foreground.alpha(0.2);
        let target = app.clone();
        div()
            .id(SharedString::from(format!("card-{}", app.id)))
            .flex()
            .items_center()
            .gap_4()
            .p_4()
            .rounded(px(24.))
            .border_1()
            .border_color(theme.foreground.alpha(0.1))
            .hover(move |s| s.border_color(line_hover))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.open(&target, cx)))
            .child(crate::dock::app_art(&app.name, Some(&app.icon), app.icon_style.as_deref() == Some("glyph"), app.hue.as_deref(), 64., &theme.with_icons(crate::theme::IconPack::Duo), cx))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(18.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(app.name.clone()),
                    )
                    .child(div().truncate().text_color(theme.mist).child(line)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("action-{}", app.id)))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(self.action(app, theme, cx)),
            )
            .into_any_element()
    }

    fn grid(
        &self,
        apps: &[StoreService],
        width: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let columns = if width >= 768. { 2 } else { 1 };
        let mut grid = div().grid().grid_cols(columns).gap_4();
        for app in apps {
            grid = grid.child(self.card(app, theme, cx));
        }
        grid.into_any_element()
    }

    fn list(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let width = self.width.get();
        let store = self.store.read(cx);
        let error = store.error.as_ref().map(error_text);
        let loaded = store.data.is_some();
        let apps = store
            .data
            .as_ref()
            .map(|s| s.services.clone())
            .unwrap_or_default();
        let mut categories: Vec<String> = apps.iter().map(|a| a.category.clone()).collect();
        categories.sort();
        categories.dedup();
        let text = self.search.read(cx).value().trim().to_lowercase();
        let shown: Vec<StoreService> = apps
            .iter()
            .filter(|a| self.category.as_ref().is_none_or(|c| &a.category == c))
            .filter(|a| {
                text.is_empty()
                    || format!("{} {} {}", a.name, a.tagline, a.category)
                        .to_lowercase()
                        .contains(&text)
            })
            .cloned()
            .collect();
        let updates: Vec<(StoreService, StoreVersion)> = apps
            .iter()
            .filter_map(|a| {
                let installed = self.installed(&a.id, cx)?;
                update_for(&a.versions, installed.version.as_deref())
                    .map(|u| (a.clone(), u.clone()))
            })
            .collect();

        let mut chips = div().flex().gap_2().child(
            chip("all", "All", self.category.is_none(), theme).on_click(cx.listener(
                |this, _, _, cx| {
                    this.category = None;
                    cx.notify();
                },
            )),
        );
        for name in categories {
            let on = self.category.as_ref() == Some(&name);
            let pick = name.clone();
            chips = chips.child(chip(format!("category-{name}"), name, on, theme).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.category = Some(pick.clone());
                    cx.notify();
                }),
            ));
        }
        let mut page = div()
            .flex()
            .flex_col()
            .gap_8()
            .children(error.map(|e| problem(e, theme)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .child(div().w(px(320.)).child(self.search.clone()))
                    .child(chips),
            );
        if !updates.is_empty() && text.is_empty() && self.category.is_none() {
            let running = updates.iter().any(|(a, _)| self.busy(&a.id, cx))
                || self.pending.contains("update-all");
            let count = if updates.len() == 1 {
                "1 update".to_owned()
            } else {
                format!("{} updates", updates.len())
            };
            let all = updates.clone();
            let update_apps: Vec<StoreService> = updates.iter().map(|(a, _)| a.clone()).collect();
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_4()
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(count),
                            )
                            .when(updates.len() > 1, |el| {
                                el.child(
                                    button(
                                        "update-all",
                                        "Update all",
                                        Variant::Primary,
                                        Size::Default,
                                        theme,
                                    )
                                    .disabled(running)
                                    .when(!running, |el| {
                                        el.on_click(cx.listener(move |this, _, _, cx| {
                                            this.update_all(all.clone(), cx)
                                        }))
                                    }),
                                )
                            }),
                    )
                    .children(
                        self.problems
                            .get("update-all")
                            .cloned()
                            .map(|p| problem(p, theme)),
                    )
                    .child(self.grid(&update_apps, width, theme, cx))
                    .child(
                        div()
                            .pt_4()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("All services"),
                    ),
            );
        }
        if loaded && shown.is_empty() {
            page = page.child(div().text_color(theme.mist).child(if apps.is_empty() {
                "There are no services to install yet."
            } else {
                "No services match."
            }));
        }
        page.child(self.grid(&shown, width, theme, cx))
            .into_any_element()
    }

    fn versions(&mut self, app: &StoreService, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let installed = self.installed(&app.id, cx);
        let current = installed.as_ref().and_then(|i| i.version.clone());
        let update = installed
            .as_ref()
            .and_then(|i| update_for(&app.versions, i.version.as_deref()).cloned());
        let busy = self.busy(&app.id, cx);
        let job = self.job(&app.id, cx);
        let failed = job
            .as_ref()
            .filter(|j| j.done && j.error.is_some())
            .cloned();
        let servers = data::query::<data::Servers>(cx)
            .read(cx)
            .data
            .clone()
            .unwrap_or_default();
        let preferred = self.preferred(cx);
        let Some(detail) = self.detail.as_mut() else {
            return div().into_any_element();
        };
        let chosen = detail
            .chosen
            .clone()
            .or_else(|| update.as_ref().map(|u| u.version.clone()))
            .or(current.clone())
            .or_else(|| newest(&app.versions).map(|v| v.version.clone()))
            .unwrap_or_default();
        let at = |v: Option<&str>| {
            app.versions
                .iter()
                .position(|x| Some(x.version.as_str()) == v)
        };
        let older =
            matches!((at(Some(&chosen)), at(current.as_deref())), (Some(c), Some(i)) if c > i);
        let custom = installed.is_some() && current.is_none();
        let latest = newest(&app.versions).map(|v| v.version.clone());
        let options = app
            .versions
            .iter()
            .map(|v| {
                let mut tags = Vec::new();
                if Some(&v.version) == latest.as_ref() {
                    tags.push("Latest");
                }
                if v.channel == "beta" {
                    tags.push("Beta");
                }
                if v.fresh {
                    tags.push("New");
                }
                if Some(&v.version) == current.as_ref() {
                    tags.push("Installed");
                }
                let label = if tags.is_empty() {
                    format!("{}  ·  {}", v.version, released(&v.released))
                } else {
                    format!(
                        "{}  ·  {}  ·  {}",
                        v.version,
                        tags.join(", "),
                        released(&v.released)
                    )
                };
                (
                    SharedString::from(v.version.clone()),
                    SharedString::from(label),
                )
            })
            .collect();
        let mut select = Select::new("version", options, chosen.clone());
        select.open = detail.menu == Some("version");
        select.width = 320.;
        select.disabled = busy || custom;
        let toggle = cx.entity().downgrade();
        let pick = toggle.clone();
        let mut row = div().flex().flex_wrap().items_end().gap_3().child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .child("Version"),
                )
                .child(select.render(
                    theme,
                    move |open, _, cx| {
                        let _ = toggle.update(cx, |this, cx| {
                            if let Some(d) = this.detail.as_mut() {
                                d.menu = if open { Some("version") } else { None };
                            }
                            cx.notify();
                        });
                    },
                    move |value, _, cx| {
                        let _ = pick.update(cx, |this, cx| {
                            if let Some(d) = this.detail.as_mut() {
                                d.chosen = Some(value.to_string());
                            }
                            cx.notify();
                        });
                    },
                )),
        );
        if servers.len() > 1 && installed.is_none() {
            let server = detail.server.clone().or(preferred);
            let options = servers
                .iter()
                .map(|s| {
                    let mut label = s.name.clone();
                    for (on, tag) in [
                        (s.primary, "Primary"),
                        (s.me, "This server"),
                        (s.health == "down", "Offline"),
                    ] {
                        if on {
                            label.push_str(&format!(" · {tag}"));
                        }
                    }
                    (SharedString::from(s.id.clone()), SharedString::from(label))
                })
                .collect();
            let mut select = Select::new("server", options, server.unwrap_or_default());
            select.open = detail.menu == Some("server");
            select.width = 224.;
            select.disabled = busy;
            let toggle = cx.entity().downgrade();
            let pick = toggle.clone();
            row = row.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Server"),
                    )
                    .child(select.render(
                        theme,
                        move |open, _, cx| {
                            let _ = toggle.update(cx, |this, cx| {
                                if let Some(d) = this.detail.as_mut() {
                                    d.menu = if open { Some("server") } else { None };
                                }
                                cx.notify();
                            });
                        },
                        move |value, _, cx| {
                            let _ = pick.update(cx, |this, cx| {
                                if let Some(d) = this.detail.as_mut() {
                                    d.server = Some(value.to_string());
                                }
                                cx.notify();
                            });
                        },
                    )),
            );
        }
        let target = app.clone();
        let picked = chosen.clone();
        if busy {
            let running = job.as_ref().filter(|j| !j.done);
            row = row.child(
                button("working", "", Variant::Primary, Size::Large, theme)
                    .disabled(true)
                    .child(working(running, crate::color::Color::WHITE)),
            );
        } else if installed.is_some() && !custom {
            let same = Some(&chosen) == current.as_ref();
            let label = if same {
                "Installed".to_owned()
            } else if Some(&chosen) == update.as_ref().map(|u| &u.version) {
                format!("Update to {chosen}")
            } else {
                format!("Switch to {chosen}")
            };
            row = row.child(
                button("switch", label, Variant::Primary, Size::Large, theme)
                    .disabled(same)
                    .when(!same, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.when_settled(&target, &picked, false, cx)
                        }))
                    }),
            );
        } else if installed.is_none() {
            let loading = self.apps.read(cx).data.is_none();
            row = row.child(
                button(
                    "install",
                    format!("Install {chosen}"),
                    Variant::Primary,
                    Size::Large,
                    theme,
                )
                .disabled(loading)
                .when(!loading, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.when_settled(&target, &picked, true, cx)
                    }))
                }),
            );
        }
        if let Some(url) = installed.as_ref().and_then(|i| self.url(app, i, cx)) {
            row = row.child(
                button("open", "Open", Variant::Outline, Size::Large, theme)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        let note = if custom {
            Some(
                "This was installed from your own compose file, so it isn't updated from the store."
                    .to_owned(),
            )
        } else if busy {
            Some("This can take a few minutes. You can close this window, it keeps going.".into())
        } else if older {
            Some("Going back to an older version can fail if the service has already changed its data. Back up first.".into())
        } else if app
            .versions
            .iter()
            .find(|v| v.version == chosen)
            .is_some_and(|v| v.channel == "beta")
        {
            Some("Beta versions are previews and may have problems.".into())
        } else if app
            .versions
            .iter()
            .find(|v| v.version == chosen)
            .is_some_and(|v| v.fresh)
        {
            Some(format!("{chosen} came out less than a week ago. It becomes the latest version once it's a week old."))
        } else if let Some(update) = &update {
            Some(format!(
                "{} is out. Updating keeps your data and settings.",
                update.version
            ))
        } else if current.is_some() {
            Some("You're on the latest version.".into())
        } else {
            None
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(row)
            .children(
                self.problems
                    .get(&app.id)
                    .cloned()
                    .map(|p| problem(p, theme)),
            )
            .children(failed.filter(|_| !busy).map(|job| job_problem(&job, theme)))
            .children(note.map(|n| div().text_color(theme.mist).child(n)))
            .into_any_element()
    }

    fn settings(
        &mut self,
        app: &StoreService,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let installed = self.installed(&app.id, cx)?;
        installed.version.as_ref()?;
        if app.settings.is_empty() {
            return None;
        }
        let saved = defaults(&app.settings, &have(Some(&installed)));
        let busy = self.busy(&app.id, cx);
        let detail = self.detail.as_mut()?;
        let fresh = !matches!(&detail.fields, Some((was, _)) if *was == saved);
        if fresh {
            let (name, settings, values) = (app.name.clone(), app.settings.clone(), saved.clone());
            let fields = cx.new(|cx| Fields::new(&name, settings, values, true, cx));
            let this = cx.entity().downgrade();
            fields.update(cx, |fields, _| {
                fields.on_change(move |cx| {
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
            });
            detail.fields = Some((saved.clone(), fields));
        }
        let fields = detail.fields.as_ref()?.1.clone();
        fields.update(cx, |f, cx| {
            if f.disabled != busy {
                f.disabled = busy;
                cx.notify();
            }
        });
        let values = fields.read(cx).values();
        let changed = app
            .settings
            .iter()
            .any(|s| !s.once && values.get(&s.id) != saved.get(&s.id));
        let ready = changed && all_fit(&app.settings, &values) && !busy;
        let target = app.clone();
        let reset = fields.clone();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .pt_8()
                .border_t_1()
                .border_color(theme.foreground.alpha(0.1))
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Settings"),
                )
                .child(fields.clone())
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .pt_2()
                        .child(
                            button(
                                "save-settings",
                                "Save",
                                Variant::Primary,
                                Size::Large,
                                theme,
                            )
                            .disabled(!ready)
                            .when(ready, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    let values = fields.read(cx).values();
                                    this.save_settings(&target, values, cx);
                                }))
                            }),
                        )
                        .when(changed && !busy, |el| {
                            el.child(
                                button(
                                    "undo-settings",
                                    "Undo changes",
                                    Variant::Ghost,
                                    Size::Large,
                                    theme,
                                )
                                .on_click(move |_, _, cx| {
                                    let saved = saved.clone();
                                    reset.update(cx, |f, cx| f.reset(saved, cx));
                                }),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(theme.mist)
                                .child(format!("Saving restarts {}.", app.name)),
                        ),
                )
                .into_any_element(),
        )
    }

    fn domain(&self, app: &StoreService, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        app.domain.as_ref()?;
        let installed = self.installed(&app.id, cx)?;
        installed.version.as_ref()?;
        let busy = self.busy(&app.id, cx);
        let current = installed.domain.clone();
        let line = match &current {
            Some(domain) => format!("People reach {} at {domain}.", app.name),
            None => format!(
                "Add a domain so people can reach {} away from home without going through innaticalCloud.",
                app.name
            ),
        };
        let (target, remove) = (app.clone(), app.clone());
        let optional = app.domain.as_deref() == Some("optional");
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .pt_8()
                .border_t_1()
                .border_color(theme.foreground.alpha(0.1))
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Domain"),
                )
                .child(div().text_color(theme.mist).child(line))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .pt_2()
                        .child(
                            button(
                                "change-domain",
                                if current.is_some() { "Change" } else { "Add a domain" },
                                Variant::Secondary,
                                Size::Large,
                                theme,
                            )
                            .disabled(busy)
                            .when(!busy, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.with_entry(&target, AfterEntry::Domain, cx);
                                }))
                            }),
                        )
                        .when(optional && current.is_some() && !busy, |el| {
                            el.child(
                                button("remove-domain", "Remove", Variant::Ghost, Size::Large, theme)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set_domain(&remove, None, cx);
                                    })),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn detail_page(&mut self, app: &StoreService, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let installed = self.installed(&app.id, cx);
        let address = data::query::<data::Remote>(cx)
            .read(cx)
            .data
            .as_ref()
            .and_then(|r| r.link.as_ref())
            .map(|l| l.address.clone());
        let has_backups = data::query::<data::Backups>(cx)
            .read(cx)
            .data
            .iter()
            .flatten()
            .any(|b| b.service == app.id);
        let busy = self.busy(&app.id, cx);
        if let Some(detail) = &self.detail {
            let now = installed.is_some();
            if detail.backups.read(cx).installed != now {
                detail.backups.update(cx, |b, _| b.installed = now);
            }
        }
        let backups = self.detail.as_ref().map(|d| d.backups.clone());
        let header = div()
            .flex()
            .items_center()
            .gap_4()
            .child(
                div()
                    .id("back")
                    .flex()
                    .size(px(44.))
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme.card)
                    .hover({
                        let hover = theme.card_hover;
                        move |s| s.bg(hover)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.detail = None;
                        cx.notify();
                    }))
                    .child(icon("arrow-left").size_4().text_color(theme.foreground)),
            )
            .child(crate::dock::app_art(&app.name, Some(&app.icon), app.icon_style.as_deref() == Some("glyph"), app.hue.as_deref(), 56., &theme.with_icons(crate::theme::IconPack::Duo), cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_family(DISPLAY)
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .text_size(px(30.))
                            .line_height(px(36.))
                            .child(app.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_color(theme.mist)
                            .child(app.tagline.clone()),
                    ),
            );
        let notice = |text: String| {
            div()
                .px_4()
                .py_3()
                .rounded_2xl()
                .border_1()
                .border_color(theme.foreground.alpha(0.1))
                .child(text)
        };
        let mut facts_names = div()
            .flex()
            .flex_col()
            .gap_3()
            .flex_none()
            .text_color(theme.mist)
            .child("Category");
        let mut facts_values = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .child(app.category.clone());
        if let Some(website) = app.website.clone() {
            let host = website
                .split("://")
                .nth(1)
                .unwrap_or(&website)
                .split('/')
                .next()
                .unwrap_or("")
                .to_owned();
            facts_names = facts_names.child("Website");
            facts_values = facts_values.child(
                div()
                    .id("website")
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_color(theme.primary)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| cx.open_url(&website))
                    .child(host)
                    .child(
                        icon("arrow-up-right-from-square")
                            .size_3()
                            .text_color(theme.primary),
                    ),
            );
        }
        if let Some(address) = address {
            facts_names = facts_names.child("Address");
            facts_values = facts_values.child(format!("{}.{address}", app.id));
        }
        let versions = self.versions(app, theme, cx);
        let settings = self.settings(app, theme, cx);
        let domain = self.domain(app, theme, cx);
        let target = app.clone();
        div()
            .flex()
            .flex_col()
            .gap_8()
            .pb_10()
            .max_w(px(768.))
            .child(header)
            .child(versions)
            .when(app.home_network, |el| {
                el.child(notice(format!(
                    "Runs on your home network so it can find your devices. Anyone on your network can open it, and it uses port {} on this server.",
                    app.web_port.map(|p| p.to_string()).unwrap_or_default()
                )))
            })
            .when(!app.open_ports.is_empty(), |el| {
                let ports = app.open_ports.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
                let one = app.open_ports.len() == 1;
                el.child(notice(format!(
                    "People's apps connect to it directly, so it opens {} {ports} on this server. Forward {} on your router to this server so they can reach it away from home.",
                    if one { "port" } else { "ports" },
                    if one { "that port" } else { "those ports" }
                )))
            })
            .when(app.screen.is_some(), |el| el.child(notice("Streams its screen straight from this server to your browser. Some work and school networks block that.".into())))
            .when(!app.description.is_empty(), |el| el.child(div().text_size(px(18.)).line_height(px(29.)).child(app.description.clone())))
            .child(div().flex().gap_x_12().pt_8().border_t_1().border_color(theme.foreground.alpha(0.1)).child(facts_names).child(facts_values))
            .children(domain)
            .children(settings)
            .when(installed.is_some() || has_backups, |el| el.child(div().pt_8().border_t_1().border_color(theme.foreground.alpha(0.1)).children(backups)))
            .when(installed.is_some(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_4()
                        .pt_8()
                        .border_t_1()
                        .border_color(theme.foreground.alpha(0.1))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .flex_1()
                                .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Uninstall"))
                                .child(div().text_color(theme.mist).child(format!("Removes {} from your server. Its data is kept unless you choose to delete it.", app.name))),
                        )
                        .child(
                            button("uninstall", "Uninstall", Variant::Outline, Size::Large, theme)
                                .text_color(theme.destructive)
                                .disabled(busy)
                                .when(!busy, |el| el.on_click(cx.listener(move |this, _, _, cx| this.uninstall(&target, cx)))),
                        ),
                )
            })
            .into_any_element()
    }
}

impl Render for Store {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let open = self.detail.as_ref().and_then(|d| self.find(&d.id, cx));
        let linux = self.linux_status.read(cx).data.as_ref().is_some_and(|s| s.available);
        let width = self.width.get();
        let measure = self.width.clone();
        let probe = measure.probe(cx.entity_id());
        if !linux {
            let body = match open {
                Some(app) => self.detail_page(&app, &theme, cx),
                None => self.list(&theme, cx),
            };
            return div().relative().child(probe).child(body).into_any_element();
        }
        let owner = cx.entity_id();
        let page = self.linux.read(cx).page.clone();
        let title = if self.servers_tab {
            SharedString::from("Services")
        } else {
            self.linux.read(cx).title(cx)
        };
        sidebar::retitle(owner, Some(title), cx);
        let narrow = sidebar::stacked(owner, cx);
        let content = if narrow { width } else { width - sidebar::width(owner, "store", cx) - sidebar::GAP };
        let bare = !self.servers_tab && matches!(page, linux::Page::Discover | linux::Page::Category(_) | linux::Page::Collection(_));
        let body = if self.servers_tab {
            match open {
                Some(app) => self.detail_page(&app, &theme, cx),
                None => self.list(&theme, cx),
            }
        } else {
            self.linux.update(cx, |l, _| l.width = match (bare, narrow) {
                (true, true) => content,
                (true, false) => content + sidebar::OUTSET,
                (false, _) => content - 32.,
            });
            self.linux.clone().into_any_element()
        };
        self.linux.update(cx, |l, _| l.window = width + 40.);
        let nav = self.nav(&theme, cx);
        let listed = !self.servers_tab && matches!(page, linux::Page::Category(_) | linux::Page::Collection(_));
        let tail = self.measure_tail(listed, window, cx);
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .child(probe)
            .child(sidebar::split_with(owner, "store", nav, body, !bare, &theme, cx))
            .when(tail, |el| el.child(div().h(px(ROW)).flex_none()))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(version: &str, channel: &str, fresh: bool) -> StoreVersion {
        StoreVersion {
            version: version.into(),
            digest: String::new(),
            channel: channel.into(),
            released: String::new(),
            fresh,
        }
    }

    #[test]
    fn fresh_releases_are_never_latest_or_an_update() {
        let versions = [
            version("beta-3", "beta", false),
            version("1.3", "stable", true),
            version("1.2", "stable", false),
            version("1.1", "stable", false),
        ];
        assert_eq!(newest(&versions).unwrap().version, "1.2");
        assert_eq!(update_for(&versions, Some("1.1")).unwrap().version, "1.2");
        assert!(update_for(&versions, Some("1.2")).is_none());
        assert_eq!(update_for(&versions, Some("1.3")), None);

        let only_fresh = [version("beta-1", "beta", false), version("1.0", "stable", true)];
        assert_eq!(newest(&only_fresh).unwrap().version, "1.0");
    }
}
