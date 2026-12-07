use std::time::{Duration, Instant};

use smithay::{
    backend::{
        renderer::{
            element::{
                AsRenderElements, Kind,
                memory::MemoryRenderBufferRenderElement,
                utils::{CropRenderElement, Relocate, RelocateRenderElement},
                render_elements,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            },
            gles::{GlesRenderer, element::PixelShaderElement},
        },
    },
    desktop::{PopupManager, Window},
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    wayland::compositor::with_states,
    output::{Output, Scale as OutputScale},
    utils::{Logical, Physical, Point, Rectangle, Scale, Size},
};

use crate::{frame, state::State};

render_elements! {
    pub Element<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Wallpaper=MemoryRenderBufferRenderElement<GlesRenderer>,
    Pixel=PixelShaderElement,
    Cropped=CropRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    Rounded=frame::Rounded,
}

pub type OutputElement = RelocateRenderElement<Element>;

/// How long a window takes to zoom and fade in once it first has something to show.
const APPEAR: Duration = Duration::from_millis(300);
/// How long a window takes to grow out of the icon it was opened from.
const GROW: Duration = Duration::from_millis(420);
/// How big a window starts its opening animation, as a share of its full size.
const APPEAR_FROM: f64 = 0.94;

pub fn scale_for(size: Size<i32, Physical>, width_mm: Option<u32>) -> OutputScale {
    let chosen = std::env::var("INNOS_SHELL_SCALE").ok().and_then(|v| v.parse().ok());
    let dpi = width_mm.filter(|mm| *mm > 0).map(|mm| size.w as f64 / (mm as f64 / 25.4));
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
    pub fn render_elements(&mut self, renderer: &mut GlesRenderer, output: &Output) -> Vec<OutputElement> {
        let scale = Scale::from(output.current_scale().fractional_scale());
        let origin = output.current_location();
        let primary = self.outputs.first() == Some(output);
        let shown: Vec<usize> = (0..self.natives.len()).rev().filter(|&i| self.natives[i].shown()).collect();
        let mut elements: Vec<Element> = self.cursor_elements(renderer, scale);
        for &index in &shown {
            elements.extend(self.popup_elements(renderer, index, scale));
        }
        if primary {
            for layer in self.layers.iter().rev().filter(|l| self.layer_shown(l)) {
                elements.extend(fullscreen_elements(&layer.window, renderer, origin, scale).into_iter().map(Element::Surface));
            }
        }
        if let (Some(preview), Some(shaders), Some(chrome)) = (self.preview, &self.shaders, &self.chrome) {
            elements.push(Element::Pixel(frame::preview(shaders, chrome, preview)));
        }
        let height = output.current_mode().map_or(0, |mode| mode.size.h);
        for &index in &shown {
            elements.extend(self.native_elements(renderer, index, scale, (origin, height)));
        }
        if let (Some(shell), true) = (&self.shell, primary) {
            elements.extend(fullscreen_elements(shell, renderer, origin, scale).into_iter().map(Element::Surface));
        }

        let size = output.current_mode().map(|mode| mode.size.to_logical(output.current_scale().integer_scale()));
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
        elements.into_iter().map(|element| RelocateRenderElement::from_element(element, shift, Relocate::Relative)).collect()
    }

    fn cursor_elements(&self, renderer: &mut GlesRenderer, scale: Scale<f64>) -> Vec<Element> {
        let Some(cursor) = &self.cursor_image else { return Vec::new() };
        let at = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();
        match &self.cursor {
            CursorImageStatus::Hidden => Vec::new(),
            CursorImageStatus::Surface(surface) => {
                let hotspot = with_states(surface, |states| {
                    states.data_map.get::<CursorImageSurfaceData>().map(|data| data.lock().unwrap().hotspot)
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
                MemoryRenderBufferRenderElement::from_buffer(renderer, at, &cursor.buffer, None, None, None, Kind::Cursor)
                    .ok()
                    .map(Element::Wallpaper)
                    .into_iter()
                    .collect()
            }
        }
    }

    fn popup_elements(&self, renderer: &mut GlesRenderer, index: usize, scale: Scale<f64>) -> Vec<Element> {
        let native = &self.natives[index];
        let Some(loc) = native.render_location() else { return Vec::new() };
        let surface = native.window.toplevel().unwrap().wl_surface();
        PopupManager::popups_for_surface(surface)
            .flat_map(|(popup, at)| {
                let at = (loc + native.window.geometry().loc + at - popup.geometry().loc).to_physical_precise_round(scale);
                render_elements_from_surface_tree(renderer, popup.wl_surface(), at, scale, 1.0, Kind::Unspecified)
            })
            .map(Element::Surface)
            .collect()
    }

    fn native_elements(&mut self, renderer: &mut GlesRenderer, index: usize, scale: Scale<f64>, screen: (Point<i32, Logical>, i32)) -> Vec<Element> {
        let mut elements = Vec::new();
        let native = &self.natives[index];
        let Some(loc) = native.render_location() else { return elements };
        let surface = native.window.toplevel().unwrap().wl_surface().clone();
        let mut content: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = render_elements_from_surface_tree(
            renderer,
            &surface,
            loc.to_physical_precise_round(scale),
            scale,
            1.0,
            Kind::Unspecified,
        );
        // Nothing of a window, not even its shadow, shows until it has drawn its first frame.
        if content.is_empty() {
            return elements;
        }
        let appeared = *self.natives[index].appeared.get_or_insert_with(Instant::now);
        let native = &self.natives[index];
        let duration = if native.from.is_some() { GROW } else { APPEAR };
        let progress = (appeared.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.0);
        let eased = 1.0 - (1.0 - progress).powi(3);
        let animating = progress < 1.0;
        let place = native.rect.unwrap_or(Rectangle::new(loc, native.window.geometry().size)).to_f64();
        let center = place.loc + Point::from((place.size.w / 2.0, place.size.h / 2.0));
        // While opening, everything about the window is drawn scaled about its centre, which glides
        // from the icon it was opened from when there was one.
        let (grow, now_center, alpha) = match native.from.map(|r| r.to_f64()) {
            Some(icon) => {
                let start = (icon.size.w / place.size.w.max(1.0)).min(icon.size.h / place.size.h.max(1.0));
                let from_center = icon.loc + Point::from((icon.size.w / 2.0, icon.size.h / 2.0));
                let now = from_center + (center - from_center).upscale(eased);
                (start + (1.0 - start) * eased, now, (progress * 4.0).min(1.0) as f32)
            }
            None => (APPEAR_FROM + (1.0 - APPEAR_FROM) * eased, center, eased as f32),
        };
        let fit_point = |p: Point<i32, Logical>| now_center + (p.to_f64() - center).upscale(grow);
        let fit = |r: Rectangle<i32, Logical>| {
            Rectangle::new(fit_point(r.loc).to_i32_round(), r.size.to_f64().upscale(grow).to_i32_round())
        };
        let drawn = Scale::from((scale.x * grow, scale.y * grow));
        if animating {
            content = render_elements_from_surface_tree(
                renderer,
                &surface,
                fit_point(loc).to_physical_precise_round(scale),
                drawn,
                alpha,
                Kind::Unspecified,
            );
        }
        if let (true, false, Some(shaders), Some(rect)) = (native.view, native.max, &self.shaders, native.rect) {
            elements.extend(content.into_iter().map(Element::Surface));
            elements.push(Element::Pixel(frame::faded_shadow(shaders, fit(rect), alpha)));
            return elements;
        }
        let (Some(chrome), Some(shaders), true, Some(frame)) = (&self.chrome, &self.shaders, native.framed, native.rect) else {
            elements.extend(content.into_iter().map(Element::Surface));
            return elements;
        };
        if let Some(header) = self.headers.iter().find(|h| h.owner == native.id) {
            let at = fit_point(frame.loc - header.window.geometry().loc).to_physical_precise_round(scale);
            elements.extend(
                AsRenderElements::<GlesRenderer>::render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(&header.window, renderer, at, drawn, alpha)
                    .into_iter()
                    .map(Element::Surface),
            );
        }
        let max = native.max;
        let clip = frame::content(fit(frame)).to_physical_precise_round(scale);
        let (origin, height) = screen;
        let local = Rectangle::new(clip.loc - origin.to_physical_precise_round(scale), clip.size);
        let radius = frame::RADIUS * (scale.x * grow) as f32;
        for element in content {
            let Some(cropped) = CropRenderElement::from_element(element, scale, clip) else { continue };
            elements.push(if max { Element::Cropped(cropped) } else { Element::Rounded(shaders.rounded(cropped, local, radius, height)) });
        }
        let pieces = if animating {
            frame::faded(shaders, chrome, fit(frame), max, alpha)
        } else {
            self.natives[index].painted.entry(scale.x.to_bits()).or_default().elements(shaders, chrome, frame, max, scale.x)
        };
        elements.push(Element::Pixel(pieces.panel));
        elements.extend(pieces.shadow.map(Element::Pixel));
        elements
    }

    pub fn send_frames(&self, output: &Output) {
        let Some(size) = output.current_mode().map(|mode| mode.size.to_logical(output.current_scale().integer_scale())) else {
            return;
        };
        let area = Rectangle::new(output.current_location(), size);
        let visible = |n: &&crate::state::Native| n.shown() && n.rect.is_some_and(|r| r.overlaps(area));
        let headers = self.headers.iter().filter(|h| self.natives.iter().filter(visible).any(|n| n.id == h.owner)).map(|h| &h.window);
        let placed = self.natives.iter().filter(visible).map(|n| &n.window).chain(headers);
        let primary = self.outputs.first() == Some(output);
        let fullscreen = self.shell.iter().chain(self.layers.iter().map(|l| &l.window)).filter(|_| primary);
        for window in fullscreen.chain(placed) {
            window.send_frame(output, self.start.elapsed(), Some(Duration::ZERO), |_, _| Some(output.clone()));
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
