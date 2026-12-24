//! Finds the color along the top of an app's window, so its title bar can carry on from it.

use std::time::{Duration, Instant};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{surface::WaylandSurfaceRenderElement, Element, RenderElement},
            gles::{GlesError, GlesMapping, GlesRenderer, GlesTexture},
            Bind, ExportMem, Frame, Offscreen, Renderer,
        },
    },
    utils::{Physical, Point, Rectangle, Scale, Size, Transform},
};

use crate::frame::Chrome;

type Rgb = [f32; 3];

const W: i32 = 64;
const H: i32 = 4;
/// The strip that's looked at, in logical pixels: clear of the app's own outline and rounded corners.
const TOP: f64 = 2.0;
const TALL: f64 = 8.0;
const INSET: f64 = 16.0;
const EVERY: Duration = Duration::from_millis(150);
const FADE: Duration = Duration::from_millis(200);
/// How much of the strip has to be one color for it to be the app's background.
const SHARE: f32 = 0.4;
const NEAR: f32 = 0.04;
const SAME: f32 = 0.008;

#[derive(Default)]
pub struct Tint {
    stale: bool,
    looked: Option<Instant>,
    reading: Option<GlesMapping>,
    /// A new color seen once, which has to be there the next time too.
    maybe: Option<Rgb>,
    known: bool,
    from: Option<Rgb>,
    to: Option<Rgb>,
    changed: Option<Instant>,
}

impl Tint {
    pub fn drew(&mut self) {
        self.stale = true;
    }

    pub fn due(&self) -> bool {
        self.stale && self.reading.is_none() && self.looked.is_none_or(|at| at.elapsed() >= EVERY)
    }

    /// Whether the app has been looked at, even if no one color stood out.
    pub fn known(&self) -> bool {
        self.known
    }

    pub fn color(&self) -> Option<Rgb> {
        self.to
    }

    pub fn skip(&mut self) {
        self.stale = false;
        self.known = true;
    }

    pub fn look(
        &mut self,
        renderer: &mut GlesRenderer,
        strip: &mut Option<GlesTexture>,
        content: &[WaylandSurfaceRenderElement<GlesRenderer>],
        area: Rectangle<i32, Physical>,
        scale: Scale<f64>,
    ) {
        self.stale = false;
        self.looked = Some(Instant::now());
        match draw(renderer, strip, content, area, scale) {
            Ok(mapping) => self.reading = Some(mapping),
            Err(e) => {
                tracing::debug!("couldn't look at a window's color: {e:?}");
                self.known = true;
            }
        }
    }

    /// Takes in what `look` drew a frame ago, when reading it no longer holds up the GPU. Answers
    /// whether the color changed.
    pub fn read(&mut self, renderer: &mut GlesRenderer, shown: bool, chrome: &Chrome) -> bool {
        let Some(mapping) = self.reading.take() else {
            return false;
        };
        let found = renderer.map_texture(&mapping).ok().and_then(dominant);
        self.saw(found, shown, chrome)
    }

    fn saw(&mut self, found: Option<Rgb>, shown: bool, chrome: &Chrome) -> bool {
        self.known = true;
        let Some(color) = found.filter(|c| self.to.is_none_or(|to| !near(*c, to, SAME))) else {
            self.maybe = None;
            return false;
        };
        if shown && !self.maybe.is_some_and(|maybe| near(color, maybe, SAME)) {
            self.maybe = Some(color);
            self.stale = true;
            return false;
        }
        self.maybe = None;
        let [r, g, b, _] = self.chrome(chrome).panel;
        self.from = Some(if shown { [r, g, b] } else { color });
        self.to = Some(color);
        self.changed = Some(Instant::now());
        true
    }

    /// The window's frame colors, part of the way through fading to a new one.
    pub fn chrome(&self, chrome: &Chrome) -> Chrome {
        let (Some(from), Some(to)) = (self.from, self.to) else {
            return *chrome;
        };
        let p = self.changed.map_or(1.0, |at| {
            (at.elapsed().as_secs_f32() / FADE.as_secs_f32()).min(1.0)
        });
        let [r, g, b] = std::array::from_fn(|i| from[i] + (to[i] - from[i]) * p);
        let ink = if innos_desktop_protocol::dark_ink(to) {
            0.0
        } else {
            1.0
        };
        Chrome {
            panel: [r, g, b, 1.0],
            border: [ink, ink, ink, chrome.border[3]],
        }
    }
}

fn near(a: Rgb, b: Rgb, by: f32) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= by)
}

fn draw(
    renderer: &mut GlesRenderer,
    strip: &mut Option<GlesTexture>,
    content: &[WaylandSurfaceRenderElement<GlesRenderer>],
    area: Rectangle<i32, Physical>,
    scale: Scale<f64>,
) -> Result<GlesMapping, GlesError> {
    if strip.is_none() {
        *strip = Some(Offscreen::<GlesTexture>::create_buffer(
            renderer,
            Fourcc::Abgr8888,
            (W, H).into(),
        )?);
    }
    let mut texture = strip.clone().unwrap();
    let area = area.to_f64();
    let inset = (INSET * scale.x).min(area.size.w / 4.0);
    let corner = area.loc + Point::from((inset, TOP * scale.y));
    let zoom = Scale::from((
        W as f64 / (area.size.w - inset * 2.0).max(1.0),
        H as f64 / (TALL * scale.y),
    ));
    let size = Size::<i32, Physical>::from((W, H));
    let mut bound = renderer.bind(&mut texture)?;
    let mut frame = renderer.render(&mut bound, size, Transform::Normal)?;
    frame.clear([0.0; 4].into(), &[Rectangle::from_size(size)])?;
    for element in content.iter().rev() {
        let geometry = element.geometry(scale).to_f64();
        let dst: Rectangle<i32, Physical> = Rectangle::new(geometry.loc - corner, geometry.size)
            .upscale(zoom)
            .to_i32_round();
        if !dst.is_empty() {
            element.draw(
                &mut frame,
                element.src(),
                dst,
                &[Rectangle::from_size(dst.size)],
                &[],
                None,
            )?;
        }
    }
    let _ = frame.finish()?;
    renderer.copy_framebuffer(
        &bound,
        Rectangle::from_size((W, H).into()),
        Fourcc::Abgr8888,
    )
}

/// The color most of the pixels share, so text, icons and buttons over it don't muddy it.
fn dominant(rgba: &[u8]) -> Option<Rgb> {
    let pixels: Vec<Rgb> = rgba
        .chunks_exact(4)
        .filter(|p| p[3] >= 128)
        .map(|p| [p[0], p[1], p[2]].map(|c| (c as f32 / p[3] as f32).min(1.0)))
        .collect();
    let mut buckets = std::collections::HashMap::<[u8; 3], Vec<Rgb>>::new();
    for pixel in &pixels {
        buckets
            .entry(pixel.map(|c| (c * 15.0) as u8))
            .or_default()
            .push(*pixel);
    }
    let center = mean(buckets.values().max_by_key(|b| b.len())?);
    let close: Vec<Rgb> = pixels
        .into_iter()
        .filter(|p| near(*p, center, NEAR))
        .collect();
    let enough = close.len() as f32 >= SHARE * (rgba.len() / 4) as f32;
    enough.then(|| mean(&close))
}

fn mean(colors: &[Rgb]) -> Rgb {
    std::array::from_fn(|i| colors.iter().map(|c| c[i]).sum::<f32>() / colors.len().max(1) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const THEME: Chrome = Chrome {
        panel: [0.0, 0.05, 0.15, 1.0],
        border: [1.0, 1.0, 1.0, 0.1],
    };
    const GREY: Rgb = [0.2, 0.2, 0.2];

    fn pixels(parts: &[(usize, [u8; 4])]) -> Vec<u8> {
        parts.iter().flat_map(|(n, p)| p.repeat(*n)).collect()
    }

    #[test]
    fn ignores_what_sits_on_the_background() {
        let found = dominant(&pixels(&[
            (180, [30, 30, 30, 255]),
            (76, [255, 255, 255, 255]),
        ]))
        .unwrap();
        assert!(near(found, [30.0 / 255.0; 3], 0.001));
    }

    #[test]
    fn finds_nothing_in_a_picture_or_an_empty_window() {
        let picture: Vec<u8> = (0..=255).flat_map(|i| [i, 255 - i, i / 2, 255]).collect();
        assert_eq!(dominant(&picture), None);
        assert_eq!(dominant(&pixels(&[(256, [0, 0, 0, 0])])), None);
    }

    #[test]
    fn sees_through_translucent_windows() {
        let found = dominant(&pixels(&[(256, [100, 50, 0, 200])])).unwrap();
        assert!(near(found, [0.5, 0.25, 0.0], 0.001));
    }

    #[test]
    fn opens_in_its_color_but_waits_to_change_it() {
        let mut tint = Tint::default();
        assert!(tint.saw(Some(GREY), false, &THEME));
        assert!(near(tint.color().unwrap(), GREY, 0.001));
        assert!(!tint.saw(Some([0.9; 3]), true, &THEME));
        assert!(!tint.saw(Some(GREY), true, &THEME));
        assert!(!tint.saw(Some([0.9; 3]), true, &THEME));
        assert!(tint.saw(Some([0.9; 3]), true, &THEME));
        assert_eq!(tint.chrome(&THEME).border, [0.0, 0.0, 0.0, 0.1]);
    }

    #[test]
    fn keeps_its_color_when_none_stands_out() {
        let mut tint = Tint::default();
        assert_eq!(tint.chrome(&THEME).panel, THEME.panel);
        tint.saw(Some(GREY), false, &THEME);
        assert!(!tint.saw(None, true, &THEME));
        assert_eq!(tint.color(), Some(GREY));
    }
}
