//! A program inside a store app that runs for everyone on the computer, whether or not the app is open.

use std::{io, path::Path};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Power {
    /// Keep running when nobody has the app open. Every service needs it.
    Background,
    /// Make a network interface, and change routes, DNS and firewall rules.
    Network,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub struct StoreService {
    /// Where it is inside the AppImage or package, like `usr/bin/acmed`.
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub powers: Vec<Power>,
}

impl StoreService {
    /// Where the service finds what it shares with its app, and the app too.
    pub const SHARED: &str = "/run/innos/service";
    /// Where the service keeps its data.
    pub const DATA: &str = "/var/lib/innos-service";

    pub fn sound(&self) -> bool {
        let plain = |part: &str| {
            !part.is_empty()
                && !part.starts_with('.')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
        };
        let once = self.powers.iter().enumerate().all(|(at, p)| !self.powers[..at].contains(p));
        self.program.len() <= 200
            && self.program.split('/').all(plain)
            && self.args.len() <= 20
            && self.args.iter().all(|a| a.len() <= 200 && !a.chars().any(char::is_control))
            && self.powers.contains(&Power::Background)
            && once
    }
}

/// What an administrator decided about one app's service. Only innos writes these.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct ServiceState {
    /// The user that exists only for this service.
    pub uid: u32,
    pub powers: Vec<Power>,
    pub on: bool,
}

impl ServiceState {
    pub const FOLDER: &str = "/var/lib/innos/app-services";
    /// A range systemd leaves unused, and no person's account gets.
    pub const USERS: std::ops::RangeInclusive<u32> = 60600..=61000;

    pub fn read(folder: &Path, app: &str) -> io::Result<Option<Self>> {
        match std::fs::read(folder.join(app).join("state.json")) {
            Ok(state) => Ok(Some(serde_json::from_slice(&state)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn covers(&self, service: &StoreService) -> bool {
        service.powers.iter().all(|p| self.powers.contains(p))
    }

    pub fn lets(&self, service: &StoreService) -> bool {
        self.on && self.covers(service) && service.sound() && Self::USERS.contains(&self.uid)
    }
}

/// How a service is doing, for Settings.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct ServiceStatus {
    pub id: String,
    pub name: String,
    pub publisher: String,
    /// What it needs now.
    pub powers: Vec<Power>,
    pub on: bool,
    /// On, but this version needs more than was allowed, so it's waiting for an administrator.
    pub waiting: bool,
    pub running: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(program: &str, powers: &[Power]) -> StoreService {
        StoreService { program: program.into(), args: Vec::new(), powers: powers.into() }
    }

    #[test]
    fn a_service_stays_inside_its_app() {
        use Power::{Background, Network};
        assert!(service("usr/bin/acmed", &[Background, Network]).sound());
        for program in ["", "/usr/bin/id", "../id", "usr//id", "usr/../id", "a b", ".hidden", "a\0"] {
            assert!(!service(program, &[Background]).sound(), "{program:?}");
        }
        assert!(!service("a", &[Network]).sound());
        assert!(!service("a", &[Background, Background]).sound());
        assert!(serde_json::from_str::<StoreService>(r#"{"program":"a","powers":["root"]}"#).is_err());
        assert!(serde_json::from_str::<StoreService>(r#"{"program":"a","powers":["background"],"user":"root"}"#).is_err());
    }

    #[test]
    fn a_new_power_has_to_be_allowed_again() {
        use Power::{Background, Network};
        let state = |on, uid| ServiceState { uid, powers: vec![Background], on };
        assert!(state(true, 60600).lets(&service("a", &[Background])));
        assert!(!state(true, 60600).lets(&service("a", &[Background, Network])));
        assert!(!state(false, 60600).lets(&service("a", &[Background])));
        assert!(!state(true, 0).lets(&service("a", &[Background])));
    }
}
