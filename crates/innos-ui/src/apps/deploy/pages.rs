use std::{collections::HashMap, time::Duration};

use api::{DeployOrigin, DeployPlan, DeploySource, Deployment};
use gpui::{
    AnyElement, Context, Entity, EntityId, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder, px,
};

use super::{
    Act, Go, Route,
    project::release_line,
    servers::{self, Reading},
    shared::{
        Busy, Done, Level, Live, RESTING, Shown, ago, card, confirm, dot, facts, families, fitted, heading, hint,
        level_dot, level_text, list, members, red_text, releases, row, short, short_name, since, steps, title, trouble,
        worst,
    },
};
use crate::{
    MONO,
    apps::sidebar,
    jobs::spinner,
    parts::{problem, tabular},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, Variant, button, icon, switch},
};

const RECENT: usize = 8;
/// The space around the page, besides the sidebar.
const AROUND: f32 = sidebar::GAP * 2. + sidebar::APART;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Source,
    Settings,
}

pub struct Pages {
    live: Entity<Live>,
    go: Go,
    on_git: Act,
    on_upload: Act,
    owner: EntityId,
    pub page: Page,
    readings: Option<HashMap<String, Reading>>,
    shown: bool,
    pending: bool,
    problem: Option<SharedString>,
    _poll: Task<()>,
}

impl Shown for Pages {
    fn show(&mut self, shown: bool, _: &mut Context<Self>) {
        self.shown = shown;
    }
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
    pub fn new(live: Entity<Live>, go: Go, on_git: Act, on_upload: Act, owner: EntityId, cx: &mut Context<Self>) -> Self {
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok((api, servers)) = this.update(cx, |this, cx| {
                    let view = this.live.read(cx).view.as_ref().filter(|_| this.shown && this.page == Page::Overview);
                    let servers = view.map(|view| {
                        view.traffic.entries.iter().filter(|e| e.up).map(|e| e.id.clone()).collect::<Vec<_>>()
                    });
                    (cx.global::<Session>().api.clone(), servers)
                }) else {
                    break;
                };
                let Some(servers) = servers else {
                    crate::poll::wait(RESTING, cx).await;
                    continue;
                };
                let readings = servers::read(&api, &servers).await;
                let done = this.update(cx, |this, cx| {
                    this.readings = Some(readings);
                    cx.notify();
                });
                if done.is_err() {
                    break;
                }
                crate::poll::wait(Duration::from_secs(10), cx).await;
            }
        });
        Self {
            live,
            go,
            on_git,
            on_upload,
            owner,
            page: Page::Overview,
            readings: None,
            shown: true,
            pending: false,
            problem: None,
            _poll: poll,
        }
    }

    fn pull(&mut self, cx: &mut Context<Self>) {
        self.act(cx, async |api| api.pull_deploy().await.map(Done::View));
    }

    fn source_line(&self, view: &Deployment, theme: &Theme) -> AnyElement {
        let Some(source) = &view.source else {
            return div().into_any_element();
        };
        match source {
            DeploySource::Upload { name, applied_at, by } => div()
                .min_w_0()
                .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name.clone()))
                .child(div().truncate().text_size(px(14.)).text_color(theme.mist).child(format!(
                    "Uploaded {}{}",
                    ago(*applied_at),
                    by.as_ref().map(|b| format!(" by {b}")).unwrap_or_default()
                )))
                .into_any_element(),
            DeploySource::Git { url, branch, commit, applied_at, .. } => {
                let pulled = view.activity.as_ref().and_then(|a| a.git.clone());
                let mut detail = match commit {
                    Some(commit) => format!("{} deployed {}", short(commit), ago(*applied_at)),
                    None => "Nothing deployed yet".into(),
                };
                if let Some(pulled) = &pulled {
                    detail.push_str(&format!(" · checked {}", ago(Some(pulled.checked_at))));
                }
                div()
                    .min_w_0()
                    .child(
                        div().flex().gap_1().truncate().font_weight(FontWeight::MEDIUM).child(repo_name(url)).child(
                            div()
                                .text_color(theme.mist)
                                .font_weight(FontWeight::NORMAL)
                                .child(format!("on {branch}")),
                        ),
                    )
                    .child(div().truncate().text_size(px(14.)).text_color(theme.mist).child(detail))
                    .children(pulled.and_then(|p| p.error).map(|error| {
                        let error = error.strip_prefix("git: ").unwrap_or(&error).to_owned();
                        let mut chars = error.chars();
                        let error = chars
                            .next()
                            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                            .unwrap_or_default();
                        div().text_size(px(14.)).text_color(red_text(theme)).child(error)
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
                icon("arrows-rotate").size(px(13.)).text_color(theme.foreground).into_any_element()
            })
            .child("Pull now")
            .when(!self.pending, |el| el.on_click(cx.listener(|this, _, _, cx| this.pull(cx))))
            .into_any_element()
    }

    fn waiting(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let waiting = view.waiting.as_ref()?;
        let by = waiting.author.as_ref().map(|a| format!("{a}, ")).unwrap_or_default();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .p_4()
                .rounded_2xl()
                .border_1()
                .border_color(theme.primary.mix_oklab(50., theme.panel))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(icon("code-commit").size_4().flex_none().text_color(theme.primary))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(div().font_weight(FontWeight::MEDIUM).child(waiting.title.clone()))
                                .child(
                                    hint("", theme)
                                        .flex()
                                        .gap_2()
                                        .child(div().font_family(MONO).child(short(&waiting.commit)))
                                        .child(format!("{by}{}", ago(Some(waiting.at)))),
                                ),
                        )
                        .children(crate::launch::may("deploy", cx).then(|| {
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    button("skip", "Skip", Variant::Outline, Size::Small, theme)
                                        .disabled(self.pending)
                                        .when(!self.pending, |el| {
                                            el.on_click(cx.listener(|this, _, _, cx| {
                                                this.act(cx, async |api| api.skip_deploy().await.map(Done::View))
                                            }))
                                        }),
                                )
                                .child(
                                    button(
                                        "approve",
                                        if self.pending { "Deploying…" } else { "Deploy" },
                                        Variant::Primary,
                                        Size::Small,
                                        theme,
                                    )
                                    .disabled(self.pending)
                                    .when(!self.pending, |el| {
                                        el.on_click(cx.listener(|this, _, _, cx| {
                                            this.act(cx, async |api| api.approve_deploy().await.map(Done::View))
                                        }))
                                    }),
                                )
                        })),
                )
                .children(
                    steps(&waiting.plan, Some("Nothing changes on the servers."), theme)
                        .map(|s| div().pl(px(28.)).child(s)),
                )
                .into_any_element(),
        )
    }

    fn held(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !view.held || !matches!(view.source, Some(DeploySource::Git { .. })) {
            return None;
        }
        let live = releases(view, "").into_iter().find(|r| r.status != "replaced");
        let to = match live.map(|l| &l.origin) {
            Some(DeployOrigin::Git { commit }) => format!(" to {}", short(commit)),
            _ => String::new(),
        };
        Some(
            card(theme)
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(icon("pause").size_4().flex_none().text_color(theme.mist))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("Rolled back{to}, so new commits wait")),
                )
                .children(crate::launch::may("deploy", cx).then(|| {
                    button("resume", "Deploy new commits again", Variant::Outline, Size::Small, theme)
                        .disabled(self.pending)
                        .when(!self.pending, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| {
                                this.act(cx, async |api| api.resume_deploy().await.map(Done::View))
                            }))
                        })
                }))
                .into_any_element(),
        )
    }

    fn made_servers(&self, view: &Deployment, theme: &Theme) -> Option<AnyElement> {
        let autoscale = view.autoscale.as_ref()?;
        let cloud = autoscale.cloud.clone().unwrap_or_else(|| "the cloud".into());
        let limits = match (autoscale.min, autoscale.max) {
            (Some(0) | None, Some(max)) => format!("Up to {max}"),
            (Some(min), Some(max)) => format!("{min} to {max}"),
            _ => "Being removed".into(),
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
                            .gap_2()
                            .child(div().font_weight(FontWeight::MEDIUM).child(made.name.clone()))
                            .child(div().text_color(level_text(level, theme)).child(state)),
                    )
                    .child(hint(since(made.created_at), theme)),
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
                .child(heading(format!("Servers on {cloud}"), Some(hint(limits, theme).into_any_element())))
                .children(problem_text.map(|p| problem(p, theme)))
                .when(!autoscale.servers.is_empty(), |el| el.child(rows))
                .into_any_element(),
        )
    }

    fn projects(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let narrow = sidebar::window_width(self.owner, cx) < 860.;
        let cell = |w: f32| div().w(px(w)).flex_none();
        let edge = theme.foreground.alpha(0.1);
        let mut table = list(theme).overflow_hidden().text_size(px(14.)).child(
            div()
                .flex()
                .gap_4()
                .px_4()
                .py(px(10.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.mist)
                .child(if narrow { div().flex_1() } else { cell(150.) }.child("Project"))
                .when(!narrow, |el| el.child(div().flex_1().min_w_0().child("Last deploy")))
                .child(cell(34.))
                .child(cell(56.).text_right().child("Copies"))
                .when(!narrow, |el| el.child(cell(130.).pl_4().child("Environments"))),
        );
        let hover = theme.card_hover;
        let found = families(view);
        let count = found.len();
        for (index, family) in found.into_iter().enumerate() {
            let items: Vec<_> = family.environments.iter().flat_map(|(_, p)| members(view, p)).collect();
            let last_row = index + 1 == count && items.iter().all(|item| trouble(item, view).is_none());
            let production = members(view, &family.name);
            let level = worst(&items, view);
            let last = releases(view, &family.name).into_iter().next();
            let (up, wanted) =
                production.iter().fold((0, 0), |(up, all), i| (up + i.copies_running(), all + i.copies));
            let others: Vec<String> = family.environments.iter().skip(1).map(|(name, _)| name.clone()).collect();
            let (go, target) = (self.go.clone(), family.name.clone());
            table = table.child(
                fitted(div(), false, last_row)
                    .id(SharedString::from(format!("project-{}", family.name)))
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_4()
                    .py(px(11.))
                    .border_t_1()
                    .border_color(edge)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .font_features(tabular())
                    .on_click(move |_, _, cx| go(Route::Project(target.clone()), cx))
                    .child(
                        if narrow { div().flex_1() } else { cell(150.) }
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(dot(level_dot(level, theme)))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(title(&family.name, view)),
                            ),
                    )
                    .when(!narrow, |el| {
                        let failed = last.is_some_and(|r| r.status == "failed");
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .when(failed, |el| el.text_color(red_text(theme)))
                                .children(last.map(|r| r.title.clone())),
                        )
                    })
                    .child(cell(34.).text_right().text_color(theme.mist).children(last.map(|r| since(r.at))))
                    .child(
                        cell(56.)
                            .text_right()
                            .text_color(if up < wanted { level_text(Level::Warn, theme) } else { theme.mist })
                            .child(format!("{up}/{wanted}")),
                    )
                    .when(!narrow, |el| el.child(cell(130.).pl_4().truncate().text_color(theme.mist).child(others.join(", ")))),
            );
            for item in items {
                let Some(trouble) = trouble(item, view) else { continue };
                let name = if item.project.as_deref().unwrap_or_default() == family.name {
                    short_name(item)
                } else {
                    item.label()
                };
                let (go, target) = (self.go.clone(), item.name.clone());
                table = table.child(
                    div()
                        .id(SharedString::from(format!("trouble-{}", item.name)))
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl(px(36.))
                        .pr_4()
                        .pb(px(11.))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| go(Route::Item(target.clone()), cx))
                        .child(
                            icon("triangle-exclamation")
                                .size(px(13.))
                                .flex_none()
                                .text_color(level_dot(trouble.level, theme)),
                        )
                        .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(name))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(level_text(trouble.level, theme))
                                .child(trouble.text),
                        ),
                );
            }
        }
        table.into_any_element()
    }

    fn overview(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let working: Vec<String> = view
            .activity
            .as_ref()
            .map(|a| match a.rolling.is_empty() {
                true => a.working_on.iter().cloned().collect(),
                false => a.rolling.values().cloned().collect(),
            })
            .unwrap_or_default();
        let side = if sidebar::stacked(self.owner, cx) { 0. } else { sidebar::width(self.owner, "deploy", cx) };
        let room = sidebar::window_width(self.owner, cx) - side - AROUND;
        let mut page = div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .children(self.held(view, theme, cx))
            .children(self.waiting(view, theme, cx))
            .children(servers::draw(view, self.readings.as_ref(), room, &self.go, theme))
            .child(if view.items.is_empty() {
                hint("The deploy file doesn't list any services yet.", theme).into_any_element()
            } else {
                self.projects(view, theme, cx)
            });
        if !working.is_empty() || !view.plan.steps.is_empty() {
            let plan = DeployPlan { steps: view.plan.steps.clone(), notes: Vec::new() };
            page = page.child(
                div().flex().flex_col().gap_3().child(heading("In progress", None)).child(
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
        page = page.children(self.made_servers(view, theme));
        if !view.history.is_empty() {
            let wide = sidebar::window_width(self.owner, cx) > WIDE;
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading("Recent deploys", None))
                    .child(recent(view, view.history.iter().take(RECENT), &self.go, wide, theme)),
            );
        }
        page.into_any_element()
    }

    fn source(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let git = matches!(view.source, Some(DeploySource::Git { .. }));
        let (on_git, on_upload, on_upload_too) = (self.on_git.clone(), self.on_upload.clone(), self.on_upload.clone());
        let mut top = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(icon(if git { "code-branch" } else { "file-lines" }).size_5().text_color(theme.primary))
            .child(div().min_w_0().flex_1().child(self.source_line(view, theme)));
        let deploys = crate::launch::may("deploy", cx);
        top = if !deploys {
            top
        } else if git {
            top.child(self.pull_button(theme, cx))
        } else {
            top.child(
                button("upload-new", "Upload new version", Variant::Outline, Size::Small, theme)
                    .on_click(move |_, _, cx| on_upload(cx)),
            )
        };
        let mut section = div()
            .flex()
            .flex_col()
            .gap_4()
            .children(self.problem.clone().map(|p| problem(p, theme)));
        if let Some(DeploySource::Git { url, branch, path, access, .. }) = &view.source {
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
                                .child(crate::widgets::icon_button("copy-key", "copy", theme).on_click(
                                    move |_, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                                    },
                                )),
                        ),
                );
            }
        }
        let this = cx.entity().downgrade();
        let mut actions = div().flex().flex_wrap().gap_2().child(
            button(
                "change-git",
                if git { "Change repository" } else { "Deploy from git" },
                Variant::Outline,
                Size::Small,
                theme,
            )
            .on_click(move |_, _, cx| on_git(cx)),
        );
        if git {
            actions = actions
                .child(
                    button("upload-instead", "Upload a file", Variant::Outline, Size::Small, theme)
                        .on_click(move |_, _, cx| on_upload_too(cx)),
                )
                .child(confirm(
                    "disconnect",
                    "Disconnect",
                    "Disconnect the repository?",
                    "Services keep running, but new commits don't deploy.",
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
        if deploys && git {
            section = section.child(actions);
        } else if deploys {
            top = top.child(actions);
        }
        section = div().flex().flex_col().gap_4().child(top).child(section);
        let mut page = div().flex().flex_col().gap_8().child(section);
        if let Some(file) = &view.file {
            page = page.child(
                div().flex().flex_col().gap_3().child(heading("The deploy file", None)).child(
                    card(theme).font_family(MONO).text_size(px(12.)).line_height(px(20.)).children(
                        file.lines().map(|l| {
                            div()
                                .whitespace_nowrap()
                                .child(if l.is_empty() { " ".to_owned() } else { l.to_owned() })
                        }),
                    ),
                ),
            );
        }
        page.into_any_element()
    }

    fn settings(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let approve = view.approve;
        let this = cx.entity().downgrade();
        let about = |name: &'static str, detail: &'static str| {
            div()
                .min_w_0()
                .flex_1()
                .child(div().font_weight(FontWeight::MEDIUM).child(name))
                .child(hint(detail, theme))
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(list(theme).child(
                row(true, theme)
                    .child(about("Approve each commit", "New commits wait on Overview."))
                    .child(switch("approve-switch", approve, self.pending, theme).when(!self.pending, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.act(cx, async move |api| api.deploy_settings(!approve).await.map(Done::View))
                        }))
                    })),
            )
            .child(
                row(false, theme)
                    .child(about(
                        "Stop deploying",
                        "Services keep running without the cluster looking after them.",
                    ))
                    .child(confirm(
                        "stop-deploying",
                        "Stop",
                        "Stop deploying?",
                        "Services keep running, but the cluster won't install, move or restore them. History and secrets are kept.",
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
            ))
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .into_any_element()
    }
}

/// The least width of a window with room for each deploy's author and commit.
pub const WIDE: f32 = 900.;

/// Deploys from any project, each opening in its own.
pub fn recent<'a>(
    view: &Deployment,
    history: impl IntoIterator<Item = &'a api::DeployRelease>,
    go: &Go,
    wide: bool,
    theme: &Theme,
) -> AnyElement {
    let hover = theme.card_hover;
    let mut rows = list(theme).overflow_hidden().text_size(px(14.));
    let mut history = history.into_iter().enumerate().peekable();
    while let Some((index, release)) = history.next() {
        let project = release.project.clone().unwrap_or_default();
        let live = releases(view, &project).into_iter().find(|r| r.status == "done").is_some_and(|r| r.id == release.id);
        let (go, id, target) = (go.clone(), release.id, project.clone());
        let mut line = release_line(release, live, false, wide, theme);
        line.insert(
            1,
            div()
                .flex_none()
                .w(px(110.))
                .truncate()
                .text_color(theme.mist)
                .child(title(&project, view))
                .into_any_element(),
        );
        rows = rows.child(
            fitted(div(), index == 0, history.peek().is_none())
                .id(SharedString::from(format!("recent-{id}")))
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py(px(11.))
                .when(index > 0, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(move |_, _, cx| go(Route::Release(target.clone(), id), cx))
                .children(line),
        );
    }
    rows.into_any_element()
}

impl Render for Pages {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        match self.page {
            Page::Overview => self.overview(&view, &theme, cx),
            Page::Source => self.source(&view, &theme, cx),
            Page::Settings => self.settings(&view, &theme, cx),
        }
    }
}
