use std::time::Duration;

use api::{ApiError, SystemServer, SystemUpdates, UpdateSchedule};
use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::kit::{TEXT, pills};
use crate::{
    errors::error_text,
    format::{day_shift, local_hour, rotate_days, when},
    parts::problem,
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Size, Variant, button, icon, switch},
};

pub struct SystemPackages {
    data: Option<Result<SystemUpdates, ApiError>>,
    pending: bool,
    problem: Option<SharedString>,
    menu: Option<&'static str>,
    more: bool,
    poll: Option<gpui::Task<()>>,
}

fn hint(text: impl Into<SharedString>, theme: &Theme) -> impl IntoElement {
    div()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(text.into())
}

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const EVERY: [&str; 7] = [
    "Mondays",
    "Tuesdays",
    "Wednesdays",
    "Thursdays",
    "Fridays",
    "Saturdays",
    "Sundays",
];
const ROLLING_WAITS: [(u8, &str); 4] = [
    (2, "2 days"),
    (7, "1 week"),
    (14, "2 weeks"),
    (30, "30 days"),
];
const WAITS: [(u8, &str); 4] = [
    (0, "Right away"),
    (1, "1 day"),
    (2, "2 days"),
    (7, "1 week"),
];

fn local_days(schedule: UpdateSchedule) -> u8 {
    rotate_days(schedule.days, day_shift(schedule.hour))
}

fn utc_days(local: u8, hour: u8) -> u8 {
    rotate_days(local, 7 - day_shift(hour))
}

fn day_options(local: u8) -> Vec<(SharedString, SharedString)> {
    let mut options: Vec<(u8, String)> = vec![
        (127, "Every day".into()),
        (31, "Weekdays".into()),
        (96, "Weekends".into()),
    ];
    options.extend(
        EVERY
            .iter()
            .enumerate()
            .map(|(i, name)| (1 << i, (*name).into())),
    );
    if !options.iter().any(|(v, _)| *v == local) {
        let picked: Vec<&str> = (0..7)
            .filter(|i| local & (1 << i) != 0)
            .map(|i| DAYS[i])
            .collect();
        options.push((local, picked.join(", ")));
    }
    options
        .into_iter()
        .map(|(v, l)| (SharedString::from(v.to_string()), SharedString::from(l)))
        .collect()
}

fn busy(data: &SystemUpdates) -> bool {
    data.rollout.is_some()
        || data.servers.iter().any(|s| {
            s.report
                .as_ref()
                .is_some_and(|r| r.state == "applying" || r.state == "checking")
        })
}

fn server_status(server: &SystemServer, data: &SystemUpdates) -> (String, bool) {
    if let Some(rollout) = data
        .rollout
        .as_ref()
        .filter(|r| server.id.as_deref() == Some(r.server.as_str()))
    {
        let text = match rollout.stage.as_str() {
            "draining" => "Moving its services to other servers",
            "updating" => "Updating",
            _ => "Restarting",
        };
        return (text.into(), false);
    }
    if !server.up {
        return ("Offline".into(), true);
    }
    let Some(report) = &server.report else {
        return ("Couldn't reach it".into(), true);
    };
    if !report.supported {
        return (
            "Its packages are managed outside innaticalOS".into(),
            false,
        );
    }
    match report.state.as_str() {
        "applying" => return ("Updating".into(), false),
        "checking" => return ("Checking for updates".into(), false),
        _ => {}
    }
    if let Some(result) = report.result.as_ref().filter(|r| !r.ok) {
        return (result.text.clone(), true);
    }
    if let Some(error) = &report.error {
        return (format!("Couldn't check for updates. {error}"), true);
    }
    let Some(pending) = &report.pending else {
        return ("Not checked yet".into(), false);
    };
    if let Some(flag) = pending.flagged.first() {
        let fixing = pending
            .packages
            .iter()
            .any(|p| p.name == flag.name && p.blocked.is_none());
        let text = if fixing {
            format!(
                "{} {} is unsafe. Installing the fix.",
                flag.name, flag.version
            )
        } else {
            format!(
                "{} {} is unsafe, and there's no fix yet",
                flag.name, flag.version
            )
        };
        return (text, true);
    }
    let held = pending
        .packages
        .iter()
        .filter(|p| p.blocked.is_some())
        .count();
    let count = pending.packages.len() - held;
    let security = pending.packages.iter().filter(|p| p.security).count();
    let mut text = match (count, security, pending.security_known) {
        (0, _, _) => "Up to date".to_owned(),
        (1, 1, true) => "1 security update".to_owned(),
        (1, _, _) => "1 update".to_owned(),
        (n, 0, _) | (n, _, false) => format!("{n} updates"),
        (n, s, true) => format!("{n} updates, {s} for security"),
    };
    if pending.reboot {
        text = if count == 0 {
            "Needs a restart to finish updating".into()
        } else {
            format!("{text}, and needs a restart")
        };
    }
    if held > 0 {
        text = format!("{text}. {held} held back as unsafe");
    }
    (text, false)
}

impl SystemPackages {
    pub fn new(cx: &mut Context<Self>) -> Self {
        crate::sync::on(&["system"], cx, |this, cx| this.follow(cx));
        let mut this = Self {
            data: None,
            pending: false,
            problem: None,
            menu: None,
            more: false,
            poll: None,
        };
        this.follow(cx);
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let data = api.system_updates().await;
                let Ok(fast) = this.update(cx, |this, cx| {
                    let fast = data.as_ref().is_ok_and(busy);
                    this.data = Some(data);
                    cx.notify();
                    fast
                }) else {
                    break;
                };
                crate::poll::wait(Duration::from_secs(if fast { 5 } else { 120 }), cx).await;
            }
        }));
    }

    fn act(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api) -> Result<(), ApiError> + 'static,
    ) {
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api.clone()).await;
            let fresh = api.system_updates().await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                }
                this.data = Some(fresh);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_schedule(&mut self, schedule: UpdateSchedule, cx: &mut Context<Self>) {
        self.act(cx, async move |api| {
            api.set_update_schedule(schedule).await.map(drop)
        });
    }

    fn setting(
        &self,
        id: &'static str,
        title: &'static str,
        about: &'static str,
        on: bool,
        flip: impl Fn(UpdateSchedule) -> UpdateSchedule + 'static,
        schedule: UpdateSchedule,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pending = self.pending;
        div()
            .flex()
            .items_start()
            .gap_6()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_w_0()
                    .flex_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(hint(about, theme)),
            )
            .child(switch(id, on, pending, theme).mt_1().when(!pending, |el| {
                el.on_click(
                    cx.listener(move |this, _, _, cx| this.set_schedule(flip(schedule), cx)),
                )
            }))
    }

    fn toggle_menu(&mut self, menu: &'static str, open: bool, cx: &mut Context<Self>) {
        self.menu = open.then_some(menu);
        cx.notify();
    }

    fn schedule_row(
        &self,
        schedule: UpdateSchedule,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let local = local_days(schedule);
        let mut days = Select::new("update-days", day_options(local), local.to_string());
        days.open = self.menu == Some("days");
        days.disabled = self.pending;
        let mut hours: Vec<(u32, String, u32)> = (0..24)
            .map(|h| {
                let (label, order) = local_hour(h);
                (h, label, order)
            })
            .collect();
        hours.sort_by_key(|(_, _, order)| *order);
        let mut hour = Select::new(
            "update-hour",
            hours
                .into_iter()
                .map(|(h, label, _)| (SharedString::from(h.to_string()), SharedString::from(label)))
                .collect(),
            schedule.hour.to_string(),
        );
        hour.open = self.menu == Some("hour");
        hour.disabled = self.pending;
        let entity = cx.entity().downgrade();
        let (a, b, c, d) = (entity.clone(), entity.clone(), entity.clone(), entity);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_6()
            .gap_y_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_w(px(TEXT))
                    .flex_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("When"))
                    .child(hint(
                        "Updates start within three hours of this time.",
                        theme,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(days.render(
                        theme,
                        move |open, _, cx| {
                            let _ = a.update(cx, |this, cx| this.toggle_menu("days", open, cx));
                        },
                        move |value, _, cx| {
                            let local = value.parse().unwrap_or(local);
                            let days = utc_days(local, schedule.hour);
                            let _ = b.update(cx, |this, cx| {
                                this.menu = None;
                                this.set_schedule(UpdateSchedule { days, ..schedule }, cx);
                            });
                        },
                    ))
                    .child(hour.render(
                        theme,
                        move |open, _, cx| {
                            let _ = c.update(cx, |this, cx| this.toggle_menu("hour", open, cx));
                        },
                        move |value, _, cx| {
                            let hour = value.parse().unwrap_or(schedule.hour);
                            let days = utc_days(local, hour);
                            let _ = d.update(cx, |this, cx| {
                                this.menu = None;
                                this.set_schedule(
                                    UpdateSchedule {
                                        hour,
                                        days,
                                        ..schedule
                                    },
                                    cx,
                                );
                            });
                        },
                    )),
            )
    }

    fn stacked(
        title: &'static str,
        about: &'static str,
        control: impl IntoElement,
        dim: bool,
        theme: &Theme,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when(dim, |el| el.opacity(0.5))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(hint(about, theme))
            .child(div().flex().mt_2().child(control))
    }

    fn wait(
        &self,
        schedule: UpdateSchedule,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let entity = cx.entity().downgrade();
        let pending = self.pending;
        let control = pills(
            "update-wait",
            schedule.wait_days,
            &WAITS,
            theme,
            move |wait_days, _, cx| {
                if pending || !schedule.enabled {
                    return;
                }
                let _ = entity.update(cx, |this, cx| {
                    this.set_schedule(
                        UpdateSchedule {
                            wait_days,
                            ..schedule
                        },
                        cx,
                    );
                });
            },
        );
        Self::stacked(
            "Wait before installing",
            "New versions wait this long, so a bad release can be pulled first.",
            control,
            !schedule.enabled,
            theme,
        )
    }
}

impl SystemPackages {
    fn rolling_wait(
        &self,
        schedule: UpdateSchedule,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let entity = cx.entity().downgrade();
        let pending = self.pending;
        let control = pills(
            "update-rolling-wait",
            schedule.rolling_wait_days,
            &ROLLING_WAITS,
            theme,
            move |rolling_wait_days, _, cx| {
                if pending || !schedule.enabled {
                    return;
                }
                let _ = entity.update(cx, |this, cx| {
                    this.set_schedule(
                        UpdateSchedule {
                            rolling_wait_days,
                            ..schedule
                        },
                        cx,
                    );
                });
            },
        );
        Self::stacked(
            "Wait on Arch Linux and Tumbleweed",
            "These update everything at once, so they wait longer.",
            control,
            !schedule.enabled,
            theme,
        )
    }
}

impl Render for SystemPackages {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let mut page = div()
            .flex()
            .flex_col()
            .gap_6()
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
                            .child("System updates"),
                    )
                    .child(hint(
                        "Security fixes and other updates for the system underneath innaticalOS.",
                        &theme,
                    )),
            )
            .children(self.problem.clone().map(|p| problem(p, &theme)));
        let data = match &self.data {
            None => return page,
            Some(Err(error)) => return page.child(problem(error_text(error), &theme)),
            Some(Ok(data)) => data.clone(),
        };
        let flagged: Vec<api::FlaggedPackage> = data
            .servers
            .iter()
            .filter_map(|s| s.report.as_ref()?.pending.as_ref())
            .flat_map(|p| p.flagged.iter().cloned())
            .fold(Vec::new(), |mut all, flag| {
                if !all.iter().any(|f: &api::FlaggedPackage| f.id == flag.id) {
                    all.push(flag);
                }
                all
            });
        for flag in &flagged {
            page = page.child(problem(
                format!(
                    "{} {} is on innatical's list of unsafe packages. {} innaticalOS installs a fix as soon as one is available.",
                    flag.name, flag.version, flag.about
                ),
                &theme,
            ));
        }
        if let Some(paused) = &data.paused {
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(problem(
                        format!(
                            "Updates are paused. {} Check the server, then carry on.",
                            paused.reason
                        ),
                        &theme,
                    ))
                    .child(
                        div().flex().child(
                            button(
                                "resume-updates",
                                "Carry on",
                                Variant::Ghost,
                                Size::Default,
                                &theme,
                            )
                            .border_1()
                            .border_color(theme.border)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.act(cx, async move |api| {
                                    api.resume_system_updates().await.map(drop)
                                })
                            })),
                        ),
                    ),
            );
        }
        let mut servers = div()
            .flex()
            .flex_col()
            .rounded(px(16.))
            .border_1()
            .border_color(theme.border);
        for (i, server) in data.servers.iter().enumerate() {
            let (status, bad) = server_status(server, &data);
            let distro = server
                .report
                .as_ref()
                .and_then(|r| r.distro.clone())
                .unwrap_or_default();
            let last = server
                .outcome
                .as_ref()
                .or_else(|| server.report.as_ref().and_then(|r| r.result.as_ref()))
                .filter(|o| o.ok)
                .map(|o| format!("Last updated {}", when(o.at * 1000)));
            servers = servers.child(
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
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(server.name.clone()),
                            )
                            .child(hint(
                                [Some(distro), server.witness.then(|| "Witness".to_owned()), last]
                                    .into_iter()
                                    .flatten()
                                    .filter(|t| !t.is_empty())
                                    .collect::<Vec<_>>()
                                    .join(" · "),
                                &theme,
                            )),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .text_size(px(14.))
                            .text_color(if bad { theme.destructive } else { theme.mist })
                            .child(status),
                    ),
            );
        }
        let waiting = data.servers.iter().any(|s| {
            s.report
                .as_ref()
                .and_then(|r| r.pending.as_ref())
                .is_some_and(|p| !p.packages.is_empty() || p.reboot)
        });
        let working = busy(&data) || data.now;
        let mut actions = div().flex().flex_wrap().gap_2();
        if waiting && !working && data.paused.is_none() {
            actions = actions.child(
                button(
                    "update-system-now",
                    "Update now",
                    Variant::Primary,
                    Size::Default,
                    &theme,
                )
                .when(self.pending, |el| el.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.act(cx, async move |api| api.update_system_now().await.map(drop))
                })),
            );
        }
        if !working {
            actions = actions.child(
                button(
                    "check-packages",
                    "Check again",
                    Variant::Ghost,
                    Size::Default,
                    &theme,
                )
                .border_1()
                .border_color(theme.border)
                .when(self.pending, |el| el.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.act(cx, async move |api| api.check_packages().await.map(drop))
                })),
            );
        }
        let schedule = data.schedule;
        let rolling = data.servers.iter().any(|s| {
            s.report
                .as_ref()
                .and_then(|r| r.pending.as_ref())
                .is_some_and(|p| p.rolling)
        });
        let restart_about = if data.cluster {
            "Each server's services move to the others first, one server at a time, so they keep running."
        } else {
            "This server is away for a few minutes while it restarts."
        };
        let more = self.more;
        page.child(servers)
            .child(actions)
            .child(self.setting(
                "auto-updates",
                "Install updates automatically",
                "Servers still check for updates when this is off.",
                schedule.enabled,
                |s| UpdateSchedule {
                    enabled: !s.enabled,
                    ..s
                },
                schedule,
                &theme,
                cx,
            ))
            .when(schedule.enabled, |el| {
                el.child(self.schedule_row(schedule, &theme, cx))
                    .child(self.setting(
                        "restart-for-updates",
                        "Restart when an update needs it",
                        restart_about,
                        schedule.reboot,
                        |s| UpdateSchedule {
                            reboot: !s.reboot,
                            ..s
                        },
                        schedule,
                        &theme,
                        cx,
                    ))
                    .child(
                        div()
                            .id("update-more")
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.mist)
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.foreground))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.more = !this.more;
                                cx.notify();
                            }))
                            .child("More options")
                            .child(
                                icon(if more {
                                    "chevron-down"
                                } else {
                                    "chevron-right"
                                })
                                .size(px(12.))
                                .text_color(theme.mist),
                            ),
                    )
            })
            .when(schedule.enabled && more, |el| {
                el.child(self.wait(schedule, &theme, cx))
                    .when(rolling, |el| {
                        el.child(self.rolling_wait(schedule, &theme, cx))
                    })
                    .child(self.setting(
                        "security-only",
                        "Only security updates",
                        "Other updates wait for you. Not on Arch Linux or Tumbleweed.",
                        schedule.security_only,
                        |s| UpdateSchedule {
                            security_only: !s.security_only,
                            ..s
                        },
                        schedule,
                        &theme,
                        cx,
                    ))
                    .child(self.setting(
                        "security-daily",
                        "Security updates every day",
                        "Security fixes also install on the other days.",
                        schedule.security_daily,
                        |s| UpdateSchedule {
                            security_daily: !s.security_daily,
                            ..s
                        },
                        schedule,
                        &theme,
                        cx,
                    ))
            })
    }
}
