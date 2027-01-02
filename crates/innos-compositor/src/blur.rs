//! Blurs what's behind parts of the dock and control center. It's the blur GPUI draws inside its
//! own windows, down to the numbers, so they look the same here as in a browser.

use std::{cell::Cell, collections::HashMap};

use innos_desktop_protocol::Backdrop;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Frame, Offscreen, Renderer, Texture,
            element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
            gles::{GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType, UniformValue},
            utils::{CommitCounter, DamageSet, OpaqueRegions},
        },
    },
    utils::{Buffer as BufferCoords, Physical, Point, Rectangle, Scale, Size, Transform},
};

use crate::{
    hdr::{Colored, Conversions, Params},
    render::OutputElement,
};

const HEAD: &str = r#"#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
"#;

const DOWN: &str = r#"
uniform vec2 reach;

void main() {
    vec4 sum = texture2D(tex, v_coords) * 4.0;
    sum += texture2D(tex, v_coords - reach);
    sum += texture2D(tex, v_coords + reach);
    sum += texture2D(tex, v_coords + vec2(reach.x, -reach.y));
    sum += texture2D(tex, v_coords - vec2(reach.x, -reach.y));
    gl_FragColor = vec4(sum.rgb / 8.0, 1.0);
}
"#;

const TENT: &str = r#"
vec4 tent(vec2 uv, vec2 h) {
    vec4 sum = tap(uv + vec2(-h.x * 2.0, 0.0));
    sum += tap(uv + vec2(-h.x, h.y)) * 2.0;
    sum += tap(uv + vec2(0.0, h.y * 2.0));
    sum += tap(uv + vec2(h.x, h.y)) * 2.0;
    sum += tap(uv + vec2(h.x * 2.0, 0.0));
    sum += tap(uv + vec2(h.x, -h.y)) * 2.0;
    sum += tap(uv + vec2(0.0, -h.y * 2.0));
    sum += tap(uv + vec2(-h.x, -h.y)) * 2.0;
    return sum / 12.0;
}
"#;

const UP: &str = r#"
uniform vec2 reach;

vec4 tap(vec2 uv) {
    return texture2D(tex, uv);
}
//_TENT_

void main() {
    gl_FragColor = vec4(tent(v_coords, reach).rgb, 1.0);
}
"#;

// `shape` is the whole blurred rectangle in screen pixels, measured from the part of it that's on screen.
const SHAPE: &str = r#"
uniform vec2 size;
uniform vec4 shape;
uniform float radius;
uniform float saturate;

float edge(vec2 at) {
    vec2 middle = shape.zw * 0.5;
    float limit = min(middle.x, middle.y);
    float r = min(radius, limit);
    float power = 2.0;
    if (r > 0.0 && r < limit) {
        float s = clamp((limit - r) * 2.0 / limit, 0.0, 1.0);
        r = min(r * mix(1.0, 2.0, s), limit);
        power = mix(2.0, 4.0, s);
    }
    vec2 q = abs(at - shape.xy - middle) - middle + r;
    vec2 outside = max(q, 0.0);
    float reached = max(outside.x, outside.y);
    float inner = min(max(q.x, q.y), 0.0);
    if (power <= 2.0 || reached <= 0.0) {
        return length(outside) + inner - r;
    }
    vec2 unit = max(outside / reached, vec2(1e-4));
    float sum = pow(unit.x, power) + pow(unit.y, power);
    float slope = length(pow(unit, vec2(power - 1.0))) / pow(sum, (power - 1.0) / power);
    return (reached * pow(sum, 1.0 / power) - r) / slope + inner;
}

vec4 shaped(vec4 color, vec2 at, float keep) {
    float grey = dot(color.rgb, vec3(0.2126, 0.7152, 0.0722));
    // Dithers by up to half a step, so dark blurs don't show bands.
    float noise = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) - 0.5;
    vec3 rgb = max(mix(vec3(grey), color.rgb, saturate) + noise / 255.0, 0.0);
    return vec4(rgb, 1.0) * clamp(0.5 - edge(at), 0.0, 1.0) * keep * alpha;
}
"#;

const SHOW: &str = r#"
uniform vec2 reach;

vec4 tap(vec2 uv) {
    return texture2D(tex, uv);
}
//_TENT_
//_SHAPE_

void main() {
    gl_FragColor = shaped(tent(v_coords, reach), v_coords * size, 1.0);
}
"#;

// Every level sits side by side in one texture, `level1` and on saying where in pixels, to blend between.
const SHOW_FADING: &str = r#"
uniform vec2 sheet;
uniform float spread;
uniform float levels;
uniform float fade;
uniform vec4 level1;
uniform vec4 level2;
uniform vec4 level3;
uniform vec4 level4;
uniform vec4 level5;
uniform vec4 level6;

vec4 place;

vec4 tap(vec2 uv) {
    vec2 at = clamp(uv * place.zw, vec2(0.5), max(place.zw - 0.5, vec2(0.5)));
    return texture2D(tex, (place.xy + at) / sheet);
}
//_SHAPE_

// A cubic B-spline, as linear sampling shows a level's pixels when stretched this far.
vec4 cubic(vec2 uv) {
    vec2 at = uv * place.zw - 0.5;
    vec2 texel = floor(at);
    vec2 f = at - texel;
    vec2 g = 1.0 - f;
    vec2 w0 = g * g * g / 6.0;
    vec2 w1 = (4.0 - 6.0 * f * f + 3.0 * f * f * f) / 6.0;
    vec2 w3 = f * f * f / 6.0;
    vec2 near = w0 + w1;
    vec2 far = 1.0 - near;
    vec2 a = (texel - 0.5 + w1 / near) / place.zw;
    vec2 b = (texel + 1.5 + w3 / far) / place.zw;
    return (tap(a) * near.x + tap(vec2(b.x, a.y)) * far.x) * near.y
        + (tap(vec2(a.x, b.y)) * near.x + tap(b) * far.x) * far.y;
}

// Spread as far as the tent the other blurs end with.
vec4 level(float n, vec2 uv) {
    if (n < 1.5) place = level1;
    else if (n < 2.5) place = level2;
    else if (n < 3.5) place = level3;
    else if (n < 4.5) place = level4;
    else if (n < 5.5) place = level5;
    else place = level6;
    vec2 h = sqrt(max(spread * spread / 3.0 - 1.0 / 6.0, 0.0)) / place.zw;
    return (cubic(uv - h) + cubic(uv + h) + cubic(uv + vec2(h.x, -h.y)) + cubic(uv - vec2(h.x, -h.y))) * 0.25;
}

void main() {
    vec2 at = v_coords * size;
    float strength = levels * clamp((shape.x + shape.z - at.x) / fade, 0.0, 1.0);
    float low = max(floor(strength), 1.0);
    vec4 color = level(low, v_coords);
    if (strength > low) color = mix(color, level(min(low + 1.0, levels), v_coords), strength - low);
    gl_FragColor = shaped(color, at, min(strength, 1.0));
}
"#;

const MAX_LEVELS: usize = 6;

struct Programs {
    down: GlesTexProgram,
    up: GlesTexProgram,
    show: GlesTexProgram,
    show_fading: GlesTexProgram,
}

fn compile(renderer: &mut GlesRenderer) -> Result<Programs, GlesError> {
    let source = |body: &str| format!("{HEAD}{}", body.replace("//_TENT_", TENT).replace("//_SHAPE_", SHAPE));
    let reach = UniformName::new("reach", UniformType::_2f);
    let shape = || {
        vec![
            UniformName::new("size", UniformType::_2f),
            UniformName::new("shape", UniformType::_4f),
            UniformName::new("radius", UniformType::_1f),
            UniformName::new("saturate", UniformType::_1f),
        ]
    };
    let mut fading = shape();
    fading.extend([
        UniformName::new("sheet", UniformType::_2f),
        UniformName::new("spread", UniformType::_1f),
        UniformName::new("levels", UniformType::_1f),
        UniformName::new("fade", UniformType::_1f),
    ]);
    fading.extend((1..=MAX_LEVELS).map(|n| UniformName::new(format!("level{n}"), UniformType::_4f)));
    let mut plain = shape();
    plain.push(reach.clone());
    let reach = [reach];
    Ok(Programs {
        down: renderer.compile_custom_texture_shader(source(DOWN), &reach)?,
        up: renderer.compile_custom_texture_shader(source(UP), &reach)?,
        show: renderer.compile_custom_texture_shader(source(SHOW), &plain)?,
        show_fading: renderer.compile_custom_texture_shader(source(SHOW_FADING), &fading)?,
    })
}

/// How many times to halve what's behind for a blur of `sigma` pixels, and how far apart to sample it.
fn strength(sigma: f32) -> (usize, f32) {
    let sigma = sigma.max(0.5);
    let levels = ((sigma / 1.2).log2().round() as i32).clamp(1, MAX_LEVELS as i32) as usize;
    (levels, (sigma / ((1u32 << levels) as f32 * 0.8)).clamp(1.0, 4.0))
}

/// Rounds to the pixel GPUI would, so the blur ends exactly where what's drawn over it does.
fn pixel(at: f32, scale: f64) -> i32 {
    let at = at * scale as f32;
    (at.abs() - 0.5).ceil().copysign(at) as i32
}

fn pixels(b: &Backdrop, scale: f64) -> Rectangle<i32, Physical> {
    let (x, y) = (pixel(b.x, scale), pixel(b.y, scale));
    let (right, bottom) = (pixel(b.x + b.w, scale).max(x), pixel(b.y + b.h, scale).max(y));
    Rectangle::new((x, y).into(), (right - x, bottom - y).into())
}

/// Where each level goes in the sheet, the first on the left and the rest stacked beside it, and its size.
fn sheet(levels: &[Size<i32, BufferCoords>]) -> (Vec<Rectangle<i32, BufferCoords>>, Size<i32, BufferCoords>) {
    let mut places = Vec::new();
    let (mut y, mut size) = (0, Size::from((0, 0)));
    for (index, level) in levels.iter().enumerate() {
        let loc = if index == 0 { (0, 0) } else { (levels[0].w, y) };
        if index > 0 {
            y += level.h;
        }
        size = Size::from((size.w.max(loc.0 + level.w), size.h.max(loc.1 + level.h)));
        places.push(Rectangle::new(loc.into(), *level));
    }
    (places, size)
}

/// Everything about one thing behind a blur that changes how it's drawn.
#[derive(PartialEq)]
struct Behind {
    id: Id,
    commit: CommitCounter,
    geometry: Rectangle<i32, Physical>,
    src: Rectangle<f64, BufferCoords>,
    alpha: f32,
    color: Option<Params>,
}

#[derive(PartialEq)]
struct Seen {
    backdrop: Backdrop,
    area: Rectangle<i32, Physical>,
    scale: f64,
    behind: Vec<Behind>,
}

struct Pane {
    id: Id,
    commit: CommitCounter,
    format: Fourcc,
    /// What's behind at full size, then halved again and again.
    levels: Vec<GlesTexture>,
    sheet: Option<GlesTexture>,
    seen: Option<Seen>,
    used: bool,
}

/// What a layer wants blurred: its elements come before index `at`, in front of what's behind it.
pub struct Wanted {
    pub at: usize,
    pub layer: u32,
    pub backdrops: Vec<Backdrop>,
}

#[derive(Default)]
pub struct Blur {
    programs: Option<Result<Programs, ()>>,
    panes: HashMap<(String, u32, usize), Pane>,
}

thread_local! {
    static ORIGIN: Cell<Point<i32, Physical>> = const { Cell::new(Point::new(0, 0)) };
}

/// Where the part of the screen being drawn starts, for shaders that work in screen pixels.
pub fn origin() -> Point<i32, Physical> {
    ORIGIN.with(Cell::get)
}

impl Blur {
    /// Adds each blur right behind its layer. `wanted` is ordered from the front, like `elements`.
    pub fn insert(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &str,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &mut Vec<OutputElement>,
        wanted: &[Wanted],
        colors: &Conversions,
    ) {
        for (key, pane) in &mut self.panes {
            pane.used &= key.0 != output;
        }
        // From the back, so a layer in front also blurs the blur of one behind it.
        for Wanted { at, layer, backdrops } in wanted.iter().rev() {
            for (index, backdrop) in backdrops.iter().enumerate() {
                let key = (output.to_owned(), *layer, index);
                match self.shown(renderer, key, size, scale, &elements[*at..], backdrop, colors) {
                    Ok(Some(shown)) => {
                        let element = smithay::backend::renderer::element::utils::RelocateRenderElement::from_element(
                            crate::render::Element::Backdrop(shown),
                            Point::default(),
                            smithay::backend::renderer::element::utils::Relocate::Relative,
                        );
                        elements.insert(*at, element);
                    }
                    Ok(None) => {}
                    Err(e) => tracing::warn!("blur: {e:?}"),
                }
            }
        }
        self.panes.retain(|_, pane| pane.used);
    }

    fn shown(
        &mut self,
        renderer: &mut GlesRenderer,
        key: (String, u32, usize),
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        below: &[OutputElement],
        backdrop: &Backdrop,
        colors: &Conversions,
    ) -> Result<Option<Shown>, GlesError> {
        let programs = self
            .programs
            .get_or_insert_with(|| compile(renderer).map_err(|e| tracing::warn!("blur shaders: {e:?}")));
        let Ok(programs) = programs else { return Ok(None) };
        let whole = pixels(backdrop, scale.x);
        let Some(area) = whole.intersection(Rectangle::from_size(size)).filter(|a| !a.is_empty()) else {
            return Ok(None);
        };
        if backdrop.blur <= 0.0 {
            return Ok(None);
        }

        let covered = below.iter().position(|e| {
            let loc = e.geometry(scale).loc;
            e.opaque_regions(scale).iter().any(|r| Rectangle::new(r.loc + loc, r.size).contains_rect(area))
        });
        let below = &below[..covered.map_or(below.len(), |last| last + 1)];
        let below: Vec<(&OutputElement, Option<Params>)> = below
            .iter()
            .filter(|e| e.geometry(scale).overlaps(area))
            .map(|e| (e, colors.of(e.id())))
            .collect();
        let seen = Seen {
            backdrop: *backdrop,
            area,
            scale: scale.x,
            behind: below
                .iter()
                .map(|(e, color)| Behind {
                    id: e.id().clone(),
                    commit: e.current_commit(),
                    geometry: e.geometry(scale),
                    src: e.src(),
                    alpha: e.alpha(),
                    color: *color,
                })
                .collect(),
        };

        let (count, spread) = strength(backdrop.blur * scale.x as f32);
        let fading = backdrop.fade_right > 0.0;
        let format = if colors.wide() { Fourcc::Abgr16161616f } else { Fourcc::Abgr8888 };
        let full = Size::<i32, BufferCoords>::from((area.size.w, area.size.h));
        let level_size = |n: usize| Size::<i32, BufferCoords>::from(((full.w >> n).max(1), (full.h >> n).max(1)));

        let pane = self.panes.entry(key).or_insert_with(|| Pane {
            id: Id::new(),
            commit: CommitCounter::default(),
            format,
            levels: Vec::new(),
            sheet: None,
            seen: None,
            used: true,
        });
        pane.used = true;
        if pane.format != format || pane.seen.as_ref() != Some(&seen) {
            pane.seen = None;
            if pane.format != format || pane.levels.first().is_some_and(|t| t.size() != full) {
                pane.levels.clear();
                pane.sheet = None;
                pane.format = format;
            }
            while pane.levels.len() <= count {
                let level = Offscreen::<GlesTexture>::create_buffer(renderer, format, level_size(pane.levels.len()))?;
                pane.levels.push(level);
            }
            capture(renderer, &pane.levels[0], area, &below, scale, colors)?;
            for level in 0..count {
                pass(renderer, &pane.levels[level], &pane.levels[level + 1], &programs.down, spread)?;
            }
            if fading {
                let sizes: Vec<_> = (1..=count).map(level_size).collect();
                let (places, size) = sheet(&sizes);
                let kept = pane.sheet.take().filter(|s| s.size() == size);
                let target = match kept {
                    Some(target) => target,
                    None => Offscreen::<GlesTexture>::create_buffer(renderer, format, size)?,
                };
                lay_out(renderer, &pane.levels[1..=count], &places, &target)?;
                pane.sheet = Some(target);
            } else {
                pane.sheet = None;
                for level in (1..count).rev() {
                    pass(renderer, &pane.levels[level + 1], &pane.levels[level], &programs.up, spread)?;
                }
            }
            pane.commit.increment();
            pane.seen = Some(seen);
        }

        let px = |v: f32| v * scale.x as f32;
        let mut uniforms = vec![
            Uniform::new("size", UniformValue::_2f(area.size.w as f32, area.size.h as f32)),
            Uniform::new(
                "shape",
                UniformValue::_4f(
                    (whole.loc.x - area.loc.x) as f32,
                    (whole.loc.y - area.loc.y) as f32,
                    whole.size.w as f32,
                    whole.size.h as f32,
                ),
            ),
            Uniform::new("radius", UniformValue::_1f(px(backdrop.radius))),
            Uniform::new("saturate", UniformValue::_1f(backdrop.saturate)),
        ];
        let (texture, program) = match &pane.sheet {
            Some(texture) => {
                let sizes: Vec<_> = (1..=count).map(level_size).collect();
                let (places, size) = sheet(&sizes);
                uniforms.extend([
                    Uniform::new("sheet", UniformValue::_2f(size.w as f32, size.h as f32)),
                    Uniform::new("spread", UniformValue::_1f(spread)),
                    Uniform::new("levels", UniformValue::_1f(count as f32)),
                    Uniform::new("fade", UniformValue::_1f(px(backdrop.fade_right))),
                ]);
                uniforms.extend((0..MAX_LEVELS).map(|n| {
                    let p = places[n.min(count - 1)];
                    let place = UniformValue::_4f(p.loc.x as f32, p.loc.y as f32, p.size.w as f32, p.size.h as f32);
                    Uniform::new(format!("level{}", n + 1), place)
                }));
                (texture.clone(), programs.show_fading.clone())
            }
            None => {
                uniforms.push(reach(level_size(1), spread));
                (pane.levels[1].clone(), programs.show.clone())
            }
        };
        Ok(Some(Shown { id: pane.id.clone(), commit: pane.commit, texture, program, area, uniforms }))
    }
}

fn reach(source: Size<i32, BufferCoords>, spread: f32) -> Uniform<'static> {
    Uniform::new("reach", UniformValue::_2f(0.5 / source.w as f32 * spread, 0.5 / source.h as f32 * spread))
}

fn physical(size: Size<i32, BufferCoords>) -> Size<i32, Physical> {
    Size::from((size.w, size.h))
}

/// Draws `area` of the screen as it would be without what's in front of `below`.
fn capture(
    renderer: &mut GlesRenderer,
    target: &GlesTexture,
    area: Rectangle<i32, Physical>,
    below: &[(&OutputElement, Option<Params>)],
    scale: Scale<f64>,
    colors: &Conversions,
) -> Result<(), GlesError> {
    let mut texture = target.clone();
    let mut bound = renderer.bind(&mut texture)?;
    let mut frame = renderer.render(&mut bound, area.size, Transform::Normal)?;
    frame.clear([0.0, 0.0, 0.0, 1.0].into(), &[Rectangle::from_size(area.size)])?;
    ORIGIN.with(|origin| origin.set(area.loc));
    let drawn = below.iter().rev().try_for_each(|(element, color)| {
        let geometry = element.geometry(scale);
        let Some(mut seen) = geometry.intersection(area) else { return Ok(()) };
        seen.loc -= geometry.loc;
        let dst = Rectangle::new(geometry.loc - area.loc, geometry.size);
        match (color, colors.program()) {
            (Some(params), Some(program)) => {
                Colored::new(*element, *params, program.clone()).draw(&mut frame, element.src(), dst, &[seen], &[], None)
            }
            _ => element.draw(&mut frame, element.src(), dst, &[seen], &[], None),
        }
    });
    ORIGIN.with(|origin| origin.set(Point::default()));
    drawn?;
    let _ = frame.finish()?;
    Ok(())
}

fn pass(renderer: &mut GlesRenderer, from: &GlesTexture, to: &GlesTexture, program: &GlesTexProgram, spread: f32) -> Result<(), GlesError> {
    let mut texture = to.clone();
    let whole = Rectangle::from_size(physical(texture.size()));
    let mut bound = renderer.bind(&mut texture)?;
    let mut frame = renderer.render(&mut bound, whole.size, Transform::Normal)?;
    frame.clear([0.0, 0.0, 0.0, 1.0].into(), &[whole])?;
    let src = Rectangle::from_size(from.size().to_f64());
    let uniforms = [reach(from.size(), spread)];
    frame.render_texture_from_to(from, src, whole, &[whole], &[], Transform::Normal, 1.0, Some(program), &uniforms)?;
    let _ = frame.finish()?;
    Ok(())
}

fn lay_out(
    renderer: &mut GlesRenderer,
    levels: &[GlesTexture],
    places: &[Rectangle<i32, BufferCoords>],
    to: &GlesTexture,
) -> Result<(), GlesError> {
    let mut texture = to.clone();
    let whole = Rectangle::from_size(physical(texture.size()));
    let mut bound = renderer.bind(&mut texture)?;
    let mut frame = renderer.render(&mut bound, whole.size, Transform::Normal)?;
    frame.clear([0.0, 0.0, 0.0, 1.0].into(), &[whole])?;
    for (level, place) in levels.iter().zip(places) {
        let src = Rectangle::from_size(level.size().to_f64());
        let dst = Rectangle::new((place.loc.x, place.loc.y).into(), physical(place.size));
        let damage = [Rectangle::from_size(dst.size)];
        frame.render_texture_from_to(level, src, dst, &damage, &[], Transform::Normal, 1.0, None, &[])?;
    }
    let _ = frame.finish()?;
    Ok(())
}

pub struct Shown {
    id: Id,
    commit: CommitCounter,
    texture: GlesTexture,
    program: GlesTexProgram,
    area: Rectangle<i32, Physical>,
    uniforms: Vec<Uniform<'static>>,
}

impl Element for Shown {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        Rectangle::from_size(self.texture.size().to_f64())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }

    fn damage_since(&self, _scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        if commit == Some(self.commit) {
            return DamageSet::default();
        }
        DamageSet::from_slice(&[Rectangle::from_size(self.area.size)])
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for Shown {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        _cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        let (texture, program) = (&self.texture, Some(&self.program));
        frame.render_texture_from_to(texture, src, dst, damage, opaque_regions, Transform::Normal, 1.0, program, &self.uniforms)
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use smithay::backend::{
        egl::{EGLContext, EGLDevice, EGLDisplay},
        renderer::{
            Color32F, ExportMem,
            damage::OutputDamageTracker,
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                utils::{Relocate, RelocateRenderElement},
            },
        },
    };

    use super::*;

    const SIZE: (i32, i32) = (320, 200);

    fn renderer() -> Option<GlesRenderer> {
        let device = EGLDevice::enumerate().ok()?.next()?;
        let display = unsafe { EGLDisplay::new(device) }.ok()?;
        unsafe { GlesRenderer::new(EGLContext::new(&display).ok()?) }.ok()
    }

    /// Black and white stripes, ten pixels wide.
    fn stripes() -> MemoryRenderBuffer {
        let pixel = |i: i32| if i % SIZE.0 / 10 % 2 == 0 { [0, 0, 0, 255] } else { [255; 4] };
        let data: Vec<u8> = (0..SIZE.0 * SIZE.1).flat_map(pixel).collect();
        MemoryRenderBuffer::from_slice(&data, Fourcc::Abgr8888, SIZE, 1, Transform::Normal, None)
    }

    struct Screen {
        renderer: GlesRenderer,
        blur: Blur,
        behind: MemoryRenderBuffer,
        tracker: OutputDamageTracker,
        target: GlesTexture,
        size: Size<i32, Physical>,
        scale: f64,
        drawn: bool,
    }

    impl Screen {
        fn new(behind: MemoryRenderBuffer, size: (i32, i32), scale: f64) -> Option<Self> {
            let mut renderer = renderer()?;
            let target = Offscreen::<GlesTexture>::create_buffer(&mut renderer, Fourcc::Abgr8888, size.into()).unwrap();
            let tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
            Some(Self { renderer, blur: Blur::default(), behind, tracker, target, size: size.into(), scale, drawn: false })
        }

        /// Draws a frame and says whether anything had to be redrawn.
        fn draw(&mut self, backdrops: &[Backdrop]) -> bool {
            let logical = self.size.to_f64().to_logical(self.scale).to_i32_round();
            let (at, renderer) = ((0.0, 0.0), &mut self.renderer);
            let src = Rectangle::from_size((self.size.w as f64, self.size.h as f64).into());
            let picture = MemoryRenderBufferRenderElement::from_buffer(
                renderer, at, &self.behind, None, Some(src), Some(logical), Kind::Unspecified,
            );
            let picture = crate::render::Element::Wallpaper(picture.unwrap());
            let mut elements = vec![RelocateRenderElement::from_element(picture, Point::default(), Relocate::Relative)];
            let wanted = [Wanted { at: 0, layer: 1, backdrops: backdrops.to_vec() }];
            let scale = Scale::from(self.scale);
            self.blur.insert(renderer, "test", self.size, scale, &mut elements, &wanted, &Conversions::none());
            assert_eq!(elements.len(), 1 + backdrops.len());
            let mut texture = self.target.clone();
            let mut bound = renderer.bind(&mut texture).unwrap();
            let age = usize::from(std::mem::replace(&mut self.drawn, true));
            let result = self.tracker.render_output(renderer, &mut bound, age, &elements, Color32F::BLACK).unwrap();
            result.damage.is_some_and(|d| !d.is_empty())
        }

        fn pixels(&mut self) -> Vec<u8> {
            let mut texture = self.target.clone();
            let bound = self.renderer.bind(&mut texture).unwrap();
            let area = Rectangle::from_size((self.size.w, self.size.h).into());
            let mapping = self.renderer.copy_framebuffer(&bound, area, Fourcc::Abgr8888).unwrap();
            self.renderer.map_texture(&mapping).unwrap().to_vec()
        }
    }

    fn card() -> Backdrop {
        Backdrop { x: 50.0, y: 50.0, w: 200.0, h: 100.0, radius: 28.0, blur: 20.0, saturate: 1.0, fade_right: 0.0 }
    }

    #[test]
    fn only_the_rounded_shape_is_blurred() {
        let Some(mut screen) = Screen::new(stripes(), SIZE, 1.0) else { return };
        screen.draw(&[card()]);
        let pixels = screen.pixels();
        let at = |x: i32, y: i32| pixels[((y * SIZE.0 + x) * 4) as usize];
        assert!((100..156).contains(&at(145, 100)) && (100..156).contains(&at(155, 100)));
        for (x, y) in [(55, 20), (55, 52), (245, 52), (55, 147), (245, 147), (305, 100)] {
            assert_eq!(at(x, y), if x / 10 % 2 == 0 { 0 } else { 255 }, "{x},{y}");
        }
    }

    #[test]
    fn a_fade_ends_with_what_is_behind() {
        let Some(mut screen) = Screen::new(stripes(), SIZE, 1.0) else { return };
        screen.draw(&[Backdrop { x: 0.0, radius: 0.0, w: 200.0, fade_right: 100.0, ..card() }]);
        let pixels = screen.pixels();
        let contrast = |x: i32| {
            let at = |x: i32| pixels[((100 * SIZE.0 + x) * 4) as usize] as i32;
            (at(x) - at(x + 10)).abs()
        };
        assert!(contrast(45) < 40 && contrast(45) < contrast(165) && contrast(165) < contrast(185), "{} {} {}", contrast(45), contrast(165), contrast(185));
    }

    #[test]
    fn a_still_screen_is_left_alone() {
        let Some(mut screen) = Screen::new(stripes(), SIZE, 1.0) else { return };
        assert!(screen.draw(&[card()]));
        assert!(!screen.draw(&[card()]));
        assert!(screen.draw(&[Backdrop { blur: 10.0, ..card() }]));
        screen.behind = stripes();
        assert!(screen.draw(&[Backdrop { blur: 10.0, ..card() }]));
        assert!(!screen.draw(&[Backdrop { blur: 10.0, ..card() }]));
    }

    #[test]
    fn strength_grows_evenly() {
        assert_eq!(strength(40.0).0, 5);
        assert_eq!(strength(0.1), (1, 1.0));
        assert_eq!(strength(1000.0), (MAX_LEVELS, 4.0));
        let reach = |sigma: f32| {
            let (levels, spread) = strength(sigma);
            (1 << levels) as f32 * spread
        };
        for sigma in 4..80 {
            assert!(reach(sigma as f32 + 1.0) >= reach(sigma as f32), "{sigma}");
        }
    }

    #[test]
    fn edges_land_on_whole_pixels() {
        let b = Backdrop { x: 10.3, y: 0.5, w: 100.0, h: 53.5, radius: 0.0, blur: 1.0, saturate: 1.0, fade_right: 0.0 };
        assert_eq!(pixels(&b, 1.0), Rectangle::new((10, 0).into(), (100, 54).into()));
        assert_eq!(pixels(&b, 1.5), Rectangle::new((15, 1).into(), (150, 80).into()));
    }

    #[test]
    fn levels_never_overlap_on_the_sheet() {
        let sizes: Vec<Size<i32, BufferCoords>> = (1..=6).map(|n| Size::from(((520 >> n).max(1), (40 >> n).max(1)))).collect();
        let (places, size) = sheet(&sizes);
        for (n, a) in places.iter().enumerate() {
            assert!(Rectangle::from_size(size).contains_rect(*a));
            assert!(places[n + 1..].iter().all(|b| !a.overlaps(*b)));
        }
    }
}
