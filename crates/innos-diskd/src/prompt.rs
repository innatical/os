use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use crate::run::{Result, output};

const SCREEN: &str = "innos-unlock";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Password,
    Recovery,
    Either,
}

struct Screen {
    child: Child,
    say: ChildStdin,
    hear: BufReader<ChildStdout>,
}

/// The drawn unlock screen, or the plain text prompt when it can't run.
pub struct Prompt {
    screen: Option<Screen>,
    has_password: bool,
    problem: Option<String>,
}

fn start(program: &str, args: &[&str]) -> std::io::Result<Screen> {
    let mut child = Command::new(program).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let (say, hear) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"));
    Ok(Screen { child, say, hear: BufReader::new(hear) })
}

fn parse(line: &str) -> Option<(Kind, String)> {
    let (kind, typed) = line.strip_suffix('\n')?.split_once(' ')?;
    let kind = match kind {
        "password" => Kind::Password,
        "recovery" => Kind::Recovery,
        _ => return None,
    };
    Some((kind, typed.to_owned()))
}

impl Prompt {
    pub fn new(has_password: bool, layout: &str) -> Self {
        let kind = if has_password { "password" } else { "recovery" };
        let screen = start(SCREEN, &[kind, layout]).map_err(|e| eprintln!("innos: the unlock screen didn't start: {e}")).ok();
        Self { screen, has_password, problem: None }
    }

    pub fn read(&mut self) -> Result<(Kind, String)> {
        if let Some(screen) = &mut self.screen {
            let mut line = String::new();
            let read = screen.hear.read_line(&mut line);
            if let (Ok(_), Some(typed)) = (read, parse(&line)) {
                return Ok(typed);
            }
            self.give_up();
        }
        let typed = output("systemd-ask-password", &["--timeout=0", "--id=innos:recovery", &self.text()])?;
        let kind = if self.has_password { Kind::Either } else { Kind::Recovery };
        Ok((kind, typed.strip_suffix('\n').unwrap_or(&typed).to_owned()))
    }

    fn text(&self) -> String {
        match (&self.problem, self.has_password) {
            (None, true) => "Enter your password:".to_owned(),
            (None, false) => "Enter the recovery key for innaticalOS:".to_owned(),
            (Some(why), true) => format!("{why} Enter your password or recovery key:"),
            (Some(why), false) => format!("{why} Try again:"),
        }
    }

    pub fn wrong(&mut self, why: &str) {
        self.problem = Some(why.to_owned());
        self.tell(&format!("wrong {why}"));
    }

    /// Leaves the picture up, so the screen doesn't flash text before sign-in.
    pub fn done(&mut self) {
        self.tell("done");
        if let Some(mut screen) = self.screen.take() {
            drop(screen.say);
            let _ = screen.child.wait();
        }
    }

    fn tell(&mut self, message: &str) {
        if self.screen.as_mut().is_some_and(|screen| writeln!(screen.say, "{message}").is_err()) {
            self.give_up();
        }
    }

    fn give_up(&mut self) {
        if let Some(mut screen) = self.screen.take() {
            let _ = screen.child.kill();
            let status = screen.child.wait();
            eprintln!("innos: the unlock screen stopped, asking in plain text: {status:?}");
            let _ = Command::new(SCREEN).arg("reset").status();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_spaces_in_a_password() {
        assert_eq!(parse("password  two words \n"), Some((Kind::Password, " two words ".into())));
        assert_eq!(parse("recovery a-b\n"), Some((Kind::Recovery, "a-b".into())));
        assert_eq!(parse("password cut off"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn talks_to_the_screen() {
        let screen = start("sh", &["-c", "echo password one; read -r reply; echo \"recovery $reply\""]).unwrap();
        let mut prompt = Prompt { screen: Some(screen), has_password: true, problem: None };
        assert_eq!(prompt.read(), Ok((Kind::Password, "one".into())));
        prompt.wrong("That didn't work.");
        assert_eq!(prompt.read(), Ok((Kind::Recovery, "wrong That didn't work.".into())));
        assert_eq!(prompt.text(), "That didn't work. Enter your password or recovery key:");
        prompt.done();
        assert!(prompt.screen.is_none());
    }
}
