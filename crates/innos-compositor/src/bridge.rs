use std::{
    io::{self, ErrorKind, Read, Write},
    os::unix::net::UnixStream,
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub use innos_desktop_protocol::{Area, CompanionEvent, Event, FrameState, Info, PortalState, Request, Saved, WindowState};
use serde_json::{Value, json};
use smithay::utils::Rectangle;

use crate::wm::Rect;

pub trait AreaExt {
    fn rect(self) -> Rect;
}

impl AreaExt for Area {
    fn rect(self) -> Rect {
        Rectangle::new((self.x, self.y).into(), (self.w.max(1), self.h.max(1)).into())
    }
}

pub fn area(rect: Rect) -> Area {
    Area { x: rect.loc.x, y: rect.loc.y, w: rect.size.w, h: rect.size.h }
}

#[derive(Deserialize)]
struct Incoming {
    seq: u64,
    #[serde(default)]
    view: Option<u32>,
    body: Value,
}

pub struct Message<R> {
    pub seq: u64,
    pub view: Option<u32>,
    pub request: Result<R, String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Outgoing<'a> {
    Ok { seq: u64, ok: Value },
    Error { seq: u64, error: String },
    Event { event: &'a Event },
    Command { command: Value },
    ViewEvent { event: &'a Event, view: u32 },
}

pub struct Bridge {
    stream: UnixStream,
    inbox: Vec<u8>,
    outbox: Vec<u8>,
}

impl Bridge {
    pub fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self { stream, inbox: Vec::new(), outbox: Vec::new() })
    }

    pub fn source(&self) -> io::Result<UnixStream> {
        self.stream.try_clone()
    }

    pub fn event(&mut self, event: &Event) {
        self.push(&Outgoing::Event { event });
    }

    pub fn reply(&mut self, seq: u64, result: Result<Value, String>) {
        match result {
            Ok(ok) => self.push(&Outgoing::Ok { seq, ok }),
            Err(error) => self.push(&Outgoing::Error { seq, error }),
        }
    }

    fn push(&mut self, message: &impl Serialize) {
        serde_json::to_writer(&mut self.outbox, message).expect("bridge messages serialize");
        self.outbox.push(b'\n');
    }

    pub fn flush(&mut self) -> io::Result<()> {
        while !self.outbox.is_empty() {
            match (&self.stream).write(&self.outbox) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => drop(self.outbox.drain(..n)),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub fn event_for(&mut self, view: u32, event: &Event) {
        self.push(&Outgoing::ViewEvent { event, view });
    }

    pub fn portal_state(&mut self, state: &PortalState) {
        self.push(&json!({ "event": state }));
    }

    pub fn companion_event(&mut self, event: &CompanionEvent) {
        self.push(&json!({ "event": event }));
    }

    pub fn command(&mut self, command: Value) {
        self.push(&Outgoing::Command { command });
    }

    pub fn read<R: DeserializeOwned>(&mut self) -> io::Result<Option<Vec<Message<R>>>> {
        let mut buf = [0; 16 * 1024];
        loop {
            match (&self.stream).read(&mut buf) {
                Ok(0) => return Ok(None),
                Ok(n) => self.inbox.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        let mut requests = Vec::new();
        while let Some(end) = self.inbox.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.inbox.drain(..=end).collect();
            match serde_json::from_slice::<Incoming>(&line) {
                Ok(incoming) => requests.push(Message {
                    seq: incoming.seq,
                    view: incoming.view,
                    request: serde_json::from_value(incoming.body).map_err(|e| e.to_string()),
                }),
                Err(e) => tracing::warn!("bad bridge message: {e}"),
            }
        }
        Ok(Some(requests))
    }
}
