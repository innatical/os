use std::{cell::Cell, f32::consts::PI, rc::Rc, time::Duration};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Pixels, Point, SharedString, StatefulInteractiveElement, Styled, canvas, div, fill, point, prelude::FluentBuilder,
    px, relative, size,
};
use jiff::{Timestamp, tz::TimeZone};

use crate::theme::Theme;

const LAND: &str = include_str!("geo/land.txt");
const ZONES: &str = include_str!("geo/zones.txt");
const OWNERS: &str = include_str!("geo/owners.txt");
const TOP: f32 = 80.0;

pub struct Zone {
    pub name: String,
    lat: f32,
    lon: f32,
    offset: Option<i32>,
    available: bool,
}

pub struct ZoneMap {
    cols: usize,
    rows: usize,
    land: Vec<(usize, usize)>,
    owner: Vec<usize>,
    cells: Vec<Option<usize>>,
    pub zones: Vec<Zone>,
}

fn distance(lat: f32, lon: f32, zone: &Zone) -> f32 {
    let mut dlon = (lon - zone.lon).abs();
    if dlon > 180.0 {
        dlon = 360.0 - dlon;
    }
    let dlon = dlon * ((lat + zone.lat) * 0.5 * PI / 180.0).cos();
    let dlat = lat - zone.lat;
    dlat * dlat + dlon * dlon
}

pub fn offset(name: &str) -> Option<i32> {
    let tz = TimeZone::get(name).ok()?;
    Some(tz.to_offset(Timestamp::now()).seconds())
}

impl ZoneMap {
    pub fn new(available: &[String]) -> Self {
        let rows: Vec<&str> = LAND.lines().filter(|l| !l.is_empty()).collect();
        let cols = rows.first().map_or(0, |r| r.len());
        let land: Vec<(usize, usize)> = rows
            .iter()
            .enumerate()
            .flat_map(|(r, line)| line.bytes().enumerate().filter(|(_, b)| *b == b'#').map(move |(c, _)| (c, r)))
            .collect();
        let zones: Vec<Zone> = ZONES
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                let name = parts.next()?;
                let lat = parts.next()?.parse().ok()?;
                let lon = parts.next()?.parse().ok()?;
                let available = available.is_empty() || available.iter().any(|z| z == name);
                Some(Zone { name: name.to_owned(), lat, lon, offset: available.then(|| offset(name)).flatten(), available })
            })
            .collect();
        let mut cells = vec![None; cols * rows.len()];
        for (i, &(c, r)) in land.iter().enumerate() {
            cells[r * cols + c] = Some(i);
        }
        let mut map = Self { cols, rows: rows.len(), land, owner: Vec::new(), cells, zones };
        let owners: Vec<usize> = OWNERS.split_whitespace().filter_map(|n| n.parse().ok()).collect();
        map.owner = map
            .land
            .iter()
            .enumerate()
            .map(|(i, &(c, r))| match owners.get(i).filter(|&&o| map.zones.get(o).is_some_and(|z| z.available)) {
                Some(&o) => o,
                None => {
                    let (lat, lon) = map.geo(c as f32 + 0.5, r as f32 + 0.5);
                    map.nearest(lat, lon).unwrap_or(usize::MAX)
                }
            })
            .collect();
        map
    }

    pub fn pick(&self, col: f32, row: f32) -> Option<usize> {
        let cell = (col >= 0.0 && row >= 0.0 && (col as usize) < self.cols && (row as usize) < self.rows)
            .then(|| self.cells[row as usize * self.cols + col as usize])
            .flatten();
        match cell {
            Some(i) => self.zones.get(self.owner[i]).map(|_| self.owner[i]),
            None => {
                let (lat, lon) = self.geo(col, row);
                self.nearest(lat, lon)
            }
        }
    }

    fn step(&self) -> f32 {
        360.0 / self.cols.max(1) as f32
    }

    fn geo(&self, col: f32, row: f32) -> (f32, f32) {
        (TOP - row * self.step(), -180.0 + col * self.step())
    }

    fn spot(&self, zone: &Zone) -> (f32, f32) {
        ((zone.lon + 180.0) / 360.0, (TOP - zone.lat) / (self.rows as f32 * self.step()))
    }

    pub fn nearest(&self, lat: f32, lon: f32) -> Option<usize> {
        (0..self.zones.len()).filter(|i| self.zones[*i].available).min_by(|a, b| distance(lat, lon, &self.zones[*a]).total_cmp(&distance(lat, lon, &self.zones[*b])))
    }

    pub fn find(&self, name: &str) -> Option<usize> {
        self.zones.iter().position(|z| z.available && z.name == name)
    }
}

pub fn city(name: &str) -> (String, String) {
    match name.split_once('/') {
        Some((region, rest)) if region != "Etc" => {
            (rest.rsplit('/').next().unwrap_or(rest).replace('_', " "), region.replace('_', " "))
        }
        _ => (name.rsplit('/').next().unwrap_or(name).to_owned(), String::new()),
    }
}

pub fn clock(name: &str) -> Option<String> {
    let tz = TimeZone::get(name).ok()?;
    let seconds = tz.to_offset(Timestamp::now()).seconds();
    let (sign, abs) = if seconds < 0 { ('−', -seconds) } else { ('+', seconds) };
    let utc = match (abs / 3600, abs % 3600 / 60) {
        (0, 0) => "UTC".to_owned(),
        (h, 0) => format!("UTC{sign}{h}"),
        (h, m) => format!("UTC{sign}{h}:{m:02}"),
    };
    Some(format!("{} · {utc}", Timestamp::now().to_zoned(tz).strftime(crate::format::time())))
}

fn daylight(lat: f32, lon: f32, sun: (f32, f32)) -> f32 {
    let (lat, lon, decl, sub) = (lat.to_radians(), lon.to_radians(), sun.0.to_radians(), sun.1.to_radians());
    let height = lat.sin() * decl.sin() + lat.cos() * decl.cos() * (lon - sub).cos();
    ((height + 0.12) / 0.24).clamp(0.0, 1.0)
}

fn sun() -> (f32, f32) {
    let now = Timestamp::now();
    let day = now.to_zoned(TimeZone::UTC).day_of_year() as f32;
    let hours = now.as_second().rem_euclid(86_400) as f32 / 3600.0;
    (-23.44 * (2.0 * PI / 365.0 * (day + 10.0)).cos(), -15.0 * (hours - 12.0))
}

pub struct MapView {
    pub map: Rc<ZoneMap>,
    pub selected: String,
    pub hover: Option<usize>,
    pub marks: Vec<usize>,
}

pub fn render(
    view: MapView,
    theme: &Theme,
    on_hover: impl Fn(Option<usize>, &mut App) + 'static,
    on_pick: impl Fn(String, &mut App) + 'static,
) -> AnyElement {
    let theme = *theme;
    let MapView { map, selected, hover, marks } = view;
    let chosen = map.find(&selected);
    let band = chosen.and_then(|i| map.zones[i].offset).or_else(|| offset(&selected));
    let bounds: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
    let store = bounds.clone();
    let painted = map.clone();
    let picture = canvas(
        move |b, _, _| store.set(b),
        move |b, _, window, _| {
            let map = &painted;
            let (cols, rows) = (map.cols as f32, map.rows as f32);
            let (pw, ph) = (f32::from(b.size.width) / cols, f32::from(b.size.height) / rows);
            let unit = pw.min(ph);
            let sun = sun();
            let band_color = theme.primary.mix_oklch(35.0, theme.accent.soft);
            let dot = |c: f32, r: f32, radius: f32| {
                let at = point(b.origin.x + px((c + 0.5) * pw - radius), b.origin.y + px((r + 0.5) * ph - radius));
                Bounds::new(at, size(px(radius * 2.0), px(radius * 2.0)))
            };
            for (i, &(c, r)) in map.land.iter().enumerate() {
                let owner = map.owner[i];
                let (lat, lon) = map.geo(c as f32 + 0.5, r as f32 + 0.5);
                let light = 0.4 + 0.6 * daylight(lat, lon, sun);
                let zone = map.zones.get(owner);
                let (color, radius) = if Some(owner) == chosen {
                    (theme.accent.soft.alpha(0.7 + 0.3 * light), unit * 0.42)
                } else if band.is_some() && zone.and_then(|z| z.offset) == band {
                    (band_color.alpha(0.45 + 0.55 * light), unit * 0.38)
                } else if Some(owner) == hover {
                    (theme.foreground.alpha(0.45 * light), unit * 0.36)
                } else {
                    (theme.foreground.alpha(0.26 * light), unit * 0.3)
                };
                window.paint_quad(fill(dot(c as f32, r as f32, radius), color).corner_radii(px(radius)));
            }
            let at = |zone: &Zone| {
                let (fx, fy) = map.spot(zone);
                (fx * cols - 0.5, fy * rows - 0.5)
            };
            for &i in &marks {
                let (c, r) = at(&map.zones[i]);
                window.paint_quad(fill(dot(c, r, unit * 0.7), theme.accent.soft.alpha(0.9)).corner_radii(px(unit * 0.7)));
            }
            if let Some(i) = hover.filter(|i| Some(*i) != chosen) {
                let (c, r) = at(&map.zones[i]);
                window.paint_quad(fill(dot(c, r, unit * 1.6), theme.foreground.alpha(0.12)).corner_radii(px(unit * 1.6)));
                window.paint_quad(fill(dot(c, r, unit * 0.7), theme.foreground).corner_radii(px(unit * 0.7)));
            }
            if let Some(i) = chosen {
                let (c, r) = at(&map.zones[i]);
                for (scale, alpha) in [(3.4, 0.12), (2.0, 0.25)] {
                    window.paint_quad(fill(dot(c, r, unit * scale), theme.primary.alpha(alpha)).corner_radii(px(unit * scale)));
                }
                window.paint_quad(fill(dot(c, r, unit * 1.1), theme.foreground).corner_radii(px(unit * 1.1)));
                window.paint_quad(fill(dot(c, r, unit * 0.65), theme.primary).corner_radii(px(unit * 0.65)));
            }
        },
    )
    .size_full();

    let locate = {
        let map = map.clone();
        let bounds = bounds.clone();
        move |position: Point<Pixels>| {
            let b = bounds.get();
            let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            let col = f32::from(position.x - b.origin.x) / w * map.cols as f32;
            let row = f32::from(position.y - b.origin.y) / h * map.rows as f32;
            map.pick(col, row)
        }
    };
    let pulse = chosen.map(|i| {
        let (fx, fy) = map.spot(&map.zones[i]);
        div().absolute().left(relative(fx)).top(relative(fy)).child(
            div()
                .absolute()
                .rounded_full()
                .border_1()
                .border_color(theme.accent.soft)
                .with_animation(
                    SharedString::from(format!("zone-pulse-{}", map.zones[i].name)),
                    Animation::new(Duration::from_millis(2400)).repeat(),
                    |el, t| {
                        let eased = 1.0 - (1.0 - t).powi(3);
                        let size = 6.0 + 30.0 * eased;
                        el.size(px(size)).left(px(-size / 2.0)).top(px(-size / 2.0)).opacity(0.8 * (1.0 - eased))
                    },
                ),
        )
    });
    let (moved, clicked) = (locate.clone(), locate);
    let on_hover = Rc::new(on_hover);
    let leave = on_hover.clone();
    let zones = map.clone();
    div()
        .id("zone-map")
        .relative()
        .w_full()
        .h(px(124.))
        .cursor_pointer()
        .on_mouse_move(move |event, _, cx| {
            let found = moved(event.position);
            if found != hover {
                on_hover(found, cx);
            }
        })
        .on_hover(move |inside, _, cx| {
            if !inside {
                leave(None, cx);
            }
        })
        .on_mouse_down(MouseButton::Left, move |event, _, cx| {
            if let Some(i) = clicked(event.position) {
                on_pick(zones.zones[i].name.clone(), cx);
            }
        })
        .child(picture)
        .when_some(pulse, |el, pulse| el.child(pulse))
        .into_any_element()
}
