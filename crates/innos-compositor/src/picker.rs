//! The file picker. The native shell, and through the socket here other programs in the session like
//! the desktop portal, ask for one; the native shell draws it as a window, and its answer goes back
//! to whoever asked.

use std::{
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
};

use innos_desktop_protocol::{PICKER_SOCKET, Pick, Picked};
use serde_json::Value;
use smithay::reexports::calloop::{Interest, Mode, PostAction, generic::Generic};

use crate::{
    bridge::{Area, Bridge, Message, Request, Saved},
    state::State,
    wm::Layout,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Asker {
    Bridge { native: bool, seq: u64 },
    Socket { client: u64, seq: u64 },
}

pub struct Waiting {
    asker: Asker,
    window: u32,
}

#[derive(Default)]
pub struct Pickers {
    waiting: Vec<(u64, Waiting)>,
    next: u64,
    clients: Vec<(u64, Bridge)>,
    next_client: u64,
}

const SIZE: (i32, i32) = (920, 600);

fn socket_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|dir| PathBuf::from(dir).join(PICKER_SOCKET))
}

pub fn listen(state: &mut State) {
    let Some(path) = socket_path() else {
        tracing::warn!("no XDG_RUNTIME_DIR, so Linux apps can't open the file picker");
        return;
    };
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path).and_then(|l| l.set_nonblocking(true).map(|()| l)) {
        Ok(listener) => listener,
        Err(error) => return tracing::warn!(%error, "couldn't listen for file picker requests"),
    };
    let inserted = state.handle.insert_source(Generic::new(listener, Interest::READ, Mode::Level), |_, listener, state| {
        while let Ok((stream, _)) = listener.accept() {
            state.add_picker_client(stream);
        }
        Ok(PostAction::Continue)
    });
    if let Err(error) = inserted {
        tracing::warn!(%error, "couldn't watch for file picker requests");
    }
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl State {
    fn add_picker_client(&mut self, stream: UnixStream) {
        let bridge = match Bridge::new(stream) {
            Ok(bridge) => bridge,
            Err(error) => return tracing::warn!(%error, "couldn't take a file picker request"),
        };
        let id = self.pickers.next_client;
        self.pickers.next_client += 1;
        let watched = bridge.source().map_err(|e| e.to_string()).and_then(|source| {
            self.handle
                .insert_source(Generic::new(source, Interest::READ, Mode::Level), move |_, _, state| {
                    Ok(if state.on_picker_client(id) { PostAction::Continue } else { PostAction::Remove })
                })
                .map_err(|e| e.to_string())
        });
        match watched {
            Ok(_) => self.pickers.clients.push((id, bridge)),
            Err(error) => tracing::warn!(%error, "couldn't watch a file picker request"),
        }
    }

    fn picker_client(&mut self, id: u64) -> Option<&mut Bridge> {
        self.pickers.clients.iter_mut().find(|(c, _)| *c == id).map(|(_, b)| b)
    }

    /// Whether the client is still there.
    fn on_picker_client(&mut self, id: u64) -> bool {
        let Some(bridge) = self.picker_client(id) else { return false };
        let messages = match bridge.read() {
            Ok(Some(messages)) => messages,
            Ok(None) | Err(_) => {
                self.drop_picker_client(id);
                return false;
            }
        };
        for Message { seq, request, .. } in messages {
            match request {
                Ok(Request::PickFiles(pick)) => {
                    let parent = self.focused_window();
                    self.start_pick(Asker::Socket { client: id, seq }, pick, parent);
                }
                Ok(_) => self.answer_pick(Asker::Socket { client: id, seq }, Err("only file picker requests come here".into())),
                Err(error) => self.answer_pick(Asker::Socket { client: id, seq }, Err(error)),
            }
        }
        self.flush();
        true
    }

    fn drop_picker_client(&mut self, id: u64) {
        self.pickers.clients.retain(|(c, _)| *c != id);
        let gone: Vec<u32> = self
            .pickers
            .waiting
            .iter()
            .filter(|(_, w)| matches!(w.asker, Asker::Socket { client, .. } if client == id))
            .map(|(_, w)| w.window)
            .collect();
        self.pickers.waiting.retain(|(_, w)| !gone.contains(&w.window));
        for window in gone {
            self.close(window);
        }
    }

    pub fn flush_pickers(&mut self) {
        let mut broken = Vec::new();
        for (id, bridge) in &mut self.pickers.clients {
            if bridge.flush().is_err() {
                broken.push(*id);
            }
        }
        for id in broken {
            self.drop_picker_client(id);
        }
    }

    fn answer_pick(&mut self, asker: Asker, result: Result<Value, String>) {
        let bridge = match asker {
            Asker::Bridge { native, .. } => self.bridge_for(native),
            Asker::Socket { client, .. } => self.picker_client(client),
        };
        let seq = match asker {
            Asker::Bridge { seq, .. } | Asker::Socket { seq, .. } => seq,
        };
        if let Some(bridge) = bridge {
            bridge.reply(seq, result);
        }
    }

    /// Opens a picker window over `parent`, or in the middle of the screen the pointer is on.
    pub fn start_pick(&mut self, asker: Asker, mut pick: Pick, parent: Option<u32>) {
        if self.home.is_empty() {
            return self.answer_pick(asker, Err("the desktop isn't ready yet".into()));
        }
        let id = self.pickers.next;
        self.pickers.next += 1;
        pick.id = id;
        let route = match serde_json::to_string(&pick) {
            Ok(route) => route,
            Err(error) => return self.answer_pick(asker, Err(error.to_string())),
        };
        let url = format!("{}?window=picker&route={}", self.home.split('?').next().unwrap_or(&self.home), encode(&route));
        let saved = self.picker_place(parent);
        let window = self.open(format!("picker/{id}"), url, None, saved, None);
        let Some(window) = window.as_u64().map(|w| w as u32) else {
            return self.answer_pick(asker, Err("the picker didn't open".into()));
        };
        tracing::info!(id, window, ?parent, "opening the file picker");
        self.pickers.waiting.push((id, Waiting { asker, window }));
    }

    fn picker_place(&self, parent: Option<u32>) -> Option<Saved> {
        let (area, bars, _) = self.screen(self.pointer_screen())?;
        let w = SIZE.0.min(area.size.w - 64);
        let h = SIZE.1.min(area.size.h - bars.top - bars.dock - 32);
        let over = parent
            .and_then(|p| self.native(p))
            .and_then(|n| n.rect)
            .filter(|r| area.overlaps(*r))
            .map(|r| (r.loc.x - area.loc.x + r.size.w / 2, r.loc.y - area.loc.y + r.size.h / 2));
        let (cx, cy) = over.unwrap_or((area.size.w / 2, bars.top + (area.size.h - bars.top - bars.dock) / 2));
        let x = (cx - w / 2).clamp(0, (area.size.w - w).max(0));
        let y = (cy - h / 2).clamp(bars.top, (area.size.h - bars.dock - h).max(bars.top));
        Some(Saved {
            layout: Layout::Free,
            float: Layout::Free,
            rect: Some(Area { x, y, w, h }),
            back: None,
            minimized: false,
        })
    }

    pub fn finish_pick(&mut self, id: u64, picked: Option<Picked>) {
        let Some(index) = self.pickers.waiting.iter().position(|(p, _)| *p == id) else { return };
        let (_, waiting) = self.pickers.waiting.remove(index);
        let answer = picked.map_or(Ok(Value::Null), |p| serde_json::to_value(p).map_err(|e| e.to_string()));
        self.answer_pick(waiting.asker, answer);
        self.close(waiting.window);
    }

    /// A window went away; if it was a picker nobody answered, it was cancelled.
    pub fn picker_window_gone(&mut self, window: u32) {
        if let Some(id) = self.pickers.waiting.iter().find(|(_, w)| w.window == window).map(|(id, _)| *id) {
            self.finish_pick(id, None);
        }
    }
}
