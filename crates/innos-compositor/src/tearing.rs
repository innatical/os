use std::sync::atomic::{AtomicBool, Ordering};

use smithay::{
    reexports::{
        wayland_protocols::wp::tearing_control::v1::server::{
            wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
            wp_tearing_control_v1::{self, PresentationHint, WpTearingControlV1},
        },
        wayland_server::{Client, DataInit, DisplayHandle, New, Resource, WEnum, Weak, protocol::wl_surface::WlSurface},
    },
    wayland::{
        Dispatch2, GlobalDispatch2,
        compositor::{Cacheable, with_states},
    },
};

use crate::state::State;

/// Whether a surface's app would rather tear than wait for the screen, like a game with vsync off.
#[derive(Default, Clone, Copy)]
struct Tearing(bool);

impl Cacheable for Tearing {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

#[derive(Default)]
struct Controlled(AtomicBool);

pub fn init(display: &DisplayHandle) {
    display.create_global::<State, WpTearingControlManagerV1, _>(1, Manager);
}

pub fn wants_tearing(surface: &WlSurface) -> bool {
    with_states(surface, |states| states.cached_state.get::<Tearing>().current().0)
}

fn set(surface: &WlSurface, on: bool) {
    with_states(surface, |states| *states.cached_state.get::<Tearing>().pending() = Tearing(on));
}

struct Manager;

struct Control(Weak<WlSurface>);

impl GlobalDispatch2<WpTearingControlManagerV1, State> for Manager {
    fn bind(
        &self,
        _state: &mut State,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        init: &mut DataInit<'_, State>,
    ) {
        init.init(resource, Manager);
    }
}

impl Dispatch2<WpTearingControlManagerV1, State> for Manager {
    fn request(
        &self,
        _state: &mut State,
        _client: &Client,
        manager: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _display: &DisplayHandle,
        init: &mut DataInit<'_, State>,
    ) {
        if let wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } = request {
            let taken = with_states(&surface, |states| {
                states.data_map.insert_if_missing_threadsafe(Controlled::default);
                states.data_map.get::<Controlled>().unwrap().0.swap(true, Ordering::Relaxed)
            });
            if taken {
                manager.post_error(
                    wp_tearing_control_manager_v1::Error::TearingControlExists,
                    "the surface already has a tearing control",
                );
                return;
            }
            init.init(id, Control(surface.downgrade()));
        }
    }
}

impl Dispatch2<WpTearingControlV1, State> for Control {
    fn request(
        &self,
        _state: &mut State,
        _client: &Client,
        _control: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        _display: &DisplayHandle,
        _init: &mut DataInit<'_, State>,
    ) {
        let Ok(surface) = self.0.upgrade() else { return };
        match request {
            wp_tearing_control_v1::Request::SetPresentationHint { hint } => {
                set(&surface, hint == WEnum::Value(PresentationHint::Async));
            }
            wp_tearing_control_v1::Request::Destroy => {
                set(&surface, false);
                with_states(&surface, |states| {
                    if let Some(controlled) = states.data_map.get::<Controlled>() {
                        controlled.0.store(false, Ordering::Relaxed);
                    }
                });
            }
            _ => {}
        }
    }
}
