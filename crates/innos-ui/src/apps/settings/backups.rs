use std::collections::HashMap;

use api::{ApiError, Backup};
use gpui::{
    AnyElement, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::{
    backup_policy::PolicyEditor,
    kit::{action, card, item, line, named, nothing, quiet},
    offsite::Bucket,
};
use crate::{
    data::{self, Query},
    confirm, dialog,
    errors::error_text,
    format::{bytes, when},
    jobs::{job_problem, working},
    parts::{problem, section, tabular},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Disable, Variant, icon, icon_button},
};

fn kind(kind: &str) -> &'static str {
    match kind {
        "daily" => "Scheduled",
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

pub struct AppBackups {
    name: SharedString,
    title: SharedString,
    pub installed: bool,
    heading: bool,
    backups: Entity<Query<data::Backups>>,
    jobs: Entity<Query<data::Jobs>>,
    open: bool,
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
            open: false,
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
        confirm::typed(
            "Delete this backup?",
            format!(
                "The backup of {} made {} is deleted for good.",
                self.title,
                phrase(backup.created_at)
            ),
            self.title.clone(),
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

    fn backup(&self, backup: &Backup, clustered: bool, pending: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut about = vec![kind(&backup.kind).to_owned()];
        about.extend(backup.version.as_ref().map(|version| format!("version {version}")));
        if clustered && !backup.servers.is_empty() {
            let names: Vec<_> = backup.servers.iter().map(|s| s.name.as_str()).collect();
            about.push(format!("on {}", names.join(", ")));
        }
        about.retain(|text| !text.is_empty());
        let (again, gone) = (backup.clone(), backup.clone());
        let restore = action(SharedString::from(format!("restore-{}-{}", self.name, backup.id)), "Restore", theme)
            .disabled(pending)
            .when(!pending, |el| el.on_click(cx.listener(move |this, _, _, cx| this.ask_restore(again.clone(), cx))));
        let delete = icon_button(SharedString::from(format!("delete-{}-{}", self.name, backup.id)), "trash", theme)
            .disabled(pending)
            .when(!pending, |el| el.on_click(cx.listener(move |this, _, _, cx| this.ask_delete(gone.clone(), cx))));
        line()
            .gap_x_3()
            .child(named(when(backup.created_at), Some(about.join(", ").into()), theme))
            .child(quiet(bytes(backup.size as f64), theme).font_features(tabular()))
            .child(div().flex().items_center().gap_1().child(restore).child(delete))
            .into_any_element()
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
            .filter(|b| *b.service == *self.name)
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
        let pending = self.pending || busy;
        let backing_up = busy && job.as_ref().is_some_and(|j| j.action == "backup");
        let back_up = self.installed.then(|| {
            let label: AnyElement = if backing_up {
                working(job.as_ref(), theme.foreground)
            } else {
                "Back up".into_any_element()
            };
            action(SharedString::from(format!("backup-{}", self.name)), "", &theme)
                .disabled(pending)
                .child(label)
                .when(!pending, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.back_up(cx);
                    }))
                })
        });
        let rows: Vec<AnyElement> = if self.heading || self.open {
            mine.iter().map(|backup| self.backup(backup, clustered, pending, &theme, cx)).collect()
        } else {
            Vec::new()
        };
        let problems = div()
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .children(failed.filter(|_| !pending).map(|job| job_problem(&job, &theme)));
        if self.heading {
            let empty = mine.is_empty() && loaded;
            return div()
                .flex()
                .flex_col()
                .gap_3()
                .child(section(
                    "Backups",
                    back_up.map(IntoElement::into_any_element),
                    div()
                        .when(empty, |el| el.child(nothing("clock-rotate-left", "No backups yet", &theme)))
                        .when(!empty, |el| el.child(card(rows, &theme))),
                ))
                .child(problems);
        }
        let newest = mine.iter().max_by_key(|b| b.created_at);
        let about = match newest {
            Some(newest) => when(newest.created_at),
            None if loaded => "No backups yet".to_owned(),
            None => String::new(),
        };
        let about = if self.installed { about } else { format!("{about}, not installed") };
        let total: u64 = mine.iter().map(|b| b.size).sum();
        let many = !mine.is_empty();
        let row = line()
            .id(SharedString::from(format!("backups-{}", self.name)))
            .when(many, |el| {
                el.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                    this.open = !this.open;
                    cx.notify();
                }))
            })
            .child(named(self.title.clone(), Some(about.into()), &theme))
            .child(recent(&mine, &theme))
            .child(quiet(if many { bytes(total as f64) } else { String::new() }, &theme).w(px(72.)).text_right().font_features(tabular()))
            .child(
                div().flex().flex_none().items_center().gap_3().children(back_up).child(
                    icon(if self.open { "chevron-down" } else { "chevron-right" })
                        .size(px(13.))
                        .flex_none()
                        .text_color(theme.mist)
                        .when(!many, |el| el.opacity(0.)),
                ),
            );
        div()
            .child(row)
            .when(self.open && many, |el| el.child(div().px_4().pb_4().child(card(rows, &theme))))
            .child(problems.px_4())
    }
}

const DAYS: i64 = 14;

/// A mark for each of the last two weeks' days, lit when there's a backup from it.
fn recent(backups: &[Backup], theme: &Theme) -> gpui::Div {
    let zone = jiff::tz::TimeZone::system();
    let today = jiff::Timestamp::now().to_zoned(zone.clone()).date();
    let made: Vec<jiff::civil::Date> = backups
        .iter()
        .filter_map(|b| jiff::Timestamp::from_millisecond(b.created_at).ok())
        .map(|at| at.to_zoned(zone.clone()).date())
        .collect();
    div().flex().flex_none().gap(px(3.)).children((0..DAYS).rev().map(|ago| {
        let day = today.saturating_sub(jiff::Span::new().days(ago));
        let lit = made.contains(&day);
        div()
            .w(px(6.))
            .h(px(16.))
            .rounded(px(2.))
            .bg(if lit { theme.primary } else { theme.foreground.alpha(0.12) })
    }))
}

const COPIES: [(&str, &str); 3] = [
    ("1", "This server only"),
    ("2", "2 servers"),
    ("0", "Every server"),
];

pub struct Backups {
    apps: Entity<Query<data::Apps>>,
    backups: Entity<Query<data::Backups>>,
    policy: Entity<PolicyEditor>,
    bucket: Entity<Bucket>,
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
        Self {
            apps: data::watch::<data::Apps, _>(cx),
            backups: data::watch::<data::Backups, _>(cx),
            policy: cx.new(PolicyEditor::new),
            bucket: cx.new(Bucket::new),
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
        let select = select.render(
            theme,
            move |open, _, cx| {
                let _ = this.update(cx, |this, cx| this.toggle_menu("copies", open, cx));
            },
            move |value, _, cx| {
                let copies = value.parse().unwrap_or(2);
                let _ = pick.update(cx, |this, cx| this.set_copies(copies, cx));
            },
        );
        Some(card(vec![item("Keep copies on", None, select, theme)], theme).into_any_element())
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
        let mut installed: Vec<String> = Vec::new();
        for app in self.apps.read(cx).data.iter().flatten() {
            if !installed.contains(&app.name) {
                installed.push(app.name.clone());
            }
        }
        let mut gone: Vec<String> = Vec::new();
        for backup in self.backups.read(cx).data.iter().flatten() {
            if !installed.contains(&backup.service) && !gone.contains(&backup.service) {
                gone.push(backup.service.clone());
            }
        }
        let backups_error = self.backups.read(cx).error.as_ref().map(error_text);
        let mut rows = Vec::new();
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
            rows.push(section.into_any_element());
        }
        let list = if rows.is_empty() {
            nothing("clock-rotate-left", "Services you install show up here", &theme)
        } else {
            card(rows, &theme)
        };
        div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .children(backups_error.map(|p| problem(p, &theme)))
            .child(list)
            .child(self.policy.clone())
            .children(clustered.then(|| self.copies_settings(&theme, cx)).flatten())
            .child(self.bucket.clone())
    }
}
