use std::collections::HashMap;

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

use crate::render::OutputElement;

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
uniform vec2 halfpixel;

void main() {
    vec2 uv = v_coords;
    vec4 sum = texture2D(tex, uv) * 4.0;
    sum += texture2D(tex, uv - halfpixel);
    sum += texture2D(tex, uv + halfpixel);
    sum += texture2D(tex, uv + vec2(halfpixel.x, -halfpixel.y));
    sum += texture2D(tex, uv - vec2(halfpixel.x, -halfpixel.y));
    gl_FragColor = sum / 8.0;
}
"#;

const UP: &str = r#"
uniform vec2 halfpixel;

void main() {
    vec2 uv = v_coords;
    vec2 h = halfpixel;
    vec4 sum = texture2D(tex, uv + vec2(-h.x * 2.0, 0.0));
    sum += texture2D(tex, uv + vec2(-h.x, h.y)) * 2.0;
    sum += texture2D(tex, uv + vec2(0.0, h.y * 2.0));
    sum += texture2D(tex, uv + vec2(h.x, h.y)) * 2.0;
    sum += texture2D(tex, uv + vec2(h.x * 2.0, 0.0));
    sum += texture2D(tex, uv + vec2(h.x, -h.y)) * 2.0;
    sum += texture2D(tex, uv + vec2(0.0, -h.y * 2.0));
    sum += texture2D(tex, uv + vec2(-h.x, -h.y)) * 2.0;
    gl_FragColor = sum / 12.0;
}
"#;

const SHOW: &str = r#"
uniform float saturate;
uniform vec2 edge;

void main() {
    vec4 color = texture2D(tex, v_coords);
    float grey = dot(color.rgb, vec3(0.2126, 0.7152, 0.0722));
    color.rgb = mix(vec3(grey), color.rgb, saturate);
    float keep = edge.y > 0.0 ? clamp((edge.x - v_coords.x) / edge.y, 0.0, 1.0) : 1.0;
    keep = keep * keep * (3.0 - 2.0 * keep);
    gl_FragColor = vec4(color.rgb, 1.0) * alpha * keep;
}
"#;

struct Programs {
    down: GlesTexProgram,
    up: GlesTexProgram,
    show: GlesTexProgram,
}

struct Targets {
    size: Size<i32, Physical>,
    levels: Vec<GlesTexture>,
    id: Id,
    commit: CommitCounter,
}

#[derive(Default)]
pub struct Blur {
    programs: Option<Result<Programs, ()>>,
    targets: HashMap<String, Targets>,
}

fn compile(renderer: &mut GlesRenderer) -> Result<Programs, GlesError> {
    let halfpixel = [UniformName::new("halfpixel", UniformType::_2f)];
    Ok(Programs {
        down: renderer.compile_custom_texture_shader(format!("{HEAD}{DOWN}"), &halfpixel)?,
        up: renderer.compile_custom_texture_shader(format!("{HEAD}{UP}"), &halfpixel)?,
        show: renderer.compile_custom_texture_shader(
            format!("{HEAD}{SHOW}"),
            &[UniformName::new("saturate", UniformType::_1f), UniformName::new("edge", UniformType::_2f)],
        )?,
    })
}

fn levels_for(radius: f32) -> usize {
    match radius {
        r if r <= 8.0 => 1,
        r if r <= 20.0 => 2,
        r if r <= 40.0 => 3,
        _ => 4,
    }
}

fn whole(size: Size<i32, Physical>) -> Rectangle<i32, Physical> {
    Rectangle::from_size(size)
}

fn texture_src(texture: &GlesTexture) -> Rectangle<f64, BufferCoords> {
    Rectangle::from_size(texture.size().to_f64())
}

impl Blur {
    /// Draws what's behind `below` blurred, under the layer whose elements come before index `at`.
    pub fn insert(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &str,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        elements: &mut Vec<OutputElement>,
        at: usize,
        backdrop: &Backdrop,
    ) {
        if self.programs.is_none() {
            self.programs = Some(compile(renderer).map_err(|e| tracing::warn!("blur shaders: {e:?}")));
        }
        let Some(Ok(programs)) = &self.programs else { return };
        let levels = levels_for(backdrop.blur * scale.x as f32);
        let base: Size<i32, BufferCoords> = Size::from(((size.w + 1) / 2, (size.h + 1) / 2));
        let fresh = self.targets.get(output).is_none_or(|t| t.size != size || t.levels.len() != levels + 1);
        if fresh {
            let mut made = Vec::new();
            for level in 0..=levels {
                let at = Size::from(((base.w >> level).max(1), (base.h >> level).max(1)));
                match Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, at) {
                    Ok(texture) => made.push(texture),
                    Err(e) => return tracing::warn!("blur buffer: {e:?}"),
                }
            }
            let id = self.targets.remove(output).map_or_else(Id::new, |t| t.id);
            self.targets.insert(output.to_owned(), Targets { size, levels: made, id, commit: CommitCounter::default() });
        }
        let targets = self.targets.get_mut(output).unwrap();
        if let Err(e) = draw_below(renderer, &targets.levels[0], &elements[at..], scale) {
            return tracing::warn!("blur capture: {e:?}");
        }
        for level in 0..levels {
            let (from, to) = (&targets.levels[level], &targets.levels[level + 1]);
            if let Err(e) = pass(renderer, from, to, &programs.down) {
                return tracing::warn!("blur down: {e:?}");
            }
        }
        for level in (0..levels).rev() {
            let (from, to) = (&targets.levels[level + 1], &targets.levels[level]);
            if let Err(e) = pass(renderer, from, to, &programs.up) {
                return tracing::warn!("blur up: {e:?}");
            }
        }
        targets.commit.increment();
        let area = Rectangle::<i32, smithay::utils::Logical>::new((backdrop.area.x, backdrop.area.y).into(), (backdrop.area.w, backdrop.area.h).into())
            .to_physical_precise_round(scale)
            .intersection(whole(size));
        let Some(area) = area else { return };
        let element = Shown {
            id: targets.id.clone(),
            commit: targets.commit,
            texture: targets.levels[0].clone(),
            program: programs.show.clone(),
            area,
            output: size,
            saturate: backdrop.saturate,
            feather: (backdrop.feather as f64 * scale.x) as f32,
        };
        let element = crate::render::Element::Backdrop(element);
        elements.insert(at, smithay::backend::renderer::element::utils::RelocateRenderElement::from_element(
            element,
            Point::default(),
            smithay::backend::renderer::element::utils::Relocate::Relative,
        ));
    }
}

fn draw_below(renderer: &mut GlesRenderer, target: &GlesTexture, below: &[OutputElement], scale: Scale<f64>) -> Result<(), GlesError> {
    let mut texture = target.clone();
    let size = texture.size();
    let size = Size::<i32, Physical>::from((size.w, size.h));
    let mut bound = renderer.bind(&mut texture)?;
    let mut frame = renderer.render(&mut bound, size, Transform::Normal)?;
    frame.clear([0.0, 0.0, 0.0, 1.0].into(), &[whole(size)])?;
    for element in below.iter().rev() {
        let geometry = element.geometry(scale);
        let dst = Rectangle::new(
            Point::from((geometry.loc.x.div_euclid(2), geometry.loc.y.div_euclid(2))),
            Size::from(((geometry.size.w + 1) / 2, (geometry.size.h + 1) / 2)),
        );
        if dst.is_empty() {
            continue;
        }
        element.draw(&mut frame, element.src(), dst, &[Rectangle::from_size(dst.size)], &[], None)?;
    }
    let _ = frame.finish()?;
    Ok(())
}

fn pass(renderer: &mut GlesRenderer, from: &GlesTexture, to: &GlesTexture, program: &GlesTexProgram) -> Result<(), GlesError> {
    let mut texture = to.clone();
    let size = texture.size();
    let size = Size::<i32, Physical>::from((size.w, size.h));
    let source = from.size();
    let halfpixel = (0.5 / source.w as f32, 0.5 / source.h as f32);
    let mut bound = renderer.bind(&mut texture)?;
    let mut frame = renderer.render(&mut bound, size, Transform::Normal)?;
    frame.render_texture_from_to(
        from,
        texture_src(from),
        whole(size),
        &[whole(size)],
        &[],
        Transform::Normal,
        1.0,
        Some(program),
        &[Uniform::new("halfpixel", UniformValue::_2f(halfpixel.0, halfpixel.1))],
    )?;
    let _ = frame.finish()?;
    Ok(())
}

pub struct Shown {
    id: Id,
    commit: CommitCounter,
    texture: GlesTexture,
    program: GlesTexProgram,
    area: Rectangle<i32, Physical>,
    output: Size<i32, Physical>,
    saturate: f32,
    feather: f32,
}

impl Shown {
    fn source(&self) -> Rectangle<f64, BufferCoords> {
        let size = self.texture.size().to_f64();
        let (sx, sy) = (size.w / self.output.w as f64, size.h / self.output.h as f64);
        Rectangle::new(
            (self.area.loc.x as f64 * sx, self.area.loc.y as f64 * sy).into(),
            (self.area.size.w as f64 * sx, self.area.size.h as f64 * sy).into(),
        )
    }
}

impl Element for Shown {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.source()
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }

    fn damage_since(&self, _scale: Scale<f64>, _commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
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
        let size = self.texture.size().to_f64();
        let end = (src.loc.x + src.size.w) / size.w;
        let feather = if self.area.size.w > 0 { self.feather as f64 * (src.size.w / size.w) / self.area.size.w as f64 } else { 0.0 };
        frame.render_texture_from_to(
            &self.texture,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            1.0,
            Some(&self.program),
            &[
                Uniform::new("saturate", UniformValue::_1f(self.saturate)),
                Uniform::new("edge", UniformValue::_2f(end as f32, feather as f32)),
            ],
        )
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}
