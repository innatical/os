//! Turns an icon's colors into levels of one color, so that parts which touch can still be told apart.

use std::collections::BTreeMap;

pub type Lab = [f32; 3];

pub fn apart(a: Lab, b: Lab) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

pub fn smooth(low: f32, high: f32, v: f32) -> f32 {
    let t = ((v - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The levels a part can have. 1 stands out most, 0.5 is the quiet tone, and less lets the tile show through.
const LEVELS: [f32; 10] = [0.12, 0.24, 0.36, 0.5, 0.6, 0.68, 0.76, 0.84, 0.92, 1.0];
/// How far the quiet tone and the one that stands out most look from the tile, averaged over the accents.
const SEEN_DARK: [f32; 2] = [0.37, 0.6];
const SEEN_LIGHT: [f32; 2] = [0.22, 0.42];
const MOST_PARTS: usize = 12;
const NONE: u32 = u32::MAX;
const SPECK: u32 = u32::MAX - 1;

/// How a pixel on a blurred edge is mixed from the pixels on both of its sides.
type Blend = (usize, usize, f32);

struct Icon {
    labs: Vec<Lab>,
    shown: Vec<bool>,
    width: usize,
}

/// Regions of about the same color, which are drawn at the same level.
#[derive(Clone, Default)]
struct Part {
    color: Lab,
    area: f32,
    /// How much of its border is the icon's outline.
    outer: f32,
    /// How much of the icon's outline is its.
    outline: f32,
    /// How well its natural brightness stands out from the tile.
    loud: f32,
}

/// How long the border of each two parts is, and how different their colors are along it.
type Borders = Vec<Vec<(f32, f32)>>;

/// The level of each pixel.
pub fn levels(labs: &[Lab], shown: &[f32], width: usize, light_stands_out: bool, dark: bool) -> Vec<f32> {
    let loudness = |lab: &Lab| {
        let light = lab[0] + 0.3 * lab[2];
        if light_stands_out { light } else { 1.0 - light }
    };
    let mut icon = Icon { labs: labs.to_vec(), shown: shown.iter().map(|s| *s > 0.2).collect(), width };
    let mut sorted: Vec<f32> = (0..labs.len()).filter(|i| icon.shown[*i]).map(|i| loudness(&labs[i])).collect();
    sorted.sort_by(f32::total_cmp);
    let n = sorted.len();
    if n == 0 {
        return vec![1.0; labs.len()];
    }
    let large = |areas: &[usize], blends: &[Option<Blend>]| {
        let clean = n - blends.iter().flatten().count();
        areas.iter().filter(|area| **area * 100 > n).sum::<usize>() as f32 / clean.max(1) as f32
    };
    let (mut blends, mut regions, mut areas) = icon.regions();
    let first = large(&areas, &blends);
    if first < 0.8 {
        icon.calm();
        (blends, regions, areas) = icon.regions();
    }
    if first < 0.5 || large(&areas, &blends) < 0.8 {
        let (low, high) = (sorted[n / 25], sorted[n * 4 / 5].max(sorted[n / 25] + 0.1));
        return labs.iter().map(|lab| 0.45 + 0.55 * smooth(low, high, loudness(lab))).collect();
    }
    let typical: Vec<usize> = (0..areas.len() as u32)
        .filter(|region| areas[*region as usize] * 100 > n)
        .filter_map(|region| (0..labs.len()).filter(|i| regions[*i] == region).nth(areas[region as usize] / 2))
        .collect();
    for i in (0..labs.len()).filter(|i| shown[*i] > 0.0 && regions[*i] == NONE) {
        let whole = blends[i].filter(|(a, b, _)| regions[*a] != NONE && regions[*b] != NONE);
        blends[i] = whole.or_else(|| icon.mended(i, &regions, &typical));
    }
    let (part_of, mut parts, borders) = icon.parts(&regions, &areas);
    parts.iter_mut().for_each(|part| part.loud = loudness(&part.color));
    let chosen = choose(&parts, &borders, if dark { SEEN_DARK } else { SEEN_LIGHT });
    let falls = falls(&chosen, &parts, &borders);

    let mut sums = vec![(0.0_f32, 0.0_f32, 0.0_f32); areas.len()];
    for (region, lab) in regions.iter().zip(labs).filter(|(region, _)| **region != NONE) {
        let (sum, loud) = (&mut sums[*region as usize], loudness(lab));
        *sum = (sum.0 + 1.0, sum.1 + loud, sum.2 + loud * loud);
    }
    let shades: Vec<(f32, f32)> = (sums.into_iter())
        .map(|(n, sum, squares)| (sum / n.max(1.0), (squares / n.max(1.0) - (sum / n.max(1.0)).powi(2)).max(0.0).sqrt()))
        .collect();
    let level = |i: usize| {
        if regions[i] == NONE {
            return 1.0;
        }
        let (part, (mean, spread)) = (part_of[regions[i] as usize], shades[regions[i] as usize]);
        let below = ((mean + spread * 0.3 - loudness(&labs[i])) / (spread * 2.0).max(0.01)).clamp(0.0, 1.0);
        chosen[part] - falls[part] * smooth(0.012, 0.09, spread) * below
    };
    (0..labs.len()).map(|i| blends[i].map_or_else(|| level(i), |(a, b, t)| level(a) + (level(b) - level(a)) * t)).collect()
}

/// How far a gradient in each part can go down without reaching the parts below it.
fn falls(chosen: &[f32], parts: &[Part], borders: &Borders) -> Vec<f32> {
    (0..parts.len())
        .map(|i| {
            let below = (0..parts.len()).filter(|j| borders[i][*j].0 > 0.0 && chosen[*j] < chosen[i]);
            let most = if parts.len() == 1 { 0.5 } else { 0.3 };
            let room = below.map(|j| (chosen[i] - chosen[j]) * 0.6).fold(most, f32::min);
            room.min((chosen[i] - 0.4).max(0.0))
        })
        .collect()
}

/// The levels that keep touching parts apart, and otherwise make as much of the icon as possible stand out.
/// Parts that don't touch but have different colors are kept a little apart too.
fn choose(parts: &[Part], borders: &Borders, [quiet, loud]: [f32; 2]) -> Vec<f32> {
    let looks = LEVELS.map(|level| quiet * (level * 2.0).min(1.0) + (loud - quiet) * (level * 2.0 - 1.0).max(0.0));
    let alone = |part: &Part, level: f32| {
        let outline = smooth(0.3, 0.6, part.outline) * smooth(0.0, 0.12, part.loud);
        let holds = smooth(0.15, 0.5, part.outer).max(smooth(0.3, 0.45, part.area)).max(outline);
        0.7 * part.area * (1.0 - level) + 6.0 * (0.1 + 0.4 * holds - level).max(0.0)
    };
    let together = |i: usize, j: usize| {
        let (one, other, (length, differ)) = (&parts[i], &parts[j], borders[i][j]);
        let smaller = one.area.min(other.area);
        let (weight, differ, most) = if length > 0.0 {
            (smooth(0.0, 0.5, length) * smooth(0.0, 0.015, smaller), differ, 0.85 * loud)
        } else {
            (0.6 * smaller * one.outer * other.outer, apart(one.color, other.color), 0.0)
        };
        let strong = |part: &Part| part.color[1].hypot(part.color[2]);
        let tone = (one.color[0] - other.color[0]).hypot(strong(one) - strong(other)).clamp(0.6 * differ, differ);
        let (want, clear) = (0.13 * smooth(0.04, 0.14, differ), most * smooth(0.04, 0.22, tone));
        let (alike, order) = (1.0 - smooth(0.12, 0.25, differ), one.loud - other.loud);
        let swapped = 0.065 * smooth(0.0, 0.3, order.abs());
        let cost = |step: f32| {
            let merged = (1.0 - step.abs() / want.max(0.01)).max(0.0);
            let off = 0.4 * (clear - step.abs()).max(0.0) + 0.6 * alike * (step.abs() - 0.2).max(0.0);
            merged * merged + off / loud + if step * order < 0.0 { swapped } else { 0.0 }
        };
        (weight > 0.001).then(|| looks.map(|a| looks.map(|b| weight * cost(a - b))))
    };
    // Goes through the parts from the largest, and keeps the choices so far that cost the least.
    let mut kept = vec![(0.0_f32, 0.0_f32, [0_usize; MOST_PARTS])];
    for (i, part) in parts.iter().enumerate() {
        let pairs: Vec<_> = (0..i).filter_map(|j| Some((j, together(i, j)?))).collect();
        let mut next = Vec::with_capacity(kept.len() * LEVELS.len());
        for (cost, sunk, chosen) in &kept {
            for (a, level) in LEVELS.iter().enumerate() {
                let mut chosen = *chosen;
                chosen[i] = a;
                let cost = cost + alone(part, *level) + pairs.iter().map(|(j, pair)| pair[a][chosen[*j]]).sum::<f32>();
                next.push((cost, sunk + part.area * (1.0 - level * 2.0).max(0.0), chosen));
            }
        }
        let total = |(cost, sunk, _): &(f32, f32, _)| cost + 0.2 * sunk + 4.0 * (sunk - 0.2).max(0.0);
        next.sort_by(|a, b| total(a).total_cmp(&total(b)));
        next.truncate(150);
        kept = next;
    }
    kept[0].2[..parts.len()].iter().map(|a| LEVELS[*a]).collect()
}

impl Icon {
    /// The pixel some way from another, if it's on the icon.
    fn beside(&self, i: usize, across: isize, down: isize) -> Option<usize> {
        let (x, y) = ((i % self.width).checked_add_signed(across)?, (i / self.width).checked_add_signed(down)?);
        let j = y * self.width + x;
        (x < self.width && j < self.labs.len() && self.shown[j]).then_some(j)
    }

    fn on_rim(&self, i: usize, within: isize) -> bool {
        [(-within, 0), (within, 0), (0, -within), (0, within)].iter().any(|(x, y)| self.beside(i, *x, *y).is_none())
    }

    /// Evens out any texture, but not the edges between parts.
    fn calm(&mut self) {
        let near: Vec<(isize, isize)> = (-2..3).flat_map(|y| (-2..3).map(move |x| (x, y))).collect();
        for _ in 0..2 {
            self.labs = (0..self.labs.len())
                .map(|i| {
                    let here = self.labs[i];
                    if !self.shown[i] {
                        return here;
                    }
                    let (mut sum, mut count) = ([0.0; 3], 0.0);
                    for lab in near.iter().filter_map(|(x, y)| Some(self.labs[self.beside(i, *x, *y)?])) {
                        if apart(lab, here) < 0.12 {
                            (0..3).for_each(|c| sum[c] += lab[c]);
                            count += 1.0;
                        }
                    }
                    sum.map(|v| v / count)
                })
                .collect();
        }
    }

    /// Which pixels are on a blurred edge, and the mix of each of those that's between two clean ones.
    fn blends(&self) -> (Vec<bool>, Vec<Option<Blend>>) {
        let mixes = |i: usize| {
            let ways = [(1, 0), (0, 1), (1, 1), (1, -1)].into_iter();
            ways.flat_map(|(x, y)| (1..4_isize).map(move |far| (x * far, y * far, far))).filter_map(move |(x, y, far)| {
                let (a, b) = (self.beside(i, -x, -y)?, self.beside(i, x, y)?);
                let (from, to, here) = (self.labs[a], self.labs[b], self.labs[i]);
                let gap = apart(from, to);
                if gap < 0.065 * far as f32 {
                    return None;
                }
                let along = |lab: Lab| (0..3).map(|c| (lab[c] - from[c]) * (to[c] - from[c])).sum::<f32>() / (gap * gap);
                let t = along(here);
                if !(0.06..0.94).contains(&t) {
                    return None;
                }
                let on_line = apart(here, std::array::from_fn(|c| from[c] + (to[c] - from[c]) * t)) < gap * 0.2;
                let (before, after) = (self.beside(i, -x / far, -y / far)?, self.beside(i, x / far, y / far)?);
                let steady = along(self.labs[before]) < t - 0.03 && along(self.labs[after]) > t + 0.03;
                (on_line && steady).then_some((a, b, t, gap))
            })
        };
        let on_edges: Vec<_> = (0..self.labs.len()).filter(|i| self.shown[*i]).flat_map(|i| mixes(i).map(move |mix| (i, mix))).collect();
        let (mut mixed, mut blends, mut gaps) = (vec![false; self.labs.len()], vec![None; self.labs.len()], vec![0.0; self.labs.len()]);
        on_edges.iter().for_each(|(i, _)| mixed[*i] = true);
        for (i, (a, b, t, gap)) in on_edges {
            if !mixed[a] && !mixed[b] && gap >= gaps[i] {
                (blends[i], gaps[i]) = (Some((a, b, t)), gap);
            }
        }
        (mixed, blends)
    }

    /// The blurred edges, which region each other pixel is in, and how many pixels each has. Colors can
    /// change across a region, but not suddenly.
    fn regions(&self) -> (Vec<Option<Blend>>, Vec<u32>, Vec<usize>) {
        let (mixed, blends) = self.blends();
        let (mut regions, mut areas) = (vec![NONE; self.labs.len()], vec![]);
        for start in 0..self.labs.len() {
            if !self.shown[start] || mixed[start] || regions[start] != NONE {
                continue;
            }
            let (id, mut found, mut next) = (areas.len() as u32, vec![start], 0);
            regions[start] = id;
            while let Some(&i) = found.get(next) {
                next += 1;
                for (x, y) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                    let Some(j) = self.beside(i, x, y) else { continue };
                    if regions[j] == NONE && !mixed[j] && apart(self.labs[i], self.labs[j]) < 0.035 {
                        regions[j] = id;
                        found.push(j);
                    }
                }
            }
            let rim = found.iter().filter(|i| self.on_rim(**i, 2)).count() * 5 > found.len() * 4;
            if found.len() < self.labs.len() / if rim { 50 } else { 8000 } {
                found.into_iter().for_each(|i| regions[i] = SPECK);
            } else {
                areas.push(found.len());
            }
        }
        regions.iter_mut().filter(|region| **region == SPECK).for_each(|region| *region = NONE);
        (blends, regions, areas)
    }

    /// The two regions near a pixel that isn't in one which its color is most likely mixed from, or a pixel
    /// from elsewhere that's typical of its region if that's much closer.
    fn mended(&self, i: usize, regions: &[u32], typical: &[usize]) -> Option<Blend> {
        let mut near: Vec<(u32, isize, usize)> = vec![];
        for (x, y) in (-4..5_isize).flat_map(|y| (-4..5_isize).map(move |x| (x, y))) {
            let Some(j) = self.beside(i, x, y).filter(|j| regions[*j] != NONE) else { continue };
            let far = x * x + y * y;
            match near.iter_mut().find(|(region, ..)| *region == regions[j]) {
                Some(known) if known.1 > far => *known = (regions[j], far, j),
                Some(_) => {}
                None => near.push((regions[j], far, j)),
            }
        }
        if !self.shown[i] {
            return near.iter().min_by_key(|(_, far, _)| *far).map(|(.., j)| (*j, *j, 0.0));
        }
        let here = self.labs[i];
        let mixes = near.iter().flat_map(|a| near.iter().map(move |b| (a, b))).map(|(a, b)| {
            let (from, to) = (self.labs[a.2], self.labs[b.2]);
            let gap = apart(from, to).powi(2).max(1e-4);
            let t = ((0..3).map(|c| (here[c] - from[c]) * (to[c] - from[c])).sum::<f32>() / gap).clamp(0.0, 1.0);
            let off = apart(here, std::array::from_fn(|c| from[c] + (to[c] - from[c]) * t));
            (off + (a.1 + b.1) as f32 * 0.002, (a.2, b.2, t))
        });
        let typical = if self.on_rim(i, 4) { &[] } else { typical };
        let elsewhere = typical.iter().map(|j| (apart(here, self.labs[*j]) + 0.1, (*j, *j, 0.0)));
        mixes.chain(elsewhere).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, blend)| blend)
    }

    /// Sorts the regions into parts by color, but never puts two that differ where they touch in the same one.
    fn parts(&self, regions: &[u32], areas: &[usize]) -> (Vec<usize>, Vec<Part>, Borders) {
        let far = (self.width / 45).clamp(3, 5) as isize;
        let mut touching: BTreeMap<(u32, u32), (f32, f32)> = BTreeMap::new();
        let (mut colors, mut outline) = (vec![[0.0_f32; 3]; areas.len()], vec![0.0_f32; areas.len()]);
        for i in (0..regions.len()).filter(|i| regions[*i] != NONE) {
            let region = regions[i];
            (0..3).for_each(|c| colors[region as usize][c] += self.labs[i][c] / areas[region as usize] as f32);
            let around = [(far, 0), (0, far), (-far, 0), (0, -far)];
            outline[region as usize] += around.iter().filter(|(x, y)| self.beside(i, *x, *y).is_none()).count() as f32;
            for (x, y) in [(far, 0), (0, far)] {
                let Some(j) = self.beside(i, x, y).filter(|j| regions[*j] != NONE && regions[*j] != region) else { continue };
                let border = touching.entry((region.min(regions[j]), region.max(regions[j]))).or_default();
                *border = (border.0 + 1.0, border.1 + apart(self.labs[i], self.labs[j]));
            }
        }
        let mut near: Vec<Vec<(usize, f32, f32)>> = vec![vec![]; areas.len()];
        for (&(a, b), &(length, differ)) in &touching {
            near[a as usize].push((b as usize, length, differ / length));
            near[b as usize].push((a as usize, length, differ / length));
        }

        let all = areas.iter().sum::<usize>().max(1) as f32;
        let mut order: Vec<usize> = (0..areas.len()).collect();
        order.sort_by_key(|i| std::cmp::Reverse(areas[*i]));
        let (mut part_of, mut parts) = (vec![usize::MAX; areas.len()], Vec::<Part>::new());
        for region in order {
            let area = areas[region] as f32 / all;
            let differs = |part: usize| {
                near[region].iter().any(|(other, length, differ)| part_of[*other] == part && *length > 4.0 && *differ > 0.08)
            };
            let inner = near[region].iter().map(|(_, length, _)| length).sum::<f32>();
            let outer = outline[region] / (outline[region] + inner).max(1.0);
            let closest = |parts: &[Part], free: bool| {
                (0..parts.len())
                    .filter(|part| !free || !(differs(*part) || (parts[*part].outer / parts[*part].area - outer).abs() > 0.35))
                    .map(|part| (part, apart(parts[part].color, colors[region])))
                    .min_by(|a, b| a.1.total_cmp(&b.1))
            };
            let fits = closest(&parts, true).filter(|(_, off)| *off < 0.1).map(|(part, _)| part);
            let part = match fits {
                Some(part) => part,
                None if parts.is_empty() || (area > 0.004 && parts.len() < MOST_PARTS) => {
                    parts.push(Part { color: colors[region], ..Part::default() });
                    parts.len() - 1
                }
                None => closest(&parts, false).map_or(0, |(part, _)| part),
            };
            part_of[region] = part;
            let part = &mut parts[part];
            part.color = std::array::from_fn(|c| (part.color[c] * part.area + colors[region][c] * area) / (part.area + area));
            part.area += area;
            part.outer += area * outer;
            part.outline += outline[region] / outline.iter().sum::<f32>().max(1.0);
        }
        parts.iter_mut().for_each(|part| part.outer /= part.area);

        let mut borders = vec![vec![(0.0, 0.0); parts.len()]; parts.len()];
        for (&(a, b), &(length, differ)) in &touching {
            let (a, b) = (part_of[a as usize], part_of[b as usize]);
            if a != b {
                for (a, b) in [(a, b), (b, a)] {
                    borders[a][b].0 += length;
                    borders[a][b].1 += differ;
                }
            }
        }
        for border in borders.iter_mut().flatten().filter(|border| border.0 > 0.0) {
            border.1 /= border.0;
            border.0 /= (far * self.width as isize) as f32;
        }
        (part_of, parts, borders)
    }
}
