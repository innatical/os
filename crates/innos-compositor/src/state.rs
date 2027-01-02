use std::{
    collections::{HashMap, VecDeque},
    error::Error,
    ffi::OsString,
    sync::Arc,
    time::Instant,
};

use base64::{prelude::BASE64_STANDARD, Engine};
use serde_json::{json, Value};
use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf, allocator::Fourcc,
        renderer::element::memory::MemoryRenderBuffer, session::libseat::LibSeatSession,
    },
    desktop::{space::SpaceElement, PopupManager, Window, WindowSurfaceType},
    input::{pointer::CursorImageStatus, Seat, SeatState},
    output::Output,
    reexports::{
        calloop::{
            channel::{channel, Event as ChannelEvent, Sender},
            generic::Generic,
            EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction,
        },
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason, ObjectId},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle, Resource,
        },
    },
    utils::{Buffer, Logical, Point, Rectangle, Size, Transform, SERIAL_COUNTER},
    wayland::{
        compositor::{send_surface_state, CompositorClientState, CompositorState},
        dmabuf::{DmabufGlobal, DmabufState},
        drm_syncobj::DrmSyncobjState,
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::xdg::{decoration::XdgDecorationState, ToplevelSurface, XdgShellState},
        shm::ShmState,
        socket::ListeningSocketSource,
    },
};

use crate::{
    apps::{self, App},
    bridge::{
        area, Area, AreaExt, Bridge, CompanionEvent, Event, FrameState, Info, Message, Request, Saved, WindowState,
    },
    frame::{self, Chrome, Painted, Part, Shaders},
    grab::Grab,
    wm::{self, Bars, Layout, Rect},
};

pub struct Native {
    pub id: u32,
    pub window: Window,
    pub key: String,
    pub screen: usize,
    pub rect: Option<Rect>,
    pub layout: Layout,
    pub float: Layout,
    pub free: Option<Rect>,
    pub back: Option<Layout>,
    pub minimized: bool,
    pub route: Option<String>,
    pub info: Option<Info>,
    pub max: bool,
    /// Drawn edge to edge with square corners, without a shadow.
    pub square: bool,
    pub fullscreen: bool,
    pub framed: bool,
    pub view: bool,
    pub tint: crate::tint::Tint,
    pub painted: HashMap<u64, Painted>,
    /// When the window committed its first frame.
    pub first_frame: Option<std::time::Instant>,
    /// Whether an app window has said it has drawn what it opens with. App windows' first frames
    /// can be blank, so they aren't shown until then.
    pub ready: bool,
    /// When the window was first shown, which its opening animation starts from.
    pub appeared: Option<std::time::Instant>,
    /// When what the window draws was first shown, which it fades in from.
    pub shown_at: Option<std::time::Instant>,
    /// When the window started shrinking into the dock as it minimized.
    pub collapsing: Option<std::time::Instant>,
    /// Where the window was drawn when it last moved to a new place, and when, so it can glide there.
    pub glide: Option<(Rect, std::time::Instant)>,
    /// When an app window that hadn't taken up its size was last asked again.
    pub nudged: Option<std::time::Instant>,
    /// What the window last showed, kept so it can fade away if the app quits on its own.
    pub last_frame: Vec<
        std::rc::Rc<
            smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<
                smithay::backend::renderer::gles::GlesRenderer,
            >,
        >,
    >,
    /// Where the icon it was opened from is, which its opening animation grows out of.
    pub from: Option<Rect>,
    /// Whether the app picks its window's size while it floats, until it's resized by hand.
    pub natural: bool,
}

impl Native {
    fn new(id: u32, window: Window, key: String) -> Self {
        Self {
            id,
            window,
            key,
            screen: 0,
            rect: None,
            layout: Layout::Default,
            float: Layout::Default,
            free: None,
            back: None,
            minimized: false,
            route: None,
            info: None,
            max: false,
            square: false,
            fullscreen: false,
            framed: false,
            view: false,
            tint: Default::default(),
            painted: HashMap::new(),
            first_frame: None,
            ready: false,
            appeared: None,
            shown_at: None,
            collapsing: None,
            glide: None,
            nudged: None,
            last_frame: Vec::new(),
            from: None,
            natural: false,
        }
    }

    pub fn width(&self) -> wm::Width {
        wm::Width::of(&self.key)
    }

    pub fn sized_by_app(&self) -> bool {
        (self.natural || self.fixed()) && self.layout.loose() && !self.max && !self.fullscreen
    }

    /// Whether the app keeps its window one size, like an updater or a splash screen.
    pub fn fixed(&self) -> bool {
        let Some(toplevel) = self.window.toplevel() else {
            return false;
        };
        smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
            let mut cached = states
                .cached_state
                .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
            let state = cached.current();
            state.min_size.w > 0 && state.min_size.h > 0 && state.min_size == state.max_size
        })
    }

    /// The frame the app's own size needs, once it has drawn.
    pub fn natural_size(&self) -> Option<Size<i32, Logical>> {
        let size = self.window.geometry().size;
        if size.w <= 0 || size.h <= 0 {
            return None;
        }
        Some(if self.framed {
            (size.w, size.h + frame::HEADER).into()
        } else {
            size
        })
    }

    pub fn content(&self) -> Option<Rect> {
        self.rect.map(|rect| {
            if self.headed() {
                frame::content(rect)
            } else {
                rect
            }
        })
    }

    /// Whether it has our title bar now, which it doesn't while full screen.
    pub fn headed(&self) -> bool {
        self.framed && !self.fullscreen
    }

    /// Where the window is drawn now, part of the way through gliding to a new place.
    pub fn displayed(&self) -> Option<Rect> {
        let rect = self.rect?;
        Some(match self.glide {
            Some((from, at)) => glide_between(from, rect, at),
            None => rect,
        })
    }

    pub fn render_location(&self) -> Option<Point<i32, Logical>> {
        self.content()
            .map(|rect| rect.loc - self.window.geometry().loc)
    }

    pub fn shown(&self) -> bool {
        !self.minimized && self.rect.is_some()
    }

    pub fn decorated(&self) -> bool {
        self.info.as_ref().is_some_and(|i| i.decorated)
    }

    fn surface(&self) -> &WlSurface {
        self.window.toplevel().expect("wayland window").wl_surface()
    }

    pub fn configure(&self, output: Option<&Output>) {
        let Some(toplevel) = self.window.toplevel() else {
            return;
        };
        let own = self.sized_by_app();
        let content = self.content();
        if content.is_none() && !own {
            return;
        }
        let (max, fullscreen) = (self.max, self.fullscreen);
        toplevel.with_pending_state(|state| {
            state.size = if own { None } else { content.map(|c| c.size) };
            for (on, flag) in [
                (max, xdg_toplevel::State::Maximized),
                (fullscreen, xdg_toplevel::State::Fullscreen),
            ] {
                if on {
                    state.states.set(flag);
                } else {
                    state.states.unset(flag);
                }
            }
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
        if let (Some(output), Some(content)) = (output, content) {
            self.window
                .output_enter(output, Rectangle::from_size(content.size));
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ClientKind {
    Chromium,
    X11,
    Other,
}

pub struct Departed {
    pub frame: Vec<
        std::rc::Rc<
            smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<
                smithay::backend::renderer::gles::GlesRenderer,
            >,
        >,
    >,
    /// The title bar it had from here, if any.
    pub header: Vec<
        std::rc::Rc<
            smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<
                smithay::backend::renderer::gles::GlesRenderer,
            >,
        >,
    >,
    pub rect: Rect,
    /// Whether it had its background and outline from here.
    pub panel: bool,
    pub tint: crate::tint::Tint,
    pub square: bool,
    /// The part its app drew in, for windows with our frame.
    pub clip: Option<Rect>,
    pub at: std::time::Instant,
}

pub struct Layer {
    pub id: u32,
    pub name: String,
    pub window: Window,
    pub input: Vec<Rect>,
    pub backdrops: Vec<innos_desktop_protocol::Backdrop>,
    /// What it wants blurred from its next frame, and since when.
    next_backdrops: Option<(Vec<innos_desktop_protocol::Backdrop>, std::time::Instant)>,
}

/// How long a layer's blur waits for the frame it was sent ahead of.
const FRAME_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

impl Layer {
    /// Its new frame is here, so the blur that goes with it is shown too.
    pub fn drew(&mut self) {
        if let Some((backdrops, _)) = self.next_backdrops.take() {
            self.backdrops = backdrops;
        }
    }

    /// Shows a blur whose frame never came.
    pub fn catch_up(&mut self) {
        if self.next_backdrops.as_ref().is_some_and(|(_, at)| at.elapsed() >= FRAME_WAIT) {
            self.drew();
        }
    }

    fn rank(&self) -> u8 {
        match self.name.as_str() {
            "control" => 0,
            "bar" => 1,
            _ => 2,
        }
    }
}

const NATIVE_LAYERS: [&str; 3] = ["dock", "bar", "control"];

/// The owner of a title bar loaded ahead of any window, so the next one gets its controls at once.
pub const SPARE: u32 = 0;

pub struct Header {
    pub id: u32,
    pub owner: u32,
    pub window: Window,
    pub input: Vec<Rect>,
    sent: Option<FrameState>,
    /// Whether it has drawn since it was last given a window.
    pub drawn: bool,
    /// When a header that hadn't taken up its window's width was last asked again.
    pub nudged: Option<std::time::Instant>,
    /// What the header last showed, kept so it can fade away with its window.
    pub last_frame: Vec<
        std::rc::Rc<
            smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<
                smithay::backend::renderer::gles::GlesRenderer,
            >,
        >,
    >,
}

enum Pending {
    Window {
        id: u32,
        key: String,
        route: Option<String>,
        saved: Option<Saved>,
        from: Option<Area>,
    },
    Header {
        id: u32,
        owner: u32,
    },
}

#[derive(Clone, Copy, PartialEq)]
pub enum Target {
    Home,
    Layer(u32),
    Native(u32),
    Frame(u32, Part),
}

pub type Hit = (Target, Option<(WlSurface, Point<f64, Logical>)>);

pub struct Wallpaper {
    pub buffer: MemoryRenderBuffer,
    pub size: Size<i32, Buffer>,
}

pub struct State {
    pub start: Instant,
    pub display: DisplayHandle,
    pub socket: OsString,
    pub signal: LoopSignal,
    pub outputs: Vec<Output>,
    pub home_window: Option<Window>,
    pub ui_client: Option<ClientId>,
    pub natives: Vec<Native>,
    pub layers: Vec<Layer>,
    pub headers: Vec<Header>,
    pub home: String,
    pub x11: Option<String>,
    pub grab: Option<Grab>,
    pub preview: Option<Rect>,
    pub decorations: HashMap<ObjectId, bool>,
    /// Surfaces whose apps asked to draw their own title bar, or none.
    pub asked_own: std::collections::HashSet<ObjectId>,
    clients: HashMap<smithay::reexports::wayland_server::backend::ClientId, ClientKind>,
    pub kde_decoration_state: smithay::wayland::shell::kde::decoration::KdeDecorationState,
    next_id: u32,
    pub(crate) bridge: Bridge,
    pub(crate) native_bridge: Option<Bridge>,
    pub native_client: Option<ClientId>,
    pub native_child: Option<std::process::Child>,
    pub native_failures: u32,
    pub native_runs: u64,
    pub(crate) look: Option<innos_desktop_protocol::Look>,
    wanted_layers: Vec<String>,
    pub dirty: bool,
    /// Draws a screen now, rather than at its next tick.
    pub redraw: Option<std::rc::Rc<dyn Fn(&mut State, &Output)>>,
    /// Looks again at which screens are plugged in and which of them to use.
    pub rescan: Option<std::rc::Rc<dyn Fn(&mut State)>>,
    pub lid_closed: bool,
    redraw_queued: bool,
    /// Where each window's button in the dock is, by window id.
    pub dock_spots: HashMap<u32, Rect>,
    /// Windows whose apps quit on their own, fading away from their last frame.
    pub departed: Vec<Departed>,
    pub import_dmabuf: Option<Box<dyn Fn(&Dmabuf) -> bool>>,
    pub session: Option<LibSeatSession>,
    pub syncobj: Option<DrmSyncobjState>,
    pub handle: LoopHandle<'static, State>,
    pub cursor: CursorImageStatus,
    pub cursor_image: Option<crate::cursor::Cursor>,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    pub wallpaper: Option<Wallpaper>,
    pub chrome: Option<Chrome>,
    pub shaders: Option<Shaders>,
    pub last_header: Option<(u32, Instant)>,
    pending_views: VecDeque<Pending>,
    pub(crate) apps: Vec<App>,
    installer: Sender<(bool, u64, Result<Value, String>)>,
    unlocks: Sender<(bool, u64, Result<(), String>)>,
    pub locked: bool,
    /// Whether the top bar is shown over a full screen window.
    pub reveal: bool,
    pub blur: crate::blur::Blur,
    /// Where windows are drawn tiny to find their color.
    pub strip: Option<smithay::backend::renderer::gles::GlesTexture>,
    pub settings: crate::settings::Settings,
    pub(crate) pickers: crate::picker::Pickers,
    pub(crate) confirms: crate::confirm::Confirms,
    pub(crate) confined: crate::confine::Confined,
    /// The window last given the keyboard, which may be under a question.
    active: Option<u32>,
    pub(crate) portal: crate::portal::Portal,
    pub(crate) companion: crate::companion::Companion,
    pub(crate) clipboard: crate::clipboard::Clipboard,
    pub(crate) pins: Vec<innos_desktop_protocol::Pin>,
    /// Keys whose press went to the app as Ctrl+key, so their release does too.
    pub(crate) remapped: std::collections::HashSet<smithay::input::keyboard::Keycode>,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    _decoration_state: XdgDecorationState,
    pub shm_state: ShmState,
    _output_state: OutputManagerState,
    _viewporter: smithay::wayland::viewporter::ViewporterState,
    _relative_pointer: smithay::wayland::relative_pointer::RelativePointerManagerState,
    _pointer_constraints: smithay::wayland::pointer_constraints::PointerConstraintsState,
    pub pacing: crate::pacing::Pacing,
    pub inhibit: crate::inhibit::Inhibit,
    pub leasing: Option<crate::lease::Leasing>,
    pub color: crate::hdr::Color,
    pub highlight: Option<(String, [f32; 4], std::time::Instant)>,
    pub seat_state: SeatState<State>,
    pub data_device_state: DataDeviceState,
    pub popups: PopupManager,
    pub seat: Seat<State>,
}

impl State {
    pub fn new(
        event_loop: &EventLoop<'static, State>,
        display: Display<State>,
        bridge: std::os::unix::net::UnixStream,
    ) -> Result<Self, Box<dyn Error>> {
        let dh = display.handle();
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&dh, "seat0");
        let layout = keyboard_layout();
        seat.add_keyboard(
            smithay::input::keyboard::XkbConfig {
                layout: &layout,
                ..Default::default()
            },
            200,
            25,
        )
        .or_else(|_| seat.add_keyboard(Default::default(), 200, 25))?;
        seat.add_pointer();

        let listener = ListeningSocketSource::new_auto()?;
        let socket = listener.socket_name().to_os_string();
        let handle = event_loop.handle();
        handle.insert_source(listener, |stream, _, state| {
            if let Err(e) = state
                .display
                .insert_client(stream, Arc::new(ClientState::default()))
            {
                tracing::warn!("rejected client: {e}");
            }
        })?;
        handle.insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, state| {
                unsafe { display.get_mut().dispatch_clients(state)? };
                Ok(PostAction::Continue)
            },
        )?;

        let bridge = Bridge::new(bridge)?;
        handle.insert_source(
            Generic::new(bridge.source()?, Interest::READ, Mode::Level),
            |_, _, state| {
                state.on_bridge(false);
                Ok(PostAction::Continue)
            },
        )?;

        let (installer, replies) = channel();
        handle.insert_source(replies, |event, _, state| {
            if let ChannelEvent::Msg((native, seq, result)) = event {
                if let Some(bridge) = state.bridge_for(native) {
                    bridge.reply(seq, result);
                }
                state.flush();
            }
        })?;

        let (passwords, checked) = channel::<crate::confirm::Checked>();
        handle.insert_source(checked, |event, _, state| {
            if let ChannelEvent::Msg(checked) = event {
                state.password_checked(checked);
            }
        })?;

        let (unlocks, checked) = channel::<(bool, u64, Result<(), String>)>();
        handle.insert_source(checked, |event, _, state| {
            if let ChannelEvent::Msg((native, seq, result)) = event {
                if result.is_ok() {
                    state.set_locked(false);
                }
                if let Some(bridge) = state.bridge_for(native) {
                    bridge.reply(seq, result.map(|()| Value::Null));
                }
                state.flush();
            }
        })?;

        let kde_decoration_state = smithay::wayland::shell::kde::decoration::KdeDecorationState::new::<Self>(
            &dh,
            smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode::Server,
        );
        Ok(Self {
            start: Instant::now(),
            compositor_state: CompositorState::new::<Self>(&dh),
            xdg_shell_state: XdgShellState::new::<Self>(&dh),
            _decoration_state: XdgDecorationState::new::<Self>(&dh),
            shm_state: ShmState::new::<Self>(&dh, vec![]),
            _output_state: OutputManagerState::new_with_xdg_output::<Self>(&dh),
            _viewporter: smithay::wayland::viewporter::ViewporterState::new::<Self>(&dh),
            _relative_pointer: smithay::wayland::relative_pointer::RelativePointerManagerState::new::<
                Self,
            >(&dh),
            _pointer_constraints: {
                crate::tearing::init(&dh);
                smithay::wayland::pointer_constraints::PointerConstraintsState::new::<Self>(&dh)
            },
            pacing: crate::pacing::Pacing::new(&dh),
            inhibit: crate::inhibit::Inhibit::new(&dh, event_loop.handle()),
            leasing: None,
            color: crate::hdr::Color::new(&dh),
            highlight: None,
            data_device_state: DataDeviceState::new::<Self>(&dh),
            popups: PopupManager::default(),
            seat_state,
            seat,
            display: dh,
            socket,
            signal: event_loop.get_signal(),
            outputs: Vec::new(),
            home_window: None,
            ui_client: None,
            natives: Vec::new(),
            layers: Vec::new(),
            headers: Vec::new(),
            home: String::new(),
            x11: None,
            grab: None,
            preview: None,
            decorations: HashMap::new(),
            asked_own: Default::default(),
            clients: HashMap::new(),
            kde_decoration_state,
            next_id: 1,
            bridge,
            native_bridge: None,
            native_client: None,
            native_child: None,
            native_failures: 0,
            native_runs: 0,
            look: None,
            wanted_layers: Vec::new(),
            dirty: false,
            dock_spots: HashMap::new(),
            departed: Vec::new(),
            import_dmabuf: None,
            session: None,
            syncobj: None,
            handle: event_loop.handle(),
            cursor: CursorImageStatus::default_named(),
            cursor_image: None,
            dmabuf_state: DmabufState::new(),
            dmabuf_global: None,
            wallpaper: None,
            chrome: None,
            shaders: None,
            last_header: None,
            pending_views: VecDeque::new(),
            apps: apps::scan(),
            installer,
            unlocks,
            locked: false,
            reveal: false,
            redraw: None,
            rescan: None,
            lid_closed: false,
            redraw_queued: false,
            blur: Default::default(),
            strip: None,
            settings: Default::default(),
            remapped: Default::default(),
            pickers: Default::default(),
            confirms: crate::confirm::Confirms::new(passwords),
            confined: Default::default(),
            active: None,
            portal: Default::default(),
            companion: Default::default(),
            clipboard: crate::clipboard::Clipboard::new(&handle),
            pins: crate::pins::load(),
        })
    }

    pub fn flush(&mut self) {
        self.follow_windows();
        if std::mem::take(&mut self.dirty) {
            let snapshot = self.snapshot();
            self.bridge.event(&snapshot);
            if let Some(native) = self.native_bridge.as_mut() {
                native.event(&snapshot);
            }
            for index in 0..self.headers.len() {
                let Some(state) = self.frame_state(self.headers[index].owner) else {
                    continue;
                };
                if self.headers[index].sent.as_ref() != Some(&state) {
                    self.bridge
                        .event_for(self.headers[index].id, &Event::Frame(state.clone()));
                    self.headers[index].sent = Some(state);
                }
            }
        }
        if let Err(e) = self.bridge.flush() {
            tracing::error!("home view went away: {e}");
            self.signal.stop();
        }
        if let Some(Err(e)) = self.native_bridge.as_mut().map(Bridge::flush) {
            tracing::error!("native UI went away: {e}");
            self.drop_native();
        }
        self.flush_portal();
        self.flush_companion();
    }

    pub fn attach_native(
        &mut self,
        client: ClientId,
        stream: std::os::unix::net::UnixStream,
    ) -> std::io::Result<()> {
        let bridge = Bridge::new(stream)?;
        let source = bridge.source()?;
        self.handle
            .insert_source(
                Generic::new(source, Interest::READ, Mode::Level),
                |_, _, state| {
                    state.on_bridge(true);
                    Ok(if state.native_bridge.is_some() {
                        PostAction::Continue
                    } else {
                        PostAction::Remove
                    })
                },
            )
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        self.native_bridge = Some(bridge);
        self.native_client = Some(client);
        Ok(())
    }

    pub(crate) fn drop_native(&mut self) {
        self.native_bridge = None;
        if let Some(client) = self.native_client.take() {
            self.display.backend_handle().kill_client(
                client,
                smithay::reexports::wayland_server::backend::DisconnectReason::ConnectionClosed,
            );
        }
        self.layers.clear();
        self.dirty = true;
        if let Some(mut child) = self.native_child.take() {
            let _ = child.kill();
            match child.wait() {
                Ok(status) => tracing::error!(%status, "innos-desktop-ui exited"),
                Err(error) => tracing::error!(%error, "couldn't collect innos-desktop-ui"),
            }
        }
        self.native_failures += 1;
        if self.native_failures > 8 {
            tracing::error!("innos-desktop-ui keeps failing; giving up on the dock and top bar");
            return;
        }
        let wait = std::time::Duration::from_secs(u64::from(self.native_failures).min(10));
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(wait);
        let _ = self.handle.insert_source(timer, |_, _, state| {
            crate::start_native(state);
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
    }

    pub(crate) fn bridge_for(&mut self, native: bool) -> Option<&mut Bridge> {
        if native {
            self.native_bridge.as_mut()
        } else {
            Some(&mut self.bridge)
        }
    }

    fn on_bridge(&mut self, native: bool) {
        let Some(bridge) = self.bridge_for(native) else {
            return;
        };
        match bridge.read::<Request>() {
            Ok(Some(requests)) => {
                for Message { seq, view, request } in requests {
                    if let Ok(Request::Installer { request }) = &request {
                        let request = request.clone();
                        if native {
                            std::thread::spawn(move || drop(crate::diskd::ask(&request)));
                            if let Some(bridge) = self.bridge_for(true) {
                                bridge.reply(seq, Ok(Value::Null));
                            }
                        } else {
                            let installer = self.installer.clone();
                            std::thread::spawn(move || {
                                drop(installer.send((false, seq, crate::diskd::ask(&request))))
                            });
                        }
                        continue;
                    }
                    if let Ok(Request::Unlock { password }) = &request {
                        if self.locked {
                            let (password, unlocks) = (password.clone(), self.unlocks.clone());
                            std::thread::spawn(move || {
                                drop(unlocks.send((native, seq, crate::innos::unlock(&password))))
                            });
                        } else if let Some(bridge) = self.bridge_for(native) {
                            bridge.reply(seq, Ok(Value::Null));
                        }
                        continue;
                    }
                    let request = match request {
                        Ok(Request::PairPhone { on: true }) => {
                            let (app, reason) = ("Settings".into(), "Show a code that pairs a phone?".into());
                            self.confirm(crate::confirm::Asker::Pairing { native, seq }, app, reason);
                            continue;
                        }
                        Ok(Request::Confirm { app, reason }) => {
                            self.confirm(crate::confirm::Asker::Bridge { native, seq }, app, reason);
                            continue;
                        }
                        Ok(Request::AllowService { app, more }) => {
                            self.allow_service(crate::confirm::Asker::Bridge { native, seq }, &app, more);
                            continue;
                        }
                        Ok(Request::Confirmed { id, username, password }) => {
                            self.confirmed(native, seq, id, username, password);
                            continue;
                        }
                        Ok(Request::SignOutPhone { key }) => {
                            self.sign_out_phone(native, seq, key);
                            continue;
                        }
                        other => other,
                    };
                    if let Ok(Request::PickFiles(pick)) = request {
                        let parent = view
                            .map(|v| self.owner(v))
                            .filter(|w| self.native(*w).is_some())
                            .or_else(|| self.focused_window());
                        self.start_pick(crate::picker::Asker::Bridge { native, seq }, pick, parent);
                        continue;
                    }
                    if let Some(start) = request.as_ref().ok().and_then(|r| self.starts_confined(r))
                    {
                        self.start_confined(start, crate::confine::Opener { native, seq });
                        continue;
                    }
                    if let Some(work) = request
                        .as_ref()
                        .ok()
                        .and_then(|r| crate::settings::slow(r).or_else(|| self.permissions_work(r)))
                    {
                        let replies = self.installer.clone();
                        std::thread::spawn(move || drop(replies.send((native, seq, work()))));
                        continue;
                    }
                    let result = request.and_then(|request| self.handle(view, request));
                    if let Some(bridge) = self.bridge_for(native) {
                        bridge.reply(seq, result);
                    }
                }
                self.flush();
            }
            Ok(None) if native => {
                tracing::error!("native UI closed its bridge");
                self.drop_native();
            }
            Ok(None) => {
                tracing::error!("home view closed the bridge");
                crate::view_failed();
                self.signal.stop();
            }
            Err(e) if native => {
                tracing::error!("native bridge read failed: {e}");
                self.drop_native();
            }
            Err(e) => {
                tracing::error!("bridge read failed: {e}");
                crate::view_failed();
                self.signal.stop();
            }
        }
    }

    pub(crate) fn app_named(&mut self, id: &str) -> Option<String> {
        if self.apps.is_empty() {
            self.apps = apps::scan();
        }
        self.apps.iter().find(|a| a.id.trim_end_matches(".desktop") == id).map(|a| a.name.clone())
    }

    pub(crate) fn app_for(&mut self, file: &std::path::Path) -> Option<&App> {
        if self.apps.is_empty() {
            self.apps = apps::scan();
        }
        crate::settings::defaults::app_for(&crate::pins::mime_of(file), &self.apps)
    }

    fn frame_state(&self, owner: u32) -> Option<FrameState> {
        let native = self.native(owner)?;
        let info = native.info.as_ref();
        let app = info
            .and_then(|i| i.app_id.as_deref())
            .and_then(|app_id| self.apps.iter().find(|a| a.matches(app_id)));
        Some(FrameState {
            title: info.and_then(|i| i.title.clone()),
            app_id: info.and_then(|i| i.app_id.clone()),
            app: app.map(|a| a.id.clone()),
            name: app.map(|a| a.name.clone()),
            max: native.max,
            square: native.square,
            fullscreen: native.fullscreen,
            focused: self.focused_window() == Some(owner),
            child: native
                .window
                .toplevel()
                .is_some_and(|t| t.parent().is_some()),
            tint: native.tint.color(),
        })
    }

    fn owner(&self, view: u32) -> u32 {
        self.headers
            .iter()
            .find(|h| h.id == view)
            .map_or(view, |h| h.owner)
    }

    fn target(&self, from: Option<u32>, id: Option<u32>) -> Result<u32, String> {
        let from = from.map(|f| self.owner(f));
        let id = id
            .or(from.filter(|f| self.native(*f).is_some()))
            .ok_or("no window given")?;
        self.native(id)
            .map(|n| n.id)
            .ok_or_else(|| "no such window".into())
    }

    fn handle(&mut self, from: Option<u32>, request: Request) -> Result<Value, String> {
        match request {
            Request::Ping => return Ok(json!("pong")),
            Request::Windows => {
                return serde_json::to_value(self.snapshot()).map_err(|e| e.to_string())
            }
            Request::System => {
                let gpu = std::fs::read_to_string("/run/innos/gpu")
                    .ok()
                    .map(|s| s.trim().to_owned());
                let nvidia_setup = std::path::Path::new("/run/innos/nvidia-setup").exists();
                let disk_not_sealed = std::fs::read_to_string("/run/innos/disk-not-sealed")
                    .ok()
                    .map(|s| s.trim().to_owned());
                let update_didnt_start = std::fs::read_to_string("/run/innos/update-didnt-start")
                    .ok()
                    .map(|s| s.trim().to_owned());
                let live = std::fs::read_to_string("/proc/cmdline")
                    .is_ok_and(|c| c.split_whitespace().any(|a| a == "boot=live"));
                let greeter_unit = std::env::var_os("INNOS_DESKTOP_GREETER").is_some();
                let greeter = !live && greeter_unit;
                let live_token = crate::innos::session_token(greeter_unit, live);
                let can_lock = crate::innos::can_unlock();
                return Ok(
                    json!({ "gpu": gpu, "nvidia_setup": nvidia_setup, "disk_not_sealed": disk_not_sealed, "update_didnt_start": update_didnt_start, "live_token": live_token, "live": live, "welcome": greeter, "greeter": greeter, "home": self.home, "look": self.look, "keyboard": keyboard_layout(), "can_lock": can_lock, "locked": self.locked }),
                );
            }
            Request::Apps => {
                self.apps = apps::scan();
                crate::links::publish(&self.apps);
                self.dirty = true;
                return serde_json::to_value(&self.apps).map_err(|e| e.to_string());
            }
            Request::Launch { id } => {
                let app = self.apps.iter().find(|a| a.id == id).ok_or("no such app")?;
                let hdr = self.hdr_on();
                app.launch(&self.socket, self.x11.as_deref(), hdr)?;
            }
            Request::Open {
                key,
                url,
                route,
                state,
                from,
            } => return Ok(self.open(key, url, route, state, from)),
            Request::OpenLayer { name } => {
                if !NATIVE_LAYERS.contains(&name.as_str()) {
                    return Err(format!("no layer called {name}"));
                }
                if !self.wanted_layers.contains(&name) {
                    self.wanted_layers.push(name.clone());
                }
                return Ok(json!(self
                    .layers
                    .iter()
                    .find(|l| l.name == name)
                    .map_or(0, |l| l.id)));
            }
            Request::DockSpots { spots } => {
                self.dock_spots = spots.into_iter().map(|s| (s.id, s.area.rect())).collect();
            }
            Request::Ready => {
                if let Some(native) =
                    from.and_then(|id| self.natives.iter_mut().find(|n| n.id == id))
                {
                    native.ready = true;
                }
            }
            Request::Focus {
                id: Some(id),
                from: icon,
            } => {
                let id = self.target(from, Some(id))?;
                self.raise_from(id, icon);
            }
            Request::Focus { id: None, .. } => self.focus(Target::Home),
            Request::Close { id } => self.close(self.target(from, id)?),
            Request::Minimize { id } => self.minimize(self.target(from, id)?),
            Request::Maximize { id } => self.toggle_max(self.target(from, id)?),
            Request::Fullscreen { id } => {
                let id = self.target(from, id)?;
                let on = self.native(id).is_some_and(|n| !n.fullscreen);
                self.set_fullscreen(id, on);
            }
            Request::Restore { id } => {
                let id = self.target(from, id)?;
                self.change(id, |n| {
                    n.layout = n.float;
                    n.back = None;
                    n.fullscreen = false;
                });
            }
            Request::Snap { id, layout } => {
                let id = self.target(from, id)?;
                self.snap(id, layout);
            }
            Request::Move | Request::Resize { .. } => {
                let id = self.target(from, None)?;
                let Some(at) = self
                    .seat
                    .get_pointer()
                    .filter(|p| p.is_grabbed())
                    .map(|p| p.current_location())
                else {
                    return Ok(Value::Null);
                };
                match request {
                    Request::Resize { edges } => {
                        if let Some(edges) = parse_edges(&edges) {
                            self.start_resize(id, edges, at);
                        }
                    }
                    _ => self.start_move(id, at),
                }
            }
            Request::Route { route } => {
                let id = self.target(from, None)?;
                if let Some(native) = self.natives.iter_mut().find(|n| n.id == id) {
                    native.route = Some(route);
                    self.dirty = true;
                }
            }
            Request::Input { rects } => {
                let rects: Vec<Rect> = rects.into_iter().map(Area::rect).collect();
                if let Some(header) = self.headers.iter_mut().find(|h| Some(h.id) == from) {
                    header.input = rects;
                } else {
                    let layer = self
                        .layers
                        .iter_mut()
                        .find(|l| Some(l.id) == from)
                        .ok_or("only a layer has an input region")?;
                    layer.input = rects;
                }
            }
            Request::Installer { .. } => {
                return Err("the installer answers on its own thread".into())
            }
            Request::Lock => self.lock()?,
            Request::Unlock { .. } => return Err("unlocking answers on its own thread".into()),
            Request::PickFiles(_) => return Err("the picker answers once it's closed".into()),
            Request::Picked { id, paths, filter } => {
                self.finish_pick(
                    id,
                    paths.map(|paths| innos_desktop_protocol::Picked { paths, filter }),
                );
            }
            Request::EndApp { app } => self.end_app(&app),
            Request::Permit { id, allow } => self.answer_permission(id, Some(allow)),
            Request::Fit { id, height } => self.fit_question(id, height),
            Request::Pins => return serde_json::to_value(&self.pins).map_err(|e| e.to_string()),
            Request::AddPin { pin, at } => {
                if crate::pins::add(&mut self.pins, pin, at) {
                    self.pins_changed()?;
                }
            }
            Request::RemovePin { pin } => {
                if crate::pins::remove(&mut self.pins, &pin) {
                    self.pins_changed()?;
                }
            }
            Request::DropOnDock { paths, apps } => {
                use innos_desktop_protocol::{Dropped, Pin};
                let Some(at) = self.seat.get_pointer().map(|p| p.current_location()) else {
                    return Ok(json!(Dropped::Elsewhere));
                };
                let origin = self
                    .screen(0)
                    .map_or_else(Point::default, |(area, ..)| area.loc);
                let over = self
                    .layers
                    .iter()
                    .find(|l| l.name == "dock" && self.layer_shown(l))
                    .is_some_and(|dock| {
                        dock.input
                            .iter()
                            .any(|r| Rectangle::new(r.loc + origin, r.size).to_f64().contains(at))
                    });
                if !over {
                    let home = !self.locked && matches!(self.under(at), Some((Target::Home, _)));
                    let at = at - origin.to_f64();
                    return Ok(json!(if home {
                        Dropped::Home { x: at.x as f32, y: at.y as f32 }
                    } else {
                        Dropped::Elsewhere
                    }));
                }
                let mut changed = false;
                let files = paths.into_iter().map(|path| Pin::File { path, mime: String::new() });
                for pin in files.chain(apps.into_iter().map(|key| Pin::App { key })) {
                    changed |= crate::pins::add(&mut self.pins, pin, None);
                }
                if changed {
                    self.pins_changed()?;
                }
                return Ok(json!(Dropped::Dock));
            }
            Request::Phones => return serde_json::to_value(self.phones()).map_err(|e| e.to_string()),
            Request::PairPhone { on: false } => {
                self.cancel_pairing();
                self.tell_companion(&CompanionEvent::Pair { on: false })?
            }
            Request::PairPhone { on: true }
            | Request::SignOutPhone { .. }
            | Request::Confirm { .. }
            | Request::AllowService { .. }
            | Request::Confirmed { .. } => return Err("that answers later".into()),
            Request::ForgetPhone { id } => self.tell_companion(&CompanionEvent::Forget { id })?,
            Request::AllowPhone { id, reads } => self.tell_companion(&CompanionEvent::Allow { id, reads })?,
            Request::SeenPhone { id } => self.tell_companion(&CompanionEvent::Seen { id })?,
            Request::OpenFile { path } => {
                let local =
                    crate::pins::local(&path).ok_or("that isn't a path on this computer")?;
                if !local.exists() {
                    return Err(format!("{} isn't there anymore", local.display()));
                }
                let hdr = self.hdr_on();
                let Some(app) = self.app_for(&local).cloned() else {
                    return Ok(json!(false));
                };
                app.open(&self.socket, self.x11.as_deref(), hdr, &local)?;
                return Ok(json!(true));
            }
            Request::Displays
            | Request::SetDisplay { .. }
            | Request::SetLayout { .. }
            | Request::HighlightDisplay { .. }
            | Request::Pointer
            | Request::SetPointer { .. }
            | Request::Keys
            | Request::SetKeys { .. } => {
                return self.settings_request(request);
            }
            Request::Clipboard
            | Request::ClipboardUse { .. }
            | Request::ClipboardPin { .. }
            | Request::ClipboardRemove { .. }
            | Request::ClipboardClear
            | Request::ClipboardImage { .. } => return self.clipboard_request(request),
            Request::Brightness
            | Request::SetBrightness { .. }
            | Request::Sound
            | Request::SetSound { .. }
            | Request::DefaultApps
            | Request::SetDefaultApp { .. }
            | Request::Permissions
            | Request::SetPermission { .. }
            | Request::ForgetApp { .. } => {
                return Err("that's answered on its own thread".into());
            }
            Request::Frame => {
                let owner = self
                    .headers
                    .iter()
                    .find(|h| Some(h.id) == from)
                    .ok_or("only a window header can ask for that")?
                    .owner;
                return serde_json::to_value(self.frame_state(owner)).map_err(|e| e.to_string());
            }
            Request::Keyboard { take: true } if self.headers.iter().any(|h| Some(h.id) == from) => {
            }
            Request::Keyboard { take: true } => {
                let id = self
                    .layers
                    .iter()
                    .find(|l| Some(l.id) == from)
                    .ok_or("only a layer can take the keyboard")?
                    .id;
                self.focus(Target::Layer(id));
            }
            Request::Keyboard { take: false } => self.focus_top(),
            Request::KeyboardLayout { layout } => {
                if layout.is_empty()
                    || layout.len() > 12
                    || !layout
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                {
                    return Err("that isn't a keyboard layout".into());
                }
                let keyboard = self.seat.get_keyboard().ok_or("no keyboard")?;
                keyboard
                    .set_xkb_config(
                        self,
                        smithay::input::keyboard::XkbConfig {
                            layout: &layout,
                            ..Default::default()
                        },
                    )
                    .map_err(|e| format!("couldn't use {layout}: {e:?}"))?;
            }
            Request::Wallpaper { image } => self.wallpaper = Some(decode_wallpaper(&image)?),
            Request::Appearance { dark } => self.bridge.event(&Event::Appearance { dark }),
            Request::Backdrops { backdrops } => {
                let layer = self
                    .layers
                    .iter_mut()
                    .find(|l| Some(l.id) == from)
                    .ok_or("only a layer has backdrops")?;
                layer.next_backdrops = Some((backdrops, std::time::Instant::now()));
            }
            Request::Chrome {
                panel,
                border,
                look,
            } => {
                if let (Some(look), Some(native)) = (&look, self.native_bridge.as_mut()) {
                    if self.look.as_ref() != Some(look) {
                        native.event(&Event::Look(look.clone()));
                    }
                }
                if let Some(look) = &look {
                    if self.look.as_ref().is_none_or(|old| old.dark != look.dark) {
                        crate::appearance::apply(look.dark);
                    }
                }
                if look.is_some() {
                    self.look = look;
                }
                self.chrome = Some(Chrome { panel, border });
                self.refresh_frames();
            }
        }
        Ok(Value::Null)
    }

    fn next(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn pins_changed(&mut self) -> Result<(), String> {
        let event = Event::Pins {
            pins: self.pins.clone(),
        };
        self.bridge.event(&event);
        if let Some(native) = self.native_bridge.as_mut() {
            native.event(&event);
        }
        crate::pins::save(&self.pins)
    }

    pub(crate) fn open(
        &mut self,
        key: String,
        url: String,
        route: Option<String>,
        saved: Option<Saved>,
        from: Option<Area>,
    ) -> Value {
        if let Some((id, view, current)) = self
            .natives
            .iter()
            .find(|n| n.key == key)
            .map(|n| (n.id, n.view, n.route.clone()))
        {
            self.raise_from(id, from);
            if let (true, Some(route)) = (view, route) {
                if Some(&route) != current.as_ref() {
                    self.bridge.event_for(id, &Event::Route { route });
                }
            }
            return json!(id);
        }
        if let Some(id) = self.pending_views.iter().find_map(|p| match p {
            Pending::Window { id, key: k, .. } if *k == key => Some(*id),
            _ => None,
        }) {
            return json!(id);
        }
        let id = self.next();
        self.bridge
            .command(json!({ "type": "open", "id": id, "url": url, "layer": false }));
        tracing::info!(id, ?from, "opening app window");
        self.pending_views.push_back(Pending::Window {
            id,
            key,
            route,
            saved,
            from,
        });
        json!(id)
    }

    /// Asks a window's app to close it. It fades away from its last frame once it's gone, so an
    /// app that asks first, like about unsaved changes, simply stays.
    pub(crate) fn close(&mut self, id: u32) {
        let Some(native) = self.native(id) else {
            return;
        };
        if native.view {
            self.bridge.command(json!({ "type": "close", "id": id }));
        } else {
            native.window.toplevel().unwrap().send_close();
        }
    }

    pub fn native(&self, id: u32) -> Option<&Native> {
        self.natives.iter().find(|n| n.id == id)
    }

    pub fn output_size(&self) -> Option<Size<i32, Logical>> {
        self.outputs.first().and_then(logical_size)
    }

    pub fn screen(&self, index: usize) -> Option<(Rect, Bars, &Output)> {
        let index = if index < self.outputs.len() { index } else { 0 };
        let output = self.outputs.get(index)?;
        let area = Rectangle::new(output.current_location(), logical_size(output)?);
        Some((
            area,
            if index == 0 { Bars::MAIN } else { Bars::NONE },
            output,
        ))
    }

    pub fn screen_at(&self, at: Point<f64, Logical>) -> usize {
        let areas: Vec<Rect> = (0..self.outputs.len())
            .filter_map(|i| self.screen(i).map(|(area, ..)| area))
            .collect();
        areas
            .iter()
            .position(|area| area.to_f64().contains(at))
            .unwrap_or_else(|| {
                let distance = |area: &Rect| {
                    let r = area.to_f64();
                    let dx = (r.loc.x - at.x).max(at.x - (r.loc.x + r.size.w)).max(0.0);
                    let dy = (r.loc.y - at.y).max(at.y - (r.loc.y + r.size.h)).max(0.0);
                    dx * dx + dy * dy
                };
                (0..areas.len())
                    .min_by(|a, b| distance(&areas[*a]).total_cmp(&distance(&areas[*b])))
                    .unwrap_or(0)
            })
    }

    pub fn keep_on_screen(&self, at: Point<f64, Logical>) -> Point<f64, Logical> {
        let Some((area, ..)) = self.screen(self.screen_at(at)) else {
            return at;
        };
        let r = area.to_f64();
        (
            at.x.clamp(r.loc.x, r.loc.x + r.size.w - 1.0),
            at.y.clamp(r.loc.y, r.loc.y + r.size.h - 1.0),
        )
            .into()
    }

    pub(crate) fn pointer_screen(&self) -> usize {
        self.seat
            .get_pointer()
            .map_or(0, |p| self.screen_at(p.current_location()))
    }

    pub fn is_ui_client(&self, surface: &WlSurface) -> bool {
        self.ui_client
            .as_ref()
            .is_some_and(|ui| surface.client().is_some_and(|client| &client.id() == ui))
    }

    fn fullscreen(&self, toplevel: &ToplevelSurface) -> Window {
        let size = self.output_size();
        toplevel.with_pending_state(|state| {
            state.size = size;
            state.states.set(xdg_toplevel::State::Fullscreen);
            state.states.set(xdg_toplevel::State::Activated);
        });
        let window = Window::new_wayland_window(toplevel.clone());
        if let (Some(output), Some(size)) = (self.outputs.first(), size) {
            window.output_enter(output, Rectangle::from_size(size));
        }
        window
    }

    pub fn layers_front_first(&self) -> Vec<&Layer> {
        let mut layers: Vec<&Layer> = self
            .layers
            .iter()
            .rev()
            .filter(|l| self.layer_shown(l))
            .collect();
        layers.sort_by_key(|l| l.rank());
        layers
    }

    pub fn layer_shown(&self, layer: &Layer) -> bool {
        if !self.wanted_layers.contains(&layer.name) {
            return false;
        }
        if !self.covered() {
            return true;
        }
        let focused = self.seat.get_keyboard().and_then(|k| k.current_focus());
        let has_keys = layer
            .window
            .toplevel()
            .is_some_and(|t| focused.as_ref() == Some(t.wl_surface()));
        has_keys || (self.reveal && matches!(layer.name.as_str(), "bar" | "control"))
    }

    /// Shows a full screen window's new frame as soon as it's drawn, so games aren't held to the
    /// screen's ticks, which matters most with a variable refresh rate.
    pub fn committed_fullscreen(&mut self, root: &WlSurface) {
        let Some(index) = self
            .natives
            .iter()
            .position(|n| n.fullscreen && n.surface() == root)
        else {
            return;
        };
        if self.redraw_queued || self.redraw.is_none() {
            return;
        }
        let Some(output) = self.output_of(index) else {
            return;
        };
        self.redraw_queued = true;
        self.handle.insert_idle(move |state| {
            state.redraw_queued = false;
            if let Some(redraw) = state.redraw.clone() {
                redraw(state, &output);
            }
        });
    }

    /// Whether a full screen window is in front on the screen with the top bar and dock.
    pub fn covered(&self) -> bool {
        let primary = |n: &&Native| n.screen == 0 || n.screen >= self.outputs.len();
        !self.locked
            && self
                .natives
                .iter()
                .rev()
                .filter(|n| n.shown())
                .find(primary)
                .is_some_and(|n| n.fullscreen)
    }

    /// Shows the top bar over a full screen window while the pointer is at the top of the screen.
    pub fn update_reveal(&mut self, at: Point<f64, Logical>) {
        let Some((area, ..)) = self.screen(0) else {
            return;
        };
        let local = at - area.loc.to_f64();
        let near = |l: &Layer| {
            matches!(l.name.as_str(), "bar" | "control")
                && l.input.iter().any(|r| r.to_f64().contains(local))
        };
        let reveal = self.covered()
            && area.to_f64().contains(at)
            && (local.y < 1.0
                || (self.reveal
                    && (local.y < (wm::TOP + 8) as f64 || self.layers.iter().any(near))));
        if reveal != self.reveal {
            self.reveal = reveal;
            self.dirty = true;
        }
    }

    fn is_native_client(&self, surface: &WlSurface) -> bool {
        self.native_client.as_ref().is_some_and(|native| {
            surface
                .client()
                .is_some_and(|client| &client.id() == native)
        })
    }

    pub fn add_toplevel(&mut self, toplevel: ToplevelSurface) {
        if self.is_native_client(toplevel.wl_surface()) {
            let id = self.next();
            let window = self.fullscreen(&toplevel);
            self.layers.push(Layer {
                id,
                name: String::new(),
                window,
                input: Vec::new(),
                backdrops: Vec::new(),
                next_backdrops: None,
            });
            return;
        }
        if !self.is_ui_client(toplevel.wl_surface()) {
            let id = self.next();
            let mut native = Native::new(
                id,
                Window::new_wayland_window(toplevel),
                format!("surface/{id}"),
            );
            native.natural = true;
            self.insert(native, None);
            return;
        }
        if self.home_window.is_none() {
            let surface = toplevel.wl_surface().clone();
            self.home_window = Some(self.fullscreen(&toplevel));
            if self.focused_window().is_none() {
                self.set_keyboard_focus(Some(surface));
            }
            return;
        }
        match self.pending_views.pop_front() {
            None => toplevel.send_close(),
            Some(Pending::Header { id, mut owner }) => {
                if owner == SPARE || self.native(owner).is_none() {
                    if self.headers.iter().any(|h| h.owner == SPARE) {
                        toplevel.send_close();
                        return;
                    }
                    owner = SPARE;
                }
                let window = Window::new_wayland_window(toplevel);
                self.headers.push(Header {
                    id,
                    owner,
                    window,
                    input: Vec::new(),
                    sent: None,
                    drawn: false,
                    nudged: None,
                    last_frame: Vec::new(),
                });
                self.size_header(owner);
                self.dirty = true;
            }
            Some(Pending::Window {
                id,
                key,
                route,
                saved,
                from,
            }) => {
                let mut native = Native::new(id, Window::new_wayland_window(toplevel), key);
                native.view = true;
                native.route = route;
                native.from = from.map(Area::rect);
                self.insert(native, saved);
                self.close_if_unwanted_picker(id);
                self.close_if_unwanted_question(id);
            }
        }
    }

    fn insert(&mut self, mut native: Native, saved: Option<Saved>) {
        native.screen = self.pointer_screen();
        let screen = native.screen;
        match saved {
            Some(saved) => {
                native.layout = saved.layout;
                native.float = if saved.float.loose() {
                    saved.float
                } else {
                    Layout::Default
                };
                native.free = saved.rect.map(Area::rect);
                native.back = saved.back;
                native.minimized = saved.minimized;
            }
            None if native.natural => {}
            None => {
                native.layout = wm::free_snap(
                    self.natives
                        .iter()
                        .filter(|n| !n.minimized && n.screen == screen)
                        .map(|n| n.layout),
                )
            }
        }
        let (id, minimized) = (native.id, native.minimized);
        self.natives.push(native);
        self.place(self.natives.len() - 1);
        self.questions_on_top();
        if !minimized {
            self.focus(Target::Native(id));
        }
        self.dirty = true;
    }

    pub fn place(&mut self, index: usize) {
        let Some((area, bars, output)) = self.screen(self.natives[index].screen) else {
            return;
        };
        let output = output.clone();
        if self.grab.as_ref().map(Grab::id) == Some(self.natives[index].id) {
            return;
        }
        let parent = self
            .parent_rect(index)
            .map(|r| Rectangle::new(r.loc - area.loc, r.size));
        let native = &mut self.natives[index];
        let (before, shown_before, was_own) =
            (native.rect, native.displayed(), native.sized_by_app());
        let compact = wm::compact(area.size);
        let max = native.layout == Layout::Max || compact;
        let square = compact || native.fullscreen;
        if native.view && (max, square) != (native.max, native.square) {
            let fullscreen = native.fullscreen;
            self.bridge.event_for(
                native.id,
                &Event::State {
                    max,
                    square,
                    fullscreen,
                },
            );
        }
        native.max = max;
        native.square = square;
        let local = if native.fullscreen {
            Some(Rectangle::from_size(area.size))
        } else if native.sized_by_app() {
            let at = native.free.filter(|_| native.layout == Layout::Free);
            native
                .natural_size()
                .map(|size| wm::natural(size, at, parent, area.size, bars))
        } else if let Some(fitted) = native.free.filter(|_| crate::confine::is_question(native) && !compact) {
            Some(wm::reach(fitted, area.size, bars))
        } else {
            Some(wm::frame_for(native.layout, native.free, native.width(), area.size, bars))
        };
        native.rect = local.map(|local| Rectangle::new(local.loc + area.loc, local.size));
        let moved = !(was_own && native.sized_by_app());
        if let (Some(from), true) = (
            shown_before,
            moved && before != native.rect && native.appeared.is_some() && !native.minimized,
        ) {
            native.glide = Some((from, std::time::Instant::now()));
        }
        native.configure(Some(&output));
        let (window, id) = (native.window.clone(), native.id);
        self.send_scale(&window, &output);
        self.size_header(id);
        self.dirty = true;
    }

    fn parent_rect(&self, index: usize) -> Option<Rect> {
        let parent = self.natives[index].window.toplevel()?.parent()?;
        self.natives
            .iter()
            .find(|n| n.surface() == &parent && !n.minimized)?
            .rect
    }

    pub fn size_header(&self, owner: u32) {
        let (Some(native), Some(header)) = (
            self.native(owner),
            self.headers.iter().find(|h| h.owner == owner),
        ) else {
            return;
        };
        let (Some(rect), Some(toplevel)) = (native.rect, header.window.toplevel()) else {
            return;
        };
        toplevel.with_pending_state(|state| {
            state.size = Some(rect.size);
            state.states.set(xdg_toplevel::State::Activated);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
        if let Some((.., output)) = self.screen(native.screen) {
            header
                .window
                .output_enter(output, Rectangle::from_size(rect.size));
            self.send_scale(&header.window, output);
        }
    }

    /// Whether a surface belongs to a Chromium or Electron app, which can draw its own title bar
    /// well, in the GTK theme's style.
    pub fn draws_own_title_bar(&mut self, surface: &WlSurface) -> bool {
        self.client_kind(surface) == ClientKind::Chromium
    }

    /// Whether a surface's app gets the title bar it asks for. X11 apps ask through
    /// xwayland-satellite, which asks for none when the app draws its own, like Steam does.
    pub fn may_draw_own_title_bar(&mut self, surface: &WlSurface) -> bool {
        self.client_kind(surface) != ClientKind::Other
    }

    /// Chromium is told apart by the files every build ships beside its program, rather than by
    /// name, so it covers any of them, packaged any way.
    fn client_kind(&mut self, surface: &WlSurface) -> ClientKind {
        let Some(client) = surface.client() else {
            return ClientKind::Other;
        };
        if let Some(&known) = self.clients.get(&client.id()) {
            return known;
        }
        let kind = client
            .get_credentials(&self.display)
            .ok()
            .map_or(ClientKind::Other, |c| {
                let root = std::path::PathBuf::from(format!("/proc/{}/root", c.pid));
                let Ok(exe) = std::fs::read_link(format!("/proc/{}/exe", c.pid)) else {
                    return ClientKind::Other;
                };
                if exe
                    .file_name()
                    .is_some_and(|name| name == "xwayland-satellite")
                {
                    return ClientKind::X11;
                }
                let Some(dir) = exe.parent() else {
                    return ClientKind::Other;
                };
                let dir = root.join(dir.strip_prefix("/").unwrap_or(dir));
                let snapshot = dir.join("v8_context_snapshot.bin").exists()
                    || dir.join("snapshot_blob.bin").exists();
                if snapshot && dir.join("resources.pak").exists() {
                    ClientKind::Chromium
                } else {
                    ClientKind::Other
                }
            });
        self.clients.insert(client.id(), kind);
        kind
    }

    fn open_header(&mut self, owner: u32) {
        let waiting = self
            .pending_views
            .iter()
            .any(|p| matches!(p, Pending::Header { owner: o, .. } if *o == owner));
        if waiting || self.headers.iter().any(|h| h.owner == owner) || self.home.is_empty() {
            return;
        }
        if owner != SPARE {
            if let Some(spare) = self.headers.iter_mut().find(|h| h.owner == SPARE) {
                spare.owner = owner;
                spare.sent = None;
                spare.drawn = false;
                spare.nudged = None;
                self.size_header(owner);
                self.dirty = true;
                self.open_header(SPARE);
                return;
            }
        }
        let id = self.next();
        let url = format!(
            "{}?frame={owner}",
            self.home.split('?').next().unwrap_or(&self.home)
        );
        self.bridge
            .command(json!({ "type": "open", "id": id, "url": url, "layer": false }));
        self.pending_views.push_back(Pending::Header { id, owner });
        if owner != SPARE {
            self.open_header(SPARE);
        }
    }

    fn close_header(&mut self, owner: u32) {
        let spare = self.headers.iter().any(|h| h.owner == SPARE)
            || self
                .pending_views
                .iter()
                .any(|p| matches!(p, Pending::Header { owner: SPARE, .. }));
        if let Some(index) = self.headers.iter().position(|h| h.owner == owner) {
            if !spare {
                let header = &mut self.headers[index];
                header.owner = SPARE;
                header.sent = None;
                header.drawn = false;
                header.nudged = None;
                header.last_frame.clear();
                return;
            }
            let header = self.headers.remove(index);
            self.bridge
                .command(json!({ "type": "close", "id": header.id }));
        }
    }

    pub fn output_of(&self, index: usize) -> Option<Output> {
        self.screen(self.natives[index].screen)
            .map(|(.., output)| output.clone())
    }

    fn index(&self, id: u32) -> Option<usize> {
        self.natives.iter().position(|n| n.id == id)
    }

    pub fn change(&mut self, id: u32, f: impl FnOnce(&mut Native)) {
        let Some(index) = self.index(id) else { return };
        f(&mut self.natives[index]);
        self.place(index);
    }

    /// Brings a window forward. A minimized one opens again as it first did, growing out of `from`
    /// when that's where it was brought back from.
    pub fn raise_from(&mut self, id: u32, from: Option<Area>) {
        let minimized = self.native(id).is_some_and(|n| n.minimized);
        self.raise(id);
        if let (true, Some(index)) = (minimized, self.index(id)) {
            self.natives[index].from = from.map(Area::rect);
        }
    }

    pub fn raise(&mut self, id: u32) {
        let Some(index) = self.index(id) else { return };
        let mut native = self.natives.remove(index);
        native.collapsing = None;
        if native.minimized && native.appeared.is_some() {
            let now = std::time::Instant::now();
            native.appeared = Some(now);
            native.shown_at = native.shown_at.map(|_| now);
            native.from = None;
        }
        native.minimized = false;
        self.natives.push(native);
        self.questions_on_top();
        self.focus(Target::Native(id));
        self.dirty = true;
    }

    pub fn minimize(&mut self, id: u32) {
        let Some(index) = self.index(id) else { return };
        let mut native = self.natives.remove(index);
        if !native.minimized && native.appeared.is_some() {
            native.collapsing = Some(std::time::Instant::now());
        }
        native.minimized = true;
        self.natives.insert(0, native);
        self.focus_top();
        self.dirty = true;
    }

    pub fn toggle_max(&mut self, id: u32) {
        if self.native(id).is_some_and(Native::fixed) {
            return;
        }
        self.change(id, |n| {
            n.fullscreen = false;
            if n.layout == Layout::Max {
                n.layout = n.back.take().unwrap_or(n.float);
            } else {
                n.back = Some(n.layout);
                n.layout = Layout::Max;
            }
        });
    }

    pub fn snap(&mut self, id: u32, layout: Layout) {
        if self.native(id).is_some_and(Native::fixed) {
            return;
        }
        self.change(id, |n| {
            n.back = (layout == Layout::Max).then_some(n.float);
            n.layout = layout;
            n.fullscreen = false;
        });
    }

    /// Fills the whole screen with the window, with no title bar, top bar or dock, until its app
    /// or the person asks for it back.
    pub fn set_fullscreen(&mut self, id: u32, on: bool) {
        if self.native(id).is_none_or(|n| n.fullscreen == on || (on && n.width().capped)) {
            return;
        }
        self.change(id, |n| n.fullscreen = on);
        if let Some(n) = self.native(id).filter(|n| n.view) {
            let state = Event::State {
                max: n.max,
                square: n.square,
                fullscreen: n.fullscreen,
            };
            self.bridge.event_for(id, &state);
        }
        if on {
            self.raise(id);
        }
        self.reveal = false;
    }

    pub fn place_free(&mut self, id: u32, rect: Rect) {
        self.change(id, |n| {
            n.layout = Layout::Free;
            n.float = Layout::Free;
            n.free = Some(rect);
            n.back = None;
            n.fullscreen = false;
        });
    }

    /// The focused window's app, as the dock knows it: a built-in's key, or `linux/<id>`.
    pub fn focused_key(&self) -> Option<String> {
        let native = self.native(self.focused_window()?)?;
        if native.view {
            return Some(native.key.clone());
        }
        let app_id = native.info.as_ref()?.app_id.as_deref()?;
        self.apps
            .iter()
            .find(|a| a.matches(app_id))
            .map(|a| format!("linux/{}", a.id))
    }

    pub fn focused_window(&self) -> Option<u32> {
        let top = self.natives.iter().rev().find(|n| !n.minimized)?;
        let active = self
            .active
            .and_then(|id| self.native(id))
            .filter(|n| !n.minimized && crate::confine::is_question(top));
        Some(active.unwrap_or(top).id)
    }

    pub fn focus_top(&mut self) {
        match self.focused_window() {
            Some(id) => self.focus(Target::Native(id)),
            None => self.focus(Target::Home),
        }
    }

    fn snapshot(&self) -> Event {
        let windows = self
            .natives
            .iter()
            .filter(|n| n.view || n.info.is_some())
            .map(|n| WindowState {
                id: n.id,
                key: n.key.clone(),
                title: n.info.as_ref().and_then(|i| i.title.clone()),
                app_id: n.info.as_ref().and_then(|i| i.app_id.clone()),
                decorated: n.decorated(),
                view: n.view,
                app: (!n.view)
                    .then(|| n.info.as_ref().and_then(|i| i.app_id.as_deref()))
                    .flatten()
                    .and_then(|app_id| self.apps.iter().find(|a| a.matches(app_id)))
                    .map(|a| a.id.clone()),
                route: n.route.clone(),
                layout: n.layout,
                float: n.float,
                rect: n.free.map(area),
                back: n.back,
                minimized: n.minimized,
                frame: n.rect.map(area),
                fullscreen: n.fullscreen,
            })
            .collect();
        Event::Windows {
            windows,
            focused: self.focused_window(),
        }
    }

    pub fn send_to(&mut self, id: u32, event: &Event) {
        let native = self.layers.iter().any(|l| l.id == id);
        if let Some(bridge) = self.bridge_for(native) {
            bridge.event_for(id, event);
        }
    }

    pub fn remove_toplevel(&mut self, toplevel: &ToplevelSurface) {
        if self.home_window.as_ref().and_then(|w| w.toplevel()) == Some(toplevel) {
            tracing::warn!("home window closed");
            self.home_window = None;
            return;
        }
        if let Some(index) = self
            .layers
            .iter()
            .position(|l| l.window.toplevel() == Some(toplevel))
        {
            self.layers.remove(index);
            return;
        }
        if let Some(index) = self
            .headers
            .iter()
            .position(|h| h.window.toplevel() == Some(toplevel))
        {
            self.headers.remove(index);
            return;
        }
        let Some(index) = self
            .natives
            .iter()
            .position(|n| n.window.toplevel() == Some(toplevel))
        else {
            return;
        };
        let mut native = self.natives.remove(index);
        self.asked_own.remove(&toplevel.wl_surface().id());
        // A window fades away from the last frame it showed, however its app went.
        if native.shown() && native.appeared.is_some() && !native.last_frame.is_empty() {
            if let Some(rect) = native.rect {
                let header = self
                    .headers
                    .iter_mut()
                    .find(|h| h.owner == native.id && native.headed())
                    .map(|h| std::mem::take(&mut h.last_frame))
                    .unwrap_or_default();
                let framed = native.framed && self.chrome.is_some();
                self.departed.push(Departed {
                    frame: std::mem::take(&mut native.last_frame),
                    header,
                    rect,
                    panel: native.view || (framed && !native.square),
                    tint: std::mem::take(&mut native.tint),
                    square: native.square,
                    clip: (framed && !native.square).then(|| crate::frame::content(rect)),
                    at: std::time::Instant::now(),
                });
            }
        }
        self.close_header(native.id);
        self.picker_window_gone(native.id);
        self.question_window_gone(native.id);
        self.confirm_window_gone(native.id);
        if self.grab.as_ref().is_some_and(|g| g.id() == native.id) {
            self.grab = None;
            self.preview = None;
        }
        self.dirty = true;
        let focused = self.seat.get_keyboard().and_then(|k| k.current_focus());
        if focused.is_none_or(|s| !s.is_alive() || &s == native.surface()) {
            self.focus_top();
        }
    }

    pub fn toplevel_committed(&mut self, surface: &WlSurface) {
        if let Some(index) = self.layers.iter().position(|l| {
            l.window
                .toplevel()
                .is_some_and(|t| t.wl_surface() == surface)
        }) {
            if self.layers[index].name.is_empty() {
                let Some(app_id) = read_app_id(surface) else {
                    return;
                };
                let name = app_id.strip_prefix("innos-").unwrap_or(&app_id).to_owned();
                if !NATIVE_LAYERS.contains(&name.as_str())
                    || self.layers.iter().any(|l| l.name == name)
                {
                    tracing::warn!(%app_id, "native UI opened a window that isn't a layer it may draw");
                    if let Some(toplevel) = self.layers[index].window.toplevel() {
                        toplevel.send_close();
                    }
                    return;
                }
                let id = self.layers[index].id;
                self.layers[index].name = name.clone();
                tracing::info!(%name, "native UI mapped a layer");
                if let Some(bridge) = self.native_bridge.as_mut() {
                    bridge.event(&Event::Layer { name, id });
                }
            }
            return;
        }
        let chrome = self.chrome.is_some();
        let Some(native) = self.natives.iter_mut().find(|n| n.surface() == surface) else {
            return;
        };
        if native.fixed()
            && self.asked_own.contains(&surface.id())
            && self.decorations.get(&surface.id()) == Some(&true)
        {
            if let Some(toplevel) = native.window.toplevel().cloned() {
                self.set_decoration(&toplevel, true);
            }
            return;
        }
        let decorated = !native.view
            && self
                .decorations
                .get(&surface.id())
                .copied()
                .unwrap_or(false);
        let info = Info {
            title: read_title(surface),
            app_id: read_app_id(surface),
            decorated,
        };
        let changed = native.info.as_ref().is_none_or(|old| {
            old.title != info.title || old.app_id != info.app_id || old.decorated != info.decorated
        });
        if changed {
            native.info = Some(info);
            self.dirty = true;
        }
        let framed = decorated && chrome;
        if framed != native.framed {
            native.framed = framed;
            let (screen, owner) = (native.screen, native.id);
            let output = self.screen(screen).map(|(.., output)| output.clone());
            if let Some(native) = self.natives.iter().find(|n| n.surface() == surface) {
                native.configure(output.as_ref());
            }
            if framed {
                self.open_header(owner);
            } else {
                self.close_header(owner);
            }
            self.dirty = true;
        }
        if let Some(index) = self.natives.iter().position(|n| n.surface() == surface) {
            let native = &self.natives[index];
            if native.sized_by_app() && native.natural_size() != native.rect.map(|r| r.size) {
                self.place(index);
            }
        }
    }

    pub fn drew(&mut self, root: &WlSurface) {
        if let Some(native) = self.natives.iter_mut().find(|n| n.surface() == root) {
            native.tint.drew();
        }
        let drawn = |l: &&mut Layer| l.window.toplevel().is_some_and(|t| t.wl_surface() == root);
        if let Some(layer) = self.layers.iter_mut().find(drawn) {
            layer.drew();
        }
    }

    pub fn window_for_root(&self, root: &WlSurface) -> Option<&Window> {
        self.home_window
            .iter()
            .chain(self.layers.iter().map(|l| &l.window))
            .chain(self.headers.iter().map(|h| &h.window))
            .chain(self.natives.iter().map(|n| &n.window))
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == root))
    }

    pub fn window_location(&self, root: &WlSurface) -> Option<Point<i32, Logical>> {
        let fullscreen = self
            .home_window
            .iter()
            .chain(self.layers.iter().map(|l| &l.window));
        if fullscreen
            .into_iter()
            .any(|w| w.toplevel().unwrap().wl_surface() == root)
        {
            return Some(
                self.screen(0)
                    .map_or_else(Default::default, |(area, ..)| area.loc),
            );
        }
        if let Some(header) = self
            .headers
            .iter()
            .find(|h| h.window.toplevel().is_some_and(|t| t.wl_surface() == root))
        {
            return self
                .native(header.owner)
                .and_then(|n| n.rect)
                .map(|r| r.loc);
        }
        self.natives
            .iter()
            .find(|n| n.surface() == root)
            .and_then(|n| n.content().map(|r| r.loc))
    }

    pub fn output_changed(&mut self) {
        let size = self.output_size();
        let fullscreen: Vec<Window> = self
            .home_window
            .iter()
            .chain(self.layers.iter().map(|l| &l.window))
            .cloned()
            .collect();
        let primary = self.outputs.first().cloned();
        for window in &fullscreen {
            let toplevel = window.toplevel().unwrap();
            toplevel.with_pending_state(|state| state.size = size);
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
            if let (Some(output), Some(size)) = (&primary, size) {
                window.output_enter(output, Rectangle::from_size(size));
                self.send_scale(window, output);
            }
        }
        for index in 0..self.natives.len() {
            self.place(index);
        }
    }

    pub fn send_scale(&self, window: &Window, output: &Output) {
        let scale = output.current_scale().integer_scale();
        let fractional = output.current_scale().fractional_scale();
        window.with_surfaces(|surface, data| {
            send_surface_state(surface, data, scale, Transform::Normal);
            smithay::wayland::fractional_scale::with_fractional_scale(data, |f| {
                f.set_preferred_scale(fractional)
            });
        });
    }

    pub fn window_output(&self, root: &WlSurface) -> Option<Output> {
        let owner = self
            .headers
            .iter()
            .find(|h| h.window.toplevel().is_some_and(|t| t.wl_surface() == root))
            .map(|h| h.owner);
        let owned = owner.and_then(|o| self.index(o));
        if let Some(index) = owned {
            return self.output_of(index);
        }
        match self.natives.iter().position(|n| n.surface() == root) {
            Some(index) => self.output_of(index),
            None => self.outputs.first().cloned(),
        }
    }

    pub fn under(&self, pos: Point<f64, Logical>) -> Option<Hit> {
        if self.locked {
            return self.home_under(pos);
        }
        let shown = || self.natives.iter().rev().filter(|n| n.shown());
        for native in shown() {
            let Some(loc) = native.render_location() else {
                continue;
            };
            let popups = WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE;
            if let Some((surface, at)) = native.window.surface_under(pos - loc.to_f64(), popups) {
                return Some((
                    Target::Native(native.id),
                    Some((surface, (at + loc).to_f64())),
                ));
            }
        }
        let origin = self
            .screen(0)
            .map_or_else(Point::default, |(area, ..)| area.loc);
        for layer in self.layers_front_first() {
            if !layer.input.iter().any(|r| {
                Rectangle::new(r.loc + origin, r.size)
                    .to_f64()
                    .contains(pos)
            }) {
                continue;
            }
            let loc = origin - layer.window.geometry().loc;
            if let Some((surface, at)) = layer
                .window
                .surface_under(pos - loc.to_f64(), WindowSurfaceType::ALL)
            {
                return Some((
                    Target::Layer(layer.id),
                    Some((surface, (at + loc).to_f64())),
                ));
            }
        }
        for native in shown() {
            if let (true, Some(rect)) = (native.headed(), native.rect) {
                if let Some(header) = self.headers.iter().find(|h| h.owner == native.id) {
                    let local = pos - rect.loc.to_f64();
                    if header.input.iter().any(|r| r.to_f64().contains(local)) {
                        let loc = rect.loc - header.window.geometry().loc;
                        if let Some((surface, at)) = header
                            .window
                            .surface_under(pos - loc.to_f64(), WindowSurfaceType::ALL)
                        {
                            return Some((
                                Target::Native(native.id),
                                Some((surface, (at + loc).to_f64())),
                            ));
                        }
                    }
                }
            }
            let inside = if native.headed() {
                native
                    .rect
                    .and_then(|rect| frame::part(rect, native.max, pos))
                    .is_some()
            } else if native.view || native.decorated() {
                native.rect.is_some_and(|r| r.to_f64().contains(pos))
            } else {
                native.render_location().is_some_and(|loc| {
                    let bbox = native.window.bbox();
                    Rectangle::new(loc + bbox.loc, bbox.size)
                        .to_f64()
                        .contains(pos)
                })
            };
            if inside {
                return self
                    .frame_under(native, pos)
                    .or(Some((Target::Native(native.id), None)));
            }
        }
        self.home_under(pos)
    }

    fn home_under(&self, pos: Point<f64, Logical>) -> Option<Hit> {
        let origin = self
            .screen(0)
            .map_or_else(Point::default, |(area, ..)| area.loc);
        let home = self.home_window.as_ref()?;
        if self.screen_at(pos) != 0 {
            return None;
        }
        let loc = origin - home.geometry().loc;
        home.surface_under(pos - loc.to_f64(), WindowSurfaceType::ALL)
            .map(|(surface, at)| (Target::Home, Some((surface, (at + loc).to_f64()))))
    }

    fn frame_under(&self, native: &Native, pos: Point<f64, Logical>) -> Option<Hit> {
        if native.headed() {
            let part = frame::part(native.rect?, native.max, pos)?;
            if part != Part::Content {
                return Some((Target::Frame(native.id, part), None));
            }
        }
        let loc = native.render_location()?;
        let toplevel = WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE;
        let (surface, at) = native.window.surface_under(pos - loc.to_f64(), toplevel)?;
        Some((
            Target::Native(native.id),
            Some((surface, (at + loc).to_f64())),
        ))
    }

    pub fn refresh_frames(&mut self) {
        let chrome = self.chrome.is_some();
        for index in 0..self.natives.len() {
            let output = self.output_of(index);
            let native = &mut self.natives[index];
            native.framed = chrome && !native.view && native.decorated();
            native.configure(output.as_ref());
            let (headed, owner) = (native.framed, native.id);
            if headed {
                self.open_header(owner);
            }
        }
    }

    pub fn focus(&mut self, target: Target) {
        let surface = match target {
            Target::Home => self
                .home_window
                .as_ref()
                .and_then(|w| w.toplevel())
                .map(|t| t.wl_surface().clone()),
            Target::Layer(id) => self
                .layers
                .iter()
                .find(|l| l.id == id)
                .and_then(|l| l.window.toplevel())
                .map(|t| t.wl_surface().clone()),
            Target::Native(id) | Target::Frame(id, _) => {
                self.native(id).map(|n| n.surface().clone())
            }
        };
        if let Target::Native(id) | Target::Frame(id, _) = target {
            self.active = Some(id);
        }
        let active = self.focused_window();
        for native in &self.natives {
            if native.window.set_activated(active == Some(native.id)) {
                native.window.toplevel().unwrap().send_pending_configure();
            }
        }
        self.dirty = true;
        self.set_keyboard_focus(surface);
    }

    pub fn clicked(&mut self, target: Target) {
        match target {
            Target::Native(id) | Target::Frame(id, _) if self.focused_window() != Some(id) => {
                self.raise(id)
            }
            other => self.focus(other),
        }
    }

    pub fn lock(&mut self) -> Result<(), String> {
        if !crate::innos::can_unlock() {
            return Err("this desktop can't lock".into());
        }
        if self.locked {
            return Ok(());
        }
        if let Some(at) = self.seat.get_pointer().map(|p| p.current_location()) {
            self.grab_release(at);
        }
        self.preview = None;
        self.set_locked(true);
        Ok(())
    }

    fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
        if locked {
            self.cancel_confirm();
        }
        let event = Event::Locked { locked };
        self.bridge.event(&event);
        if let Some(native) = self.native_bridge.as_mut() {
            native.event(&event);
        }
        if locked {
            self.focus(Target::Home);
        } else {
            self.focus_top();
        }
        self.dirty = true;
    }

    fn set_keyboard_focus(&mut self, surface: Option<WlSurface>) {
        let surface = match self.locked {
            true => self
                .home_window
                .as_ref()
                .and_then(|w| w.toplevel())
                .map(|t| t.wl_surface().clone()),
            false => surface,
        };
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
        }
        self.release_pointer();
        self.constrain();
    }
}

fn logical_size(output: &Output) -> Option<Size<i32, Logical>> {
    crate::settings::logical_size(output)
}

fn parse_edges(edges: &str) -> Option<xdg_toplevel::ResizeEdge> {
    use xdg_toplevel::ResizeEdge;
    Some(match edges {
        "top" | "n" => ResizeEdge::Top,
        "bottom" | "s" => ResizeEdge::Bottom,
        "left" | "w" => ResizeEdge::Left,
        "right" | "e" => ResizeEdge::Right,
        "top-left" | "nw" => ResizeEdge::TopLeft,
        "top-right" | "ne" => ResizeEdge::TopRight,
        "bottom-left" | "sw" => ResizeEdge::BottomLeft,
        "bottom-right" | "se" => ResizeEdge::BottomRight,
        _ => return None,
    })
}

fn decode_wallpaper(image: &str) -> Result<Wallpaper, String> {
    let data = image.split_once(',').map_or(image, |(_, data)| data);
    let bytes = BASE64_STANDARD
        .decode(data.trim())
        .map_err(|e| format!("wallpaper isn't base64: {e}"))?;
    let decoded = image::load_from_memory(&bytes)
        .map_err(|e| format!("wallpaper isn't an image: {e}"))?
        .into_rgba8();
    let size: Size<i32, Buffer> = (decoded.width() as i32, decoded.height() as i32).into();
    let opaque = vec![Rectangle::from_size(size)];
    let buffer = MemoryRenderBuffer::from_slice(
        &decoded,
        Fourcc::Abgr8888,
        size,
        1,
        Transform::Normal,
        Some(opaque),
    );
    Ok(Wallpaper { buffer, size })
}

fn read_title(surface: &WlSurface) -> Option<String> {
    with_toplevel_data(surface, |data| data.title.clone())
}

fn read_app_id(surface: &WlSurface) -> Option<String> {
    with_toplevel_data(surface, |data| data.app_id.clone())
}

fn with_toplevel_data<T>(
    surface: &WlSurface,
    f: impl FnOnce(&smithay::wayland::shell::xdg::XdgToplevelSurfaceRoleAttributes) -> Option<T>,
) -> Option<T> {
    smithay::wayland::compositor::with_states(surface, |states| {
        let data = states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()?;
        f(&data.lock().unwrap())
    })
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

fn keyboard_layout() -> String {
    std::fs::read_to_string("/etc/default/keyboard")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("XKBLAYOUT="))
                .map(|value| {
                    value
                        .trim_matches('"')
                        .split(',')
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                })
        })
        .unwrap_or_default()
}

/// How long a window takes to glide to a new place, like when it snaps or maximizes.
pub const GLIDE: std::time::Duration = std::time::Duration::from_millis(300);

/// Where a window gliding from `from` to `to` since `at` is drawn now.
pub fn glide_between(from: Rect, to: Rect, at: std::time::Instant) -> Rect {
    let p = (at.elapsed().as_secs_f64() / GLIDE.as_secs_f64()).min(1.0);
    let t = 1.0 - (1.0 - p).powi(3);
    let lerp = |a: i32, b: i32| (a as f64 + (b - a) as f64 * t).round() as i32;
    Rectangle::new(
        (lerp(from.loc.x, to.loc.x), lerp(from.loc.y, to.loc.y)).into(),
        (lerp(from.size.w, to.size.w), lerp(from.size.h, to.size.h)).into(),
    )
}
