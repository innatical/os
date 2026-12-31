mod blocklist;
mod roll;

use innos::store::UpdateSchedule;
use std::{
    cmp::Ordering,
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering as Atomic},
    },
};

use serde::{Deserialize, Serialize};
use tokio::process::Command;

pub use blocklist::{Blocklist, Entry, Flag, List as BlockedPackages};
pub use roll::{ask, keep_checked, keep_updated, overview, set_schedule};

use innos::store::Store;

const UNIT: &str = "innos-packages";
const SPLIT: &str = "@@innos-security@@";
const LOG_TAIL: usize = 30;
const STUCK_AFTER: u64 = 3 * 60 * 60;
const RUN: &str = r#"sh "$1" >"$2" 2>&1; echo $? >"$3.part" && mv "$3.part" "$3""#;
const APT_PINS: &str = "/etc/apt/preferences.d/innos-blocked";
const APT_OPTIONS: &str = "-o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Manager {
    Apt,
    Dnf,
    Zypper,
    Pacman,
}

#[derive(Clone, Debug)]
pub struct Distro {
    pub manager: Manager,
    pub name: String,
    pub rolling: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Package {
    pub name: String,
    pub from: Option<String>,
    pub to: String,
    pub security: bool,
    #[serde(default)]
    pub seen_at: u64,
    #[serde(default)]
    pub blocked: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub packages: Vec<Package>,
    pub security_known: bool,
    #[serde(default)]
    pub rolling: bool,
    #[serde(default)]
    pub flagged: Vec<Flag>,
    pub reboot: bool,
    pub checked_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub at: u64,
    pub ok: bool,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub security_only: bool,
    #[serde(default)]
    pub ready_before: Option<u64>,
    #[serde(default)]
    pub fix: bool,
}

impl Choice {
    pub fn everything() -> Self {
        Self::default()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Started {
    at: u64,
    #[serde(default)]
    choice: Choice,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct View {
    pub supported: bool,
    pub distro: Option<String>,
    pub manager: Option<Manager>,
    pub state: String,
    pub pending: Option<Pending>,
    pub result: Option<Outcome>,
    pub error: Option<String>,
    pub booted_at: u64,
    #[serde(default)]
    pub blocklist: Option<u64>,
}

pub fn disruptive(name: &str) -> bool {
    const EXACT: [&str; 30] = [
        "linux",
        "linux-lts",
        "linux-zen",
        "linux-hardened",
        "linux-rt",
        "kernel",
        "glibc",
        "libc6",
        "libc-bin",
        "systemd",
        "systemd-sysv",
        "libsystemd0",
        "libsystemd-shared",
        "udev",
        "dbus",
        "dbus-daemon",
        "dbus-broker",
        "docker",
        "docker.io",
        "docker-ce",
        "docker-ce-cli",
        "docker-engine",
        "containerd",
        "containerd.io",
        "runc",
        "moby-engine",
        "moby-containerd",
        "moby-runc",
        "podman-docker",
        "docker-buildx-plugin",
    ];
    EXACT.contains(&name)
        || ["linux-image-", "linux-modules-", "kernel-"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

impl Pending {
    pub fn chosen(&self, choice: Choice) -> Vec<&Package> {
        let fixes = |p: &&Package| self.flagged.iter().any(|f| f.name == p.name);
        if self.rolling {
            let held = self.packages.iter().any(|p| p.blocked.is_some());
            let wanted = if choice.fix {
                self.packages.iter().any(|p| fixes(&p))
            } else {
                self.packages.iter().all(|p| ready(choice, p))
            };
            return if held || !wanted {
                Vec::new()
            } else {
                self.packages.iter().collect()
            };
        }
        self.packages
            .iter()
            .filter(|p| p.blocked.is_none())
            .filter(|p| {
                if choice.fix {
                    fixes(p)
                } else {
                    (!choice.security_only || !self.security_known || p.security)
                        && ready(choice, p)
                }
            })
            .collect()
    }

    pub fn fixable(&self) -> bool {
        !self
            .chosen(Choice {
                fix: true,
                ..Choice::default()
            })
            .is_empty()
    }

    pub fn blocked(&self) -> impl Iterator<Item = &Package> {
        self.packages.iter().filter(|p| p.blocked.is_some())
    }

    pub fn disruptive(&self, choice: Choice) -> bool {
        self.chosen(choice).iter().any(|p| disruptive(&p.name))
    }
}

fn ready(choice: Choice, package: &Package) -> bool {
    choice
        .ready_before
        .is_none_or(|before| package.seen_at <= before)
}

fn field(release: &str, key: &str) -> Option<String> {
    release.lines().find_map(|line| {
        let value = line.strip_prefix(key)?.strip_prefix('=')?;
        Some(value.trim().trim_matches('"').to_owned())
    })
}

fn has(binary: &str) -> bool {
    ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
        .iter()
        .any(|dir| Path::new(dir).join(binary).exists())
}

pub fn detect() -> Option<Distro> {
    if Path::new("/run/ostree-booted").exists()
        || has("transactional-update")
        || !Path::new("/run/systemd/system").exists()
    {
        return None;
    }
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let manager = [
        ("apt-get", Manager::Apt),
        ("dnf", Manager::Dnf),
        ("pacman", Manager::Pacman),
        ("zypper", Manager::Zypper),
    ]
    .into_iter()
    .find(|(binary, _)| has(binary))?
    .1;
    let id = field(&release, "ID").unwrap_or_default();
    Some(Distro {
        manager,
        name: field(&release, "PRETTY_NAME")
            .or_else(|| field(&release, "NAME"))
            .unwrap_or_else(|| "Linux".into()),
        rolling: id == "opensuse-tumbleweed" || id == "opensuse-slowroll",
    })
}

pub fn parse_apt(text: &str) -> Vec<Package> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("Inst ")?;
            let (name, rest) = rest.split_once(' ').unwrap_or((rest, ""));
            let rest = rest.trim_start();
            let (from, rest) = match rest.strip_prefix('[') {
                Some(inner) => {
                    let (from, rest) = inner.split_once(']')?;
                    (Some(from.to_owned()), rest.trim_start())
                }
                None => (None, rest),
            };
            let details = rest.strip_prefix('(')?.split(')').next()?;
            Some(Package {
                name: name.to_owned(),
                from,
                to: details.split_whitespace().next()?.to_owned(),
                security: details.to_ascii_lowercase().contains("security"),
                seen_at: 0,
                blocked: None,
            })
        })
        .collect()
}

fn without_arch(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(name, _)| name)
}

pub fn parse_dnf(text: &str) -> Vec<Package> {
    let mut found = Vec::new();
    let mut waiting: Option<&str> = None;
    for line in text.lines() {
        if line.starts_with("Obsoleting") {
            break;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let (name, to) = match (tokens.as_slice(), waiting.take()) {
            ([name, to, _repo], None) if name.contains('.') => (*name, *to),
            ([to, _repo], Some(name)) => (name, *to),
            ([name], None) if name.contains('.') && !name.ends_with(':') => {
                waiting = Some(name);
                continue;
            }
            _ => continue,
        };
        if !to.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        found.push(Package {
            name: without_arch(name).to_owned(),
            from: None,
            to: to.to_owned(),
            security: false,
            seen_at: 0,
            blocked: None,
        });
    }
    found
}

pub fn mark_dnf_security(packages: &mut [Package], advisories: &str) {
    for token in advisories.split_whitespace() {
        for package in packages.iter_mut() {
            if token
                .strip_prefix(package.name.as_str())
                .and_then(|rest| rest.strip_prefix('-'))
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            {
                package.security = true;
            }
        }
    }
}

pub fn parse_zypper(text: &str) -> Vec<Package> {
    text.lines()
        .filter_map(|line| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            let [_, _, name, from, to, _] = cells.as_slice() else {
                return None;
            };
            if *name == "Name" || name.is_empty() || name.starts_with('-') {
                return None;
            }
            Some(Package {
                name: (*name).to_owned(),
                from: Some((*from).to_owned()),
                to: (*to).to_owned(),
                security: false,
                seen_at: 0,
                blocked: None,
            })
        })
        .collect()
}

pub fn mark_zypper_security(packages: &mut [Package], dry_run: &str) {
    let mut listing = false;
    for line in dry_run.lines() {
        if line.starts_with("The following") {
            listing = line.contains("upgraded") || line.contains("NEW");
            continue;
        }
        if line.trim().is_empty() || !line.starts_with(' ') {
            listing = false;
            continue;
        }
        if listing {
            for name in line.split_whitespace() {
                if let Some(package) = packages.iter_mut().find(|p| p.name == name) {
                    package.security = true;
                }
            }
        }
    }
}

pub fn parse_pacman(text: &str) -> Vec<Package> {
    text.lines()
        .filter(|line| !line.contains("[ignored]"))
        .filter_map(|line| {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let [name, from, "->", to] = tokens.as_slice() else {
                return None;
            };
            Some(Package {
                name: (*name).to_owned(),
                from: Some((*from).to_owned()),
                to: (*to).to_owned(),
                security: false,
                seen_at: 0,
                blocked: None,
            })
        })
        .collect()
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let chunks = |text: &str| -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in text.chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((was, chunk)) if *was == digit => chunk.push(c),
                _ => out.push((digit, c.to_string())),
            }
        }
        out
    };
    for (x, y) in chunks(a).iter().zip(chunks(b).iter()) {
        let order = match (x, y) {
            ((true, x), (true, y)) => {
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                x.len().cmp(&y.len()).then_with(|| x.cmp(y))
            }
            ((_, x), (_, y)) => x.cmp(y),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    chunks(a).len().cmp(&chunks(b).len())
}

pub fn kernel_changed(running: &str, installed: &[String]) -> bool {
    if installed.is_empty() {
        return false;
    }
    if !installed.iter().any(|k| k == running) {
        return true;
    }
    installed
        .iter()
        .max_by(|a, b| compare_versions(a, b))
        .is_some_and(|newest| newest != running)
}

fn installed_kernels() -> Vec<String> {
    let mut found = Vec::new();
    for dir in ["/usr/lib/modules", "/lib/modules"] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().join("kernel").is_dir()
                && let Some(name) = entry.file_name().to_str()
                && !found.iter().any(|k| k == name)
            {
                found.push(name.to_owned());
            }
        }
    }
    found
}

fn running_kernel() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|k| k.trim().to_owned())
}

async fn host(script: &str) -> Result<(i32, String), String> {
    let output = Command::new("systemd-run")
        .args([
            "--quiet",
            "--wait",
            "--pipe",
            "--collect",
            "--setenv=LC_ALL=C",
            "--setenv=DEBIAN_FRONTEND=noninteractive",
            "--",
            "sh",
            "-c",
            script,
        ])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("couldn't run the package manager: {e}"))?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let code = output.status.code().unwrap_or(-1);
    if code != 0 {
        let error = String::from_utf8_lossy(&output.stderr);
        let last = error
            .lines()
            .chain(text.lines())
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("it stopped with an error")
            .trim()
            .to_owned();
        return Err(last);
    }
    Ok((code, text))
}

fn safe_version(version: &str) -> bool {
    !version.is_empty()
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '_' | ':' | '~'))
}

fn without_epoch(version: &str) -> &str {
    version.split_once(':').map_or(version, |(_, rest)| rest)
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '_' | ':'))
}

impl Distro {
    fn check_script(&self, dir: &Path) -> String {
        match self.manager {
            Manager::Apt => {
                "apt-get -qq update >/dev/null && apt-get -s -o Debug::NoLocking=1 full-upgrade"
                    .into()
            }
            Manager::Dnf => format!(
                "dnf -q check-update --refresh; code=$?; [ $code = 0 ] || [ $code = 100 ] || exit $code; echo {SPLIT}; dnf -q updateinfo list --security 2>/dev/null; exit 0"
            ),
            Manager::Zypper => format!(
                "zypper -n -q refresh >/dev/null && zypper -n -q list-updates{} || exit $?; echo {SPLIT}; zypper -n patch --dry-run --category security 2>/dev/null; exit 0",
                if self.rolling { " --dup" } else { "" }
            ),
            Manager::Pacman => {
                let db = dir.join("pacman-db");
                let db = db.display();
                format!(
                    "mkdir -p '{db}' && ln -sfn /var/lib/pacman/local '{db}/local' && pacman -Sy --dbpath '{db}' --logfile /dev/null >/dev/null && {{ pacman -Qu --dbpath '{db}' || true; }}"
                )
            }
        }
    }

    fn parse(&self, text: &str) -> (Vec<Package>, bool) {
        let (list, security) = text.split_once(SPLIT).unwrap_or((text, ""));
        match self.manager {
            Manager::Apt => (parse_apt(list), true),
            Manager::Dnf => {
                let mut packages = parse_dnf(list);
                mark_dnf_security(&mut packages, security);
                (packages, true)
            }
            Manager::Zypper => {
                let mut packages = parse_zypper(list);
                mark_zypper_security(&mut packages, security);
                (packages, true)
            }
            Manager::Pacman => (parse_pacman(list), false),
        }
    }

    fn reboot_script(&self) -> &'static str {
        match self.manager {
            Manager::Apt => "[ -e /run/reboot-required ] || [ -e /var/run/reboot-required ]",
            Manager::Dnf => {
                "dnf -q needs-restarting -r >/dev/null 2>&1; [ $? = 1 ] || { needs-restarting -r >/dev/null 2>&1; [ $? = 1 ]; }"
            }
            Manager::Zypper => "zypper -n needs-rebooting >/dev/null 2>&1; [ $? = 102 ]",
            Manager::Pacman => "false",
        }
    }

    fn installed_script(&self) -> &'static str {
        match self.manager {
            Manager::Apt => "dpkg-query -W -f='${Package} ${Version}\\n'",
            Manager::Dnf | Manager::Zypper => {
                "rpm -qa --qf '%{NAME} %{EPOCHNUM}:%{VERSION}-%{RELEASE}\\n'"
            }
            Manager::Pacman => "pacman -Q",
        }
    }

    pub fn apply_script(&self, pending: Option<&Pending>, choice: Choice) -> String {
        let held: Vec<(&str, &str)> = pending
            .into_iter()
            .flat_map(Pending::blocked)
            .filter(|p| safe_name(&p.name) && safe_version(&p.to))
            .map(|p| (p.name.as_str(), p.to.as_str()))
            .collect();
        let named = !self.rolling
            && (choice.ready_before.is_some()
                || choice.fix
                || !held.is_empty()
                || (self.manager == Manager::Apt && choice.security_only));
        let names: Vec<&str> = pending
            .map(|p| p.chosen(choice))
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.name.as_str())
            .filter(|n| safe_name(n))
            .collect();
        if names.is_empty() && (named || pending.is_some_and(|p| p.blocked().next().is_some())) {
            return "exit 0\n".into();
        }
        let names = names.join(" ");
        match self.manager {
            Manager::Apt => {
                let pins: String = held
                    .iter()
                    .map(|(name, version)| {
                        format!("Package: {name}\nPin: version {version}\nPin-Priority: -1\n\n")
                    })
                    .collect();
                let pin = if pins.is_empty() {
                    format!("rm -f {APT_PINS}\n")
                } else {
                    format!("printf '%s' '{pins}' > {APT_PINS}\n")
                };
                let run = if named {
                    format!("install --only-upgrade {names}")
                } else {
                    "full-upgrade".into()
                };
                format!("{pin}apt-get -qq update && apt-get -y {APT_OPTIONS} {run}\n")
            }
            Manager::Dnf => {
                let excludes: String = held
                    .iter()
                    .map(|(name, version)| format!(" --exclude={name}-{}*", without_epoch(version)))
                    .collect();
                if named {
                    format!("dnf -y upgrade --refresh{excludes} {names}\n")
                } else {
                    format!(
                        "dnf -y upgrade --refresh{excludes}{}\n",
                        if choice.security_only {
                            " --security"
                        } else {
                            ""
                        }
                    )
                }
            }
            Manager::Zypper => {
                let run = if self.rolling {
                    "zypper -n dup".to_owned()
                } else if named {
                    format!("zypper -n update {names}")
                } else if choice.security_only {
                    "zypper -n --non-interactive-include-reboot-patches patch --category security"
                        .to_owned()
                } else {
                    "zypper -n update".to_owned()
                };
                zypper(&run, &held)
            }
            Manager::Pacman => "pacman -Syu --noconfirm\n".into(),
        }
    }
}

fn zypper(run: &str, held: &[(&str, &str)]) -> String {
    let locks: Vec<String> = held
        .iter()
        .map(|(name, version)| format!("'{name} = {version}'"))
        .collect();
    let (lock, unlock) = if locks.is_empty() {
        (String::new(), String::new())
    } else {
        let locks = locks.join(" ");
        (
            format!("zypper -n -q addlock {locks} >/dev/null\n"),
            format!("zypper -n -q removelock {locks} >/dev/null\n"),
        )
    };
    format!(
        "{lock}{run}; code=$?\n[ $code = 103 ] && {{ {run}; code=$?; }}\n[ $code = 102 ] && code=0\n{unlock}exit $code\n"
    )
}

pub struct Packages {
    dir: PathBuf,
    store: Store,
    distro: Option<Distro>,
    checking: tokio::sync::Mutex<()>,
    error: Mutex<Option<String>>,
    blocklist: Blocklist,
    pub now: AtomicBool,
}

impl Packages {
    pub fn new(data_dir: &Path, store: Store) -> Self {
        let dir = data_dir.join("packages");
        Self {
            blocklist: Blocklist::new(dir.clone(), data_dir.to_owned()),
            dir,
            store,
            distro: detect(),
            checking: tokio::sync::Mutex::new(()),
            error: Mutex::new(None),
            now: AtomicBool::new(false),
        }
    }

    pub fn supported(&self) -> bool {
        self.distro.is_some()
    }

    pub async fn schedule(&self) -> innos::error::Result<UpdateSchedule> {
        self.store.update_schedule().await
    }

    pub async fn set_schedule(&self, schedule: UpdateSchedule) -> innos::error::Result<()> {
        self.store.set_update_schedule(schedule).await
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn read<T: serde::de::DeserializeOwned>(&self, name: &str) -> Option<T> {
        serde_json::from_slice(&fs::read(self.path(name)).ok()?).ok()
    }

    fn write<T: Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let part = self.path(&format!("{name}.part"));
        fs::write(&part, serde_json::to_vec(value).map_err(io::Error::other)?)?;
        fs::rename(part, self.path(name))
    }

    pub fn pending(&self) -> Option<Pending> {
        self.read("pending.json")
    }

    pub fn result(&self) -> Option<Outcome> {
        self.read("result.json")
    }

    fn started(&self) -> Option<Started> {
        self.read("started.json")
    }

    pub fn applying(&self) -> bool {
        self.started().is_some()
    }

    pub fn booted_at() -> u64 {
        innos::now().saturating_sub(sysinfo::System::uptime())
    }

    pub fn view(&self) -> View {
        let state = if self.started().is_some() {
            "applying"
        } else if self.checking.try_lock().is_err() {
            "checking"
        } else {
            "idle"
        };
        View {
            supported: self.supported(),
            distro: self.distro.as_ref().map(|d| d.name.clone()),
            manager: self.distro.as_ref().map(|d| d.manager),
            state: state.into(),
            pending: self.pending(),
            result: self.result(),
            error: self.error.lock().unwrap().clone(),
            booted_at: Self::booted_at(),
            blocklist: self.blocklist.list().map(|l| l.issued),
        }
    }

    async fn reboot_needed(&self, distro: &Distro) -> bool {
        let kernel = running_kernel().is_some_and(|k| kernel_changed(&k, &installed_kernels()));
        kernel || host(distro.reboot_script()).await.is_ok()
    }

    fn remember_seen(&self, packages: &mut [Package]) {
        let before: HashMap<String, u64> = self.read("seen.json").unwrap_or_default();
        let now = innos::now();
        let mut seen = HashMap::new();
        for package in packages.iter_mut() {
            let key = format!("{}={}", package.name, package.to);
            package.seen_at = before.get(&key).copied().unwrap_or(now);
            seen.insert(key, package.seen_at);
        }
        let _ = self.write("seen.json", &seen);
    }

    pub async fn check(&self) -> Result<Pending, String> {
        let distro = self
            .distro
            .clone()
            .ok_or("This system's packages can't be updated from here.")?;
        let _checking = self.checking.lock().await;
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let found = host(&distro.check_script(&self.dir)).await;
        let (mut packages, security_known) = match found {
            Ok((_, text)) => distro.parse(&text),
            Err(error) => {
                *self.error.lock().unwrap() = Some(error.clone());
                innos::changes::emit(&["system"]);
                return Err(error);
            }
        };
        self.remember_seen(&mut packages);
        match host(distro.installed_script()).await {
            Ok((_, text)) => {
                let _ = self.write("installed.json", &blocklist::parse_installed(&text));
            }
            Err(error) => tracing::warn!(error, "listing installed packages"),
        }
        let mut pending = Pending {
            packages,
            security_known,
            rolling: distro.rolling,
            reboot: self.reboot_needed(&distro).await,
            checked_at: innos::now(),
            flagged: Vec::new(),
        };
        self.mark(distro.manager, &mut pending);
        *self.error.lock().unwrap() = None;
        self.write("pending.json", &pending)
            .map_err(|e| e.to_string())?;
        innos::changes::emit(&["system"]);
        Ok(pending)
    }

    fn mark(&self, manager: Manager, pending: &mut Pending) {
        let list = self.blocklist.list().unwrap_or_default();
        for package in &mut pending.packages {
            package.blocked = list
                .find(manager, &package.name, &package.to)
                .map(|e| e.id.clone());
        }
        let installed: Vec<(String, String)> = self.read("installed.json").unwrap_or_default();
        pending.flagged = list.flags(manager, &installed);
    }

    pub async fn refresh_blocklist(&self) {
        let Some(distro) = self.distro.clone() else {
            return;
        };
        match self.blocklist.refresh().await {
            Ok(true) => {
                let _checking = self.checking.lock().await;
                if let Some(mut pending) = self.pending() {
                    self.mark(distro.manager, &mut pending);
                    if !pending.flagged.is_empty() {
                        tracing::warn!(flagged = ?pending.flagged, "a blocked package is installed");
                    }
                    let _ = self.write("pending.json", &pending);
                    innos::changes::emit(&["system"]);
                }
            }
            Ok(false) => {}
            Err(error) => tracing::debug!(error, "fetching the package blocklist"),
        }
    }

    pub async fn apply(&self, choice: Choice) -> Result<(), String> {
        let distro = self
            .distro
            .clone()
            .ok_or("This system's packages can't be updated from here.")?;
        if self.applying() {
            return Ok(());
        }
        let script = distro.apply_script(self.pending().as_ref(), choice);
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        for name in ["exit", "log"] {
            let _ = fs::remove_file(self.path(name));
        }
        fs::write(self.path("apply.sh"), script).map_err(|e| e.to_string())?;
        self.write(
            "started.json",
            &Started {
                at: innos::now(),
                choice,
            },
        )
        .map_err(|e| e.to_string())?;
        let output = Command::new("systemd-run")
            .args([
                "--unit",
                UNIT,
                "--collect",
                "--quiet",
                "--setenv=LC_ALL=C",
                "--setenv=DEBIAN_FRONTEND=noninteractive",
                "--",
                "sh",
                "-c",
                RUN,
                UNIT,
            ])
            .arg(self.path("apply.sh"))
            .arg(self.path("log"))
            .arg(self.path("exit"))
            .stdin(Stdio::null())
            .output()
            .await;
        match output {
            Ok(output) if output.status.success() => {
                tracing::info!(?choice, "updating system packages");
                innos::changes::emit(&["system"]);
                Ok(())
            }
            Ok(output) => {
                let _ = fs::remove_file(self.path("started.json"));
                Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
            }
            Err(error) => {
                let _ = fs::remove_file(self.path("started.json"));
                Err(error.to_string())
            }
        }
    }

    pub async fn settle(&self) -> bool {
        let Some(started) = self.started() else {
            return false;
        };
        let code = fs::read_to_string(self.path("exit"))
            .ok()
            .and_then(|c| c.trim().parse::<i32>().ok());
        let outcome = match code {
            Some(0) => Outcome {
                at: innos::now(),
                ok: true,
                text: "Updated".into(),
            },
            Some(code) => {
                let log = fs::read_to_string(self.path("log")).unwrap_or_default();
                let tail: Vec<&str> = log
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .rev()
                    .take(LOG_TAIL)
                    .collect();
                let last = tail.first().map_or("", |l| l.trim());
                Outcome {
                    at: innos::now(),
                    ok: false,
                    text: format!("The package manager stopped with code {code}. {last}")
                        .trim()
                        .to_owned(),
                }
            }
            None if innos::now().saturating_sub(started.at) > STUCK_AFTER => Outcome {
                at: innos::now(),
                ok: false,
                text: "The update stopped before it finished.".into(),
            },
            None => return false,
        };
        if self.write("result.json", &outcome).is_err() {
            return false;
        }
        let _ = fs::remove_file(self.path("started.json"));
        innos::changes::emit(&["system"]);
        let _ = self.check().await;
        true
    }

    pub fn reboot(&self) -> Result<(), String> {
        self.write("rebooted.json", &innos::now())
            .map_err(|e| e.to_string())?;
        tracing::info!("restarting to finish system updates");
        innos::power::act("reboot").map_err(|e| e.to_string())
    }

    pub fn rebooted_at(&self) -> Option<u64> {
        self.read("rebooted.json")
    }

    pub fn take_now(&self) -> bool {
        self.now.swap(false, Atomic::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_apt_simulations() {
        let text = "\
Reading package lists...
Inst libc6 [2.36-9+deb12u3] (2.36-9+deb12u4 Debian-Security:12/stable-security [amd64]) []
Inst linux-image-6.1.0-18-amd64 (6.1.76-1 Debian-Security:12/stable-security [amd64])
Inst tzdata [2024a-0+deb12u1] (2025a-0+deb12u1 Debian:12.9/stable [all])
Conf libc6 (2.36-9+deb12u4 Debian-Security:12/stable-security [amd64])";
        let found = parse_apt(text);
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].name, "libc6");
        assert_eq!(found[0].from.as_deref(), Some("2.36-9+deb12u3"));
        assert_eq!(found[0].to, "2.36-9+deb12u4");
        assert!(found[0].security);
        assert_eq!(found[1].from, None);
        assert!(!found[2].security);
        let pending = Pending {
            packages: found,
            security_known: true,
            ..Pending::default()
        };
        let secure = Choice {
            security_only: true,
            ready_before: None,
            fix: false,
        };
        assert_eq!(pending.chosen(secure).len(), 2);
        assert!(pending.disruptive(secure));
    }

    #[test]
    fn reads_dnf_lists_and_advisories() {
        let text = "
kernel-core.x86_64                 6.8.9-300.fc40          updates
openssl-libs.x86_64                1:3.2.1-6.fc40          updates
a-very-long-package-name-that-wraps.noarch
                                   2.0-1.fc40              updates
Obsoleting Packages
grub2-tools.x86_64                 1:2.06-120.fc40         updates";
        let mut found = parse_dnf(text);
        let names: Vec<&str> = found.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "kernel-core",
                "openssl-libs",
                "a-very-long-package-name-that-wraps"
            ]
        );
        mark_dnf_security(
            &mut found,
            "FEDORA-2024-1 Important/Sec. openssl-libs-1:3.2.1-6.fc40.x86_64\nFEDORA-2024-2 bugfix kernel-6.8.9",
        );
        assert!(found[1].security);
        assert!(!found[0].security);
    }

    #[test]
    fn reads_zypper_tables_and_security_patches() {
        let text = "\
S | Repository | Name    | Current Version | Available Version | Arch
--+------------+---------+-----------------+-------------------+-------
v | Update     | openssl | 3.0.8-1.1       | 3.0.8-1.2         | x86_64
v | Update     | vim     | 9.0-1           | 9.1-1             | x86_64";
        let mut found = parse_zypper(text);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].to, "3.0.8-1.2");
        mark_zypper_security(
            &mut found,
            "Loading repository data...\nThe following 2 packages are going to be upgraded:\n  libopenssl3 openssl\n\n2 packages to upgrade.",
        );
        assert!(found[0].security);
        assert!(!found[1].security);
    }

    #[test]
    fn reads_pacman_updates() {
        let found =
            parse_pacman("linux 6.9.6.arch1-1 -> 6.9.7.arch1-1\nvim 9.1-1 -> 9.1-2 [ignored]\n");
        assert_eq!(found.len(), 1);
        assert!(disruptive(&found[0].name));
        let pending = Pending {
            packages: found,
            security_known: false,
            ..Pending::default()
        };
        assert_eq!(
            pending
                .chosen(Choice {
                    security_only: true,
                    ready_before: None,
                    fix: false
                })
                .len(),
            1
        );
    }

    #[test]
    fn knows_which_packages_need_the_server_emptied_first() {
        for name in [
            "linux-image-amd64",
            "kernel-core",
            "kernel-default",
            "libc6",
            "docker-ce",
            "containerd.io",
            "systemd",
        ] {
            assert!(disruptive(name), "{name}");
        }
        for name in ["openssl", "vim", "linux-firmware-misc", "tzdata"] {
            assert!(!disruptive(name), "{name}");
        }
    }

    #[test]
    fn notices_a_newer_kernel() {
        let installed = |list: &[&str]| list.iter().map(|k| (*k).to_owned()).collect::<Vec<_>>();
        assert!(!kernel_changed(
            "6.1.0-18-amd64",
            &installed(&["6.1.0-17-amd64", "6.1.0-18-amd64"])
        ));
        assert!(kernel_changed(
            "6.1.0-9-amd64",
            &installed(&["6.1.0-9-amd64", "6.1.0-18-amd64"])
        ));
        assert!(kernel_changed(
            "6.9.6-arch1-1",
            &installed(&["6.9.7-arch1-1"])
        ));
        assert!(!kernel_changed("6.9.6-arch1-1", &[]));
    }

    #[test]
    fn security_updates_on_apt_name_only_safe_packages() {
        let distro = Distro {
            manager: Manager::Apt,
            name: "Debian".into(),
            rolling: false,
        };
        let pending = Pending {
            packages: vec![
                Package {
                    name: "libc6".into(),
                    from: None,
                    to: "2".into(),
                    security: true,
                    seen_at: 0,
                    blocked: None,
                },
                Package {
                    name: "evil; rm -rf /".into(),
                    from: None,
                    to: "2".into(),
                    security: true,
                    seen_at: 0,
                    blocked: None,
                },
                Package {
                    name: "vim".into(),
                    from: None,
                    to: "2".into(),
                    security: false,
                    seen_at: 0,
                    blocked: None,
                },
            ],
            security_known: true,
            ..Pending::default()
        };
        let secure = Choice {
            security_only: true,
            ready_before: None,
            fix: false,
        };
        let script = distro.apply_script(Some(&pending), secure);
        assert!(script.ends_with("install --only-upgrade libc6\n"));
        assert!(
            distro
                .apply_script(Some(&pending), Choice::everything())
                .contains("full-upgrade")
        );
        let zypper = Distro {
            manager: Manager::Zypper,
            name: "openSUSE Tumbleweed".into(),
            rolling: true,
        };
        assert!(
            zypper
                .apply_script(None, Choice::everything())
                .starts_with("zypper -n dup;")
        );
    }

    #[test]
    fn new_versions_wait_before_they_install() {
        let package = |name: &str, seen_at: u64| Package {
            name: name.into(),
            from: None,
            to: "2".into(),
            security: false,
            seen_at,
            blocked: None,
        };
        let mut pending = Pending {
            packages: vec![package("vim", 100), package("curl", 500)],
            security_known: true,
            ..Pending::default()
        };
        let waited = Choice {
            security_only: false,
            ready_before: Some(200),
            fix: false,
        };
        let names: Vec<&str> = pending
            .chosen(waited)
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["vim"]);
        let debian = Distro {
            manager: Manager::Apt,
            name: "Debian".into(),
            rolling: false,
        };
        assert!(
            debian
                .apply_script(Some(&pending), waited)
                .ends_with("install --only-upgrade vim\n")
        );
        pending.rolling = true;
        assert!(pending.chosen(waited).is_empty());
        assert_eq!(pending.chosen(Choice::everything()).len(), 2);
    }

    #[test]
    fn blocked_versions_are_held_and_flagged_packages_get_fixed() {
        let package = |name: &str, to: &str, blocked: bool| Package {
            name: name.into(),
            from: None,
            to: to.into(),
            security: true,
            seen_at: 0,
            blocked: blocked.then(|| "xz".into()),
        };
        let mut pending = Pending {
            packages: vec![
                package("liblzma5", "5.6.1-1", true),
                package("openssl", "3.0.9-1", false),
                package("bash", "5.2.15-3", false),
            ],
            security_known: true,
            flagged: vec![Flag {
                name: "bash".into(),
                version: "5.2.15-2".into(),
                id: "bash".into(),
                about: "Bad".into(),
            }],
            ..Pending::default()
        };
        let names = |pending: &Pending, choice| {
            pending
                .chosen(choice)
                .iter()
                .map(|p| p.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&pending, Choice::everything()), ["openssl", "bash"]);
        let fix = Choice {
            fix: true,
            ..Choice::default()
        };
        assert_eq!(names(&pending, fix), ["bash"]);
        assert!(pending.fixable());
        let debian = Distro {
            manager: Manager::Apt,
            name: "Debian".into(),
            rolling: false,
        };
        let script = debian.apply_script(Some(&pending), Choice::everything());
        assert!(script.contains("Package: liblzma5\nPin: version 5.6.1-1\nPin-Priority: -1"));
        assert!(script.ends_with("install --only-upgrade openssl bash\n"));
        let fedora = Distro {
            manager: Manager::Dnf,
            name: "Fedora".into(),
            rolling: false,
        };
        assert!(
            fedora
                .apply_script(Some(&pending), fix)
                .contains("--exclude=liblzma5-5.6.1-1* bash")
        );
        pending.rolling = true;
        assert!(pending.chosen(Choice::everything()).is_empty());
        let arch = Distro {
            manager: Manager::Pacman,
            name: "Arch Linux".into(),
            rolling: true,
        };
        assert_eq!(arch.apply_script(Some(&pending), fix), "exit 0\n");
    }
}
