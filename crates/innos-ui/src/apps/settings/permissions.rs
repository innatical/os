//! What each confined app may use, like folders, and changing it.

use std::time::Duration;

use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use innos_desktop_protocol::{AppPermissions, Publisher, service::ServiceStatus};
use serde_json::{Value, json};

use super::kit::{ask, notice, setting};
use crate::{
    apps::service::{Approval, effect},
    compositor,
    data::{self, Query},
    errors::error_text,
    parts::{pending, problem},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Size, Variant, button, icon},
};

const FOLDERS: [&str; 6] = ["Documents", "Downloads", "Desktop", "Pictures", "Music", "Videos"];
const NETWORK: [(&str, &str); 2] = [
    ("This computer", "Services that run on this computer"),
    ("Local network", "Printers, TVs and other devices around you"),
];
/// How long a running app takes to say it still has something open in a folder.
const SETTLE: Duration = Duration::from_millis(600);

const ASK: &str = "ask";
const ALLOW: &str = "allow";
const REFUSE: &str = "refuse";

pub struct Permissions {
    state: Option<Result<Vec<AppPermissions>, String>>,
    problem: Option<SharedString>,
    app: Option<String>,
    menu: Option<String>,
    services: Entity<Query<data::AppServices>>,
    /// The service being turned on.
    approving: Option<(String, Entity<Approval>)>,
}

fn list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

fn summary(app: &AppPermissions) -> String {
    let all = FOLDERS.into_iter().chain(NETWORK.map(|(name, _)| name));
    let allowed: Vec<&str> = all.filter(|what| app.answers.get(*what) == Some(&true)).collect();
    if allowed.is_empty() { "Nothing allowed".into() } else { format!("Allowed: {}", list(&allowed)) }
}

fn from(app: &AppPermissions) -> String {
    match &app.publisher {
        Some(Publisher { name, vouched: true }) => format!("From {name}"),
        Some(Publisher { name, .. }) => format!("Unverified. Says it’s from {name}"),
        None => "Unverified".into(),
    }
}

impl Permissions {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self { state: None, problem: None, app: None, menu: None, services: data::watch::<data::AppServices, _>(cx), approving: None };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        ask(json!({ "type": "permissions" }), cx, |this: &mut Self, state, _| this.state = Some(state));
    }

    fn change(&mut self, change: Value, cx: &mut Context<Self>) {
        self.problem = None;
        ask(change, cx, |this: &mut Self, result, cx| match result {
            Ok(apps) => {
                this.state = Some(Ok(apps));
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SETTLE).await;
                    let _ = this.update(cx, |this, cx| this.refresh(cx));
                })
                .detach();
            }
            Err(error) => this.problem = Some(format!("That didn't change: {error}").into()),
        });
    }

    fn approve(&mut self, service: &ServiceStatus, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let done = move |_: &mut Window, cx: &mut gpui::App| {
            let _ = this.update(cx, |this, cx| {
                this.approving = None;
                this.look_at_services(cx);
            });
        };
        let approval = cx.new(|cx| Approval::new(service.id.clone(), service.powers.clone(), done, cx));
        cx.observe(&approval, |_, _, cx| cx.notify()).detach();
        self.approving = Some((service.id.clone(), approval));
        cx.notify();
    }

    fn look_at_services(&mut self, cx: &mut Context<Self>) {
        data::refresh::<data::AppServices>(cx);
        cx.notify();
    }

    fn turn_off(&mut self, id: String, cx: &mut Context<Self>) {
        self.problem = None;
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let result = api.delete::<Value>(&format!("/linux/{id}/service")).await;
            let _ = this.update(cx, |this, cx| {
                this.problem = result.err().map(|e| error_text(&e).into());
                this.look_at_services(cx);
            });
        })
        .detach();
    }

    fn service(&self, service: &ServiceStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let approving = self.approving.as_ref().filter(|(id, _)| *id == service.id).map(|(_, a)| a.clone());
        let state = match service {
            ServiceStatus { waiting: true, .. } => "Off until an administrator allows what this version needs",
            ServiceStatus { running: true, .. } => "Running",
            ServiceStatus { on: true, .. } => "It keeps stopping",
            _ => "Off",
        };
        let (id, wanted) = (service.id.clone(), service.clone());
        let turn_on = button("service-on", if service.waiting { "Allow" } else { "Turn on" }, Variant::Outline, Size::Default, theme)
            .on_click(cx.listener(move |this, _, _, cx| this.approve(&wanted, cx)));
        let admin = crate::launch::admin(cx);
        let turn_off = button("service-off", "Turn off", Variant::Outline, Size::Default, theme)
            .on_click(cx.listener(move |this, _, _, cx| this.turn_off(id.clone(), cx)));
        let restart = service.on && !service.waiting && !service.running;
        div()
            .id(SharedString::from(format!("service-{}", service.id)))
            .p_4()
            .rounded_2xl()
            .bg(theme.foreground.alpha(0.04))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .min_w_0()
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).child(service.name.clone()))
                            .child(div().text_size(px(14.)).text_color(theme.mist).child(format!("From {}", service.publisher)))
                            .child(div().text_size(px(14.)).text_color(theme.mist).child(effect(&service.powers)))
                            .child(div().text_size(px(14.)).text_color(if service.running { theme.mist } else { theme.foreground }).child(state)),
                    )
                    .when(approving.is_none(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_none()
                                .gap_2()
                                .when(service.on && admin, |el| el.child(turn_off))
                                .when(!service.on || service.waiting || restart, |el| el.child(turn_on)),
                        )
                    }),
            )
            .children(approving.map(|approval| {
                let ready = approval.read(cx).ready(cx);
                let submit = approval.clone();
                div().flex().flex_col().gap_3().child(approval).child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("service-cancel", "Cancel", Variant::Outline, Size::Default, theme).on_click(cx.listener(|this, _, _, cx| {
                            this.approving = None;
                            cx.notify();
                        })))
                        .child(
                            button("service-allow", "Allow", Variant::Primary, Size::Default, theme)
                                .when(!ready, |el| el.opacity(0.5))
                                .when(ready, |el| el.on_click(move |_, window, cx| submit.update(cx, |a, cx| a.submit(window, cx)))),
                        ),
                )
            }))
            .into_any_element()
    }

    fn choice(&self, app: &AppPermissions, what: &'static str, asks: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut options: Vec<(SharedString, SharedString)> = vec![(ALLOW.into(), "Allow".into()), (REFUSE.into(), "Don’t allow".into())];
        if asks {
            options.insert(0, (ASK.into(), "Ask".into()));
        }
        let current = match app.answers.get(what) {
            Some(true) => ALLOW,
            None if asks => ASK,
            _ => REFUSE,
        };
        let mut select = Select::new(SharedString::from(format!("permission-{what}")), options, current);
        select.open = self.menu.as_deref() == Some(what);
        select.width = 150.;
        select.height = 36.;
        let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        let id = app.id.clone();
        select.render(
            theme,
            move |open, _, cx| {
                let _ = toggle.update(cx, |this, cx| {
                    this.menu = open.then(|| what.to_owned());
                    cx.notify();
                });
            },
            move |choice, _, cx| {
                let allow = match choice.as_ref() {
                    ALLOW => Some(true),
                    REFUSE => Some(false),
                    _ => None,
                };
                let change = json!({ "type": "set_permission", "app": id, "what": what, "allow": allow });
                let _ = pick.update(cx, |this, cx| {
                    this.menu = None;
                    this.change(change, cx);
                });
            },
        )
    }

    fn details(&self, app: &AppPermissions, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let forget = app.id.clone();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .pt_4()
            .children(FOLDERS.map(|what| setting(what, None, self.choice(app, what, true, theme, cx), theme)))
            .children(NETWORK.map(|(what, detail)| setting(what, Some(detail), self.choice(app, what, false, theme, cx), theme)))
            .child(setting(
                "Forget this app",
                Some("Clears these answers. The app’s own files stay."),
                button("forget-app", "Forget", Variant::Outline, Size::Default, theme).on_click(cx.listener(move |this, _, _, cx| {
                    this.app = None;
                    this.change(json!({ "type": "forget_app", "app": forget }), cx);
                })),
                theme,
            ))
            .into_any_element()
    }

    fn app(&self, app: &AppPermissions, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let open = self.app.as_deref() == Some(app.id.as_str());
        let id = app.id.clone();
        let kept: Vec<&str> = app.kept.iter().map(String::as_str).collect();
        let (state, color) = match (kept.is_empty(), app.running) {
            (false, _) => (format!("Still has something open in {} until it closes", list(&kept)), theme.foreground),
            (_, true) => (format!("Open now. {}", summary(app)), theme.mist),
            _ => (summary(app), theme.mist),
        };
        div()
            .p_4()
            .rounded_2xl()
            .bg(theme.foreground.alpha(0.04))
            .child(
                div()
                    .id(SharedString::from(format!("app-{}", app.id)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.app = (this.app.as_ref() != Some(&id)).then(|| id.clone());
                        this.menu = None;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .min_w_0()
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).child(app.name.clone()))
                            .child(div().text_size(px(14.)).text_color(theme.mist).child(from(app)))
                            .child(div().text_size(px(14.)).text_color(color).child(state)),
                    )
                    .child(div().flex_1())
                    .when(!kept.is_empty(), |el| {
                        let end = app.id.clone();
                        el.child(button("end-app", "Close app", Variant::Outline, Size::Default, theme).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            compositor::send(json!({ "type": "end_app", "app": end }), cx);
                            this.change(json!({ "type": "permissions" }), cx);
                        })))
                    })
                    .child(icon(if open { "chevron-down" } else { "chevron-right" }).size(px(13.)).flex_none().text_color(theme.mist)),
            )
            .when(open, |el| el.child(self.details(app, theme, cx)))
            .into_any_element()
    }
}

impl Render for Permissions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let apps = match &self.state {
            None => return pending("permissions-loading", "Looking at your apps…", &theme),
            Some(Err(error)) => return problem(error.clone(), &theme).into_any_element(),
            Some(Ok(apps)) => apps.clone(),
        };
        let services = self.services.read(cx).data.clone().unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .max_w(px(560.))
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .when(apps.is_empty(), |el| {
                el.child(notice("shield-check", "Apps you open from a file, like AppImages, show up here with what they’re allowed to use.", &theme))
            })
            .children(apps.iter().map(|app| self.app(app, &theme, cx)))
            .when(!services.is_empty(), |el| {
                el.child(div().pt_4().font_weight(FontWeight::SEMIBOLD).child("Runs in the background"))
                    .children(services.iter().map(|service| self.service(service, &theme, cx)))
            })
            .into_any_element()
    }
}
