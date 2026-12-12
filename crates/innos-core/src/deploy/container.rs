use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{duration, git};

const MAX_ENTRIES: usize = 100;
const MAX_VALUE: usize = 8192;
const MAX_MOUNTS: usize = 20;
const MAX_FILE: u64 = 1024 * 1024;
const MIN_MEMORY: u64 = 6 * 1024 * 1024;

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
}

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
    pub command: Command,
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
    pub ports: Vec<u16>,
    #[serde(default)]
    pub volumes: BTreeMap<String, String>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub tmpfs: Vec<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub init: bool,
    pub health: Option<RawHealth>,
    pub stop_signal: Option<String>,
    pub stop_timeout: Option<String>,
    pub memory: Option<toml::Value>,
    pub cpus: Option<toml::Value>,
    pub shm: Option<toml::Value>,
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
        command: Command,
        interval: Option<String>,
        timeout: Option<String>,
        start: Option<String>,
        retries: Option<u32>,
    },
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
            && self.files.is_empty()
            && self.tmpfs.is_empty()
            && !self.read_only
            && !self.init
            && self.health.is_none()
            && self.stop_signal.is_none()
            && self.stop_timeout.is_none()
            && self.memory.is_none()
            && self.cpus.is_none()
            && self.shm.is_none()
    }

    pub fn check(self, secrets: &[String], problem: &mut impl FnMut(&str)) -> Option<Container> {
        let mut problems = Vec::new();
        let container = self.convert(&mut problems);
        problems.extend(container.problems());
        for (key, value) in &container.env {
            if secrets.contains(key) {
                problems.push(format!(
                    "{key} is already a secret, so it's set for you. Take it out of env."
                ));
            }
            for used in references(value) {
                if !secrets.iter().any(|s| s == used) {
                    problems.push(format!(
                        "{key} uses ${{{used}}}, but {used} isn't one of this service's secrets."
                    ));
                }
            }
        }
        problems.iter().for_each(|p| problem(p));
        problems.is_empty().then_some(container)
    }

    fn convert(self, problems: &mut Vec<String>) -> Container {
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
        let health = self.health.map(|health| match health {
            RawHealth::Command(command) => Health {
                command,
                interval: None,
                timeout: None,
                start: None,
                retries: None,
            },
            RawHealth::Full {
                command,
                interval,
                timeout,
                start,
                retries,
            } => Health {
                command,
                interval: time("health.interval", interval, 3600, "10s"),
                timeout: time("health.timeout", timeout, 3600, "5s"),
                start: time("health.start", start, 3600, "1m"),
                retries,
            },
        });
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
        let mut ports = self.ports;
        ports.sort_unstable();
        ports.dedup();
        ports.retain(|p| Some(*p) != self.port);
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
            volumes: self.volumes,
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
        }
    }
}

impl Container {
    pub fn problems(&self) -> Vec<String> {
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
        if self.port == Some(0) || self.ports.contains(&0) {
            note("Ports go from 1 to 65535.".into());
        }
        if self.ports.len() > MAX_MOUNTS {
            note("List at most 20 ports.".into());
        }
        if self.volumes.len() + self.files.len() + self.tmpfs.len() > MAX_MOUNTS {
            note("Use at most 20 volumes, files and tmpfs folders together.".into());
        }
        let mut targets: Vec<&str> = Vec::new();
        for (name, target) in &self.volumes {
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
        if let Some(health) = &self.health {
            if !valid_command(&health.command) {
                note("Set the health command to a line of text or a list of arguments.".into());
            }
            if health.retries.is_some_and(|r| !(1..=100).contains(&r)) {
                note("Set health.retries between 1 and 100.".into());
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

    pub fn from_repo(&self) -> bool {
        self.build.is_some() || !self.files.is_empty()
    }

    pub fn repo_paths(&self) -> Vec<String> {
        let mut paths = Vec::new();
        if let Some(build) = &self.build {
            let dockerfile = build.dockerfile.as_deref().unwrap_or("Dockerfile");
            paths.push(match build.context.as_str() {
                "." => dockerfile.to_owned(),
                context => format!("{context}/{dockerfile}"),
            });
        }
        paths.extend(self.files.values().cloned());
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
        let mut service = Map::new();
        service.insert("restart".into(), json!("unless-stopped"));
        if let Some(image) = &self.image {
            service.insert("image".into(), json!(image));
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
            service.insert("build".into(), Value::Object(spec));
        }
        if let Some(command) = &self.command {
            service.insert("command".into(), json!(command));
        }
        if let Some(entrypoint) = &self.entrypoint {
            service.insert("entrypoint".into(), json!(entrypoint));
        }
        if let Some(workdir) = &self.workdir {
            service.insert("working_dir".into(), json!(workdir));
        }
        if let Some(user) = &self.user {
            service.insert("user".into(), json!(user));
        }
        let mut environment: Map<String, Value> = env
            .iter()
            .chain(secrets)
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect();
        for (key, value) in &self.env {
            environment.insert(key.clone(), json!(fill(value, secrets)));
        }
        if !environment.is_empty() {
            service.insert("environment".into(), Value::Object(environment));
        }
        let exposed: Vec<String> = self
            .port
            .iter()
            .chain(&self.ports)
            .map(u16::to_string)
            .collect();
        if !exposed.is_empty() {
            service.insert("expose".into(), json!(exposed));
        }
        if let Some(port) = self.port {
            service.insert(
                "ports".into(),
                json!([{ "target": port, "host_ip": "127.0.0.1" }]),
            );
        }
        let mut mounts: Vec<Value> = self
            .volumes
            .iter()
            .map(|(name, target)| json!({ "type": "volume", "source": name, "target": target }))
            .collect();
        mounts.extend(
            self.tmpfs
                .iter()
                .map(|target| json!({ "type": "tmpfs", "target": target })),
        );
        if !mounts.is_empty() {
            service.insert("volumes".into(), json!(mounts));
        }
        let mut configs = Map::new();
        let mut mounted = Vec::new();
        for (index, (target, source)) in self.files.iter().enumerate() {
            let checkout = checkout.ok_or("the service mounts files from the repository")?;
            let content = read_file(checkout, source).await?;
            let key = format!("file{index}");
            configs.insert(key.clone(), json!({ "content": content }));
            mounted.push(json!({ "source": key, "target": target }));
        }
        if !mounted.is_empty() {
            service.insert("configs".into(), json!(mounted));
        }
        if self.read_only {
            service.insert("read_only".into(), json!(true));
        }
        if self.init {
            service.insert("init".into(), json!(true));
        }
        if let Some(health) = &self.health {
            let test = match &health.command {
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
            service.insert("healthcheck".into(), Value::Object(check));
        }
        if let Some(signal) = &self.stop_signal {
            service.insert("stop_signal".into(), json!(signal));
        }
        if let Some(seconds) = self.stop_timeout {
            service.insert("stop_grace_period".into(), json!(format!("{seconds}s")));
        }
        if let Some(bytes) = self.memory {
            service.insert("mem_limit".into(), json!(bytes));
        }
        if let Some(cpus) = self.cpus {
            service.insert("cpus".into(), json!(cpus));
        }
        if let Some(bytes) = self.shm {
            service.insert("shm_size".into(), json!(bytes));
        }
        let mut compose = Map::new();
        compose.insert("services".into(), json!({ name: service }));
        if !self.volumes.is_empty() {
            let volumes: Map<String, Value> = self
                .volumes
                .keys()
                .map(|name| (name.clone(), json!({})))
                .collect();
            compose.insert("volumes".into(), Value::Object(volumes));
        }
        if !configs.is_empty() {
            compose.insert("configs".into(), Value::Object(configs));
        }
        let mut compose = Value::Object(compose);
        escape(&mut compose);
        serde_json::to_string_pretty(&compose).map_err(|e| e.to_string())
    }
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

fn scalar(value: toml::Value) -> Option<String> {
    match value {
        toml::Value::String(text) => Some(text),
        toml::Value::Integer(n) => Some(n.to_string()),
        toml::Value::Float(n) => Some(n.to_string()),
        toml::Value::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

fn size(value: &toml::Value) -> Option<u64> {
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

fn references(value: &str) -> Vec<&str> {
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

fn fill(value: &str, secrets: &BTreeMap<String, String>) -> String {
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

fn valid_env(name: &str) -> bool {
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
            ports = [9000, 8080, 9000]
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
        assert_eq!(container.ports, vec![9000]);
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
