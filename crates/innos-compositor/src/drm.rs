use std::{
    cell::RefCell,
    error::Error,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    rc::Rc,
    time::Duration,
};

use smithay::{
    backend::{
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            color::{Colorspace, ConnectorColorState, HdrOutputMetadata},
            compositor::{DrmCompositor, FrameFlags},
            exporter::gbm::GbmFramebufferExporter,
            DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata, DrmEventTime, DrmNode, NodeType,
            VrrSupport,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            damage::OutputDamageTracker,
            element::{Id, RenderElementStates},
            gles::{GlesRenderer, GlesTexture},
            utils::CommitCounter,
            Bind, ImportDma, Offscreen, PresentationMode, Texture,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{all_gpus, primary_gpu, UdevBackend, UdevEvent},
    },
    desktop::utils::OutputPresentationFeedback,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            EventLoop,
        },
        drm::{
            self,
            control::{self, connector, crtc, Device as _, ModeTypeFlags},
        },
        input::Libinput,
        rustix::fs::OFlags,
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
    },
    utils::{DeviceFd, Monotonic, Physical, Rectangle, Size, Time, Transform},
    wayland::{
        dmabuf::DmabufFeedbackBuilder,
        drm_syncobj::{supports_syncobj_eventfd, DrmSyncobjState},
        presentation::Refresh,
    },
};

use smithay::reexports::wayland_server::backend::GlobalId;

use crate::{cursor, frame::Shaders, hdr, render::Final, state::State};

type Compositor = DrmCompositor<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    Option<OutputPresentationFeedback>,
    DrmDeviceFd,
>;

const CLEAR: [f32; 4] = [0.05, 0.05, 0.06, 1.0];

pub(crate) struct Screen {
    output: Output,
    global: GlobalId,
    compositor: Compositor,
    pub(crate) crtc: crtc::Handle,
    connector: connector::Handle,
    /// What the screen can show in HDR, if it can.
    hdr: Option<crate::settings::Hdr>,
    /// Where an HDR screen's frame is put together before it's encoded for the screen.
    target: Option<Target>,
    /// Whether the screen can change its refresh rate to match a full screen game, and does now.
    vrr: Option<bool>,
    pending: bool,
    /// When the last frame reached the screen.
    last: Option<Time<Monotonic>>,
    modes: Vec<control::Mode>,
}

struct Target {
    texture: GlesTexture,
    tracker: OutputDamageTracker,
    id: Id,
    commit: CommitCounter,
    damage: Vec<Rectangle<i32, Physical>>,
    drawn: bool,
}

impl Screen {
    /// Draws the frame into the half-float target, keeping what didn't change.
    fn composite(
        &mut self,
        renderer: &mut GlesRenderer,
        elements: &[Final],
    ) -> Result<RenderElementStates, String> {
        let mode = self.output.current_mode().ok_or("the screen has no mode")?;
        let size: Size<i32, Physical> = mode.size;
        if self
            .target
            .as_ref()
            .is_none_or(|t| t.texture.size() != Size::from((size.w, size.h)))
        {
            let texture = Offscreen::<GlesTexture>::create_buffer(
                renderer,
                Fourcc::Abgr16161616f,
                (size.w, size.h).into(),
            )
            .map_err(|e| format!("couldn't make the HDR frame: {e:?}"))?;
            let tracker = OutputDamageTracker::new(
                size,
                self.output.current_scale().fractional_scale(),
                Transform::Normal,
            );
            let id = self.target.take().map_or_else(Id::new, |t| t.id);
            self.target = Some(Target {
                texture,
                tracker,
                id,
                commit: CommitCounter::default(),
                damage: Vec::new(),
                drawn: false,
            });
        }
        let target = self.target.as_mut().unwrap();
        let mut texture = target.texture.clone();
        let mut bound = renderer.bind(&mut texture).map_err(|e| format!("{e:?}"))?;
        let age = if target.drawn { 1 } else { 0 };
        let result = target
            .tracker
            .render_output(renderer, &mut bound, age, elements, CLEAR)
            .map_err(|e| format!("{e:?}"))?;
        target.drawn = true;
        if let Some(damage) = result.damage.filter(|d| !d.is_empty()) {
            target.damage = damage.clone();
            target.commit.increment();
        }
        Ok(result.states)
    }

    fn encoded(
        &self,
        program: smithay::backend::renderer::gles::GlesTexProgram,
        params: hdr::Params,
    ) -> Option<Final> {
        let target = self.target.as_ref()?;
        Some(Final::Composite(hdr::Composite {
            id: target.id.clone(),
            commit: target.commit,
            texture: target.texture.clone(),
            damage: target.damage.clone(),
            program,
            params,
        }))
    }
}

pub(crate) struct Backend {
    gbm: GbmDevice<DrmDeviceFd>,
    render_node: Option<DrmNode>,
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
        let output = screen.output.clone();
        let encode = state.color.screen(&output).encode();
        let through = encode.is_some() && state.passes_through(&output);
        let (flags, mode) = match (covered, state.tears(&output)) {
            (true, true) => (
                FrameFlags::DEFAULT | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY,
                PresentationMode::Async,
            ),
            (true, false) => (FrameFlags::DEFAULT, PresentationMode::VSync),
            (false, _) => (
                FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT,
                PresentationMode::VSync,
            ),
        };
        let target =
            crate::pacing::next_frame(state.pacing.clock.now(), screen.last, frame_time(&output));
        state.pre_repaint(target);
        let elements = state.render_elements(&mut self.renderer, &output);
        let mut elements = state.colored(&output, elements, through);
        let mut composited = None;
        if let (Some(params), false, Some(program)) = (
            encode,
            through,
            state.shaders.as_ref().map(|s| s.color.clone()),
        ) {
            match screen.composite(&mut self.renderer, &elements) {
                Ok(states) => {
                    composited = Some(states);
                    elements = screen.encoded(program, params).into_iter().collect();
                }
                Err(e) => tracing::warn!("HDR frame failed: {e}"),
            }
        }
        let flags = if composited.is_some() {
            FrameFlags::empty()
        } else {
            flags
        };
        match screen
            .compositor
            .render_frame(&mut self.renderer, &elements, CLEAR, flags, mode)
        {
            Ok(frame) => {
                let states = composited.as_ref().unwrap_or(&frame.states);
                state.post_repaint(&output, states);
                if !frame.is_empty {
                    let feedback = state.presentation_feedback(&output, states);
                    match screen.compositor.queue_frame(Some(feedback)) {
                        Ok(()) => screen.pending = true,
                        Err(e) => tracing::warn!("queue frame failed: {e}"),
                    }
                }
            }
            Err(e) => tracing::warn!("render failed: {e:?}"),
        }
        state.send_frames(&output);
        state.popups.cleanup();
        let _ = state.display.flush_clients();
    }
}

impl Backend {
    /// Switches a screen between SDR and HDR signalling: its framebuffer format and the
    /// color its connector tells the screen to expect, which takes effect with a modeset.
    fn signal(&mut self, output: &Output, wanted: hdr::Screen) -> Result<(), String> {
        let formats = self.renderer.egl_context().dmabuf_render_formats().clone();
        let gbm = self.gbm.clone();
        let screen = self
            .screens
            .iter_mut()
            .find(|s| s.output == *output)
            .ok_or("no such display")?;
        let (codes, color) = match wanted {
            hdr::Screen::Sdr => (
                vec![Fourcc::Xrgb8888, Fourcc::Argb8888],
                ConnectorColorState::default(),
            ),
            hdr::Screen::Hdr { peak, min, .. } => {
                let caps = screen.hdr.ok_or("this display can't show HDR")?;
                let bpc = screen
                    .compositor
                    .max_bpc_range(screen.connector)
                    .ok()
                    .flatten()
                    .map(|r| 10.clamp(*r.start(), *r.end()));
                let metadata = HdrOutputMetadata::pq_bt2020(
                    peak as u16,
                    (min * 10_000.0) as u16,
                    peak as u16,
                    caps.max_fall as u16,
                );
                (
                    vec![Fourcc::Xrgb2101010, Fourcc::Xbgr2101010],
                    ConnectorColorState {
                        colorspace: Colorspace::Bt2020Rgb,
                        hdr_metadata: Some(metadata),
                        max_bpc: bpc,
                    },
                )
            }
        };
        let mut result = Err("the display has no framebuffer format for that".to_string());
        for code in codes {
            let modifiers: Vec<_> = formats
                .iter()
                .filter(|f| f.code == code)
                .map(|f| f.modifier)
                .collect();
            if modifiers.is_empty() {
                continue;
            }
            let allocator = GbmAllocator::new(
                gbm.clone(),
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
            );
            match screen.compositor.set_format(allocator, code, modifiers) {
                Ok(()) => {
                    result = Ok(());
                    break;
                }
                Err(e) => result = Err(format!("{code:?} didn't work: {e:?}")),
            }
        }
        result?;
        screen.target = None;
        if let Err(e) = screen.compositor.use_color_state(color) {
            let modifiers: Vec<_> = formats
                .iter()
                .filter(|f| f.code == Fourcc::Xrgb8888)
                .map(|f| f.modifier)
                .collect();
            let allocator =
                GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
            let _ = screen
                .compositor
                .set_format(allocator, Fourcc::Xrgb8888, modifiers);
            return Err(format!("the display wouldn't switch: {e:?}"));
        }
        Ok(())
    }
}

impl Backend {
    /// The screens worth drawing on: everything plugged in, less the built-in panel while the lid is shut over it.
    fn connected(&self, lid_closed: bool) -> Vec<connector::Info> {
        let Ok(resources) = self.drm.resource_handles() else {
            return Vec::new();
        };
        let mut connected: Vec<connector::Info> = resources
            .connectors()
            .iter()
            .filter_map(|c| self.drm.get_connector(*c, false).ok())
            .filter(|c| c.state() == connector::State::Connected && !c.modes().is_empty())
            .filter(|c| !crate::lease::headset(&self.drm, c.handle()))
            .collect();
        if lid_closed && connected.iter().any(|c| !builtin(c)) {
            connected.retain(|c| !builtin(c));
        }
        connected
    }

    fn connect(
        &mut self,
        connector: &connector::Info,
        taken: &[crtc::Handle],
        state: &mut State,
    ) -> Result<Screen, String> {
        let name = connector_name(connector);
        let preferred = connector
            .modes()
            .iter()
            .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
            .unwrap_or(&connector.modes()[0])
            .to_owned();
        let names = edid(&self.drm, connector.handle()).map(|edid| crate::settings::edid(&edid));
        let id = crate::settings::identity_of(&name, names.as_ref());
        state.settings.config.adopt(&id, &name);
        let saved = state.settings.config.mode(&id);
        let mode = connector
            .modes()
            .iter()
            .find(|m| Some(crate::settings::display_mode(Mode::from(**m))) == saved)
            .copied()
            .unwrap_or(preferred);
        let resources = self.drm.resource_handles().map_err(|e| e.to_string())?;
        let crtc = connector
            .encoders()
            .iter()
            .filter_map(|e| self.drm.get_encoder(*e).ok())
            .flat_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()))
            .find(|crtc| !taken.contains(crtc))
            .ok_or("no display controller left for this screen")?;
        let surface = self
            .drm
            .create_surface(crtc, mode, &[connector.handle()])
            .map_err(|e| format!("couldn't drive this screen: {e}"))?;
        let (w, h) = mode.size();
        let size: Size<i32, _> = (w as i32, h as i32).into();
        let (mm_w, mm_h) = connector.size().unwrap_or((0, 0));
        let (make, model) = names
            .as_ref()
            .map_or((None, None), |n| (n.make.clone(), n.model.clone()));
        let output = Output::new(
            name.clone(),
            PhysicalProperties {
                size: (mm_w as i32, mm_h as i32).into(),
                subpixel: Subpixel::Unknown,
                make: make.unwrap_or_else(|| "Unknown".into()),
                model: model.unwrap_or_else(|| "Unknown".into()),
                serial_number: names
                    .as_ref()
                    .and_then(|n| n.serial.clone())
                    .unwrap_or_else(|| "Unknown".into()),
            },
        );
        let scale = state.scale_for(&id, size, Some(mm_w));
        crate::settings::identify(&output, id);
        let output_mode = Mode::from(mode);
        let global = output.create_global::<State>(&state.display);
        for available in connector.modes() {
            output.add_mode(Mode::from(*available));
        }
        output.change_current_state(
            Some(output_mode),
            Some(Transform::Normal),
            Some(scale),
            Some((0, 0).into()),
        );
        output.set_preferred(Mode::from(preferred));
        tracing::info!(name, ?size, mm_w, ?scale, "screen");
        let compositor = DrmCompositor::new(
            &output,
            surface,
            None,
            GbmAllocator::new(
                self.gbm.clone(),
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
            ),
            GbmFramebufferExporter::new(self.gbm.clone(), self.render_node.into()),
            [Fourcc::Argb8888, Fourcc::Xrgb8888],
            self.renderer.egl_context().dmabuf_render_formats().clone(),
            self.drm.cursor_size(),
            Some(self.gbm.clone()),
        )
        .map_err(|e| format!("couldn't set up this screen: {e:?}"))?;
        let vrr = matches!(
            compositor.vrr_supported(connector.handle()),
            Ok(VrrSupport::Supported)
        )
        .then_some(false);
        tracing::info!(name, vrr = vrr.is_some(), "variable refresh rate");
        let hdr = edid(&self.drm, connector.handle())
            .and_then(|edid| crate::settings::hdr(&edid))
            .filter(|_| {
                compositor
                    .supported_colorspaces(connector.handle())
                    .is_ok_and(|c| c.contains(&Colorspace::Bt2020Rgb))
            })
            .filter(|_| {
                compositor
                    .hdr_metadata_supported(connector.handle())
                    .unwrap_or(false)
            });
        tracing::info!(name, ?hdr, "high dynamic range");
        if let Some(caps) = hdr {
            state.settings.hdr.insert(name.clone(), caps);
        }
        Ok(Screen {
            output,
            global,
            compositor,
            crtc,
            connector: connector.handle(),
            hdr,
            target: None,
            vrr,
            pending: false,
            last: None,
            modes: connector.modes().to_vec(),
        })
    }

    /// Lets go of unplugged screens and drives newly plugged ones, returning the globals to retire and the screens added.
    fn rescan(&mut self, state: &mut State) -> Option<(Vec<GlobalId>, Vec<Output>)> {
        let connected = self.connected(state.lid_closed);
        let mut gone = Vec::new();
        self.screens.retain(|screen| {
            let keep = connected.iter().any(|c| c.handle() == screen.connector);
            if !keep {
                tracing::info!(name = screen.output.name(), "screen unplugged");
                gone.push((screen.output.name(), screen.global.clone()));
            }
            keep
        });
        let mut taken: Vec<crtc::Handle> = self.screens.iter().map(|s| s.crtc).collect();
        taken.extend(
            state
                .leasing
                .as_ref()
                .map(|l| l.crtcs())
                .unwrap_or_default(),
        );
        let mut added = Vec::new();
        let driven: Vec<connector::Handle> = self.screens.iter().map(|s| s.connector).collect();
        for connector in connected.iter().filter(|c| !driven.contains(&c.handle())) {
            let name = connector_name(connector);
            match self.connect(connector, &taken, state) {
                Ok(screen) => {
                    tracing::info!(name, "screen plugged in");
                    taken.push(screen.crtc);
                    added.push(screen.output.clone());
                    self.screens.push(screen);
                }
                Err(e) => tracing::warn!(name, "{e}"),
            }
        }
        if gone.is_empty() && added.is_empty() {
            return None;
        }
        let globals = gone
            .into_iter()
            .map(|(name, global)| {
                state.settings.hdr.remove(&name);
                state.display.disable_global::<State>(global.clone());
                global
            })
            .collect();
        Some((globals, added))
    }

    fn outputs(&self) -> Vec<Output> {
        self.screens.iter().map(|s| s.output.clone()).collect()
    }
}

fn builtin(connector: &connector::Info) -> bool {
    matches!(
        connector.interface(),
        connector::Interface::EmbeddedDisplayPort
            | connector::Interface::LVDS
            | connector::Interface::DSI
    )
}

fn lid_closed() -> bool {
    let Ok(lids) = std::fs::read_dir("/proc/acpi/button/lid") else {
        return false;
    };
    lids.flatten().any(|lid| {
        std::fs::read_to_string(lid.path().join("state")).is_ok_and(|s| s.contains("closed"))
    })
}

/// Brings the screens in use up to date with what's plugged in and whether the lid is shut.
fn replug(backend: &Rc<RefCell<Backend>>, state: &mut State) {
    let changed = backend.borrow_mut().rescan(state);
    let Some((gone, added)) = changed else { return };
    let outputs = backend.borrow().outputs();
    state.replug(outputs);
    for output in added {
        if let Err(e) = state.apply_color(&output) {
            tracing::warn!(name = output.name(), "couldn't turn on HDR: {e}");
        }
    }
    for global in gone {
        let removed = state.handle.insert_source(
            Timer::from_duration(Duration::from_secs(5)),
            move |_, _, state| {
                state.display.remove_global::<State>(global.clone());
                TimeoutAction::Drop
            },
        );
        if let Err(e) = removed {
            tracing::warn!("couldn't schedule an unplugged screen's removal: {e}");
        }
    }
}

fn frame_time(output: &Output) -> Duration {
    output
        .current_mode()
        .map_or(Duration::from_millis(16), |mode| {
            Duration::from_nanos(1_000_000_000_000 / mode.refresh.max(1000) as u64)
        })
}

fn flip_time(metadata: &Option<DrmEventMetadata>) -> Option<Time<Monotonic>> {
    match metadata.as_ref()?.time {
        DrmEventTime::Monotonic(time) if !time.is_zero() => Some(time.into()),
        _ => None,
    }
}

pub(crate) fn property(drm: &DrmDevice, connector: connector::Handle, name: &[u8]) -> Option<u64> {
    let properties = drm.get_properties(connector).ok()?;
    properties.iter().find_map(|(handle, value)| {
        drm.get_property(*handle)
            .ok()
            .filter(|p| p.name().to_bytes() == name)
            .map(|_| *value)
    })
}

pub(crate) fn edid(drm: &DrmDevice, connector: connector::Handle) -> Option<Vec<u8>> {
    let blob = property(drm, connector, b"EDID").filter(|blob| *blob != 0)?;
    drm.get_property_blob(blob).ok()
}

pub(crate) fn connector_name(connector: &connector::Info) -> String {
    format!(
        "{}-{}",
        connector.interface().as_str(),
        connector.interface_id()
    )
}

struct Card(OwnedFd);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl control::Device for Card {}

/// Opens the card the screens are attached to. On Apple silicon that isn't the GPU, which is a card with no connectors.
fn open_card(session: &mut LibSeatSession, seat: &str) -> Result<DrmDeviceFd, Box<dyn Error>> {
    let primary = primary_gpu(seat)?;
    let mut paths = all_gpus(seat)?;
    paths.sort_by_key(|path| Some(path) != primary.as_ref());
    if paths.is_empty() {
        return Err("no GPU found".into());
    }
    for path in paths {
        let card = match session.open(
            &path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        ) {
            Ok(fd) => Card(fd),
            Err(e) => {
                tracing::warn!(?path, "couldn't open this card: {e}");
                continue;
            }
        };
        if card
            .resource_handles()
            .is_ok_and(|r| !r.connectors().is_empty())
        {
            tracing::info!(?path, "driving screens on");
            return Ok(DrmDeviceFd::new(DeviceFd::from(card.0)));
        }
        tracing::info!(?path, "this card has no screens");
        if let Err(e) = session.close(card.0) {
            tracing::warn!(?path, "couldn't close this card: {e}");
        }
    }
    Err("no card drives a screen".into())
}

pub fn init(event_loop: &EventLoop<State>, state: &mut State) -> Result<(), Box<dyn Error>> {
    let (mut session, notifier) =
        LibSeatSession::new().map_err(|e| format!("no seat session: {e}"))?;
    let seat = session.seat();
    let fd = open_card(&mut session, &seat)?;
    let (drm, drm_events) = DrmDevice::new(fd.clone(), true)?;
    if supports_syncobj_eventfd(&fd) {
        tracing::info!("explicit sync is on");
        state.syncobj = Some(DrmSyncobjState::new::<State>(&state.display, fd.clone()));
    }
    let gbm = GbmDevice::new(fd.clone())?;
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let context = EGLContext::new(&display)?;
    let renderer = unsafe { GlesRenderer::new(context)? };

    let node = DrmNode::from_file(&fd).ok();
    let render_node = EGLDevice::device_for_display(&display)
        .ok()
        .and_then(|device| device.try_get_render_node().ok().flatten())
        .or_else(|| node.and_then(|n| n.node_with_type(NodeType::Render).and_then(Result::ok)))
        .or(node);
    tracing::info!(screens = ?node, gpu = ?render_node, "graphics devices");
    let formats = renderer.dmabuf_formats();
    let feedback = render_node.and_then(|n| {
        DmabufFeedbackBuilder::new(n.dev_id(), formats.clone())
            .build()
            .ok()
    });
    state.dmabuf_global = Some(match &feedback {
        Some(feedback) => state
            .dmabuf_state
            .create_global_with_default_feedback::<State>(&state.display, feedback),
        None => state
            .dmabuf_state
            .create_global::<State>(&state.display, formats),
    });

    let mut backend = Backend {
        gbm,
        render_node,
        drm,
        renderer,
        screens: Vec::new(),
    };
    state.lid_closed = lid_closed();
    let mut connectors = backend.connected(state.lid_closed);
    if connectors.is_empty() {
        return Err("no screen is connected".into());
    }
    let chosen = std::env::var("INNOS_DESKTOP_PRIMARY").ok();
    connectors.sort_by_key(|c| {
        let name = connector_name(c);
        (
            Some(&name) != chosen.as_ref(),
            c.interface() != connector::Interface::EmbeddedDisplayPort,
        )
    });
    for connector in &connectors {
        let taken: Vec<crtc::Handle> = backend.screens.iter().map(|s| s.crtc).collect();
        match backend.connect(connector, &taken, state) {
            Ok(screen) => backend.screens.push(screen),
            Err(e) => tracing::warn!(name = connector_name(connector), "{e}"),
        }
    }
    if backend.screens.is_empty() {
        return Err("couldn't drive any screen".into());
    }
    state.outputs = backend.outputs();
    state.arrange_outputs();
    let refresh = backend
        .screens
        .iter()
        .filter_map(|s| s.output.current_mode())
        .map(|mode| Duration::from_micros(1_000_000_000 / mode.refresh.max(1000) as u64))
        .min()
        .unwrap_or(Duration::from_millis(16));
    let scale = backend
        .screens
        .iter()
        .map(|s| s.output.current_scale().integer_scale())
        .max()
        .unwrap_or(1);

    match Shaders::compile(&mut backend.renderer) {
        Ok(shaders) => state.shaders = Some(shaders),
        Err(e) => tracing::warn!("{e}"),
    }
    state.cursor_image = Some(cursor::load(scale));

    let mut libinput = Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput
        .udev_assign_seat(&seat)
        .map_err(|()| "libinput couldn't use the seat")?;
    state.session = Some(session);

    let backend = Rc::new(RefCell::new(backend));
    let signals = backend.clone();
    state.settings.signal = Some(Box::new(move |output, wanted| {
        signals.borrow_mut().signal(output, wanted)
    }));
    for output in state.outputs.clone() {
        if let Err(e) = state.apply_color(&output) {
            tracing::warn!(name = output.name(), "couldn't turn on HDR: {e}");
        }
    }
    state.leasing =
        node.and_then(|node| crate::lease::Leasing::new(&state.display, node, backend.clone()));
    let redraws = backend.clone();
    state.redraw = Some(Rc::new(move |state, output| {
        let mut backend = redraws.borrow_mut();
        if let Some(index) = backend.screens.iter().position(|s| s.output == *output) {
            backend.render_screen(index, state);
        }
    }));
    let importer = backend.clone();
    state.import_dmabuf = Some(Box::new(move |dmabuf| {
        importer
            .borrow_mut()
            .renderer
            .import_dmabuf(dmabuf, None)
            .is_ok()
    }));

    let handle = event_loop.handle();
    handle.insert_source(
        LibinputInputBackend::new(libinput.clone()),
        |event, _, state| {
            state.input_device(&event);
            state.process_input_event(event);
        },
    )?;

    let modesets = backend.clone();
    state.settings.modeset = Some(Box::new(move |output, wanted| {
        let mut backend = modesets.borrow_mut();
        let screen = backend
            .screens
            .iter_mut()
            .find(|s| s.output == *output)
            .ok_or("no such display")?;
        let mode = screen
            .modes
            .iter()
            .copied()
            .find(|m| crate::settings::display_mode(Mode::from(*m)) == wanted)
            .ok_or("that display can't use that resolution")?;
        screen
            .compositor
            .use_mode(mode)
            .map_err(|e| format!("couldn't change the resolution: {e}"))?;
        Ok(Mode::from(mode))
    }));

    let flips = backend.clone();
    handle.insert_source(drm_events, move |event, metadata, state| match event {
        DrmEvent::VBlank(crtc) => {
            let mut backend = flips.borrow_mut();
            let Some(index) = backend.screens.iter().position(|s| s.crtc == crtc) else {
                return;
            };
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
            let plugs = backend.clone();
            handle.insert_source(udev, move |event, _, state| {
                let UdevEvent::Changed { device_id } = event else {
                    return;
                };
                if Some(device_id) != device {
                    return;
                }
                replug(&plugs, state);
                if let Some(leasing) = state.leasing.as_mut() {
                    leasing.scan();
                }
            })?;
        }
        Err(e) => tracing::warn!("won't notice screens or headsets plugged in later: {e}"),
    }

    let lid = backend.clone();
    state.rescan = Some(Rc::new(move |state| replug(&lid, state)));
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
            replug(&sessions, state);
            if let Some(leasing) = state.leasing.as_mut() {
                leasing.resume();
                leasing.scan();
            }
        }
    })?;
    Ok(())
}
