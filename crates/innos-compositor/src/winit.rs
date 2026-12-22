use std::{cell::RefCell, error::Error, rc::Rc, time::Duration};

use smithay::{
    backend::{
        egl::EGLDevice,
        renderer::{ImportDma, damage::OutputDamageTracker, gles::GlesRenderer},
        winit::{self, WinitEvent},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
    },
    utils::Transform,
    wayland::{dmabuf::DmabufFeedbackBuilder, presentation::Refresh},
};

use crate::{frame::Shaders, state::State};

const FRAME: Duration = Duration::from_micros(16_667);

pub fn init(event_loop: &EventLoop<State>, state: &mut State) -> Result<(), Box<dyn Error>> {
    let (mut backend, winit) = winit::init::<GlesRenderer>()?;
    backend.window().set_title("innos-desktop");
    let formats = backend.renderer().dmabuf_formats();
    let node = EGLDevice::device_for_display(backend.renderer().egl_context().display())
        .ok()
        .and_then(|device| device.try_get_render_node().ok().flatten());
    let feedback = node.and_then(|node| DmabufFeedbackBuilder::new(node.dev_id(), formats.clone()).build().ok());
    let global = match &feedback {
        Some(feedback) => state.dmabuf_state.create_global_with_default_feedback::<State>(&state.display, feedback),
        None => state.dmabuf_state.create_global::<State>(&state.display, formats),
    };
    state.dmabuf_global = Some(global);

    let size = backend.window_size();
    let mode = Mode { size, refresh: 60_000 };
    let output = Output::new(
        "winit".into(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "innos".into(), model: "desktop".into(), serial_number: "Unknown".into() },
    );
    output.create_global::<State>(&state.display);
    output.change_current_state(Some(mode), Some(Transform::Flipped180), Some(state.scale_for("winit", size, None)), Some((0, 0).into()));
    output.set_preferred(mode);
    state.outputs = vec![output.clone()];
    let mut damage_tracker = OutputDamageTracker::from_output(&output);
    match Shaders::compile(backend.renderer()) {
        Ok(shaders) => state.shaders = Some(shaders),
        Err(e) => tracing::warn!("{e}"),
    }
    let backend = Rc::new(RefCell::new(backend));
    let importer = backend.clone();
    state.import_dmabuf = Some(Box::new(move |dmabuf| importer.borrow_mut().renderer().import_dmabuf(dmabuf, None).is_ok()));

    event_loop.handle().insert_source(winit, move |event, _, state| match event {
        WinitEvent::Resized { size, .. } => {
            output.change_current_state(Some(Mode { size, refresh: 60_000 }), None, Some(state.scale_for("winit", size, None)), None);
            state.output_changed();
        }
        WinitEvent::Input(event) => state.process_input_event(event),
        WinitEvent::Redraw => {
            let mut backend = backend.borrow_mut();
            let age = backend.buffer_age().unwrap_or(0);
            state.pre_repaint(state.pacing.clock.now() + FRAME);
            let damage = match backend.bind() {
                Ok((renderer, mut framebuffer)) => {
                    let elements = state.render_elements(renderer, &output);
                    let elements = state.colored(&output, elements, false);
                    match damage_tracker.render_output(renderer, &mut framebuffer, age, &elements, [0.05, 0.05, 0.06, 1.0]) {
                        Ok(result) => {
                            state.post_repaint(&output, &result.states);
                            result.damage.cloned().map(|damage| (damage, state.presentation_feedback(&output, &result.states)))
                        }
                        Err(e) => {
                            tracing::warn!("render failed: {e:?}");
                            None
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("bind failed: {e}");
                    None
                }
            };
            if let Some((damage, mut feedback)) = damage {
                match backend.submit(Some(&damage)) {
                    Ok(()) => feedback.presented(state.pacing.clock.now(), Refresh::Fixed(FRAME), 0, Kind::empty()),
                    Err(e) => tracing::warn!("submit failed: {e}"),
                }
            }
            state.send_frames(&output);
            state.popups.cleanup();
            let _ = state.display.flush_clients();
            backend.window().request_redraw();
        }
        WinitEvent::CloseRequested => state.signal.stop(),
        _ => {}
    })?;
    Ok(())
}

