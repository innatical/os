use std::collections::{HashMap, HashSet};

use api::{DeployedItem, Deployment};
use gpui::{
    AnyElement, FontWeight, InteractiveElement, IntoElement, ParentElement, PathBuilder, SharedString,
    StatefulInteractiveElement, Styled, canvas, div, point, prelude::FluentBuilder, px, relative,
};

use super::{
    Go, Route,
    shared::{Level, glyph, level_text, members, project_of, short_name, ticks, version},
};
use crate::{MONO, color::Color, parts::tabular, theme::Theme, widgets::icon};

const WIDEST: f32 = 270.;
/// How narrow a card can get before the map uses fewer columns.
const NARROWEST: f32 = 150.;
/// The space between columns, as a share of a card's width.
const BETWEEN: f32 = 0.4;
const ROWS: f32 = 28.;
const SHORT: f32 = 90.;
const TALL: f32 = 115.;

/// What a card says besides the service's name.
pub struct Facts {
    pub level: Level,
    pub domain: Option<String>,
    pub requests: Option<f64>,
    pub note: String,
}

#[derive(Debug, PartialEq)]
pub struct Place {
    pub name: String,
    pub column: usize,
    pub top: f32,
    pub height: f32,
}

#[derive(Debug, PartialEq)]
pub struct Plan {
    pub places: Vec<Place>,
    /// Which place connects to which.
    pub links: Vec<(usize, usize)>,
    pub columns: usize,
    pub height: f32,
}

/// How much of the map's width a card takes, with `columns` of them.
fn share(columns: usize) -> f32 {
    1. / spread(columns)
}

fn spread(columns: usize) -> f32 {
    columns as f32 + BETWEEN * columns.saturating_sub(1) as f32
}

/// How many columns fit in `width`.
pub fn most_columns(width: f32) -> usize {
    (1..=5).rev().find(|n| width * share(*n) >= NARROWEST).unwrap_or(1)
}

/// A project's services, and what they use from other projects.
pub fn around<'a>(view: &'a Deployment, project: &str) -> Vec<&'a DeployedItem> {
    let mut items = members(view, project);
    let used: HashSet<&String> = items.iter().flat_map(|i| i.uses.iter().chain(&i.databases)).collect();
    items.extend(view.items.iter().filter(|i| project_of(i) != project && used.contains(&i.name)));
    items
}

/// Services left of what they use, with databases at the right. Nothing when no two are connected.
pub fn plan(items: &[&DeployedItem], most: usize, tall: impl Fn(&DeployedItem) -> bool) -> Option<Plan> {
    let at: HashMap<&str, usize> = items.iter().enumerate().map(|(n, i)| (i.name.as_str(), n)).collect();
    let mut links: Vec<(usize, usize)> = items
        .iter()
        .enumerate()
        .flat_map(|(from, item)| item.uses.iter().chain(&item.databases).map(move |to| (from, to)))
        .filter_map(|(from, to)| Some((from, *at.get(to.as_str())?)))
        .filter(|(from, to)| from != to)
        .collect();
    links.sort();
    links.dedup();
    if links.is_empty() || most < 2 {
        return None;
    }
    let stored: Vec<bool> = items.iter().map(|i| i.database.is_some()).collect();
    let depths = depths(items.len(), &links, &stored);
    let deepest = (0..items.len()).filter(|n| !stored[*n]).map(|n| depths[n]).max().unwrap_or(0);
    let services = (deepest + 1).min(if stored.contains(&true) { most - 1 } else { most });
    let column = |n: usize| {
        if stored[n] {
            return services;
        }
        let alone = !links.iter().any(|(from, to)| (*from == n && !stored[*to]) || *to == n);
        if alone { services - 1 } else { depths[n].min(services - 1) }
    };
    let mut columns: Vec<Vec<usize>> = vec![Vec::new(); services + 1];
    for n in 0..items.len() {
        columns[column(n)].push(n);
    }
    columns.retain(|c| !c.is_empty());

    let mut rank = vec![0.; items.len()];
    for column in &mut columns {
        let pull = |n: usize| {
            let from: Vec<f32> = links.iter().filter(|(_, to)| *to == n).map(|(from, _)| rank[*from]).collect();
            if from.is_empty() { f32::MAX } else { from.iter().sum::<f32>() / from.len() as f32 }
        };
        let pulls: HashMap<usize, f32> = column.iter().map(|n| (*n, pull(*n))).collect();
        column.sort_by(|a, b| pulls[a].total_cmp(&pulls[b]));
        let middle = (column.len() - 1) as f32 / 2.;
        for (row, n) in column.iter().enumerate() {
            rank[*n] = row as f32 - middle;
        }
    }

    let size = |n: usize| if tall(items[n]) { TALL } else { SHORT };
    let high = |column: &[usize]| column.iter().map(|n| size(*n) + ROWS).sum::<f32>() - ROWS;
    let height = columns.iter().map(|c| high(c)).fold(0., f32::max);
    let mut places = Vec::new();
    let mut moved = vec![0; items.len()];
    for (number, column) in columns.iter().enumerate() {
        let mut top = (height - high(column)) / 2.;
        for n in column {
            moved[*n] = places.len();
            places.push(Place { name: items[*n].name.clone(), column: number, top, height: size(*n) });
            top += size(*n) + ROWS;
        }
    }
    let links = links.into_iter().map(|(from, to)| (moved[from], moved[to])).collect();
    Some(Plan { places, links, columns: columns.len(), height })
}

/// How many services a request goes through before each one. Services that use each other share a depth.
fn depths(count: usize, links: &[(usize, usize)], stored: &[bool]) -> Vec<usize> {
    fn depth(n: usize, links: &[(usize, usize)], stored: &[bool], known: &mut [Option<usize>], path: &mut Vec<usize>) -> usize {
        if let Some(known) = known[n] {
            return known;
        }
        path.push(n);
        let mut found = 0;
        for (from, _) in links.iter().filter(|(from, to)| *to == n && !stored[*from]) {
            if !path.contains(from) {
                found = found.max(depth(*from, links, stored, known, path) + 1);
            }
        }
        path.pop();
        known[n] = Some(found);
        found
    }
    let mut known = vec![None; count];
    (0..count).map(|n| depth(n, links, stored, &mut known, &mut Vec::new())).collect()
}

fn wires(plan: &Plan, theme: &Theme) -> AnyElement {
    let width = share(plan.columns);
    let ends: Vec<_> = plan
        .links
        .iter()
        .map(|(from, to)| {
            let (a, b) = (&plan.places[*from], &plan.places[*to]);
            let left = |p: &Place| p.column as f32 * width * (1. + BETWEEN);
            let (out, onward) = (left(a) + width, a.column < b.column);
            let into = if onward { left(b) } else { left(b) + width };
            (out, a.top + a.height / 2., into, b.top + b.height / 2., onward)
        })
        .collect();
    let ink = theme.foreground.alpha(0.2);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (origin, wide) = (bounds.origin, f32::from(bounds.size.width));
            for (x1, y1, x2, y2, onward) in &ends {
                let (x1, x2) = (x1 * wide, x2 * wide);
                let bend = ((x2 - x1).abs() / 2.).max(24.);
                let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));
                let mut line = PathBuilder::stroke(px(1.5));
                line.move_to(at(x1, *y1));
                let end = if *onward { x2 - bend } else { x2 + bend };
                line.cubic_bezier_to(at(x2, *y2), at(x1 + bend, *y1), at(end, *y2));
                if let Ok(path) = line.build() {
                    window.paint_path(path, ink);
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

fn card(
    item: &DeployedItem,
    name: String,
    facts: &Facts,
    faded: bool,
    go: Go,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let level = facts.level;
    let (fill, lit) = (surface(theme), if theme.dark { theme.card_surface } else { theme.sheet });
    let edge = match level {
        Level::Bad => level_text(Level::Bad, theme).alpha(0.7),
        _ => theme.foreground.alpha(0.14),
    };
    let target = item.name.clone();
    let line = |high: f32| div().flex().items_center().gap_2().h(px(high)).line_height(px(high)).min_w_0();
    div()
        .id(SharedString::from(format!("map-{}", item.name)))
        .flex()
        .flex_col()
        .gap(px(5.))
        .px(px(13.))
        .py(px(11.))
        .rounded_2xl()
        .overflow_hidden()
        .border_1()
        .border_color(edge)
        .bg(fill)
        .text_size(px(14.))
        .cursor_pointer()
        .hover(move |s| s.bg(lit))
        .when(faded, |el| el.opacity(0.35))
        .on_click(move |_, _, cx| go(Route::Item(target.clone()), cx))
        .child(
            line(20.)
                .child(icon(glyph(item)).size(px(14.)).flex_none().text_color(theme.mist))
                .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(name))
                .child(ticks(item, theme)),
        )
        .child(
            line(20.)
                .text_color(theme.mist)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(item.database.is_none(), |el| el.font_family(MONO).text_size(px(13.)))
                        .child(version(item)),
                )
                .children(facts.requests.map(|r| div().flex_none().font_features(tabular()).child(per_second(r)))),
        )
        .children(facts.domain.clone().map(|domain| {
            line(20.)
                .text_color(theme.mist)
                .child(icon("globe").size(px(14.)).flex_none().text_color(theme.mist))
                .child(div().min_w_0().truncate().child(domain))
        }))
        .child(
            line(16.)
                .text_size(px(12.))
                .text_color(level_text(level, theme))
                .child(div().min_w_0().truncate().child(facts.note.clone())),
        )
}

/// What cards lie on.
pub fn backdrop(theme: &Theme) -> Color {
    if theme.dark { theme.background } else { theme.accent.color.mix_oklch(14., Color::WHITE) }
}

pub fn surface(theme: &Theme) -> Color {
    if theme.dark { theme.sheet } else { Color::WHITE }
}

pub fn per_second(value: f64) -> String {
    if value > 0. && value < 10. { format!("{value:.1}/s") } else { format!("{}/s", value.round()) }
}

pub fn draw(
    plan: &Plan,
    view: &Deployment,
    project: &str,
    facts: impl Fn(&DeployedItem) -> Facts,
    faded: impl Fn(&DeployedItem) -> bool,
    go: &Go,
    theme: &Theme,
) -> AnyElement {
    let width = share(plan.columns);
    let cards = plan.places.iter().filter_map(|place| {
        let item = view.items.iter().find(|i| i.name == place.name)?;
        let name = if project_of(item) == project { short_name(item) } else { item.label() };
        Some(
            card(item, name, &facts(item), faded(item), go.clone(), theme)
                .absolute()
                .left(relative(place.column as f32 * width * (1. + BETWEEN)))
                .w(relative(width))
                .top(px(place.top))
                .h(px(place.height)),
        )
    });
    div()
        .rounded_2xl()
        .bg(backdrop(theme))
        .px_5()
        .py_6()
        .child(
            div()
                .relative()
                .mx_auto()
                .w_full()
                .max_w(px(WIDEST * spread(plan.columns)))
                .h(px(plan.height))
                .child(wires(plan, theme))
                .children(cards),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, database: bool, uses: &[&str]) -> DeployedItem {
        let database = database.then(|| {
            serde_json::json!({ "engine": "postgres", "version": "17", "port": 5432, "address": "", "writer": null })
        });
        serde_json::from_value(serde_json::json!({
            "name": name, "kind": "service", "database": database, "uses": uses,
        }))
        .unwrap()
    }

    fn columns(items: &[DeployedItem], most: usize) -> Vec<(String, usize)> {
        let items: Vec<_> = items.iter().collect();
        let plan = plan(&items, most, |_| false).unwrap();
        let mut found: Vec<_> = plan.places.into_iter().map(|p| (p.name, p.column)).collect();
        found.sort();
        found
    }

    fn at(list: &[(&str, usize)]) -> Vec<(String, usize)> {
        list.iter().map(|(name, column)| (name.to_string(), *column)).collect()
    }

    fn shop() -> Vec<DeployedItem> {
        vec![
            item("web", false, &["api"]),
            item("api", false, &["cache", "main"]),
            item("worker", false, &["main"]),
            item("main", true, &[]),
            item("cache", true, &[]),
        ]
    }

    #[test]
    fn requests_go_from_left_to_right() {
        let found = columns(&shop(), 5);
        assert_eq!(found, at(&[("api", 1), ("cache", 2), ("main", 2), ("web", 0), ("worker", 1)]));
        let found = columns(&shop(), 2);
        assert_eq!(found, at(&[("api", 0), ("cache", 1), ("main", 1), ("web", 0), ("worker", 0)]));
    }

    #[test]
    fn services_that_use_each_other_still_get_places() {
        let found = columns(&[item("a", false, &["b"]), item("b", false, &["a", "data"]), item("data", true, &[])], 5);
        assert_eq!(found.len(), 3);
        assert!(found.iter().all(|(name, column)| (name == "data") == (*column == found[2].1)));
    }

    #[test]
    fn cards_never_overlap() {
        let items = shop();
        let items: Vec<_> = items.iter().collect();
        let plan = plan(&items, 5, |i| i.name == "api").unwrap();
        for (n, a) in plan.places.iter().enumerate() {
            assert!(a.top >= 0. && a.top + a.height <= plan.height);
            for b in &plan.places[n + 1..] {
                assert!(a.column != b.column || a.top + a.height <= b.top || b.top + b.height <= a.top);
            }
        }
    }

    #[test]
    fn nothing_connected_has_no_map() {
        let (a, b) = (item("a", false, &[]), item("b", false, &["gone"]));
        assert_eq!(plan(&[&a, &b], 5, |_| false), None);
    }

    #[test]
    fn fewer_columns_in_less_space() {
        assert_eq!(most_columns(1000.), 5);
        assert_eq!(most_columns(600.), 3);
        assert_eq!(most_columns(300.), 1);
    }
}
