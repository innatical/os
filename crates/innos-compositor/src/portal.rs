//! Runs `innos-portal`, which serves Linux apps on the session bus. It gets a private connection, so
//! nothing else in the session can speak for it.

use std::{
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    process::{Child, Command},
    time::{Duration, Instant},
};

use innos_desktop_protocol::{PortalRequest, PortalState};
use smithay::reexports::calloop::{
    Interest, Mode, PostAction,
    generic::Generic,
    timer::{TimeoutAction, Timer},
};

use crate::{
    bridge::{Bridge, Message},
    picker::Asker,
    state::State,
};

const TRIES: u32 = 6;
const SETTLED: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Portal {
    running: Option<Running>,
    failures: u32,
}

struct Running {
    bridge: Bridge,
    child: Child,
    since: Instant,
    told: Option<PortalState>,
}

impl Portal {
    pub fn bridge(&mut self) -> Option<&mut Bridge> {
        self.running.as_mut().map(|r| &mut r.bridge)
    }
}

pub fn start(state: &mut State) {
    if let Err(error) = state.spawn_portal() {
        tracing::warn!(%error, "couldn't start innos-portal, so Linux apps can't open the file picker or follow the accent");
    }
}

impl State {
    fn spawn_portal(&mut self) -> io::Result<()> {
        let (ours, theirs) = UnixStream::pair()?;
        let bridge = Bridge::new(ours)?;
        let source = bridge.source()?;
        let mut command = Command::new("innos-portal");
        command.env("INNOS_DESKTOP_FD", theirs.as_raw_fd().to_string());
        crate::keep_open(&mut command, [theirs.as_raw_fd()]);
        let child = command.spawn()?;
        tracing::info!(pid = child.id(), "started innos-portal");
        self.portal.running = Some(Running { bridge, child, since: Instant::now(), told: None });
        self.handle
            .insert_source(Generic::new(source, Interest::READ, Mode::Level), |_, _, state| {
                state.on_portal();
                Ok(if state.portal.running.is_some() { PostAction::Continue } else { PostAction::Remove })
            })
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(())
    }

    fn on_portal(&mut self) {
        let Some(bridge) = self.portal.bridge() else { return };
        let messages = match bridge.read::<PortalRequest>() {
            Ok(Some(messages)) => messages,
            Ok(None) | Err(_) => return self.drop_portal(),
        };
        for Message { seq, request, .. } in messages {
            match request {
                Ok(PortalRequest::PickFiles(pick)) => {
                    let parent = self.focused_window();
                    self.start_pick(Asker::Portal { seq }, pick, parent);
                }
                Ok(PortalRequest::Confirm { app, reason }) => {
                    let named = app.and_then(|app| self.confined.name(&app).or_else(|| self.app_named(&app)));
                    let app = named.map_or_else(|| "An app".into(), |name| crate::confine::shown_name(name.as_ref()));
                    self.confirm(crate::confirm::Asker::Portal { seq }, app, reason);
                }
                Ok(PortalRequest::Cancel { request }) => {
                    self.cancel_portal_pick(request);
                    self.cancel_portal_confirm(Some(request));
                }
                Ok(PortalRequest::OpenLink { app, link }) => {
                    let opened = self.open_link(&app, &link);
                    if let Some(bridge) = self.portal.bridge() {
                        bridge.reply(seq, opened.map(|()| serde_json::Value::Null));
                    }
                }
                Err(error) => {
                    if let Some(bridge) = self.portal.bridge() {
                        bridge.reply(seq, Err(error));
                    }
                }
            }
        }
        self.flush();
    }

    pub fn flush_portal(&mut self) {
        let now = PortalState { look: self.look.clone(), hdr: self.hdr_on() };
        if let Some(running) = self.portal.running.as_mut()
            && running.told.as_ref() != Some(&now)
        {
            running.bridge.portal_state(&now);
            running.told = Some(now);
        }
        if let Some(Err(error)) = self.portal.bridge().map(Bridge::flush) {
            tracing::warn!(%error, "innos-portal went away");
            self.drop_portal();
        }
    }

    fn drop_portal(&mut self) {
        let Some(mut running) = self.portal.running.take() else { return };
        self.close_portal_picks();
        self.cancel_portal_confirm(None);
        let _ = running.child.kill();
        match running.child.wait() {
            Ok(status) => tracing::warn!(%status, "innos-portal exited"),
            Err(error) => tracing::warn!(%error, "couldn't collect innos-portal"),
        }
        if running.since.elapsed() > SETTLED {
            self.portal.failures = 0;
        }
        self.portal.failures += 1;
        if self.portal.failures >= TRIES {
            return tracing::error!("innos-portal keeps failing, so Linux apps can't open the file picker or follow the accent");
        }
        let timer = Timer::from_duration(Duration::from_secs(1 << (self.portal.failures - 1)));
        let _ = self.handle.insert_source(timer, |_, _, state| {
            start(state);
            TimeoutAction::Drop
        });
    }
}
