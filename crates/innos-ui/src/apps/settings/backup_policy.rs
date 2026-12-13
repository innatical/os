use api::{ApiError, BackupKeep, BackupPolicy};
use gpui::{
    AnyElement, App, Context, ElementId, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use crate::{
    data::{self, Query},
    errors::error_text,
    format::{day_shift, local_hour, rotate_days},
    parts::{pills, problem, section},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::switch,
};

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const EVERY: [(u16, &str); 7] = [
    (1, "Every hour"),
    (2, "Every 2 hours"),
    (4, "Every 4 hours"),
    (6, "Every 6 hours"),
    (12, "Every 12 hours"),
    (24, "Every day"),
    (168, "Every week"),
];
const WINDOWS: [(u8, &str); 5] = [
    (1, "1 hour"),
    (3, "3 hours"),
    (6, "6 hours"),
    (12, "12 hours"),
    (24, "Any time"),
];
const REWIND: [(u8, &str); 5] = [
    (1, "1 day"),
    (3, "3 days"),
    (7, "1 week"),
    (14, "2 weeks"),
    (35, "5 weeks"),
];
const HOURLY: [(u16, &str); 4] = [(0, "None"), (6, "6"), (24, "24"), (48, "48")];
const DAILY: [(u16, &str); 4] = [(0, "None"), (7, "7"), (14, "14"), (30, "30")];
const WEEKLY: [(u16, &str); 4] = [(0, "None"), (4, "4"), (8, "8"), (12, "12")];
const MONTHLY: [(u16, &str); 4] = [(0, "None"), (3, "3"), (6, "6"), (12, "12")];

pub fn hint(text: impl Into<SharedString>, theme: &Theme) -> impl IntoElement {
    div()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(text.into())
}

pub fn row(
    title: &'static str,
    about: impl Into<SharedString>,
    control: impl IntoElement,
    theme: &Theme,
) -> gpui::Div {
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
        .child(div().flex_none().mt_1().child(control))
}

pub fn stacked(
    title: &'static str,
    about: impl Into<SharedString>,
    control: impl IntoElement,
    theme: &Theme,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
        .child(hint(about, theme))
        .child(div().flex().mt_2().child(control))
}

pub fn keep_row(
    id: &'static str,
    label: &'static str,
    value: u16,
    options: &'static [(u16, &'static str)],
    theme: &Theme,
    pick: impl Fn(u16, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_4()
        .child(
            div()
                .w(px(88.))
                .text_size(px(14.))
                .text_color(theme.mist)
                .child(label),
        )
        .child(pills(id, value, options, theme, pick))
}

pub fn valid(policy: &BackupPolicy) -> bool {
    let keep = policy.keep;
    policy.days & 0x7f != 0 && keep.hourly + keep.daily + keep.weekly + keep.monthly > 0
}

pub fn save_policy<T: 'static>(
    policy: BackupPolicy,
    cx: &mut Context<T>,
    done: impl Fn(&mut T, Option<SharedString>) + 'static,
) {
    let api = cx.global::<Session>().api.clone();
    if let Some(mut current) = data::query_ref::<data::BackupPolicies>(cx) {
        current.policy = policy;
        data::set::<data::BackupPolicies>(current, cx);
    }
    cx.spawn(async move |this, cx| {
        let result: Result<_, ApiError> = api.set_backup_policy(policy).await;
        let _ = this.update(cx, |this, cx| {
            done(this, result.err().map(|e| error_text(&e).into()));
            data::refresh::<data::BackupPolicies>(cx);
            cx.notify();
        });
    })
    .detach();
}

pub struct PolicyEditor {
    policies: Entity<Query<data::BackupPolicies>>,
    menu: Option<&'static str>,
    pending: bool,
    problem: Option<SharedString>,
}

impl PolicyEditor {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            policies: data::watch::<data::BackupPolicies, _>(cx),
            menu: None,
            pending: false,
            problem: None,
        }
    }

    fn set(&mut self, policy: BackupPolicy, cx: &mut Context<Self>) {
        if !valid(&policy) {
            self.problem = Some("Pick at least one day, and keep at least one backup.".into());
            cx.notify();
            return;
        }
        self.pending = true;
        self.problem = None;
        cx.notify();
        save_policy(policy, cx, |this, problem| {
            this.pending = false;
            this.problem = problem;
        });
    }

    fn toggle(&mut self, menu: &'static str, open: bool, cx: &mut Context<Self>) {
        self.menu = if open {
            Some(menu)
        } else if self.menu == Some(menu) {
            None
        } else {
            self.menu
        };
        cx.notify();
    }

    fn days(&self, policy: BackupPolicy, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let shift = day_shift(policy.start);
        let local = rotate_days(policy.days, shift);
        let off = self.pending || !policy.enabled;
        let mut chips = div()
            .flex()
            .flex_wrap()
            .gap(px(2.))
            .p(px(2.))
            .rounded_full()
            .bg(theme.foreground.alpha(0.05));
        for (i, name) in DAYS.iter().enumerate() {
            let on = local & (1 << i) != 0;
            let foreground = theme.foreground;
            chips = chips.child(
                div()
                    .id(ElementId::Name(format!("backup-day-{i}").into()))
                    .px_3()
                    .py_1()
                    .rounded_full()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .when(on, |el| {
                        el.bg(theme.background)
                            .text_color(theme.foreground)
                            .shadow_sm()
                    })
                    .when(!on, |el| el.text_color(theme.mist))
                    .when(!off, |el| {
                        el.cursor_pointer()
                            .when(!on, |el| el.hover(move |s| s.text_color(foreground)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let days = rotate_days(local ^ (1 << i), 7 - shift);
                                this.set(BackupPolicy { days, ..policy }, cx);
                            }))
                    })
                    .child(*name),
            );
        }
        stacked(
            "Days",
            "Backups only start on the days you pick.",
            chips,
            theme,
        )
        .into_any_element()
    }

    fn timing(&self, policy: BackupPolicy, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut every = Select::new(
            "backup-every",
            EVERY
                .iter()
                .map(|(v, l)| (SharedString::from(v.to_string()), SharedString::from(*l)))
                .collect(),
            policy.every_hours.to_string(),
        );
        every.open = self.menu == Some("every");
        every.disabled = !policy.enabled || self.pending;
        every.width = 192.;
        let mut hours: Vec<(u32, String, u32)> = (0..24)
            .map(|h| {
                let (label, order) = local_hour(h);
                (h, label, order)
            })
            .collect();
        hours.sort_by_key(|(_, _, order)| *order);
        let mut start = Select::new(
            "backup-start",
            hours
                .into_iter()
                .map(|(h, label, _)| (SharedString::from(h.to_string()), SharedString::from(label)))
                .collect(),
            policy.start.to_string(),
        );
        start.open = self.menu == Some("start");
        start.disabled = !policy.enabled || self.pending || policy.hours >= 24;
        let entity = cx.entity().downgrade();
        let (a, b, c, d, e) = (
            entity.clone(),
            entity.clone(),
            entity.clone(),
            entity.clone(),
            entity,
        );
        let window = pills(
            "backup-window",
            policy.hours,
            &WINDOWS,
            theme,
            move |hours, _, cx| {
                let _ = e.update(cx, |this, cx| {
                    this.set(BackupPolicy { hours, ..policy }, cx)
                });
            },
        );
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(row(
                "How often",
                "Each app pauses for a moment while its data is copied, then carries on where it left off.",
                every.render(
                    theme,
                    move |open, _, cx| {
                        let _ = a.update(cx, |this, cx| this.toggle("every", open, cx));
                    },
                    move |value, _, cx| {
                        let every_hours = value.parse().unwrap_or(policy.every_hours);
                        let _ = b.update(cx, |this, cx| {
                            this.menu = None;
                            this.set(BackupPolicy { every_hours, ..policy }, cx);
                        });
                    },
                ),
                theme,
            ))
            .child(row(
                "Start time",
                "Backups start in the window from this time. A quiet time is best.",
                start.render(
                    theme,
                    move |open, _, cx| {
                        let _ = c.update(cx, |this, cx| this.toggle("start", open, cx));
                    },
                    move |value, _, cx| {
                        let hour: u8 = value.parse().unwrap_or(policy.start);
                        let local = rotate_days(policy.days, day_shift(policy.start));
                        let days = rotate_days(local, 7 - day_shift(hour));
                        let _ = d.update(cx, |this, cx| {
                            this.menu = None;
                            this.set(
                                BackupPolicy {
                                    start: hour,
                                    days,
                                    ..policy
                                },
                                cx,
                            );
                        });
                    },
                ),
                theme,
            ))
            .child(stacked(
                "Window",
                "How long after the start time a backup may begin.",
                window,
                theme,
            ))
            .into_any_element()
    }

    fn keep(&self, policy: BackupPolicy, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity().downgrade();
        let pick = move |change: fn(BackupKeep, u16) -> BackupKeep| {
            let entity = entity.clone();
            move |value: u16, _: &mut Window, cx: &mut App| {
                let keep = change(policy.keep, value);
                let _ = entity.update(cx, |this, cx| this.set(BackupPolicy { keep, ..policy }, cx));
            }
        };
        let keep = policy.keep;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Keep"))
            .child(hint(
                "The newest backup of each hour, day, week and month is kept, up to these counts.",
                theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .mt_2()
                    .child(keep_row(
                        "keep-hourly",
                        "Hourly",
                        keep.hourly,
                        &HOURLY,
                        theme,
                        pick(|k, hourly| BackupKeep { hourly, ..k }),
                    ))
                    .child(keep_row(
                        "keep-daily",
                        "Daily",
                        keep.daily,
                        &DAILY,
                        theme,
                        pick(|k, daily| BackupKeep { daily, ..k }),
                    ))
                    .child(keep_row(
                        "keep-weekly",
                        "Weekly",
                        keep.weekly,
                        &WEEKLY,
                        theme,
                        pick(|k, weekly| BackupKeep { weekly, ..k }),
                    ))
                    .child(keep_row(
                        "keep-monthly",
                        "Monthly",
                        keep.monthly,
                        &MONTHLY,
                        theme,
                        pick(|k, monthly| BackupKeep { monthly, ..k }),
                    )),
            )
            .into_any_element()
    }
}

impl Render for PolicyEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let query = self.policies.read(cx);
        let error = query.error.as_ref().map(error_text);
        let Some(policy) = query.data.as_ref().map(|p| p.policy) else {
            return div().children(error.map(|e| problem(e, &theme)));
        };
        let pending = self.pending;
        let rewind = {
            let entity = cx.entity().downgrade();
            pills(
                "backup-rewind",
                policy.rewind_days,
                &REWIND,
                &theme,
                move |rewind_days, _, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.set(
                            BackupPolicy {
                                rewind_days,
                                ..policy
                            },
                            cx,
                        )
                    });
                },
            )
        };
        let body = div()
            .flex()
            .flex_col()
            .gap_6()
            .child(row(
                "Back up apps automatically",
                "Every app is backed up on this schedule. Only the parts that changed are stored again.",
                switch("backup-enabled", policy.enabled, pending, &theme).when(!pending, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.set(
                            BackupPolicy {
                                enabled: !policy.enabled,
                                ..policy
                            },
                            cx,
                        )
                    }))
                }),
                &theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .when(!policy.enabled, |el| el.opacity(0.5))
                    .child(self.timing(policy, &theme, cx))
                    .child(self.days(policy, &theme, cx))
                    .child(self.keep(policy, &theme, cx))
                    .child(stacked(
                        "Rewind window",
                        "Databases keep every change for this long, so you can go back to any second.",
                        rewind,
                        &theme,
                    )),
            )
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .children(error.map(|e| problem(e, &theme)));
        div().child(section("Schedule", None, body))
    }
}
