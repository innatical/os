//! Apps that aren't part of the system, like AppImages, which run confined. innos starts `innos-confine` for each and
//! gives us its private connection; the desktop UI draws its questions, and only our answer counts.

use std::{
    fs::File,
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    net::Shutdown,
    os::unix::{fs::FileExt, net::UnixStream},
    path::{Path, PathBuf},
    time::Duration,
};

use innos_desktop_protocol::{AppPermissions, Argument, FromConfined, Permission, Publisher, Question as About, Request, ToConfined};
use serde_json::json;
use smithay::{
    backend::input::InputTime,
    reexports::calloop::{Interest, Mode, PostAction, generic::Generic},
};

use crate::{
    confirm::Check,
    settings::Work,
    state::{Native, State},
};

/// How big a question is until it says how tall it has to be.
pub const SIZE: (i32, i32) = (460, 300);
const MIN_HEIGHT: i32 = 160;
const LONGEST_NAME: usize = 60;

#[derive(Clone, Copy)]
pub struct Opener {
    pub native: bool,
    pub seq: u64,
}

pub enum Source {
    File(PathBuf),
    /// An app from the store, by ID.
    Store(String),
}

pub struct Start {
    pub source: Source,
    pub name: String,
    pub args: Vec<Argument>,
    /// A file to open in the app.
    pub opening: Option<PathBuf>,
}

pub fn is_question(native: &Native) -> bool {
    native.key.starts_with("permission/")
}

struct Question {
    id: u64,
    window: u32,
    /// For a question that takes a password to say yes to.
    check: Option<Check>,
    checking: bool,
}

struct Program {
    id: u64,
    name: String,
    stream: UnixStream,
    inbox: Vec<u8>,
    opener: Option<Opener>,
    asking: Option<Question>,
    /// Which app it is, once it has started.
    app: Option<String>,
    publisher: Option<Publisher>,
    kept: Vec<String>,
}

#[derive(Default)]
pub struct Confined {
    programs: Vec<Program>,
    next: u64,
}

impl Confined {
    pub fn next(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn question(&mut self, id: u64) -> Option<&mut Question> {
        self.programs.iter_mut().find_map(|p| p.asking.as_mut().filter(|q| q.id == id))
    }

    pub fn takes_password(&mut self, id: u64) -> bool {
        self.question(id).is_some_and(|q| q.check.is_some())
    }

    pub fn start_check(&mut self, id: u64) -> Option<Check> {
        let question = self.question(id).filter(|q| !q.checking)?;
        let check = question.check.clone()?;
        question.checking = true;
        Some(check)
    }

    pub fn end_check(&mut self, id: u64) {
        if let Some(question) = self.question(id) {
            question.checking = false;
        }
    }

    /// What a running app is called, by its ID.
    pub fn name(&self, app: &str) -> Option<String> {
        self.programs.iter().find(|p| p.app.as_deref() == Some(app)).map(|p| p.name.clone())
    }
}

/// Whether a file is an app of its own, like an AppImage.
pub fn loose(file: &Path) -> bool {
    let mut start = [0; 11];
    file.is_file()
        && File::open(file).and_then(|f| f.read_exact_at(&mut start, 0)).is_ok()
        && start.starts_with(b"\x7fELF")
        && start.ends_with(b"AI\x02")
}

/// A file can be called anything, so this keeps its name from passing for part of the question.
pub fn shown_name(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let plain: String = name.chars().filter(|c| c.is_alphanumeric() || " .-_()+".contains(*c)).collect();
    if plain.chars().count() <= LONGEST_NAME {
        return plain;
    }
    plain.chars().take(LONGEST_NAME).chain(['…']).collect()
}

fn say(mut stream: &UnixStream, what: &ToConfined) -> io::Result<()> {
    let mut line = serde_json::to_vec(what)?;
    line.push(b'\n');
    stream.write_all(&line)
}

/// Asks a fresh `innos-confine` what this person's apps may do, after a change if there is one.
fn permissions(change: &ToConfined) -> io::Result<Vec<AppPermissions>> {
    let stream = crate::innos::new_program()?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    say(&stream, change)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    match serde_json::from_str(&line)? {
        FromConfined::Permissions { apps } => Ok(apps),
        FromConfined::Failed { error } => Err(io::Error::other(error)),
        _ => Err(io::Error::other("innos-confine said something else")),
    }
}

impl State {
    /// The work behind a request about what apps may do.
    pub fn permissions_work(&self, request: &Request) -> Option<Work> {
        let change = match request {
            Request::Permissions => ToConfined::Permissions,
            Request::SetPermission { app, what, allow } => ToConfined::Decide { app: app.clone(), what: what.clone(), allow: *allow },
            Request::ForgetApp { app } => ToConfined::Forget { app: app.clone() },
            _ => return None,
        };
        let running: Vec<(String, Vec<String>)> =
            self.confined.programs.iter().filter_map(|p| Some((p.app.clone()?, p.kept.clone()))).collect();
        Some(Box::new(move || {
            let mut apps = permissions(&change).map_err(|e| e.to_string())?;
            for app in &mut apps {
                app.name = shown_name(Path::new(&app.name));
                for (_, kept) in running.iter().filter(|(id, _)| *id == app.id) {
                    app.running = true;
                    app.kept.extend(kept.iter().filter(|what| app.answers.get(*what) != Some(&true)).cloned());
                }
            }
            serde_json::to_value(apps).map_err(|e| e.to_string())
        }))
    }

    pub fn end_app(&mut self, app: &str) {
        for program in self.confined.programs.iter().filter(|p| p.app.as_deref() == Some(app)) {
            let _ = program.stream.shutdown(Shutdown::Both);
        }
    }

    /// The confined app a request would start, if that's what it does.
    pub fn starts_confined(&mut self, request: &Request) -> Option<Start> {
        match request {
            Request::Launch { id } => self.apps.iter().find(|a| a.id == *id)?.confined(None),
            Request::OpenFile { path } => {
                let file = crate::pins::local(path).filter(|file| file.exists())?;
                if loose(&file) {
                    return Some(Start { name: shown_name(&file), source: Source::File(file), args: Vec::new(), opening: None });
                }
                self.app_for(&file)?.confined(Some(&file))
            }
            _ => None,
        }
    }

    pub fn start_confined(&mut self, start: Start, opener: Opener) {
        let name = start.name.clone();
        if let Err(error) = self.spawn_confined(start, Some(opener)) {
            tracing::warn!(%error, name, "couldn't start an app");
            self.answer_opener(opener, Err(error.to_string()));
        }
    }

    pub fn spawn_confined(&mut self, start: Start, opener: Option<Opener>) -> io::Result<()> {
        let stream = crate::innos::new_program()?;
        let text = |path: PathBuf| path.into_os_string().into_string().map_err(|_| ErrorKind::InvalidFilename);
        let (name, args) = (start.name, start.args);
        let opening = start.opening.map(text).transpose()?;
        let wayland = self.socket.to_string_lossy().into_owned();
        let start = match start.source {
            Source::File(file) => ToConfined::Start { path: text(file)?, args, opening, wayland },
            Source::Store(app) => ToConfined::StartStore { app, args, opening, wayland },
        };
        say(&stream, &start)?;
        stream.set_nonblocking(true)?;
        let source = stream.try_clone()?;
        let id = self.confined.next();
        tracing::info!(id, name, "starting an app confined");
        self.confined.programs.push(Program { id, name, stream, inbox: Vec::new(), opener, asking: None, app: None, publisher: None, kept: Vec::new() });
        self.handle
            .insert_source(Generic::new(source, Interest::READ, Mode::Level), move |_, _, state| {
                let running = state.on_confined(id);
                state.flush();
                Ok(if running { PostAction::Continue } else { PostAction::Remove })
            })
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(())
    }

    fn answer_opener(&mut self, opener: Opener, result: Result<(), String>) {
        if let Some(bridge) = self.bridge_for(opener.native) {
            bridge.reply(opener.seq, result.map(|()| json!(true)));
        }
    }

    fn confined(&mut self, id: u64) -> Option<&mut Program> {
        self.confined.programs.iter_mut().find(|p| p.id == id)
    }

    /// Reads what an app's `innos-confine` says. False once it's gone.
    fn on_confined(&mut self, id: u64) -> bool {
        let Some(program) = self.confined(id) else { return false };
        let mut buffer = [0; 4096];
        let gone = loop {
            match program.stream.read(&mut buffer) {
                Ok(0) => break true,
                Ok(n) => program.inbox.extend_from_slice(&buffer[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => break e.kind() != ErrorKind::WouldBlock,
            }
        };
        let mut heard = Vec::new();
        while let Some(end) = program.inbox.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = program.inbox.drain(..=end).collect();
            heard.extend(serde_json::from_slice::<FromConfined>(&line).inspect_err(|e| tracing::warn!("bad message from innos-confine: {e}")));
        }
        for message in heard {
            self.on_confined_message(id, message);
        }
        if gone {
            self.drop_confined(id);
        }
        !gone
    }

    fn on_confined_message(&mut self, id: u64, message: FromConfined) {
        let Some(program) = self.confined(id) else { return };
        match message {
            FromConfined::Started { app, publisher } => {
                (program.app, program.publisher) = (Some(app), publisher);
                if let Some(opener) = program.opener.take() {
                    self.answer_opener(opener, Ok(()));
                }
            }
            FromConfined::Kept { what } => {
                if !program.kept.contains(&what) {
                    program.kept.push(what);
                }
            }
            FromConfined::Permissions { .. } => {}
            FromConfined::Failed { error } => {
                tracing::warn!(id, error, "an app didn't start");
                if let Some(opener) = program.opener.take() {
                    self.answer_opener(opener, Err(error));
                }
            }
            FromConfined::Ask { what } => self.ask_about(id, About::Folder(what)),
            FromConfined::Same { name } => self.ask_about(id, About::Same(shown_name(Path::new(&name)))),
            FromConfined::Service { app, publisher, powers, more } => {
                program.publisher = Some(publisher);
                self.ask_about(id, About::Service { app, powers, more });
            }
        }
    }

    fn ask_about(&mut self, id: u64, about: About) {
        let Some(program) = self.confined(id) else { return };
        let (app, publisher) = (program.name.clone(), program.publisher.clone());
        let question = self.confined.next();
        tracing::info!(id, app, ?about, "asking for permission");
        let check = match &about {
            About::Service { app, powers, .. } => Some(Check::Service { app: app.clone(), powers: powers.clone() }),
            _ => None,
        };
        let permission = Permission { id: question, app, publisher, about };
        let window = self.open_dialog("permission", question, &permission, SIZE, None);
        let Some(program) = self.confined(id) else { return };
        match window {
            Some(window) => program.asking = Some(Question { id: question, window, check, checking: false }),
            None => drop(say(&program.stream, &ToConfined::Answer { allow: None })),
        }
    }

    fn drop_confined(&mut self, id: u64) {
        let Some(at) = self.confined.programs.iter().position(|p| p.id == id) else { return };
        let program = self.confined.programs.remove(at);
        if let Some(opener) = program.opener {
            self.answer_opener(opener, Err("the app didn't start".into()));
        }
        if let Some(question) = program.asking {
            self.close(question.window);
        }
        tracing::info!(id, name = program.name, "an app ended");
    }

    /// Nothing means the question was closed without an answer.
    pub fn answer_question(&mut self, id: u64, allow: Option<bool>) {
        let asked = self.confined.programs.iter_mut().find(|p| p.asking.as_ref().is_some_and(|q| q.id == id));
        let Some(program) = asked else { return };
        let question = program.asking.take();
        if let Err(error) = say(&program.stream, &ToConfined::Answer { allow }) {
            tracing::warn!(%error, "couldn't pass on an answer");
        }
        if let Some(question) = question {
            self.close(question.window);
        }
    }

    pub fn question_window_gone(&mut self, window: u32) {
        let question = self.confined.programs.iter().find_map(|p| p.asking.as_ref().filter(|q| q.window == window));
        if let Some(id) = question.map(|q| q.id) {
            self.answer_question(id, None);
        }
    }

    /// Makes a question as tall as what's in it, around the same middle.
    pub fn fit_question(&mut self, id: u64, height: i32) {
        let key = format!("permission/{id}");
        let Some(native) = self.natives.iter().find(|n| n.key == key) else { return };
        let (window, screen) = (native.id, native.screen);
        let Some((area, bars, _)) = self.screen(screen) else { return };
        let most = area.size.h - bars.top - bars.dock - 32;
        let height = height.min(most).max(MIN_HEIGHT);
        let (top, bottom) = (bars.top, area.size.h - bars.dock - height);
        self.change(window, |native| {
            if let Some(rect) = &mut native.free {
                rect.loc.y = (rect.loc.y + (rect.size.h - height) / 2).min(bottom).max(top);
                rect.size.h = height;
            }
        });
        // Its buttons moved, so a pointer that stays still is over something else now.
        if let Some(pointer) = self.seat.get_pointer().filter(|p| !p.is_grabbed()) {
            self.pointer_to(pointer.current_location(), InputTime::now());
        }
    }

    /// An app is stopped until its question is answered, so no other window may cover it.
    pub fn questions_on_top(&mut self) {
        self.natives.sort_by_key(|n| is_question(n) && !n.minimized);
    }

    /// The app may have ended before its question's window appeared, which couldn't be closed until now.
    pub fn close_if_unwanted_question(&mut self, window: u32) {
        let question = self.native(window).is_some_and(is_question);
        if question && !self.confirms.owns(window) && !self.confined.programs.iter().any(|p| p.asking.as_ref().is_some_and(|q| q.window == window)) {
            self.close(window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_files_name_cant_pass_for_the_question() {
        assert_eq!(shown_name(Path::new("/x/Acme-1.2.AppImage")), "Acme-1.2.AppImage");
        assert_eq!(shown_name(Path::new("/x/Acme\u{202e}” is safe.\n“")), "Acme is safe.");
        assert_eq!(shown_name(Path::new(&"a".repeat(200))).chars().count(), LONGEST_NAME + 1);
    }

    #[test]
    fn only_appimages_are_loose() {
        let file = std::env::temp_dir().join(format!("innos-loose-{}", std::process::id()));
        for (start, expected) in [(&b"\x7fELF\x02\x01\x01\x00AI\x02rest"[..], true), (b"\x7fELF\x02\x01\x01\x00\0\0\0rest", false), (b"#!/bin/sh AI\x02", false), (b"", false)] {
            std::fs::write(&file, start).unwrap();
            assert_eq!(loose(&file), expected);
        }
        let _ = std::fs::remove_file(file);
    }
}
