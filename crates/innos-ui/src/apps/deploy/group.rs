use std::{collections::HashMap, time::Duration};

use api::DeployedItem;
use gpui::{
    AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div,
    prelude::FluentBuilder, px,
};

use super::{
    Go, Route,
    shared::{
        Busy, Container, Done, Level, Live, RESTING, Shown, card, dot, gather, group_name, health, in_group,
        kind_badge, level_dot, level_text, totals, usage_bar,
    },
};
use crate::{
    DISPLAY,
    format::bytes,
    parts::{problem, tabular},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon},
};

pub struct GroupPage {
    pub name: String,
    live: Entity<Live>,
    go: Go,
    stats: HashMap<String, Vec<Container>>,
    filter: Entity<TextInput>,
    only: String,
    shown: bool,
    pending: bool,
    problem: Option<SharedString>,
    _poll: Task<()>,
}

impl Busy for GroupPage {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }

    fn live(&self) -> Entity<Live> {
        self.live.clone()
    }
}

impl Shown for GroupPage {
    fn show(&mut self, shown: bool, _: &mut Context<Self>) {
        self.shown = shown;
    }
}

impl GroupPage {
    pub fn new(name: String, live: Entity<Live>, go: Go, cx: &mut Context<Self>) -> Self {
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        let filter = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder(format!("Filter {}", group_name(&name)))
                .leading("magnifying-glass")
                .height(36.)
        });
        let this = cx.entity().downgrade();
        filter.update(cx, |field, _| {
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok((shown, api, items)) = this.update(cx, |this, cx| {
                    (this.shown, cx.global::<Session>().api.clone(), this.items(cx))
                }) else {
                    break;
                };
                if !shown {
                    crate::poll::wait(RESTING, cx).await;
                    continue;
                }
                let found = gather(&api, &items).await;
                if this
                    .update(cx, |this, cx| {
                        this.stats = found;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                crate::poll::wait(Duration::from_secs(10), cx).await;
            }
        });
        Self {
            name,
            live,
            go,
            stats: HashMap::new(),
            filter,
            only: "all".into(),
            shown: true,
            pending: false,
            problem: None,
            _poll: poll,
        }
    }

    fn items(&self, cx: &gpui::App) -> Vec<DeployedItem> {
        self.live
            .read(cx)
            .view
            .as_ref()
            .map(|v| {
                v.items
                    .iter()
                    .filter(|i| in_group(i, &self.name))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl Render for GroupPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        let items = self.items(cx);
        let states: HashMap<String, (Level, String)> = items
            .iter()
            .map(|i| (i.name.clone(), health(i, &view)))
            .collect();
        let attention = items
            .iter()
            .filter(|i| states[&i.name].0 != Level::Ok)
            .count();
        let mut servers: Vec<String> = items
            .iter()
            .flat_map(|i| i.servers.iter().map(|s| s.name.clone()))
            .collect();
        servers.sort();
        servers.dedup();
        let needle = self.filter.read(cx).value().trim().to_lowercase();
        let mut shown: Vec<&DeployedItem> = items
            .iter()
            .filter(|i| needle.is_empty() || i.name.contains(&needle))
            .filter(|i| match self.only.as_str() {
                "all" => true,
                "attention" => states[&i.name].0 != Level::Ok,
                server => i.servers.iter().any(|s| s.name == server),
            })
            .collect();
        let cpu = |i: &DeployedItem| totals(self.stats.get(&i.name).into_iter().flatten()).cpu;
        shown.sort_by(|a, b| {
            cpu(b)
                .partial_cmp(&cpu(a))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.name.cmp(&b.name))
        });
        let mut kinds: Vec<&str> = items.iter().map(|i| i.kind.as_str()).collect();
        kinds.sort();
        kinds.dedup();
        let noun = match kinds.as_slice() {
            ["background"] => "background services",
            [_] => "services",
            _ => "entries",
        };
        let restart_items: Vec<(String, Vec<String>)> = items
            .iter()
            .map(|i| {
                (
                    i.name.clone(),
                    i.servers
                        .iter()
                        .filter(|s| s.up)
                        .map(|s| s.id.clone())
                        .collect(),
                )
            })
            .collect();
        let mut chips: Vec<(String, String)> = vec![("all".into(), "All".into())];
        if attention > 0 {
            chips.push(("attention".into(), format!("Needs attention ({attention})")));
        }
        if servers.len() > 1 {
            chips.extend(servers.iter().map(|s| (s.clone(), s.clone())));
        }
        let mut controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w(px(192.)).child(self.filter.clone()));
        if chips.len() > 1 {
            let mist = theme.mist;
            let hover = theme.hover;
            for (id, label) in chips {
                let on = self.only == id;
                controls = controls.child(
                    div()
                        .id(SharedString::from(format!("chip-{id}")))
                        .px_3()
                        .py(px(6.))
                        .rounded_full()
                        .text_size(px(14.))
                        .cursor_pointer()
                        .when(on, |el| {
                            el.bg(theme.primary.mix_oklab(12., theme.panel))
                                .font_weight(FontWeight::MEDIUM)
                        })
                        .when(!on, |el| el.text_color(mist).hover(move |s| s.bg(hover)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.only = id.clone();
                            cx.notify();
                        }))
                        .child(label),
                );
            }
        }
        let many = kinds.len() > 1;
        let cell = |w: f32| div().w(px(w)).flex_none();
        let mut table = card(&theme).p_0().text_size(px(14.)).child(
            div()
                .flex()
                .gap_4()
                .px_4()
                .py(px(10.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.mist)
                .child(div().flex_1().min_w_0().child("Name"))
                .child(cell(176.).child("Status"))
                .child(cell(160.).child("Servers"))
                .child(cell(144.).child("CPU"))
                .child(cell(96.).text_right().child("Memory")),
        );
        let hover = theme.hover;
        for item in &shown {
            let (level, text) = states[&item.name].clone();
            let sum = totals(self.stats.get(&item.name).into_iter().flatten());
            let servers = item
                .servers
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
                .join(", ");
            let go = self.go.clone();
            let target = item.name.clone();
            table =
                table.child(
                    div()
                        .id(SharedString::from(format!("row-{}", item.name)))
                        .flex()
                        .items_center()
                        .gap_4()
                        .px_4()
                        .py(px(10.))
                        .border_t_1()
                        .border_color(theme.foreground.alpha(0.05))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .font_features(tabular())
                        .on_click(move |_, _, cx| go(Route::Item(target.clone()), cx))
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .truncate()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(item.label()),
                                )
                                .when(many, |el| el.child(kind_badge(&item.kind, &theme))),
                        )
                        .child(
                            cell(176.)
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_color(level_text(level, &theme))
                                .child(dot(level_dot(level, &theme)))
                                .child(div().truncate().child(text)),
                        )
                        .child(cell(160.).truncate().text_color(theme.mist).child(
                            if servers.is_empty() {
                                "\u{2014}".into()
                            } else {
                                servers
                            },
                        ))
                        .child(
                            cell(144.)
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().child(usage_bar(
                                    sum.measured.then_some(sum.cpu),
                                    100.,
                                    &theme,
                                )))
                                .child(
                                    div()
                                        .w_12()
                                        .flex_none()
                                        .text_right()
                                        .text_color(theme.mist)
                                        .child(if sum.measured {
                                            format!("{:.1}%", sum.cpu)
                                        } else {
                                            "\u{2014}".into()
                                        }),
                                ),
                        )
                        .child(cell(96.).text_right().text_color(theme.mist).child(
                            if sum.measured {
                                bytes(sum.memory as f64)
                            } else {
                                "\u{2014}".into()
                            },
                        )),
                );
        }
        if shown.is_empty() {
            table = table.child(
                div()
                    .px_4()
                    .pb_4()
                    .text_color(theme.mist)
                    .child("Nothing matches."),
            );
        }
        let operates = items
            .iter()
            .all(|item| crate::launch::may_in("operate", item.project.as_deref(), cx));
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_4()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .truncate()
                                    .font_family(DISPLAY)
                                    .font_weight(FontWeight::EXTRA_BOLD)
                                    .text_size(px(30.))
                                    .line_height(px(38.))
                                    .child(group_name(&self.name)),
                            )
                            .child(
                                div()
                                    .mt_1()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .child(format!(
                                        "{} {noun} · {} running normally",
                                        items.len(),
                                        items.len() - attention
                                    )),
                            ),
                    )
                    .children(operates.then(|| {
                        button("restart-all", "", Variant::Outline, Size::Small, &theme)
                            .disabled(self.pending)
                            .child(
                                icon("rotate-right")
                                    .size(px(12.))
                                    .text_color(theme.foreground),
                            )
                            .child(if self.pending {
                                "Restarting…"
                            } else {
                                "Restart all"
                            })
                            .when(!self.pending, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    let targets = restart_items.clone();
                                    this.act(cx, async move |api| {
                                        for (name, servers) in targets {
                                            for server in servers {
                                                api.restart_on(&name, &server).await?;
                                            }
                                        }
                                        Ok(Done::Nothing)
                                    });
                                }))
                            })
                    })),
            )
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(controls)
            .child(table)
            .into_any_element()
    }
}
