use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Size {
    Small,
    Medium,
    Large,
}

pub const SIZES: [Size; 3] = [Size::Small, Size::Medium, Size::Large];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Spot {
    pub x: i32,
    pub y: i32,
}

pub type Spots = BTreeMap<String, Spot>;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Placed {
    pub id: String,
    pub w: i32,
    pub h: i32,
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Chosen {
    pub id: String,
    pub size: Size,
}

#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Layout {
    #[serde(default)]
    pub widgets: Option<Vec<Chosen>>,
    #[serde(default)]
    pub files: Vec<super::files::Kept>,
    /// What's kept in a server's dock. A desktop's compositor keeps its own.
    #[serde(default)]
    pub dock: Vec<innos_desktop_protocol::Pin>,
    #[serde(default)]
    pub spots: BTreeMap<String, Spots>,
    #[serde(default)]
    pub greeted: bool,
}

pub fn columns(width: f32) -> i32 {
    if width < 700. { 4 } else { 6 }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Grid {
    pub cols: i32,
    pub band: i32,
}

impl Grid {
    pub fn new(band: i32, fit: i32) -> Self {
        Self {
            cols: band + (fit - band).max(0) / 2 * 2,
            band,
        }
    }

    pub fn left(&self) -> i32 {
        (self.cols - self.band) / 2
    }
}

pub fn span(size: Option<Size>, grid: Grid) -> (i32, i32) {
    let wide = grid.band.min(2);
    match size {
        Some(Size::Medium) => (wide, 1),
        Some(Size::Large) => (wide, 2),
        _ => (1, 1),
    }
}

fn hits(a: &Placed, b: &Placed) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

fn fits(placed: &[Placed], at: &Placed, grid: Grid) -> bool {
    at.x >= 0
        && at.y >= 0
        && at.x + at.w <= grid.cols
        && !placed.iter().any(|p| p.id != at.id && hits(p, at))
}

pub fn bottom(placed: &[Placed]) -> i32 {
    placed.iter().map(|p| p.y + p.h).max().unwrap_or(0).max(0)
}

pub fn space_below(end: f32, screen: f32, covered: f32, row: f32) -> f32 {
    if end + covered <= screen { covered } else { covered + row }
}

/// How visible something `tall` that ends at `end` is, fading out as it goes past `clear` and under the dock.
pub fn above_dock(end: f32, tall: f32, clear: f32) -> f32 {
    (1. - (end - clear) / (tall * 0.6)).clamp(0., 1.)
}

pub fn first_free(placed: &[Placed], id: &str, w: i32, h: i32, grid: Grid) -> Placed {
    let (left, across) = if w > grid.band { (0, 1) } else { (grid.left(), grid.band) };
    let mut i = 0;
    loop {
        let at = Placed {
            id: id.to_owned(),
            w,
            h,
            x: left + i % across,
            y: i / across,
        };
        if fits(placed, &at, grid) {
            return at;
        }
        i += 1;
    }
}

pub fn nearest(placed: &[Placed], b: &Placed, grid: Grid) -> Placed {
    let mut best = None;
    let mut distance = i32::MAX;
    for y in 0..=bottom(placed) + b.h {
        for x in 0..=(grid.cols - b.w) {
            let at = Placed { x, y, ..b.clone() };
            let d = (x - b.x).abs() + (y - b.y).abs();
            if d < distance && fits(placed, &at, grid) {
                best = Some(at);
                distance = d;
            }
        }
    }
    best.unwrap_or_else(|| first_free(placed, &b.id, b.w, b.h, grid))
}

pub fn arrange(boxes: &[(String, i32, i32)], spots: &Spots, grid: Grid) -> Vec<Placed> {
    let mut placed: Vec<Placed> = Vec::new();
    let mut later = Vec::new();
    for (id, w, h) in boxes {
        match spots.get(id) {
            Some(spot) => {
                let at = Placed {
                    id: id.clone(),
                    w: *w,
                    h: *h,
                    x: if *w >= grid.cols { 0 } else { grid.left() + spot.x },
                    y: spot.y,
                };
                if fits(&placed, &at, grid) {
                    placed.push(at)
                } else {
                    later.push((id, *w, *h))
                }
            }
            None => later.push((id, *w, *h)),
        }
    }
    for (id, w, h) in later {
        let at = first_free(&placed, id, w, h, grid);
        placed.push(at);
    }
    placed
}

pub fn on_top(spots: &Spots, id: &str, h: i32) -> Spots {
    let mut moved: Spots = spots
        .iter()
        .map(|(k, s)| (k.clone(), Spot { x: s.x, y: s.y + h }))
        .collect();
    moved.insert(id.to_owned(), Spot { x: 0, y: 0 });
    moved
}

pub fn reading_order(boxes: &[(String, i32, i32)], spots: &Spots) -> Vec<(String, i32, i32)> {
    let mut known: Vec<_> = boxes
        .iter()
        .filter(|b| spots.contains_key(&b.0))
        .cloned()
        .collect();
    known.sort_by_key(|b| spots[&b.0].y * 1000 + spots[&b.0].x);
    known.extend(boxes.iter().filter(|b| !spots.contains_key(&b.0)).cloned());
    known
}

pub fn put(placed: &[Placed], b: Placed, grid: Grid) -> Vec<Placed> {
    let at = Placed {
        x: b.x.clamp(0, (grid.cols - b.w).max(0)),
        y: b.y.max(0),
        ..b
    };
    let others: Vec<Placed> = placed.iter().filter(|p| p.id != at.id).cloned().collect();
    let mut out = vec![at.clone()];
    out.extend(others.iter().filter(|p| !hits(p, &at)).cloned());
    let mut bumped: Vec<Placed> = others.into_iter().filter(|p| hits(p, &at)).collect();
    bumped.sort_by_key(|p| (p.y, p.x));
    for b in bumped {
        let next = nearest(&out, &b, grid);
        out.push(next);
    }
    out
}

pub fn to_spots(placed: &[Placed], grid: Grid) -> Spots {
    placed
        .iter()
        .map(|p| (p.id.clone(), Spot { x: p.x - grid.left(), y: p.y }))
        .collect()
}

pub fn spots_for(layout: &Layout, grid: Grid) -> (Spots, bool) {
    let cols = grid.band;
    if let Some(exact) = layout.spots.get(&cols.to_string()) {
        return (exact.clone(), true);
    }
    let near = layout
        .spots
        .keys()
        .filter_map(|k| k.parse::<i32>().ok())
        .min_by_key(|k| (k - cols).abs());
    (
        near.and_then(|n| layout.spots.get(&n.to_string()).cloned())
            .unwrap_or_default(),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxes(ids: &[&str]) -> Vec<(String, i32, i32)> {
        ids.iter().map(|id| (id.to_string(), 1, 1)).collect()
    }

    #[test]
    fn scrolls_by_at_least_a_row_or_not_at_all() {
        let scroll = |end: f32| (end + space_below(end, 780., 80., 160.) - 780.).max(0.);
        assert_eq!(scroll(672.), 0.);
        assert_eq!(scroll(700.), 0.);
        assert_eq!(scroll(701.), 161.);
    }

    #[test]
    fn fades_out_on_the_way_under_the_dock() {
        assert_eq!(above_dock(600., 100., 600.), 1.);
        assert_eq!(above_dock(630., 100., 600.), 0.5);
        assert_eq!(above_dock(661., 100., 600.), 0.);
    }

    #[test]
    fn fills_rows_in_reading_order() {
        let placed = arrange(&boxes(&["a", "b", "c", "d"]), &Spots::new(), Grid::new(3, 3));
        let spots: Vec<_> = placed.iter().map(|p| (p.x, p.y)).collect();
        assert_eq!(spots, vec![(0, 0), (1, 0), (2, 0), (0, 1)]);
    }

    #[test]
    fn fills_the_centered_band_first() {
        let grid = Grid::new(4, 11);
        assert_eq!((grid.cols, grid.left()), (10, 3));
        let placed = arrange(&boxes(&["a", "b", "c", "d", "e"]), &Spots::new(), grid);
        let spots: Vec<_> = placed.iter().map(|p| (p.x, p.y)).collect();
        assert_eq!(spots, vec![(3, 0), (4, 0), (5, 0), (6, 0), (3, 1)]);
    }

    #[test]
    fn full_width_rows_span_the_grid_wherever_saved() {
        let grid = Grid::new(4, 8);
        let mut all = vec![("hello".to_string(), grid.cols, 1)];
        all.extend(boxes(&["a", "b"]));
        let placed = arrange(&all, &Spots::new(), grid);
        assert_eq!((placed[0].x, placed[0].y), (0, 0));
        assert_eq!((placed[1].x, placed[1].y), (2, 1));
        let wider = Grid::new(4, 12);
        let again = arrange(&[("hello".to_string(), wider.cols, 1)], &to_spots(&placed, grid), wider);
        assert_eq!((again[0].x, again[0].y), (0, 0));
    }

    #[test]
    fn on_top_pushes_everything_down() {
        let spots = to_spots(&arrange(&boxes(&["a"]), &Spots::new(), Grid::new(4, 4)), Grid::new(4, 4));
        let moved = on_top(&spots, "hello", 1);
        assert_eq!(moved["a"], Spot { x: 0, y: 1 });
        assert_eq!(moved["hello"], Spot { x: 0, y: 0 });
    }

    #[test]
    fn spots_are_kept_relative_to_the_band() {
        let wide = Grid::new(6, 12);
        let placed = arrange(&boxes(&["a"]), &Spots::new(), wide);
        let moved = put(&placed, Placed { x: 0, ..placed[0].clone() }, wide);
        let spots = to_spots(&moved, wide);
        assert_eq!(spots["a"].x, -3);
        let wider = arrange(&boxes(&["a"]), &spots, Grid::new(6, 14));
        assert_eq!(wider[0].x, 1);
        let narrow = arrange(&boxes(&["a"]), &spots, Grid::new(6, 8));
        assert_eq!(narrow[0].x, 1);
    }

    #[test]
    fn put_bumps_the_one_in_the_way() {
        let grid = Grid::new(3, 3);
        let placed = arrange(&boxes(&["a", "b"]), &Spots::new(), grid);
        let moved = put(
            &placed,
            Placed {
                id: "b".into(),
                w: 1,
                h: 1,
                x: 0,
                y: 0,
            },
            grid,
        );
        let a = moved.iter().find(|p| p.id == "a").unwrap();
        assert!(!(a.x == 0 && a.y == 0));
    }
}
