//! Draws the made-up screen from the pictures of its windows, the way the compositor would.

use std::sync::Arc;

use anyhow::Result;
use gpui::{
    App, AppContext, AsyncApp, BoxShadow, Context, Div, Entity, IntoElement, ObjectFit, ParentElement, Render, RenderImage, Styled,
    StyledImage, Window, div, hsla, img, prelude::FluentBuilder, px,
};
use image::RgbaImage;
use ui::{Theme, place_windows::RADIUS};

use crate::{
    stage::{APPEAR, CLOSE, COLLAPSE, GROW, Native, REVEAL, Rect, Stage, rect, values},
    surface::hidden,
};

/// Where a window is drawn just now, and how solid it is.
struct Shown {
    at: Rect,
    grown: f32,
    alpha: f32,
}

fn toward(from: Rect, to: Rect, t: f32) -> Rect {
    let (from, to) = (values(from), values(to));
    let grow = (from[2] / to[2].max(1.)).min(from[3] / to[3].max(1.));
    let grow = grow + (1. - grow) * t;
    let center = |r: [f32; 4]| (r[0] + r[2] / 2., r[1] + r[3] / 2.);
    let ((fx, fy), (tx, ty)) = (center(from), center(to));
    let (x, y, w, h) = (fx + (tx - fx) * t, fy + (ty - fy) * t, to[2] * grow, to[3] * grow);
    rect([x - w / 2., y - h / 2., w, h])
}

fn scaled(r: Rect, by: f32) -> Rect {
    let [x, y, w, h] = values(r);
    rect([x + w * (1. - by) / 2., y + h * (1. - by) / 2., w * by, h * by])
}

fn boxed(r: Rect, zoom: f32) -> Div {
    let [x, y, w, h] = values(r).map(|v| px(v * zoom));
    div().absolute().left(x).top(y).w(w).h(h)
}

fn full(picture: Option<Arc<RenderImage>>) -> Option<impl IntoElement> {
    picture.map(|picture| img(picture).absolute().inset_0().size_full().object_fit(ObjectFit::Fill))
}

/// A window's background, outline and shadow, which the compositor draws and not its app.
fn frame(shown: &Shown, square: bool, zoom: f32, theme: &Theme) -> Div {
    let radius = px(RADIUS * zoom * shown.grown);
    let by = |v: f32| px(v * zoom * shown.grown);
    let panel = div().absolute().inset_0().bg(theme.panel).when(!square, |el| {
        el.rounded(radius).circular_corners().border(px(zoom)).border_color(theme.foreground.alpha(0.1)).shadow(vec![
            BoxShadow::new(px(0.), by(25.), hsla(0., 0., 0., 0.4)).blur_radius(by(50.)).spread_radius(by(-12.)),
        ])
    });
    boxed(shown.at, zoom).opacity(shown.alpha).child(panel)
}

impl Stage {
    fn shown(&self, window: &Native) -> Option<Shown> {
        let at = self.displayed(window);
        if let (true, Some(since)) = (window.minimized, window.collapsing) {
            let p = self.progress(since, COLLAPSE);
            if p >= 1. {
                return None;
            }
            let t = if p < 0.5 { 4. * p.powi(3) } else { 1. - (-2. * p + 2.).powi(3) / 2. };
            let middle = rect([self.size.0 / 2. - 24., self.size.1 - 64., 48., 48.]);
            let spot = self.spots.get(&window.id).copied().unwrap_or(middle);
            let at = toward(spot, at, 1. - t);
            return Some(Shown { grown: at.size.width / window.rect.size.width, at, alpha: 1. - p.powi(3) });
        }
        if window.minimized {
            return None;
        }
        let p = self.progress(window.appeared, if window.from.is_some() { GROW } else { APPEAR });
        let t = 1. - (1. - p).powi(3);
        Some(match window.from {
            _ if p >= 1. => Shown { at, grown: 1., alpha: 1. },
            Some(icon) => {
                let to = toward(icon, at, t);
                Shown { grown: to.size.width / at.size.width, at: to, alpha: (p * 4.).min(1.) }
            }
            None => {
                let grown = 0.94 + 0.06 * t;
                Shown { at: scaled(at, grown), grown, alpha: t }
            }
        })
    }

    fn window_element(&self, window: &Native, zoom: f32, theme: &Theme) -> Option<Div> {
        let shown = self.shown(window)?;
        let settled = shown.at == window.rect;
        let reveal = window.shown_at.map_or(0., |at| self.progress(at, REVEAL));
        // Until it has drawn at its new size, what it drew before is cut to fit rather than stretched.
        let (w, h) = window.surface.drawn_size;
        let picture = window.surface.picture.clone().map(|picture| {
            let el = img(picture).absolute().top_0().left_0().object_fit(ObjectFit::Fill);
            if settled { el.w(px(w * zoom)).h(px(h * zoom)) } else { el.size_full() }
        });
        let content = div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .when(!window.square, |el| el.rounded(px(RADIUS * zoom * shown.grown)).circular_corners())
            .opacity(reveal)
            .children(picture);
        Some(frame(&shown, window.square, zoom, theme).child(content))
    }

    /// The whole screen, at `zoom` times its real size.
    pub fn element(&self, zoom: f32, cx: &App) -> Div {
        let theme = *cx.global::<Theme>();
        let screen = div()
            .relative()
            .flex_none()
            .w(px(self.size.0 * zoom))
            .h(px(self.size.1 * zoom))
            .overflow_hidden()
            .children(full(self.home.picture.clone()));
        if self.locked {
            return screen;
        }
        let closing = self.closing.iter().map(|gone| {
            let p = self.progress(gone.at, CLOSE);
            let t = 1. - (1. - p).powi(2);
            let grown = 1. - 0.05 * t;
            let shown = Shown { at: scaled(gone.rect, grown), grown, alpha: 1. - t };
            frame(&shown, gone.square, zoom, &theme).children(full(gone.picture.clone()))
        });
        let preview = self.preview.map(|at| {
            boxed(at, zoom).rounded(px(RADIUS * zoom)).circular_corners().bg(theme.foreground.alpha(0.12))
        });
        let layers = self.layers.iter().filter(|layer| self.layer_shown(layer)).map(|layer| {
            let (w, h) = layer.surface.size;
            let blurred = layer.backdrops.iter().map(|shape| ui::glass::behind(*shape, zoom));
            boxed(rect([0., 0., w, h]), zoom).children(blurred).children(full(layer.surface.picture.clone()))
        });
        screen
            .children(self.windows.iter().filter_map(|window| self.window_element(window, zoom, &theme)))
            .children(closing)
            .children(preview)
            .children(layers)
    }
}

/// The screen at its real size, for saving as a picture.
pub struct Still {
    stage: Entity<Stage>,
}

impl Still {
    pub fn new(stage: Entity<Stage>) -> Self {
        Self { stage }
    }
}

impl Render for Still {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.stage.read(cx).element(1., cx)
    }
}

pub async fn picture(stage: Entity<Stage>, cx: &mut AsyncApp) -> Result<RgbaImage> {
    let size = cx.update(|cx| stage.read(cx).size);
    let opening = cx.update(|cx| cx.open_window(hidden(size), move |_, cx| cx.new(|_| Still::new(stage))));
    let window = opening.await?;
    cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        let image = window.render_to_image();
        window.remove_window();
        image
    })?
}
