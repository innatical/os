use std::{cell::RefCell, error::Error, rc::Rc, time::Duration};

use smithay::{
    backend::{
        allocator::{
            Fourcc,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata, DrmEventTime, DrmNode, NodeType,
            compositor::{DrmCompositor, FrameFlags},
            VrrSupport,
            exporter::gbm::GbmFramebufferExporter,
        },
        egl::{EGLContext, EGLDisplay},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{ImportDma, PresentationMode, gles::GlesRenderer},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu},
    },
    desktop::utils::OutputPresentationFeedback,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            EventLoop,
            timer::{TimeoutAction, Timer},
        },
        drm::control::{self, Device as _, ModeTypeFlags, connector, crtc},
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
        input::Libinput,
        rustix::fs::OFlags,
    },
    utils::{DeviceFd, Monotonic, Size, Time, Transform},
    wayland::{
        presentation::Refresh,
        dmabuf::DmabufFeedbackBuilder,
        drm_syncobj::{DrmSyncobjState, supports_syncobj_eventfd},
    },
};

use crate::{cursor, frame::Shaders, state::State};

type Compositor = DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, Option<OutputPresentationFeedback>, DrmDeviceFd>;

const CLEAR: [f32; 4] = [0.05, 0.05, 0.06, 1.0];

pub(crate) struct Screen {
    output: Output,
    compositor: Compositor,
    pub(crate) crtc: crtc::Handle,
    /// Whether the screen can change its refresh rate to match a full screen game, and does now.
    vrr: Option<bool>,
    pending: bool,
    /// When the last frame reached the screen.
    last: Option<Time<Monotonic>>,
    modes: Vec<control::Mode>,
}

pub(crate) struct Backend {
    pub(crate) drm: DrmDevice,
    renderer: GlesRenderer,
    pub(crate) screens: Vec<Screen>,
}

impl Backend {
    fn render(&mut self, state: &mut State) {
        for index in 0..self.screens.len() {
            self.render_screen(index, state);
        }
    }

    fn render_screen(&mut self, index: usize, state: &mut State) {
        if !state.session.as_ref().is_some_and(|s| s.is_active()) {
            tracing::debug!("session inactive, not drawing");
            return;
        }
        let screen = &mut self.screens[index];
        if screen.pending {
            return;
        }
        let covered = state.cover(&screen.output).is_some();
        if let Some(vrr) = screen.vrr.filter(|on| *on != covered) {
            match screen.compositor.use_vrr(!vrr) {
                Ok(()) => screen.vrr = Some(!vrr),
                Err(e) => {
                    tracing::warn!("couldn't change the refresh rate: {e:?}");
                    screen.vrr = None;
                }
            }
        }
        let (flags, mode) = match (covered, state.tears(&screen.output)) {
            (true, true) => (FrameFlags::DEFAULT | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY, PresentationMode::Async),
            (true, false) => (FrameFlags::DEFAULT, PresentationMode::VSync),
            (false, _) => (FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT, PresentationMode::VSync),
        };
        let target = crate::pacing::next_frame(state.pacing.clock.now(), screen.last, frame_time(&screen.output));
        state.pre_repaint(target);
        let elements = state.render_elements(&mut self.renderer, &screen.output);
        match screen.compositor.render_frame(&mut self.renderer, &elements, CLEAR, flags, mode) {
            Ok(frame) => {
                state.post_repaint(&screen.output, &frame.states);
                if !frame.is_empty {
                    let feedback = state.presentation_feedback(&screen.output, &frame.states);
                    match screen.compositor.queue_frame(Some(feedback)) {
                        Ok(()) => screen.pending = true,
                        Err(e) => tracing::warn!("queue frame failed: {e}"),
                    }
                }
            }
            Err(e) => tracing::warn!("render failed: {e:?}"),
        }
        state.send_frames(&screen.output);
        state.popups.cleanup();
        let _ = state.display.flush_clients();
    }
}

fn frame_time(output: &Output) -> Duration {
    output
        .current_mode()
        .map_or(Duration::from_millis(16), |mode| Duration::from_nanos(1_000_000_000_000 / mode.refresh.max(1000) as u64))
}

fn flip_time(metadata: &Option<DrmEventMetadata>) -> Option<Time<Monotonic>> {
    match metadata.as_ref()?.time {
        DrmEventTime::Monotonic(time) if !time.is_zero() => Some(time.into()),
        _ => None,
    }
}

pub(crate) fn property(drm: &DrmDevice, connector: connector::Handle, name: &[u8]) -> Option<u64> {
    let properties = drm.get_properties(connector).ok()?;
    properties
        .iter()
        .find_map(|(handle, value)| drm.get_property(*handle).ok().filter(|p| p.name().to_bytes() == name).map(|_| *value))
}

pub(crate) fn edid(drm: &DrmDevice, connector: connector::Handle) -> Option<Vec<u8>> {
    let blob = property(drm, connector, b"EDID").filter(|blob| *blob != 0)?;
    drm.get_property_blob(blob).ok()
}

pub(crate) fn connector_name(connector: &connector::Info) -> String {
    format!("{}-{}", connector.interface().as_str(), connector.interface_id())
}

pub fn init(event_loop: &EventLoop<State>, state: &mut State) -> Result<(), Box<dyn Error>> {
    let (mut session, notifier) = LibSeatSession::new().map_err(|e| format!("no seat session: {e}"))?;
    let seat = session.seat();
    let path = primary_gpu(&seat)?
        .or_else(|| all_gpus(&seat).ok()?.into_iter().next())
        .ok_or("no GPU found")?;
    tracing::info!(?path, "drawing on");
    let fd = session.open(&path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK)?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (mut drm, drm_events) = DrmDevice::new(fd.clone(), true)?;
    if supports_syncobj_eventfd(&fd) {
        tracing::info!("explicit sync is on");
        state.syncobj = Some(DrmSyncobjState::new::<State>(&state.display, fd.clone()));
    }
    let gbm = GbmDevice::new(fd.clone())?;
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let context = EGLContext::new(&display)?;
    let mut renderer = unsafe { GlesRenderer::new(context)? };

    let node = DrmNode::from_file(&fd).ok();
    let render_node = node.and_then(|n| n.node_with_type(NodeType::Render).and_then(Result::ok)).or(node);
    let formats = renderer.dmabuf_formats();
    let feedback = render_node.and_then(|n| DmabufFeedbackBuilder::new(n.dev_id(), formats.clone()).build().ok());
    state.dmabuf_global = Some(match &feedback {
        Some(feedback) => state.dmabuf_state.create_global_with_default_feedback::<State>(&state.display, feedback),
        None => state.dmabuf_state.create_global::<State>(&state.display, formats),
    });

    let resources = drm.resource_handles()?;
    let mut connectors: Vec<connector::Info> = resources
        .connectors()
        .iter()
        .filter_map(|c| drm.get_connector(*c, false).ok())
        .filter(|c| c.state() == connector::State::Connected && !c.modes().is_empty())
        .filter(|c| !crate::lease::headset(&drm, c.handle()))
        .collect();
    if connectors.is_empty() {
        return Err("no screen is connected".into());
    }
    let chosen = std::env::var("INNOS_DESKTOP_PRIMARY").ok();
    connectors.sort_by_key(|c| {
        let name = connector_name(c);
        (Some(&name) != chosen.as_ref(), c.interface() != connector::Interface::EmbeddedDisplayPort)
    });

    let mut screens = Vec::new();
    let mut used = Vec::new();
    let mut x = 0;
    for connector in connectors {
        let name = connector_name(&connector);
        let preferred = connector
            .modes()
            .iter()
            .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
            .unwrap_or(&connector.modes()[0])
            .to_owned();
        let saved = state.settings.config.mode(&name);
        let mode = connector
            .modes()
            .iter()
            .find(|m| Some(crate::settings::display_mode(Mode::from(**m))) == saved)
            .copied()
            .unwrap_or(preferred);
        let Some(crtc) = connector
            .encoders()
            .iter()
            .filter_map(|e| drm.get_encoder(*e).ok())
            .flat_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()))
            .find(|crtc| !used.contains(crtc))
        else {
            tracing::warn!(name, "no display controller left for this screen");
            continue;
        };
        let surface = match drm.create_surface(crtc, mode, &[connector.handle()]) {
            Ok(surface) => surface,
            Err(e) => {
                tracing::warn!(name, "couldn't drive this screen: {e}");
                continue;
            }
        };
        let (w, h) = mode.size();
        let size: Size<i32, _> = (w as i32, h as i32).into();
        let (mm_w, mm_h) = connector.size().unwrap_or((0, 0));
        let names = edid(&drm, connector.handle()).map(|edid| crate::settings::edid(&edid));
        let (make, model) = names.map_or((None, None), |n| (n.make, n.model));
        let output = Output::new(
            name.clone(),
            PhysicalProperties {
                size: (mm_w as i32, mm_h as i32).into(),
                subpixel: Subpixel::Unknown,
                make: make.unwrap_or_else(|| "Unknown".into()),
                model: model.unwrap_or_else(|| "Unknown".into()),
                serial_number: "Unknown".into(),
            },
        );
        let output_mode = Mode::from(mode);
        let scale = state.scale_for(&name, size, Some(mm_w));
        output.create_global::<State>(&state.display);
        for available in connector.modes() {
            output.add_mode(Mode::from(*available));
        }
        output.change_current_state(Some(output_mode), Some(Transform::Normal), Some(scale), Some((x, 0).into()));
        output.set_preferred(Mode::from(preferred));
        tracing::info!(name, ?size, mm_w, ?scale, x, "screen");
        let compositor = DrmCompositor::new(
            &output,
            surface,
            None,
            GbmAllocator::new(gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT),
            GbmFramebufferExporter::new(gbm.clone(), render_node.into()),
            [Fourcc::Argb8888, Fourcc::Xrgb8888],
            renderer.egl_context().dmabuf_render_formats().clone(),
            drm.cursor_size(),
            Some(gbm.clone()),
        )?;
        let vrr = matches!(compositor.vrr_supported(connector.handle()), Ok(VrrSupport::Supported)).then_some(false);
        tracing::info!(name, vrr = vrr.is_some(), "variable refresh rate");
        x += crate::settings::logical_size(&output).map_or(0, |s| s.w);
        used.push(crtc);
        screens.push(Screen {
            output,
            compositor,
            crtc,
            vrr,
            pending: false,
            last: None,
            modes: connector.modes().to_vec(),
        });
    }
    if screens.is_empty() {
        return Err("couldn't drive any screen".into());
    }
    state.outputs = screens.iter().map(|s| s.output.clone()).collect();
    let refresh = screens
        .iter()
        .filter_map(|s| s.output.current_mode())
        .map(|mode| Duration::from_micros(1_000_000_000 / mode.refresh.max(1000) as u64))
        .min()
        .unwrap_or(Duration::from_millis(16));
    let scale = screens.iter().map(|s| s.output.current_scale().integer_scale()).max().unwrap_or(1);

    match Shaders::compile(&mut renderer) {
        Ok(shaders) => state.shaders = Some(shaders),
        Err(e) => tracing::warn!("{e}"),
    }
    state.cursor_image = Some(cursor::load(scale));

    let mut libinput = Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput.udev_assign_seat(&seat).map_err(|()| "libinput couldn't use the seat")?;
    state.session = Some(session);

    let backend = Rc::new(RefCell::new(Backend { drm, renderer, screens }));
    state.leasing = node.and_then(|node| crate::lease::Leasing::new(&state.display, node, backend.clone()));
    let redraws = backend.clone();
    state.redraw = Some(Rc::new(move |state, output| {
        let mut backend = redraws.borrow_mut();
        if let Some(index) = backend.screens.iter().position(|s| s.output == *output) {
            backend.render_screen(index, state);
        }
    }));
    let importer = backend.clone();
    state.import_dmabuf = Some(Box::new(move |dmabuf| importer.borrow_mut().renderer.import_dmabuf(dmabuf, None).is_ok()));

    let handle = event_loop.handle();
    handle.insert_source(LibinputInputBackend::new(libinput.clone()), |event, _, state| {
        state.input_device(&event);
        state.process_input_event(event);
    })?;

    let modesets = backend.clone();
    state.settings.modeset = Some(Box::new(move |output, wanted| {
        let mut backend = modesets.borrow_mut();
        let screen = backend.screens.iter_mut().find(|s| s.output == *output).ok_or("no such display")?;
        let mode = screen
            .modes
            .iter()
            .copied()
            .find(|m| crate::settings::display_mode(Mode::from(*m)) == wanted)
            .ok_or("that display can't use that resolution")?;
        screen.compositor.use_mode(mode).map_err(|e| format!("couldn't change the resolution: {e}"))?;
        Ok(Mode::from(mode))
    }));

    let flips = backend.clone();
    handle.insert_source(drm_events, move |event, metadata, state| match event {
        DrmEvent::VBlank(crtc) => {
            let mut backend = flips.borrow_mut();
            let Some(index) = backend.screens.iter().position(|s| s.crtc == crtc) else { return };
            let screen = &mut backend.screens[index];
            let shown = flip_time(metadata);
            let time = shown.unwrap_or_else(|| state.pacing.clock.now());
            match screen.compositor.frame_submitted() {
                Ok(Some(mut feedback)) => {
                    let refresh = frame_time(&screen.output);
                    let refresh = match screen.vrr {
                        Some(true) => Refresh::Variable(refresh),
                        _ => Refresh::Fixed(refresh),
                    };
                    let kind = match shown {
                        Some(_) => Kind::Vsync | Kind::HwClock | Kind::HwCompletion,
                        None => Kind::Vsync,
                    };
                    let sequence = metadata.as_ref().map_or(0, |m| m.sequence as u64);
                    feedback.presented(time, refresh, sequence, kind);
                }
                Ok(None) => {}
                Err(e) => tracing::warn!("frame submission failed: {e}"),
            }
            screen.last = Some(time);
            screen.pending = false;
            backend.render_screen(index, state);
        }
        DrmEvent::Error(e) => tracing::warn!("drm error: {e}"),
    })?;

    let ticks = backend.clone();
    handle.insert_source(Timer::from_duration(refresh), move |_, _, state| {
        ticks.borrow_mut().render(state);
        TimeoutAction::ToDuration(refresh)
    })?;

    match UdevBackend::new(&seat) {
        Ok(udev) => {
            let device = node.map(|n| n.dev_id());
            handle.insert_source(udev, move |event, _, state| {
                if let UdevEvent::Changed { device_id } = event
                    && Some(device_id) == device
                    && let Some(leasing) = state.leasing.as_mut()
                {
                    leasing.scan();
                }
            })?;
        }
        Err(e) => tracing::warn!("won't notice headsets plugged in later: {e}"),
    }

    let sessions = backend;
    handle.insert_source(notifier, move |event, _, state| match event {
        SessionEvent::PauseSession => {
            tracing::info!("session paused");
            libinput.suspend();
            if let Some(leasing) = state.leasing.as_mut() {
                leasing.suspend();
            }
            sessions.borrow_mut().drm.pause();
        }
        SessionEvent::ActivateSession => {
            tracing::info!("session active");
            if libinput.resume().is_err() {
                tracing::warn!("libinput didn't resume");
            }
            let mut backend = sessions.borrow_mut();
            if let Err(e) = backend.drm.activate(false) {
                tracing::warn!("couldn't take the screen back: {e}");
            }
            for screen in &mut backend.screens {
                if let Err(e) = screen.compositor.reset_state() {
                    tracing::warn!("couldn't reset the screen: {e}");
                }
                screen.pending = false;
            }
            backend.render(state);
            drop(backend);
            if let Some(leasing) = state.leasing.as_mut() {
                leasing.resume();
            }
        }
    })?;
    Ok(())
}
