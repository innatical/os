use std::time::{Duration, Instant};

use smithay::{
    backend::renderer::{
        element::{
            memory::MemoryRenderBufferRenderElement,
            render_elements,
            surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
            utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement},
            AsRenderElements, Element as _, Kind,
        },
        gles::{element::PixelShaderElement, GlesRenderer},
    },
    desktop::{PopupManager, Window},
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    output::{Output, Scale as OutputScale},
    utils::{Logical, Physical, Point, Rectangle, Scale, Size},
    wayland::compositor::with_states,
};

use crate::{frame, state::State};

render_elements! {
    pub Element<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Wallpaper=MemoryRenderBufferRenderElement<GlesRenderer>,
    Pixel=PixelShaderElement,
    Moved=frame::Moved,
    Cropped=CropRenderElement<frame::Moved>,
    Rounded=frame::Rounded,
    Ghost=frame::Ghost,
    Backdrop=crate::blur::Shown,
}

pub type OutputElement = RelocateRenderElement<Element>;

render_elements! {
    pub Final<=GlesRenderer>;
    Plain=OutputElement,
    Colored=crate::hdr::Colored<OutputElement>,
    Composite=crate::hdr::Composite,
}

/// How long a window takes to zoom and fade in once it first has something to show.
const APPEAR: Duration = Duration::from_millis(300);
/// How long a window takes to grow out of the icon it was opened from.
const GROW: Duration = Duration::from_millis(420);
/// How long a minimizing window takes to shrink into its dock button.
pub const COLLAPSE: Duration = Duration::from_millis(320);
const HIGHLIGHT: Duration = Duration::from_millis(2000);
const HIGHLIGHT_FADE: f32 = 0.4;
/// How long an app window that hasn't drawn at its new size is given before it's asked again.
const NUDGE: Duration = Duration::from_millis(500);
/// How long a window takes to fade away once it's gone.
pub const CLOSE: Duration = Duration::from_millis(180);
/// How long what an app window draws takes to fade in once it's ready.
const REVEAL: Duration = Duration::from_millis(150);
/// How long an app window that never says it's ready waits after its first frame before showing.
const READY_WAIT: Duration = Duration::from_secs(2);
const HEADER_WAIT: Duration = Duration::from_millis(800);
/// How long an app window waits after its first frame for its title bar's color.
const TINT_WAIT: Duration = Duration::from_millis(150);
/// How big a window starts its opening animation, as a share of its full size.
const APPEAR_FROM: f64 = 0.94;

pub fn scale_for(size: Size<i32, Physical>, width_mm: Option<u32>) -> OutputScale {
    let chosen = std::env::var("INNOS_DESKTOP_SCALE")
        .ok()
        .and_then(|v| v.parse().ok());
    let dpi = width_mm
        .filter(|mm| *mm > 0)
        .map(|mm| size.w as f64 / (mm as f64 / 25.4));
    let fitting = match dpi {
        Some(dpi) if dpi >= 250.0 => 3,
        Some(dpi) if dpi >= 150.0 => 2,
        Some(_) => 1,
        None if size.w >= 2560 => 2,
        None => 1,
    };
    OutputScale::Integer(chosen.unwrap_or(fitting).max(1))
}

impl State {
    /// Windows whose apps quit on their own, fading away like a window closed from its frame.
    fn departed_elements(
        &mut self,
        scale: Scale<f64>,
        screen: (Point<i32, Logical>, i32),
    ) -> Vec<Element> {
        self.departed.retain(|d| d.at.elapsed() < CLOSE);
        let mut elements = Vec::new();
        let Some(shaders) = self.shaders.clone() else {
            return elements;
        };
        for departed in &mut self.departed {
            let p = (departed.at.elapsed().as_secs_f64() / CLOSE.as_secs_f64()).min(1.0);
            let eased = 1.0 - (1.0 - p).powi(2);
            let (grow, fade) = (1.0 - 0.05 * eased, (1.0 - eased) as f32);
            let rect = departed.rect.to_f64();
            let center = rect.loc + Point::from((rect.size.w / 2.0, rect.size.h / 2.0));
            let physical = center.to_physical(scale);
            let fit = |r: Rectangle<i32, Logical>| {
                let r = r.to_f64();
                Rectangle::new(
                    (center + (r.loc - center).upscale(grow)).to_i32_round(),
                    r.size.upscale(grow).to_i32_round(),
                )
            };
            let (origin, height) = screen;
            let clip = departed.clip.map(|content| {
                let c = fit(content).to_physical_precise_round(scale);
                (
                    Rectangle::new(c.loc - origin.to_physical_precise_round(scale), c.size),
                    frame::RADIUS * (scale.x * grow) as f32,
                    height,
                )
            });
            let mut pieces = self.chrome.as_ref().filter(|_| departed.panel).map(|chrome| {
                frame::faded(
                    &shaders,
                    &departed.tint.chrome(chrome),
                    fit(departed.rect),
                    departed.square,
                    departed.clip.is_some(),
                    fade,
                )
            });
            elements.extend(departed.header.iter().map(|inner| {
                Element::Ghost(shaders.ghost(inner.clone(), physical, grow, fade, None))
            }));
            elements.extend(pieces.as_mut().and_then(|p| p.edge.take()).map(Element::Pixel));
            elements.extend(departed.frame.iter().map(|inner| {
                Element::Ghost(shaders.ghost(inner.clone(), physical, grow, fade, clip))
            }));
            if let Some(pieces) = pieces {
                elements.push(Element::Pixel(pieces.panel));
                elements.extend(pieces.shadow.map(Element::Pixel));
            }
        }
        elements
    }

    /// The full screen window that covers all of `output` and has settled there, so nothing behind
    /// it needs drawing and what it draws can go to the screen as it is.
    pub fn cover(&self, output: &Output) -> Option<u32> {
        let area = Rectangle::new(
            output.current_location(),
            crate::settings::logical_size(output)?,
        );
        let front = self
            .natives
            .iter()
            .rev()
            .find(|n| n.shown() && n.rect.is_some_and(|r| r.overlaps(area)))?;
        let settled = front
            .glide
            .is_none_or(|(_, at)| at.elapsed() >= crate::state::GLIDE)
            && front
                .appeared
                .is_some_and(|at| at.elapsed() >= GROW.max(APPEAR))
            && front.shown_at.is_some_and(|at| at.elapsed() >= REVEAL);
        (!self.locked && front.fullscreen && front.rect == Some(area) && settled)
            .then_some(front.id)
    }

    /// Whether the game covering `output` asked to tear rather than wait for the screen.
    pub fn tears(&self, output: &Output) -> bool {
        let Some(native) = self.cover(output).and_then(|id| self.native(id)) else {
            return false;
        };
        native
            .window
            .toplevel()
            .is_some_and(|t| crate::tearing::wants_tearing(t.wl_surface()))
    }

    pub fn render_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
    ) -> Vec<OutputElement> {
        let scale = Scale::from(output.current_scale().fractional_scale());
        let origin = output.current_location();
        let primary = self.outputs.first() == Some(output);
        let collapsing =
            |n: &crate::state::Native| n.collapsing.is_some_and(|at| at.elapsed() < COLLAPSE);
        let locked = self.locked;
        let cover = self.cover(output);
        let mut shown: Vec<usize> = (0..self.natives.len())
            .rev()
            .filter(|&i| !locked && (self.natives[i].shown() || collapsing(&self.natives[i])))
            .collect();
        if let Some(front) =
            cover.and_then(|id| shown.iter().position(|&i| self.natives[i].id == id))
        {
            shown.truncate(front + 1);
        }
        let mut elements: Vec<Element> = self.cursor_elements(renderer, scale);
        elements.extend(self.highlight_element(output).map(Element::Pixel));
        for &index in &shown {
            elements.extend(self.popup_elements(renderer, index, scale));
        }
        let mut backdrop = None;
        if primary && !locked {
            for layer in self.layers_front_first() {
                elements.extend(
                    fullscreen_elements(&layer.window, renderer, origin, scale)
                        .into_iter()
                        .map(Element::Surface),
                );
                if let Some(wanted) = layer.backdrop {
                    backdrop.get_or_insert((elements.len(), wanted));
                }
            }
        }
        if let (Some(preview), Some(shaders), Some(chrome), false) =
            (self.preview, &self.shaders, &self.chrome, locked)
        {
            elements.push(Element::Pixel(frame::preview(shaders, chrome, preview)));
        }
        let height = output.current_mode().map_or(0, |mode| mode.size.h);
        if !locked {
            elements.extend(self.departed_elements(scale, (origin, height)));
        }
        for &index in &shown {
            elements.extend(self.native_elements(renderer, index, scale, (origin, height)));
        }
        if let (Some(home), true, None) = (&self.home_window, primary, cover) {
            elements.extend(
                fullscreen_elements(home, renderer, origin, scale)
                    .into_iter()
                    .map(Element::Surface),
            );
        }

        let size = crate::settings::logical_size(output).filter(|_| cover.is_none());
        if let (Some(wallpaper), Some(size)) = (&self.wallpaper, size) {
            let (w, h) = (wallpaper.size.w as f64, wallpaper.size.h as f64);
            let cover = (size.w as f64 / w).max(size.h as f64 / h);
            let (sw, sh) = (size.w as f64 / cover, size.h as f64 / cover);
            let src = Rectangle::new(((w - sw) / 2.0, (h - sh) / 2.0).into(), (sw, sh).into());
            match MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                origin.to_f64().to_physical(scale),
                &wallpaper.buffer,
                None,
                Some(src),
                Some(size),
                Kind::Unspecified,
            ) {
                Ok(element) => elements.push(Element::Wallpaper(element)),
                Err(e) => tracing::warn!("wallpaper failed: {e:?}"),
            }
        }
        let shift = Point::default() - origin.to_physical_precise_round(scale);
        let mut elements: Vec<OutputElement> = elements
            .into_iter()
            .map(|element| RelocateRenderElement::from_element(element, shift, Relocate::Relative))
            .collect();
        if let (Some((at, wanted)), Some(mode)) = (backdrop, output.current_mode()) {
            self.blur.insert(
                renderer,
                &output.name(),
                mode.size,
                scale,
                &mut elements,
                at,
                &wanted,
            );
        }
        elements
    }

    fn highlight_element(&self, output: &Output) -> Option<PixelShaderElement> {
        let (name, color, at) = self.highlight.as_ref()?;
        let left = HIGHLIGHT.saturating_sub(at.elapsed()).as_secs_f32();
        if *name != output.name() || left <= 0.0 {
            return None;
        }
        let area = Rectangle::new(
            output.current_location(),
            crate::settings::logical_size(output)?,
        );
        Some(frame::outline(
            self.shaders.as_ref()?,
            area,
            *color,
            (left / HIGHLIGHT_FADE).min(1.0),
        ))
    }

    fn cursor_elements(&self, renderer: &mut GlesRenderer, scale: Scale<f64>) -> Vec<Element> {
        let Some(cursor) = &self.cursor_image else {
            return Vec::new();
        };
        let at = self
            .seat
            .get_pointer()
            .map(|p| p.current_location())
            .unwrap_or_default();
        match &self.cursor {
            CursorImageStatus::Hidden => Vec::new(),
            CursorImageStatus::Surface(surface) => {
                let hotspot = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .map(|data| data.lock().unwrap().hotspot)
                })
                .unwrap_or_default();
                let at = (at - hotspot.to_f64()).to_physical(scale).to_i32_round();
                render_elements_from_surface_tree(renderer, surface, at, scale, 1.0, Kind::Cursor)
                    .into_iter()
                    .map(Element::Surface)
                    .collect()
            }
            CursorImageStatus::Named(_) => {
                let at = (at - cursor.hotspot.to_f64()).to_physical(scale);
                MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    at,
                    &cursor.buffer,
                    None,
                    None,
                    None,
                    Kind::Cursor,
                )
                .ok()
                .map(Element::Wallpaper)
                .into_iter()
                .collect()
            }
        }
    }

    fn popup_elements(
        &self,
        renderer: &mut GlesRenderer,
        index: usize,
        scale: Scale<f64>,
    ) -> Vec<Element> {
        let native = &self.natives[index];
        let Some(loc) = native.render_location() else {
            return Vec::new();
        };
        let surface = native.window.toplevel().unwrap().wl_surface();
        PopupManager::popups_for_surface(surface)
            .flat_map(|(popup, at)| {
                let at = (loc + native.window.geometry().loc + at - popup.geometry().loc)
                    .to_physical_precise_round(scale);
                render_elements_from_surface_tree(
                    renderer,
                    popup.wl_surface(),
                    at,
                    scale,
                    1.0,
                    Kind::Unspecified,
                )
            })
            .map(Element::Surface)
            .collect()
    }

    fn native_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        index: usize,
        scale: Scale<f64>,
        screen: (Point<i32, Logical>, i32),
    ) -> Vec<Element> {
        let mut elements = Vec::new();
        let native = &self.natives[index];
        let Some(loc) = native.render_location() else {
            return elements;
        };
        let surface = native.window.toplevel().unwrap().wl_surface().clone();
        let mut content: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
            render_elements_from_surface_tree(
                renderer,
                &surface,
                loc.to_physical_precise_round(scale),
                scale,
                1.0,
                Kind::Unspecified,
            );
        // App windows get their background and outline from here, so their frame can show and
        // grow as soon as they're placed, with what they draw fading in once they're ready.
        // Anything else waits for its first frame, so its shadow never shows around nothing.
        let has_content = !content.is_empty();
        let framed_view = {
            let native = &self.natives[index];
            native.view && native.rect.is_some() && self.chrome.is_some() && self.shaders.is_some()
        };
        if has_content {
            // Kept so the window can still fade away if its app quits without being asked.
            self.natives[index].last_frame = render_elements_from_surface_tree(
                renderer,
                &surface,
                loc.to_physical_precise_round(scale),
                scale,
                1.0,
                Kind::Unspecified,
            )
            .into_iter()
            .map(std::rc::Rc::new)
            .collect();
        }
        if has_content {
            self.look_at(renderer, index, &content, scale);
        }
        let header_drawn = {
            let native = &self.natives[index];
            !native.headed()
                || self.headers.iter().any(|h| {
                    h.owner == native.id
                        && h.drawn
                        && native
                            .rect
                            .is_some_and(|r| h.window.geometry().size == r.size)
                })
        };
        let native = &mut self.natives[index];
        if has_content {
            native.first_frame.get_or_insert_with(Instant::now);
        }
        let waited = |wait| native.first_frame.is_some_and(|at| at.elapsed() >= wait);
        let ready = has_content
            && (!native.view || native.ready || waited(READY_WAIT))
            && (header_drawn || native.appeared.is_some() || waited(HEADER_WAIT))
            && (!native.headed()
                || native.tint.known()
                || native.appeared.is_some()
                || waited(TINT_WAIT));
        if ready {
            native.shown_at.get_or_insert_with(Instant::now);
        }
        if !ready && !framed_view {
            return elements;
        }
        let appeared = *native.appeared.get_or_insert_with(Instant::now);
        let shown_at = native.shown_at;
        let native = &self.natives[index];
        let duration = if native.from.is_some() { GROW } else { APPEAR };
        let progress = (appeared.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.0);
        let eased = 1.0 - (1.0 - progress).powi(3);
        let reveal = shown_at.map_or(0.0, |at| {
            (at.elapsed().as_secs_f64() / REVEAL.as_secs_f64()).min(1.0)
        });
        let mut animating = progress < 1.0 || reveal < 1.0;
        let place = native
            .rect
            .unwrap_or(Rectangle::new(loc, native.window.geometry().size))
            .to_f64();
        let center = place.loc + Point::from((place.size.w / 2.0, place.size.h / 2.0));
        // While opening, everything about the window is drawn scaled about its centre, which glides
        // from the icon it was opened from when there was one.
        let (grow, now_center, alpha) = match native.from.map(|r| r.to_f64()) {
            Some(icon) => {
                let start =
                    (icon.size.w / place.size.w.max(1.0)).min(icon.size.h / place.size.h.max(1.0));
                let from_center = icon.loc + Point::from((icon.size.w / 2.0, icon.size.h / 2.0));
                let now = from_center + (center - from_center).upscale(eased);
                (
                    start + (1.0 - start) * eased,
                    now,
                    (progress * 4.0).min(1.0) as f32,
                )
            }
            None => (
                APPEAR_FROM + (1.0 - APPEAR_FROM) * eased,
                center,
                eased as f32,
            ),
        };
        // Closing fades the window away as it shrinks a little; minimizing shrinks it into its dock button.
        let (grow, now_center, alpha) =
            if let (true, Some(at)) = (native.minimized, native.collapsing) {
                let p = (at.elapsed().as_secs_f64() / COLLAPSE.as_secs_f64()).min(1.0);
                if p >= 1.0 {
                    return elements;
                }
                animating = true;
                let eased = if p < 0.5 {
                    4.0 * p * p * p
                } else {
                    1.0 - (-2.0 * p + 2.0).powi(3) / 2.0
                };
                // Without its own button, it shrinks into the middle of the dock.
                let dock = self
                    .layers
                    .iter()
                    .find(|l| l.name == "dock")
                    .and_then(|l| l.input.first().copied());
                let spot = self.dock_spots.get(&native.id).copied().or_else(|| {
                    dock.map(|d| {
                        Rectangle::new(
                            d.loc + Point::from((d.size.w / 2 - 20, d.size.h / 2 - 20)),
                            Size::from((40, 40)),
                        )
                    })
                });
                let spot = spot.map(|r| r.to_f64()).unwrap_or_else(|| {
                    let screen = self.output_size().unwrap_or_default().to_f64();
                    Rectangle::new(
                        Point::from((screen.w / 2.0 - 24.0, screen.h - 64.0)),
                        Size::from((48.0, 48.0)),
                    )
                });
                let target =
                    (spot.size.w / place.size.w.max(1.0)).min(spot.size.h / place.size.h.max(1.0));
                let spot_center = spot.loc + Point::from((spot.size.w / 2.0, spot.size.h / 2.0));
                (
                    1.0 + (target - 1.0) * eased,
                    center + (spot_center - center).upscale(eased),
                    alpha * (1.0 - p.powi(3)) as f32,
                )
            } else {
                (grow, now_center, alpha)
            };
        let fit_point = |p: Point<i32, Logical>| now_center + (p.to_f64() - center).upscale(grow);
        let fit = |r: Rectangle<i32, Logical>| {
            Rectangle::new(
                fit_point(r.loc).to_i32_round(),
                r.size.to_f64().upscale(grow).to_i32_round(),
            )
        };
        // Gliding to a new place, like after snapping, the window's frame follows where it is now,
        // and what its app drew, at whatever size it last drew it, is stretched to fill it.
        let gliding = native
            .glide
            .filter(|(_, at)| at.elapsed() < crate::state::GLIDE)
            .and_then(|_| native.displayed());
        // An app window that hasn't drawn at the size it was given yet, like while it's being resized,
        // shows what it drew at its own size, cut to the window; if it's slow to, it's asked again.
        let lagging = native.view
            && native
                .content()
                .is_some_and(|c| c.size != native.window.geometry().size);
        let cropping = lagging && gliding.is_none();
        // While its edge is dragged, the window keeps to the size its app last drew, so its edge and
        // what it drew move together, behind the pointer rather than apart.
        let held = match (&self.grab, cropping, native.content()) {
            (Some(crate::grab::Grab::Resize { id, edges, .. }), true, Some(rect))
                if *id == native.id =>
            {
                use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
                let size = native.window.geometry().size;
                let left = matches!(
                    edges,
                    ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft
                );
                let top = matches!(
                    edges,
                    ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight
                );
                let x = if left {
                    rect.loc.x + rect.size.w - size.w
                } else {
                    rect.loc.x
                };
                let y = if top {
                    rect.loc.y + rect.size.h - size.h
                } else {
                    rect.loc.y
                };
                Some(Rectangle::new((x, y).into(), size))
            }
            _ => None,
        };
        if gliding.is_some() {
            animating = true;
        }
        if lagging
            && native
                .glide
                .is_none_or(|(_, at)| at.elapsed() >= crate::state::GLIDE)
        {
            if native.nudged.is_none_or(|at| at.elapsed() >= NUDGE) {
                if let Some(toplevel) = native.window.toplevel() {
                    toplevel.send_configure();
                }
                self.natives[index].nudged = Some(Instant::now());
            }
        } else if !lagging && native.nudged.is_some() {
            self.natives[index].nudged = None;
        }
        let native = &self.natives[index];
        let mapping =
            |anchor: Point<f64, Logical>, from: Size<i32, Logical>, to: Rectangle<i32, Logical>| {
                let pivot: Point<i32, Physical> = anchor.to_physical_precise_round(scale);
                let shift: Point<i32, Physical> =
                    (to.loc.to_f64() - anchor).to_physical_precise_round(scale);
                let stretch = Scale::from((
                    to.size.w as f64 / from.w.max(1) as f64,
                    to.size.h as f64 / from.h.max(1) as f64,
                ));
                move |element: WaylandSurfaceRenderElement<GlesRenderer>| -> frame::Moved {
                    RelocateRenderElement::from_element(
                        RescaleRenderElement::from_element(element, pivot, stretch),
                        shift,
                        Relocate::Relative,
                    )
                }
            };
        let pivot: Point<i32, Physical> = center.to_physical_precise_round(scale);
        let shift: Point<i32, Physical> = (now_center - center).to_physical_precise_round(scale);
        let centered = move |element: WaylandSurfaceRenderElement<GlesRenderer>| -> frame::Moved {
            RelocateRenderElement::from_element(
                RescaleRenderElement::from_element(element, pivot, grow),
                shift,
                Relocate::Relative,
            )
        };
        let content_rect = native.content();
        let surface_size = native.window.geometry().size;
        let framed = native.headed();
        let moved = move |element: WaylandSurfaceRenderElement<GlesRenderer>| -> frame::Moved {
            match (gliding.or(held), content_rect) {
                (Some(shown), Some(content)) => {
                    let to = if framed { frame::content(shown) } else { shown };
                    mapping(content.loc.to_f64(), surface_size, to)(element)
                }
                _ => centered(element),
            }
        };
        let fit = move |r: Rectangle<i32, Logical>| gliding.unwrap_or_else(|| fit(r));
        let content_alpha = if framed_view {
            alpha * reveal as f32
        } else {
            alpha
        };
        if !ready {
            content.clear();
        } else if animating {
            content = render_elements_from_surface_tree(
                renderer,
                &surface,
                loc.to_physical_precise_round(scale),
                scale,
                content_alpha,
                Kind::Unspecified,
            );
        }
        let content: Vec<frame::Moved> = content.into_iter().map(moved).collect();
        let cut = |content: Vec<frame::Moved>,
                   shaders: &frame::Shaders,
                   rect: Rectangle<i32, Logical>,
                   round: bool|
         -> Vec<Element> {
            let clip = rect.to_physical_precise_round(scale);
            let (origin, height) = screen;
            let local = Rectangle::new(
                clip.loc - origin.to_physical_precise_round(scale),
                clip.size,
            );
            let radius = frame::RADIUS * (scale.x * grow) as f32;
            content
                .into_iter()
                .filter_map(|element| CropRenderElement::from_element(element, scale, clip))
                .map(|cropped| {
                    if round {
                        Element::Rounded(shaders.rounded(cropped, local, radius, height))
                    } else {
                        Element::Cropped(cropped)
                    }
                })
                .collect()
        };
        if let (true, Some(shaders), Some(rect)) = (cropping, &self.shaders, native.rect) {
            let rect = held.unwrap_or(rect);
            let max = native.square;
            elements.extend(cut(content, shaders, fit(rect), !max));
            if framed_view {
                let Some(chrome) = &self.chrome else {
                    return elements;
                };
                let pieces = if animating {
                    frame::faded(shaders, chrome, fit(rect), max, false, alpha)
                } else {
                    self.natives[index]
                        .painted
                        .entry(scale.x.to_bits())
                        .or_default()
                        .elements(shaders, chrome, rect, max, false, scale.x)
                };
                elements.push(Element::Pixel(pieces.panel));
                elements.extend(pieces.shadow.map(Element::Pixel));
            } else if !max {
                elements.push(Element::Pixel(frame::faded_shadow(
                    shaders,
                    fit(rect),
                    alpha,
                )));
            }
            return elements;
        }
        if framed_view {
            let (Some(chrome), Some(shaders), Some(rect)) =
                (&self.chrome, &self.shaders, native.rect)
            else {
                return elements;
            };
            let square = native.square;
            elements.extend(content.into_iter().map(Element::Moved));
            let pieces = if animating {
                frame::faded(shaders, chrome, fit(rect), square, false, alpha)
            } else {
                self.natives[index]
                    .painted
                    .entry(scale.x.to_bits())
                    .or_default()
                    .elements(shaders, chrome, rect, square, false, scale.x)
            };
            elements.push(Element::Pixel(pieces.panel));
            elements.extend(pieces.shadow.map(Element::Pixel));
            return elements;
        }
        if let (true, false, Some(shaders), Some(rect)) =
            (native.view, native.square, &self.shaders, native.rect)
        {
            elements.extend(content.into_iter().map(Element::Moved));
            elements.push(Element::Pixel(frame::faded_shadow(
                shaders,
                fit(rect),
                alpha,
            )));
            return elements;
        }
        let (Some(chrome), Some(shaders), true, Some(frame)) =
            (&self.chrome, &self.shaders, native.headed(), native.rect)
        else {
            elements.extend(content.into_iter().map(Element::Moved));
            return elements;
        };
        if let Some(at_header) = self.headers.iter().position(|h| h.owner == native.id) {
            let header = self.headers[at_header].window.clone();
            let resting = (frame.loc - header.geometry().loc).to_physical_precise_round(scale);
            let header_size = header.geometry().size;
            // A title bar that hasn't drawn at its window's width yet is stretched to it, so its controls
            // stay on the window, and asked again if it's slow to.
            let header_lagging = header_size != frame.size;
            if header_lagging
                && self.headers[at_header]
                    .nudged
                    .is_none_or(|at| at.elapsed() >= NUDGE)
            {
                if let Some(toplevel) = header.toplevel() {
                    toplevel.send_configure();
                }
                self.headers[at_header].nudged = Some(Instant::now());
            } else if !header_lagging {
                self.headers[at_header].nudged = None;
            }
            let stretch_to = gliding.or(header_lagging.then_some(frame));
            elements.extend(
                AsRenderElements::<GlesRenderer>::render_elements::<
                    WaylandSurfaceRenderElement<GlesRenderer>,
                >(&header, renderer, resting, scale, alpha)
                .into_iter()
                .map(|e| {
                    Element::Moved(match stretch_to {
                        Some(shown) => mapping(frame.loc.to_f64(), header_size, shown)(e),
                        None => centered(e),
                    })
                }),
            );
            // Kept so the title bar can fade away with its window.
            let kept = AsRenderElements::<GlesRenderer>::render_elements::<
                WaylandSurfaceRenderElement<GlesRenderer>,
            >(&header, renderer, resting, scale, 1.0)
            .into_iter()
            .map(std::rc::Rc::new)
            .collect();
            self.headers[at_header].last_frame = kept;
        }
        let max = native.square;
        let chrome = &native.tint.chrome(chrome);
        let pieces = if animating {
            frame::faded(shaders, chrome, fit(frame), max, true, alpha)
        } else {
            self.natives[index]
                .painted
                .entry(scale.x.to_bits())
                .or_default()
                .elements(shaders, chrome, frame, max, true, scale.x)
        };
        elements.extend(pieces.edge.map(Element::Pixel));
        let clip = frame::content(fit(frame)).to_physical_precise_round(scale);
        let (origin, height) = screen;
        let local = Rectangle::new(
            clip.loc - origin.to_physical_precise_round(scale),
            clip.size,
        );
        let radius = frame::RADIUS * (scale.x * grow) as f32;
        for element in content {
            let Some(cropped) = CropRenderElement::from_element(element, scale, clip) else {
                continue;
            };
            elements.push(if max {
                Element::Cropped(cropped)
            } else {
                Element::Rounded(shaders.rounded(cropped, local, radius, height))
            });
        }
        elements.push(Element::Pixel(pieces.panel));
        elements.extend(pieces.shadow.map(Element::Pixel));
        elements
    }

    /// Keeps up with the color along the top of a window that has our title bar.
    fn look_at(
        &mut self,
        renderer: &mut GlesRenderer,
        index: usize,
        content: &[WaylandSurfaceRenderElement<GlesRenderer>],
        scale: Scale<f64>,
    ) {
        let Some(chrome) = self.chrome else { return };
        let native = &mut self.natives[index];
        let (true, Some(area)) = (native.headed(), native.content()) else {
            return;
        };
        let shown = native.appeared.is_some();
        if native.tint.read(renderer, shown, &chrome) {
            self.dirty = true;
        }
        if !self.natives[index].tint.due() {
            return;
        }
        // HDR pixels aren't in the title bar's color space.
        let descriptions = self.descriptions();
        let hdr = content.iter().any(|e| {
            descriptions
                .get(e.id())
                .is_some_and(|d| crate::hdr::Screen::Sdr.decode(d).is_some())
        });
        let tint = &mut self.natives[index].tint;
        if hdr {
            tint.skip();
        } else {
            tint.look(
                renderer,
                &mut self.strip,
                content,
                area.to_physical_precise_round(scale),
                scale,
            );
        }
    }

    /// Converts app pixels drawn in other color spaces for this screen. When the screen passes
    /// a game's PQ signal straight through, everything else is encoded to match it instead.
    pub fn colored(
        &self,
        output: &Output,
        elements: Vec<OutputElement>,
        through: bool,
    ) -> Vec<Final> {
        let Some(program) = self.shaders.as_ref().map(|s| s.color.clone()) else {
            return elements.into_iter().map(Final::Plain).collect();
        };
        let screen = self.color.screen(output);
        let descriptions = self.descriptions();
        let encode = screen.encode().filter(|_| through);
        elements
            .into_iter()
            .map(|element| {
                let description = descriptions.get(element.id());
                let params = match encode {
                    Some(_) if description.is_some_and(|d| screen.matches(d)) => None,
                    Some(encode) => Some(encode),
                    None => description.and_then(|d| screen.decode(d)),
                };
                match params {
                    Some(params) => {
                        Final::Colored(crate::hdr::Colored::new(element, params, program.clone()))
                    }
                    None => Final::Plain(element),
                }
            })
            .collect()
    }

    pub fn send_frames(&self, output: &Output) {
        let Some(size) = crate::settings::logical_size(output) else {
            return;
        };
        let area = Rectangle::new(output.current_location(), size);
        let cover = self.cover(output);
        let visible = |n: &&crate::state::Native| {
            n.shown()
                && n.rect.is_some_and(|r| r.overlaps(area))
                && cover.is_none_or(|id| n.id == id)
        };
        let headers = self
            .headers
            .iter()
            .filter(|h| {
                h.owner == crate::state::SPARE
                    || self.natives.iter().filter(visible).any(|n| n.id == h.owner)
            })
            .map(|h| &h.window);
        let placed = self
            .natives
            .iter()
            .filter(visible)
            .map(|n| &n.window)
            .chain(headers);
        let primary = self.outputs.first() == Some(output);
        let home = self.home_window.iter().filter(|_| cover.is_none());
        let layers = self
            .layers
            .iter()
            .filter(|l| cover.is_none() || self.layer_shown(l))
            .map(|l| &l.window);
        let fullscreen = home.chain(layers).filter(|_| primary);
        for window in fullscreen.chain(placed) {
            window.send_frame(
                output,
                self.start.elapsed(),
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
    }
}

fn fullscreen_elements(
    window: &Window,
    renderer: &mut GlesRenderer,
    origin: Point<i32, Logical>,
    scale: Scale<f64>,
) -> Vec<WaylandSurfaceRenderElement<GlesRenderer>> {
    let at = (origin - window.geometry().loc).to_physical_precise_round(scale);
    AsRenderElements::<GlesRenderer>::render_elements(window, renderer, at, scale, 1.0)
}
