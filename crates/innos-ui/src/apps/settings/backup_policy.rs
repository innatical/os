use api::{ApiError, BackupKeep, BackupPolicy};
use gpui::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};

use super::kit::{card, item, pills};
use crate::{
    data::{self, Query},
    dialog,
    errors::error_text,
    format::{day_shift, local_hour, rotate_days},
    parts::{day_picker, problem, section},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::switch,
};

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

pub fn keep_row(
    id: &'static str,
    label: &'static str,
    value: u16,
    options: &'static [(u16, &'static str)],
    theme: &Theme,
    pick: impl Fn(u16, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    item(label, None, pills(id, value, options, theme, pick), theme)
}

pub fn valid(policy: &BackupPolicy) -> bool {
    let keep = policy.keep;
    policy.days & 0x7f != 0 && keep.hourly + keep.daily + keep.weekly + keep.monthly > 0
}

fn fewer(now: &BackupPolicy, next: &BackupPolicy) -> bool {
    let kept = |p: &BackupPolicy| {
        let counts = |k: BackupKeep| [k.hourly, k.daily, k.weekly, k.monthly];
        let rewinds = [p.rewind_days, p.offsite_rewind_days].map(u16::from);
        [counts(p.keep).as_slice(), &counts(p.offsite_keep), &rewinds].concat()
    };
    kept(now).iter().zip(kept(next)).any(|(now, next)| next < *now)
}

pub fn save_checked<T: 'static>(
    policy: BackupPolicy,
    cx: &mut Context<T>,
    start: impl Fn(&mut T, &mut Context<T>) + 'static,
    done: impl Fn(&mut T, Option<SharedString>) + Clone + 'static,
) {
    let this = cx.entity().downgrade();
    let save = move |cx: &mut App| {
        let done = done.clone();
        let _ = this.update(cx, |this, cx| {
            start(this, cx);
            save_policy(policy, cx, done);
        });
    };
    let now = data::query_ref::<data::BackupPolicies>(cx).map(|found| found.policy);
    if now.is_some_and(|now| fewer(&now, &policy)) {
        dialog::confirm(
            "Keep fewer backups?",
            "Older backups past the new limit are deleted for good.",
            "Keep fewer",
            move |_, cx| save(cx),
            cx,
        );
    } else {
        cx.defer(save);
    }
}

fn save_policy<T: 'static>(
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
        self.problem = None;
        cx.notify();
        save_checked(
            policy,
            cx,
            |this, _| this.pending = true,
            |this, problem| {
                this.pending = false;
                this.problem = problem;
            },
        );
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
        let entity = cx.entity().downgrade();
        let chips = day_picker("backup-days", local, !off, theme, move |picked, _, cx| {
            let days = rotate_days(picked, 7 - shift);
            let _ = entity.update(cx, |this, cx| this.set(BackupPolicy { days, ..policy }, cx));
        });
        item("Days", None, chips, theme)
    }

    fn timing(&self, policy: BackupPolicy, theme: &Theme, cx: &mut Context<Self>) -> [AnyElement; 3] {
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
        [
            item(
                "How often",
                None,
                every.render(
                    theme,
                    move |open, _, cx| {
                        let _ = a.update(cx, |this, cx| this.toggle("every", open, cx));
                    },
                    move |value, _, cx| {
                        let every_hours = value.parse().unwrap_or(policy.every_hours);
                        let _ = b.update(cx, |this, cx| {
                            this.menu = None;
                            let hours = match every_hours < 24 && policy.every_hours >= 24 {
                                true => 24,
                                false => policy.hours,
                            };
                            this.set(BackupPolicy { every_hours, hours, ..policy }, cx);
                        });
                    },
                ),
                theme,
            ),
            item(
                "Start time",
                None,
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
            ),
            item("Can start for", None, window, theme),
        ]
    }

    fn keep(&self, policy: BackupPolicy, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let entity = cx.entity().downgrade();
        let pick = move |change: fn(BackupKeep, u16) -> BackupKeep| {
            let entity = entity.clone();
            move |value: u16, _: &mut Window, cx: &mut App| {
                let keep = change(policy.keep, value);
                let _ = entity.update(cx, |this, cx| this.set(BackupPolicy { keep, ..policy }, cx));
            }
        };
        let keep = policy.keep;
        vec![
            keep_row("keep-hourly", "Hourly", keep.hourly, &HOURLY, theme, pick(|k, hourly| BackupKeep { hourly, ..k })),
            keep_row("keep-daily", "Daily", keep.daily, &DAILY, theme, pick(|k, daily| BackupKeep { daily, ..k })),
            keep_row("keep-weekly", "Weekly", keep.weekly, &WEEKLY, theme, pick(|k, weekly| BackupKeep { weekly, ..k })),
            keep_row("keep-monthly", "Monthly", keep.monthly, &MONTHLY, theme, pick(|k, monthly| BackupKeep { monthly, ..k })),
        ]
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
        let automatic = switch("backup-enabled", policy.enabled, pending, &theme).when(!pending, |el| {
            el.on_click(cx.listener(move |this, _, _, cx| {
                let enabled = !policy.enabled;
                this.set(BackupPolicy { enabled, ..policy }, cx)
            }))
        });
        let mut when = vec![item("Automatic backups", None, automatic, &theme)];
        if policy.enabled {
            when.extend(self.timing(policy, &theme, cx));
            when.push(self.days(policy, &theme, cx));
        }
        let mut keep = self.keep(policy, &theme, cx);
        keep.push(item("Rewind databases up to", None, rewind, &theme));
        div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .children(error.map(|e| problem(e, &theme)))
            .child(section("Schedule", None, card(when, &theme)))
            .child(section("How many to keep", None, card(keep, &theme)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_keeping_less_asks_first() {
        let keep = BackupKeep { hourly: 24, daily: 7, weekly: 4, monthly: 3 };
        let now = BackupPolicy {
            enabled: true,
            every_hours: 24,
            days: 0x7f,
            start: 3,
            hours: 3,
            keep,
            rewind_days: 7,
            offsite: true,
            offsite_keep: keep,
            offsite_rewind_days: 7,
        };
        assert!(!fewer(&now, &now));
        assert!(!fewer(&now, &BackupPolicy { start: 1, rewind_days: 14, ..now }));
        assert!(fewer(&now, &BackupPolicy { rewind_days: 3, ..now }));
        assert!(fewer(&now, &BackupPolicy { keep: BackupKeep { daily: 30, weekly: 0, ..keep }, ..now }));
        assert!(fewer(&now, &BackupPolicy { offsite_keep: BackupKeep { monthly: 0, ..keep }, ..now }));
    }
}
