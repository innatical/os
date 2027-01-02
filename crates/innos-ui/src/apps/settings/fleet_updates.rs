use std::time::Duration;

use api::{ApiError, FleetServer, FleetUpdate};
use gpui::{
    Context, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use super::kit::{AMBER, GREEN, RED, badge, card, dot, hero, line, moment, named, quiet};
use crate::{
    color::Color,
    dialog,
    errors::error_text,
    parts::{meter, problem, tabular},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Size, Variant, button},
};

pub struct FleetUpdates {
    data: Option<FleetUpdate>,
    error: Option<SharedString>,
    away: bool,
    pending: bool,
    problem: Option<SharedString>,
    channels_open: bool,
    poll: Option<gpui::Task<()>>,
}

fn running(data: &FleetUpdate) -> bool {
    data.update
        .as_ref()
        .is_some_and(|u| u.finished.is_none() && u.problem.is_none())
}

fn stopped(data: &FleetUpdate) -> Option<&str> {
    let update = data.update.as_ref().filter(|u| u.finished.is_none())?;
    update.problem.as_deref()
}

fn server_status(server: &FleetServer) -> (&'static str, bool) {
    match server.status.as_str() {
        "available" => ("Update available", false),
        "waiting" => ("Waiting for its turn", false),
        "updating" => ("Updating", false),
        "restarting" => ("Restarting", false),
        "failed" => ("Couldn't update", true),
        "offline" => ("Offline", true),
        "unreachable" => ("Couldn't reach it", true),
        "manual" => ("Updates with the installer", false),
        _ => ("Up to date", false),
    }
}

fn summary(data: &FleetUpdate, away: bool) -> String {
    let total = data.servers.len();
    if let Some(update) = data.update.as_ref().filter(|_| running(data)) {
        if away {
            return format!("Updating to {}, this server is restarting", update.version);
        }
        return format!("Updating to {}, {} of {total} done", update.version, done(data));
    }
    if stopped(data).is_some() {
        return "Stopped, the other servers keep running".into();
    }
    if data.revoked {
        return match &data.available {
            Some(_) => "Withdrawn because of a problem. Update now",
            None => "Withdrawn because of a problem. A fix is on the way",
        }
        .into();
    }
    if let Some(available) = &data.available {
        let behind = data.servers.iter().filter(|s| s.status == "available").count();
        return match behind {
            n if n == total => format!("{available} is available"),
            1 => format!("{available} is available for 1 server"),
            n => format!("{available} is available for {n} servers"),
        };
    }
    if !data.supported {
        return "Run the installer on each server to update".into();
    }
    if data.unreachable {
        return "Couldn't check for updates".into();
    }
    if data.channel.as_deref() == Some("dev") {
        return "Dev builds arrive when they're deployed".into();
    }
    match data.servers.iter().all(|s| s.status == "current") {
        true => "Every server is up to date".into(),
        false => "Nothing newer to install".into(),
    }
}

fn done(data: &FleetUpdate) -> usize {
    data.servers.iter().filter(|s| s.status == "current").count()
}

impl FleetUpdates {
    pub fn new(cx: &mut Context<Self>) -> Self {
        crate::sync::on(&["update"], cx, |this, cx| this.follow(cx));
        let mut this = Self {
            data: None,
            error: None,
            away: false,
            pending: false,
            problem: None,
            channels_open: false,
            poll: None,
        };
        this.follow(cx);
        this
    }

    fn take(&mut self, found: Result<FleetUpdate, ApiError>) {
        self.away = found.is_err();
        match found {
            Ok(data) => {
                self.data = Some(data);
                self.error = None;
            }
            Err(error) => {
                let restarting = self.data.as_ref().is_some_and(running);
                self.error = (!restarting).then(|| error_text(&error).into());
            }
        }
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let found = api.fleet_update(false).await;
                let Ok(fast) = this.update(cx, |this, cx| {
                    this.take(found);
                    cx.notify();
                    this.away || this.data.as_ref().is_some_and(running)
                }) else {
                    break;
                };
                crate::poll::wait(Duration::from_secs(if fast { 3 } else { 60 }), cx).await;
            }
        }));
    }

    fn act(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api) -> Result<FleetUpdate, ApiError> + 'static,
    ) {
        if self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(data) => this.take(Ok(data)),
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                this.follow(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn servers(data: &FleetUpdate, theme: &Theme) -> impl IntoElement {
        let rows = data.servers.iter().map(|server| {
            let (status, bad) = server_status(server);
            let about: Vec<String> = [
                server.version.clone(),
                server.updated_at.map(|at| format!("updated {}", moment(at * 1000))),
            ]
            .into_iter()
            .flatten()
            .collect();
            let color = match (bad, server.status.as_str()) {
                (true, _) => Color::hex(RED),
                (_, "updating" | "restarting" | "available" | "waiting") => Color::hex(AMBER),
                (_, "manual") => theme.foreground.alpha(0.25),
                _ => Color::hex(GREEN),
            };
            line()
                .gap_x_3()
                .child(dot(color))
                .child(
                    named(server.name.clone(), (!about.is_empty()).then(|| about.join(", ").into()), theme)
                        .font_features(tabular()),
                )
                .child(quiet(status, theme).when(bad, |el| el.text_color(theme.destructive)))
                .into_any_element()
        });
        card(rows.collect(), theme)
    }

    fn actions(&self, data: &FleetUpdate, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let ghost = |id: &'static str, label: &'static str| {
            button(id, label, Variant::Outline, Size::Default, theme).when(self.pending, |el| el.opacity(0.5))
        };
        let mut actions = div().flex().flex_wrap().gap_2();
        if running(data) {
            return actions.child(ghost("stop-update", "Stop").on_click(cx.listener(|_, _, _, cx| {
                let this = cx.entity().downgrade();
                dialog::confirm(
                    "Stop updating?",
                    "A server that's updating right now still finishes. The others stay on their version.",
                    "Stop",
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.act(cx, async move |api| api.cancel_fleet_update().await)
                        });
                    },
                    cx,
                );
            })));
        }
        if stopped(data).is_some() {
            return actions
                .child(
                    button("resume-update", "Carry on", Variant::Primary, Size::Default, theme)
                        .when(self.pending, |el| el.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.act(cx, async move |api| api.resume_fleet_update().await)
                        })),
                )
                .child(ghost("dismiss-update", "Dismiss").on_click(cx.listener(|this, _, _, cx| {
                    this.act(cx, async move |api| api.cancel_fleet_update().await)
                })));
        }
        if data.channel.as_deref() != Some("dev") {
            actions = actions.child(ghost("check-update", "Check again").on_click(cx.listener(|this, _, _, cx| {
                this.act(cx, async move |api| api.fleet_update(true).await)
            })));
        }
        actions.children(data.available.clone().map(|available| {
            button("update-all", "Update all", Variant::Primary, Size::Default, theme)
                .when(self.pending, |el| el.opacity(0.5))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let version = available.clone();
                    this.act(cx, async move |api| api.start_fleet_update(&version).await)
                }))
        }))
    }

    fn channel(&self, data: &FleetUpdate, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let channel = data.channel.clone().unwrap_or_else(|| "ga".into());
        let mut picker = Select::new(
            "channel",
            super::updates::CHANNELS
                .iter()
                .filter(|(id, _)| data.dev || *id != "dev")
                .map(|(id, name)| (SharedString::from(*id), SharedString::from(*name)))
                .collect(),
            channel.clone(),
        );
        picker.open = self.channels_open;
        picker.disabled = self.pending || running(data);
        let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        let picker = picker.render(
            theme,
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
                        this.act(cx, async move |api| api.set_fleet_channel(&picked).await);
                    }
                    cx.notify();
                });
            },
        );
        super::updates::channel(picker, theme)
    }
}

impl Render for FleetUpdates {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let page = div()
            .flex()
            .flex_col()
            .gap(px(20.))
            .children(self.problem.clone().or(self.error.clone()).map(|p| problem(p, &theme)));
        let Some(data) = self.data.clone() else {
            return page;
        };
        page.children(stopped(&data).map(|why| problem(why.to_owned(), &theme)))
            .child(
                hero(
                    badge("arrows-rotate", 64., &theme),
                    data.version.clone(),
                    summary(&data, self.away),
                    &theme,
                )
                .when(data.supported, |el| el.child(self.actions(&data, &theme, cx))),
            )
            .when(running(&data) && !data.servers.is_empty(), |el| {
                let percent = done(&data) as f64 * 100. / data.servers.len() as f64;
                el.child(meter("fleet-progress", percent, 8., &theme))
            })
            .child(Self::servers(&data, &theme))
            .when(data.supported, |el| el.child(self.channel(&data, &theme, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fleet(statuses: &[&str]) -> FleetUpdate {
        serde_json::from_value(serde_json::json!({
            "version": "1.0.0",
            "supported": true,
            "servers": statuses
                .iter()
                .enumerate()
                .map(|(i, status)| serde_json::json!({ "id": i.to_string(), "name": format!("server-{i}"), "status": status }))
                .collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    #[test]
    fn the_summary_counts_the_servers() {
        assert_eq!(summary(&fleet(&["current", "current"]), false), "Every server is up to date");
        let mut data = fleet(&["current", "available", "available"]);
        data.available = Some("1.1.0".into());
        assert_eq!(summary(&data, false), "1.1.0 is available for 2 servers");
        let mut data = fleet(&["current", "updating", "waiting"]);
        data.update = serde_json::from_value(serde_json::json!({ "version": "1.1.0", "started": 1 })).unwrap();
        assert!(running(&data));
        assert_eq!(summary(&data, false), "Updating to 1.1.0, 1 of 3 done");
        data.update.as_mut().unwrap().problem = Some("server-1 couldn't update.".into());
        assert!(!running(&data));
        assert_eq!(stopped(&data), Some("server-1 couldn't update."));
    }
}
