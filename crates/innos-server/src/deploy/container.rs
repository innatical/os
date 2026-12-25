use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{duration, git, identity::Identity, shared::Shared};
use crate::services::{
    gpus::{LABEL, MOST},
    together,
};

const MAX_PARTS: usize = 10;
const MAX_ENTRIES: usize = 100;
const MAX_VALUE: usize = 8192;
const MAX_MOUNTS: usize = 20;
const MAX_FILE: u64 = 1024 * 1024;
const MIN_MEMORY: u64 = 6 * 1024 * 1024;

#[derive(Clone, Copy)]
pub enum Copies<'a> {
    Same(u16),
    Numbered { numbers: &'a [u16], of: u16 },
}

fn nothing(count: &u64) -> bool {
    *count == 0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Container {
    pub image: Option<String>,
    pub build: Option<Build>,
    pub command: Option<Command>,
    pub entrypoint: Option<Command>,
    pub workdir: Option<String>,
    pub user: Option<String>,
    pub env: BTreeMap<String, String>,
    pub port: Option<u16>,
    pub ports: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub udp: Vec<u16>,
    pub volumes: BTreeMap<String, String>,
    pub files: BTreeMap<String, String>,
    pub tmpfs: Vec<String>,
    pub read_only: bool,
    pub init: bool,
    pub health: Option<Health>,
    pub stop_signal: Option<String>,
    pub stop_timeout: Option<u64>,
    pub memory: Option<u64>,
    pub cpus: Option<f64>,
    pub shm: Option<u64>,
    #[serde(default, skip_serializing_if = "nothing")]
    pub gpus: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<Registry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<Health>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub first: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scratch: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shared: BTreeMap<String, Shared>,
    /// Where its secrets that are files go. They're kept in the server's memory.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kept: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    /// Whether it's told where to send its traces.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub traces: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub with: BTreeMap<String, Container>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    pub username: String,
    pub password: String,
}

pub const COPY: &str = "INNOS_COPY";
pub const COPIES: &str = "INNOS_COPIES";
const DROPPED_CAPS: &[&str] = &["AUDIT_WRITE", "MKNOD", "NET_RAW"];
const LOG_SIZE: &str = "20m";
const LOG_FILES: &str = "5";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub context: String,
    pub dockerfile: Option<String>,
    pub target: Option<String>,
    pub args: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Command {
    Line(String),
    Args(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Health {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Command>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub interval: Option<u64>,
    pub timeout: Option<u64>,
    pub start: Option<u64>,
    pub retries: Option<u32>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Raw {
    pub image: Option<String>,
    pub build: Option<RawBuild>,
    pub command: Option<Command>,
    pub entrypoint: Option<Command>,
    pub workdir: Option<String>,
    pub user: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, toml::Value>,
    pub port: Option<u16>,
    #[serde(default)]
    pub ports: Vec<RawPort>,
    #[serde(default)]
    pub volumes: BTreeMap<String, String>,
    #[serde(skip)]
    pub shared: BTreeMap<String, Shared>,
    #[serde(skip)]
    pub kept: BTreeMap<String, String>,
    #[serde(skip)]
    pub identity: Option<Identity>,
    #[serde(skip)]
    pub traces: bool,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub tmpfs: Vec<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub init: bool,
    pub health: Option<RawHealth>,
    pub ready: Option<RawHealth>,
    pub stop_signal: Option<String>,
    pub stop_timeout: Option<String>,
    pub memory: Option<toml::Value>,
    pub cpus: Option<toml::Value>,
    pub shm: Option<toml::Value>,
    pub gpus: Option<u64>,
    pub registry: Option<Registry>,
    pub capabilities: Option<Vec<String>>,
    #[serde(default)]
    pub first: bool,
    #[serde(default)]
    pub scratch: BTreeMap<String, String>,
    #[serde(default)]
    pub with: BTreeMap<String, Raw>,
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub(super) enum RawPort {
    Number(u16),
    Text(String),
}

impl RawPort {
    fn read(self) -> Result<(u16, bool), String> {
        let text = match self {
            Self::Number(port) => return Ok((port, false)),
            Self::Text(text) => text,
        };
        let (port, udp) = match text.split_once('/') {
            None | Some((_, "tcp")) => (text.trim_end_matches("/tcp"), false),
            Some((port, "udp")) => (port, true),
            Some(_) => ("", false),
        };
        let digits = port.bytes().all(|b| b.is_ascii_digit());
        let read = port.parse().ok().filter(|_| digits);
        let read = read.ok_or_else(|| format!("{text} isn't a port. Write it like 9090 or \"8125/udp\"."))?;
        Ok((read, udp))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RawBuild {
    Context(String),
    Full {
        context: Option<String>,
        dockerfile: Option<String>,
        target: Option<String>,
        #[serde(default)]
        args: BTreeMap<String, toml::Value>,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RawHealth {
    Command(Command),
    Full {
        command: Option<Command>,
        http: Option<String>,
        port: Option<u16>,
        interval: Option<String>,
        timeout: Option<String>,
        start: Option<String>,
        retries: Option<u32>,
    },
}

impl RawHealth {
    fn convert(
        self,
        key: &str,
        time: &mut impl FnMut(&str, Option<String>, u64, &str) -> Option<u64>,
    ) -> Health {
        match self {
            Self::Command(command) => Health {
                command: Some(command),
                http: None,
                port: None,
                interval: None,
                timeout: None,
                start: None,
                retries: None,
            },
            Self::Full {
                command,
                http,
                port,
                interval,
                timeout,
                start,
                retries,
            } => Health {
                command,
                http,
                port,
                interval: time(&format!("{key}.interval"), interval, 3600, "10s"),
                timeout: time(&format!("{key}.timeout"), timeout, 3600, "5s"),
                start: time(&format!("{key}.start"), start, 3600, "1m"),
                retries,
            },
        }
    }
}

impl Raw {
    pub fn is_empty(&self) -> bool {
        self.image.is_none()
            && self.build.is_none()
            && self.command.is_none()
            && self.entrypoint.is_none()
            && self.workdir.is_none()
            && self.user.is_none()
            && self.env.is_empty()
            && self.port.is_none()
            && self.ports.is_empty()
            && self.volumes.is_empty()
            && self.shared.is_empty()
            && self.identity.is_none()
            && !self.traces
            && self.files.is_empty()
            && self.tmpfs.is_empty()
            && !self.read_only
            && !self.init
            && self.health.is_none()
            && self.ready.is_none()
            && self.stop_signal.is_none()
            && self.stop_timeout.is_none()
            && self.memory.is_none()
            && self.cpus.is_none()
            && self.shm.is_none()
            && self.gpus.is_none()
            && self.registry.is_none()
            && self.capabilities.is_none()
            && self.scratch.is_empty()
            && self.with.is_empty()
    }

    pub fn check(self, secrets: &[String], problem: &mut impl FnMut(&str)) -> Option<Container> {
        let mut problems = Vec::new();
        let container = self.convert(&mut problems);
        problems.extend(container.problems());
        problems.extend(container.secret_problems(secrets));
        problems.iter().for_each(|p| problem(p));
        problems.is_empty().then_some(container)
    }

    pub fn convert(self, problems: &mut Vec<String>) -> Container {
        let mut note = |message: String| problems.push(message);
        let build = self.build.map(|build| {
            let (context, dockerfile, target, args) = match build {
                RawBuild::Context(context) => (Some(context), None, None, BTreeMap::new()),
                RawBuild::Full {
                    context,
                    dockerfile,
                    target,
                    args,
                } => (context, dockerfile, target, args),
            };
            let context = context.unwrap_or_default();
            let context = match context.trim_end_matches('/') {
                "" => ".".to_owned(),
                trimmed => trimmed.to_owned(),
            };
            let args = args
                .into_iter()
                .filter_map(|(key, value)| match scalar(value) {
                    Some(value) => Some((key, value)),
                    None => {
                        note(format!("Set the build arg {key} to a plain value."));
                        None
                    }
                })
                .collect();
            Build {
                context,
                dockerfile,
                target,
                args,
            }
        });
        let env = self
            .env
            .into_iter()
            .filter_map(|(key, value)| match scalar(value) {
                Some(value) => Some((key, value)),
                None => {
                    note(format!(
                        "Set {key} to a plain value, like text, a number or true and false."
                    ));
                    None
                }
            })
            .collect();
        let mut time = |what: &str, text: Option<String>, most: u64, example: &str| {
            let text = text?;
            let found = duration(&text).filter(|d| (1..=most).contains(&d.as_secs()));
            if found.is_none() {
                note(format!("Set {what} to a time like \"{example}\"."));
            }
            found.as_ref().map(Duration::as_secs)
        };
        let health = self.health.map(|raw| raw.convert("health", &mut time));
        let ready = self.ready.map(|raw| raw.convert("ready", &mut time));
        let stop_timeout = time("stop_timeout", self.stop_timeout, 600, "30s");
        let mut sized = |what: &str, value: Option<toml::Value>, example: &str| {
            let value = value?;
            let found = size(&value);
            if found.is_none() {
                note(format!("Set {what} to a size like \"{example}\"."));
            }
            found
        };
        let memory = sized("memory", self.memory, "512m");
        let shm = sized("shm", self.shm, "64m");
        let cpus = self.cpus.and_then(|value| match value {
            toml::Value::Integer(n) => Some(n as f64),
            toml::Value::Float(n) => Some(n),
            _ => {
                note("Set cpus to a number like 0.5 or 2.".into());
                None
            }
        });
        if self.gpus.is_some_and(|gpus| !(1..=MOST).contains(&gpus)) {
            note(format!("Set gpus to a whole number between 1 and {MOST}, for each copy."));
        }
        let (mut open, mut open_udp) = (BTreeSet::new(), BTreeSet::new());
        for port in self.ports {
            match port.read() {
                Ok((port, true)) => _ = open_udp.insert(port),
                Ok((port, false)) => _ = open.insert(port),
                Err(problem) => note(problem),
            }
        }
        let ports: Vec<u16> = open.into_iter().filter(|p| Some(*p) != self.port).collect();
        let mut with = BTreeMap::new();
        for (part, raw) in self.with {
            let mut own = Vec::new();
            let mut converted = raw.convert(&mut own);
            for (name, shared) in &self.shared {
                if let Some(path) = converted.volumes.remove(name) {
                    converted.shared.insert(name.clone(), Shared { path, ..shared.clone() });
                }
            }
            with.insert(part.clone(), converted);
            own.into_iter().for_each(|text| note(format!("{part}: {text}")));
        }
        Container {
            image: self.image,
            build,
            command: self.command,
            entrypoint: self.entrypoint,
            workdir: self.workdir,
            user: self.user,
            env,
            port: self.port,
            ports,
            udp: open_udp.into_iter().collect(),
            volumes: self.volumes,
            shared: self.shared,
            files: self.files,
            tmpfs: self.tmpfs,
            read_only: self.read_only,
            init: self.init,
            health,
            stop_signal: self.stop_signal,
            stop_timeout,
            memory,
            cpus,
            shm,
            gpus: self.gpus.unwrap_or(0),
            registry: self.registry,
            ready,
            cut: false,
            first: self.first,
            scratch: self.scratch,
            kept: self.kept,
            identity: self.identity,
            traces: self.traces,
            with,
            capabilities: self.capabilities.map(|mut caps| {
                caps.iter_mut().for_each(|cap| {
                    *cap = cap.trim_start_matches("CAP_").to_ascii_uppercase();
                });
                caps.sort_unstable();
                caps.dedup();
                caps
            }),
        }
    }
}

impl Container {
    pub fn problems(&self) -> Vec<String> {
        let mut problems = self.own_problems(false);
        if self.first {
            problems.push("first is for the containers in with, since they run before the service.".into());
        }
        if self.with.len() > MAX_PARTS {
            problems.push(format!("Add at most {MAX_PARTS} containers in with."));
        }
        if self.with.is_empty() && !self.scratch.is_empty() {
            problems.push("scratch is a folder that several containers share. Use tmpfs for a service with one container.".into());
        }
        for (part, container) in &self.with {
            let found = container.part_problems(part, self);
            problems.extend(found.into_iter().map(|text| format!("{part}: {text}")));
        }
        let mut logins: BTreeMap<String, &Registry> = BTreeMap::new();
        for (registry, image) in self.all().filter_map(|c| Some((c.registry.as_ref()?, c.image.as_ref()?))) {
            if logins.insert(registry_host(image), registry).is_some_and(|other| other != registry) {
                problems.push(format!("Use the same login for every image from {}.", registry_host(image)));
            }
        }
        problems
    }

    fn part_problems(&self, part: &str, service: &Self) -> Vec<String> {
        let mut problems = self.own_problems(true);
        let mut note = |message: &str| problems.push(message.to_owned());
        if !crate::services::valid_name(part) {
            note("Use lowercase letters, numbers and hyphens for the container's name.");
        }
        if !self.with.is_empty() {
            note("Containers in with can't have a with of their own.");
        }
        if self.port.is_some() || !self.ports.is_empty() || !self.udp.is_empty() {
            note("It shares the service's network, so add its ports to the service's own port or ports.");
        }
        if self.gpus > 0 {
            note("Set gpus on the service itself.");
        }
        if self.first && (self.health.is_some() || self.ready.is_some()) {
            note("It runs to the end before the service starts, so it can't have health or ready.");
        }
        for volume in self.volumes.keys().filter(|v| !service.volumes.contains_key(*v)) {
            note(&format!("Add the volume {volume} to the service too, or use scratch for files that don't have to be kept."));
        }
        problems
    }

    /// The service's own container, then the ones beside it.
    pub fn all(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(self.with.values())
    }

    /// The registry the image is on and the login for it, the way Docker's config file has them.
    pub(super) fn login(&self, secrets: &BTreeMap<String, String>) -> Option<(String, String)> {
        let (registry, image) = (self.registry.as_ref()?, self.image.as_ref()?);
        let auth = format!("{}:{}", registry.username, fill(&registry.password, secrets));
        Some((registry_host(image), base64(auth.as_bytes())))
    }

    fn lasting(&self) -> impl Iterator<Item = &Self> {
        self.all().filter(|c| !c.first)
    }

    pub fn memory_for_all(&self) -> Option<u64> {
        self.lasting().filter_map(|c| c.memory).reduce(u64::saturating_add)
    }

    pub fn cpus_for_all(&self) -> Option<f64> {
        self.lasting().filter_map(|c| c.cpus).reduce(|a, b| a + b)
    }

    /// The memory and thousandths of cores it can use, if every container in it has a limit.
    pub fn most(&self) -> (Option<u64>, Option<u64>) {
        (
            self.lasting().map(|c| c.memory).sum(),
            self.lasting().map(|c| c.cpus.map(super::room::millis)).sum(),
        )
    }

    pub fn uses(&self, variable: &str) -> bool {
        self.all().flat_map(|c| c.env.values()).any(|value| references(value).contains(&variable))
    }

    fn own_problems(&self, part: bool) -> Vec<String> {
        let mut problems = Vec::new();
        let mut note = |message: String| problems.push(message);
        match (&self.image, &self.build) {
            (Some(_), Some(_)) => note("Use either image or build, not both.".into()),
            (None, None) => note("Say what to run with image = \"…\" or build = \".\".".into()),
            _ => {}
        }
        if let Some(image) = &self.image
            && !valid_image(image)
        {
            note(format!(
                "{image} isn't an image name, like ghcr.io/acme/api:1.4."
            ));
        }
        if let Some(registry) = &self.registry {
            if self.image.is_none() {
                note("A registry login only helps with image, so take it out.".into());
            }
            if registry.username.is_empty() || !valid_value(&registry.username) {
                note("Set the registry username.".into());
            }
            if !valid_value(&registry.password) {
                note("Set the registry password to a secret, like \"${REGISTRY_TOKEN}\".".into());
            }
        }
        for cap in self.capabilities.iter().flatten() {
            if !crate::services::contain::DEFAULT_CAPS.contains(&cap.as_str()) {
                note(format!(
                    "{cap} isn't a capability services can have. Use ones like NET_BIND_SERVICE, CHOWN or SETUID."
                ));
            }
        }
        if let Some(build) = &self.build {
            if build.context != "." && !git::valid_path(&build.context) {
                note("Set build to a folder inside the repository, like \".\" or \"api\".".into());
            }
            if build
                .dockerfile
                .as_ref()
                .is_some_and(|d| !git::valid_path(d))
            {
                note(
                    "Set dockerfile to a file inside the build folder, like \"Dockerfile.prod\"."
                        .into(),
                );
            }
            if build.target.as_ref().is_some_and(|t| !valid_word(t)) {
                note("Set target to a build stage name, like \"runtime\".".into());
            }
            if build.args.len() > MAX_ENTRIES {
                note("Use at most 100 build args.".into());
            }
            for (key, value) in &build.args {
                if !valid_env(key) || !valid_value(value) {
                    note(format!(
                        "The build arg {key} needs a name like RUST_VERSION and a short value."
                    ));
                }
            }
        }
        for (what, command) in [("command", &self.command), ("entrypoint", &self.entrypoint)] {
            if command.as_ref().is_some_and(|c| !valid_command(c)) {
                note(format!(
                    "Set {what} to a line of text or a list of arguments."
                ));
            }
        }
        if self
            .workdir
            .as_ref()
            .is_some_and(|w| !valid_container_path(w))
        {
            note("Set workdir to a folder inside the container, like \"/app\".".into());
        }
        if self.user.as_ref().is_some_and(|u| !valid_user(u)) {
            note("Set user to a name or id, like \"1000\" or \"1000:1000\".".into());
        }
        if self.env.len() > MAX_ENTRIES {
            note("Set at most 100 environment variables.".into());
        }
        for (key, value) in &self.env {
            if !valid_env(key) {
                note(format!(
                    "{key} isn't an environment variable name. Use letters, numbers and underscores."
                ));
            } else if !valid_value(value) {
                note(format!("{key} is too long."));
            }
        }
        if self.port == Some(0) || self.ports.contains(&0) || self.udp.contains(&0) {
            note("Ports go from 1 to 65535.".into());
        }
        if self.ports.len() + self.udp.len() > MAX_MOUNTS {
            note("List at most 20 ports.".into());
        }
        let mounts = self.volumes.len() + self.shared.len() + self.files.len() + self.tmpfs.len() + self.scratch.len();
        if mounts > MAX_MOUNTS {
            note("Use at most 20 volumes, files, tmpfs and scratch folders together.".into());
        }
        let mut targets: Vec<&str> = Vec::new();
        let shared = self.shared.iter().map(|(name, shared)| (name, &shared.path));
        for (name, target) in self.volumes.iter().chain(&self.scratch).chain(shared) {
            if !valid_volume(name) {
                note(format!(
                    "{name} isn't a volume name. Use lowercase letters, numbers, hyphens and underscores."
                ));
            }
            if !valid_mount(target) {
                note(format!(
                    "Mount the volume {name} on a folder like \"/data\"."
                ));
            }
            targets.push(target);
        }
        for (target, source) in &self.files {
            if !valid_mount(target) {
                note(format!(
                    "{target} isn't a path inside the container, like \"/etc/app.toml\"."
                ));
            }
            if !git::valid_path(source) {
                note(format!(
                    "Point {target} at a file inside the repository, like \"deploy/app.toml\"."
                ));
            }
            targets.push(target);
        }
        for (name, target) in &self.kept {
            if !valid_mount(target) {
                note(format!("Set file of {name} to a path inside the container, like \"/run/secrets/key\"."));
            }
            targets.push(target);
        }
        if let Some(identity) = &self.identity {
            identity.problems().into_iter().for_each(|problem| note(problem.into()));
            targets.push(super::identity::DIR);
        }
        for target in &self.tmpfs {
            if !valid_mount(target) {
                note(format!(
                    "{target} isn't a folder inside the container, like \"/tmp\"."
                ));
            }
            targets.push(target);
        }
        targets.sort_unstable();
        if targets.windows(2).any(|pair| pair[0] == pair[1]) {
            note("Each path in the container can only have one volume, file or tmpfs.".into());
        }
        for (key, health) in [("health", &self.health), ("ready", &self.ready)] {
            let Some(health) = health else {
                continue;
            };
            match (&health.command, &health.http) {
                (Some(_), Some(_)) => {
                    note(format!("Give {key} either a command or an http path, not both."))
                }
                (None, None) => note(format!("Give {key} a command or an http path.")),
                (Some(command), None) if !valid_command(command) => {
                    note(format!("Set the {key} command to a line of text or a list of arguments."))
                }
                _ => {}
            }
            if let Some(path) = &health.http {
                if !crate::probe::valid_path(path) {
                    note(format!("Set {key}.http to a path like \"/healthz\"."));
                }
                match health.port.or(self.port) {
                    None if part => note(format!("Set {key}.port to the port this container listens on.")),
                    Some(_) if part => {}
                    None => note(format!("Give the service a port, or set {key}.port.")),
                    Some(port) if Some(port) != self.port && !self.ports.contains(&port) => {
                        note(format!("Set {key}.port to one of the service's ports."))
                    }
                    _ => {}
                }
            } else if health.port.is_some() {
                note(format!("{key}.port only goes with an http path."));
            }
            if health.retries.is_some_and(|r| !(1..=100).contains(&r)) {
                note(format!("Set {key}.retries between 1 and 100."));
            }
        }
        if self.stop_signal.as_ref().is_some_and(|s| !valid_signal(s)) {
            note("Set stop_signal to a signal like \"SIGINT\" or \"SIGTERM\".".into());
        }
        if self.memory.is_some_and(|m| m < MIN_MEMORY) {
            note("Give it at least 6m of memory.".into());
        }
        if self.shm == Some(0) {
            note("Set shm to a size like \"64m\".".into());
        }
        if self.cpus.is_some_and(|c| !(0.01..=512.0).contains(&c)) {
            note("Set cpus between 0.01 and 512.".into());
        }
        problems
    }

    pub fn secret_problems(&self, secrets: &[String]) -> Vec<String> {
        let mut problems = Vec::new();
        for (key, value) in self.all().flat_map(|c| &c.env) {
            for used in references(value).into_iter().filter(|used| self.kept.contains_key(*used)) {
                problems.push(format!("{key} uses ${{{used}}}, which is a file, so it can't be a variable too."));
            }
        }
        if !problems.is_empty() {
            return problems;
        }
        problems.extend(self.own_secret_problems(secrets));
        for (part, container) in &self.with {
            let found = container.own_secret_problems(secrets);
            problems.extend(found.into_iter().map(|text| format!("{part}: {text}")));
        }
        problems
    }

    fn own_secret_problems(&self, secrets: &[String]) -> Vec<String> {
        let names: Vec<&str> = secrets.iter().map(|s| super::env_name(s)).collect();
        let secrets = &names;
        let mut problems = Vec::new();
        for (key, value) in &self.env {
            if secrets.contains(&key.as_str()) {
                problems.push(format!(
                    "{key} is already a secret, so it's set for you. Take it out of env."
                ));
            }
            for used in references(value) {
                if !secrets.iter().any(|s| *s == used) && used != COPY && used != COPIES {
                    problems.push(format!(
                        "{key} uses ${{{used}}}, but {used} isn't one of this service's secrets."
                    ));
                }
            }
        }
        if let Some(registry) = &self.registry {
            let used = references(&registry.password);
            if used.is_empty() {
                problems.push(
                    "Keep the registry password in a secret, like password = \"${REGISTRY_TOKEN}\"."
                        .into(),
                );
            }
            for used in used {
                if !secrets.iter().any(|s| *s == used) {
                    problems.push(format!(
                        "The registry password uses ${{{used}}}, but {used} isn't one of this service's secrets."
                    ));
                }
            }
        }
        problems
    }

    pub fn from_repo(&self) -> bool {
        self.all().any(|c| c.build.is_some() || !c.files.is_empty())
    }

    pub fn repo_paths(&self) -> Vec<String> {
        let mut paths = Vec::new();
        for container in self.all() {
            if let Some(build) = &container.build {
                let dockerfile = build.dockerfile.as_deref().unwrap_or("Dockerfile");
                paths.push(match build.context.as_str() {
                    "." => dockerfile.to_owned(),
                    context => format!("{context}/{dockerfile}"),
                });
            }
            paths.extend(container.files.values().cloned());
        }
        paths
    }

    pub fn describe(&self) -> String {
        match (&self.image, &self.build) {
            (Some(image), _) => image.clone(),
            (None, Some(build)) if build.context == "." => "built from the repository".into(),
            (None, Some(build)) => format!("built from {}", build.context),
            (None, None) => String::new(),
        }
    }

    pub async fn compose(
        &self,
        name: &str,
        checkout: Option<&Path>,
        secrets: &BTreeMap<String, String>,
        env: &BTreeMap<String, String>,
    ) -> Result<String, String> {
        self.compose_copies(name, checkout, secrets, env, Copies::Same(1)).await
    }

    pub async fn compose_copies(
        &self,
        name: &str,
        checkout: Option<&Path>,
        secrets: &BTreeMap<String, String>,
        env: &BTreeMap<String, String>,
        copies: Copies<'_>,
    ) -> Result<String, String> {
        let compose = self.document(name, checkout, secrets, env, copies).await?;
        finish(compose)
    }

    pub async fn job_compose(
        &self,
        name: &str,
        network: &str,
        checkout: Option<&Path>,
        secrets: &BTreeMap<String, String>,
        env: &BTreeMap<String, String>,
    ) -> Result<String, String> {
        let mut compose = self.document(name, checkout, secrets, env, Copies::Same(1)).await?;
        if let Some(entry) = compose["services"][name].as_object_mut() {
            for key in ["ports", "expose", "labels"] {
                entry.remove(key);
            }
            if self.gpus > 0 {
                entry.insert("labels".into(), json!({ LABEL: self.gpus.to_string() }));
            }
            entry.insert("restart".into(), json!("no"));
            entry.insert("healthcheck".into(), json!({ "disable": true }));
            entry.insert("networks".into(), json!({ network: {} }));
        }
        compose["networks"] = json!({ network: { "external": true, "name": network } });
        finish(compose)
    }

    async fn entry(
        &self,
        part: Option<&str>,
        checkout: Option<&Path>,
        secrets: &BTreeMap<String, String>,
        env: &BTreeMap<String, String>,
        configs: &mut Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        let mut entry = Map::new();
        entry.insert("restart".into(), json!("unless-stopped"));
        if let Some(image) = &self.image {
            entry.insert("image".into(), json!(image));
        }
        if let Some(build) = &self.build {
            let checkout = checkout.ok_or("the service is built from the repository")?;
            let context = inside(checkout, &build.context)
                .await
                .filter(|path| path.is_dir())
                .ok_or_else(|| format!("there's no {} folder in the repository", build.context))?;
            let mut spec = Map::new();
            spec.insert("context".into(), json!(context.to_string_lossy()));
            if let Some(dockerfile) = &build.dockerfile {
                spec.insert("dockerfile".into(), json!(dockerfile));
            }
            if let Some(target) = &build.target {
                spec.insert("target".into(), json!(target));
            }
            if !build.args.is_empty() {
                spec.insert("args".into(), json!(build.args));
            }
            entry.insert("build".into(), Value::Object(spec));
        }
        if let Some(command) = &self.command {
            entry.insert("command".into(), json!(command));
        }
        if let Some(entrypoint) = &self.entrypoint {
            entry.insert("entrypoint".into(), json!(entrypoint));
        }
        if let Some(workdir) = &self.workdir {
            entry.insert("working_dir".into(), json!(workdir));
        }
        if let Some(user) = &self.user {
            entry.insert("user".into(), json!(user));
        }
        let ca = env.get(crate::databases::tls::CA_ENV);
        let mut environment: Map<String, Value> = env
            .iter()
            .filter(|(key, _)| *key != crate::databases::tls::CA_ENV)
            .chain(secrets)
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect();
        for (key, value) in &self.env {
            environment.insert(key.clone(), json!(fill(value, secrets)));
        }
        if !environment.is_empty() {
            entry.insert("environment".into(), Value::Object(environment));
        }
        let exposed: Vec<String> = self
            .port
            .iter()
            .chain(&self.ports)
            .map(u16::to_string)
            .chain(self.udp.iter().map(|port| format!("{port}/udp")))
            .collect();
        if !exposed.is_empty() {
            entry.insert("expose".into(), json!(exposed));
        }
        if let Some(port) = self.port.filter(|_| !self.cut) {
            entry.insert(
                "ports".into(),
                json!([{ "target": port, "host_ip": "127.0.0.1" }]),
            );
        }
        let mut mounts: Vec<Value> = self
            .volumes
            .iter()
            .map(|(name, target)| json!({ "type": "volume", "source": name, "target": target }))
            .collect();
        mounts.extend(self.shared.iter().map(|(name, shared)| shared.mount(name)));
        mounts.extend(
            self.tmpfs
                .iter()
                .map(|target| json!({ "type": "tmpfs", "target": target })),
        );
        if !mounts.is_empty() {
            entry.insert("volumes".into(), json!(mounts));
        }
        let mut mounted = Vec::new();
        for (index, (target, source)) in self.files.iter().enumerate() {
            let checkout = checkout.ok_or("the service mounts files from the repository")?;
            let content = read_file(checkout, source).await?;
            let key = match part {
                Some(part) => format!("{part}.file{index}"),
                None => format!("file{index}"),
            };
            configs.insert(key.clone(), json!({ "content": content }));
            mounted.push(json!({ "source": key, "target": target }));
        }
        if let Some(ca) = ca {
            configs.insert("innos_ca".into(), json!({ "content": ca }));
            mounted.push(json!({ "source": "innos_ca", "target": crate::databases::tls::CA_PATH }));
        }
        if !mounted.is_empty() {
            entry.insert("configs".into(), json!(mounted));
        }
        if self.read_only {
            entry.insert("read_only".into(), json!(true));
        }
        if self.init {
            entry.insert("init".into(), json!(true));
        }
        let mut labels = Map::new();
        if let Some(health) = self.health.as_ref().filter(|h| h.http.is_some()) {
            labels.extend(crate::probe::Kind::Health.labels(health, self.port));
        }
        if let Some(ready) = &self.ready {
            labels.extend(crate::probe::Kind::Ready.labels(ready, self.port));
        }
        if self.gpus > 0 {
            labels.insert(LABEL.into(), json!(self.gpus.to_string()));
        }
        if !labels.is_empty() {
            entry.insert("labels".into(), Value::Object(labels));
        }
        if self.health.as_ref().is_some_and(|h| h.http.is_some()) {
            entry.insert("healthcheck".into(), json!({ "disable": true }));
        } else if let Some(health) = &self.health
            && let Some(command) = &health.command
        {
            let test = match command {
                Command::Line(line) => json!(["CMD-SHELL", line]),
                Command::Args(args) => {
                    let mut test = vec!["CMD".to_owned()];
                    test.extend(args.iter().cloned());
                    json!(test)
                }
            };
            let mut check = Map::new();
            check.insert("test".into(), test);
            for (key, seconds) in [
                ("interval", health.interval),
                ("timeout", health.timeout),
                ("start_period", health.start),
            ] {
                if let Some(seconds) = seconds {
                    check.insert(key.into(), json!(format!("{seconds}s")));
                }
            }
            if let Some(retries) = health.retries {
                check.insert("retries".into(), json!(retries));
            }
            entry.insert("healthcheck".into(), Value::Object(check));
        }
        if let Some(signal) = &self.stop_signal {
            entry.insert("stop_signal".into(), json!(signal));
        }
        if let Some(seconds) = self.stop_timeout {
            entry.insert("stop_grace_period".into(), json!(format!("{seconds}s")));
        }
        if let Some(bytes) = self.memory {
            entry.insert("mem_limit".into(), json!(bytes));
        }
        if let Some(cpus) = self.cpus {
            entry.insert("cpus".into(), json!(cpus));
        }
        if let Some(bytes) = self.shm {
            entry.insert("shm_size".into(), json!(bytes));
        }
        entry.insert("security_opt".into(), json!(["no-new-privileges=true"]));
        match &self.capabilities {
            Some(caps) => {
                entry.insert("cap_drop".into(), json!(["ALL"]));
                if !caps.is_empty() {
                    entry.insert("cap_add".into(), json!(caps));
                }
            }
            None => {
                entry.insert("cap_drop".into(), json!(DROPPED_CAPS));
            }
        }
        entry.insert(
            "logging".into(),
            json!({ "driver": "local", "options": { "max-size": LOG_SIZE, "max-file": LOG_FILES } }),
        );
        Ok(entry)
    }

    /// The entries of the containers that run beside one copy, and what the copy itself waits for.
    fn beside(&self, copy: &str, entries: &[(&String, &Self, Map<String, Value>)], networks: Option<&Value>) -> (Map<String, Value>, Value) {
        let mut services = Map::new();
        let mut before = json!({});
        for (part, container, entry) in entries {
            let mut entry = entry.clone();
            let key = format!("{copy}.{part}");
            let labels = entry.entry("labels").or_insert_with(|| json!({}));
            labels[together::WITH] = json!(copy);
            if container.first {
                labels[together::FIRST] = json!("true");
                entry.insert("restart".into(), json!("no"));
                entry.insert("healthcheck".into(), json!({ "disable": true }));
                entry.insert("depends_on".into(), before);
                networks.map(|networks| entry.insert("networks".into(), networks.clone()));
                before = json!({ &key: { "condition": "service_completed_successfully" } });
            } else {
                entry.insert("network_mode".into(), json!(format!("service:{copy}")));
            }
            container.mount_scratch(copy, &mut entry);
            services.insert(key, Value::Object(entry));
        }
        (services, before)
    }

    fn mount_scratch(&self, copy: &str, entry: &mut Map<String, Value>) {
        if self.scratch.is_empty() {
            return;
        }
        if let Some(mounts) = entry.entry("volumes").or_insert_with(|| json!([])).as_array_mut() {
            mounts.extend(self.scratch.iter().map(|(name, target)| {
                json!({ "type": "volume", "source": format!("{copy}.{name}"), "target": target })
            }));
        }
    }

    fn mount_kept(&self, service: &str, entry: &mut Map<String, Value>) {
        if let Some(identity) = &self.identity {
            identity.mount(service, entry);
        }
        if self.kept.is_empty() {
            return;
        }
        if let Some(environment) = entry.get_mut("environment").and_then(Value::as_object_mut) {
            environment.retain(|key, _| !self.kept.contains_key(key));
        }
        if let Some(mounts) = entry.entry("volumes").or_insert_with(|| json!([])).as_array_mut() {
            mounts.extend(self.kept.iter().map(|(name, target)| {
                json!({
                    "type": "bind",
                    "source": crate::kept::place(service, name),
                    "target": target,
                    "read_only": true,
                    "bind": { "create_host_path": false },
                })
            }));
        }
    }

    fn numbered(&self, mut entry: Map<String, Value>, number: u16, of: u16, secrets: &BTreeMap<String, String>) -> Map<String, Value> {
        let mut filled = secrets.clone();
        filled.insert(COPY.into(), number.to_string());
        filled.insert(COPIES.into(), of.to_string());
        let mut environment = match entry.remove("environment") {
            Some(Value::Object(environment)) => environment,
            _ => Map::new(),
        };
        for (key, value) in &self.env {
            environment.insert(key.clone(), json!(fill(value, &filled)));
        }
        environment.insert(COPY.into(), json!(number.to_string()));
        environment.insert(COPIES.into(), json!(of.to_string()));
        entry.insert("environment".into(), Value::Object(environment));
        entry
    }

    async fn document(
        &self,
        name: &str,
        checkout: Option<&Path>,
        secrets: &BTreeMap<String, String>,
        env: &BTreeMap<String, String>,
        copies: Copies<'_>,
    ) -> Result<Value, String> {
        let mut configs = Map::new();
        let mut entry = self.entry(None, checkout, secrets, env, &mut configs).await?;
        self.mount_kept(name, &mut entry);
        let network = crate::services::network_of(name, true);
        let networks = self.cut.then(|| json!({ &network: {} }));
        if let Some(networks) = &networks {
            entry.insert("networks".into(), networks.clone());
        }
        let mut entries = Vec::new();
        for (part, container) in &self.with {
            let mut entry = container.entry(Some(part), checkout, secrets, env, &mut configs).await?;
            self.mount_kept(name, &mut entry);
            entries.push((part, container, entry));
        }
        let mut volumes: Map<String, Value> =
            self.volumes.keys().map(|name| (name.clone(), json!({}))).collect();
        volumes.extend(self.shared.iter().map(|(key, shared)| (key.clone(), shared.volume(name))));
        let mut compose = Map::new();
        let mut services = Map::new();
        let numbers: Vec<(u16, Option<u16>)> = match copies {
            Copies::Same(copies) if self.with.is_empty() => {
                if copies > 1 {
                    entry.insert("scale".into(), json!(copies));
                }
                services.insert(name.to_owned(), Value::Object(entry.clone()));
                Vec::new()
            }
            Copies::Same(copies) => (1..=copies).map(|number| (number, None)).collect(),
            Copies::Numbered { numbers, of } => numbers.iter().map(|n| (*n, Some(of))).collect(),
        };
        for (number, of) in numbers {
            let copy = format!("{name}-{number}");
            let fill = |container: &Self, entry: Map<String, Value>| match of {
                Some(of) => container.numbered(entry, number, of, secrets),
                None => entry,
            };
            let mut entry = fill(self, entry.clone());
            if !self.with.is_empty() {
                let filled: Vec<_> = entries
                    .iter()
                    .map(|(part, container, entry)| (*part, *container, fill(container, entry.clone())))
                    .collect();
                let (parts, before) = self.beside(&copy, &filled, networks.as_ref());
                services.extend(parts);
                entry.insert("depends_on".into(), before);
                self.mount_scratch(&copy, &mut entry);
                if of.is_none() {
                    entry.entry("labels").or_insert_with(|| json!({}))[together::COPY] = json!(name);
                }
                let folders = self.all().flat_map(|c| c.scratch.keys());
                volumes.extend(folders.map(|folder| (format!("{copy}.{folder}"), json!({}))));
            }
            services.insert(copy, Value::Object(entry));
        }
        compose.insert("services".into(), Value::Object(services));
        if self.cut {
            compose.insert(
                "networks".into(),
                json!({ &network: { "external": true, "name": network } }),
            );
        }
        let mut logins: Vec<Value> = self
            .all()
            .filter_map(|c| c.login(secrets))
            .map(|(server, auth)| json!({ "server": server, "auth": auth }))
            .collect();
        if logins.len() > 1 {
            compose.insert(REGISTRY_KEY.into(), Value::Array(logins));
        } else if let Some(login) = logins.pop() {
            compose.insert(REGISTRY_KEY.into(), login);
        }
        if !volumes.is_empty() {
            compose.insert("volumes".into(), Value::Object(volumes));
        }
        if !configs.is_empty() {
            compose.insert("configs".into(), Value::Object(configs));
        }
        Ok(Value::Object(compose))
    }
}

fn finish(mut compose: Value) -> Result<String, String> {
    escape(&mut compose);
    serde_json::to_string_pretty(&compose).map_err(|e| e.to_string())
}

async fn inside(checkout: &Path, relative: &str) -> Option<PathBuf> {
    let root = tokio::fs::canonicalize(checkout).await.ok()?;
    let path = tokio::fs::canonicalize(root.join(relative)).await.ok()?;
    path.starts_with(&root).then_some(path)
}

async fn read_file(checkout: &Path, source: &str) -> Result<String, String> {
    let missing = || format!("there's no {source} in the repository");
    let path = inside(checkout, source).await.ok_or_else(missing)?;
    let meta = tokio::fs::metadata(&path).await.map_err(|_| missing())?;
    if !meta.is_file() {
        return Err(missing());
    }
    if meta.len() > MAX_FILE {
        return Err(format!("{source} is bigger than 1 MB"));
    }
    tokio::fs::read_to_string(&path)
        .await
        .map_err(|_| format!("{source} isn't a text file"))
}

fn escape(value: &mut Value) {
    match value {
        Value::String(text) => *text = text.replace('$', "$$"),
        Value::Array(items) => items.iter_mut().for_each(escape),
        Value::Object(map) => map.values_mut().for_each(escape),
        _ => {}
    }
}

pub(super) fn scalar(value: toml::Value) -> Option<String> {
    match value {
        toml::Value::String(text) => Some(text),
        toml::Value::Integer(n) => Some(n.to_string()),
        toml::Value::Float(n) => Some(n.to_string()),
        toml::Value::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

pub(crate) fn size(value: &toml::Value) -> Option<u64> {
    let text = match value {
        toml::Value::Integer(n) => return u64::try_from(*n).ok(),
        toml::Value::String(text) => text.trim().to_ascii_lowercase(),
        _ => return None,
    };
    let text = text.strip_suffix('b').unwrap_or(&text);
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: u64 = number.parse().ok()?;
    let scale: u64 = match unit {
        "" => 1,
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        _ => return None,
    };
    number.checked_mul(scale)
}

pub const REGISTRY_KEY: &str = "x-innos-registry";

fn registry_host(image: &str) -> String {
    match image.split_once('/') {
        Some((first, _)) if first.contains('.') || first.contains(':') || first == "localhost" => {
            first.to_owned()
        }
        _ => "https://index.docker.io/v1/".into(),
    }
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub(crate) fn references(value: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { break };
        found.push(&after[..end]);
        rest = &after[end + 1..];
    }
    found
}

pub(crate) fn fill(value: &str, secrets: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { break };
        out.push_str(&rest[..start]);
        match secrets.get(&after[..end]) {
            Some(secret) => out.push_str(secret),
            None => out.push_str(&rest[start..start + end + 3]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn valid_value(value: &str) -> bool {
    value.len() <= MAX_VALUE && !value.contains('\0')
}

fn valid_word(word: &str) -> bool {
    (1..=64).contains(&word.len())
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn valid_image(image: &str) -> bool {
    (1..=255).contains(&image.len())
        && !image.starts_with(['-', '.', '/', ':', '@'])
        && image
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:@".contains(&b))
}

fn valid_command(command: &Command) -> bool {
    match command {
        Command::Line(line) => !line.trim().is_empty() && valid_value(line),
        Command::Args(args) => {
            !args.is_empty() && args.len() <= 200 && args.iter().all(|a| valid_value(a))
        }
    }
}

fn valid_container_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 255
        && !path.contains(['\0', ':', ','])
        && path.split('/').all(|part| part != "..")
}

fn valid_mount(path: &str) -> bool {
    valid_container_path(path) && !path.trim_end_matches('/').is_empty()
}

fn valid_user(user: &str) -> bool {
    (1..=64).contains(&user.len())
        && user.split(':').count() <= 2
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

fn valid_volume(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn valid_signal(signal: &str) -> bool {
    signal.len() <= 16
        && signal.strip_prefix("SIG").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'+')
        })
}

pub(super) fn valid_env(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(text: &str, secrets: &[&str]) -> Result<Container, Vec<String>> {
        let secrets: Vec<String> = secrets.iter().map(|s| (*s).to_owned()).collect();
        let raw: Raw = toml::from_str(text).unwrap();
        let mut problems = Vec::new();
        raw.check(&secrets, &mut |p| problems.push(p.to_owned()))
            .ok_or(problems)
    }

    #[test]
    fn reads_everything_a_service_needs() {
        let container = checked(
            r#"
            build = { context = "api/", dockerfile = "Dockerfile.prod", target = "runtime", args = { RUST = 1.5 } }
            command = ["serve", "--fast"]
            workdir = "/app"
            user = "1000:1000"
            env = { LOG = "info", WORKERS = 4, DSN = "postgres://app:${DB_PASSWORD}@db/app" }
            port = 8080
            ports = [9000, 8080, 9000, "9001", "8080/udp", "8125/udp"]
            volumes = { data = "/data" }
            files = { "/etc/app.toml" = "deploy/app.toml" }
            tmpfs = ["/tmp"]
            read_only = true
            init = true
            health = { command = "curl -f localhost:8080/healthz", interval = "10s", start = "1m", retries = 5 }
            stop_signal = "SIGINT"
            stop_timeout = "30s"
            memory = "512m"
            cpus = 1.5
            shm = "64m"
            "#,
            &["DB_PASSWORD"],
        )
        .unwrap();
        let build = container.build.as_ref().unwrap();
        assert_eq!(build.context, "api");
        assert_eq!(build.args["RUST"], "1.5");
        assert_eq!(container.env["WORKERS"], "4");
        assert_eq!((container.ports.as_slice(), container.udp.as_slice()), (&[9000, 9001][..], &[8080, 8125][..]));
        for wrong in ["\"8125/sctp\"", "\"udp\"", "\"70000\"", "\"+5\"", "\"0/udp\"", "\"\""] {
            assert!(checked(&format!("image = \"a\"\nports = [{wrong}]"), &[]).is_err(), "{wrong}");
        }
        assert_eq!(container.memory, Some(512 * 1024 * 1024));
        assert_eq!(container.stop_timeout, Some(30));
        assert_eq!(container.health.as_ref().unwrap().start, Some(60));
        assert!(container.from_repo());
        assert!(container.problems().is_empty());
        assert_eq!(
            checked("build = \".\"", &[])
                .unwrap()
                .build
                .unwrap()
                .context,
            "."
        );
    }

    #[test]
    fn explains_what_is_wrong() {
        let problems = checked(
            r#"
            image = "nginx"
            build = "."
            env = { "bad-name" = "x", TOKEN = "${MISSING}", API_KEY = "x" }
            volumes = { "Bad Name" = "relative" }
            files = { "/etc/x" = "../outside" }
            memory = "1k"
            stop_signal = "kill"
            stop_timeout = "soon"
            "#,
            &["API_KEY"],
        )
        .unwrap_err();
        let has = |text: &str| problems.iter().any(|p| p.contains(text));
        assert!(has("either image or build"));
        assert!(has("bad-name isn't an environment variable name"));
        assert!(has("${MISSING}"));
        assert!(has("API_KEY is already a secret"));
        assert!(has("Bad Name isn't a volume name"));
        assert!(has("Mount the volume Bad Name"));
        assert!(has("file inside the repository"));
        assert!(has("at least 6m of memory"));
        assert!(has("stop_signal"));
        assert!(has("stop_timeout"));
        assert!(checked("", &[]).unwrap_err()[0].contains("Say what to run"));
        let clash = "image = \"x\"\nvolumes = { a = \"/data\" }\ntmpfs = [\"/data\"]";
        assert!(checked(clash, &[]).unwrap_err()[0].contains("only have one"));
        assert!(checked("image = \"x\"\nvolumes = { a = \"/\" }", &[]).is_err());
        assert!(checked("image = \"x y\"", &[]).is_err());
    }

    #[tokio::test]
    async fn probes_http_health_from_outside_the_container() {
        let container = checked(
            "image = \"api\"\nport = 3000\nports = [9090]\nhealth = { http = \"/healthz\", start = \"30s\", retries = 2 }",
            &[],
        )
        .unwrap();
        let text = container
            .compose("api", None, &BTreeMap::new(), &BTreeMap::new())
            .await
            .unwrap();
        let compose: Value = serde_json::from_str(&text).unwrap();
        let api = &compose["services"]["api"];
        assert_eq!(api["healthcheck"], json!({ "disable": true }));
        assert_eq!(
            api["labels"],
            json!({
                "innos.health.http": "/healthz",
                "innos.health.port": "3000",
                "innos.health.start": "30",
                "innos.health.retries": "2",
            })
        );
        let job = container
            .job_compose(
                "api-job",
                "innos-svc-api",
                None,
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .await
            .unwrap();
        let job: Value = serde_json::from_str(&job).unwrap();
        assert!(job["services"]["api-job"].get("labels").is_none());

        let admin = checked(
            "image = \"api\"\nport = 3000\nports = [9090]\nhealth = { http = \"/ready\", port = 9090 }",
            &[],
        )
        .unwrap();
        assert_eq!(admin.health.unwrap().port, Some(9090));

        let both = checked(
            "image = \"api\"\nport = 3000\nhealth = \"bin/check\"\nready = { http = \"/ready\", interval = \"2s\" }",
            &[],
        )
        .unwrap();
        let text = both
            .compose("api", None, &BTreeMap::new(), &BTreeMap::new())
            .await
            .unwrap();
        let compose: Value = serde_json::from_str(&text).unwrap();
        let api = &compose["services"]["api"];
        assert_eq!(api["healthcheck"]["test"], json!(["CMD-SHELL", "bin/check"]));
        assert_eq!(
            api["labels"],
            json!({
                "innos.ready.http": "/ready",
                "innos.ready.port": "3000",
                "innos.ready.interval": "2",
            })
        );

        for (text, problem) in [
            (
                "image = \"a\"\nhealth = { http = \"/healthz\" }",
                "Give the service a port",
            ),
            (
                "image = \"a\"\nport = 80\nhealth = { http = \"healthz\" }",
                "Set health.http to a path",
            ),
            (
                "image = \"a\"\nport = 80\nhealth = { http = \"/\", port = 81 }",
                "one of the service's ports",
            ),
            (
                "image = \"a\"\nport = 80\nhealth = { http = \"/\", command = \"true\" }",
                "not both",
            ),
            (
                "image = \"a\"\nhealth = { retries = 2 }",
                "a command or an http path",
            ),
            (
                "image = \"a\"\nready = { retries = 2 }",
                "Give ready a command or an http path",
            ),
            (
                "image = \"a\"\nhealth = { command = \"true\", port = 80 }",
                "only goes with an http path",
            ),
        ] {
            let problems = checked(text, &[]).unwrap_err();
            assert!(
                problems.iter().any(|p| p.contains(problem)),
                "{text}: {problems:?}"
            );
        }
    }

    #[tokio::test]
    async fn locks_containers_down_and_logs_in_to_private_registries() {
        let container = checked(
            r#"
            image = "ghcr.io/acme/api:1.4"
            registry = { username = "acme-bot", password = "${GHCR_TOKEN}" }
            capabilities = ["net_bind_service", "CAP_CHOWN"]
            "#,
            &["GHCR_TOKEN"],
        )
        .unwrap();
        let secrets = BTreeMap::from([("GHCR_TOKEN".to_owned(), "t$ken".to_owned())]);
        let text = container
            .compose("api", None, &secrets, &BTreeMap::new())
            .await
            .unwrap();
        let compose: Value = serde_json::from_str(&text).unwrap();
        let api = &compose["services"]["api"];
        assert_eq!(api["security_opt"], json!(["no-new-privileges=true"]));
        assert_eq!(api["cap_drop"], json!(["ALL"]));
        assert_eq!(api["cap_add"], json!(["CHOWN", "NET_BIND_SERVICE"]));
        assert_eq!(api["logging"]["options"]["max-size"], LOG_SIZE);
        let login = &compose[REGISTRY_KEY];
        assert_eq!(login["server"], "ghcr.io");
        assert_eq!(login["auth"], base64(b"acme-bot:t$ken"));

        let plain = checked("image = \"nginx\"", &[]).unwrap();
        let text = plain
            .compose("web", None, &BTreeMap::new(), &BTreeMap::new())
            .await
            .unwrap();
        let compose: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(compose["services"]["web"]["cap_drop"], json!(DROPPED_CAPS));
        assert!(compose.get(REGISTRY_KEY).is_none());
        let job = checked(
            "image = \"nginx\"\nport = 80\nhealth = [\"true\"]",
            &[],
        )
        .unwrap()
        .job_compose("sweep", "innos-svc-sweep", None, &BTreeMap::new(), &BTreeMap::new())
        .await
        .unwrap();
        let job: Value = serde_json::from_str(&job).unwrap();
        let sweep = &job["services"]["sweep"];
        assert_eq!(sweep["restart"], "no");
        assert_eq!(sweep["cap_drop"], json!(DROPPED_CAPS));
        assert!(sweep.get("ports").is_none());
        assert_eq!(sweep["healthcheck"], json!({ "disable": true }));
        assert_eq!(sweep["networks"], json!({ "innos-svc-sweep": {} }));
        assert_eq!(job["networks"]["innos-svc-sweep"]["external"], true);
        assert_eq!(registry_host("nginx"), "https://index.docker.io/v1/");
        assert_eq!(registry_host("registry.local:5000/x"), "registry.local:5000");

        let problems = checked(
            "image = \"x\"\nregistry = { username = \"u\", password = \"plain\" }\ncapabilities = [\"SYS_ADMIN\"]",
            &[],
        )
        .unwrap_err();
        assert!(problems.iter().any(|p| p.contains("Keep the registry password in a secret")));
        assert!(problems.iter().any(|p| p.contains("SYS_ADMIN isn't a capability")));
    }

    #[tokio::test]
    async fn runs_a_container_for_each_copy_number_it_holds() {
        let container = checked(
            "image = \"gateway\"\nenv = { SHARD = \"${INNOS_COPY}\", KEY = \"${TOKEN}\" }",
            &["TOKEN"],
        )
        .unwrap();
        let secrets = BTreeMap::from([("TOKEN".to_owned(), "t".to_owned())]);
        let text = container
            .compose_copies(
                "gateway",
                None,
                &secrets,
                &BTreeMap::new(),
                Copies::Numbered { numbers: &[1, 3], of: 4 },
            )
            .await
            .unwrap();
        let compose: Value = serde_json::from_str(&text).unwrap();
        let services = compose["services"].as_object().unwrap();
        assert_eq!(services.keys().collect::<Vec<_>>(), ["gateway-1", "gateway-3"]);
        let three = &services["gateway-3"]["environment"];
        assert_eq!(three[COPY], "3");
        assert_eq!(three[COPIES], "4");
        assert_eq!(three["SHARD"], "3");
        assert_eq!(three["KEY"], "t");
        assert_eq!(services["gateway-1"]["environment"]["SHARD"], "1");
    }

    #[tokio::test]
    async fn runs_other_containers_beside_each_copy() {
        let container = checked(
            r#"
            image = "api"
            port = 80
            memory = "100m"
            volumes = { data = "/data" }
            scratch = { work = "/work" }
            env = { KEY = "${TOKEN}" }

            [with.proxy]
            image = "proxy"
            memory = "20m"
            volumes = { data = "/seen" }
            health = { http = "/up", port = 9000 }

            [with.migrate]
            image = "api"
            first = true
            memory = "900m"
            command = ["migrate"]
            scratch = { work = "/out" }

            [with.fetch]
            image = "curl"
            first = true
            "#,
            &["TOKEN"],
        )
        .unwrap();
        assert_eq!(container.memory_for_all(), Some(120 << 20), "what runs first is gone by the time the rest runs");
        let secrets = BTreeMap::from([("TOKEN".to_owned(), "t".to_owned())]);
        let compose = async |copies| -> Value {
            let text = container.compose_copies("api", None, &secrets, &BTreeMap::new(), copies).await.unwrap();
            serde_json::from_str(&text).unwrap()
        };
        let two = compose(Copies::Same(2)).await;
        let parts = two["services"].as_object().unwrap();
        assert_eq!(parts.len(), 8);
        let main = &parts["api-2"];
        assert_eq!(main["labels"][together::COPY], "api");
        assert_eq!(main["ports"][0]["target"], 80);
        assert_eq!(
            main["depends_on"],
            json!({ "api-2.migrate": { "condition": "service_completed_successfully" } })
        );
        assert_eq!(main["volumes"][1]["source"], "api-2.work");
        let proxy = &parts["api-2.proxy"];
        assert_eq!(proxy["network_mode"], "service:api-2");
        assert_eq!(proxy["labels"][together::WITH], "api-2");
        assert_eq!(proxy["labels"]["innos.health.port"], "9000");
        assert_eq!(proxy["volumes"][0]["source"], "data");
        assert_eq!(proxy["environment"]["TOKEN"], "t");
        assert!(proxy.get("ports").is_none());
        let migrate = &parts["api-2.migrate"];
        assert_eq!((migrate["restart"].as_str(), migrate["labels"][together::FIRST].as_str()), (Some("no"), Some("true")));
        assert_eq!(migrate["volumes"][0]["source"], "api-2.work");
        assert!(migrate["depends_on"].get("api-2.fetch").is_some());
        assert!(migrate.get("network_mode").is_none());
        let volumes: Vec<&String> = two["volumes"].as_object().unwrap().keys().collect();
        assert_eq!(volumes, ["api-1.work", "api-2.work", "data"]);

        let numbered = compose(Copies::Numbered { numbers: &[3], of: 4 }).await;
        assert_eq!(numbered["services"]["api-3.proxy"]["environment"][COPY], "3");
        assert!(numbered["services"]["api-3"]["labels"].get(together::COPY).is_none());

        for (text, problem) in [
            ("image = \"a\"\nfirst = true", "first is for the containers in with"),
            ("image = \"a\"\nscratch = { a = \"/a\" }", "Use tmpfs"),
            ("image = \"a\"\n[with.b]\nport = 80\nimage = \"b\"", "b: It shares the service's network"),
            ("image = \"a\"\n[with.b]", "b: Say what to run"),
            ("image = \"a\"\n[with.B]\nimage = \"b\"", "B: Use lowercase"),
            ("image = \"a\"\n[with.b]\nimage = \"b\"\nvolumes = { x = \"/x\" }", "b: Add the volume x"),
            ("image = \"a\"\n[with.b]\nimage = \"b\"\nhealth = { http = \"/\" }", "b: Set health.port"),
            ("image = \"a\"\n[with.b]\nimage = \"b\"\nfirst = true\nhealth = \"true\"", "b: It runs to the end"),
            ("image = \"a\"\n[with.b]\nimage = \"b\"\nenv = { K = \"${NO}\" }", "b: K uses ${NO}"),
            ("image = \"a\"\n[with.b]\nimage = \"b\"\n[with.b.with.c]\nimage = \"c\"", "can't have a with of their own"),
        ] {
            let problems = checked(text, &[]).unwrap_err();
            assert!(problems.iter().any(|p| p.contains(problem)), "{text}: {problems:?}");
        }
    }

    #[tokio::test]
    async fn only_the_scale_changes_with_the_number_of_copies() {
        let container = checked("image = \"web\"\nport = 80", &[]).unwrap();
        let compose = async |copies| -> Value {
            let nothing = BTreeMap::new();
            let text = container
                .compose_copies("web", None, &nothing, &nothing, Copies::Same(copies))
                .await
                .unwrap();
            serde_json::from_str(&text).unwrap()
        };
        let one = compose(1).await;
        let mut three = compose(3).await;
        let part = three["services"]["web"].as_object_mut().unwrap();
        assert_eq!(part.remove("scale"), Some(json!(3)));
        assert_eq!(one, three);
    }

    #[tokio::test]
    async fn writes_a_compose_file_with_nothing_left_to_interpolate() {
        let dir =
            std::env::temp_dir().join(format!("innos-container-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("deploy")).unwrap();
        std::fs::create_dir_all(dir.join("api")).unwrap();
        std::fs::write(dir.join("deploy/app.toml"), "price = \"$5\"\n").unwrap();
        let container = checked(
            r#"
            build = "api"
            env = { DSN = "x:${DB_PASSWORD}@db", NOTE = "$HOME" }
            port = 8080
            volumes = { data = "/data" }
            files = { "/etc/app.toml" = "deploy/app.toml" }
            health = ["pg_isready"]
            "#,
            &["DB_PASSWORD"],
        )
        .unwrap();
        let secrets = BTreeMap::from([("DB_PASSWORD".to_owned(), "p$ss".to_owned())]);
        let env = BTreeMap::from([("DATABASE_URL".to_owned(), "postgres://x".to_owned())]);
        let text = container
            .compose("web", Some(&dir), &secrets, &env)
            .await
            .unwrap();
        let compose: Value = serde_json::from_str(&text).unwrap();
        let web = &compose["services"]["web"];
        assert_eq!(web["environment"]["DSN"], "x:p$$ss@db");
        assert_eq!(web["environment"]["NOTE"], "$$HOME");
        assert_eq!(web["environment"]["DB_PASSWORD"], "p$$ss");
        assert_eq!(web["environment"]["DATABASE_URL"], "postgres://x");
        let api = std::fs::canonicalize(dir.join("api")).unwrap();
        assert_eq!(web["build"]["context"], api.to_string_lossy().as_ref());
        assert_eq!(web["ports"][0]["target"], 8080);
        assert_eq!(web["healthcheck"]["test"], json!(["CMD", "pg_isready"]));
        assert_eq!(compose["configs"]["file0"]["content"], "price = \"$$5\"\n");
        assert_eq!(web["configs"][0]["target"], "/etc/app.toml");
        assert_eq!(compose["volumes"]["data"], json!({}));
        let with_ca = BTreeMap::from([(
            crate::databases::tls::CA_ENV.to_owned(),
            "-----BEGIN CERTIFICATE-----".to_owned(),
        )]);
        let text = container
            .compose("web", Some(&dir), &secrets, &with_ca)
            .await
            .unwrap();
        let compose: Value = serde_json::from_str(&text).unwrap();
        let web = &compose["services"]["web"];
        assert!(web["environment"].get(crate::databases::tls::CA_ENV).is_none());
        assert_eq!(compose["configs"]["innos_ca"]["content"], "-----BEGIN CERTIFICATE-----");
        assert!(
            web["configs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["target"] == crate::databases::tls::CA_PATH)
        );
        assert!(
            container
                .compose("web", None, &secrets, &env)
                .await
                .is_err()
        );
        std::os::unix::fs::symlink("/etc", dir.join("deploy/outside")).unwrap();
        let escaping = Container {
            files: BTreeMap::from([("/x".to_owned(), "deploy/outside/hostname".to_owned())]),
            ..container.clone()
        };
        assert!(
            escaping
                .compose("web", Some(&dir), &secrets, &env)
                .await
                .is_err()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
