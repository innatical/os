//! The file picker. The desktop UI and `innos-portal` ask for one; the desktop UI draws it as a
//! window, and its answer goes back to whoever asked.

use innos_desktop_protocol::{Pick, Picked};
use serde::Serialize;
use serde_json::Value;

use crate::{
    bridge::{Area, Saved},
    state::State,
    wm::Layout,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Asker {
    Bridge { native: bool, seq: u64 },
    Portal { seq: u64 },
}

pub struct Waiting {
    asker: Asker,
    window: u32,
}

#[derive(Default)]
pub struct Pickers {
    waiting: Vec<(u64, Waiting)>,
    next: u64,
}

const SIZE: (i32, i32) = (920, 600);

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl State {
    /// Closes the picker the portal opened with this request.
    pub fn cancel_portal_pick(&mut self, seq: u64) {
        if let Some(id) = self.pickers.waiting.iter().find(|(_, w)| w.asker == Asker::Portal { seq }).map(|(id, _)| *id) {
            self.finish_pick(id, None);
        }
    }

    /// Closes every picker the portal opened, since nobody is left to hear the answers.
    pub fn close_portal_picks(&mut self) {
        let (gone, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.pickers.waiting).into_iter().partition(|(_, w)| matches!(w.asker, Asker::Portal { .. }));
        self.pickers.waiting = kept;
        for (_, waiting) in gone {
            self.close(waiting.window);
        }
    }

    fn answer_pick(&mut self, asker: Asker, result: Result<Value, String>) {
        let bridge = match asker {
            Asker::Bridge { native, .. } => self.bridge_for(native),
            Asker::Portal { .. } => self.portal.bridge(),
        };
        let seq = match asker {
            Asker::Bridge { seq, .. } | Asker::Portal { seq } => seq,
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
        let Some(window) = self.open_dialog("picker", id, &pick, SIZE, parent) else {
            return self.answer_pick(asker, Err("the picker didn't open".into()));
        };
        tracing::info!(id, window, ?parent, "opening the file picker");
        self.pickers.waiting.push((id, Waiting { asker, window }));
    }

    /// Has the desktop UI draw a window of its own over `parent`. `kind` tells it which, and `route` what's in it.
    pub fn open_dialog(&mut self, kind: &str, id: u64, route: &impl Serialize, size: (i32, i32), parent: Option<u32>) -> Option<u32> {
        let route = serde_json::to_string(route).ok()?;
        let url = format!("{}?window={kind}&route={}", self.home.split('?').next().unwrap_or(&self.home), encode(&route));
        let saved = self.dialog_place(size, parent);
        self.open(format!("{kind}/{id}"), url, None, saved, None).as_u64().map(|window| window as u32)
    }

    fn dialog_place(&self, size: (i32, i32), parent: Option<u32>) -> Option<Saved> {
        let (area, bars, _) = self.screen(self.pointer_screen())?;
        let w = size.0.min(area.size.w - 64);
        let h = size.1.min(area.size.h - bars.top - bars.dock - 32);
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

    /// A picker cancelled before its window appeared couldn't be closed until now.
    pub fn close_if_unwanted_picker(&mut self, window: u32) {
        let picker = self.native(window).is_some_and(|n| n.key.starts_with("picker/"));
        if picker && !self.pickers.waiting.iter().any(|(_, w)| w.window == window) {
            self.close(window);
        }
    }

    /// A window went away; if it was a picker nobody answered, it was cancelled.
    pub fn picker_window_gone(&mut self, window: u32) {
        if let Some(id) = self.pickers.waiting.iter().find(|(_, w)| w.window == window).map(|(id, _)| *id) {
            self.finish_pick(id, None);
        }
    }
}
