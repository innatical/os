//! Blurs what's behind part of a window. A window that sits over others can't see them, so there
//! whoever puts it on screen draws the blur, and is told where.

use std::{cell::RefCell, rc::Rc};

use gpui::{App, Bounds, Canvas, Corners, IntoElement, ParentElement, Pixels, Styled, Window, canvas, div, px};
use innos_desktop_protocol::Backdrop;

type Report = Rc<dyn Fn(Vec<Backdrop>, &mut App)>;

/// One blurred shape. How strong it is comes with each frame, so it can fade with what's on top.
#[derive(Clone, Copy)]
pub struct Pane {
    pub blur: f32,
    pub radius: f32,
    pub saturate: f32,
    pub fade_right: f32,
}

impl Pane {
    pub const fn new(blur: f32, radius: f32) -> Self {
        Self { blur, radius, saturate: 1., fade_right: 0. }
    }

    fn at(self, bounds: Bounds<Pixels>, strength: f32) -> Backdrop {
        Backdrop {
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            w: bounds.size.width.into(),
            h: bounds.size.height.into(),
            radius: self.radius,
            blur: self.blur * strength.clamp(0., 1.),
            saturate: self.saturate,
            fade_right: self.fade_right,
        }
    }
}

/// A window's blurred shapes.
#[derive(Clone, Default)]
pub struct Glass {
    report: Option<Report>,
    drawn: Rc<RefCell<Vec<Backdrop>>>,
    told: Rc<RefCell<Vec<Backdrop>>>,
}

impl Glass {
    /// Leaves the blur to whoever `report` tells, every time a frame changes it.
    pub fn report(&mut self, report: impl Fn(Vec<Backdrop>, &mut App) + 'static) {
        self.report = Some(Rc::new(report));
    }

    /// Starts a frame's shapes over.
    pub fn begin(&self) {
        self.drawn.borrow_mut().clear();
    }

    /// Blurs what's behind its parent.
    pub fn pane(&self, pane: Pane, strength: impl Fn() -> f32 + 'static) -> Canvas<()> {
        let (reported, drawn) = (self.report.is_some(), self.drawn.clone());
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let shape = pane.at(bounds, strength());
                if shape.blur <= 0. {
                    return;
                }
                if reported {
                    drawn.borrow_mut().push(shape);
                } else {
                    paint(&shape, bounds, 1., window);
                }
            },
        )
        .absolute()
        .inset_0()
    }

    /// Goes after everything with a [`Self::pane`], to tell of the whole frame at once.
    pub fn end(&self) -> Option<Canvas<()>> {
        let (report, drawn, told) = (self.report.clone()?, self.drawn.clone(), self.told.clone());
        let tell = move |_: Bounds<Pixels>, _: (), _: &mut Window, cx: &mut App| {
            if *told.borrow() != *drawn.borrow() {
                told.replace(drawn.borrow().clone());
                report(drawn.borrow().clone(), cx);
            }
        };
        Some(canvas(|_, _, _| {}, tell).absolute().size_0())
    }
}

fn paint(shape: &Backdrop, bounds: Bounds<Pixels>, zoom: f32, window: &mut Window) {
    window.paint_backdrop_blur_faded(
        bounds,
        Corners::all(px(shape.radius * zoom)),
        px(shape.blur * zoom),
        px(0.),
        px(-shape.fade_right * zoom),
    );
}

/// The blur a window asked for, drawn in place `zoom` times its size.
pub fn behind(shape: Backdrop, zoom: f32) -> impl IntoElement {
    div()
        .absolute()
        .left(px(shape.x * zoom))
        .top(px(shape.y * zoom))
        .w(px(shape.w * zoom))
        .h(px(shape.h * zoom))
        .child(canvas(|_, _, _| {}, move |bounds, _, window, _| paint(&shape, bounds, zoom, window)).size_full())
}
