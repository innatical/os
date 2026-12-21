#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new((x, y): (i32, i32), (w, h): (i32, i32)) -> Self {
        Self { x, y, w, h }
    }

    fn right(self) -> i32 {
        self.x + self.w
    }

    fn bottom(self) -> i32 {
        self.y + self.h
    }

    pub fn overlaps(self, other: Rect) -> bool {
        self.x < other.right() && other.x < self.right() && self.y < other.bottom() && other.y < self.bottom()
    }

    pub fn touches(self, other: Rect) -> bool {
        let across = self.y < other.bottom() && other.y < self.bottom();
        let along = self.x < other.right() && other.x < self.right();
        (across && (self.right() == other.x || other.right() == self.x))
            || (along && (self.bottom() == other.y || other.bottom() == self.y))
    }
}

fn distance(a: (i32, i32), b: (i32, i32)) -> i64 {
    let (dx, dy) = (i64::from(a.0 - b.0), i64::from(a.1 - b.1));
    dx * dx + dy * dy
}

fn spot(placed: &[Rect], size: (i32, i32), want: (i32, i32)) -> (i32, i32) {
    let fits = |at: (i32, i32)| placed.iter().all(|p| !p.overlaps(Rect::new(at, size)));
    if fits(want) && placed.iter().any(|p| p.touches(Rect::new(want, size))) {
        return want;
    }
    let (w, h) = size;
    placed
        .iter()
        .flat_map(|p| {
            let y = want.1.clamp(p.y - h + 1, p.bottom() - 1);
            let x = want.0.clamp(p.x - w + 1, p.right() - 1);
            [(p.right(), y), (p.x - w, y), (x, p.bottom()), (x, p.y - h)]
        })
        .filter(|at| fits(*at))
        .min_by_key(|at| distance(*at, want))
        .unwrap_or_else(|| (placed.iter().map(|p| p.right()).max().unwrap_or(0), 0))
}

/// Puts the first screen at the origin and every other one against an edge, as close to where it's wanted as it can go.
pub fn settle(sizes: &[(i32, i32)], wanted: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let Some(&origin) = wanted.first() else { return Vec::new() };
    let relative = |i: usize| (wanted[i].0 - origin.0, wanted[i].1 - origin.1);
    let mut order: Vec<usize> = (1..sizes.len()).collect();
    order.sort_by_key(|&i| distance(relative(i), (0, 0)));
    let mut at = vec![(0, 0); sizes.len()];
    let mut placed = vec![Rect::new((0, 0), sizes[0])];
    for i in order {
        at[i] = spot(&placed, sizes[i], relative(i));
        placed.push(Rect::new(at[i], sizes[i]));
    }
    at
}

/// Nudges a screen being dragged so its edges and middle line up with its neighbours' when they're within reach.
pub fn snap(others: &[Rect], size: (i32, i32), at: (i32, i32), reach: i32) -> (i32, i32) {
    let pull = |at: i32, len: i32, lines: &mut dyn Iterator<Item = (i32, i32)>| {
        let ours = [at, at + len / 2, at + len];
        lines
            .flat_map(|(start, other)| {
                [start, start + other / 2, start + other].into_iter().flat_map(move |line| ours.map(|o| line - o))
            })
            .filter(|shift| shift.abs() <= reach)
            .min_by_key(|shift| shift.abs())
            .map_or(at, |shift| at + shift)
    };
    let x = pull(at.0, size.0, &mut others.iter().map(|r| (r.x, r.w)));
    let y = pull(at.1, size.1, &mut others.iter().map(|r| (r.y, r.h)));
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: (i32, i32) = (1920, 1080);

    #[test]
    fn keeps_a_layout_that_already_fits() {
        let sizes = [HD, (2560, 1440), (1080, 1920)];
        let wanted = [(0, 0), (1920, -200), (-1080, -400)];
        assert_eq!(settle(&sizes, &wanted), wanted);
    }

    #[test]
    fn the_primary_ends_up_at_the_origin() {
        assert_eq!(settle(&[HD, HD], &[(1920, 100), (0, 0)]), [(0, 0), (-1920, -100)]);
    }

    #[test]
    fn overlapping_screens_get_pushed_to_an_edge() {
        assert_eq!(settle(&[HD, HD], &[(0, 0), (1500, 50)]), [(0, 0), (1920, 50)]);
    }

    #[test]
    fn floating_screens_get_pulled_to_an_edge() {
        assert_eq!(settle(&[HD, (1280, 800)], &[(0, 0), (500, 1500)]), [(0, 0), (500, 1080)]);
    }

    #[test]
    fn screens_never_only_meet_at_a_corner() {
        let settled = settle(&[HD, HD], &[(0, 0), (1920, 1080)]);
        let (a, b) = (Rect::new(settled[0], HD), Rect::new(settled[1], HD));
        assert!(a.touches(b) && !a.overlaps(b));
    }

    #[test]
    fn a_shrunk_screen_pulls_its_neighbour_in() {
        let settled = settle(&[HD, (1536, 864), HD], &[(0, 0), (1920, 0), (3840, 0)]);
        assert_eq!(settled, [(0, 0), (1920, 0), (3456, 0)]);
    }

    #[test]
    fn snaps_to_nearby_edges_and_middles() {
        let others = [Rect::new((0, 0), HD)];
        assert_eq!(snap(&others, (1280, 800), (1925, 12), 20), (1920, 0));
        assert_eq!(snap(&others, (1280, 800), (330, 1090), 20), (320, 1080));
        assert_eq!(snap(&others, (1280, 800), (2000, 360), 20), (2000, 360));
    }
}
