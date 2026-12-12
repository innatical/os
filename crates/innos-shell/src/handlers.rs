use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        renderer::{sync::Fence, utils::on_commit_buffer_handler},
    },
    delegate_compositor, delegate_data_device, delegate_dmabuf, delegate_drm_syncobj, delegate_output, delegate_seat, delegate_shm,
    delegate_kde_decoration, delegate_viewporter, delegate_xdg_decoration, delegate_xdg_shell,
    desktop::{PopupKind, find_popup_root_surface, get_popup_toplevel_coords},
    input::{Seat, SeatHandler, SeatState, pointer::CursorImageStatus},
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel::ResizeEdge,
        },
        wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::{
            Mode as KdeMode, OrgKdeKwinServerDecoration,
        },
        wayland_server::WEnum,
        wayland_server::{
            Client, Resource,
            protocol::{wl_buffer, wl_seat, wl_surface::WlSurface},
        },
    },
    utils::Serial,
    wayland::{
        buffer::BufferHandler,
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        compositor::{
            CompositorClientState, CompositorHandler, CompositorState, add_blocker, add_pre_commit_hook, get_parent,
            is_sync_subsurface, with_states,
        },
        drm_syncobj::{DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState},
        output::OutputHandler,
        selection::{
            SelectionHandler, SelectionSource, SelectionTarget,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                set_data_device_focus,
            },
        },
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            decoration::XdgDecorationHandler,
        },
        shell::kde::decoration::{KdeDecorationHandler, KdeDecorationState},
        shm::{ShmHandler, ShmState},
    },
};

use std::os::fd::OwnedFd;

use crate::state::{ClientState, State};

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _, surface| {
            let acquire = with_states(surface, |states| {
                states.cached_state.get::<DrmSyncobjCachedState>().pending().acquire_point.clone()
            });
            let Some(point) = acquire.filter(|point| !point.is_signaled()) else { return };
            let (Ok((blocker, source)), Some(client)) = (point.generate_blocker(), surface.client()) else { return };
            let waited = state.handle.insert_source(source, move |_, _, state| {
                let dh = state.display.clone();
                if let Some(data) = client.get_data::<ClientState>() {
                    data.compositor_state.blocker_cleared(state, &dh);
                }
                Ok(())
            });
            if waited.is_ok() {
                add_blocker(surface, blocker);
            }
        });
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self.window_for_root(&root) {
                window.on_commit();
            }
        }

        if let Some(header) = self.headers.iter_mut().find(|h| h.window.toplevel().is_some_and(|t| t.wl_surface() == surface)) {
            header.drawn = true;
        }
        if let Some(toplevel) = self.window_for_root(surface).and_then(|w| w.toplevel()).cloned() {
            if !toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
            self.toplevel_committed(surface);
        }
        if let (Some(window), Some(output)) = (self.window_for_root(surface), self.window_output(surface)) {
            self.send_scale(window, &output);
        }

        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface) {
            if !popup.is_initial_configure_sent() {
                popup.send_configure().expect("initial configure is always allowed");
            }
        }
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        let imported = self.import_dmabuf.as_ref().is_some_and(|import| import(&dmabuf));
        if imported {
            let _ = notifier.successful::<State>();
        } else {
            notifier.failed();
        }
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor = image;
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(|s| self.display.get_client(s.id()).ok());
        set_data_device_focus(&self.display, seat, client);
    }
}

impl SelectionHandler for State {
    type SelectionUserData = crate::clipboard::Formats;

    fn new_selection(&mut self, ty: SelectionTarget, source: Option<SelectionSource>, _seat: Seat<Self>) {
        self.clip_offered(ty, source);
    }

    fn send_selection(&mut self, _ty: SelectionTarget, mime: String, fd: OwnedFd, _seat: Seat<Self>, formats: &Self::SelectionUserData) {
        self.clip_wanted(mime, fd, formats);
    }
}

impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for State {}
impl ServerDndGrabHandler for State {}
impl OutputHandler for State {}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.add_toplevel(surface);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.remove_toplevel(&surface);
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        if let Err(e) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            tracing::warn!("untracked popup: {e}");
        }
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: wl_seat::WlSeat, _serial: Serial) {}

    fn move_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, _serial: Serial) {
        self.client_move(&surface);
    }

    fn resize_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, _serial: Serial, edges: ResizeEdge) {
        self.client_resize(&surface, edges);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.wants(&surface, "maximize");
        surface.send_configure();
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.wants(&surface, "unmaximize");
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        self.wants(&surface, "minimize");
    }
}

impl State {
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let kind = PopupKind::Xdg(popup.clone());
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let Some(location) = self.window_location(&root) else {
            return;
        };
        let Some((mut target, ..)) = self.screen(self.screen_at(location.to_f64())) else {
            return;
        };
        target.loc -= get_popup_toplevel_coords(&kind);
        target.loc -= location;
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

impl State {
    fn wants(&mut self, surface: &ToplevelSurface, action: &str) {
        let Some((id, max)) = self.natives.iter().find(|n| n.window.toplevel() == Some(surface)).map(|n| (n.id, n.max)) else {
            return;
        };
        match action {
            "minimize" => self.minimize(id),
            "maximize" if !max => self.toggle_max(id),
            "unmaximize" if max => self.toggle_max(id),
            _ => {}
        }
    }

    fn decorate(&mut self, surface: &WlSurface, ours: bool) {
        self.decorations.insert(surface.id(), ours);
        self.toplevel_committed(surface);
    }
}

// Chromium and Electron apps draw their own title bar, styled by the GTK theme, when they ask to;
// asking for a system title bar, or any other app, gets ours.
impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        let own = self.draws_own_title_bar(toplevel.wl_surface());
        self.set_decoration(&toplevel, own);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        let id = toplevel.wl_surface().id();
        if mode == DecorationMode::ClientSide {
            self.asked_own.insert(id);
        } else {
            self.asked_own.remove(&id);
        }
        let fixed = self.natives.iter().any(|n| n.window.toplevel() == Some(&toplevel) && n.fixed());
        if fixed && mode == DecorationMode::ClientSide {
            return self.set_decoration(&toplevel, true);
        }
        let own = mode == DecorationMode::ClientSide && self.draws_own_title_bar(toplevel.wl_surface());
        self.set_decoration(&toplevel, own);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.asked_own.remove(&toplevel.wl_surface().id());
        let own = self.draws_own_title_bar(toplevel.wl_surface());
        self.set_decoration(&toplevel, own);
    }
}

impl State {
    pub fn set_decoration(&mut self, toplevel: &ToplevelSurface, own: bool) {
        let mode = if own { DecorationMode::ClientSide } else { DecorationMode::ServerSide };
        toplevel.with_pending_state(|state| state.decoration_mode = Some(mode));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
        self.decorate(toplevel.wl_surface(), !own);
    }
}

impl KdeDecorationHandler for State {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.kde_decoration_state
    }

    fn new_decoration(&mut self, surface: &WlSurface, decoration: &OrgKdeKwinServerDecoration) {
        decoration.mode(KdeMode::Server);
        self.decorate(surface, true);
    }

    fn request_mode(&mut self, surface: &WlSurface, decoration: &OrgKdeKwinServerDecoration, mode: WEnum<KdeMode>) {
        if let WEnum::Value(mode) = mode {
            decoration.mode(mode);
            self.decorate(surface, mode == KdeMode::Server);
        }
    }

    fn release(&mut self, _decoration: &OrgKdeKwinServerDecoration, surface: &WlSurface) {
        self.decorate(surface, false);
    }
}

impl DrmSyncobjHandler for State {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.syncobj.as_mut()
    }
}

delegate_compositor!(State);
delegate_drm_syncobj!(State);
delegate_shm!(State);
delegate_dmabuf!(State);
delegate_seat!(State);
delegate_data_device!(State);
delegate_output!(State);
delegate_xdg_shell!(State);
delegate_xdg_decoration!(State);
delegate_kde_decoration!(State);
delegate_viewporter!(State);
