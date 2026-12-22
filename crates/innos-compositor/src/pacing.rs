use std::{collections::HashMap, time::Duration};

use smithay::{
    backend::renderer::element::{RenderElementStates, default_primary_scanout_output_compare},
    desktop::{
        Window,
        utils::{
            OutputPresentationFeedback, surface_presentation_feedback_flags_from_states, surface_primary_scanout_output,
            update_surface_primary_scanout_output, with_surfaces_surface_tree,
        },
    },
    input::pointer::CursorImageStatus,
    output::Output,
    reexports::wayland_server::{
        Client, DisplayHandle, Resource,
        backend::ClientId,
        protocol::wl_surface::WlSurface,
    },
    utils::{Clock, Monotonic, Time},
    wayland::{
        commit_timing::{CommitTimerBarrierStateUserData, CommitTimingManagerState},
        compositor::SurfaceData,
        fifo::{FifoBarrierCachedState, FifoManagerState},
        presentation::{PresentationFeedbackCachedState, PresentationState},
    },
};

use crate::state::State;

pub struct Pacing {
    pub clock: Clock<Monotonic>,
    _presentation: PresentationState,
    _fifo: FifoManagerState,
    _commit_timing: CommitTimingManagerState,
}

impl Pacing {
    pub fn new(display: &DisplayHandle) -> Self {
        let clock = Clock::<Monotonic>::new();
        Self {
            _presentation: PresentationState::new::<State>(display, clock.id() as u32),
            _fifo: FifoManagerState::new::<State>(display),
            _commit_timing: CommitTimingManagerState::new::<State>(display),
            clock,
        }
    }
}

/// When the next frame is expected to reach the screen, given the last one that did.
pub fn next_frame(now: Time<Monotonic>, last: Option<Time<Monotonic>>, refresh: Duration) -> Time<Monotonic> {
    let Some(last) = last.filter(|_| !refresh.is_zero()) else {
        return now + refresh;
    };
    let since = Time::elapsed(&last, now);
    let frames = since.as_nanos() / refresh.as_nanos() + 1;
    last + Duration::from_nanos((refresh.as_nanos() * frames) as u64)
}

impl State {
    fn paced_windows(&self) -> impl Iterator<Item = &Window> {
        self.home_window
            .iter()
            .chain(self.natives.iter().map(|n| &n.window))
            .chain(self.layers.iter().map(|l| &l.window))
            .chain(self.headers.iter().map(|h| &h.window))
    }

    fn each_paced_surface(&self, mut f: impl FnMut(&WlSurface, &SurfaceData)) {
        for window in self.paced_windows() {
            window.with_surfaces(&mut f);
        }
        if let CursorImageStatus::Surface(surface) = &self.cursor {
            with_surfaces_surface_tree(surface, &mut f);
        }
    }

    fn unblock(&mut self, clients: HashMap<ClientId, Client>) {
        let display = self.display.clone();
        for client in clients.into_values() {
            if let Some(data) = client.get_data::<crate::state::ClientState>() {
                data.compositor_state.blocker_cleared(self, &display);
            }
        }
    }

    /// Lets through commits whose apps timed them for the coming frame.
    pub fn pre_repaint(&mut self, target: Time<Monotonic>) {
        let mut clients = HashMap::new();
        self.each_paced_surface(|surface, states| {
            let Some(timer) = states.data_map.get::<CommitTimerBarrierStateUserData>() else { return };
            if timer.lock().unwrap().signal_until(target)
                && let Some(client) = surface.client()
            {
                clients.insert(client.id(), client);
            }
        });
        self.unblock(clients);
    }

    /// Records which surfaces made it to this screen, releases their FIFO barriers, and tells apps no screen showed their hidden frames.
    pub fn post_repaint(&mut self, output: &Output, states: &RenderElementStates) {
        let mut clients = HashMap::new();
        self.each_paced_surface(|surface, data| {
            let primary = update_surface_primary_scanout_output(
                surface,
                output,
                data,
                None,
                states,
                default_primary_scanout_output_compare,
            );
            if primary.as_ref().is_some_and(|o| o != output) {
                return;
            }
            if primary.is_none() {
                let unseen = std::mem::take(&mut data.cached_state.get::<PresentationFeedbackCachedState>().current().callbacks);
                unseen.into_iter().for_each(|callback| callback.discarded());
            }
            let barrier = data.cached_state.get::<FifoBarrierCachedState>().current().barrier.take();
            if let Some(barrier) = barrier {
                barrier.signal();
                if let Some(client) = surface.client() {
                    clients.insert(client.id(), client);
                }
            }
        });
        self.unblock(clients);
    }

    /// Collects the presentation callbacks of every surface shown in this frame.
    pub fn presentation_feedback(&self, output: &Output, states: &RenderElementStates) -> OutputPresentationFeedback {
        let mut feedback = OutputPresentationFeedback::new(output);
        let flags = |surface: &WlSurface, _: &SurfaceData| surface_presentation_feedback_flags_from_states(surface, None, states);
        for window in self.paced_windows() {
            window.take_presentation_feedback(&mut feedback, surface_primary_scanout_output, flags);
        }
        feedback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Time<Monotonic> {
        Duration::from_millis(ms).into()
    }

    #[test]
    fn next_frame_lands_on_a_refresh() {
        let refresh = Duration::from_millis(10);
        assert_eq!(next_frame(at(100), None, refresh), at(110));
        assert_eq!(next_frame(at(103), Some(at(100)), refresh), at(110));
        assert_eq!(next_frame(at(125), Some(at(100)), refresh), at(130));
        assert_eq!(next_frame(at(110), Some(at(100)), refresh), at(120));
    }
}
