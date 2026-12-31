use std::time::Duration;

use api::{ApiError, Update};
use gpui::{
    AnyElement, AppContext, Context, ElementId, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, PathBuilder, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, canvas, div, point, prelude::FluentBuilder, px,
};

use crate::{
    color::Color,
    dialog,
    errors::error_text,
    parts::{display, problem, tabular},
    session::Session,
    theme::Theme,
    select::Select,
    widgets::{Size, Variant, button, icon},
};

pub struct Updates {
    data: Option<Result<Update, ApiError>>,
    edition: Option<String>,
    cluster: bool,
    waiting: Option<String>,
    done: Option<String>,
    pending: bool,
    problem: Option<SharedString>,
    channels_open: bool,
    fleet: Option<Entity<super::fleet_updates::FleetUpdates>>,
    system: Option<Entity<super::system_updates::SystemPackages>>,
    poll: Option<gpui::Task<()>>,
}

pub(super) const CHANNELS: [(&str, &str); 3] = [("ga", "Stable"), ("beta", "Beta"), ("dev", "Dev")];

fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| format!("{}{}.", first.to_uppercase(), chars.as_str()))
        .unwrap_or_default()
}

const EDITIONS: [(&str, &str, &str, &str, [&str; 3]); 3] = [
    (
        "home",
        "Home",
        "Free",
        "One server for your services, files and desktop.",
        [
            "Installable services",
            "Files and backups",
            "innaticalCloud access",
        ],
    ),
    (
        "pro",
        "Pro",
        "Free",
        "Link servers into a cluster that keeps running when one goes down.",
        [
            "Everything in Home",
            "Clusters of linked servers",
            "Servers in Settings",
        ],
    ),
    (
        "enterprise",
        "Enterprise",
        "Coming soon",
        "For organizations running many clusters, with company sign-in and roles.",
        [
            "Everything in Pro",
            "Company sign-in",
            "Roles and audit log",
        ],
    ),
];

fn shape(edition: &'static str, color: Color, fill: Color) -> impl IntoElement {
    let (nodes, links): (&[(f32, f32)], &[(usize, usize)]) = match edition {
        "home" => (&[(60., 32.)], &[]),
        "pro" => (
            &[(60., 13.), (30., 49.), (90., 49.)],
            &[(0, 1), (1, 2), (2, 0)],
        ),
        _ => (
            &[
                (18., 16.),
                (60., 16.),
                (102., 16.),
                (18., 48.),
                (60., 48.),
                (102., 48.),
            ],
            &[
                (0, 1),
                (1, 2),
                (3, 4),
                (4, 5),
                (0, 3),
                (1, 4),
                (2, 5),
                (0, 4),
                (2, 4),
            ],
        ),
    };
    canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            let k = (f32::from(b.size.height) / 64.0).min(f32::from(b.size.width) / 120.0);
            let at = |x: f32, y: f32| point(b.origin.x + px(x * k), b.origin.y + px(y * k));
            for (a, c) in links {
                let mut line = PathBuilder::stroke(px(1.25));
                line.move_to(at(nodes[*a].0, nodes[*a].1));
                line.line_to(at(nodes[*c].0, nodes[*c].1));
                if let Ok(path) = line.build() {
                    window.paint_path(path, color);
                }
            }
            let scale = if nodes.len() == 1 { 1.6 } else { 1.0 };
            for (x, y) in nodes {
                let (w, h) = (22.0 * scale, 16.0 * scale);
                let (left, top) = (x - w / 2.0, y - h / 2.0);
                let mut body = PathBuilder::fill();
                let mut edge = PathBuilder::stroke(px(1.25));
                for builder in [&mut body, &mut edge] {
                    builder.move_to(at(left, top));
                    builder.line_to(at(left + w, top));
                    builder.line_to(at(left + w, top + h));
                    builder.line_to(at(left, top + h));
                    builder.close();
                }
                if let Ok(path) = body.build() {
                    window.paint_path(path, fill);
                }
                if let Ok(path) = edge.build() {
                    window.paint_path(path, color);
                }
                for (x1, x2, y) in [(5.0, 13.0, 6.0), (5.0, 10.0, 10.0)] {
                    let mut line = PathBuilder::stroke(px(1.25));
                    line.move_to(at(left + x1 * scale, top + y * scale));
                    line.line_to(at(left + x2 * scale, top + y * scale));
                    if let Ok(path) = line.build() {
                        window.paint_path(path, color);
                    }
                }
            }
        },
    )
    .h_20()
    .w_full()
    .max_w(px(160.))
}

impl Updates {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            let Ok(api) = this.update(cx, |_, cx| cx.global::<Session>().api.clone()) else {
                return;
            };
            let edition = api.edition().await.ok().map(|e| e.edition);
            let cluster = api.cluster().await.is_ok_and(|c| c.cluster.is_some());
            let _ = this.update(cx, |this, cx| {
                this.edition = edition;
                this.cluster = cluster;
                match cluster {
                    true => this.fleet = Some(cx.new(super::fleet_updates::FleetUpdates::new)),
                    false => this.follow(cx),
                }
                cx.notify();
            });
        })
        .detach();
        crate::sync::on(&["update"], cx, |this, cx| this.follow(cx));
        Self {
            data: None,
            edition: None,
            cluster: false,
            waiting: None,
            done: None,
            pending: false,
            problem: None,
            channels_open: false,
            fleet: None,
            system: (!crate::place::desktop())
                .then(|| cx.new(super::system_updates::SystemPackages::new)),
            poll: None,
        }
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.fleet.is_some() {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let data = api.update(false).await;
                let Ok(fast) = this.update(cx, |this, cx| {
                    if let (Ok(update), Some(waiting)) = (&data, this.waiting.clone()) {
                        if update.version == waiting {
                            this.done = Some(waiting);
                            this.waiting = None;
                        } else if update.state == "failed" || update.state == "ready" {
                            this.waiting = None;
                        }
                    }
                    let updating = data.as_ref().is_ok_and(|d| d.state == "updating");
                    this.data = Some(data);
                    cx.notify();
                    this.waiting.is_some() || updating
                }) else {
                    break;
                };
                crate::poll::wait(Duration::from_secs(if fast { 2 } else { 600 }), cx).await;
            }
        }));
    }

    fn act(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api) -> Result<Option<Update>, ApiError> + 'static,
    ) {
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api.clone()).await;
            let fresh = match &result {
                Ok(Some(update)) => Ok(update.clone()),
                _ => api.update(false).await,
            };
            let edition = api.edition().await.ok();
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                }
                this.data = Some(fresh);
                if let Some(edition) = edition {
                    this.edition = Some(edition.edition.clone());
                    crate::data::set::<crate::data::Edition>(edition, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn status(&self, data: &Update) -> String {
        let updating = self.waiting.clone().or_else(|| {
            (data.state == "updating")
                .then(|| data.target.clone())
                .flatten()
        });
        if let (Some(target), true) = (&updating, crate::place::desktop()) {
            return match data.progress.filter(|_| data.state == "updating") {
                Some(part) => format!("Downloading {target}… {}%", (part * 100.0).floor() as u32),
                None => format!("Installing {target}…"),
            };
        }
        if data.state == "ready" {
            return format!(
                "Version {} is ready. Restart to finish updating.",
                data.target.clone().unwrap_or_default()
            );
        }
        if let Some(target) = updating {
            return format!(
                "Updating to {target}. {}",
                crate::place::pick(
                    "The server restarts, so it's away for a minute.",
                    "This takes about a minute.",
                )
            );
        }
        if let Some(done) = &self.done {
            return format!("Updated to {done}.");
        }
        if !data.supported {
            return crate::place::pick(
                "This server can't update itself. Run the installer on it again to update it.",
                "This computer can't update itself.",
            )
            .into();
        }
        if data.revoked {
            return match &data.available {
                Some(available) => format!(
                    "Version {} was withdrawn because of a problem. Update to {available} now.",
                    data.version
                ),
                None => format!("Version {} was withdrawn because of a problem. A fix is on the way.", data.version),
            };
        }
        if let Some(available) = &data.available {
            return format!("Version {available} is available.");
        }
        if data.channel.as_deref() == Some("dev") {
            return "Dev builds arrive when they're deployed.".into();
        }
        if data.unreachable {
            return "Couldn't check for updates.".into();
        }
        "Up to date.".into()
    }

    fn editions(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(current) = self.edition.clone().filter(|_| !crate::place::desktop()) else {
            return div().into_any_element();
        };
        let mut grid = div().grid().grid_cols(3).gap_3();
        for (id, name, price, about, adds) in EDITIONS {
            let chosen = current == id;
            let disabled = self.pending || id == "enterprise" || (self.cluster && id != "pro");
            let line = if chosen {
                theme.primary
            } else {
                theme.foreground.alpha(0.35)
            };
            let mut list = div()
                .mt_auto()
                .flex()
                .flex_col()
                .gap(px(6.))
                .text_size(px(14.))
                .text_color(theme.foreground.alpha(0.8));
            for add in adds {
                list = list.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(div().mt(px(7.)).size(px(6.)).flex_none().rounded_full().bg(
                            if chosen {
                                theme.primary
                            } else {
                                theme.foreground.alpha(0.25)
                            },
                        ))
                        .child(add),
                );
            }
            let hover = theme.foreground.alpha(0.25);
            grid = grid.child(
                div()
                    .id(ElementId::Name(id.into()))
                    .relative()
                    .flex()
                    .flex_col()
                    .gap_5()
                    .p_5()
                    .rounded(px(24.))
                    .border_1()
                    .when(chosen, |el| {
                        el.border_color(theme.primary).bg(theme.primary.alpha(0.06))
                    })
                    .when(!chosen, |el| el.border_color(theme.foreground.alpha(0.1)))
                    .when(!chosen && !disabled, |el| {
                        el.hover(move |s| s.border_color(hover))
                    })
                    .when(disabled && !chosen, |el| el.opacity(0.6))
                    .when(!disabled, |el| el.cursor_pointer())
                    .when(!disabled && !chosen, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.edition = Some(id.into());
                            this.act(cx, async move |api| {
                                api.set_edition(id).await?;
                                Ok(None)
                            });
                        }))
                    })
                    .when(chosen, |el| {
                        el.child(
                            icon("circle-check")
                                .absolute()
                                .top_5()
                                .right_5()
                                .size_5()
                                .text_color(theme.primary),
                        )
                    })
                    .child(shape(id, line, theme.panel))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(display(30., 30.).child(name))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if chosen { theme.primary } else { theme.mist })
                                    .child(price),
                            )
                            .child(
                                div()
                                    .mt_1()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .child(about),
                            ),
                    )
                    .child(list),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_4()
            .border_t_1()
            .border_color(theme.border)
            .pt_8()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Edition"),
                    )
                    .child(div().text_size(px(14.)).text_color(theme.mist).child(
                        if self.cluster {
                            "This server is in a cluster, so it stays on Pro."
                        } else {
                            "Choose what this server does. You can switch any time."
                        },
                    )),
            )
            .child(grid)
            .into_any_element()
    }
}

impl Render for Updates {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if let Some(fleet) = self.fleet.clone() {
            return div()
                .flex()
                .flex_col()
                .gap_10()
                .children(self.problem.clone().map(|p| problem(p, &theme)))
                .child(fleet)
                .children(self.system.clone())
                .child(self.editions(&theme, cx));
        }
        let data = self.data.as_ref().and_then(|d| d.as_ref().ok()).cloned();
        let updating =
            self.waiting.is_some() || data.as_ref().is_some_and(|d| d.state == "updating");
        let error = match &self.data {
            Some(Err(error)) if !updating => Some(SharedString::from(error_text(error))),
            _ => None,
        };
        let mut page = div()
            .flex()
            .flex_col()
            .gap_10()
            .children(self.problem.clone().or(error).map(|p| problem(p, &theme)));
        if let Some(data) = data.clone().filter(|d| d.state == "failed") {
            let mut text = format!(
                "The update to {} didn't finish, so this server is still on {}.",
                data.target.clone().unwrap_or_default(),
                data.version
            );
            if let Some(detail) = &data.detail {
                text.push(' ');
                text.push_str(&sentence(detail));
            }
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(problem(text, &theme))
                    .child(
                        div().flex().child(
                            button("dismiss", "Dismiss", Variant::Ghost, Size::Default, &theme)
                                .border_1()
                                .border_color(theme.border)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.act(cx, async move |api| {
                                        api.dismiss_update().await?;
                                        Ok(None)
                                    })
                                })),
                        ),
                    ),
            );
        }
        if let Some(data) = &data {
            let mut actions = div().flex().flex_wrap().gap_2().pt_2();
            if let Some(available) = data.available.clone() {
                actions = actions.child(
                    button(
                        "update",
                        format!("Update to {available}"),
                        Variant::Primary,
                        Size::Large,
                        &theme,
                    )
                    .when(self.pending, |el| el.opacity(0.5))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let version = available.clone();
                        this.done = None;
                        this.waiting = Some(version.clone());
                        this.act(cx, async move |api| {
                            api.start_update(&version).await?;
                            Ok(None)
                        });
                    })),
                );
            }
            if data.state == "ready" {
                actions = actions.child(
                    button("restart", "Restart now", Variant::Primary, Size::Large, &theme).on_click(
                        cx.listener(|_, _, _, cx| {
                            let api = cx.global::<Session>().api.clone();
                            dialog::confirm(
                                "Restart this computer?",
                                "Open apps will close.",
                                "Restart",
                                move |_, cx| {
                                    let api = api.clone();
                                    cx.spawn(async move |_| {
                                        let _ = api.power_action("restart").await;
                                    })
                                    .detach();
                                },
                                cx,
                            );
                        }),
                    ),
                );
            }
            actions = actions.when(data.channel.as_deref() != Some("dev"), |el| el.child(
                button("check", "Check again", Variant::Ghost, Size::Large, &theme)
                    .border_1()
                    .border_color(theme.border)
                    .when(self.pending, |el| el.opacity(0.5))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.act(cx, async move |api| Ok(Some(api.update(true).await?)))
                    })),
            ));
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.mist)
                            .child("innaticalOS"),
                    )
                    .child(
                        display(60., 60.)
                            .font_features(tabular())
                            .child(data.version.clone()),
                    )
                    .child(div().text_color(theme.mist).child(self.status(data)))
                    .when(data.supported && !updating, |el| el.child(actions)),
            );
            if data.supported {
                let channel = data
                    .channel
                    .clone()
                    .unwrap_or_else(|| if data.beta { "beta" } else { "ga" }.into());
                let locked = self.pending || updating;
                let mut picker = Select::new(
                    "channel",
                    CHANNELS
                        .iter()
                        .filter(|(id, _)| data.dev || *id != "dev")
                        .map(|(id, name)| (SharedString::from(*id), SharedString::from(*name)))
                        .collect(),
                    channel.clone(),
                );
                picker.open = self.channels_open;
                picker.disabled = locked;
                let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
                let picker = picker.render(
                    &theme,
                    move |open, _, cx| {
                        let _ = toggle.update(cx, |this, cx| {
                            this.channels_open = open;
                            cx.notify();
                        });
                    },
                    move |picked, _, cx| {
                        let _ = pick.update(cx, |this, cx| {
                            this.channels_open = false;
                            if picked.as_ref() != channel {
                                this.act(cx, async move |api| {
                                    api.set_update_channel(&picked).await?;
                                    Ok(Some(api.update(true).await?))
                                });
                            }
                            cx.notify();
                        });
                    },
                );
                page = page.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .gap_x_6()
                        .gap_y_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(px(super::kit::TEXT))
                                .gap_1()
                                .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Update channel"))
                                .child(div().text_size(px(14.)).text_color(theme.mist).child(if data.dev {
                                    "Beta gets new versions before they're finished, and Dev follows the build deployed here. A server that has run a beta may not start on an older version."
                                } else {
                                    "Beta gets new versions before they're finished. A server that has run a beta may not start on an older version."
                                })),
                        )
                        .child(picker),
                );
            }
        }
        page.children(self.system.clone())
            .child(self.editions(&theme, cx))
    }
}
