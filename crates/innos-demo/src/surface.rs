use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use gpui::{
    AnyView, AnyWindowHandle, App, AppContext, Bounds, Context, Global, IntoElement, Keystroke, MouseExitEvent, ParentElement,
    PlatformInput, Render, RenderImage, Styled, Window, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, point,
    prelude::FluentBuilder, px, size,
};
use image::{Frame, RgbaImage};

/// How long something keeps drawing at full speed after something was done to it.
const LIVELY: Duration = Duration::from_millis(700);
const IDLE: Duration = Duration::from_millis(400);
/// How many pictures in a row look the same before something that says it's moving is taken to be still.
const STILL: u32 = 8;

/// A window nobody sees, drawn at its real size for its picture.
pub fn hidden((width, height): (f32, f32)) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.), px(0.)), size: size(px(width), px(height)) })),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    }
}

/// Whether windows are being drawn over white, to tell how see-through they are.
struct OverWhite(bool);

impl Global for OverWhite {}

/// The root of every hidden window.
pub struct Backing(pub AnyView);

impl Render for Backing {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let white = cx.try_global::<OverWhite>().is_some_and(|over| over.0);
        div().size_full().when(white, |el| el.bg(gpui::white())).child(self.0.clone())
    }
}

fn shoot(window: &mut Window, cx: &mut App) -> Result<RgbaImage> {
    window.draw(cx).clear(cx);
    window.render_to_image()
}

/// Draws a window whose renderer can't leave anything see-through: what's behind shows by how much it changes.
fn shoot_through(window: &mut Window, cx: &mut App) -> Result<RgbaImage> {
    let mut image = shoot(window, cx)?;
    cx.set_global(OverWhite(true));
    window.refresh();
    let white = shoot(window, cx);
    cx.set_global(OverWhite(false));
    window.refresh();
    fade(&mut image, &white?);
    Ok(image)
}

fn fade(black: &mut RgbaImage, white: &RgbaImage) {
    for (pixel, over) in black.as_chunks_mut::<4>().0.iter_mut().zip(white.as_chunks::<4>().0) {
        let shows: u32 = (0..3).map(|i| over[i].saturating_sub(pixel[i]) as u32).sum();
        pixel[3] = 255 - ((shows + 1) / 3) as u8;
    }
}

/// One of the windows on the made-up screen: the hidden window it's drawn in, and the latest picture of it.
pub struct Surface {
    pub window: Option<AnyWindowHandle>,
    pub size: (f32, f32),
    pub picture: Option<Arc<RenderImage>>,
    /// How big it was when the picture was drawn.
    pub drawn_size: (f32, f32),
    touched: Instant,
    drawn: Option<Instant>,
    same: u32,
}

/// Turns a drawn window's colors, which have their alpha applied, into an image as gpui keeps them.
fn straighten(image: &mut RgbaImage) {
    for pixel in image.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        let alpha = pixel[3] as u32;
        if alpha != 255 && alpha != 0 {
            for part in &mut pixel[..3] {
                *part = ((*part as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    bleed(image);
}

/// Gives see-through pixels the color next to them, as gpui mixes it into edges when it draws the image at another size.
fn bleed(image: &mut RgbaImage) {
    let width = image.width() as usize;
    let old = image.as_raw().clone();
    let rows: Vec<&[[u8; 4]]> = old.as_chunks::<4>().0.chunks(width).collect();
    let empty: Vec<bool> = rows.iter().map(|row| row.iter().all(|pixel| pixel[3] == 0)).collect();
    for (y, row) in image.as_chunks_mut::<4>().0.chunks_mut(width).enumerate() {
        let near = y.saturating_sub(1)..(y + 2).min(rows.len());
        if empty[near.clone()].iter().all(|empty| *empty) {
            continue;
        }
        for (x, pixel) in row.iter_mut().enumerate().filter(|(_, pixel)| pixel[3] == 0) {
            let across = x.saturating_sub(1)..(x + 2).min(width);
            let around = rows[near.clone()].iter().flat_map(|row| &row[across.clone()]);
            if let Some(solid) = around.max_by_key(|pixel| pixel[3]).filter(|pixel| pixel[3] > 0) {
                pixel[..3].copy_from_slice(&solid[..3]);
            }
        }
    }
}

impl Surface {
    pub fn new(size: (f32, f32)) -> Self {
        Self { window: None, size, picture: None, drawn_size: size, touched: Instant::now(), drawn: None, same: 0 }
    }

    pub fn touch(&mut self) {
        self.touched = Instant::now();
    }

    pub fn idle(&self) -> bool {
        self.window.is_some() && self.drawn.is_none_or(|at| at.elapsed() > IDLE)
    }

    /// Draws it if it's due, and says whether it changed, with the old picture for whoever showed it to drop.
    /// `solid` when its renderer can't leave anything see-through.
    pub fn draw(&mut self, due: bool, solid: bool, cx: &mut App) -> Result<Option<Option<Arc<RenderImage>>>> {
        let Some(window) = self.window else { return Ok(None) };
        let due = due || self.touched.elapsed() < LIVELY;
        let still = self.same >= STILL;
        let image = cx.update_window(window, |_, window, cx| {
            let moving = window.simulate_next_frame(cx) > 0 && !still;
            if !due && !moving {
                return Ok(None);
            }
            if solid { shoot_through(window, cx) } else { shoot(window, cx) }.map(Some)
        })??;
        let Some(mut image) = image else { return Ok(None) };
        self.drawn = Some(Instant::now());
        self.drawn_size = self.size;
        straighten(&mut image);
        if self.picture.as_ref().and_then(|old| old.as_bytes(0)) == Some(image.as_raw().as_slice()) {
            self.same += 1;
            return Ok(None);
        }
        self.same = 0;
        let new = Arc::new(RenderImage::new(vec![Frame::new(image)]));
        Ok(Some(self.picture.replace(new)))
    }

    pub fn send(&mut self, event: PlatformInput, cx: &mut App) {
        self.touch();
        if let Some(window) = self.window {
            let _ = cx.update_window(window, |_, window, cx| window.dispatch_event(event, cx));
        }
    }

    pub fn press(&mut self, key: Keystroke, cx: &mut App) {
        self.touch();
        if let Some(window) = self.window {
            let _ = cx.update_window(window, |_, window, cx| window.dispatch_keystroke(key, cx));
        }
    }

    pub fn leave(&mut self, cx: &mut App) {
        self.send(PlatformInput::MouseExited(MouseExitEvent { position: point(px(-1.), px(-1.)), ..Default::default() }), cx);
    }

    pub fn resize(&mut self, to: (f32, f32), cx: &mut App) {
        if self.size == to {
            return;
        }
        self.size = to;
        self.touch();
        if let Some(window) = self.window {
            let _ = cx.update_window(window, |_, window, cx| {
                window.resize(size(px(to.0), px(to.1)));
                // Headless windows don't notice a resize by themselves.
                window.bounds_changed(cx);
            });
        }
    }

    pub fn close(&mut self, cx: &mut App) {
        if let Some(window) = self.window.take() {
            let _ = cx.update_window(window, |_, window, _| window.remove_window());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_shows_through_what_is_see_through() {
        let mut black = RgbaImage::from_raw(3, 1, vec![100, 50, 25, 255, 10, 20, 30, 255, 0, 0, 0, 255]).unwrap();
        let white = RgbaImage::from_raw(3, 1, vec![227, 177, 152, 255, 10, 20, 30, 255, 255, 255, 255, 255]).unwrap();
        fade(&mut black, &white);
        assert_eq!(black.as_raw(), &[100, 50, 25, 128, 10, 20, 30, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn see_through_colors_come_back() {
        let mut image = RgbaImage::from_raw(2, 1, vec![100, 50, 25, 128, 10, 20, 30, 255]).unwrap();
        straighten(&mut image);
        assert_eq!(image.as_raw(), &[50, 100, 199, 128, 30, 20, 10, 255]);
    }

    #[test]
    fn edges_do_not_mix_with_black() {
        let mut image = RgbaImage::new(3, 3);
        image.put_pixel(0, 0, image::Rgba([10, 20, 30, 255]));
        bleed(&mut image);
        assert_eq!(image.get_pixel(1, 1).0, [10, 20, 30, 0]);
        assert_eq!(image.get_pixel(2, 0).0, [0, 0, 0, 0]);
    }
}
