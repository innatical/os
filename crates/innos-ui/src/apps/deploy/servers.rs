use std::collections::{BTreeMap, HashMap};

use api::{Deployment, Stats, StatsRange, TrafficEntry};
use gpui::{
    AnyElement, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder, px,
};

use super::{
    Go, Route,
    map::{backdrop, surface},
    shared::{GREEN, Level, RED, amber_text, dot, level_text, marks, project_of, title},
};
use crate::{chart::sparkline, color::Color, parts::tabular, theme::Theme, widgets::icon};

const NARROWEST: f32 = 200.;
const GAP: f32 = 12.;
const PADDING: f32 = 16.;
const PROJECTS: usize = 4;
const BUSY: f64 = 90.;

/// How busy a server is, and how busy its processor was over the last hour. Nothing is measured before it's read.
#[derive(Default)]
pub struct Reading {
    cpu: Option<f64>,
    memory: Option<f64>,
    past: Vec<f64>,
}

impl Reading {
    fn new(stats: Stats) -> Self {
        let cores = stats.cpu.cores.len().max(1) as f64;
        Self {
            cpu: Some(stats.cpu.cores.iter().map(|c| f64::from(*c)).sum::<f64>() / cores),
            memory: Some(stats.memory.used as f64 / stats.memory.total.max(1) as f64 * 100.),
            past: stats.history.iter().map(|s| f64::from(s.cpu)).collect(),
        }
    }
}

pub async fn read(api: &api::Api, servers: &[String]) -> HashMap<String, Reading> {
    let found = futures::future::join_all(servers.iter().map(|id| api.stats(Some(id), StatsRange::Hour))).await;
    servers.iter().cloned().zip(found).filter_map(|(id, stats)| Some((id, Reading::new(stats.ok()?)))).collect()
}

/// How many cards go beside each other, keeping the last row from being nearly empty.
fn columns(servers: usize, room: f32) -> usize {
    let most = (((room + GAP) / (NARROWEST + GAP)) as usize).max(1);
    if servers <= most {
        return servers.max(1);
    }
    (most.div_ceil(2)..=most).rev().find(|c| servers.is_multiple_of(*c)).unwrap_or(most)
}

/// Each project with something on a server, and how many of its copies run there out of how many should.
fn running<'a>(view: &'a Deployment, server: &str) -> BTreeMap<&'a str, (u32, u32)> {
    let mut found: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    for item in &view.items {
        for on in item.servers.iter().filter(|s| s.id == server) {
            let (up, all) = found.entry(project_of(item)).or_default();
            *up += on.copies_running();
            *all += on.copies_running().max(1);
        }
    }
    found
}

fn card(entry: &TrafficEntry, reading: Option<&Reading>, view: &Deployment, go: &Go, theme: &Theme) -> gpui::Div {
    let edge = if entry.up { theme.foreground.alpha(0.14) } else { level_text(Level::Bad, theme).alpha(0.7) };
    let reading = reading.filter(|_| entry.up);
    let figure = |label: &'static str, value: Option<f64>| {
        div()
            .flex()
            .gap(px(6.))
            .text_color(theme.mist)
            .child(label)
            .child(
                div()
                    .font_features(tabular())
                    .text_color(if value.is_some_and(|v| v >= BUSY) { amber_text(theme) } else { theme.foreground })
                    .child(value.map_or("–".to_owned(), |v| format!("{v:.0}%"))),
            )
    };
    let projects = running(view, &entry.id);
    let shown = if projects.len() > PROJECTS + 1 { PROJECTS } else { projects.len() };
    let hidden = projects.len() - shown;
    let rows = projects.into_iter().take(shown).map(|(project, (up, all))| {
        let (go, target, ink) = (go.clone(), project.to_owned(), theme.foreground);
        div()
            .id(SharedString::from(format!("on-{}-{project}", entry.id)))
            .flex()
            .items_center()
            .gap_3()
            .h(px(24.))
            .cursor_pointer()
            .text_color(theme.mist)
            .hover(move |s| s.text_color(ink))
            .on_click(move |_, _, cx| go(Route::Project(target.clone()), cx))
            .child(div().flex_1().min_w_0().truncate().child(title(project, view)))
            .child(marks(up, all, theme))
    });
    let rows: Vec<_> = rows.collect();
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(10.))
        .px(px(14.))
        .py(px(12.))
        .rounded_2xl()
        .border_1()
        .border_color(edge)
        .bg(surface(theme))
        .text_size(px(14.))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(dot(Color::hex(if entry.up { GREEN } else { RED })))
                .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(entry.name.clone()))
                .when(!entry.up, |el| el.child(div().text_color(level_text(Level::Bad, theme)).child("Offline")))
                .when(entry.up && entry.entry, |el| {
                    el.child(icon("globe").size(px(13.)).flex_none().text_color(theme.mist))
                }),
        )
        .children(reading.map(|reading| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().h(px(40.)).child(sparkline(reading.past.clone(), theme)))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_between()
                        .gap_x_3()
                        .text_size(px(13.))
                        .child(figure("CPU", reading.cpu))
                        .child(figure("Memory", reading.memory)),
                )
        }))
        .when(!rows.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(theme.foreground.alpha(0.1))
                    .children(rows)
                    .when(hidden > 0, |el| {
                        el.child(div().h(px(24.)).text_color(theme.mist).child(format!("{hidden} more")))
                    }),
            )
        })
}

/// Every server, how busy it is and what runs on it.
pub fn draw(
    view: &Deployment,
    readings: Option<&HashMap<String, Reading>>,
    room: f32,
    go: &Go,
    theme: &Theme,
) -> Option<AnyElement> {
    let servers = &view.traffic.entries;
    if servers.is_empty() {
        return None;
    }
    let columns = columns(servers.len(), room - PADDING * 2.);
    let unread = Reading::default();
    let reading = |id: &String| readings.map_or(Some(&unread), |r| r.get(id));
    Some(
        div()
            .grid()
            .grid_cols(columns as u16)
            .gap(px(GAP))
            .p(px(PADDING))
            .rounded_2xl()
            .bg(backdrop(theme))
            .children(servers.iter().map(|entry| card(entry, reading(&entry.id), view, go, theme)))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_of_servers_come_out_even() {
        assert_eq!(columns(1, 800.), 1);
        assert_eq!(columns(3, 800.), 3);
        assert_eq!(columns(4, 800.), 2);
        assert_eq!(columns(5, 800.), 3);
        assert_eq!(columns(6, 800.), 3);
        assert_eq!(columns(3, 150.), 1);
    }
}
