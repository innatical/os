//! What each confined app may use, like folders, and changing it.

use std::time::Duration;

use gpui::{
    AnyElement, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use innos_desktop_protocol::{AppPermissions, Publisher, service::ServiceStatus};
use serde_json::{Value, json};

use super::kit::{AMBER, GREEN, RED, action, ask, card, dot, fitted, line, named, nothing, quiet};
use crate::{
    apps::service::{Approval, effect},
    color::Color,
    compositor,
    data::{self, Query},
    dialog,
    errors::error_text,
    parts::{pending, problem, section},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Size, Variant, button, icon},
};

const FOLDERS: [&str; 6] = ["Documents", "Downloads", "Desktop", "Pictures", "Music", "Videos"];
/// Everything an app can be allowed to use. The ones that aren't folders are never asked about.
const THINGS: [(&str, &str); 8] = [
    ("Documents", "file-lines"),
    ("Downloads", "download"),
    ("Desktop", "display"),
    ("Pictures", "image"),
    ("Music", "music"),
    ("Videos", "film"),
    ("This computer", "laptop"),
    ("Local network", "wifi"),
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

fn from(app: &AppPermissions) -> String {
    match &app.publisher {
        Some(Publisher { name, vouched: true }) => format!("From {name}"),
        Some(Publisher { name, .. }) => format!("Unverified, says it’s from {name}"),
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
            ServiceStatus { waiting: true, .. } => "Needs an administrator’s approval",
            ServiceStatus { running: true, .. } => "Running",
            ServiceStatus { on: true, .. } => "Keeps stopping",
            _ => "Off",
        };
        let light = match service {
            ServiceStatus { waiting: true, .. } => Color::hex(AMBER),
            ServiceStatus { running: true, .. } => Color::hex(GREEN),
            ServiceStatus { on: true, .. } => Color::hex(RED),
            _ => theme.foreground.alpha(0.2),
        };
        let (id, called, wanted) = (service.id.clone(), service.name.clone(), service.clone());
        let turn_on = button("service-on", if service.waiting { "Allow" } else { "Turn on" }, Variant::Outline, Size::Small, theme)
            .on_click(cx.listener(move |this, _, _, cx| this.approve(&wanted, cx)));
        let admin = crate::launch::admin(cx);
        let turn_off = button("service-off", "Turn off", Variant::Outline, Size::Small, theme)
            .on_click(cx.listener(move |_, _, _, cx| {
                let (this, id) = (cx.entity().downgrade(), id.clone());
                dialog::confirm(
                    format!("Turn off {called}?"),
                    "Apps that need it stop working until an admin turns it on again.",
                    "Turn off",
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| this.turn_off(id.clone(), cx));
                    },
                    cx,
                );
            }));
        let restart = service.on && !service.waiting && !service.running;
        div()
            .id(SharedString::from(format!("service-{}", service.id)))
            .child(
                line()
                    .child(dot(light))
                    .child(named(service.name.clone(), Some(format!("{state}, from {}", service.publisher).into()), theme))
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
                div().flex().flex_col().gap_3().px_4().pb_4().child(div().text_size(px(14.)).child(effect(&service.powers))).child(approval).child(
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
        let choices = THINGS.map(|(what, glyph)| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(icon(glyph).size_4().flex_none().text_color(theme.mist))
                .child(named(what, None, theme))
                .child(self.choice(app, what, FOLDERS.contains(&what), theme, cx))
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .px_4()
            .pb_4()
            .children(choices)
            .child(div().flex().justify_end().child(action("forget-app", "Forget app", theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.app = None;
                    this.change(json!({ "type": "forget_app", "app": forget }), cx);
                },
            ))))
            .into_any_element()
    }

    fn app(&self, app: &AppPermissions, first: bool, last: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let open = self.app.as_deref() == Some(app.id.as_str());
        let id = app.id.clone();
        let kept: Vec<&str> = app.kept.iter().map(String::as_str).collect();
        let detail = if kept.is_empty() { from(app) } else { format!("Still has something open in {}", list(&kept)) };
        let allowed = THINGS.iter().filter(|(what, _)| app.answers.get(*what) == Some(&true));
        let allowed = div()
            .flex()
            .flex_none()
            .gap_2()
            .children(allowed.map(|(_, glyph)| icon(glyph).size_4().text_color(theme.primary)));
        let hover = theme.hover;
        div()
            .child(
                fitted(line().id(SharedString::from(format!("app-{}", app.id))), first, last && !open)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.app = (this.app.as_ref() != Some(&id)).then(|| id.clone());
                        this.menu = None;
                        cx.notify();
                    }))
                    .child(named(app.name.clone(), Some(detail.into()), theme))
                    .when(app.running, |el| {
                        el.child(div().flex().items_center().gap_2().child(dot(Color::hex(GREEN))).child(quiet("Open", theme)))
                    })
                    .child(allowed)
                    .when(!kept.is_empty(), |el| {
                        let end = app.id.clone();
                        el.child(action("end-app", "Close app", theme).on_click(cx.listener(move |this, _, _, cx| {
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
        let most = apps.len();
        let list = if apps.is_empty() {
            nothing("shield-check", "Apps you open from a file show up here", &theme)
        } else {
            let rows = apps.iter().enumerate().map(|(i, app)| self.app(app, i == 0, i + 1 == most, &theme, cx)).collect();
            card(rows, &theme)
        };
        div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(list)
            .when(!services.is_empty(), |el| {
                let rows = services.iter().map(|service| self.service(service, &theme, cx)).collect();
                el.child(section("In the background", None, card(rows, &theme)))
            })
            .into_any_element()
    }
}
