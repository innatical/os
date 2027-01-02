use std::fmt::Write;

use crate::{Accent, Color, Wallpaper, sky};

pub const W: f32 = 1440.0;
pub const H: f32 = 900.0;
const SLOPE: &str = "M-30 685 L132.9 145.8 C141.2 118.9 160.5 95.7 186 83.7 L900 -247";

struct Paint {
    color: Color,
    soft: Color,
    dark_accent: Color,
    base: Color,
    dark: bool,
}

impl Paint {
    fn ink(&self, percent: f32) -> String {
        if self.dark {
            self.color.mix_oklch(percent, self.base).css()
        } else {
            self.color
                .mix_oklab(80.0, self.dark_accent)
                .alpha(percent * 0.64 / 100.0)
                .css()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn slopes(
    out: &mut String,
    p: &Paint,
    count: usize,
    x: f32,
    y: f32,
    scale: f32,
    step: (f32, f32),
    fade: f32,
) {
    let width = if p.dark { 1.9 } else { 2.2 };
    let floor = if p.dark { 10.0 } else { 14.0 };
    let _ = write!(
        out,
        r#"<g transform="translate({x} {y}) scale({scale})" fill="none" stroke-width="{}">"#,
        width / scale
    );
    for i in 0..count {
        let i = i as f32;
        let _ = write!(
            out,
            r#"<path d="{SLOPE}" transform="translate({} {})" stroke="{}"/>"#,
            i * step.0,
            i * step.1,
            p.ink((100.0 - i * fade).max(floor))
        );
    }
    out.push_str("</g>");
}

fn glow(out: &mut String, id: &str, cx: f32, cy: f32, r: f32, color: &str, opacity: f32) {
    let _ = write!(
        out,
        r#"<defs><radialGradient id="{id}" cx="{cx}" cy="{cy}" r="{r}"><stop offset="0" stop-color="{color}" stop-opacity="{opacity}"/><stop offset="1" stop-color="{color}" stop-opacity="0"/></radialGradient></defs><rect width="{W}" height="{H}" fill="url(#{id})"/>"#
    );
}

fn draw(out: &mut String, kind: Wallpaper, p: &Paint) {
    match kind {
        Wallpaper::Lines => {
            slopes(out, p, 22, 300.0, -120.0, 1.6, (30.0, 11.0), 3.6);
            if p.dark {
                let base = p.base.css();
                let _ = write!(
                    out,
                    r#"<defs><radialGradient id="f" cx=".5" cy=".42" r=".62"><stop offset=".25" stop-color="{base}" stop-opacity=".92"/><stop offset="1" stop-color="{base}" stop-opacity="0"/></radialGradient></defs><rect width="{W}" height="{H}" fill="url(#f)"/>"#
                );
            } else {
                glow(out, "f", 0.5, 0.45, 0.6, "#ffffff", 0.28);
            }
        }
        Wallpaper::Edge => slopes(out, p, 16, 880.0, 40.0, 1.7, (24.8, 9.0), 5.6),
        Wallpaper::Glow => {
            let color = if p.dark {
                p.color.css()
            } else {
                "#ffffff".into()
            };
            glow(
                out,
                "g",
                0.82,
                0.1,
                0.9,
                &color,
                if p.dark { 0.45 } else { 0.4 },
            );
            slopes(out, p, 18, 640.0, -60.0, 1.75, (26.0, 9.5), 4.8);
        }
        Wallpaper::Aurora => {
            let first = if p.dark {
                p.color.css()
            } else {
                "#ffffff".into()
            };
            let _ = write!(
                out,
                r#"<defs><filter id="b" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="120"/></filter></defs><g filter="url(#b)" opacity="{}"><ellipse cx="260" cy="760" rx="420" ry="260" fill="{first}"/><ellipse cx="1180" cy="160" rx="420" ry="240" fill="{}" opacity=".7"/><ellipse cx="900" cy="820" rx="300" ry="200" fill="{}" opacity=".45"/></g>"#,
                if p.dark { 0.75 } else { 0.7 },
                p.soft.css(),
                p.color.mix_oklch(60.0, Color::WHITE).css()
            );
        }
        Wallpaper::Contours => {
            out.push_str(r#"<g fill="none" stroke-width="1.8">"#);
            for k in 1..=30 {
                let kf = k as f32;
                let mut d = String::new();
                for t in (0..=360).step_by(4) {
                    let a = (t as f32).to_radians();
                    let r = kf * 46.0
                        + 22.0 * (3.0 * a + kf * 0.35).sin()
                        + 14.0 * (5.0 * a - kf * 0.2).cos()
                        + 8.0 * (7.0 * a + kf).sin();
                    let _ = write!(
                        d,
                        "{}{:.1} {:.1}",
                        if t == 0 { "M" } else { "L" },
                        1180.0 + r * a.cos(),
                        780.0 + r * 0.72 * a.sin()
                    );
                }
                let _ = write!(
                    out,
                    r#"<path d="{d}Z" stroke="{}"/>"#,
                    p.ink((95.0 - kf * 2.2).max(22.0))
                );
            }
            out.push_str("</g>");
        }
        Wallpaper::Waves => {
            for k in 0..6 {
                let kf = k as f32;
                let mut d = format!("M0 {H}");
                let mut x = 0.0;
                while x <= W {
                    let y = 520.0
                        + kf * 62.0
                        + 40.0 * (x / (210.0 + kf * 30.0) + kf * 1.3).sin()
                        + 18.0 * (x / 90.0 + kf).sin();
                    let _ = write!(d, "L{x} {y:.1}");
                    x += 20.0;
                }
                let fill = if p.dark {
                    p.color.mix_oklch(22.0 + kf * 11.0, p.base).css()
                } else {
                    "rgba(255,255,255,.08)".into()
                };
                let _ = write!(out, r#"<path d="{d}L{W} {H}Z" fill="{fill}"/>"#);
            }
        }
        Wallpaper::Halftone => {
            let _ = write!(out, r#"<g fill="{}">"#, p.ink(70.0));
            let diagonal = W.hypot(H);
            let mut y = 12.0;
            while y < H {
                let mut x = 12.0;
                while x < W {
                    let r = 7.5 * (1.0 - ((x - W).hypot(y - H) / diagonal) * 1.35);
                    if r > 0.6 {
                        let _ = write!(out, r#"<circle cx="{x}" cy="{y}" r="{r:.2}"/>"#);
                    }
                    x += 24.0;
                }
                y += 24.0;
            }
            out.push_str("</g>");
        }
        Wallpaper::Grain => {
            let stops = if p.dark {
                [
                    p.base,
                    p.color.mix_oklch(30.0, p.base),
                    p.soft.mix_oklch(55.0, p.base),
                ]
            } else {
                [
                    p.soft.mix_oklab(35.0, p.base),
                    p.soft.mix_oklab(75.0, p.base),
                    p.color.mix_oklab(55.0, p.soft),
                ]
            };
            let _ = write!(
                out,
                r#"<defs><linearGradient id="l" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="{}"/><stop offset=".55" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient><filter id="n"><feTurbulence type="fractalNoise" baseFrequency=".9" numOctaves="2" stitchTiles="stitch"/><feColorMatrix values="0 0 0 0 0.5 0 0 0 0 0.5 0 0 0 0 0.5 0 0 0 .5 0"/></filter></defs><rect width="{W}" height="{H}" fill="url(#l)"/><rect width="{W}" height="{H}" filter="url(#n)" opacity=".35"/>"#,
                stops[0].css(),
                stops[1].css(),
                stops[2].css()
            );
        }
        Wallpaper::Photo(_) | Wallpaper::Custom => {}
        Wallpaper::Plain => {
            let fill = if p.dark {
                p.color.mix_oklch(12.0, p.base)
            } else {
                p.soft.mix_oklab(60.0, p.base)
            };
            let _ = write!(
                out,
                r#"<rect width="{W}" height="{H}" fill="{}"/>"#,
                fill.css()
            );
        }
    }
}

pub fn svg(accent: &Accent, dark: bool, kind: Wallpaper, width: f32) -> String {
    let p = Paint {
        color: accent.color,
        soft: accent.soft,
        dark_accent: accent.dark,
        base: if dark { accent.dark } else { accent.light },
        dark,
    };
    let height = width * H / W;
    let mut out = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {H}" width="{width}" height="{height}">"#
    );
    if p.dark {
        let _ = write!(
            out,
            r#"<rect width="{W}" height="{H}" fill="{}"/>"#,
            p.base.css()
        );
    } else {
        let (top, bottom) = sky(accent, dark);
        let _ = write!(
            out,
            r#"<defs><linearGradient id="s" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient></defs><rect width="{W}" height="{H}" fill="url(#s)"/>"#,
            top.css(),
            bottom.css()
        );
    }
    draw(&mut out, kind, &p);
    out.push_str("</svg>");
    out
}
