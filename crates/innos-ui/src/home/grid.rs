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
    pub spots: BTreeMap<String, Spots>,
}

pub fn columns(width: f32) -> i32 {
    if width < 1024. { 4 } else { 6 }
}

pub fn span(size: Option<Size>, cols: i32) -> (i32, i32) {
    let wide = cols.min((cols + 1) / 2);
    match size {
        Some(Size::Medium) => (wide, 1),
        Some(Size::Large) => (wide, 2),
        _ => (1, 1),
    }
}

fn hits(a: &Placed, b: &Placed) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

fn fits(placed: &[Placed], at: &Placed, cols: i32) -> bool {
    at.x >= 0
        && at.y >= 0
        && at.x + at.w <= cols
        && !placed.iter().any(|p| p.id != at.id && hits(p, at))
}

pub fn bottom(placed: &[Placed]) -> i32 {
    placed.iter().map(|p| p.y + p.h).max().unwrap_or(0).max(0)
}

pub fn first_free(placed: &[Placed], id: &str, w: i32, h: i32, cols: i32) -> Placed {
    let mut i = 0;
    loop {
        let at = Placed {
            id: id.to_owned(),
            w,
            h,
            x: i % cols,
            y: i / cols,
        };
        if fits(placed, &at, cols) {
            return at;
        }
        i += 1;
    }
}

fn nearest(placed: &[Placed], b: &Placed, cols: i32) -> Placed {
    let mut best = None;
    let mut distance = i32::MAX;
    for y in 0..=bottom(placed) + b.h {
        for x in 0..=(cols - b.w) {
            let at = Placed { x, y, ..b.clone() };
            let d = (x - b.x).abs() + (y - b.y).abs();
            if d < distance && fits(placed, &at, cols) {
                best = Some(at);
                distance = d;
            }
        }
    }
    best.unwrap_or_else(|| first_free(placed, &b.id, b.w, b.h, cols))
}

pub fn arrange(boxes: &[(String, i32, i32)], spots: &Spots, cols: i32) -> Vec<Placed> {
    let mut placed: Vec<Placed> = Vec::new();
    let mut later = Vec::new();
    for (id, w, h) in boxes {
        match spots.get(id) {
            Some(spot) => {
                let at = Placed {
                    id: id.clone(),
                    w: *w,
                    h: *h,
                    x: spot.x,
                    y: spot.y,
                };
                if fits(&placed, &at, cols) {
                    placed.push(at)
                } else {
                    later.push((id, *w, *h))
                }
            }
            None => later.push((id, *w, *h)),
        }
    }
    for (id, w, h) in later {
        let at = first_free(&placed, id, w, h, cols);
        placed.push(at);
    }
    placed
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

pub fn put(placed: &[Placed], b: Placed, cols: i32) -> Vec<Placed> {
    let at = Placed {
        x: b.x.clamp(0, (cols - b.w).max(0)),
        y: b.y.max(0),
        ..b
    };
    let others: Vec<Placed> = placed.iter().filter(|p| p.id != at.id).cloned().collect();
    let mut out = vec![at.clone()];
    out.extend(others.iter().filter(|p| !hits(p, &at)).cloned());
    let mut bumped: Vec<Placed> = others.into_iter().filter(|p| hits(p, &at)).collect();
    bumped.sort_by_key(|p| (p.y, p.x));
    for b in bumped {
        let next = nearest(&out, &b, cols);
        out.push(next);
    }
    out
}

pub fn to_spots(placed: &[Placed]) -> Spots {
    placed
        .iter()
        .map(|p| (p.id.clone(), Spot { x: p.x, y: p.y }))
        .collect()
}

pub fn spots_for(layout: &Layout, cols: i32) -> (Spots, bool) {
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
    fn fills_rows_in_reading_order() {
        let placed = arrange(&boxes(&["a", "b", "c", "d"]), &Spots::new(), 3);
        let spots: Vec<_> = placed.iter().map(|p| (p.x, p.y)).collect();
        assert_eq!(spots, vec![(0, 0), (1, 0), (2, 0), (0, 1)]);
    }

    #[test]
    fn put_bumps_the_one_in_the_way() {
        let placed = arrange(&boxes(&["a", "b"]), &Spots::new(), 3);
        let moved = put(
            &placed,
            Placed {
                id: "b".into(),
                w: 1,
                h: 1,
                x: 0,
                y: 0,
            },
            3,
        );
        let a = moved.iter().find(|p| p.id == "a").unwrap();
        assert!(!(a.x == 0 && a.y == 0));
    }
}
