use std::time::Duration;

use api::{ApiError, FleetServer, FleetUpdate};
use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::kit::TEXT;
use crate::{
    dialog,
    errors::error_text,
    format::when,
    parts::{display, problem, tabular},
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
            return format!("Updating to {}. Waiting for this server to answer again.", update.version);
        }
        let done = data.servers.iter().filter(|s| s.status == "current").count();
        return format!(
            "Updating to {}, one server at a time. {done} of {total} are done.",
            update.version
        );
    }
    if stopped(data).is_some() {
        return "The update stopped, and the other servers keep running as they are.".into();
    }
    if data.revoked {
        return match &data.available {
            Some(available) => format!(
                "Version {} was withdrawn because of a problem. Update to {available} now.",
                data.version
            ),
            None => format!(
                "Version {} was withdrawn because of a problem. A fix is on the way.",
                data.version
            ),
        };
    }
    if let Some(available) = &data.available {
        let behind = data.servers.iter().filter(|s| s.status == "available").count();
        return match behind {
            n if n == total => format!("Version {available} is available."),
            1 => format!("Version {available} is available for 1 server."),
            n => format!("Version {available} is available for {n} servers."),
        };
    }
    if !data.supported {
        return "These servers can't update themselves. Run the installer on each one again.".into();
    }
    if data.unreachable {
        return "Couldn't check for updates.".into();
    }
    if data.channel.as_deref() == Some("dev") {
        return "Dev builds arrive when they're deployed.".into();
    }
    match data.servers.iter().all(|s| s.status == "current") {
        true => "Every server is up to date.".into(),
        false => "There's nothing newer to install.".into(),
    }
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
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(16.))
            .border_1()
            .border_color(theme.border);
        for (i, server) in data.servers.iter().enumerate() {
            let (status, bad) = server_status(server);
            let about = [
                server.version.clone(),
                server.witness.then(|| "Witness".to_owned()),
                server.updated_at.map(|at| format!("Updated {}", when(at * 1000))),
            ];
            list = list.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_4()
                    .gap_y_1()
                    .px_4()
                    .py_3()
                    .when(i > 0, |el| el.border_t_1().border_color(theme.border))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(TEXT))
                            .flex_1()
                            .child(div().font_weight(FontWeight::MEDIUM).child(server.name.clone()))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .font_features(tabular())
                                    .child(about.into_iter().flatten().collect::<Vec<_>>().join(" · ")),
                            ),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .text_size(px(14.))
                            .text_color(match (bad, server.status.as_str()) {
                                (true, _) => theme.destructive,
                                (_, "updating" | "restarting" | "available") => theme.primary,
                                _ => theme.mist,
                            })
                            .child(status),
                    ),
            );
        }
        list
    }

    fn actions(&self, data: &FleetUpdate, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let ghost = |id: &'static str, label: &'static str| {
            button(id, label, Variant::Ghost, Size::Large, theme)
                .border_1()
                .border_color(theme.border)
                .when(self.pending, |el| el.opacity(0.5))
        };
        let mut actions = div().flex().flex_wrap().gap_2().pt_2();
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
                    button("resume-update", "Carry on", Variant::Primary, Size::Large, theme)
                        .when(self.pending, |el| el.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.act(cx, async move |api| api.resume_fleet_update().await)
                        })),
                )
                .child(ghost("dismiss-update", "Dismiss").on_click(cx.listener(|this, _, _, cx| {
                    this.act(cx, async move |api| api.cancel_fleet_update().await)
                })));
        }
        if let Some(available) = data.available.clone() {
            actions = actions.child(
                button(
                    "update-all",
                    format!("Update all servers to {available}"),
                    Variant::Primary,
                    Size::Large,
                    theme,
                )
                .when(self.pending, |el| el.opacity(0.5))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let version = available.clone();
                    this.act(cx, async move |api| api.start_fleet_update(&version).await)
                })),
            );
        }
        actions.when(data.channel.as_deref() != Some("dev"), |el| {
            el.child(ghost("check-update", "Check again").on_click(cx.listener(|this, _, _, cx| {
                this.act(cx, async move |api| api.fleet_update(true).await)
            })))
        })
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
                    .min_w(px(TEXT))
                    .gap_1()
                    .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Update channel"))
                    .child(div().text_size(px(14.)).text_color(theme.mist).child(
                        "Every server uses the same channel. Beta gets new versions before they're finished, and a server that has run a beta may not start on an older version.",
                    )),
            )
            .child(picker)
    }
}

impl Render for FleetUpdates {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let page = div()
            .flex()
            .flex_col()
            .gap_10()
            .children(self.problem.clone().or(self.error.clone()).map(|p| problem(p, &theme)));
        let Some(data) = self.data.clone() else {
            return page;
        };
        page.children(stopped(&data).map(|why| problem(why.to_owned(), &theme)))
            .child(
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
                    .child(display(60., 60.).font_features(tabular()).child(data.version.clone()))
                    .child(div().text_color(theme.mist).child(summary(&data, self.away)))
                    .when(data.supported, |el| el.child(self.actions(&data, &theme, cx))),
            )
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
        assert_eq!(summary(&fleet(&["current", "current"]), false), "Every server is up to date.");
        let mut data = fleet(&["current", "available", "available"]);
        data.available = Some("1.1.0".into());
        assert_eq!(summary(&data, false), "Version 1.1.0 is available for 2 servers.");
        let mut data = fleet(&["current", "updating", "waiting"]);
        data.update = serde_json::from_value(serde_json::json!({ "version": "1.1.0", "started": 1 })).unwrap();
        assert!(running(&data));
        assert_eq!(summary(&data, false), "Updating to 1.1.0, one server at a time. 1 of 3 are done.");
        data.update.as_mut().unwrap().problem = Some("server-1 couldn't update.".into());
        assert!(!running(&data));
        assert_eq!(stopped(&data), Some("server-1 couldn't update."));
    }
}
