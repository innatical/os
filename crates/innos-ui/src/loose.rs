//! Files and folders on the home screen and in the dock, which have no tile.
//! They're as tall as an app's tile, and a folder's front is the bottom of one.

use std::sync::Arc;

use gpui::Image;

use crate::{
    app_icon::accent_tones,
    apps::files::looks::Look,
    color::Color,
    icon::{Hue, gradient_across, shade_of, svg_at},
    icon_set,
    theme::{IconPack, Theme},
};

const BACK: &str = "M0.5 17.75C0.5 9.67 3.17 7 11.25 7L19.18 7C21.72 7 22.2 7.19 24.07 8.91L26.43 11.09C28.3 12.81 28.78 13 31.32 13L49.1 13C61.27 13 63.5 15.23 63.5 27.4L63.5 34L63.3 40L62.8 44L1.2 44L0.7 40L0.5 34Z";
const PAGE: &str = "M8 14.9C8 2.73 10.23 0.5 22.4 0.5L38.01 0.5C39.8 0.5 40.14 0.64 41.41 1.91L54.59 15.09C55.86 16.36 56 16.7 56 18.49L56 49.1C56 61.27 53.77 63.5 41.6 63.5L22.4 63.5C10.23 63.5 8 61.27 8 49.1Z";
const FOLD: &str = "M40 0.5L40 8.5C40 15.26 41.24 16.5 48 16.5L56 16.5Z";
/// A page with a folded corner, to put in a folder.
const SHEET: &str = "M0 7.2C0 1.11 1.11 0 7.2 0L19.01 0C19.9 0 20.07 0.07 20.7 0.7L29.3 9.3C29.93 9.93 30 10.1 30 10.99L30 39.6C30 45.01 29.01 46 23.6 46L6.4 46C0.99 46 0 45.01 0 39.6Z";
const CORNER: &str = "M20 0L20 5.2C20 9.26 20.74 10 24.8 10L30 10Z";
/// Where a folder's front starts.
const FRONT: f32 = 30.0;

/// The bottom of an app's tile, with smooth corners where it's cut off.
fn front() -> String {
    let start = FRONT + 12.8;
    let half = |y: f32| 31.5 * (1.0 - ((y - 32.0) / 31.5).clamp(0.0, 1.0).powf(3.4)).powf(1.0 / 3.4);
    let side: Vec<[f32; 2]> = (0..=60)
        .map(|i| start + (63.5 - start) * (i as f32 / 60.0 * std::f32::consts::FRAC_PI_2).sin())
        .map(|y| [half(y), y])
        .collect();
    let right = side.iter().map(|[x, y]| format!("L{:.2} {y:.2}", 32.0 + x));
    let left = side.iter().rev().map(|[x, y]| format!("L{:.2} {y:.2}", 32.0 - x));
    let (l, r) = (32.0 - half(start), 32.0 + half(start));
    format!(
        "M{l:.2} {start}C{l:.2} {} {:.2} {FRONT} {:.2} {FRONT}L{:.2} {FRONT}C{:.2} {FRONT} {r:.2} {} {r:.2} {start}{}Z",
        FRONT + 2.0,
        l + 2.0,
        l + 12.8,
        r - 12.8,
        r - 2.0,
        FRONT + 2.0,
        right.chain(left).collect::<String>()
    )
}

/// A rectangle with smooth corners.
fn card([x, y, w, h]: [f32; 4], radius: f32) -> String {
    let (e, c) = (radius * 1.6, radius * 0.2477);
    let (r, b) = (x + w, y + h);
    let corner = |from: [f32; 2], near: [f32; 2], far: [f32; 2], to: [f32; 2]| {
        let [from, near, far, to] = [from, near, far, to].map(|[x, y]| format!("{x:.2} {y:.2}"));
        format!("L{from}C{near} {far} {to}")
    };
    let path = [
        corner([x, y + e], [x, y + c], [x + c, y], [x + e, y]),
        corner([r - e, y], [r - c, y], [r, y + c], [r, y + e]),
        corner([r, b - e], [r, b - c], [r - c, b], [r - e, b]),
        corner([x + e, b], [x + c, b], [x, b - c], [x, b - e]),
    ]
    .concat();
    format!("M{}Z", &path[1..])
}

struct Colors {
    main: [Color; 2],
    mid: [Color; 2],
    back: [Color; 2],
    /// In light mode it's nearly white, as any lighter accent gets lost on the wallpaper.
    front: [Color; 2],
    paper: [Color; 2],
    ink: Color,
    /// A stand-in photo's sky, top and bottom, then its sun and hills.
    photo: [Color; 4],
}

impl Colors {
    fn of(theme: &Theme) -> Self {
        const WHITE: Color = Color::WHITE;
        const BLACK: Color = Color::BLACK;
        let (main, mid) = (accent_tones("main", theme), accent_tones("mid", theme));
        let Hue { soft, color } = match theme.dark {
            true => Hue { soft: theme.accent.soft, color: theme.accent.color },
            false => Hue::ink(theme),
        };
        let photo = match (theme.icons, theme.dark) {
            (IconPack::Duo, _) => [0xffb36b, 0xe8598b, 0xfff3d6, 0x5b2a6e].map(Color::hex),
            (_, true) => [main[1], mid[1], WHITE, color.mix_oklab(42.0, BLACK)],
            (_, false) => [mid[0], mid[1], WHITE, color],
        };
        if theme.dark {
            return Self {
                main,
                mid,
                back: [color.mix_oklab(88.0, BLACK), color.mix_oklab(66.0, BLACK)],
                front: main,
                paper: [soft.mix_oklab(14.0, WHITE), soft.mix_oklab(38.0, WHITE)],
                ink: color.mix_oklab(34.0, Color::hex(0x0b0d12)),
                photo,
            };
        }
        Self {
            main,
            mid,
            back: main,
            front: [soft.mix_oklab(4.0, WHITE), soft.mix_oklab(26.0, WHITE)],
            paper: [WHITE, soft.mix_oklab(14.0, WHITE)],
            ink: color,
            photo,
        }
    }
}

struct Art<'a> {
    theme: &'a Theme,
    defs: String,
    count: usize,
}

impl<'a> Art<'a> {
    fn new(theme: &'a Theme) -> Self {
        Self { theme, defs: String::new(), count: 0 }
    }

    fn id(&mut self) -> String {
        self.count += 1;
        format!("d{}", self.count)
    }

    fn fill(&mut self, [top, bottom]: [Color; 2], from: f32, to: f32) -> String {
        let id = self.id();
        self.defs += &gradient_across(&id, top, bottom, from, to);
        format!("url(#{id})")
    }

    /// Shadows, each with how far down it is, its blur and its strength. They're sRGB, as linear RGB bands dark art.
    fn shadow(&mut self, all: &[[f32; 3]]) -> String {
        let (id, shade) = (self.id(), shade_of(self.theme).css());
        let drops: String = all
            .iter()
            .map(|[down, blur, strength]| {
                format!(r#"<feDropShadow dx="0" dy="{down}" stdDeviation="{blur}" flood-color="{shade}" flood-opacity="{strength}"/>"#)
            })
            .collect();
        self.defs += &format!(
            r#"<filter id="{id}" color-interpolation-filters="sRGB" x="-30%" y="-30%" width="160%" height="170%">{drops}</filter>"#
        );
        format!(r#"filter="url(#{id})""#)
    }

    fn ground(&mut self) -> String {
        let (near, far) = if self.theme.dark { (0.3, 0.35) } else { (0.12, 0.2) };
        self.shadow(&[[0.6, 0.6, near], [2.5, 2.5, far]])
    }

    /// The shadow between one layer and the next.
    fn lift(&mut self, down: f32) -> String {
        self.shadow(&[[down, 1.1, if self.theme.dark { 0.45 } else { 0.28 }]])
    }

    fn photo(&mut self, [x, y, w, h]: [f32; 4], radius: f32, [top, bottom, sun, hills]: [Color; 4]) -> String {
        let (id, sky) = (self.id(), self.fill([top, bottom], y, y + h));
        self.defs += &format!(r#"<clipPath id="{id}"><path d="{}"/></clipPath>"#, card([x, y, w, h], radius));
        let land = [[0.0, 0.72], [0.3, 0.42], [0.55, 0.7], [0.72, 0.56], [1.0, 0.8], [1.0, 1.0], [0.0, 1.0]]
            .map(|[across, down]| format!("{:.2} {:.2}", x + w * across, y + h * down))
            .join("L");
        format!(
            r#"<g clip-path="url(#{id})"><rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{sky}"/><circle cx="{}" cy="{}" r="{}" fill="{}"/><path d="M{land}Z" fill="{}"/></g>"#,
            x + w * 0.68,
            y + h * 0.34,
            h * 0.13,
            sun.css(),
            hills.css(),
        )
    }

    fn finish(self, body: &str, size: f32) -> Arc<Image> {
        svg_at(size, format!("<defs>{}</defs>{body}", self.defs))
    }
}

/// What sticks out of a folder. It never repeats the folder's symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Inside {
    Paper,
    Papers,
    Fan,
    Photo,
    Record,
    Film,
    Pencil,
    Clipped,
    Chart,
    Notebook,
    Dividers,
    Code,
}

/// How a folder looks, which its name decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Folder {
    symbol: Option<&'static str>,
    inside: Inside,
}

/// Words in folders' names, with the symbol and contents for them. The first match counts.
const NAMED: [(&[&str], &str, Inside); 14] = [
    (&["documents"], "align-left", Inside::Fan),
    (&["downloads"], "download", Inside::Papers),
    (&["pictures", "photos", "images", "screenshots", "wallpapers", "camera"], "image", Inside::Photo),
    (&["music", "songs", "albums", "playlists", "recordings"], "music", Inside::Record),
    (&["videos", "movies", "films", "shows", "screencasts"], "film", Inside::Film),
    (&["desktop"], "display", Inside::Papers),
    (&["notes", "drafts", "writing", "journal", "diary", "blog"], "note-sticky", Inside::Pencil),
    (&["receipts", "invoices", "bills", "tax", "taxes", "expenses"], "credit-card", Inside::Clipped),
    (&["paperwork", "contracts", "forms", "letters", "attachments"], "align-left", Inside::Clipped),
    (&["reports", "finance", "finances", "budget", "budgets", "spreadsheets", "data"], "table", Inside::Chart),
    (&["school", "university", "college", "classes", "courses", "homework", "books", "recipes"], "book", Inside::Notebook),
    (&["archive", "archives", "backup", "backups"], "box-archive", Inside::Dividers),
    (&["developer", "development", "dev", "code", "coding", "src", "repos", "git", "github"], "code", Inside::Code),
    (&["projects", "work", "clients"], "list", Inside::Dividers),
];

impl Folder {
    const PLAIN: Self = Self { symbol: None, inside: Inside::Paper };

    pub fn symbol(self) -> Option<&'static str> {
        self.symbol
    }

    pub fn at(path: &str) -> Self {
        let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_lowercase();
        let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).collect();
        NAMED
            .iter()
            .find(|(names, ..)| names.iter().any(|name| words.contains(name)))
            .map_or(Self::PLAIN, |(_, symbol, inside)| Self { symbol: Some(*symbol), inside: *inside })
    }
}

pub fn folder(folder: Folder, size: f32, theme: &Theme) -> Arc<Image> {
    let colors = Colors::of(theme);
    let mut art = Art::new(theme);
    let (ground, lift) = (art.ground(), art.lift(0.5));
    let (back, paper) = (art.fill(colors.back, 7.0, 44.0), art.fill(colors.paper, 2.0, 44.0));
    let (behind, ink) = (art.fill(colors.mid, 2.0, 44.0), colors.ink.css());
    let strong = if theme.dark { ink.clone() } else { colors.main[1].css() };
    let sheet = |at: [f32; 4]| format!(r#"<path d="{}" fill="{paper}"/>"#, card(at, 5.0));
    let under = |at: [f32; 4]| format!(r#"<path d="{}" fill="{behind}"/>"#, card(at, 5.0));
    let tilted = |by: f32, art: String| format!(r#"<g transform="rotate({by} 32 44)" {lift}>{art}</g>"#);
    let folded = |x: f32, y: f32| {
        format!(
            r#"<g transform="translate({x} {y})"><path d="{SHEET}" fill="{paper}"/><path d="{CORNER}" fill="{}"/></g>"#,
            colors.mid[0].css()
        )
    };
    let inside = match folder.inside {
        Inside::Paper => format!("<g {lift}>{}</g>", sheet([6.0, 17.5, 52.0, 30.0])),
        Inside::Papers => {
            tilted(5.0, under([13.0, 7.0, 44.0, 46.0])) + &tilted(-3.0, sheet([7.0, 9.0, 46.0, 46.0]))
        }
        Inside::Fan => {
            let page = under([18.5, 6.5, 27.0, 46.0]);
            tilted(-13.0, page.clone()) + &tilted(13.0, page) + &tilted(0.0, folded(17.0, 2.5))
        }
        Inside::Photo => {
            let photo = art.photo([9.3, 6.3, 36.4, 28.0], 3.0, colors.photo);
            tilted(6.0, under([24.0, 6.5, 33.0, 40.0])) + &tilted(-4.0, sheet([6.5, 3.5, 42.0, 50.0]) + &photo)
        }
        Inside::Record => {
            let (record, middle) = match theme.dark {
                true => (ink, colors.mid[0].css()),
                false => (behind.clone(), colors.paper[0].css()),
            };
            let groove = colors.paper[0].alpha(0.4).css();
            format!(
                r#"<g {lift}><circle cx="39" cy="24" r="20" fill="{record}"/><circle cx="39" cy="24" r="14.5" fill="none" stroke="{groove}" stroke-width="1.3"/><circle cx="39" cy="24" r="6" fill="{middle}"/></g>"#
            ) + &tilted(-4.0, sheet([6.0, 5.0, 30.0, 46.0]))
        }
        Inside::Film => {
            let hole = colors.paper[0].css();
            let holes: String = [10.5, 20.0, 29.5, 39.0, 48.5]
                .map(|x| format!(r#"<path d="{}" fill="{hole}"/>"#, card([x, 6.5, 5.0, 4.4], 1.3)))
                .concat();
            let still = art.photo([9.5, 14.5, 45.0, 26.0], 2.5, colors.photo);
            format!(r#"<g {lift}><path d="{}" fill="{strong}"/>{holes}{still}</g>"#, card([6.0, 3.0, 52.0, 48.0], 5.0))
        }
        Inside::Pencil => {
            let (body, wood) = (colors.main[1].css(), colors.paper[0].css());
            let (body, stripe, tip) = match theme.dark {
                true => (body, ink, colors.mid[0].css()),
                false => (colors.mid[1].css(), body.clone(), body),
            };
            let pencil = format!(
                r#"<g transform="rotate(9 48 44)" {lift}><path d="M43 14.5L47.2 5.2Q48 3.6 48.8 5.2L53 14.5Z" fill="{wood}"/><path d="M46.1 7.7L47.2 5.2Q48 3.6 48.8 5.2L49.9 7.7Z" fill="{tip}"/><path d="M43 14.5h10V50h-10Z" fill="{body}"/><path d="M46.4 14.5h3.2V50h-3.2Z" fill="{stripe}"/></g>"#
            );
            tilted(-4.0, folded(9.5, 3.5)) + &pencil
        }
        Inside::Clipped => {
            let clip = format!(
                r#"<path d="M17.5 14V7.5A5 5 0 0 1 27.5 7.5V20A3 3 0 0 1 21.5 20V10" fill="none" stroke="{strong}" stroke-width="2.4" stroke-linecap="round"/>"#
            );
            tilted(6.0, under([24.0, 6.0, 32.0, 46.0])) + &tilted(-3.0, sheet([10.0, 5.5, 38.0, 46.0]) + &clip)
        }
        Inside::Chart => {
            let bars: String = [(16.5, 19.0, &behind), (25.0, 13.5, &strong), (33.5, 9.0, &behind)]
                .map(|(x, y, fill)| format!(r#"<path d="{}" fill="{fill}"/>"#, card([x, y, 5.5, 34.0 - y], 1.7)))
                .concat();
            tilted(6.0, under([25.0, 6.0, 32.0, 46.0])) + &tilted(-4.0, sheet([10.0, 3.0, 35.0, 46.0]) + &bars)
        }
        Inside::Notebook => {
            let (cover, ribbon) = match theme.dark {
                true => (ink, colors.mid[0].css()),
                false => (behind.clone(), strong),
            };
            let spine = colors.paper[0].alpha(0.35).css();
            let book = format!(
                r#"<path d="{}" fill="{cover}"/><path d="M18.5 3V50" stroke="{spine}" stroke-width="1.6"/><path d="M34.5 3h6v15.5l-3 -2.8l-3 2.8Z" fill="{ribbon}"/>"#,
                card([11.0, 3.0, 35.0, 48.0], 5.0)
            );
            tilted(7.0, sheet([27.0, 7.0, 28.0, 46.0])) + &tilted(-4.0, book)
        }
        Inside::Dividers => {
            let middle = art.fill([colors.paper[1], colors.mid[0]], 8.0, 50.0);
            [(38.0, 3.0, &behind), (24.0, 8.5, &middle), (10.0, 14.0, &paper)]
                .map(|(x, y, fill)| {
                    let (tab, page) = (card([x, y, 16.0, 14.0], 3.2), card([6.0, y + 6.0, 52.0, 34.0], 4.0));
                    format!(r#"<g fill="{fill}" {lift}><path d="{tab}"/><path d="{page}"/></g>"#)
                })
                .concat()
        }
        Inside::Code => {
            let (window, bright) = (if theme.dark { ink } else { strong }, colors.paper[0].css());
            let soft = colors.mid[0].css();
            let dots = [13.5, 18.0, 22.5].map(|x| format!(r#"<circle cx="{x}" cy="9" r="1.4" fill="{soft}"/>"#)).concat();
            let lines: String = [
                (13.0, 14.5, 9.0, &soft),
                (24.5, 14.5, 14.0, &bright),
                (17.5, 20.0, 15.0, &bright),
                (35.0, 20.0, 8.0, &soft),
                (17.5, 25.5, 8.0, &soft),
                (28.0, 25.5, 11.0, &bright),
            ]
            .map(|(x, y, w, fill)| format!(r#"<rect x="{x}" y="{y}" width="{w}" height="2.6" rx="1.3" fill="{fill}"/>"#))
            .concat();
            let window = format!(r#"<path d="{}" fill="{window}"/>{dots}{lines}"#, card([7.5, 4.0, 43.0, 48.0], 5.0));
            tilted(6.0, sheet([25.0, 6.5, 32.0, 46.0])) + &tilted(-3.0, window)
        }
    };
    let symbol = if theme.dark { colors.mid[1] } else { colors.main[1] }.css();
    let symbol = folder.symbol.map(|name| icon_set::nested(name, 2.3, [32.0, 47.0, 22.0], &symbol)).unwrap_or_default();
    let (front, shape, over) = (art.fill(colors.front, FRONT - 21.0, 64.0), front(), art.lift(-0.3));
    let rim = art.fill([Color::WHITE.alpha(0.4), Color::WHITE.alpha(0.0)], FRONT, 48.0);
    let body = format!(
        r#"<g {ground}><path d="{BACK}" fill="{back}"/><path d="{shape}" fill="{front}"/></g>{inside}<path d="{shape}" fill="{front}" {over}/><path d="{shape}" fill="none" stroke="{rim}"/>{symbol}"#
    );
    art.finish(&body, size)
}

/// A file with its type's symbol on it, or a print if it's a photo.
pub fn page(look: Look, size: f32, theme: &Theme) -> Arc<Image> {
    let colors = Colors::of(theme);
    let mut art = Art::new(theme);
    let ground = art.ground();
    if look.glyph == "file-image" {
        let paper = art.fill(colors.paper, 7.0, 57.0);
        let photo = art.photo([3.5, 10.0, 57.0, 44.0], 6.5, colors.photo);
        let print = card([0.5, 7.0, 63.0, 50.0], 9.0);
        return art.finish(&format!(r#"<path d="{print}" fill="{paper}" {ground}/>{photo}"#), size);
    }
    let vivid = theme.icons == IconPack::Duo;
    let slate = |tint: f32| theme.accent.color.mix_oklab(tint, Color::hex(0x23262d));
    let (sheet, fold) = match (theme.dark, vivid) {
        (true, true) => ([slate(22.0), slate(14.0)], [slate(48.0); 2]),
        (true, false) => (colors.main, [colors.paper[0]; 2]),
        (false, _) => (colors.paper, colors.mid),
    };
    let ink = if vivid { look.color(theme) } else { colors.ink }.css();
    let symbol = match look.glyph {
        "file" => String::new(),
        glyph if glyph.starts_with("file-") => icon_set::file_symbol(glyph, &ink)
            .map(|art| format!(r#"<g transform="translate(32 40) scale(3.9) translate(-12 -14.1)">{art}</g>"#))
            .unwrap_or_default(),
        glyph => icon_set::nested(&format!("solid-{glyph}"), icon_set::REGULAR, [32.0, 40.0, 25.0], &ink),
    };
    let (sheet, fold) = (art.fill(sheet, 0.5, 63.5), art.fill(fold, 0.0, 30.0));
    let body = format!(r#"<path d="{PAGE}" fill="{sheet}" {ground}/><path d="{FOLD}" fill="{fold}"/>{symbol}"#);
    art.finish(&body, size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{apps::files::looks::look, theme::Accent};

    #[test]
    fn a_folder_looks_like_its_name() {
        let inside = |path: &str| Folder::at(path).inside;
        assert_eq!(inside("~/Documents"), Inside::Fan);
        assert_eq!(inside("~/Documents/Tax 2025/"), Inside::Clipped);
        assert_eq!(inside("~/Pictures/old_screenshots"), Inside::Photo);
        assert_eq!(inside("~/Developer"), Inside::Code);
        assert_eq!(inside("~/Network"), Inside::Paper);
        assert_eq!(Folder::at("~"), Folder::PLAIN);
    }

    #[test]
    fn every_folder_symbol_is_built_in() {
        for (_, symbol, _) in NAMED {
            assert!(icon_set::has(symbol), "{symbol} isn't in icons.txt");
            assert!(icon_set::has(&format!("solid-folder+{symbol}")));
        }
    }

    #[test]
    fn nothing_is_bigger_than_a_tile() {
        for path in [front(), BACK.to_owned(), PAGE.to_owned()] {
            let numbers = path.split(|c: char| c.is_ascii_alphabetic() || c == ' ').filter_map(|n| n.parse::<f32>().ok());
            assert!(numbers.into_iter().all(|n| (0.5..=63.5).contains(&n)), "{path}");
        }
    }

    #[test]
    fn the_default_style_only_uses_the_accent() {
        for dark in [true, false] {
            let theme = Theme::new(Accent::GRAPHITE, dark);
            let files = ["a.pdf", "a.jpg", "a.zip", "a.rs", "a"].map(|name| page(look(name, "file", ""), 64.0, &theme));
            let named = NAMED.map(|(names, ..)| folder(Folder::at(names[0]), 64.0, &theme));
            for art in named.iter().chain(&[folder(Folder::PLAIN, 64.0, &theme)]).chain(&files) {
                let art = std::str::from_utf8(&art.bytes).unwrap();
                for hex in art.split('#').skip(1).filter_map(|rest| rest.get(..6)) {
                    if let Some(color) = Color::parse(&format!("#{hex}")) {
                        assert!(color.oklch().1 < 0.05, "#{hex} isn't gray");
                    }
                }
            }
        }
    }
}
