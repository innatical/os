use api::{DeployOrigin, DeployPlan, DeploySource, Deployment};
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
    px,
};

use super::{
    Act, Go, Route,
    shared::{
        Busy, Done, Level, Live, ago, card, dot, facts, group_name, grouped, grouping, heading,
        health, hint, level_dot, level_text, list, red_text, row, short, steps, tag, took,
    },
};
use crate::{
    DISPLAY, MONO,
    color::Color,
    dialog,
    jobs::spinner,
    parts::problem,
    prefs::Grouping,
    theme::Theme,
    widgets::{Disable, Size, Variant, button, icon, switch},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Deploys,
    Source,
    Settings,
}

pub struct Pages {
    live: Entity<Live>,
    go: Go,
    on_git: Act,
    on_upload: Act,
    pub page: Page,
    pending: bool,
    problem: Option<SharedString>,
}

impl Busy for Pages {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }

    fn live(&self) -> Entity<Live> {
        self.live.clone()
    }
}

fn repo_name(url: &str) -> String {
    let url = url.strip_prefix("https://").unwrap_or(url);
    let url = url.split_once('@').map(|(_, rest)| rest).unwrap_or(url);
    let url = url.strip_suffix(".git").unwrap_or(url);
    match url.find(['/', ':']) {
        Some(at) => url[at + 1..].to_owned(),
        None => url.to_owned(),
    }
}

impl Pages {
    pub fn new(
        live: Entity<Live>,
        go: Go,
        on_git: Act,
        on_upload: Act,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        Self {
            live,
            go,
            on_git,
            on_upload,
            page: Page::Overview,
            pending: false,
            problem: None,
        }
    }

    fn pull(&mut self, cx: &mut Context<Self>) {
        self.act(cx, async |api| api.pull_deploy().await.map(Done::View));
    }

    fn source_line(&self, view: &Deployment, theme: &Theme) -> AnyElement {
        let Some(source) = &view.source else {
            return div().into_any_element();
        };
        let live = view.history.iter().find(|r| r.status != "replaced");
        match source {
            DeploySource::Upload {
                name,
                applied_at,
                by,
            } => div()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(name.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child(format!(
                            "Uploaded {}{}",
                            ago(*applied_at),
                            by.as_ref().map(|b| format!(" by {b}")).unwrap_or_default()
                        )),
                )
                .into_any_element(),
            DeploySource::Git {
                url,
                branch,
                commit,
                applied_at,
                ..
            } => {
                let pulled = view.activity.as_ref().and_then(|a| a.git.clone());
                let mut detail = match commit {
                    Some(commit) => {
                        let title = match live.map(|l| &l.origin) {
                            Some(DeployOrigin::Git { commit: c }) if c == commit => format!(
                                " \u{201c}{}\u{201d}",
                                live.map(|l| l.title.clone()).unwrap_or_default()
                            ),
                            _ => String::new(),
                        };
                        format!("{}{title} deployed {}", short(commit), ago(*applied_at))
                    }
                    None => "Nothing deployed yet".into(),
                };
                if let Some(pulled) = &pulled {
                    detail.push_str(&format!(" · checked {}", ago(Some(pulled.checked_at))));
                }
                div()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(repo_name(url))
                            .child(
                                div()
                                    .text_color(theme.mist)
                                    .font_weight(FontWeight::NORMAL)
                                    .child(format!("on {branch}")),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child(detail),
                    )
                    .children(pulled.and_then(|p| p.error).map(|error| {
                        let error = error.strip_prefix("git: ").unwrap_or(&error).to_owned();
                        let mut chars = error.chars();
                        let error = chars
                            .next()
                            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                            .unwrap_or_default();
                        div()
                            .text_size(px(14.))
                            .text_color(red_text(theme))
                            .child(error)
                    }))
                    .into_any_element()
            }
        }
    }

    fn pull_button(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        button("pull", "", Variant::Outline, Size::Small, theme)
            .disabled(self.pending)
            .child(if self.pending {
                spinner("pulling", 14., theme.foreground).into_any_element()
            } else {
                icon("arrows-rotate")
                    .size(px(13.))
                    .text_color(theme.foreground)
                    .into_any_element()
            })
            .child("Pull now")
            .when(!self.pending, |el| {
                el.on_click(cx.listener(|this, _, _, cx| this.pull(cx)))
            })
            .into_any_element()
    }

    fn source_strip(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let git = matches!(view.source, Some(DeploySource::Git { .. }));
        let go = self.go.clone();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(
                div()
                    .id("source-badge")
                    .flex()
                    .size_10()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_2xl()
                    .bg(theme.primary.mix_oklab(12., theme.panel))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| go(Route::Source, cx))
                    .child(
                        icon(if git { "code-branch" } else { "file-lines" })
                            .size_4()
                            .text_color(theme.primary),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(self.source_line(view, theme)),
            )
            .when(git && crate::launch::may("deploy", cx), |el| {
                el.child(self.pull_button(theme, cx))
            })
            .into_any_element()
    }

    pub fn waiting(
        &self,
        view: &Deployment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let waiting = view.waiting.as_ref()?;
        let note = format!(
            "{}Seen {}. {}",
            waiting
                .author
                .as_ref()
                .map(|a| format!("By {a}. "))
                .unwrap_or_default(),
            ago(Some(waiting.at)),
            if view.held {
                "New commits wait because you rolled back."
            } else {
                "Each commit waits for approval."
            }
        );
        Some(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .p_5()
                .rounded_2xl()
                .border_1()
                .border_color(theme.primary.mix_oklab(30., theme.panel))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .gap_4()
                        .child(
                            div()
                                .flex()
                                .size_10()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .rounded_2xl()
                                .bg(theme.primary.mix_oklab(12., theme.panel))
                                .child(icon("code-commit").size_4().text_color(theme.primary)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_1()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(
                                            div().font_family(MONO).child(short(&waiting.commit)),
                                        )
                                        .child(format!(
                                            "\u{201c}{}\u{201d} is ready to deploy",
                                            waiting.title
                                        )),
                                )
                                .child(hint(note, theme)),
                        )
                        .children(crate::launch::may("deploy", cx).then(|| {
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    button("skip", "Skip", Variant::Ghost, Size::Small, theme)
                                        .text_color(theme.mist)
                                        .disabled(self.pending)
                                        .when(!self.pending, |el| {
                                            el.on_click(cx.listener(|this, _, _, cx| {
                                                this.act(cx, async |api| {
                                                    api.skip_deploy().await.map(Done::View)
                                                })
                                            }))
                                        }),
                                )
                                .child(
                                    button(
                                        "approve",
                                        if self.pending {
                                            "Deploying…"
                                        } else {
                                            "Deploy"
                                        },
                                        Variant::Primary,
                                        Size::Small,
                                        theme,
                                    )
                                    .disabled(self.pending)
                                    .when(
                                        !self.pending,
                                        |el| {
                                            el.on_click(cx.listener(|this, _, _, cx| {
                                                this.act(cx, async |api| {
                                                    api.approve_deploy().await.map(Done::View)
                                                })
                                            }))
                                        },
                                    ),
                                )
                        })),
                )
                .children(
                    steps(
                        &waiting.plan,
                        Some("Nothing changes on the servers."),
                        theme,
                    )
                    .map(|s| div().pl(px(56.)).child(s)),
                )
                .into_any_element(),
        )
    }

    pub fn held(
        &self,
        view: &Deployment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !view.held || !matches!(view.source, Some(DeploySource::Git { .. })) {
            return None;
        }
        let live = view.history.iter().find(|r| r.status != "replaced");
        let to = match live.map(|l| &l.origin) {
            Some(DeployOrigin::Git { commit }) => format!(" to {}", short(commit)),
            _ => String::new(),
        };
        Some(
            card(theme)
                .flex()
                .flex_wrap()
                .items_center()
                .gap_4()
                .child(icon("pause").size_4().text_color(theme.mist))
                .child(div().min_w_0().flex_1().child(div().font_weight(FontWeight::MEDIUM).child(format!("Rolled back{to}"))).child(hint("New commits wait here until you deploy one or go back to deploying automatically.", theme)))
                .children(crate::launch::may("deploy", cx).then(|| button("resume", "Deploy new commits automatically", Variant::Outline, Size::Small, theme).disabled(self.pending).when(!self.pending, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.act(cx, async |api| api.resume_deploy().await.map(Done::View))))
                })))
                .into_any_element(),
        )
    }

    fn attention(
        &self,
        view: &Deployment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let failing: Vec<_> = view
            .items
            .iter()
            .map(|i| (i, health(i, view)))
            .filter(|(_, (level, _))| *level != Level::Ok)
            .collect();
        if failing.is_empty() {
            return None;
        }
        let mut rows = list(theme);
        for (i, (item, (level, text))) in failing.into_iter().enumerate() {
            let offline: Vec<String> = item
                .servers
                .iter()
                .filter(|s| !s.up)
                .map(|s| s.name.clone())
                .collect();
            let failure = view
                .activity
                .as_ref()
                .and_then(|a| a.failures.get(&item.name).cloned());
            let note = view
                .plan
                .notes
                .iter()
                .find(|n| n.service == item.name)
                .map(|n| n.text.clone());
            let tunnel = item.tunnel.as_ref().and_then(|t| t.problem.clone());
            let detail = failure.or(note).or(tunnel).or_else(|| {
                (!offline.is_empty()).then(|| {
                    format!(
                        "{} {} offline.",
                        offline.join(" and "),
                        if offline.len() == 1 { "is" } else { "are" }
                    )
                })
            });
            let (moving, open) = (item.name.clone(), item.name.clone());
            let go = self.go.clone();
            rows = rows.child(
                row(i == 0, theme)
                    .child(dot(level_dot(level, theme)))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(item.label())
                                    .child(
                                        div()
                                            .font_weight(FontWeight::NORMAL)
                                            .text_color(level_text(level, theme))
                                            .child(format!("· {text}")),
                                    ),
                            )
                            .children(detail.map(|d| hint(d, theme))),
                    )
                    .when(!offline.is_empty() && !item.moving_now && crate::launch::may_in("operate", item.project.as_deref(), cx), |el| {
                        el.child(
                            button(
                                SharedString::from(format!("move-{}", item.name)),
                                "Move now",
                                Variant::Outline,
                                Size::Small,
                                theme,
                            )
                            .disabled(self.pending)
                            .when(!self.pending, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    let app = moving.clone();
                                    this.act(cx, async move |api| {
                                        api.move_now(&app).await.map(Done::View)
                                    });
                                }))
                            }),
                        )
                    })
                    .child(
                        button(
                            SharedString::from(format!("open-{}", item.name)),
                            "",
                            Variant::Ghost,
                            Size::Small,
                            theme,
                        )
                        .text_color(theme.mist)
                        .child("Open")
                        .child(icon("chevron-right").size(px(11.)).text_color(theme.mist))
                        .on_click(move |_, _, cx| go(Route::Item(open.clone()), cx)),
                    ),
            );
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(heading("Needs attention", None))
                .child(rows)
                .into_any_element(),
        )
    }

    fn made_servers(&self, view: &Deployment, theme: &Theme) -> Option<AnyElement> {
        let autoscale = view.autoscale.as_ref()?;
        let cloud = autoscale
            .cloud
            .clone()
            .unwrap_or_else(|| "the cloud".into());
        let about = match (autoscale.min, autoscale.max) {
            (Some(0) | None, Some(max)) => format!(
                "When copies don't fit, the cluster makes up to {max} servers on {cloud} and removes them once they're idle."
            ),
            (Some(min), Some(max)) => format!(
                "The cluster keeps {min} to {max} servers on {cloud}, adding them when copies don't fit and removing them once they're idle."
            ),
            _ => {
                "The deploy file no longer says where to make servers, so these are being removed."
                    .into()
            }
        };
        let mut rows = list(theme);
        for (i, made) in autoscale.servers.iter().enumerate() {
            let up = view
                .items
                .iter()
                .flat_map(|item| &item.servers)
                .find(|s| Some(&s.id) == made.node.as_ref())
                .map(|s| s.up);
            let (level, state) = match (made.draining, &made.node, up) {
                (true, _, _) => (Level::Off, "Removing"),
                (false, None, _) => (Level::Warn, "Setting up"),
                (false, Some(_), Some(false)) => (Level::Warn, "Offline"),
                (false, Some(_), _) => (Level::Ok, "Running"),
            };
            rows = rows.child(
                row(i == 0, theme)
                    .child(dot(level_dot(level, theme)))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .gap_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(made.name.clone()),
                            )
                            .child(
                                div()
                                    .text_color(level_text(level, theme))
                                    .child(format!("· {state}")),
                            ),
                    )
                    .child(hint(format!("Made {}", ago(Some(made.created_at))), theme)),
            );
        }
        let problem_text = autoscale.problem.clone().map(|p| {
            match autoscale.secrets.as_ref().filter(|_| p.contains("vault")) {
                Some(names) => format!("{p} It needs {} in the server vault.", names.join(" and ")),
                None => p,
            }
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(heading(format!("Servers on {cloud}"), None))
                .child(hint(about, theme))
                .children(problem_text.map(|p| problem(p, theme)))
                .when(!autoscale.servers.is_empty(), |el| el.child(rows))
                .into_any_element(),
        )
    }

    fn overview(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let running: u32 = view.items.iter().map(|i| i.copies_running()).sum();
        let wanted: u32 = view.items.iter().map(|i| i.copies).sum();
        let mut servers: Vec<(String, bool)> = Vec::new();
        for s in view.items.iter().flat_map(|i| &i.servers) {
            if !servers.iter().any(|(n, _)| *n == s.name) {
                servers.push((s.name.clone(), s.up));
            }
        }
        let offline: Vec<String> = servers
            .iter()
            .filter(|(_, up)| !up)
            .map(|(n, _)| n.clone())
            .collect();
        let live = view.history.iter().find(|r| r.status != "replaced");
        let stats = [
            (
                "Copies running",
                format!("{running} of {wanted}"),
                if running < wanted {
                    format!("{} missing", wanted - running)
                } else {
                    "Everything is up".into()
                },
            ),
            (
                "Servers in use",
                servers.len().to_string(),
                if offline.is_empty() {
                    "All online".into()
                } else {
                    format!("{} offline", offline.join(", "))
                },
            ),
            (
                "Last deploy",
                match live.map(|l| l.status.as_str()) {
                    Some("failed") => "Failed".into(),
                    Some("deploying") => "Deploying".into(),
                    Some(_) => "Live".into(),
                    None => "\u{2014}".into(),
                },
                live.map(|l| format!("{} · {}", l.title, ago(Some(l.at))))
                    .unwrap_or_else(|| "Nothing yet".into()),
            ),
        ];
        let mut tiles = div().flex().flex_wrap().gap_x_10().gap_y_6();
        for (label, big, detail) in stats {
            tiles = tiles.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .flex_grow(1.)
                    .flex_basis(px(150.))
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.mist)
                            .child(label),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_family(DISPLAY)
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .text_size(px(36.))
                            .line_height(px(36.))
                            .child(big),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child(detail),
                    ),
            );
        }
        let working: Vec<String> = view
            .activity
            .as_ref()
            .map(|a| match a.rolling.is_empty() {
                true => a.working_on.iter().cloned().collect(),
                false => a.rolling.values().cloned().collect(),
            })
            .unwrap_or_default();
        let mut page = div()
            .flex()
            .flex_col()
            .gap_8()
            .child(self.source_strip(view, theme, cx))
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .children(self.held(view, theme, cx))
            .children(self.waiting(view, theme, cx))
            .child(tiles)
            .children(self.attention(view, theme, cx))
            .children(self.made_servers(view, theme));
        if !working.is_empty() || !view.plan.steps.is_empty() {
            let plan = DeployPlan {
                steps: view.plan.steps.clone(),
                notes: Vec::new(),
            };
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading("Still to do", None))
                    .child(
                        card(theme)
                            .flex()
                            .flex_col()
                            .gap_3()
                            .children(working.into_iter().enumerate().map(|(n, w)| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_size(px(14.))
                                    .child(spinner(("working-on", n), 14., theme.primary))
                                    .child(format!("{w}…"))
                            }))
                            .children(steps(&plan, None, theme)),
                    ),
            );
        }
        let mut everything = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Everything deployed", None));
        if view.items.is_empty() {
            everything = everything.child(hint(
                "The deploy file doesn't list any services yet.",
                theme,
            ));
        } else {
            let mut rows = list(theme);
            let hover = theme.hover;
            let by = match grouping(&view.items, cx) {
                Grouping::Off => Grouping::Kind,
                by => by,
            };
            for (i, (group, members)) in grouped(&view.items, by).into_iter().enumerate() {
                let ok = members
                    .iter()
                    .filter(|m| health(m, view).0 == Level::Ok)
                    .count();
                let all = ok == members.len();
                let go = self.go.clone();
                let target = group.clone();
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!("group-{group}")))
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .py_3()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .when(i > 0, |el| {
                            el.border_t_1().border_color(theme.foreground.alpha(0.1))
                        })
                        .on_click(move |_, _, cx| go(Route::Group(target.clone()), cx))
                        .child(dot(level_dot(
                            if all { Level::Ok } else { Level::Warn },
                            theme,
                        )))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .child(group_name(&group)),
                        )
                        .child(hint(
                            format!(
                                "{} · {}",
                                members.len(),
                                if all {
                                    "all running".into()
                                } else {
                                    format!("{} need attention", members.len() - ok)
                                }
                            ),
                            theme,
                        ))
                        .child(icon("chevron-right").size(px(11.)).text_color(theme.mist)),
                );
            }
            everything = everything.child(rows);
        }
        page.child(everything).into_any_element()
    }

    fn history(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let live = view
            .history
            .iter()
            .find(|r| r.status != "replaced")
            .map(|r| r.id);
        let git = matches!(view.source, Some(DeploySource::Git { .. }));
        let page = div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.held(view, theme, cx))
            .children(self.waiting(view, theme, cx));
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(
                if view.waiting.is_some() {
                    "Earlier deploys"
                } else {
                    "Deploys"
                },
                None,
            ))
            .children(self.problem.clone().map(|p| problem(p, theme)));
        if view.history.is_empty() {
            section = section.child(hint("Deploys show up here as they happen.", theme));
        } else {
            let mut timeline = div().flex().flex_col();
            let count = view.history.len();
            for (index, release) in view.history.iter().enumerate() {
                let is_live = Some(release.id) == live;
                let failed = release.status == "failed";
                let deploying = release.status == "deploying";
                let (fill, ink) = if failed {
                    (theme.destructive.alpha(0.1), theme.destructive)
                } else if is_live {
                    (
                        Color::hex(super::shared::GREEN).alpha(0.15),
                        if theme.dark {
                            Color::hex(0x34d399)
                        } else {
                            Color::hex(0x047857)
                        },
                    )
                } else {
                    (theme.foreground.alpha(0.05), theme.mist)
                };
                let mark = div()
                    .flex()
                    .size_8()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(fill)
                    .child(if deploying {
                        spinner(
                            SharedString::from(format!("release-{}", release.id)),
                            14.,
                            ink,
                        )
                        .into_any_element()
                    } else {
                        icon(if failed { "xmark" } else { "check" })
                            .size(px(13.))
                            .text_color(ink)
                            .into_any_element()
                    });
                let mut title = div().flex().flex_wrap().items_center().gap_2().child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .when(release.status == "replaced", |el| el.text_color(theme.mist))
                        .child(release.title.clone()),
                );
                if is_live && release.status == "done" {
                    title = title.child(tag(
                        "Live",
                        Color::hex(super::shared::GREEN).alpha(0.15),
                        ink,
                    ));
                }
                if deploying {
                    title = title.child(tag("Deploying", theme.primary.alpha(0.1), theme.primary));
                }
                if failed {
                    title = title.child(tag(
                        "Failed",
                        theme.destructive.alpha(0.1),
                        theme.destructive,
                    ));
                }
                if release.rollback_of.is_some() {
                    title = title.child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.mist)
                            .child("Rollback"),
                    );
                }
                let mut meta = String::new();
                if let DeployOrigin::Git { commit } = &release.origin {
                    meta.push_str(&format!("{} ", short(commit)));
                }
                match &release.author {
                    Some(author) => meta.push_str(&format!("by {author}")),
                    None if release.by != "git" => meta.push_str(&format!("by {}", release.by)),
                    None => {}
                }
                if release
                    .author
                    .as_ref()
                    .is_some_and(|a| release.by != "git" && release.by != *a)
                {
                    meta.push_str(&format!(", deployed by {}", release.by));
                }
                meta.push_str(&format!(" · {}", ago(Some(release.at))));
                if let Some(finished) = release.finished_at {
                    meta.push_str(&format!(" · took {}", took(finished - release.at)));
                }
                let mut body = div()
                    .min_w_0()
                    .flex_1()
                    .pt_1()
                    .child(title)
                    .child(hint(meta.trim().to_owned(), theme));
                if !release.changes.is_empty() {
                    let mut changes = div()
                        .mt_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_size(px(14.))
                        .text_color(theme.mist);
                    for change in release.changes.iter().take(5) {
                        changes = changes.child(change.clone());
                    }
                    if release.changes.len() > 5 {
                        changes = changes.child(format!("and {} more", release.changes.len() - 5));
                    }
                    body = body.child(changes);
                } else if release.status != "replaced" {
                    body = body.child(hint("Nothing changed on the servers.", theme).mt_2());
                }
                if let Some(error) = &release.error {
                    body = body.child(
                        div()
                            .mt_2()
                            .text_size(px(14.))
                            .text_color(red_text(theme))
                            .child(error.clone()),
                    );
                }
                let same = matches!(release.origin, DeployOrigin::Git { .. }) == git;
                let id = release.id;
                timeline = timeline.child(
                    div()
                        .relative()
                        .flex()
                        .gap_4()
                        .when(index + 1 < count, |el| {
                            el.pb_6().child(
                                div()
                                    .absolute()
                                    .top_8()
                                    .bottom_0()
                                    .left(px(15.))
                                    .w(px(1.))
                                    .bg(theme.foreground.alpha(0.1)),
                            )
                        })
                        .child(mark)
                        .child(body)
                        .when(!is_live && same && crate::launch::may("deploy", cx), |el| {
                            el.child(
                                button(
                                    SharedString::from(format!("rollback-{id}")),
                                    "",
                                    Variant::Ghost,
                                    Size::Small,
                                    theme,
                                )
                                .text_color(theme.mist)
                                .disabled(self.pending)
                                .child(
                                    icon("arrow-rotate-left")
                                        .size(px(12.))
                                        .text_color(theme.mist),
                                )
                                .child("Roll back to this")
                                .when(!self.pending, |el| {
                                    el.on_click(cx.listener(move |this, _, _, cx| {
                                        this.act(cx, async move |api| {
                                            api.rollback_deploy(id).await.map(Done::View)
                                        })
                                    }))
                                }),
                            )
                        }),
                );
            }
            section = section.child(timeline);
        }
        page.child(section).into_any_element()
    }

    fn source(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let git = matches!(view.source, Some(DeploySource::Git { .. }));
        let (on_git, on_upload, on_upload_too) = (
            self.on_git.clone(),
            self.on_upload.clone(),
            self.on_upload.clone(),
        );
        let mut top = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(
                icon(if git { "code-branch" } else { "file-lines" })
                    .size_5()
                    .text_color(theme.primary),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(self.source_line(view, theme)),
            );
        let deploys = crate::launch::may("deploy", cx);
        top = if !deploys {
            top
        } else if git {
            top.child(self.pull_button(theme, cx))
        } else {
            top.child(
                button(
                    "upload-new",
                    "Upload new version",
                    Variant::Outline,
                    Size::Small,
                    theme,
                )
                .on_click(move |_, _, cx| on_upload(cx)),
            )
        };
        let mut section = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(top)
            .children(self.problem.clone().map(|p| problem(p, theme)));
        if let Some(DeploySource::Git {
            url,
            branch,
            path,
            access,
            ..
        }) = &view.source
        {
            let access_name = match access.as_str() {
                "key" => "Deploy key",
                "token" => "Access token",
                _ => "Public",
            };
            section = section.child(facts(
                vec![
                    ("Repository".into(), url.clone()),
                    ("Branch".into(), branch.clone()),
                    ("Deploy file".into(), path.clone()),
                    ("Access".into(), access_name.into()),
                    (
                        "Checks for commits".into(),
                        if view.approve {
                            "Every 5 minutes, then waits for approval".into()
                        } else {
                            "Every 5 minutes".into()
                        },
                    ),
                ],
                3,
                theme,
            ));
            if let (true, Some(key)) = (access == "key", &view.key) {
                let copy = key.clone();
                section = section.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(hint("The deploy key the repository needs to allow:", theme))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .px_3()
                                        .py_2()
                                        .rounded_xl()
                                        .bg(theme.foreground.alpha(0.05))
                                        .font_family(MONO)
                                        .text_size(px(12.))
                                        .child(key.clone()),
                                )
                                .child(
                                    crate::widgets::icon_button("copy-key", "copy", theme)
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                copy.clone(),
                                            ))
                                        }),
                                ),
                        ),
                );
            }
        }
        let this = cx.entity().downgrade();
        let mut actions = div().flex().flex_wrap().gap_2().child(
            button(
                "change-git",
                if git {
                    "Change repository"
                } else {
                    "Deploy from git instead"
                },
                Variant::Ghost,
                Size::Small,
                theme,
            )
            .text_color(theme.mist)
            .on_click(move |_, _, cx| on_git(cx)),
        );
        if git {
            actions = actions
                .child(button("upload-instead", "Upload a file instead", Variant::Ghost, Size::Small, theme).text_color(theme.mist).on_click(move |_, _, cx| on_upload_too(cx)))
                .child(dialog::confirm_button(
                    "disconnect",
                    "Disconnect the repository",
                    "Disconnect the repository?",
                    "Everything keeps running as it is. New commits stop deploying until you connect again.",
                    self.pending,
                    theme,
                    move |cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.act(cx, async |api| {
                                api.disconnect_git().await?;
                                Ok(Done::Refresh)
                            })
                        });
                    },
                ));
        }
        section = section.when(deploys, |el| el.child(actions));
        let mut page = div().flex().flex_col().gap_8().child(section);
        if let Some(file) = &view.file {
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading("The deploy file", None))
                    .child(
                        card(theme)
                            .font_family(MONO)
                            .text_size(px(12.))
                            .line_height(px(20.))
                            .children(file.lines().map(|l| {
                                div().whitespace_nowrap().child(if l.is_empty() {
                                    " ".to_owned()
                                } else {
                                    l.to_owned()
                                })
                            })),
                    ),
            );
        }
        page.into_any_element()
    }

    fn settings(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let approve = view.approve;
        let this = cx.entity().downgrade();
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_4()
                    .child(div().min_w_0().flex_1().child(div().font_weight(FontWeight::MEDIUM).child("Approve each commit")).child(hint("New commits wait on Deploys with a list of what they change, until someone deploys them.", theme)))
                    .child(switch("approve-switch", approve, self.pending, theme).when(!self.pending, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| this.act(cx, async move |api| api.deploy_settings(!approve).await.map(Done::View))))
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_4()
                    .child(
                        div().min_w_0().flex_1().child(div().font_weight(FontWeight::MEDIUM).child("Stop deploying")).child(hint(
                            "Your services keep running where they are, but the cluster stops installing, moving and restoring them. History and secrets are kept.",
                            theme,
                        )),
                    )
                    .child(dialog::confirm_button(
                        "stop-deploying",
                        "Stop deploying",
                        "Stop deploying?",
                        "Your services keep running where they are. The cluster stops installing, moving and restoring them for you.",
                        self.pending,
                        theme,
                        move |cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.act(cx, async |api| {
                                    api.stop_deploy().await?;
                                    Ok(Done::Refresh)
                                })
                            });
                        },
                    )),
            )
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .into_any_element()
    }
}

impl Render for Pages {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        match self.page {
            Page::Overview => self.overview(&view, &theme, cx),
            Page::Deploys => self.history(&view, &theme, cx),
            Page::Source => self.source(&view, &theme, cx),
            Page::Settings => self.settings(&view, &theme, cx),
        }
    }
}
