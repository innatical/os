use std::{cell::Cell, collections::HashMap};

use smithay::{
    backend::renderer::{
        element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
        gles::{GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType, UniformValue},
        utils::{CommitCounter, DamageSet, OpaqueRegions},
        Texture,
    },
    output::Output,
    reexports::wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    utils::{Buffer as BufferCoords, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::{
        color::management::{
            Chromaticities, ColorManagementHandler, ColorManagementState, ColorManagementSurfaceCachedState, Feature,
            ImageDescription, Primaries, PrimariesOption, RenderIntent, TransferFunction, get_surface_description, send_image_description_info,
        },
        compositor::with_surface_tree_downward,
    },
};
use smithay::reexports::wayland_protocols::wp::color_management::v1::server::wp_image_description_info_v1::WpImageDescriptionInfoV1;

use crate::state::State;

/// How content is converted while drawn. Every texture shader that draws app pixels mixes in
/// [`GLSL`] and takes these as uniforms; [`Params::NONE`] leaves the pixels alone.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Params {
    /// 0 none, 1 PQ in, 2 linear in, 3 our SDR encoding out to PQ.
    mode: f32,
    /// Whether the gamut is converted between BT.2020 and BT.709.
    wide: bool,
    /// The content's reference white, in nits.
    refer: f32,
    /// Nits per 1.0 of linear content.
    scale: f32,
    /// How far above reference white the screen goes, where 1.0 is SDR.
    head: f32,
    /// Display-referred content is clipped rather than eased into the screen's range.
    hard: bool,
    /// The screen's reference white and peak, in nits, for encoding to PQ.
    white: f32,
    peak: f32,
}

impl Params {
    pub const NONE: Self = Self {
        mode: 0.0,
        wide: false,
        refer: 203.0,
        scale: 80.0,
        head: 1.0,
        hard: false,
        white: 203.0,
        peak: 1000.0,
    };
}

pub const GLSL: &str = r#"
uniform float cm_mode;
uniform float cm_wide;
uniform float cm_ref;
uniform float cm_scale;
uniform float cm_head;
uniform float cm_hard;
uniform float cm_white;
uniform float cm_peak;

const float PQ_M1 = 0.1593017578125;
const float PQ_M2 = 78.84375;
const float PQ_C1 = 0.8359375;
const float PQ_C2 = 18.8515625;
const float PQ_C3 = 18.6875;
const mat3 BT2020_TO_709 = mat3(1.6605, -0.1246, -0.0182, -0.5876, 1.1329, -0.1006, -0.0728, -0.0083, 1.1187);
const mat3 BT709_TO_2020 = mat3(0.6274, 0.0691, 0.0164, 0.3293, 0.9195, 0.0880, 0.0433, 0.0113, 0.8956);

vec3 cm_srgb_decode(vec3 c) {
    vec3 a = abs(c);
    return sign(c) * mix(a / 12.92, pow((a + 0.055) / 1.055, vec3(2.4)), step(0.04045, a));
}

vec3 cm_srgb_encode(vec3 c) {
    vec3 a = abs(c);
    return sign(c) * mix(a * 12.92, 1.055 * pow(a, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, a));
}

vec3 cm_pq_decode(vec3 e) {
    vec3 p = pow(clamp(e, 0.0, 1.0), vec3(1.0 / PQ_M2));
    return pow(max(p - PQ_C1, 0.0) / (PQ_C2 - PQ_C3 * p), vec3(1.0 / PQ_M1));
}

vec3 cm_pq_encode(vec3 l) {
    vec3 p = pow(clamp(l, 0.0, 1.0), vec3(PQ_M1));
    return pow((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p), vec3(PQ_M2));
}

vec3 cm_fit(vec3 r) {
    if (cm_head <= 1.0) r = max(r, 0.0);
    float m = max(max(r.r, r.g), r.b);
    if (cm_hard > 0.5) return m > cm_head ? r * (cm_head / m) : r;
    float knee = 0.75 * cm_head;
    if (m <= knee) return r;
    float over = m - knee;
    float room = cm_head - knee;
    return r * ((knee + room * over / (over + room)) / m);
}

vec4 cm(vec4 color) {
    if (cm_mode < 0.5) return color;
    float a = color.a;
    vec3 c = a > 0.0 ? color.rgb / a : vec3(0.0);
    if (cm_mode < 2.5) {
        vec3 nits = cm_mode < 1.5 ? cm_pq_decode(c) * 10000.0 : c * cm_scale;
        vec3 r = nits / cm_ref;
        if (cm_wide > 0.5) r = BT2020_TO_709 * r;
        c = cm_srgb_encode(cm_fit(r));
    } else {
        vec3 r = BT709_TO_2020 * cm_srgb_decode(c);
        c = cm_pq_encode(clamp(r * cm_white, 0.0, cm_peak) / 10000.0);
    }
    return vec4(c * a, a);
}
"#;

const PLAIN: &str = r#"#version 100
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
//_COLOR_

void main() {
    vec4 color = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif
    gl_FragColor = cm(color) * alpha;
}
"#;

/// Puts the color conversion into a texture shader at its `//_COLOR_` line.
pub fn shader(source: &str) -> String {
    source.replace("//_COLOR_", GLSL)
}

pub fn names() -> Vec<UniformName<'static>> {
    [
        "cm_mode", "cm_wide", "cm_ref", "cm_scale", "cm_head", "cm_hard", "cm_white", "cm_peak",
    ]
    .into_iter()
    .map(|name| UniformName::new(name, UniformType::_1f))
    .collect()
}

pub fn uniforms(p: Params) -> Vec<Uniform<'static>> {
    let flag = |on: bool| if on { 1.0 } else { 0.0 };
    [
        ("cm_mode", p.mode),
        ("cm_wide", flag(p.wide)),
        ("cm_ref", p.refer),
        ("cm_scale", p.scale),
        ("cm_head", p.head),
        ("cm_hard", flag(p.hard)),
        ("cm_white", p.white),
        ("cm_peak", p.peak),
    ]
    .into_iter()
    .map(|(name, value)| Uniform::new(name, UniformValue::_1f(value)))
    .collect()
}

thread_local! {
    static ACTIVE: Cell<Params> = const { Cell::new(Params::NONE) };
}

/// The conversion for whatever is being drawn now, for elements that swap in their own shader.
pub fn active() -> Params {
    ACTIVE.with(Cell::get)
}

/// How a screen shows color.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Screen {
    Sdr,
    /// PQ over BT.2020, with SDR white and the screen's peak and black in nits.
    Hdr {
        white: f32,
        peak: f32,
        min: f32,
    },
}

impl Screen {
    fn head(self) -> f32 {
        match self {
            Screen::Sdr => 1.0,
            Screen::Hdr { white, peak, .. } => (peak / white).max(1.0),
        }
    }

    /// How an app's pixels in `description` are brought into our SDR encoding for this screen.
    pub fn decode(self, description: &ImageDescription) -> Option<Params> {
        let (_, _, refer) = description.luminances_or_default();
        let (mode, scale) = match description.transfer {
            TransferFunction::St2084Pq => (1.0, 1.0),
            TransferFunction::ExtLinear if description.windows_scrgb => (2.0, 80.0),
            TransferFunction::ExtLinear => (2.0, refer as f32),
            _ => return None,
        };
        let wide = description.primaries.named == Some(Primaries::Bt2020);
        let hard = description.windows_scrgb || description.windows_bt2100;
        Some(Params {
            mode,
            wide,
            refer: refer.max(1) as f32,
            scale,
            head: self.head(),
            hard,
            ..Params::NONE
        })
    }

    /// How our SDR encoding is turned into the screen's PQ signal.
    pub fn encode(self) -> Option<Params> {
        match self {
            Screen::Sdr => None,
            Screen::Hdr { white, peak, .. } => Some(Params {
                mode: 3.0,
                white,
                peak,
                ..Params::NONE
            }),
        }
    }

    /// What apps are told about this screen.
    pub fn description(self) -> ImageDescription {
        match self {
            Screen::Sdr => ImageDescription::SRGB,
            Screen::Hdr { white, peak, min } => ImageDescription {
                transfer: TransferFunction::St2084Pq,
                primaries: PrimariesOption {
                    named: Some(Primaries::Bt2020),
                    values: None,
                },
                max_cll: None,
                max_fall: None,
                mastering_luminance: Some(((min * 10_000.0) as u32, peak as u32)),
                mastering_primaries: Some(Chromaticities::from_named(Primaries::Bt2020)),
                luminances: Some(((min * 10_000.0) as u32, peak as u32, white as u32)),
                windows_scrgb: false,
                windows_bt2100: false,
            },
        }
    }

    /// Whether an app in `description` can go straight to this screen untouched.
    pub fn matches(self, description: &ImageDescription) -> bool {
        matches!(self, Screen::Hdr { .. })
            && description.transfer == TransferFunction::St2084Pq
            && description.primaries.named == Some(Primaries::Bt2020)
    }
}

pub struct Color {
    state: ColorManagementState,
    /// How each screen shows color, by output name.
    pub screens: HashMap<String, Screen>,
}

impl Color {
    pub fn new(display: &DisplayHandle) -> Self {
        let state = ColorManagementState::new::<State, _>(
            display,
            [
                TransferFunction::Srgb,
                TransferFunction::Gamma22,
                TransferFunction::St2084Pq,
                TransferFunction::ExtLinear,
            ],
            [Primaries::Srgb, Primaries::Bt2020],
            [
                Feature::Parametric,
                Feature::SetPrimaries,
                Feature::SetLuminances,
                Feature::SetMasteringDisplayPrimaries,
                Feature::ExtendedTargetVolume,
                Feature::WindowsScrgb,
                Feature::WindowsBt2100,
            ],
            [RenderIntent::Perceptual],
            |_| true,
        );
        Self {
            state,
            screens: HashMap::new(),
        }
    }

    pub fn screen(&self, output: &Output) -> Screen {
        self.screens
            .get(&output.name())
            .copied()
            .unwrap_or(Screen::Sdr)
    }
}

/// How everything on a screen is converted for it.
pub struct Conversions {
    screen: Screen,
    /// Set when a game's PQ signal goes straight through, so everything else is encoded to match it.
    encode: Option<Params>,
    descriptions: HashMap<Id, ImageDescription>,
    program: Option<GlesTexProgram>,
}

impl Conversions {
    #[cfg(test)]
    pub fn none() -> Self {
        Self { screen: Screen::Sdr, encode: None, descriptions: HashMap::new(), program: None }
    }

    pub fn of(&self, id: &Id) -> Option<Params> {
        let description = self.descriptions.get(id);
        match self.encode {
            Some(_) if description.is_some_and(|d| self.screen.matches(d)) => None,
            Some(encode) => Some(encode),
            None => description.and_then(|d| self.screen.decode(d)),
        }
    }

    pub fn program(&self) -> Option<&GlesTexProgram> {
        self.program.as_ref()
    }

    /// Whether colors can go past what 8 bits hold.
    pub fn wide(&self) -> bool {
        matches!(self.screen, Screen::Hdr { .. })
    }
}

impl State {
    pub fn conversions(&self, output: &Output, through: bool) -> Conversions {
        let screen = self.color.screen(output);
        Conversions {
            screen,
            encode: screen.encode().filter(|_| through),
            descriptions: self.descriptions(),
            program: self.shaders.as_ref().map(|s| s.color.clone()),
        }
    }

    /// The color space of every app surface that set one, by render element id.
    pub fn descriptions(&self) -> HashMap<Id, ImageDescription> {
        let mut found = HashMap::new();
        let mut visit = |surface: &WlSurface| {
            with_surface_tree_downward(
                surface,
                (),
                |_, _, _| smithay::wayland::compositor::TraversalAction::DoChildren(()),
                |surface, states, _| {
                    let cached = states
                        .cached_state
                        .get::<ColorManagementSurfaceCachedState>()
                        .current()
                        .description;
                    if let Some(description) = cached {
                        found.insert(Id::from_wayland_resource(surface), description);
                    }
                },
                |_, _, _| true,
            );
        };
        for native in &self.natives {
            if let Some(toplevel) = native.window.toplevel() {
                visit(toplevel.wl_surface());
            }
        }
        for layer in &self.layers {
            if let Some(toplevel) = layer.window.toplevel() {
                visit(toplevel.wl_surface());
            }
        }
        found
    }

    pub fn hdr_on(&self) -> bool {
        self.outputs
            .iter()
            .any(|output| matches!(self.color.screen(output), Screen::Hdr { .. }))
    }

    /// Changes how a screen shows color, and tells apps on it.
    pub fn set_screen_color(&mut self, output: &Output, screen: Screen) {
        if self.color.screen(output) == screen {
            return;
        }
        self.color.screens.insert(output.name(), screen);
        self.color.state.output_description_changed(output);
        let description = screen.description();
        let surfaces: Vec<WlSurface> = self
            .natives
            .iter()
            .filter(|n| self.screen(n.screen).is_some_and(|(.., o)| o == output))
            .filter_map(|n| n.window.toplevel().map(|t| t.wl_surface().clone()))
            .collect();
        for surface in surfaces {
            self.color.state.preferred_changed(&surface, description);
        }
        self.dirty = true;
    }

    fn surface_screen(&self, surface: &WlSurface) -> Screen {
        let root = crate::pointer::root(surface);
        let output = self
            .natives
            .iter()
            .find(|n| n.window.toplevel().is_some_and(|t| *t.wl_surface() == root))
            .and_then(|n| self.screen(n.screen).map(|(.., o)| o))
            .or(self.outputs.first());
        output.map_or(Screen::Sdr, |o| self.color.screen(o))
    }

    /// Whether the window covering this screen draws in the screen's own PQ signal.
    pub fn passes_through(&self, output: &Output) -> bool {
        let screen = self.color.screen(output);
        let Some(id) = self.cover(output) else {
            return false;
        };
        if self.reveal {
            return false;
        }
        let Some(surface) = self
            .native(id)
            .and_then(|n| n.window.toplevel().map(|t| t.wl_surface().clone()))
        else {
            return false;
        };
        get_surface_description(&surface)
            .0
            .is_some_and(|d| screen.matches(&d))
    }
}

impl ColorManagementHandler for State {
    fn color_management_state(&mut self) -> &mut ColorManagementState {
        &mut self.color.state
    }

    fn image_description_changed(&mut self, _surface: &WlSurface) {
        self.dirty = true;
    }

    fn description_for_output(&mut self, output: &Output) -> ImageDescription {
        self.color.screen(output).description()
    }

    fn preferred_description_for_surface(&mut self, surface: &WlSurface) -> ImageDescription {
        self.surface_screen(surface).description()
    }

    fn schedule_image_description_info(
        &mut self,
        info: WpImageDescriptionInfoV1,
        description: ImageDescription,
    ) {
        self.handle
            .insert_idle(move |_| send_image_description_info(&info, &description));
    }
}

/// An app's pixels drawn through a color conversion.
pub struct Colored<E> {
    inner: E,
    params: Params,
    program: GlesTexProgram,
}

impl<E> Colored<E> {
    pub fn new(inner: E, params: Params, program: GlesTexProgram) -> Self {
        Self {
            inner,
            params,
            program,
        }
    }
}

impl<E: Element> Element for Colored<E> {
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

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.inner.opaque_regions(scale)
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<E: RenderElement<GlesRenderer>> RenderElement<GlesRenderer> for Colored<E> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        ACTIVE.with(|active| active.set(self.params));
        frame.override_default_tex_program(self.program.clone(), uniforms(self.params));
        let result = self
            .inner
            .draw(frame, src, dst, damage, opaque_regions, cache);
        frame.clear_tex_program_override();
        ACTIVE.with(|active| active.set(Params::NONE));
        result
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

pub fn compile(renderer: &mut GlesRenderer) -> Result<GlesTexProgram, GlesError> {
    renderer.compile_custom_texture_shader(shader(PLAIN), &names())
}

/// A screen's frame, composited in our SDR encoding, sent out as its PQ signal.
pub struct Composite {
    pub id: Id,
    pub commit: CommitCounter,
    pub texture: GlesTexture,
    pub damage: Vec<Rectangle<i32, Physical>>,
    pub program: GlesTexProgram,
    pub params: Params,
}

impl Composite {
    fn size(&self) -> Size<i32, Physical> {
        let size = self.texture.size();
        (size.w, size.h).into()
    }
}

impl Element for Composite {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        let size = self.texture.size();
        Rectangle::from_size((size.w as f64, size.h as f64).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        Rectangle::from_size(self.size())
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        match self.commit.distance(commit) {
            Some(0) => DamageSet::default(),
            Some(1) => DamageSet::from_slice(&self.damage),
            _ => DamageSet::from_slice(&[self.geometry(scale)]),
        }
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::from_slice(&[self.geometry(scale)])
    }
}

impl RenderElement<GlesRenderer> for Composite {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        _cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        frame.render_texture_from_to(
            &self.texture,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            1.0,
            Some(&self.program),
            &uniforms(self.params),
        )
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_games_pass_straight_through() {
        let hdr = Screen::Hdr {
            white: 203.0,
            peak: 800.0,
            min: 0.05,
        };
        assert!(hdr.matches(&ImageDescription::WINDOWS_BT2100));
        assert!(!Screen::Sdr.matches(&ImageDescription::WINDOWS_BT2100));
        assert!(!hdr.matches(&ImageDescription::WINDOWS_SCRGB));
        assert!(hdr.decode(&ImageDescription::SRGB).is_none());
    }

    #[test]
    fn apps_are_told_the_screen_is_brighter_than_white() {
        let description = Screen::Hdr {
            white: 203.0,
            peak: 800.0,
            min: 0.05,
        }
        .description();
        let (_, max, white) = description.luminances.unwrap();
        assert!(max > white);
        assert_eq!(Screen::Sdr.description(), ImageDescription::SRGB);
    }

    #[test]
    fn scrgb_is_clipped_not_eased() {
        let params = Screen::Hdr {
            white: 203.0,
            peak: 1015.0,
            min: 0.05,
        }
        .decode(&ImageDescription::WINDOWS_SCRGB)
        .unwrap();
        assert!(params.hard);
        assert_eq!(params.scale, 80.0);
        assert!((params.head - 5.0).abs() < 1e-3);
    }
}
