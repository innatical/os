use smithay::{
    backend::renderer::{
        element::{
            Element, Id, Kind, RenderElement, UnderlyingStorage,
            surface::WaylandSurfaceRenderElement,
            utils::{CropRenderElement, RelocateRenderElement, RescaleRenderElement},
        },
        gles::{
            GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, Uniform, UniformName, UniformType,
            UniformValue, element::PixelShaderElement,
        },
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    utils::{Buffer as BufferCoords, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};

pub const HEADER: i32 = 52;
pub const RADIUS: f32 = 26.0;
const OUTSIDE: i32 = 8;
const SHADOW_Y: i32 = 25;
const SHADOW_BLUR: i32 = 50;
const SHADOW_SPREAD: i32 = -12;
const SHADOW_ALPHA: f32 = 0.4;
const TOP_EDGE: f64 = 6.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Part {
    Content,
    Header,
    Edge(ResizeEdge),
}

pub struct Chrome {
    pub panel: [f32; 4],
    pub border: [f32; 4],
}

pub fn content(frame: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (frame.loc.x, frame.loc.y + HEADER).into(),
        (frame.size.w.max(1), (frame.size.h - HEADER).max(1)).into(),
    )
}

pub fn part(frame: Rectangle<i32, Logical>, max: bool, pos: Point<f64, Logical>) -> Option<Part> {
    let reach = if max { 0 } else { OUTSIDE };
    let outer = Rectangle::new(frame.loc - Point::from((reach, reach)), frame.size + Size::from((reach * 2, reach * 2)));
    if !outer.to_f64().contains(pos) {
        return None;
    }
    let local = pos - frame.loc.to_f64();
    let (w, h) = (frame.size.w as f64, frame.size.h as f64);
    if !max {
        let (left, right) = (local.x < 0.0, local.x >= w);
        let (top, bottom) = (local.y < TOP_EDGE, local.y >= h);
        let edge = match (left, right, top, bottom) {
            (true, _, true, _) => Some(ResizeEdge::TopLeft),
            (_, true, true, _) => Some(ResizeEdge::TopRight),
            (true, _, _, true) => Some(ResizeEdge::BottomLeft),
            (_, true, _, true) => Some(ResizeEdge::BottomRight),
            (true, ..) => Some(ResizeEdge::Left),
            (_, true, ..) => Some(ResizeEdge::Right),
            (_, _, true, _) => Some(ResizeEdge::Top),
            (.., true) => Some(ResizeEdge::Bottom),
            _ => None,
        };
        if let Some(edge) = edge {
            return Some(Part::Edge(edge));
        }
    }
    Some(if local.y < HEADER as f64 { Part::Header } else { Part::Content })
}

const PREAMBLE: &str = r#"
precision highp float;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
uniform float alpha;
uniform vec2 size;
varying vec2 v_coords;
uniform vec4 fill;
uniform vec4 stroke;
uniform float radius;
uniform float width;
float rounded(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
"#;

const PANEL: &str = r#"
void main() {
    vec2 p = v_coords * size - size * 0.5;
    float d = rounded(p, size * 0.5, radius);
    float inside = clamp(0.5 - d, 0.0, 1.0);
    float band = clamp(d + width + 0.5, 0.0, 1.0);
    vec3 rgb = mix(fill.rgb, stroke.rgb, stroke.a * band);
    gl_FragColor = vec4(rgb, 1.0) * inside * alpha;
}
"#;

const OUTLINE: &str = r#"
void main() {
    vec2 p = v_coords * size - size * 0.5;
    float d = rounded(p, size * 0.5, radius);
    float a = stroke.a * clamp(0.5 - d, 0.0, 1.0) * clamp(d + width + 0.5, 0.0, 1.0);
    gl_FragColor = vec4(stroke.rgb * a, a) * alpha;
}
"#;

const SHADOW: &str = r#"
void main() {
    vec2 p = v_coords * size - size * 0.5;
    float d = rounded(p, size * 0.5 - width, radius);
    float a = stroke.a * (1.0 - smoothstep(-width * 0.5, width * 0.5, d));
    gl_FragColor = vec4(stroke.rgb * a, a) * alpha;
}
"#;

// Rounds the bottom corners of an app's pixels; clip is in screen pixels with the origin at the top left.
const CLIP: &str = r#"#version 100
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
uniform vec4 clip;
uniform float radius;
uniform float height;
uniform float flip;
uniform float fade;
//_COLOR_

void main() {
    vec4 color = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif
    color = cm(color);
    float y = flip > 0.5 ? height - gl_FragCoord.y : gl_FragCoord.y;
    vec2 p = vec2(gl_FragCoord.x, y) - clip.xy;
    float keep = (p.x < 0.0 || p.y < 0.0 || p.x > clip.z || p.y > clip.w) ? 0.0 : 1.0;
    if (p.y > clip.w - radius) {
        float cx = clamp(p.x, radius, clip.z - radius);
        if (cx != p.x) {
            keep = clamp(radius + 0.5 - length(p - vec2(cx, clip.w - radius)), 0.0, 1.0);
        }
    }
    gl_FragColor = color * alpha * keep * fade;
}
"#;

// Draws an app's pixels more transparent, for a window fading away after it's gone.
const FADE: &str = r#"#version 100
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
uniform float fade;
//_COLOR_

void main() {
    vec4 color = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif
    color = cm(color);
    gl_FragColor = color * alpha * fade;
}
"#;

#[derive(Clone)]
pub struct Shaders {
    panel: GlesPixelProgram,
    outline: GlesPixelProgram,
    shadow: GlesPixelProgram,
    clip: GlesTexProgram,
    fade: GlesTexProgram,
    pub color: GlesTexProgram,
}

impl Shaders {
    pub fn compile(renderer: &mut GlesRenderer) -> Result<Self, String> {
        let uniforms = [
            UniformName::new("fill", UniformType::_4f),
            UniformName::new("stroke", UniformType::_4f),
            UniformName::new("radius", UniformType::_1f),
            UniformName::new("width", UniformType::_1f),
        ];
        let compile = |renderer: &mut GlesRenderer, body: &str| {
            renderer
                .compile_custom_pixel_shader(format!("{PREAMBLE}{body}"), &uniforms)
                .map_err(|e| format!("frame shader: {e:?}"))
        };
        let mut clip_uniforms = vec![
            UniformName::new("clip", UniformType::_4f),
            UniformName::new("radius", UniformType::_1f),
            UniformName::new("height", UniformType::_1f),
            UniformName::new("flip", UniformType::_1f),
            UniformName::new("fade", UniformType::_1f),
        ];
        clip_uniforms.extend(crate::hdr::names());
        let clip = renderer
            .compile_custom_texture_shader(crate::hdr::shader(CLIP), &clip_uniforms)
            .map_err(|e| format!("clip shader: {e:?}"))?;
        let mut fade_uniforms = vec![UniformName::new("fade", UniformType::_1f)];
        fade_uniforms.extend(crate::hdr::names());
        let fade = renderer
            .compile_custom_texture_shader(crate::hdr::shader(FADE), &fade_uniforms)
            .map_err(|e| format!("fade shader: {e:?}"))?;
        let color = crate::hdr::compile(renderer).map_err(|e| format!("color shader: {e:?}"))?;
        Ok(Self { panel: compile(renderer, PANEL)?, outline: compile(renderer, OUTLINE)?, shadow: compile(renderer, SHADOW)?, clip, fade, color })
    }

    pub fn rounded(
        &self,
        inner: CropRenderElement<Moved>,
        clip: Rectangle<i32, Physical>,
        radius: f32,
        height: i32,
    ) -> Rounded {
        Rounded { inner, program: self.clip.clone(), clip, radius, height }
    }
}

/// A window's last frame, kept after the window is gone so it can fade away: drawn scaled by
/// `grow` about `center`, and `fade` times as opaque.
pub struct Ghost {
    inner: std::rc::Rc<WaylandSurfaceRenderElement<GlesRenderer>>,
    program: GlesTexProgram,
    center: Point<f64, Physical>,
    grow: f64,
    fade: f32,
    /// For windows framed with our title bar: where it's rounded and clipped, in screen pixels
    /// from the top left, with the corner radius and the screen's height.
    clip: Option<(Rectangle<i32, Physical>, f32, i32)>,
}

impl Shaders {
    pub fn ghost(
        &self,
        inner: std::rc::Rc<WaylandSurfaceRenderElement<GlesRenderer>>,
        center: Point<f64, Physical>,
        grow: f64,
        fade: f32,
        clip: Option<(Rectangle<i32, Physical>, f32, i32)>,
    ) -> Ghost {
        let program = if clip.is_some() { self.clip.clone() } else { self.fade.clone() };
        Ghost { inner, program, center, grow, fade, clip }
    }
}

impl Ghost {
    fn scaled(&self, r: Rectangle<i32, Physical>) -> Rectangle<i32, Physical> {
        let loc = self.center + (r.loc.to_f64() - self.center).upscale(self.grow);
        Rectangle::new(loc.to_i32_round(), r.size.to_f64().upscale(self.grow).to_i32_round())
    }
}

impl Element for Ghost {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.inner.src()
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.scaled(self.inner.geometry(scale))
    }

    fn damage_since(&self, scale: Scale<f64>, _commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha() * self.fade
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl RenderElement<GlesRenderer> for Ghost {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        let uniforms = match self.clip {
            Some((c, radius, height)) => {
                let flip = if smithay::backend::renderer::Frame::transformation(frame) == Transform::Flipped180 { 1.0 } else { 0.0 };
                vec![
                    Uniform::new("clip", UniformValue::_4f(c.loc.x as f32, c.loc.y as f32, c.size.w as f32, c.size.h as f32)),
                    Uniform::new("radius", UniformValue::_1f(radius)),
                    Uniform::new("height", UniformValue::_1f(height as f32)),
                    Uniform::new("flip", UniformValue::_1f(flip)),
                    Uniform::new("fade", UniformValue::_1f(self.fade)),
                ]
            }
            None => vec![Uniform::new("fade", UniformValue::_1f(self.fade))],
        };
        let mut uniforms = uniforms;
        uniforms.extend(crate::hdr::uniforms(crate::hdr::active()));
        frame.override_default_tex_program(self.program.clone(), uniforms);
        let result = RenderElement::<GlesRenderer>::draw(&*self.inner, frame, src, dst, damage, opaque_regions, cache);
        frame.clear_tex_program_override();
        result
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// A surface drawn scaled about a point and shifted, as windows are while they open, minimize
/// and come back. A surface's own size always follows the screen's scale, so it can't be
/// scaled any other way.
pub type Moved = RelocateRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>;

pub struct Rounded {
    inner: CropRenderElement<Moved>,
    program: GlesTexProgram,
    clip: Rectangle<i32, Physical>,
    radius: f32,
    height: i32,
}

impl Element for Rounded {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.inner.src()
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn damage_since(&self, scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl RenderElement<GlesRenderer> for Rounded {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        let flip = if smithay::backend::renderer::Frame::transformation(frame) == Transform::Flipped180 { 1.0 } else { 0.0 };
        let c = self.clip;
        let mut uniforms = vec![
            Uniform::new("clip", UniformValue::_4f(c.loc.x as f32, c.loc.y as f32, c.size.w as f32, c.size.h as f32)),
            Uniform::new("radius", UniformValue::_1f(self.radius)),
            Uniform::new("height", UniformValue::_1f(self.height as f32)),
            Uniform::new("flip", UniformValue::_1f(flip)),
            Uniform::new("fade", UniformValue::_1f(1.0)),
        ];
        uniforms.extend(crate::hdr::uniforms(crate::hdr::active()));
        frame.override_default_tex_program(self.program.clone(), uniforms);
        let result = RenderElement::<GlesRenderer>::draw(&self.inner, frame, src, dst, damage, opaque_regions, cache);
        frame.clear_tex_program_override();
        result
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

#[derive(Default)]
pub struct Painted {
    key: Option<(Rectangle<i32, Logical>, bool, u32, [u32; 8])>,
    panel: Option<PixelShaderElement>,
    shadow: Option<PixelShaderElement>,
}

pub struct Pieces {
    pub panel: PixelShaderElement,
    pub shadow: Option<PixelShaderElement>,
}

impl Painted {
    pub fn elements(
        &mut self,
        shaders: &Shaders,
        chrome: &Chrome,
        frame: Rectangle<i32, Logical>,
        max: bool,
        scale: f64,
    ) -> Pieces {
        let colors: Vec<u32> = chrome.panel.iter().chain(&chrome.border).map(|c| c.to_bits()).collect();
        let key = (frame, max, scale.to_bits() as u32, colors.try_into().unwrap_or_default());
        if self.key != Some(key) || self.panel.is_none() {
            self.key = Some(key);
            let (radius, width) = if max { (0.0, 0.0) } else { (RADIUS, 1.0) };
            let uniforms = vec![
                Uniform::new("fill", UniformValue::_4f(chrome.panel[0], chrome.panel[1], chrome.panel[2], 1.0)),
                Uniform::new("stroke", UniformValue::_4f(chrome.border[0], chrome.border[1], chrome.border[2], chrome.border[3])),
                Uniform::new("radius", UniformValue::_1f(radius)),
                Uniform::new("width", UniformValue::_1f(width)),
            ];
            self.panel = Some(PixelShaderElement::new(shaders.panel.clone(), frame, None, 1.0, uniforms, Kind::Unspecified));
            self.shadow = (!max).then(|| shadow(shaders, frame));
        }
        Pieces { panel: self.panel.clone().unwrap(), shadow: self.shadow.clone() }
    }
}

pub fn shadow(shaders: &Shaders, frame: Rectangle<i32, Logical>) -> PixelShaderElement {
    faded_shadow(shaders, frame, 1.0)
}

/// The panel and shadow for a frame that's animating, made fresh at `alpha` rather than cached.
pub fn faded(shaders: &Shaders, chrome: &Chrome, frame: Rectangle<i32, Logical>, max: bool, alpha: f32) -> Pieces {
    let (radius, width) = if max { (0.0, 0.0) } else { (RADIUS, 1.0) };
    let uniforms = vec![
        Uniform::new("fill", UniformValue::_4f(chrome.panel[0], chrome.panel[1], chrome.panel[2], 1.0)),
        Uniform::new("stroke", UniformValue::_4f(chrome.border[0], chrome.border[1], chrome.border[2], chrome.border[3])),
        Uniform::new("radius", UniformValue::_1f(radius)),
        Uniform::new("width", UniformValue::_1f(width)),
    ];
    Pieces {
        panel: PixelShaderElement::new(shaders.panel.clone(), frame, None, alpha, uniforms, Kind::Unspecified),
        shadow: (!max).then(|| faded_shadow(shaders, frame, alpha)),
    }
}

pub fn faded_shadow(shaders: &Shaders, frame: Rectangle<i32, Logical>, alpha: f32) -> PixelShaderElement {
    let grow = SHADOW_BLUR + SHADOW_SPREAD;
    let area = Rectangle::new(frame.loc + Point::from((-grow, SHADOW_Y - grow)), frame.size + Size::from((grow * 2, grow * 2)));
    let uniforms = vec![
        Uniform::new("fill", UniformValue::_4f(0.0, 0.0, 0.0, 0.0)),
        Uniform::new("stroke", UniformValue::_4f(0.0, 0.0, 0.0, SHADOW_ALPHA)),
        Uniform::new("radius", UniformValue::_1f((RADIUS + SHADOW_SPREAD as f32).max(0.0))),
        Uniform::new("width", UniformValue::_1f(SHADOW_BLUR as f32)),
    ];
    PixelShaderElement::new(shaders.shadow.clone(), area, None, alpha, uniforms, Kind::Unspecified)
}

pub fn outline(shaders: &Shaders, area: Rectangle<i32, Logical>, color: [f32; 4], alpha: f32) -> PixelShaderElement {
    let [r, g, b, a] = color;
    let uniforms = vec![
        Uniform::new("fill", UniformValue::_4f(r, g, b, 0.0)),
        Uniform::new("stroke", UniformValue::_4f(r, g, b, a)),
        Uniform::new("radius", UniformValue::_1f(0.0)),
        Uniform::new("width", UniformValue::_1f(8.0)),
    ];
    PixelShaderElement::new(shaders.outline.clone(), area, None, alpha, uniforms, Kind::Unspecified)
}

pub fn preview(shaders: &Shaders, chrome: &Chrome, area: Rectangle<i32, Logical>) -> PixelShaderElement {
    let [r, g, b, _] = chrome.border;
    let uniforms = vec![
        Uniform::new("fill", UniformValue::_4f(r, g, b, 1.0)),
        Uniform::new("stroke", UniformValue::_4f(r, g, b, 1.0)),
        Uniform::new("radius", UniformValue::_1f(RADIUS)),
        Uniform::new("width", UniformValue::_1f(1.0)),
    ];
    PixelShaderElement::new(shaders.panel.clone(), area, None, 0.12, uniforms, Kind::Unspecified)
}
