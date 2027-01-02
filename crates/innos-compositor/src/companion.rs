//! Runs `innos-companion`, which paired phones talk to. Its private connection can only lock the screen and
//! exchange what's on the clipboard, and innos keeps its key where the session's programs can't read it.

use std::{
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    process::{Child, Command},
    sync::mpsc,
    time::{Duration, Instant},
};

use innos_desktop_protocol::{CompanionEvent, CompanionRequest, Event, Phones};
use serde_json::{Value, json};
use smithay::reexports::calloop::{
    Interest, Mode, PostAction,
    channel::{Event as ChannelEvent, Sender, channel},
    generic::Generic,
    timer::{TimeoutAction, Timer},
};

use crate::{
    bridge::{Bridge, Message},
    state::State,
};

const TRIES: u32 = 6;
const SETTLED: Duration = Duration::from_secs(60);

enum Loaded {
    Kept(Result<Option<Value>, String>),
    /// The answer to a request of the companion with this process ID.
    Account { pid: u32, seq: u64, answer: Result<Value, String> },
    SignedOut { native: bool, seq: u64, answer: Result<(), String> },
}

#[derive(Default)]
pub struct Companion {
    running: Option<Running>,
    failures: u32,
    phones: Phones,
    loaded: Option<Sender<Loaded>>,
    saves: Option<mpsc::Sender<Value>>,
}

struct Running {
    bridge: Bridge,
    child: Child,
    since: Instant,
    locked: bool,
}

pub fn start(state: &mut State) {
    if !crate::innos::can_unlock() {
        return;
    }
    let (loaded, arrived) = channel();
    let inserted = state.handle.insert_source(arrived, |event, _, state| {
        if let ChannelEvent::Msg(loaded) = event {
            state.companion_loaded(loaded);
        }
    });
    if let Err(error) = inserted {
        return tracing::warn!(%error, "phones can't be used with this desktop");
    }
    let (saves, waiting) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for saved in waiting {
            if let Err(error) = crate::innos::save_companion(&saved) {
                tracing::error!(error, "the paired phones weren't saved");
            }
        }
    });
    state.companion.loaded = Some(loaded);
    state.companion.saves = Some(saves);
    state.load_companion();
}

impl State {
    fn load_companion(&self) {
        let Some(loaded) = self.companion.loaded.clone() else { return };
        std::thread::spawn(move || drop(loaded.send(Loaded::Kept(crate::innos::companion()))));
    }

    fn ask_account(&self, seq: u64, computer: Value) {
        let (Some(loaded), Some(running)) = (self.companion.loaded.clone(), &self.companion.running) else { return };
        let pid = running.child.id();
        std::thread::spawn(move || {
            let answer = crate::innos::account_phones(&computer);
            drop(loaded.send(Loaded::Account { pid, seq, answer }));
        });
    }

    fn answer_phones(&mut self, native: bool, seq: u64, answer: Result<(), String>) {
        if let Some(bridge) = self.bridge_for(native) {
            bridge.reply(seq, answer.map(|()| Value::Null));
        }
        self.flush();
    }

    pub fn sign_out_phone(&mut self, native: bool, seq: u64, key: String) {
        match self.companion.loaded.clone() {
            Some(loaded) => drop(std::thread::spawn(move || {
                let answer = crate::innos::sign_out_phone(&key);
                drop(loaded.send(Loaded::SignedOut { native, seq, answer }));
            })),
            None => self.answer_phones(native, seq, Err("phones can't be used with this desktop".into())),
        }
    }

    fn companion_loaded(&mut self, loaded: Loaded) {
        let kept = match loaded {
            Loaded::Kept(kept) => kept,
            Loaded::Account { pid, seq, answer } => {
                if let Some(running) = self.companion.running.as_mut().filter(|r| r.child.id() == pid) {
                    running.bridge.reply(seq, answer);
                }
                return self.flush_companion();
            }
            Loaded::SignedOut { native, seq, answer } => return self.answer_phones(native, seq, answer),
        };
        let started = kept.and_then(|saved| self.spawn_companion(saved).map_err(|e| e.to_string()));
        if let Err(error) = started {
            tracing::warn!(error, "couldn't start innos-companion");
            self.retry_companion();
        }
    }

    fn spawn_companion(&mut self, saved: Option<Value>) -> io::Result<()> {
        let (ours, theirs) = UnixStream::pair()?;
        let mut bridge = Bridge::new(ours)?;
        let source = bridge.source()?;
        let mut command = Command::new("innos-companion");
        command.env("INNOS_DESKTOP_FD", theirs.as_raw_fd().to_string());
        crate::keep_open(&mut command, [theirs.as_raw_fd()]);
        let child = command.spawn()?;
        tracing::info!(pid = child.id(), "started innos-companion");
        bridge.companion_event(&CompanionEvent::Start { saved });
        self.companion.running = Some(Running { bridge, child, since: Instant::now(), locked: false });
        self.handle
            .insert_source(Generic::new(source, Interest::READ, Mode::Level), |_, _, state| {
                state.on_companion();
                Ok(if state.companion.running.is_some() { PostAction::Continue } else { PostAction::Remove })
            })
            .map_err(|e| io::Error::other(e.to_string()))?;
        self.flush_companion();
        Ok(())
    }

    fn on_companion(&mut self) {
        let Some(running) = self.companion.running.as_mut() else { return };
        let messages = match running.bridge.read::<CompanionRequest>() {
            Ok(Some(messages)) => messages,
            Ok(None) | Err(_) => return self.drop_companion(),
        };
        for Message { seq, request, .. } in messages {
            if let Ok(CompanionRequest::Account { key, name, now }) = request {
                self.ask_account(seq, json!({ "key": key, "name": name, "now": now }));
                continue;
            }
            let answer = request.and_then(|request| self.companion_request(request));
            if let Some(running) = self.companion.running.as_mut() {
                running.bridge.reply(seq, answer);
            }
        }
        self.flush();
    }

    fn companion_request(&mut self, request: CompanionRequest) -> Result<Value, String> {
        match request {
            CompanionRequest::Save { saved } => {
                if let Some(saves) = &self.companion.saves {
                    let _ = saves.send(saved);
                }
            }
            CompanionRequest::Phones(phones) => self.phones_changed(phones),
            CompanionRequest::Lock => self.lock()?,
            CompanionRequest::Copy { .. } | CompanionRequest::Copied if self.locked => {
                return Err("the screen is locked".into());
            }
            CompanionRequest::Copy { text } => self.copy_text(text),
            CompanionRequest::Copied => {
                return serde_json::to_value(self.copied_text()).map_err(|e| e.to_string());
            }
            CompanionRequest::Account { .. } => return Err("that's answered later".into()),
        }
        Ok(Value::Null)
    }

    fn phones_changed(&mut self, phones: Phones) {
        if self.companion.phones == phones {
            return;
        }
        self.companion.phones = phones.clone();
        let event = Event::Phones(phones);
        self.bridge.event(&event);
        if let Some(native) = self.native_bridge.as_mut() {
            native.event(&event);
        }
    }

    pub fn phones(&self) -> &Phones {
        &self.companion.phones
    }

    pub fn tell_companion(&mut self, event: &CompanionEvent) -> Result<(), String> {
        let running = self.companion.running.as_mut().ok_or("phones can't be used right now")?;
        running.bridge.companion_event(event);
        Ok(())
    }

    pub fn flush_companion(&mut self) {
        let locked = self.locked;
        let Some(running) = self.companion.running.as_mut() else { return };
        if running.locked != locked {
            running.locked = locked;
            running.bridge.companion_event(&CompanionEvent::Locked { locked });
        }
        if let Err(error) = running.bridge.flush() {
            tracing::warn!(%error, "innos-companion went away");
            self.drop_companion();
        }
    }

    fn drop_companion(&mut self) {
        let Some(mut running) = self.companion.running.take() else { return };
        let _ = running.child.kill();
        match running.child.wait() {
            Ok(status) => tracing::warn!(%status, "innos-companion exited"),
            Err(error) => tracing::warn!(%error, "couldn't collect innos-companion"),
        }
        let mut phones = self.companion.phones.clone();
        phones.code = None;
        phones.phones.iter_mut().for_each(|phone| phone.connected = false);
        self.phones_changed(phones);
        if running.since.elapsed() > SETTLED {
            self.companion.failures = 0;
        }
        self.retry_companion();
    }

    fn retry_companion(&mut self) {
        self.companion.failures += 1;
        if self.companion.failures >= TRIES {
            return tracing::error!("innos-companion keeps failing, so phones can't reach this computer");
        }
        let timer = Timer::from_duration(Duration::from_secs(1 << (self.companion.failures - 1)));
        let _ = self.handle.insert_source(timer, |_, _, state| {
            state.load_companion();
            TimeoutAction::Drop
        });
    }
}
