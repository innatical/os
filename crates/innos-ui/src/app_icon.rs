//! The icons of our own apps. Each is one drawing in `app_icons`, whose colors are tones like `{main}`
//! that are worked out for the icon style, the theme and the accent color.

use std::{sync::Arc, time::Duration};

use gpui::{App, ImageSource, RenderImage, Window};
use jiff::Zoned;

use crate::{
    color::Color,
    icon::{Builtin, Hue, Icons, gradient_across},
    theme::{IconPack, Theme},
};

/// An app that ships with innaticalOS but isn't part of the interface.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Shipped {
    Calculator,
    Calendar,
    Clock,
    Mail,
    Notes,
    Photos,
    Weather,
}

/// What a live icon shows, so it's only drawn again when that's different.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Showing {
    Time { hour: i8, minute: i8 },
    Day(i8),
}

impl Shipped {
    pub fn with_id(id: &str) -> Option<Self> {
        Some(match id {
            "calculator" => Self::Calculator,
            "calendar" => Self::Calendar,
            "clock" => Self::Clock,
            "mail" => Self::Mail,
            "notes" => Self::Notes,
            "photos" => Self::Photos,
            "weather" => Self::Weather,
            _ => return None,
        })
    }

    /// What it shows just now, if that ever changes.
    pub(crate) fn showing(self, now: &Zoned) -> Option<Showing> {
        match self {
            Self::Clock => Some(Showing::Time { hour: now.hour(), minute: now.minute() }),
            Self::Calendar => Some(Showing::Day(now.day())),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Drawing {
    App(Builtin),
    Shipped(Shipped),
}

impl Drawing {
    fn shapes(self) -> &'static str {
        match self {
            Self::App(Builtin::Files) => include_str!("app_icons/files.svg"),
            Self::App(Builtin::Store) => include_str!("app_icons/store.svg"),
            Self::App(Builtin::System) => include_str!("app_icons/system.svg"),
            Self::App(Builtin::Settings) => include_str!("app_icons/settings.svg"),
            Self::App(Builtin::Deploy) => include_str!("app_icons/deploy.svg"),
            Self::App(Builtin::Secrets) => include_str!("app_icons/secrets.svg"),
            Self::App(Builtin::Terminal) => include_str!("app_icons/terminal.svg"),
            Self::App(Builtin::Manual) => include_str!("app_icons/manual.svg"),
            Self::Shipped(Shipped::Calculator) => include_str!("app_icons/calculator.svg"),
            Self::Shipped(Shipped::Calendar) => include_str!("app_icons/calendar.svg"),
            Self::Shipped(Shipped::Clock) => include_str!("app_icons/clock.svg"),
            Self::Shipped(Shipped::Mail) => include_str!("app_icons/mail.svg"),
            Self::Shipped(Shipped::Notes) => include_str!("app_icons/notes.svg"),
            Self::Shipped(Shipped::Photos) => include_str!("app_icons/photos.svg"),
            Self::Shipped(Shipped::Weather) => include_str!("app_icons/weather.svg"),
        }
    }

    /// Its own colors for the Vivid style, and the one that stands out from them.
    pub(crate) fn hue(self, dark: bool) -> (Hue, Color) {
        let (soft, color, spark) = match (self, dark) {
            (Self::App(Builtin::Files), _) => (0x5cabff, 0x1f6bea, 0xffd25e),
            (Self::App(Builtin::Store), _) => (0xff86b0, 0xe2367c, 0xffe08a),
            (Self::App(Builtin::System), _) => (0x45d9ae, 0x0c8f70, 0xff8a5c),
            (Self::App(Builtin::Settings), false) => (0x8791a3, 0x454d5c, 0x6fc3ff),
            (Self::App(Builtin::Settings), true) => (0xb4bfd1, 0x6d7a93, 0x6fc3ff),
            (Self::App(Builtin::Deploy), _) => (0x8a7dff, 0x4a35d4, 0xffb03a),
            (Self::App(Builtin::Secrets), _) => (0xb58cff, 0x6a3fe0, 0xffd25e),
            (Self::App(Builtin::Terminal), _) => (0xffc94d, 0xd98a00, 0x5ff0b0),
            (Self::App(Builtin::Manual), _) => (0xff9080, 0xd63d34, 0xffe08a),
            (Self::Shipped(Shipped::Calculator), _) => (0x9a96ff, 0x5a55e0, 0xffd25e),
            (Self::Shipped(Shipped::Calendar), _) => (0xff8a80, 0xe0403a, 0xffe08a),
            (Self::Shipped(Shipped::Clock), _) => (0xffab5e, 0xea6312, 0xff5a4f),
            (Self::Shipped(Shipped::Mail), _) => (0x74b7ff, 0x2b74f0, 0xffd25e),
            (Self::Shipped(Shipped::Notes), _) => (0xffd75e, 0xeba400, 0xff8a5c),
            (Self::Shipped(Shipped::Photos), _) => (0xff9acb, 0xdd3f90, 0xffe08a),
            (Self::Shipped(Shipped::Weather), _) => (0x7fd4ff, 0x0e93d8, 0xffd25e),
        };
        (Hue { soft: Color::hex(soft), color: Color::hex(color) }, Color::hex(spark))
    }

    /// The drawing for a tile, and the gradients and shadow it uses.
    pub(crate) fn draw(self, showing: Option<Showing>, theme: &Theme, pack: IconPack) -> (String, String) {
        let mut art = self.shapes().to_owned();
        for (name, value) in showing.map(filled).unwrap_or_default() {
            art = art.replace(name, &value);
        }
        let (hue, spark) = self.hue(theme.dark);
        let tones = Tones::of(hue, spark, theme, pack);
        let mut defs = lift(theme, tones.shade);
        for (name, [top, bottom]) in tones.all {
            if top == bottom {
                art = art.replace(&format!("{{{name}}}"), &top.css());
            } else {
                art = art.replace(&format!("{{{name}}}"), &format!("url(#tone-{name})"));
                defs += &tone(name, [top, bottom]);
            }
        }
        (art.replace("{lift}", "url(#lift)"), defs)
    }
}

fn tone(name: &str, [top, bottom]: [Color; 2]) -> String {
    gradient_across(&format!("tone-{name}"), top, bottom, 10.0, 54.0)
}

/// The gradients for an app's icon in two tones, `tone-main` and `tone-mid`.
pub(crate) fn two_tones(own: Hue, theme: &Theme, pack: IconPack) -> String {
    let tones = Tones::of(own, own.soft, theme, pack).all;
    tones.into_iter().filter(|(name, _)| ["main", "mid"].contains(name)).map(|(name, colors)| tone(name, colors)).collect()
}

/// The Default style's `main`, `mid` or another tone, top and bottom.
pub(crate) fn accent_tones(name: &str, theme: &Theme) -> [Color; 2] {
    let accent = Hue { soft: theme.accent.soft, color: theme.accent.color };
    let tones = Tones::of(accent, accent.soft, theme, IconPack::Paper).all;
    tones.into_iter().find(|(tone, _)| *tone == name).expect("a tone's name").1
}

/// The small shadow between one layer of a drawing and the next.
fn lift(theme: &Theme, shade: Color) -> String {
    let strength = if theme.dark { 0.45 } else { 0.28 };
    format!(
        r#"<filter id="lift" color-interpolation-filters="sRGB" x="-30%" y="-30%" width="160%" height="170%"><feDropShadow dx="0" dy=".7" stdDeviation="1.1" flood-color="{}" flood-opacity="{strength}"/></filter>"#,
        shade.css()
    )
}

/// The colors of a drawing, top and bottom.
///
/// - `main`, `mid` and `far` go from what stands out most to what's furthest back
/// - `back` is `mid`, or a deep color where `mid` is too close to `main` to tell them apart
/// - `pale` is a brighter `main`, and `sheet` is a bit of paper that shows from behind it
/// - `ink` is for details on those
/// - `spark` is the one part that should catch the eye, for icons that have one
/// - `sun` is `spark` with the Vivid style, and quieter with the Default one
/// - `face` and `mark` are a dial and what's on it
struct Tones {
    all: [(&'static str, [Color; 2]); 11],
    shade: Color,
}

impl Tones {
    fn of(own: Hue, own_spark: Color, theme: &Theme, pack: IconPack) -> Self {
        const WHITE: Color = Color::WHITE;
        const BLACK: Color = Color::BLACK;
        let vivid = pack == IconPack::Duo;
        let Hue { soft, color } = match (vivid, theme.dark) {
            (true, _) => own,
            (false, true) => Hue { soft: theme.accent.soft, color: theme.accent.color },
            (false, false) => Hue::ink(theme),
        };
        let flat = |color: Color| [color, color];
        if theme.dark {
            let pale = [soft.mix_oklab(22.0, WHITE), soft.mix_oklab(50.0, WHITE)];
            let mid = [soft.mix_oklab(55.0, color), color];
            return Self {
                all: [
                    ("main", [soft.mix_oklab(62.0, WHITE), soft]),
                    ("mid", mid),
                    ("sun", if vivid { flat(own_spark) } else { mid }),
                    ("far", [color.mix_oklab(62.0, Color::hex(0x1a1d24)), color.mix_oklab(45.0, Color::hex(0x101318))]),
                    ("pale", pale),
                    ("back", mid),
                    ("ink", flat(color.mix_oklab(22.0, Color::hex(0x0b0d12)))),
                    ("sheet", pale),
                    ("spark", flat(if vivid { own_spark } else { WHITE })),
                    ("face", flat(color.mix_oklab(26.0, Color::hex(0x0d1016)))),
                    ("mark", flat(soft.mix_oklab(22.0, WHITE))),
                ],
                shade: BLACK,
            };
        }
        if vivid {
            let deep = color.mix_oklab(50.0, BLACK);
            let mid = [soft.mix_oklab(48.0, WHITE), soft.mix_oklab(66.0, WHITE)];
            return Self {
                all: [
                    ("main", [WHITE, soft.mix_oklab(14.0, WHITE)]),
                    ("mid", mid),
                    ("sun", flat(own_spark)),
                    ("far", [color.mix_oklab(55.0, soft), color.mix_oklab(82.0, BLACK)]),
                    ("pale", [WHITE, soft.mix_oklab(8.0, WHITE)]),
                    ("back", [color.mix_oklab(78.0, BLACK), color.mix_oklab(62.0, BLACK)]),
                    ("ink", flat(deep)),
                    ("sheet", mid),
                    ("spark", flat(own_spark)),
                    ("face", flat(soft.mix_oklab(14.0, WHITE))),
                    ("mark", flat(deep)),
                ],
                shade: color.mix_oklab(45.0, BLACK),
            };
        }
        let main = [soft.mix_oklab(65.0, color), color];
        let mid = [soft.mix_oklab(72.0, WHITE), soft.mix_oklab(92.0, WHITE)];
        let paper = flat(color.mix_oklab(6.0, WHITE));
        Self {
            all: [
                ("main", main),
                ("mid", mid),
                ("sun", mid),
                ("far", [soft.mix_oklab(38.0, WHITE), soft.mix_oklab(52.0, WHITE)]),
                ("pale", [soft.mix_oklab(45.0, color), color.mix_oklab(94.0, BLACK)]),
                ("back", mid),
                ("ink", paper),
                ("sheet", paper),
                ("spark", flat(color.mix_oklab(76.0, BLACK))),
                ("face", paper),
                ("mark", flat(color.mix_oklab(62.0, BLACK))),
            ],
            shade: color,
        }
    }
}

/// What goes in the parts of a drawing that change.
fn filled(showing: Showing) -> Vec<(&'static str, String)> {
    match showing {
        Showing::Time { hour, minute } => {
            let (hour, minute) = (f32::from(hour), f32::from(minute));
            vec![("{hour}", (hour % 12.0 * 30.0 + minute / 2.0).to_string()), ("{minute}", (minute * 6.0).to_string())]
        }
        Showing::Day(day) => vec![("{day}", number(day))],
    }
}

/// Allo ExtraBold's digits, 20 tall: how wide each is, then its outline. An SVG can't use our fonts by name.
const DIGITS: &str = include_str!("app_icons/digits.txt");

/// A number's outline, centered on 0 from side to side.
fn number(value: i8) -> String {
    let digits: Vec<(f32, &str)> = value
        .to_string()
        .bytes()
        .filter_map(|digit| DIGITS.lines().nth(usize::from(digit - b'0'))?.split_once(' '))
        .filter_map(|(width, outline)| Some((width.parse().ok()?, outline)))
        .collect();
    let mut x = -digits.iter().map(|(width, _)| width).sum::<f32>() / 2.0;
    let mut out = String::new();
    for (width, outline) in digits {
        out += &format!(r#"<path d="{outline}" transform="translate({x:.2} 0)"/>"#);
        x += width;
    }
    out
}

pub(crate) fn shipped(app: Shipped, theme: &Theme, cx: &mut App) -> ImageSource {
    match app.showing(&Zoned::now()) {
        Some(_) => live(app, *theme),
        None => cx.global_mut::<Icons>().drawn(Drawing::Shipped(app), theme, theme.icons).into(),
    }
}

/// A live icon's picture for right now. The last one stays until the next has been drawn, and is then freed.
fn live(app: Shipped, theme: Theme) -> ImageSource {
    ImageSource::Custom(Arc::new(move |window: &mut Window, cx: &mut App| {
        tick(cx);
        let showing = app.showing(&Zoned::now())?;
        let wanted = cx.global_mut::<Icons>().live(app, showing, &theme);
        let ready = wanted.clone().use_render_image(window, cx);
        let icon = cx.global_mut::<Icons>().shown(app, &theme);
        let Some(ready) = ready else { return icon.picture.clone().map(Ok) };
        let old = icon.picture.replace(ready.clone()).filter(|old| old.id != ready.id);
        let stale = std::mem::take(&mut icon.stale);
        if let Some(old) = old {
            window.on_next_frame(move |window, cx| cx.drop_image(old, Some(window)));
        }
        for image in stale {
            image.remove_asset(cx);
        }
        Some(Ok(ready))
    }))
}

/// One live icon as it's on screen.
#[derive(Default)]
pub(crate) struct Shown {
    pub wanted: Option<(Showing, Arc<gpui::Image>)>,
    pub picture: Option<Arc<RenderImage>>,
    pub stale: Vec<Arc<gpui::Image>>,
}

/// Draws everything again when the minute changes, for as long as there's a live icon to draw.
fn tick(cx: &mut App) {
    if std::mem::replace(&mut cx.global_mut::<Icons>().ticking, true) {
        return;
    }
    let now = Zoned::now();
    let left = 60_000 - (i64::from(now.second()) * 1000 + i64::from(now.millisecond()));
    let wait = Duration::from_millis(left.max(0) as u64 + 50);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(|cx| {
            cx.global_mut::<Icons>().ticking = false;
            cx.refresh_windows();
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Accent;

    fn drawings() -> Vec<(Drawing, Option<Showing>)> {
        let time = Showing::Time { hour: 22, minute: 8 };
        let days = (1..=31).map(|day| (Drawing::Shipped(Shipped::Calendar), Some(Showing::Day(day))));
        let still = [Shipped::Calculator, Shipped::Mail, Shipped::Notes, Shipped::Photos, Shipped::Weather];
        Builtin::ALL
            .into_iter()
            .map(|app| (Drawing::App(app), None))
            .chain(still.map(|app| (Drawing::Shipped(app), None)))
            .chain([(Drawing::Shipped(Shipped::Clock), Some(time))])
            .chain(days)
            .collect()
    }

    #[test]
    fn every_tone_is_filled_in() {
        for (drawing, showing) in drawings() {
            for dark in [true, false] {
                for pack in [IconPack::Paper, IconPack::Duo] {
                    let (art, _) = drawing.draw(showing, &Theme::new(Accent::INNDIGO, dark), pack);
                    assert!(!art.contains('{'), "{drawing:?} has a tone that doesn't exist: {art}");
                }
            }
        }
    }

    #[test]
    fn the_default_style_only_uses_the_accent() {
        for (drawing, showing) in drawings() {
            for dark in [true, false] {
                let theme = Theme::new(Accent::GRAPHITE, dark);
                let (art, defs) = drawing.draw(showing, &theme, IconPack::Paper);
                let all = art + &defs;
                for hex in all.split('#').skip(1).filter_map(|rest| rest.get(..6)) {
                    if let Some(color) = Color::parse(&format!("#{hex}")) {
                        assert!(color.oklch().1 < 0.05, "{drawing:?} uses #{hex}, which isn't gray");
                    }
                }
            }
        }
    }

    #[test]
    fn every_day_has_all_its_digits() {
        assert_eq!(DIGITS.lines().count(), 10);
        for day in 1..=31 {
            assert_eq!(number(day).matches("<path").count(), day.to_string().len());
        }
    }

    #[test]
    fn hands_point_at_the_time() {
        let at = |hour, minute| filled(Showing::Time { hour, minute }).into_iter().map(|(_, angle)| angle).collect::<Vec<_>>();
        assert_eq!(at(15, 0), ["90", "0"]);
        assert_eq!(at(0, 30), ["15", "180"]);
    }

    #[test]
    fn a_live_icon_changes_only_with_what_it_shows() {
        let morning: Zoned = "2026-12-24T09:41:07[UTC]".parse().unwrap();
        let later: Zoned = "2026-12-24T18:05:00[UTC]".parse().unwrap();
        assert_eq!(Shipped::Calendar.showing(&morning), Some(Showing::Day(24)));
        assert_eq!(Shipped::Calendar.showing(&morning), Shipped::Calendar.showing(&later));
        assert_ne!(Shipped::Clock.showing(&morning), Shipped::Clock.showing(&later));
    }
}
