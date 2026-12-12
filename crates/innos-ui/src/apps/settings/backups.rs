use std::collections::HashMap;

use api::{ApiError, Backup};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
    data::{self, Query},
    dialog,
    errors::error_text,
    format::{bytes, local_hour, when},
    jobs::{job_problem, working},
    parts::{problem, tabular},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, Variant, button, icon_button, switch},
};

fn kind(kind: &str) -> &'static str {
    match kind {
        "daily" => "Daily",
        "manual" => "Made by you",
        "before_update" => "Before an update",
        "before_restore" => "Before a restore",
        _ => "",
    }
}

fn phrase(ms: i64) -> String {
    let text = when(ms);
    match text
        .strip_prefix("Today")
        .or_else(|| text.strip_prefix("Yesterday"))
    {
        Some(_) => {
            let mut chars = text.chars();
            chars
                .next()
                .map(|c| c.to_lowercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        }
        None => format!("on {text}"),
    }
}

fn hint(text: impl Into<SharedString>, theme: &Theme) -> impl IntoElement {
    div()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(text.into())
}

pub struct AppBackups {
    name: SharedString,
    title: SharedString,
    pub installed: bool,
    heading: bool,
    backups: Entity<Query<data::Backups>>,
    jobs: Entity<Query<data::Jobs>>,
    schedule: Entity<Query<data::Schedule>>,
    servers: Entity<Query<data::Servers>>,
    pending: bool,
    problem: Option<SharedString>,
}

impl AppBackups {
    pub fn new(
        name: impl Into<SharedString>,
        title: impl Into<SharedString>,
        installed: bool,
        heading: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            installed,
            heading,
            backups: data::watch::<data::Backups, _>(cx),
            jobs: data::watch::<data::Jobs, _>(cx),
            schedule: data::watch::<data::Schedule, _>(cx),
            servers: data::watch::<data::Servers, _>(cx),
            pending: false,
            problem: None,
        }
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
                data::refresh::<data::Jobs>(cx);
                data::refresh::<data::Backups>(cx);
                data::refresh::<data::Apps>(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn back_up(&mut self, cx: &mut Context<Self>) {
        let name = self.name.to_string();
        self.run(cx, async move |api| api.back_up(&name).await.map(drop));
    }

    fn ask_restore(&mut self, backup: Backup, cx: &mut Context<Self>) {
        let at = phrase(backup.created_at);
        let version = backup
            .version
            .as_ref()
            .map(|v| format!(", on version {v}"))
            .unwrap_or_default();
        let title = self.title.clone();
        let description = if self.installed {
            format!(
                "Its data and settings go back to how they were {at}{version}. Anything changed since then is replaced. How it is now is saved as a backup first, so you can undo this."
            )
        } else {
            format!(
                "This installs {title} again, with its data and settings as they were {at}{version}."
            )
        };
        let this = cx.entity().downgrade();
        dialog::ask(
            format!("Restore {title}?"),
            description,
            "Restore",
            Variant::Primary,
            move |_, cx| {
                let backup = backup.clone();
                let _ = this.update(cx, |this, cx| {
                    this.run(cx, async move |api| api.restore(&backup).await.map(drop))
                });
            },
            cx,
        );
    }

    fn ask_delete(&mut self, backup: Backup, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        dialog::confirm(
            "Delete this backup?",
            format!(
                "The backup made {} is deleted for good.",
                phrase(backup.created_at)
            ),
            "Delete",
            move |_, cx| {
                let backup = backup.clone();
                let _ = this.update(cx, |this, cx| {
                    this.run(cx, async move |api| api.delete_backup(&backup).await)
                });
            },
            cx,
        );
    }
}

impl Render for AppBackups {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let loaded = self.backups.read(cx).data.is_some();
        let mine: Vec<Backup> = self
            .backups
            .read(cx)
            .data
            .iter()
            .flatten()
            .filter(|b| *b.app == *self.name)
            .cloned()
            .collect();
        let job = self
            .jobs
            .read(cx)
            .data
            .iter()
            .flatten()
            .find(|j| *j.name == *self.name)
            .cloned();
        let busy = job.as_ref().is_some_and(|j| !j.done);
        let failed = job
            .as_ref()
            .filter(|j| {
                j.done && j.error.is_some() && (j.action == "backup" || j.action == "restore")
            })
            .cloned();
        let clustered = self
            .servers
            .read(cx)
            .data
            .as_ref()
            .is_some_and(|s| s.len() > 1);
        let schedule = self.schedule.read(cx).data;
        let pending = self.pending || busy;
        let backing_up = busy && job.as_ref().is_some_and(|j| j.action == "backup");

        let heading = if self.heading {
            div()
                .flex_1()
                .text_size(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .child("Backups")
        } else {
            div()
                .flex_1()
                .flex()
                .items_baseline()
                .gap_2()
                .font_weight(FontWeight::SEMIBOLD)
                .child(self.title.clone())
                .when(!self.installed, |el| {
                    el.child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(theme.mist)
                            .child("Not installed"),
                    )
                })
        };
        let mut top = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(heading);
        if self.installed {
            let label: AnyElement = if backing_up {
                working(job.as_ref(), theme.foreground)
            } else {
                "Back up now".into_any_element()
            };
            top = top.child(
                button(
                    SharedString::from(format!("backup-{}", self.name)),
                    "",
                    Variant::Outline,
                    Size::Default,
                    &theme,
                )
                .disabled(pending)
                .child(label)
                .when(!pending, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.back_up(cx)))
                }),
            );
        }
        let mut section = div().flex().flex_col().gap_3().child(top);
        if !mine.is_empty() {
            let mut list = div()
                .flex()
                .flex_col()
                .rounded_2xl()
                .border_1()
                .border_color(theme.foreground.alpha(0.1));
            for (i, backup) in mine.into_iter().enumerate() {
                let mut details = div()
                    .flex()
                    .flex_wrap()
                    .gap_x_3()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child(kind(&backup.kind));
                if let Some(version) = &backup.version {
                    details = details.child(format!("Version {version}"));
                }
                details = details.child(
                    div()
                        .font_features(tabular())
                        .child(bytes(backup.size as f64)),
                );
                if clustered && !backup.servers.is_empty() {
                    details = details.child(format!(
                        "On {}",
                        backup
                            .servers
                            .iter()
                            .map(|s| s.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                let restore = backup.clone();
                let remove = backup.clone();
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .py_3()
                        .when(i > 0, |el| {
                            el.border_t_1().border_color(theme.foreground.alpha(0.1))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(when(backup.created_at)),
                                )
                                .child(details),
                        )
                        .child(
                            button(
                                SharedString::from(format!("restore-{}-{}", self.name, backup.id)),
                                "Restore",
                                Variant::Outline,
                                Size::Small,
                                &theme,
                            )
                            .disabled(pending)
                            .when(!pending, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.ask_restore(restore.clone(), cx)
                                }))
                            }),
                        )
                        .child(
                            icon_button(
                                SharedString::from(format!("delete-{}-{}", self.name, backup.id)),
                                "trash",
                                &theme,
                            )
                            .disabled(pending)
                            .when(!pending, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.ask_delete(remove.clone(), cx)
                                }))
                            }),
                        ),
                );
            }
            section = section.child(list);
        } else if loaded {
            let daily = schedule
                .filter(|s| s.enabled)
                .map(|s| {
                    format!(
                        " {} is backed up every day at {}.",
                        self.title,
                        local_hour(s.hour).0
                    )
                })
                .unwrap_or_default();
            section = section.child(
                div()
                    .text_color(theme.mist)
                    .child(format!("No backups yet.{daily}")),
            );
        }
        section
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .children(
                failed
                    .filter(|_| !pending)
                    .map(|job| job_problem(&job, &theme)),
            )
    }
}

const COPIES: [(&str, &str); 3] = [
    ("1", "This server only"),
    ("2", "2 servers"),
    ("0", "Every server"),
];

pub struct Backups {
    apps: Entity<Query<data::Apps>>,
    backups: Entity<Query<data::Backups>>,
    schedule: Entity<Query<data::Schedule>>,
    copies: Entity<Query<data::Copies>>,
    servers: Entity<Query<data::Servers>>,
    sections: HashMap<String, Entity<AppBackups>>,
    menu: Option<&'static str>,
    pending: bool,
    problem: Option<SharedString>,
}

impl Backups {
    pub fn new(cx: &mut Context<Self>) -> Self {
        data::refresh::<data::Backups>(cx);
        data::refresh::<data::Schedule>(cx);
        Self {
            apps: data::watch::<data::Apps, _>(cx),
            backups: data::watch::<data::Backups, _>(cx),
            schedule: data::watch::<data::Schedule, _>(cx),
            copies: data::watch::<data::Copies, _>(cx),
            servers: data::watch::<data::Servers, _>(cx),
            sections: HashMap::new(),
            menu: None,
            pending: false,
            problem: None,
        }
    }

    fn save(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api) -> Result<(), ApiError> + 'static,
        after: fn(&mut gpui::App),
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
                after(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_schedule(&mut self, next: api::Schedule, cx: &mut Context<Self>) {
        data::set::<data::Schedule>(
            api::Schedule {
                chosen: true,
                ..next
            },
            cx,
        );
        self.save(
            cx,
            async move |api| api.set_schedule(next).await.map(drop),
            data::refresh::<data::Schedule>,
        );
    }

    fn set_copies(&mut self, copies: u32, cx: &mut Context<Self>) {
        data::set::<data::Copies>(api::Copies { copies }, cx);
        self.save(
            cx,
            async move |api| api.set_backup_copies(copies).await.map(drop),
            data::refresh::<data::Copies>,
        );
    }

    fn toggle_menu(&mut self, menu: &'static str, open: bool, cx: &mut Context<Self>) {
        self.menu = if open {
            Some(menu)
        } else if self.menu == Some(menu) {
            None
        } else {
            self.menu
        };
        cx.notify();
    }

    fn schedule_settings(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let schedule = self.schedule.read(cx).data?;
        let mut hours: Vec<(u32, String, u32)> = (0..24)
            .map(|h| {
                let (label, order) = local_hour(h);
                (h, label, order)
            })
            .collect();
        hours.sort_by_key(|(_, _, order)| *order);
        let mut select = Select::new(
            "backup-hour",
            hours
                .into_iter()
                .map(|(h, label, _)| (SharedString::from(h.to_string()), SharedString::from(label)))
                .collect(),
            schedule.hour.to_string(),
        );
        select.open = self.menu == Some("hour");
        select.disabled = !schedule.enabled;
        let this = cx.entity().downgrade();
        let pick = this.clone();
        let toggle = this.clone();
        let pending = self.pending;
        Some(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(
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
                                .child(div().font_weight(FontWeight::SEMIBOLD).child("Back up apps every day"))
                                .child(hint("Each app pauses for a moment while its data is copied, then carries on where it left off. A quiet time is still best.", theme)),
                        )
                        .child(switch("daily-backups", schedule.enabled, pending, theme).mt_1().when(!pending, |el| {
                            el.on_click(move |_, _, cx| {
                                let _ = toggle.update(cx, |this, cx| this.set_schedule(api::Schedule { enabled: !schedule.enabled, ..schedule }, cx));
                            })
                        })),
                )
                .child(div().when(!schedule.enabled, |el| el.opacity(0.5)).child(select.render(
                    theme,
                    move |open, _, cx| {
                        let _ = this.update(cx, |this, cx| this.toggle_menu("hour", open, cx));
                    },
                    move |value, _, cx| {
                        let hour = value.parse().unwrap_or(schedule.hour);
                        let _ = pick.update(cx, |this, cx| this.set_schedule(api::Schedule { hour, ..schedule }, cx));
                    },
                )))
                .into_any_element(),
        )
    }

    fn copies_settings(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let copies = self.copies.read(cx).data.as_ref()?.copies;
        let value = if COPIES.iter().any(|(v, _)| *v == copies.to_string()) {
            copies.to_string()
        } else {
            "2".into()
        };
        let mut select = Select::new(
            "backup-copies",
            COPIES
                .iter()
                .map(|(v, l)| (SharedString::from(*v), SharedString::from(*l)))
                .collect(),
            value,
        );
        select.open = self.menu == Some("copies");
        select.width = 192.;
        let this = cx.entity().downgrade();
        let pick = this.clone();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Keep copies on"))
                        .child(hint("Copies on other servers mean an app can be brought back if its server dies. Only the parts that changed are sent, so copies stay quick.", theme)),
                )
                .child(select.render(
                    theme,
                    move |open, _, cx| {
                        let _ = this.update(cx, |this, cx| this.toggle_menu("copies", open, cx));
                    },
                    move |value, _, cx| {
                        let copies = value.parse().unwrap_or(2);
                        let _ = pick.update(cx, |this, cx| this.set_copies(copies, cx));
                    },
                ))
                .into_any_element(),
        )
    }
}

impl Render for Backups {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let clustered = self
            .servers
            .read(cx)
            .data
            .as_ref()
            .is_some_and(|s| s.len() > 1);
        let copies = if clustered {
            self.copies.read(cx).data.as_ref().map(|c| c.copies)
        } else {
            None
        };
        let mut installed: Vec<String> = Vec::new();
        for app in self.apps.read(cx).data.iter().flatten() {
            if !installed.contains(&app.name) {
                installed.push(app.name.clone());
            }
        }
        let mut gone: Vec<String> = Vec::new();
        for backup in self.backups.read(cx).data.iter().flatten() {
            if !installed.contains(&backup.app) && !gone.contains(&backup.app) {
                gone.push(backup.app.clone());
            }
        }
        let backups_error = self.backups.read(cx).error.as_ref().map(error_text);
        let where_ = match (clustered, copies) {
            (false, _) | (true, Some(1)) => "on the server running each app",
            (true, Some(0)) => "on every server",
            _ => "on the server running each app and one other",
        };
        let fragile = if clustered && copies != Some(1) {
            ""
        } else {
            " They don't help if that server's disk fails."
        };
        let mut page = div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.schedule_settings(&theme, cx));
        if clustered {
            page = page.children(self.copies_settings(&theme, cx));
        }
        page = page
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(div().text_color(theme.mist).child(format!("Backups are kept {where_}: the last 7 daily ones, 5 you make, and 3 from before updates.{fragile}")))
            .children(backups_error.map(|p| problem(p, &theme)));
        for name in installed.iter().chain(gone.iter()) {
            let is_installed = installed.contains(name);
            let section = self
                .sections
                .entry(name.clone())
                .or_insert_with(|| {
                    cx.new(|cx| {
                        AppBackups::new(name.clone(), name.clone(), is_installed, false, cx)
                    })
                })
                .clone();
            if section.read(cx).installed != is_installed {
                section.update(cx, |s, _| s.installed = is_installed);
            }
            page = page.child(section);
        }
        page
    }
}
