//! Asks for the person's password in a window of the desktop's own. Whoever asked only hears whether it was right.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use innos_desktop_protocol::{CompanionEvent, Permission, Publisher, Question, StoreApp, service::Power};
use serde_json::{Value, json};
use smithay::reexports::calloop::channel::Sender;

use crate::{confine::SIZE, state::State};

const LONGEST_REASON: usize = 120;
/// How long apps have to wait after the person cancelled. It doubles each time they cancel again.
const WAIT: Duration = Duration::from_secs(2);
const MOST_WAIT: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Asker {
    Bridge { native: bool, seq: u64 },
    /// Like the one before, but it gets a code to pair a phone with too.
    Pairing { native: bool, seq: u64 },
    Portal { seq: u64 },
}

impl Asker {
    fn app(self) -> bool {
        matches!(self, Self::Portal { .. })
    }
}

/// What a password is for.
#[derive(Clone)]
pub enum Check {
    Person,
    Service { app: String, powers: Vec<Power> },
}

impl Check {
    fn run(&self, username: Option<&str>, password: &str) -> Result<(), String> {
        match self {
            Self::Person => crate::innos::unlock(password),
            Self::Service { app, powers } => crate::innos::allow_service(app, powers, username, password),
        }
    }
}

pub struct Checked {
    native: bool,
    seq: u64,
    id: u64,
    answer: Result<(), String>,
}

struct Open {
    id: u64,
    window: u32,
    asker: Asker,
    check: Check,
    checking: bool,
}

/// How long apps have to leave the person alone.
#[derive(Default)]
struct Patience {
    cancelled: u32,
    until: Option<Instant>,
}

impl Patience {
    fn ended(&mut self, confirmed: bool, now: Instant) {
        if confirmed {
            *self = Self::default();
            return;
        }
        self.until = Some(now + WAIT.saturating_mul(1 << self.cancelled.min(16)).min(MOST_WAIT));
        self.cancelled += 1;
    }

    fn waiting(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }
}

pub struct Confirms {
    open: Option<Open>,
    patience: Patience,
    checked: Sender<Checked>,
}

impl Confirms {
    pub fn new(checked: Sender<Checked>) -> Self {
        Self { open: None, patience: Patience::default(), checked }
    }

    pub fn owns(&self, window: u32) -> bool {
        self.open.as_ref().is_some_and(|open| open.window == window)
    }
}

/// An app's reason as one line of ordinary text, so it can't pass for the window's own.
fn plain(reason: &str) -> String {
    let quote = |c: char| matches!(c, '"' | '“' | '”' | '„' | '‟' | '«' | '»');
    let shown = |c: &char| c.is_whitespace() || (!c.is_control() && (c.is_alphanumeric() || c.is_ascii_punctuation() || "’‘–—…€£¥".contains(*c)));
    let text: String = reason.chars().take(4 * LONGEST_REASON).map(|c| if quote(c) { '\'' } else { c }).filter(shown).collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= LONGEST_REASON {
        return text;
    }
    text.chars().take(LONGEST_REASON).chain(['…']).collect()
}

impl State {
    pub fn confirm(&mut self, asker: Asker, app: String, reason: String) {
        let reason = if asker.app() { plain(&reason) } else { reason };
        let opened = if reason.is_empty() {
            Err("give a reason".into())
        } else {
            let about = Question::Password { reason, own: !asker.app() };
            self.open_confirm(asker, app, None, about, Check::Person)
        };
        if let Err(error) = opened {
            self.answer_confirm(asker, Err(error));
        }
    }

    /// Asks whether a store app's service may run, going by the app's record and not by what the asker says it is.
    pub fn allow_service(&mut self, asker: Asker, app: &str, more: bool) {
        let record = StoreApp::read(Path::new(StoreApp::FOLDER), app).map_err(|e| e.to_string());
        let opened = record.and_then(|record| {
            let powers = record.service.ok_or("that app has no service")?.powers;
            let publisher = Publisher { name: record.publisher, vouched: true };
            let about = Question::Service { app: record.id.clone(), powers: powers.clone(), more };
            self.open_confirm(asker, record.name, Some(publisher), about, Check::Service { app: record.id, powers })
        });
        if let Err(error) = opened {
            self.answer_confirm(asker, Err(error));
        }
    }

    fn open_confirm(&mut self, asker: Asker, app: String, publisher: Option<Publisher>, about: Question, check: Check) -> Result<(), String> {
        if !crate::innos::can_unlock() {
            return Err("unavailable".into());
        }
        if self.locked {
            return Err("locked".into());
        }
        if asker.app() && self.confirms.patience.waiting(Instant::now()) {
            return Err("busy".into());
        }
        match self.confirms.open.as_ref().map(|open| (open.id, open.asker)) {
            // An app can't keep the desktop from asking.
            Some((id, other)) if other.app() && !asker.app() => self.finish_confirm(id, false),
            Some(_) => return Err("busy".into()),
            None => {}
        }
        let id = self.confined.next();
        tracing::info!(id, app, ?about, "asking for the password");
        let permission = Permission { id, app, publisher, about };
        let window = self.open_dialog("permission", id, &permission, SIZE, None).ok_or("unavailable")?;
        self.confirms.open = Some(Open { id, window, asker, check, checking: false });
        Ok(())
    }

    /// What a question takes a password for, whether it's ours or an app's that's starting. Nothing while one is being checked.
    fn start_check(&mut self, id: u64) -> Option<Check> {
        match self.confirms.open.as_mut().filter(|open| open.id == id) {
            Some(open) => (!std::mem::replace(&mut open.checking, true)).then(|| open.check.clone()),
            None => self.confined.start_check(id),
        }
    }

    /// What the window got. `native` and `seq` are its own request.
    pub fn confirmed(&mut self, native: bool, seq: u64, id: u64, username: Option<String>, password: Option<String>) {
        let Some(password) = password else {
            self.reply_to(native, seq, Ok(Value::Null));
            return self.answer_permission(id, None);
        };
        let Some(check) = self.start_check(id) else {
            return self.reply_to(native, seq, Ok(Value::Null));
        };
        let checked = self.confirms.checked.clone();
        std::thread::spawn(move || {
            let answer = check.run(username.as_deref(), &password);
            drop(checked.send(Checked { native, seq, id, answer }));
        });
    }

    /// What the person said in a permission window without giving a password, which is never enough for what needs one.
    pub fn answer_permission(&mut self, id: u64, allow: Option<bool>) {
        if self.confirms.open.as_ref().is_some_and(|open| open.id == id) {
            if allow != Some(true) {
                self.finish_confirm(id, false);
            }
        } else if allow != Some(true) || !self.confined.takes_password(id) {
            self.answer_question(id, allow);
        }
    }

    pub fn password_checked(&mut self, Checked { native, seq, id, answer }: Checked) {
        let right = answer.is_ok();
        self.reply_to(native, seq, answer.map(|()| Value::Null));
        if let Some(open) = self.confirms.open.as_mut().filter(|open| open.id == id) {
            open.checking = false;
            if right {
                self.finish_confirm(id, true);
            }
        } else {
            self.confined.end_check(id);
            if right {
                self.answer_question(id, Some(true));
            }
        }
        self.flush();
    }

    fn finish_confirm(&mut self, id: u64, confirmed: bool) {
        let Some(open) = self.confirms.open.take_if(|open| open.id == id) else { return };
        if open.asker.app() {
            self.confirms.patience.ended(confirmed, Instant::now());
        }
        let answer = match open.asker {
            Asker::Pairing { .. } if confirmed => self.tell_companion(&CompanionEvent::Pair { on: true }),
            _ => Ok(()),
        };
        self.answer_confirm(open.asker, answer.map(|()| confirmed));
        self.close(open.window);
    }

    fn answer_confirm(&mut self, asker: Asker, answer: Result<bool, String>) {
        let answer = answer.map(|confirmed| json!(confirmed));
        match asker {
            Asker::Bridge { native, seq } | Asker::Pairing { native, seq } => self.reply_to(native, seq, answer),
            Asker::Portal { seq } => {
                if let Some(bridge) = self.portal.bridge() {
                    bridge.reply(seq, answer);
                }
            }
        }
    }

    fn reply_to(&mut self, native: bool, seq: u64, answer: Result<Value, String>) {
        if let Some(bridge) = self.bridge_for(native) {
            bridge.reply(seq, answer);
        }
    }

    /// Takes back what an app asked for with this request, or whatever any app asked for.
    pub fn cancel_portal_confirm(&mut self, request: Option<u64>) {
        let open = self.confirms.open.as_ref();
        let id = open.filter(|open| match open.asker {
            Asker::Portal { seq } => request.is_none_or(|request| request == seq),
            _ => false,
        });
        if let Some(id) = id.map(|open| open.id) {
            self.finish_confirm(id, false);
        }
    }

    pub fn cancel_pairing(&mut self) {
        if self.confirms.open.as_ref().is_some_and(|open| matches!(open.asker, Asker::Pairing { .. })) {
            self.cancel_confirm();
        }
    }

    pub fn cancel_confirm(&mut self) {
        if let Some(id) = self.confirms.open.as_ref().map(|open| open.id) {
            self.finish_confirm(id, false);
        }
    }

    pub fn confirm_window_gone(&mut self, window: u32) {
        if self.confirms.owns(window) {
            self.cancel_confirm();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_apps_reason_stays_inside_its_quotes() {
        assert_eq!(plain("Delete the vault “acme”?"), "Delete the vault 'acme'?");
        assert_eq!(plain("Show it\n\n\u{202e}innaticalOS:\u{7} ok"), "Show it innaticalOS: ok");
        assert_eq!(plain(" \n\u{200b}"), "");
        assert_eq!(plain(&"a".repeat(900)).chars().count(), LONGEST_REASON + 1);
    }

    #[test]
    fn apps_wait_longer_each_time_theyre_turned_down() {
        let (mut patience, now) = (Patience::default(), Instant::now());
        assert!(!patience.waiting(now));
        patience.ended(false, now);
        assert!(patience.waiting(now) && !patience.waiting(now + WAIT));
        patience.ended(false, now);
        assert!(patience.waiting(now + WAIT) && !patience.waiting(now + 2 * WAIT));
        (0..40).for_each(|_| patience.ended(false, now));
        assert!(!patience.waiting(now + MOST_WAIT));
        patience.ended(true, now);
        assert!(!patience.waiting(now));
    }
}
