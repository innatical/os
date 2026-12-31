use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use serde::Serialize;

use super::{
    Kind, Placement, ServiceSpec, Source, Spec,
    disks::{self, Disk, Machine},
    room::{Room, cores_text, memory_text},
};
use crate::{cluster::Traits, services::policy::Policy, space::Level, visits::sha256};

#[derive(Clone, Debug, Default)]
pub struct World {
    pub servers: Vec<Server>,
    pub services: BTreeMap<u64, Vec<Installed>>,
    pub listed: BTreeSet<u64>,
    pub backups: BTreeMap<String, Vec<Held>>,
    pub placed: BTreeMap<String, BTreeSet<u64>>,
    /// The services whose tokens for the API are ready.
    pub api: BTreeSet<String>,
    pub retired: BTreeSet<String>,
    pub revisions: BTreeMap<String, String>,
    pub secrets: BTreeMap<String, BTreeSet<String>>,
    pub accounts: BTreeMap<String, BTreeSet<String>>,
    pub locked: bool,
    pub hurry: BTreeSet<String>,
    pub writers: BTreeMap<String, u64>,
    pub numbers: BTreeMap<String, Numbers>,
    pub rolling: BTreeMap<String, BTreeSet<u64>>,
    pub default_backups: Option<Policy>,
    pub stacks: bool,
    pub new_server: Option<Room>,
    pub disks: BTreeMap<String, Disk>,
    pub silent_providers: BTreeMap<String, String>,
    pub platforms: BTreeMap<String, BTreeSet<String>>,
    pub new_about: Option<Traits>,
}

impl World {
    pub fn suits(&self, service: &str, server: &Server) -> bool {
        server.suits(self.platforms.get(service))
    }

    /// Whether a server that's made for this service could run it.
    fn grows(&self, service: &str, on: &Placement) -> bool {
        let new = self.new_about.clone().unwrap_or_default();
        let placed = match on {
            Placement::Any => true,
            Placement::Labels(wanted) => new.matches(wanted),
            Placement::Primary | Placement::Servers(_) => false,
        };
        placed && made_for(&new, self.platforms.get(service))
    }
}

fn made_for(about: &Traits, processors: Option<&BTreeSet<String>>) -> bool {
    about
        .arch
        .as_ref()
        .zip(processors)
        .is_none_or(|(arch, processors)| processors.contains(arch))
}

pub(super) fn wrong_processor(made_for: &BTreeSet<String>) -> String {
    if made_for.is_empty() {
        return "Its images aren't made for the same processors, so no server can run them all.".into();
    }
    let made_for: Vec<&str> = made_for.iter().map(String::as_str).collect();
    format!(
        "Its image is made for {}, and no server it may run on has that processor.",
        made_for.join(" and ")
    )
}

fn nobody(service: &str, wanted: &ServiceSpec, world: &World) -> Option<String> {
    let mut allowed = world.servers.iter().filter(|s| wanted.allowed_on(s)).peekable();
    if let (Placement::Labels(_), None) = (&wanted.on, allowed.peek()) {
        return Some(format!("No server it may run on has {}.", wanted.on.describe()));
    }
    let made_for = world.platforms.get(service)?;
    allowed.peek()?;
    (!allowed.any(|s| world.suits(service, s))).then(|| wrong_processor(made_for))
}

fn full_disks(world: &World, asked: impl Fn(&Server) -> bool) -> Option<String> {
    let full = world.servers.iter().filter(|s| s.up && s.disk == Level::Full && asked(s));
    let names: Vec<&str> = full.map(|s| s.name.as_str()).collect();
    match names.as_slice() {
        [] => None,
        [one] => Some(format!("The disk of {one} is full, so nothing new goes there.")),
        many => Some(format!("The disks of {} are full, so nothing new goes there.", many.join(" and "))),
    }
}

fn in_zone(world: &World, hosts: &[u64], zone: Option<&String>) -> usize {
    let zones = world.servers.iter().filter(|s| hosts.contains(&s.id));
    zones.filter(|s| s.about.zone.as_ref() == zone).count()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Load {
    pub services: usize,
    pub used: Room,
}

pub type Loads = BTreeMap<u64, Load>;

fn held(world: &World, service: &str) -> Vec<(u64, usize)> {
    let numbers = world.numbers.get(service);
    let mut on: BTreeSet<u64> = holders(world, service).iter().map(|s| s.id).collect();
    on.extend(world.rolling.get(service).into_iter().flatten());
    on.into_iter().map(|id| (id, copies_on(numbers, id))).collect()
}

pub fn loads(spec: &Spec, world: &World) -> Loads {
    let mut loads: Loads = world
        .services
        .iter()
        .map(|(id, a)| (*id, Load { services: a.len(), used: Room::default() }))
        .collect();
    for (service, servers) in &world.rolling {
        for id in servers.iter().filter(|id| installed(world, **id, service).is_none()) {
            loads.entry(*id).or_default().services += 1;
        }
    }
    for (service, wanted) in &spec.services {
        count(&mut loads, wanted.room(), &held(world, service));
    }
    loads
}

fn count(loads: &mut Loads, needs: Room, on: &[(u64, usize)]) {
    if needs.is_nothing() {
        return;
    }
    for (id, copies) in on {
        let load = loads.entry(*id).or_default();
        load.used = load.used.plus(needs.times(*copies));
    }
}

pub fn free(server: &Server, loads: &Loads) -> Option<Room> {
    let used = loads.get(&server.id).map_or(Room::default(), |l| l.used);
    server.room.map(|room| room.minus(used))
}

fn fits(server: &Server, needs: Room, loads: &Loads) -> usize {
    match free(server, loads) {
        Some(free) => free.holds(needs),
        None => usize::MAX,
    }
}

fn no_room(needs: Room, asked: &[&Server], loads: &Loads) -> String {
    let most = asked.iter().filter_map(|s| free(s, loads)).fold(Room::default(), |most, free| Room {
        memory: most.memory.max(free.memory),
        millis: most.millis.max(free.millis),
        gpus: most.gpus.max(free.gpus),
    });
    if needs.gpus > most.gpus {
        let gpus = |n: u64| if n == 1 { "1 GPU".to_owned() } else { format!("{n} GPUs") };
        return match asked.iter().any(|s| s.room.is_some_and(|r| r.gpus > 0)) {
            true => format!(
                "It needs {}, and the most any server has free is {}.",
                gpus(needs.gpus),
                gpus(most.gpus)
            ),
            false => format!(
                "It needs {}, and none of its servers has one that Docker can use.",
                gpus(needs.gpus)
            ),
        };
    }
    if needs.memory > most.memory {
        return format!(
            "It needs {} of memory, and the most any server has free is {}.",
            memory_text(needs.memory),
            memory_text(most.memory)
        );
    }
    if needs.millis > most.millis {
        return format!(
            "It needs {}, and the most any server has free is {}.",
            cores_text(needs.millis),
            cores_text(most.millis)
        );
    }
    format!(
        "It needs {} of memory and {}, and no server has both free.",
        memory_text(needs.memory),
        cores_text(needs.millis)
    )
}

pub type Numbers = BTreeMap<u16, u64>;

pub fn copies_on(numbers: Option<&Numbers>, server: u64) -> usize {
    numbers_on(numbers, server).len().max(1)
}

fn copies_in(revision: Option<&str>) -> (&str, usize) {
    let revision = revision.unwrap_or_default();
    revision
        .rsplit_once("-x")
        .and_then(|(base, copies)| Some((base, copies.parse().ok()?)))
        .unwrap_or((revision, 1))
}

pub fn numbers_on(numbers: Option<&Numbers>, server: u64) -> Vec<u16> {
    numbers
        .into_iter()
        .flatten()
        .filter(|(_, on)| **on == server)
        .map(|(number, _)| *number)
        .collect()
}

pub fn revision_on(
    revision: Option<&String>,
    numbered: bool,
    numbers: Option<&Numbers>,
    server: u64,
) -> Option<String> {
    let revision = revision?;
    if !numbered || numbers.is_none() {
        return Some(match copies_on(numbers, server) {
            1 => revision.clone(),
            copies => format!("{revision}-x{copies}"),
        });
    }
    let mine: Vec<String> = numbers_on(numbers, server)
        .iter()
        .map(u16::to_string)
        .collect();
    Some(format!("{revision}-n{}", mine.join(".")))
}

#[derive(Clone, Debug)]
pub struct Server {
    pub id: u64,
    pub name: String,
    pub up: bool,
    pub offline_for: Duration,
    pub primary: bool,
    pub entry_only: bool,
    pub temporary: bool,
    pub draining: bool,
    pub witness: bool,
    pub room: Option<Room>,
    pub machine: Option<Machine>,
    pub machines: BTreeMap<String, Machine>,
    pub about: Traits,
    pub disk: Level,
}

impl Server {
    fn takes_more(&self) -> bool {
        self.up && self.disk < Level::Full
    }

    /// An image runs anywhere until its registry says which processors it's made for.
    pub fn suits(&self, processors: Option<&BTreeSet<String>>) -> bool {
        made_for(&self.about, processors)
    }

    pub fn machine_for(&self, provider: Option<&str>) -> Option<&Machine> {
        match provider {
            Some(provider) => self.machines.get(provider),
            None => self.machine.as_ref().filter(|m| disks::supported(&m.cloud)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Installed {
    pub name: String,
    pub version: Option<String>,
    pub settings: Option<BTreeMap<String, String>>,
    pub background: bool,
    pub revision: Option<String>,
    pub status: String,
    pub running: usize,
    pub database: Option<String>,
    pub on_disk: bool,
}

#[derive(Clone, Debug)]
pub struct Held {
    pub server: u64,
    pub id: String,
    pub created_at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    Install {
        service: String,
        on: u64,
        version: Option<String>,
    },
    Upgrade {
        service: String,
        on: u64,
        from: Option<String>,
        to: String,
    },
    Configure {
        service: String,
        on: u64,
        settings: BTreeMap<String, String>,
    },
    Move {
        service: String,
        from: u64,
        to: u64,
    },
    Restore {
        service: String,
        on: u64,
        lost: u64,
        backup: String,
    },
    Remove {
        service: String,
        on: u64,
    },
    Update {
        service: String,
        on: u64,
        revision: Option<String>,
    },
    Start {
        service: String,
        on: u64,
    },
    Reattach {
        service: String,
        on: u64,
        lost: u64,
    },
    Grow {
        service: String,
        on: u64,
        size: u64,
    },
}

impl Step {
    pub fn servers(&self) -> Vec<u64> {
        match self {
            Step::Move { from, to, .. } => vec![*from, *to],
            Step::Install { on, .. }
            | Step::Upgrade { on, .. }
            | Step::Configure { on, .. }
            | Step::Restore { on, .. }
            | Step::Remove { on, .. }
            | Step::Update { on, .. }
            | Step::Start { on, .. }
            | Step::Reattach { on, .. }
            | Step::Grow { on, .. } => vec![*on],
        }
    }

    pub fn service(&self) -> &str {
        match self {
            Step::Install { service, .. }
            | Step::Upgrade { service, .. }
            | Step::Configure { service, .. }
            | Step::Move { service, .. }
            | Step::Restore { service, .. }
            | Step::Remove { service, .. }
            | Step::Update { service, .. }
            | Step::Start { service, .. }
            | Step::Reattach { service, .. }
            | Step::Grow { service, .. } => service,
        }
    }

    pub fn describe(&self, world: &World) -> String {
        let name = |id: &u64| {
            world
                .servers
                .iter()
                .find(|s| s.id == *id)
                .map_or_else(|| id.to_string(), |s| s.name.clone())
        };
        match self {
            Step::Install { service, on, version } => match version {
                Some(version) => format!("Install {service} {version} on {}", name(on)),
                None => format!("Install {service} on {}", name(on)),
            },
            Step::Upgrade { service, on, from, to } => match from {
                Some(from) => format!("Change {service} on {} from {from} to {to}", name(on)),
                None => format!("Change {service} on {} to {to}", name(on)),
            },
            Step::Configure { service, on, settings } => {
                let keys: Vec<&str> = settings.keys().map(String::as_str).collect();
                format!(
                    "Change {service}'s settings on {} ({})",
                    name(on),
                    keys.join(", ")
                )
            }
            Step::Move { service, from, to } => {
                format!("Move {service} from {} to {}", name(from), name(to))
            }
            Step::Restore { service, on, lost, .. } => format!(
                "Restore {service} on {} from its latest backup, since {} is offline",
                name(on),
                name(lost)
            ),
            Step::Remove { service, on } => {
                format!("Remove {service} from {} (its data is kept)", name(on))
            }
            Step::Reattach { service, on, lost } => {
                match world.servers.iter().find(|s| s.id == *lost && !s.up) {
                    Some(lost) => format!(
                        "Move {service}'s disk to {} and start it there, since {} is offline",
                        name(on),
                        lost.name
                    ),
                    None => format!("Move {service}'s disk to {} and start it there", name(on)),
                }
            }
            Step::Grow { service, on, size } => {
                format!("Grow {service}'s disk on {} to {size} GB", name(on))
            }
            Step::Start { service, on } => format!("Start {service} on {}, which had stopped", name(on)),
            Step::Update { service, on, revision } => match revision {
                Some(revision)
                    if installed(world, *on, service).is_some_and(|a| {
                        let (had, wanted) = (copies_in(a.revision.as_deref()), copies_in(Some(revision)));
                        had.0 == wanted.0 && had.1 != wanted.1
                    }) =>
                {
                    match copies_in(Some(revision)).1 {
                        1 => format!("Run one copy of {service} on {}", name(on)),
                        copies => format!("Run {copies} copies of {service} on {}", name(on)),
                    }
                }
                Some(revision)
                    if installed(world, *on, service)
                        .and_then(|a| a.revision.as_deref())
                        .is_some_and(|have| {
                            have.split('-').next() == revision.split('-').next()
                        }) =>
                {
                    format!("Restart {service} on {} with its new secrets", name(on))
                }
                Some(revision) => format!(
                    "Update {service} on {} to {}",
                    name(on),
                    revision.get(..7).unwrap_or(revision)
                ),
                None => format!("Update how {service} is shown on {}", name(on)),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Note {
    pub service: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub notes: Vec<Note>,
    pub short: usize,
    pub numbers: BTreeMap<String, Numbers>,
    #[serde(skip)]
    pub tight: BTreeSet<(String, u64)>,
    /// The copies that make way on each server, and the service they make way for.
    #[serde(skip)]
    pub way: BTreeMap<String, BTreeMap<u64, (usize, String)>>,
}

pub fn plan(spec: &Spec, world: &World) -> Plan {
    let mut out = Plan::default();
    let mut load = loads(spec, world);
    let counted = spec.services.values().any(|s| s.room().memory > 0);
    let mut order: Vec<(&String, &ServiceSpec)> = spec.services.iter().collect();
    order.sort_by_key(|(_, wanted)| std::cmp::Reverse(wanted.priority));
    for (service, wanted) in order {
        let (needs, before) = (wanted.room(), held(world, service));
        for (id, copies) in &before {
            let load = load.entry(*id).or_default();
            load.used = load.used.minus(needs.times(*copies));
        }
        let after = plan_service(service, wanted, spec, world, &mut load, counted, &mut out);
        count(&mut load, needs, after.as_ref().unwrap_or(&before));
    }
    crowded(spec, world, &load, &mut out);
    for service in &world.retired {
        if spec.services.contains_key(service) {
            continue;
        }
        for server in holders(world, service) {
            if server.up {
                out.steps.push(Step::Remove {
                    service: service.clone(),
                    on: server.id,
                });
            }
        }
    }
    out
}

pub fn holders<'a>(world: &'a World, service: &str) -> Vec<&'a Server> {
    world
        .servers
        .iter()
        .filter(|server| {
            if world.listed.contains(&server.id) {
                world
                    .services
                    .get(&server.id)
                    .is_some_and(|services| services.iter().any(|a| a.name == service))
            } else {
                world
                    .placed
                    .get(service)
                    .is_some_and(|p| p.contains(&server.id))
            }
        })
        .collect()
}

pub fn nowhere(spec: &Spec, world: &World, plan: &Plan) -> Option<String> {
    spec.services
        .iter()
        .filter(|(service, wanted)| {
            wanted.running() > 0
                && holders(world, service).is_empty()
                && !plan.steps.iter().any(|step| step.service() == service.as_str())
        })
        .find_map(|(service, _)| {
            let note = plan.notes.iter().find(|note| note.service == *service)?;
            Some(format!("{service}: {}", note.text))
        })
}

impl World {
    pub fn expect_database_secrets(&mut self, spec: &Spec) {
        for (service, wanted) in spec.services.iter().filter(|(_, wanted)| wanted.database.is_some()) {
            self.secrets.entry(service.clone()).or_default().extend(wanted.secrets.iter().cloned());
            self.accounts.entry(service.clone()).or_default().extend(spec.logins(service).into_keys());
        }
    }
}

pub fn running(service: &str, wanted: &ServiceSpec, world: &World) -> usize {
    if !wanted.every {
        return wanted.running();
    }
    let holders: BTreeSet<u64> = holders(world, service).iter().map(|s| s.id).collect();
    let servers = world.servers.iter();
    let servers = servers.filter(|s| wanted.allowed_on(s) && world.suits(service, s));
    servers.filter(|s| s.up || holders.contains(&s.id)).count()
}

/// Once enough copies run elsewhere, a lost server's copy no longer counts, so it doesn't start again with its server.
/// A database's does, because it may have changes that have to be backed up first.
pub(super) fn forget_replaced(placed: &mut BTreeSet<u64>, service: &str, wanted: &ServiceSpec, world: &World) {
    if wanted.every || wanted.database.is_some() {
        return;
    }
    let up = |id: &u64| world.servers.iter().any(|s| s.id == *id && s.up);
    let here = placed.iter().filter(|id| up(id)).filter_map(|id| installed(world, *id, service));
    let running: usize = here.filter(|here| here.status == "running").map(|here| here.running).sum();
    if running >= wanted.running().max(1) {
        placed.retain(up);
    }
}

pub(super) fn installed<'a>(world: &'a World, server: u64, service: &str) -> Option<&'a Installed> {
    world.services.get(&server)?.iter().find(|a| a.name == service)
}

pub fn postgres_on<'a>(world: &'a World, server: u64, service: &str) -> Option<&'a str> {
    let label = installed(world, server, service)?.database.as_deref()?;
    label.starts_with("postgres:").then_some(label)
}

/// A standby can only be made again once the copy it follows runs the new version.
fn upgrades_later(service: &str, wanted: &ServiceSpec, world: &World, server: u64) -> bool {
    let Some(label) = wanted
        .database
        .as_ref()
        .filter(|db| db.engine == crate::databases::Engine::Postgres)
        .map(crate::databases::Database::label)
    else {
        return false;
    };
    let runs_another = |id: u64| postgres_on(world,id, service).is_some_and(|had| had != label);
    let writer = world.writers.get(service).copied();
    runs_another(server)
        && writer != Some(server)
        && match writer {
            Some(writer) => postgres_on(world,writer, service) != Some(label.as_str()),
            None => wanted.running() > 1,
        }
}

fn seconds(duration: Duration) -> String {
    match duration.as_secs() {
        0..=1 => "a moment".into(),
        n @ 2..=90 => format!("{n} seconds"),
        _ => minutes(duration),
    }
}

fn minutes(duration: Duration) -> String {
    let minutes = duration.as_secs().div_ceil(60).max(1);
    if minutes == 1 {
        "a minute".into()
    } else {
        format!("{minutes} minutes")
    }
}

fn crowded(spec: &Spec, world: &World, loads: &Loads, out: &mut Plan) {
    for server in world.servers.iter().filter(|s| s.up) {
        let (Some(room), Some(load)) = (server.room, loads.get(&server.id)) else {
            continue;
        };
        if load.used.memory <= room.memory {
            continue;
        }
        let biggest = spec
            .services
            .iter()
            .filter(|(service, _)| installed(world, server.id, service).is_some())
            .max_by_key(|(_, wanted)| wanted.room().memory);
        if let Some((service, _)) = biggest {
            out.notes.push(Note {
                service: service.clone(),
                text: format!(
                    "The services on {} need {} of memory together, and it has {} for them. They stay where they are.",
                    server.name,
                    memory_text(load.used.memory),
                    memory_text(room.memory)
                ),
            });
        }
    }
}

/// Finds a server where services that matter less can stop until one more copy fits, and keeps that room for it.
fn make_way(
    service: &str,
    wanted: &ServiceSpec,
    spec: &Spec,
    world: &World,
    asked: &[&Server],
    load: &mut Loads,
    out: &mut Plan,
) -> Option<u64> {
    let needs = wanted.room();
    if needs.is_nothing() {
        return None;
    }
    let mut weaker: Vec<(&String, &ServiceSpec)> = spec
        .services
        .iter()
        .filter(|(name, other)| {
            other.priority < wanted.priority
                && other.stateless()
                && !other.every
                && !other.room().is_nothing()
                && !world.rolling.contains_key(*name)
        })
        .collect();
    weaker.sort_by_key(|(_, other)| (other.priority, std::cmp::Reverse(other.room().memory)));
    let clear = |server: &Server| {
        let room = server.room?;
        let mut used = load.get(&server.id).map_or(Room::default(), |l| l.used);
        for (name, other) in &weaker {
            let gone = out.way.get(*name).and_then(|on| on.get(&server.id)).map_or(0, |(n, _)| *n);
            used = used.minus(other.room().times(gone));
        }
        let mut leave: Vec<(&String, &ServiceSpec, usize)> = Vec::new();
        for (name, other) in &weaker {
            if installed(world, server.id, name).is_none() {
                continue;
            }
            let gone = out.way.get(*name).and_then(|on| on.get(&server.id)).map_or(0, |(n, _)| *n);
            for _ in gone..copies_on(world.numbers.get(*name), server.id) {
                if room.minus(used).holds(needs) > 0 {
                    break;
                }
                used = used.minus(other.room());
                match leave.last_mut().filter(|(last, ..)| last == name) {
                    Some((.., copies)) => *copies += 1,
                    None => leave.push((name, other, 1)),
                }
            }
        }
        for at in (0..leave.len()).rev() {
            let (_, other, copies) = leave[at];
            let back = used.plus(other.room().times(copies));
            if room.minus(back).holds(needs) > 0 {
                used = back;
                leave.remove(at);
            }
        }
        (room.minus(used).holds(needs) > 0).then_some(leave)
    };
    let (server, leave) = asked
        .iter()
        .filter_map(|server| Some((server.id, clear(server)?)))
        .min_by_key(|(id, leave)| {
            let most = leave.iter().map(|(_, other, _)| other.priority).max();
            (most, leave.iter().map(|(.., copies)| copies).sum::<usize>(), *id)
        })?;
    let names: Vec<String> = leave.iter().map(|(name, ..)| (*name).clone()).collect();
    for (name, _, copies) in &leave {
        let on = out.way.entry((*name).clone()).or_default();
        on.entry(server).or_insert((0, service.to_owned())).0 += copies;
    }
    let load = load.entry(server).or_default();
    load.used = load.used.plus(needs);
    if !names.is_empty() {
        let name = asked.iter().find(|s| s.id == server).map_or("", |s| s.name.as_str());
        let text = format!("It waits for {} to make way on {name}.", names.join(" and "));
        if !out.notes.iter().any(|n| n.service == service && n.text == text) {
            out.notes.push(Note { service: service.to_owned(), text });
        }
    }
    Some(server)
}

fn plan_service(
    service: &str,
    wanted: &ServiceSpec,
    spec: &Spec,
    world: &World,
    load: &mut Loads,
    counted: bool,
    out: &mut Plan,
) -> Option<Vec<(u64, usize)>> {
    let note = |out: &mut Plan, text: String| {
        out.notes.push(Note {
            service: service.to_owned(),
            text,
        })
    };
    let missing: Vec<&str> = wanted
        .secrets
        .iter()
        .filter(|name| {
            !world
                .secrets
                .get(service)
                .is_some_and(|have| have.contains(*name))
        })
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        let (noun, names) = match missing.as_slice() {
            [one] => ("the secret", (*one).to_owned()),
            many => ("the secrets", many.join(", ")),
        };
        let text = if world.locked {
            format!("It needs {noun} {names}, but this server can't open the vault yet.")
        } else {
            match missing.iter().find_map(|name| name.split_once('/')) {
                Some((vault, _)) => format!(
                    "It needs {noun} {names}. Add {} to {vault} in the Secrets app. It has to be a deploy vault, since deploys can't open locked ones.",
                    if missing.len() == 1 { "it" } else { "them" }
                ),
                None => format!("It needs {noun} {names}. Add it to its secrets."),
            }
        };
        note(out, text);
        return None;
    }
    let unready: Vec<&str> = wanted
        .databases
        .iter()
        .filter(|(db, _)| {
            let password = world
                .secrets
                .get(*db)
                .is_some_and(|have| have.contains("PASSWORD"));
            let account = world
                .accounts
                .get(*db)
                .is_none_or(|have| have.contains(service));
            !(password && account)
        })
        .map(|(db, _)| db.as_str())
        .collect();
    if !unready.is_empty() {
        let text = if world.locked {
            format!(
                "It uses {}, but this server can't open the vault to read its password yet.",
                unready.join(" and ")
            )
        } else {
            format!("It waits for {} to be set up.", unready.join(" and "))
        };
        note(out, text);
        return None;
    }
    if wanted.api.is_some() && !world.api.contains(service) {
        note(out, "It waits for its token for the API, which needs the server vault to be open.".into());
        return None;
    }
    let on_disk = world.disks.values().find(|d| {
        d.service == service
            && d.filled
            && !wanted.disks.contains_key(&d.volume)
            && (wanted.database.is_some() || wanted.container().is_some_and(|c| c.volumes.contains_key(&d.volume)))
    });
    if let Some(disk) = on_disk {
        note(
            out,
            match wanted.database {
                Some(_) => "Its data is on a cloud disk, and the deploy file doesn't say so any more. Put disk back. To start with an empty one, take the database out, delete its disks and add it again.".into(),
                None => format!(
                    "Its volume {} is on a cloud disk, and the deploy file doesn't say so any more. Put disk back, or give the volume another name to start with an empty one.",
                    disk.volume
                ),
            },
        );
        return None;
    }
    let elsewhere = world.disks.values().find(|d| {
        d.service == service
            && wanted.disks.contains_key(&d.volume)
            && match wanted.provider.as_deref() {
                Some(provider) => d.cloud != provider,
                None => !disks::supported(&d.cloud),
            }
    });
    if let Some(disk) = elsewhere {
        note(
            out,
            match wanted.database {
                Some(_) => format!("Its disk is from {}, and a disk can't change providers. Put the provider back.", disk.cloud),
                None => format!(
                    "The disk of {} is from {}, and a disk can't change providers. Put the provider back, or give the volume another name to start with an empty one.",
                    disk.volume, disk.cloud
                ),
            },
        );
        return None;
    }
    if wanted.on == Placement::Primary && !world.servers.iter().any(|s| s.primary) {
        note(
            out,
            "It's set to run on the primary, but no server is the primary.".into(),
        );
        return None;
    }
    let eligible = |server: &Server| wanted.allowed_on(server) && world.suits(service, server);
    let needs = wanted.room();
    let is_database = wanted.database.is_some();
    if let Placement::Servers(names) = &wanted.on {
        for witness in world
            .servers
            .iter()
            .filter(|s| s.witness && names.iter().any(|n| *n == s.name || *n == s.id.to_string()))
        {
            note(
                out,
                format!("{} is a witness, so it doesn't run services.", witness.name),
            );
        }
        for missing in names.iter().filter(|n| {
            !world
                .servers
                .iter()
                .any(|s| s.name == **n || s.id.to_string() == **n)
        }) {
            note(
                out,
                format!("There's no server called {missing} in the cluster."),
            );
        }
    }
    let on_disks = !wanted.disks.is_empty();
    if on_disks && !is_database {
        return Some(plan_on_disk(service, wanted, spec, world, load, out));
    }
    let own_disk = |server: u64| {
        world
            .disks
            .values()
            .filter(|d| on_disks && d.service == service && wanted.disks.contains_key(&d.volume))
            .find(|d| d.server == Some(server))
    };
    let attaches = |server: &Server, disk: Option<&Disk>| {
        !on_disks || can_attach(server, disk.or_else(|| own_disk(server.id)), wanted, world)
    };
    let way = out.way.get(service).cloned().unwrap_or_default();
    let placed = world.placed.get(service);
    let mut holders = holders(world, service);
    let writer = world.writers.get(service).copied();
    holders.sort_by_key(|s| {
        (
            Some(s.id) != writer,
            !placed.is_some_and(|p| p.contains(&s.id)),
            is_database && !s.primary,
            s.temporary,
            s.id,
        )
    });
    // A standby takes over long before this, so its disk only moves when the server stays away.
    let heal_after = wanted.heal_after.map(|after| match on_disks && wanted.running() > 1 {
        true => after.max(disks::HEAL),
        false => after,
    });
    let hurry = world.hurry.contains(service) && (!on_disks || !holders.iter().any(|s| s.up));
    let healing =
        |server: &Server| !server.up && (hurry || heal_after.is_some_and(|after| server.offline_for >= after));

    let mut kept: Vec<&Server> = Vec::new();
    let mut misplaced: Vec<&Server> = Vec::new();
    let mut lost: Vec<&Server> = Vec::new();
    let mut without_disk: Vec<&Server> = Vec::new();
    let has_disks = on_disks
        && world.disks.values().any(|d| d.service == service && d.filled && wanted.disks.contains_key(&d.volume));
    for server in &holders {
        if on_disks {
            let disk = own_disk(server.id);
            let on_disk = installed(world, server.id, service).is_some_and(|here| here.on_disk);
            let left_behind = disk.is_none() && on_disk;
            let movable = disk.map_or(!on_disk, |d| d.filled);
            if server.up && left_behind && has_disks {
                without_disk.push(server);
            } else if healing(server) {
                lost.push(server);
            } else if server.up && !eligible(server) && movable {
                misplaced.push(server);
            } else {
                kept.push(server);
            }
        } else if !eligible(server) {
            if server.up {
                misplaced.push(server);
            }
        } else if healing(server) {
            lost.push(server);
        } else if way.contains_key(&server.id) && fits(server, needs, load) == 0 {
            misplaced.push(server);
        } else {
            kept.push(server);
        }
    }

    let open = |s: &&Server| s.takes_more() && eligible(s) && !holders.iter().any(|h| h.id == s.id);
    let available =
        kept.len() + world.servers.iter().filter(|s| open(s) && fits(s, needs, load) > 0).count();
    let stacked = world.numbers.get(service).is_some_and(|had| {
        had.values().collect::<BTreeSet<_>>().len() < had.len()
    });
    let stacks = wanted.stacked_before() || (wanted.stacks() && (world.stacks || stacked));
    let copies = match stacks {
        true => wanted.running().min(available.max(1)),
        false => running(service, wanted, world),
    };
    let first_step = out.steps.len();
    out.steps.extend(without_disk.iter().map(|server| Step::Remove {
        service: service.to_owned(),
        on: server.id,
    }));
    let mut taken: BTreeSet<u64> = holders.iter().map(|s| s.id).collect();
    let pick = |taken: &mut BTreeSet<u64>, load: &mut Loads, spread: &mut Vec<u64>, disk: Option<&Disk>| {
        let home = disk.and_then(|d| d.server);
        let chosen = world
            .servers
            .iter()
            .filter(|s| s.takes_more() && eligible(s) && !taken.contains(&s.id))
            .filter(|s| attaches(s, disk) && fits(s, needs, load) > 0)
            .min_by_key(|s| {
                let here = load.get(&s.id).copied().unwrap_or_default();
                let share = match s.room {
                    _ if needs.is_nothing() => 0,
                    Some(room) => here.used.plus(needs).share_of(room),
                    None => 1000,
                };
                (
                    (home != Some(s.id) && (disk.is_some() || own_disk(s.id).is_none()), s.disk),
                    is_database && !s.primary,
                    s.temporary,
                    in_zone(world, spread, s.about.zone.as_ref()),
                    share,
                    here.services,
                    sha256(&format!("{service}:{}", s.id)),
                )
            })?
            .id;
        taken.insert(chosen);
        spread.push(chosen);
        load.entry(chosen).or_default().services += 1;
        Some(chosen)
    };
    let asked_for = |taken: &BTreeSet<u64>, disk: Option<&Disk>| -> Vec<&Server> {
        let servers = world.servers.iter();
        servers
            .filter(|s| s.takes_more() && eligible(s) && !taken.contains(&s.id) && attaches(s, disk))
            .collect()
    };
    let asked = |taken: &BTreeSet<u64>| asked_for(taken, None);
    let full_for = |taken: &BTreeSet<u64>, load: &Loads, disk: Option<&Disk>| {
        let asked = asked_for(taken, disk);
        if asked.is_empty() {
            return full_disks(world, |s| eligible(s) && !taken.contains(&s.id) && attaches(s, disk));
        }
        (!needs.is_nothing()).then(|| no_room(needs, &asked, load))
    };
    let full = |taken: &BTreeSet<u64>, load: &Loads| full_for(taken, load, None);
    let no_place = |taken: &BTreeSet<u64>, load: &Loads, disk: &Disk| {
        full_for(taken, load, Some(disk)).unwrap_or_else(|| {
            format!("Its disk is in {}, and no other server there can take it right now.", disk.zone)
        })
    };
    let onto = |on: u64, disk: &Disk| match disk.server.filter(|from| *from != on) {
        Some(lost) => Step::Reattach {
            service: service.to_owned(),
            on,
            lost,
        },
        None => Step::Install {
            service: service.to_owned(),
            on,
            version: None,
        },
    };
    let grows = world.grows(service, &wanted.on);
    let per_new_server = world.new_server.map_or(usize::MAX, |room| room.holds(needs));

    while kept.len() > copies {
        let spread: Vec<u64> = kept.iter().map(|s| s.id).collect();
        let leaves = |(at, s): &(usize, &&Server)| {
            (
                !placed.is_some_and(|p| p.contains(&s.id)),
                is_database && !s.primary,
                s.temporary,
                in_zone(world, &spread, s.about.zone.as_ref()),
                *at,
            )
        };
        let extra = kept.iter().enumerate().filter(|(_, s)| s.up && Some(s.id) != writer);
        let Some((at, _)) = extra.max_by_key(leaves) else {
            break;
        };
        let extra = kept.remove(at);
        out.steps.push(Step::Remove {
            service: service.to_owned(),
            on: extra.id,
        });
    }
    let mut need = copies - kept.len().min(copies);
    let mut spread: Vec<u64> = kept.iter().map(|s| s.id).collect();

    let mut stuck: Vec<&Server> = Vec::new();
    for server in &misplaced {
        if need == 0 || wanted.every {
            out.steps.push(Step::Remove {
                service: service.to_owned(),
                on: server.id,
            });
            continue;
        }
        let disk = own_disk(server.id);
        match pick(&mut taken, load, &mut spread, disk) {
            Some(to) => {
                out.steps.push(Step::Move {
                    service: service.to_owned(),
                    from: server.id,
                    to,
                });
                need -= 1;
            }
            None if way.contains_key(&server.id) => {
                out.steps.push(Step::Remove {
                    service: service.to_owned(),
                    on: server.id,
                });
                note(out, format!("It makes way for {} on {}.", way[&server.id].1, server.name));
            }
            None => {
                stuck.push(server);
                if make_way(service, wanted, spec, world, &asked_for(&taken, disk), load, out).is_some() {
                    continue;
                }
                let text = match disk.map(|disk| no_place(&taken, load, disk)).or_else(|| full(&taken, load)) {
                    Some(full) => format!("It should move off {}. {full}", server.name),
                    None => format!(
                        "It should move off {}, but no suitable server is online.",
                        server.name
                    ),
                };
                note(out, text);
            }
        }
    }

    let standby = wanted.database.is_some() && copies > 1;
    let live = |out: &Plan| {
        let moved = |s: &Step| matches!(s, Step::Move { .. } | Step::Reattach { .. } | Step::Install { .. });
        kept.iter().any(|s| s.up) || !stuck.is_empty() || out.steps[first_step..].iter().any(moved)
    };
    let mut spares: Vec<(&String, &Disk)> = Vec::new();
    if on_disks {
        let mine = world.disks.iter().filter(|(_, d)| d.service == service && wanted.disks.contains_key(&d.volume));
        spares.extend(mine.filter(|(_, d)| {
            d.filled && !d.server.is_some_and(|on| holders.iter().any(|h| h.id == on) && !lost.iter().any(|l| l.id == on))
        }));
        let from = |on: Option<u64>| (on.is_none() || on != writer, !lost.iter().any(|l| Some(l.id) == on));
        spares.sort_by_key(|(name, d)| (from(d.server), *name));
    }
    // An older disk could take over while the newest data is only away for a moment.
    if on_disks && !live(out) && kept.iter().any(|s| writer.is_none_or(|writer| writer == s.id)) {
        need = 0;
    }
    if need > 0 && !live(out) && !spares.is_empty() {
        let newest = spares[0].1.server.is_some_and(|on| Some(on) == writer);
        let sure = if newest { 1 } else { spares.len() };
        if sure > need {
            note(
                out,
                format!(
                    "It has {sure} disks, and nothing says which one is the newest. Set copies = {sure} so it can compare them, or delete the ones it doesn't need."
                ),
            );
            need = 0;
        }
        let mut found = Vec::new();
        for (_, disk) in spares.iter().take(if need == 0 { 0 } else { sure }) {
            match pick(&mut taken, load, &mut spread, Some(disk)) {
                Some(on) => found.push(onto(on, disk)),
                None => {
                    if make_way(service, wanted, spec, world, &asked_for(&taken, Some(disk)), load, out).is_none() {
                        note(out, no_place(&taken, load, disk));
                        if world.grows(service, &wanted.on) && world.new_server.is_none_or(|room| room.holds(needs) > 0) {
                            out.short = out.short.max(1);
                        }
                    }
                    need = 0;
                    break;
                }
            }
        }
        if need > 0 {
            need -= found.len();
            spares.drain(..sure);
            out.steps.append(&mut found);
        }
    }
    if need > 0 && live(out) {
        for (_, disk) in &spares {
            if need == 0 {
                break;
            }
            if let Some(on) = pick(&mut taken, load, &mut spread, Some(disk)) {
                out.steps.push(onto(on, disk));
                need -= 1;
            }
        }
    }
    if on_disks && need > 0 && !live(out) && !holders.is_empty() {
        if let Some(server) = lost.first() {
            note(
                out,
                format!("{} is offline, and its data isn't on a cloud disk yet, so it waits for it to come back.", server.name),
            );
        }
        need = 0;
    }
    for server in &lost {
        if need == 0 || standby {
            break;
        }
        let holding = |least: usize| {
            let held = world.backups.get(service)?;
            held.iter()
                .filter(|b| {
                    world.servers.iter().any(|s| {
                        s.id == b.server
                            && s.up
                            && eligible(s)
                            && !taken.contains(&s.id)
                            && (least == 0 || s.takes_more())
                            && fits(s, needs, load) >= least
                    })
                })
                .max_by_key(|b| b.created_at)
        };
        let backup = holding(1);
        let too_full = backup.is_none() && holding(0).is_some();
        match backup {
            Some(backup) => {
                taken.insert(backup.server);
                spread.push(backup.server);
                load.entry(backup.server).or_default().services += 1;
                out.steps.push(Step::Restore {
                    service: service.to_owned(),
                    on: backup.server,
                    lost: server.id,
                    backup: backup.id.clone(),
                });
                need -= 1;
            }
            None if wanted.stateless() => {}
            None if too_full => {
                let held: BTreeSet<u64> = world.backups.get(service).into_iter().flatten().map(|b| b.server).collect();
                let mut with_backup = asked(&taken);
                with_backup.retain(|s| held.contains(&s.id));
                if make_way(service, wanted, spec, world, &with_backup, load, out).is_none() {
                    note(
                        out,
                        format!(
                            "{} is offline, and the servers with a backup of it don't have room for it.",
                            server.name
                        ),
                    );
                }
                need -= 1;
            }
            None => {
                note(
                    out,
                    format!(
                        "{} is offline, and no other suitable server has a backup of it to restore.",
                        server.name
                    ),
                );
                need -= 1;
            }
        }
    }

    for server in kept.iter().filter(|s| !s.up) {
        let text = match heal_after {
            Some(after) if own_disk(server.id).is_some() => format!(
                "{} is offline. {}If it's still offline in {}, its disk moves to another server with everything on it.",
                server.name,
                if standby { "The standby takes over writes as soon as that's safe. " } else { "" },
                minutes(after.saturating_sub(server.offline_for))
            ),
            Some(after) if standby => format!(
                "{} is offline. The standby takes over writes as soon as that's safe, and if {} is still offline in {}, a new standby is made.",
                server.name,
                server.name,
                seconds(after.saturating_sub(server.offline_for))
            ),
            Some(after) => format!(
                "{} is offline. If it's still offline in {}, it's restored on another server.",
                server.name,
                minutes(after.saturating_sub(server.offline_for))
            ),
            None => format!("{} is offline. It waits for it to come back.", server.name),
        };
        note(out, text);
    }

    let fresh = holders.is_empty() && !world.placed.contains_key(service);
    if let Some(default) = &world.default_backups
        && fresh
        && !on_disks
        && let Some(text) = at_risk(wanted, wanted.backups.as_ref().unwrap_or(default))
    {
        note(out, text);
    }

    for placed in 0..need {
        match pick(&mut taken, load, &mut spread, None) {
            Some(on) => out.steps.push(Step::Install {
                service: service.to_owned(),
                on,
                version: wanted.version.clone(),
            }),
            None => {
                if let Some(on) = make_way(service, wanted, spec, world, &asked(&taken), load, out) {
                    taken.insert(on);
                    continue;
                }
                let full = full(&taken, load);
                let helps = full.is_none() || per_new_server > 0;
                let provider = wanted.provider.as_deref();
                let nowhere = on_disks && !world.servers.iter().any(|s| eligible(s) && s.machine_for(provider).is_some());
                let no_disks = nowhere.then(|| no_disk_server(provider, world));
                note(
                    out,
                    full.or_else(|| nobody(service, wanted, world)).or(no_disks).unwrap_or_else(|| {
                        "There aren't enough suitable servers online for every copy.".into()
                    }),
                );
                if grows && helps && !wanted.every {
                    out.short = out.short.max(need - placed);
                }
                break;
            }
        }
    }

    if fresh && counted && needs.memory == 0 {
        note(
            out,
            "It doesn't say how much memory it needs, so it isn't counted when a server fills up. Set needs to change that.".into(),
        );
    }

    if stacks && !wanted.stacked_before() && grows && per_new_server > 0 {
        out.short = out.short.max(wanted.running().saturating_sub(available));
    }

    let mut hosts: Vec<(u64, bool)> = kept
        .iter()
        .filter(|s| {
            !out.steps[first_step..]
                .iter()
                .any(|step| matches!(step, Step::Remove { on, .. } if *on == s.id))
        })
        .map(|s| (s.id, s.up))
        .collect();
    for step in &out.steps[first_step..] {
        if let Step::Install { on, .. }
        | Step::Move { to: on, .. }
        | Step::Restore { on, .. }
        | Step::Reattach { on, .. } = step
        {
            hosts.push((*on, true));
        }
    }
    let numbers = (wanted.numbered || (stacks && wanted.running() > 1)).then(|| {
        let had = world.numbers.get(service);
        let hosts: Vec<Host> = hosts
            .iter()
            .map(|(id, up)| {
                let here = match holders.iter().any(|s| s.id == *id) {
                    true => copies_on(had, *id),
                    false => 0,
                };
                let server = world.servers.iter().find(|s| s.id == *id);
                let most = match (stacks, up) {
                    (false, _) => 1,
                    (true, false) => here,
                    (true, true) => {
                        let stays = if way.contains_key(id) { 0 } else { here };
                        let more = server.filter(|s| s.takes_more());
                        more.map_or(here, |s| fits(s, needs, load)).max(stays)
                    }
                };
                Host { id: *id, up: *up, most }
            })
            .collect();
        number(had, wanted.running(), &hosts)
    });
    let mut unplaced = match &numbers {
        Some(numbers) if stacks && !hosts.is_empty() => wanted.running() - numbers.len(),
        _ => 0,
    };
    if unplaced > 0 {
        let here: Loads = hosts
            .iter()
            .map(|(id, _)| {
                let mut load = load.get(id).copied().unwrap_or_default();
                load.used = load.used.plus(needs.times(copies_on(numbers.as_ref(), *id)));
                (*id, load)
            })
            .collect();
        let mut after = load.clone();
        after.extend(here);
        let asked = asked(&BTreeSet::new());
        while unplaced > 0
            && let Some(on) = make_way(service, wanted, spec, world, &asked, &mut after, out)
        {
            let load = load.entry(on).or_default();
            load.used = load.used.plus(needs);
            unplaced -= 1;
        }
        if unplaced > 0 {
            note(
                out,
                format!(
                    "{unplaced} of {} copies {} waiting for room. {}",
                    wanted.running(),
                    if unplaced == 1 { "is" } else { "are" },
                    no_room(needs, &asked, &after)
                ),
            );
        }
        if grows && per_new_server > 0 && unplaced > 0 {
            out.short = out.short.max(unplaced.div_ceil(per_new_server));
        }
    }
    let background = wanted.kind == Kind::Background;
    let base = world.revisions.get(service);
    for server in kept.iter().filter(|s| s.up) {
        let Some(current) = installed(world, server.id, service) else {
            continue;
        };
        let revision = revision_on(base, wanted.numbered, numbers.as_ref(), server.id);
        let stale = revision.is_some() && current.revision != revision;
        if stale && on_disks && !attaches(server, None) {
            let why = match wanted.provider.as_deref() {
                Some(provider) => no_disk_server(Some(provider), world),
                None => format!("{} can't attach cloud disks.", server.name),
            };
            note(out, format!("{why} Its data stays where it is."));
            continue;
        }
        if stale && !current.on_disk && own_disk(server.id).is_some_and(|d| d.filled) {
            note(out, two_copies(server));
            continue;
        }
        if stale && on_disks && !current.on_disk {
            // The copy on the disk would be from the old version, and the new one would start empty next to it.
            let runs = current.database.as_ref();
            if runs != wanted.database.as_ref().map(crate::databases::Database::label).as_ref() {
                match runs {
                    Some(_) => note(
                        out,
                        "Its data can't move to a disk while its version changes. Change the version first, and add disk after that.".into(),
                    ),
                    None => out.steps.push(Step::Start {
                        service: service.to_owned(),
                        on: server.id,
                    }),
                }
                continue;
            }
        }
        if stale && upgrades_later(service, wanted, world, server.id) {
            note(
                out,
                format!("The copy on {} is upgraded after the one that takes writes.", server.name),
            );
            continue;
        }
        if stale || current.background != background {
            if let Some((had, db)) = current.database.as_deref().zip(wanted.database.as_ref())
                && let Some(from) = had.strip_prefix("postgres:").filter(|from| *from != db.version)
                && world.writers.get(service).is_none_or(|writer| *writer == server.id)
            {
                note(
                    out,
                    format!(
                        "This upgrades Postgres {from} to {}. It's backed up first, and can't be used while its data is copied. You can't go back to {from} afterwards.",
                        db.version
                    ),
                );
            }
            out.steps.push(Step::Update {
                service: service.to_owned(),
                on: server.id,
                revision: revision.filter(|_| stale),
            });
        } else if matches!(current.status.as_str(), "stopped" | "not_created") {
            out.steps.push(Step::Start {
                service: service.to_owned(),
                on: server.id,
            });
        }
        if let Some(disk) = own_disk(server.id)
            && let Some(size) = wanted.disks.get(&disk.volume)
        {
            if *size > disk.fitted.min(disk.size) && !stale {
                out.steps.push(Step::Grow {
                    service: service.to_owned(),
                    on: server.id,
                    size: *size,
                });
            } else if *size < disk.size {
                note(
                    out,
                    format!("Its disk on {} has {} GB. Disks can grow but not shrink.", server.name, disk.size),
                );
            }
        }
    }

    if let Source::Store(_) = wanted.source {
        for server in kept.iter().filter(|s| s.up) {
            let Some(current) = installed(world, server.id, service) else {
                continue;
            };
            if let Some(version) = &wanted.version
                && current.version.as_ref() != Some(version)
            {
                out.steps.push(Step::Upgrade {
                    service: service.to_owned(),
                    on: server.id,
                    from: current.version.clone(),
                    to: version.clone(),
                });
            }
            let have = current.settings.clone().unwrap_or_default();
            let differs = wanted
                .settings
                .iter()
                .any(|(key, value)| have.get(key) != Some(value));
            if differs {
                let mut settings = have;
                settings.extend(wanted.settings.clone());
                out.steps.push(Step::Configure {
                    service: service.to_owned(),
                    on: server.id,
                    settings,
                });
            }
        }
    }
    if let Some(numbers) = numbers {
        let had = world.numbers.get(service);
        let sheds = |on: u64| {
            numbers_on(had, on)
                .iter()
                .any(|n| numbers.get(n) != Some(&on))
        };
        if wanted.numbered {
            out.steps[first_step..].sort_by_key(|step| match step {
                Step::Update { on, .. } | Step::Remove { on, .. } => !sheds(*on),
                _ => true,
            });
        } else {
            out.steps[first_step..].sort_by_key(|step| match step {
                Step::Remove { .. } => 2,
                Step::Update { on, .. } => {
                    let had = installed(world, *on, service)
                        .map_or(1, |a| copies_in(a.revision.as_deref()).1);
                    u8::from(copies_on(Some(&numbers), *on) < had)
                }
                _ => 0,
            });
        }
        out.numbers.insert(service.to_owned(), numbers);
    }
    let after: Vec<(u64, usize)> = hosts
        .iter()
        .map(|(id, _)| *id)
        .chain(stuck.iter().map(|s| s.id))
        .map(|id| (id, copies_on(out.numbers.get(service), id)))
        .collect();
    if wanted.surge && needs.memory > 0 {
        no_extra_copy(service, needs, world, load, &after, &out.steps[first_step..].to_vec(), out);
    }
    Some(after)
}

fn can_attach(server: &Server, disk: Option<&Disk>, wanted: &ServiceSpec, world: &World) -> bool {
    let Some(machine) = server.machine_for(wanted.provider.as_deref()) else {
        return false;
    };
    let used = world
        .disks
        .values()
        .filter(|d| d.server == Some(server.id) && d.cloud == machine.cloud && Some(*d) != disk)
        .count();
    disk.is_none_or(|d| d.cloud == machine.cloud && d.zone == machine.zone)
        && used + wanted.disks.len() <= machine.slots.unwrap_or_else(|| disks::slots(&machine.cloud))
}

fn two_copies(server: &Server) -> String {
    format!(
        "{} runs it without its disk, and the disk has data too, so nothing was changed. Delete the disk to keep what's running, or uninstall it there to go back to the disk.",
        server.name
    )
}

fn no_disk_server(provider: Option<&str>, world: &World) -> String {
    let Some(provider) = provider else {
        return "Cloud disks need a server on DigitalOcean, AWS, Google Cloud or Azure, and none it may run on is ready for one.".into();
    };
    match world.silent_providers.get(provider) {
        Some(problem) => format!("The disk provider {provider} can't be used right now. {problem}"),
        None if world.servers.iter().all(|s| s.machine_for(Some(provider)).is_none()) => {
            format!("The disk provider {provider} hasn't named a server that it can attach disks to yet.")
        }
        None => format!("The disk provider {provider} can't attach another disk to any server it may run on."),
    }
}

fn plan_on_disk(
    service: &str,
    wanted: &ServiceSpec,
    spec: &Spec,
    world: &World,
    load: &mut Loads,
    out: &mut Plan,
) -> Vec<(u64, usize)> {
    let note = |out: &mut Plan, text: String| {
        out.notes.push(Note {
            service: service.to_owned(),
            text,
        });
    };
    let service_name = || service.to_owned();
    let needs = wanted.room();
    let mine: Vec<&Disk> = world
        .disks
        .values()
        .filter(|d| d.service == service && wanted.disks.contains_key(&d.volume))
        .collect();
    let holders = holders(world, service);
    let home = mine
        .iter()
        .find_map(|d| d.server)
        .or_else(|| holders.first().map(|s| s.id));
    for server in holders.iter().filter(|s| s.up && Some(s.id) != home) {
        out.steps.push(Step::Remove {
            service: service_name(),
            on: server.id,
        });
    }
    let disk = mine.first().copied();
    let eligible = |s: &Server| wanted.on.allows(s) && world.suits(service, s);
    let mut place = |out: &mut Plan| -> Option<u64> {
        let near: Vec<&Server> = world
            .servers
            .iter()
            .filter(|s| s.takes_more() && eligible(s) && !holders.iter().any(|h| h.id == s.id))
            .filter(|s| can_attach(s, disk, wanted, world))
            .collect();
        let chosen = near.iter().filter(|s| fits(s, needs, load) > 0).min_by_key(|s| {
            let here = load.get(&s.id).copied().unwrap_or_default();
            let share = match s.room {
                Some(room) if !needs.is_nothing() => here.used.plus(needs).share_of(room),
                _ => 0,
            };
            (s.disk, s.temporary, share, here.services, s.id)
        });
        if let Some(chosen) = chosen {
            load.entry(chosen.id).or_default().services += 1;
            return Some(chosen.id);
        }
        if make_way(service, wanted, spec, world, &near, load, out).is_some() {
            return None;
        }
        let blocked = full_disks(world, |s| {
            eligible(s) && !holders.iter().any(|h| h.id == s.id) && can_attach(s, disk, wanted, world)
        });
        let text = match (disk, near.is_empty()) {
            (_, false) => no_room(needs, &near, load),
            (Some(disk), true) => blocked.unwrap_or_else(|| {
                format!("Its disk is in {}, and no other server there can take it right now.", disk.zone)
            }),
            (None, true) => blocked
                .or_else(|| nobody(service, wanted, world))
                .unwrap_or_else(|| no_disk_server(wanted.provider.as_deref(), world)),
        };
        note(out, text);
        None
    };
    let Some(home) = home else {
        return match place(out) {
            Some(on) => {
                out.steps.push(Step::Install {
                    service: service_name(),
                    on,
                    version: None,
                });
                vec![(on, 1)]
            }
            None => Vec::new(),
        };
    };
    let server = world.servers.iter().find(|s| s.id == home);
    let up = server.filter(|s| s.up);
    let plain = disk.is_none() && installed(world, home, service).is_some_and(|here| !here.on_disk);
    if let Some(server) = up.filter(|s| eligible(s) || (disk.is_none() && !plain)) {
        if disk.is_none() && !can_attach(server, None, wanted, world) {
            let why = match wanted.provider.as_deref() {
                Some(provider) => no_disk_server(Some(provider), world),
                None => format!("{} can't attach cloud disks.", server.name),
            };
            note(out, format!("{why} Its volumes stay where they are."));
            return vec![(home, 1)];
        }
        let Some(current) = installed(world, home, service) else {
            out.steps.push(Step::Install {
                service: service_name(),
                on: home,
                version: None,
            });
            return vec![(home, 1)];
        };
        let revision = world.revisions.get(service).cloned();
        let stale = revision.is_some() && current.revision != revision;
        if stale && !current.on_disk && mine.iter().any(|d| d.filled) {
            note(out, two_copies(server));
            return vec![(home, 1)];
        }
        let grown = mine
            .iter()
            .filter_map(|d| Some((*wanted.disks.get(&d.volume)?, d.fitted.min(d.size))))
            .filter(|(size, had)| size > had)
            .map(|(size, _)| size)
            .max();
        if stale || current.background != (wanted.kind == Kind::Background) {
            out.steps.push(Step::Update {
                service: service_name(),
                on: home,
                revision: revision.filter(|_| stale),
            });
        } else if matches!(current.status.as_str(), "stopped" | "not_created") {
            out.steps.push(Step::Start {
                service: service_name(),
                on: home,
            });
        }
        if let Some(size) = grown.filter(|_| !stale) {
            out.steps.push(Step::Grow {
                service: service_name(),
                on: home,
                size,
            });
        }
        for disk in &mine {
            if wanted.disks.get(&disk.volume).is_some_and(|size| *size < disk.size) {
                note(
                    out,
                    format!("The disk of {} has {} GB. Disks can grow but not shrink.", disk.volume, disk.size),
                );
            }
        }
        return vec![(home, 1)];
    }
    if up.is_some() {
        return match place(out) {
            Some(to) => {
                out.steps.push(Step::Move {
                    service: service_name(),
                    from: home,
                    to,
                });
                vec![(to, 1)]
            }
            None => vec![(home, 1)],
        };
    }
    if disk.is_none() {
        let name = server.map_or("Its server", |s| s.name.as_str());
        note(
            out,
            format!("{name} is offline, and its volumes aren't on a cloud disk yet, so it waits for it to come back."),
        );
        return vec![(home, 1)];
    }
    let lost = server.is_none_or(|s| {
        world.hurry.contains(service) || wanted.heal_after.is_some_and(|after| s.offline_for >= after)
    });
    if lost {
        return match place(out) {
            Some(on) => {
                out.steps.push(Step::Reattach {
                    service: service_name(),
                    on,
                    lost: home,
                });
                vec![(on, 1)]
            }
            None => Vec::new(),
        };
    }
    if let Some(server) = server {
        note(
            out,
            match wanted.heal_after {
                Some(after) => format!(
                    "{} is offline. If it's still offline in {}, its disk moves to another server with everything on it.",
                    server.name,
                    minutes(after.saturating_sub(server.offline_for))
                ),
                None => format!("{} is offline. It waits for it to come back.", server.name),
            },
        );
    }
    vec![(home, 1)]
}

fn no_extra_copy(
    service: &str,
    needs: Room,
    world: &World,
    load: &Loads,
    after: &[(u64, usize)],
    steps: &[Step],
    out: &mut Plan,
) {
    for step in steps {
        let Step::Update { on, revision: Some(_), .. } = step else {
            continue;
        };
        let Some(server) = world.servers.iter().find(|s| s.id == *on) else {
            continue;
        };
        let copies = after.iter().find(|(id, _)| id == on).map_or(1, |(_, copies)| *copies);
        let elsewhere = after.iter().any(|(id, _)| {
            id != on
                && world.servers.iter().any(|s| s.id == *id && s.up)
                && installed(world, *id, service).is_some_and(|a| a.status == "running")
        });
        let wanted = copies + copies.div_ceil(4);
        let memory = Room { memory: needs.memory, ..Room::default() };
        if elsewhere && fits(server, memory, load) < wanted {
            out.tight.insert((service.to_owned(), *on));
            out.notes.push(Note {
                service: service.to_owned(),
                text: format!(
                    "{} doesn't have room for an extra copy during the update, so the old one stops first.",
                    server.name
                ),
            });
        }
    }
}

fn at_risk(wanted: &ServiceSpec, backups: &Policy) -> Option<String> {
    let Source::Container(container) = &wanted.source else {
        return None;
    };
    if container.volumes.is_empty() {
        return None;
    }
    if !backups.enabled {
        return Some("Its volumes aren't backed up, so losing its server loses what's in them.".into());
    }
    let days = backups.log_days(0);
    if backups.every_hours < 24 && days == 1 {
        return None;
    }
    let span = match days {
        1 => "day".to_owned(),
        days => format!("{days} days"),
    };
    Some(format!(
        "Its volumes are on one server and backed up every {span}, so losing that server can lose the changes since the last backup. Set backups = {{ every = \"1h\" }} to lose less."
    ))
}

struct Host {
    id: u64,
    up: bool,
    most: usize,
}

fn number(had: Option<&Numbers>, copies: usize, hosts: &[Host]) -> Numbers {
    let mut counts: BTreeMap<u64, usize> = hosts.iter().map(|host| (host.id, 0)).collect();
    let mut numbers = Numbers::new();
    for (number, on) in had.into_iter().flatten() {
        let host = hosts.iter().find(|host| host.id == *on);
        if usize::from(*number) < copies && host.is_some_and(|host| counts[on] < host.most) {
            numbers.insert(*number, *on);
            *counts.entry(*on).or_default() += 1;
        }
    }
    for missing in (0..copies).filter_map(|n| u16::try_from(n).ok()) {
        if numbers.contains_key(&missing) {
            continue;
        }
        let Some(host) = hosts
            .iter()
            .filter(|host| counts[&host.id] < host.most)
            .min_by_key(|host| (!host.up, counts[&host.id], host.id))
        else {
            break;
        };
        numbers.insert(missing, host.id);
        *counts.entry(host.id).or_default() += 1;
    }
    let up = || hosts.iter().filter(|host| host.up);
    while let Some(most) = up().max_by_key(|h| (counts[&h.id], std::cmp::Reverse(h.id))) {
        let spare = up().filter(|h| counts[&h.id] < h.most);
        let Some(least) = spare.min_by_key(|h| (counts[&h.id], h.id)) else {
            break;
        };
        if counts[&most.id] <= counts[&least.id] + 1 {
            break;
        }
        let Some(moved) = numbers.iter().rev().find(|(_, on)| **on == most.id).map(|(n, _)| *n) else {
            break;
        };
        numbers.insert(moved, least.id);
        *counts.entry(most.id).or_default() -= 1;
        *counts.entry(least.id).or_default() += 1;
    }
    numbers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::parse_toml;

    fn server(id: u64, name: &str) -> Server {
        Server {
            id,
            name: name.into(),
            up: true,
            offline_for: Duration::ZERO,
            primary: false,
            entry_only: false,
            temporary: false,
            draining: false,
            witness: false,
            room: None,
            machine: None,
            machines: BTreeMap::new(),
            about: Traits::default(),
            disk: Level::Fine,
        }
    }

    fn service(name: &str, version: &str) -> Installed {
        Installed {
            name: name.into(),
            version: Some(version.into()),
            settings: Some(BTreeMap::new()),
            background: false,
            revision: None,
            status: "running".into(),
            running: 1,
            database: None,
            on_disk: false,
        }
    }

    fn world() -> World {
        let mut beast = server(3, "beast");
        beast.primary = true;
        World {
            servers: vec![server(1, "tower"), server(2, "nas"), beast],
            listed: BTreeSet::from([1, 2, 3]),
            stacks: true,
            ..World::default()
        }
    }

    fn settled(world: &mut World, out: &Plan, spec: &Spec, name: &str) {
        let numbers = &out.numbers[name];
        world.numbers.insert(name.into(), numbers.clone());
        let hosts: BTreeSet<u64> = numbers.values().copied().collect();
        for id in world.listed.clone() {
            let mut here: Vec<Installed> = world.services.remove(&id).unwrap_or_default();
            here.retain(|a| a.name != name);
            if hosts.contains(&id) {
                let numbered = spec.services[name].numbered;
                here.push(Installed {
                    revision: revision_on(world.revisions.get(name), numbered, Some(numbers), id),
                    ..service(name, "")
                });
            }
            world.services.insert(id, here);
        }
        world.placed.insert(name.into(), hosts);
    }

    fn spread(out: &Plan, name: &str) -> Vec<usize> {
        let numbers = &out.numbers[name];
        let hosts: BTreeSet<u64> = numbers.values().copied().collect();
        hosts
            .iter()
            .map(|id| numbers_on(Some(numbers), *id).len())
            .collect()
    }

    #[test]
    fn copies_share_servers_and_follow_them() {
        let read = |copies: u8| {
            parse_toml(&format!(
                "[services.web]\nimage = \"web\"\nport = 80\ncopies = {copies}"
            ))
            .unwrap()
        };
        let spec = read(5);
        let mut world = world();
        world.revisions.insert("web".into(), "r1".into());
        let out = plan(&spec, &world);
        assert_eq!(out.steps.len(), 3);
        assert_eq!(spread(&out, "web"), [2, 2, 1]);
        assert_eq!(out.short, 2);
        assert!(out.notes.is_empty(), "{:?}", out.notes);
        settled(&mut world, &out, &spec, "web");
        assert!(plan(&spec, &world).steps.is_empty());

        let mut without = world.clone();
        without.listed.remove(&1);
        without.services.remove(&1);
        without.servers[0].up = false;
        assert!(plan(&spec, &without).steps.is_empty());
        without.servers[0].offline_for = Duration::from_secs(600);
        let out = plan(&spec, &without);
        assert_eq!(out.numbers["web"].len(), 5);
        assert_eq!(numbers_on(out.numbers.get("web"), 1), Vec::<u16>::new());
        assert!(out.steps.iter().all(|s| matches!(s, Step::Update { .. })), "{:?}", out.steps);
        settled(&mut without, &out, &spec, "web");

        without.servers[0].up = true;
        without.servers[0].offline_for = Duration::ZERO;
        without.listed.insert(1);
        let out = plan(&spec, &without);
        assert_eq!(spread(&out, "web").iter().sum::<usize>(), 5);
        assert!(matches!(out.steps[0], Step::Install { on: 1, .. }), "{:?}", out.steps);
        assert!(
            matches!(out.steps.last(), Some(Step::Update { revision: Some(r), .. }) if !r.ends_with("-x3")),
            "{:?}",
            out.steps
        );

        let out = plan(&read(2), &world);
        assert_eq!(spread(&out, "web"), [1, 1]);
        assert!(matches!(out.steps.last(), Some(Step::Remove { .. })), "{:?}", out.steps);
        let out = plan(&read(3), &world);
        assert_eq!(out.steps.len(), 2, "{:?}", out.steps);
        assert!(out.steps[0].describe(&world).starts_with("Run one copy of web on "));
        world.revisions.insert("web".into(), "r2".into());
        let steps = plan(&read(5), &world).steps;
        assert!(
            steps.iter().all(|s| s.describe(&world).starts_with("Update web on")),
            "{steps:?}"
        );
    }

    #[test]
    fn full_disks_take_nothing_new_and_low_ones_come_last() {
        let read = |copies: usize| {
            parse_toml(&format!("[services.web]\nimage = \"a\"\nbackground = true\ncopies = {copies}")).unwrap()
        };
        let on = |out: &Plan| -> BTreeSet<u64> {
            let steps = out.steps.iter().filter_map(|step| match step {
                Step::Install { on, .. } => Some(*on),
                _ => None,
            });
            steps.collect()
        };
        let mut world = world();
        world.servers[0].disk = Level::Nearly;
        world.servers[1].disk = Level::Full;
        assert_eq!(on(&plan(&read(1), &world)), [3].into());
        let out = plan(&read(2), &world);
        assert_eq!(on(&out), [1, 3].into());
        assert!(out.notes.iter().all(|n| !n.text.contains("disk")), "{:?}", out.notes);

        for server in &mut world.servers {
            server.disk = Level::Full;
        }
        let out = plan(&read(1), &world);
        assert!(out.steps.is_empty(), "{:?}", out.steps);
        assert!(out.notes[0].text.contains("are full, so nothing new goes there"), "{:?}", out.notes);

        world.services.insert(1, vec![Installed { background: true, ..service("web", "") }]);
        world.placed.insert("web".into(), [1].into());
        world.listed.insert(1);
        let steps = plan(&read(1), &world).steps;
        assert!(!steps.iter().any(|s| matches!(s, Step::Remove { .. } | Step::Move { .. })), "{steps:?}");
    }

    #[test]
    fn a_replaced_copy_doesnt_count_when_its_server_comes_back() {
        let left = |source: &str, world: &World| {
            let spec = parse_toml(source).unwrap();
            let (name, wanted) = spec.services.first_key_value().unwrap();
            let mut placed = BTreeSet::from([1, 2]);
            forget_replaced(&mut placed, name, wanted, world);
            placed
        };
        let one = "[services.web]\nimage = \"a\"";
        let mut world = world();
        world.listed.remove(&1);
        world.servers[0].up = false;
        world.services.insert(2, vec![Installed { status: "starting".into(), ..service("web", "") }]);
        assert_eq!(left(one, &world), [1, 2].into(), "the new copy doesn't run yet");
        world.services.insert(2, vec![service("web", ""), service("main", "")]);
        assert_eq!(left(one, &world), [2].into());
        assert_eq!(left("[services.web]\nimage = \"a\"\ncopies = 2", &world), [1, 2].into());
        assert_eq!(left("[databases.main]\nengine = \"postgres\"\nversion = \"18\"", &world), [1, 2].into());
        world.servers[0].up = true;
        assert_eq!(left(one, &world), [1, 2].into());
    }

    #[test]
    fn a_service_can_run_on_every_server() {
        let source = "[services.agent]\nimage = \"a\"\nbackground = true\ncopies = \"every\"\nneeds = { memory = \"1g\" }";
        let spec = parse_toml(source).unwrap();
        assert!(crate::deploy::reading::needs(&spec).contains("every-server"));
        let mut world = world();
        world.servers[0].entry_only = true;
        world.servers[1].draining = true;
        world.servers.push(Server { witness: true, ..server(4, "arbiter") });
        world.servers.push(Server { up: false, ..server(5, "away") });
        let installs = |out: &Plan| -> BTreeSet<u64> {
            let on = |step: &Step| match step {
                Step::Install { on, .. } => Some(*on),
                _ => None,
            };
            out.steps.iter().filter_map(on).collect()
        };
        let out = plan(&spec, &world);
        assert_eq!(installs(&out), BTreeSet::from([1, 2, 3]), "{:?}", out.steps);
        assert_eq!((out.short, out.notes.len()), (0, 0), "{:?}", out.notes);

        for id in [1, 2, 3] {
            world.services.insert(id, vec![Installed { background: true, ..service("agent", "") }]);
        }
        world.placed.insert("agent".into(), BTreeSet::from([1, 2, 3]));
        assert!(plan(&spec, &world).steps.is_empty());
        world.servers.push(Server { room: Some(Room { memory: 1, millis: 1000, gpus: 0 }), ..server(6, "tiny") });
        world.servers[4].up = true;
        world.listed.extend([5, 6]);
        let out = plan(&spec, &world);
        assert_eq!((installs(&out), out.short), (BTreeSet::from([5]), 0));
        assert_eq!(out.notes.len(), 1, "{:?}", out.notes);

        world.servers[2].witness = true;
        world.servers[0].up = false;
        world.servers[0].offline_for = Duration::from_secs(3600);
        let steps = plan(&spec, &world).steps;
        assert!(matches!(steps[0], Step::Remove { on: 3, .. }), "{steps:?}");
        assert!(!steps.iter().any(|s| matches!(s, Step::Move { .. } | Step::Restore { .. })));

        for (extra, says) in [
            ("copies = \"all\"", "\"every\""),
            ("copies = \"every\"\nnumbered = true", "fixed count"),
            ("copies = \"every\"\non = \"primary\"", "on the primary"),
            ("copies = \"every\"\nheal_after = \"5m\"", "heal_after"),
        ] {
            let source = format!("[services.agent]\nimage = \"a\"\nbackground = true\n{extra}");
            let problems = parse_toml(&source).unwrap_err();
            assert!(problems.iter().any(|p| p.message.contains(says)), "{extra}: {problems:?}");
        }
    }

    #[test]
    fn copies_only_share_servers_that_all_know_how() {
        let spec =
            parse_toml("[services.web]\nimage = \"web\"\nport = 80\ncopies = 5").unwrap();
        let mut world = World {
            stacks: false,
            ..world()
        };
        let out = plan(&spec, &world);
        assert!(out.numbers.is_empty());
        assert_eq!(out.short, 2);
        assert!(out.notes[0].text.contains("aren't enough suitable servers"));

        world.stacks = true;
        let out = plan(&spec, &world);
        settled(&mut world, &out, &spec, "web");
        world.stacks = false;
        assert!(plan(&spec, &world).steps.is_empty());

        let volumes = "[services.web]\nimage = \"web\"\ncopies = 5\nvolumes = { data = \"/data\" }";
        let out = plan(&parse_toml(volumes).unwrap(), &World { stacks: true, ..world.clone() });
        assert!(!out.numbers.contains_key("web"));
    }

    fn with_room(gigs: [u64; 3]) -> World {
        let mut world = world();
        for (server, gigs) in world.servers.iter_mut().zip(gigs) {
            server.room = Some(Room {
                memory: gigs << 30,
                millis: 4000,
                gpus: 0,
            });
        }
        world
    }

    fn installs(out: &Plan) -> Vec<(&str, u64)> {
        out.steps
            .iter()
            .filter_map(|s| match s {
                Step::Install { service, on, .. } => Some((service.as_str(), *on)),
                _ => None,
            })
            .collect()
    }

    fn needing(name: &str, extra: &str) -> String {
        format!("[services.{name}]\nimage = \"{name}\"\nport = 80\n{extra}\n")
    }

    #[test]
    fn places_services_where_the_most_is_left_and_never_over() {
        let big = needing("a", "needs = { memory = \"3g\" }");
        let small = needing("b", "memory = \"1g\"");
        let spec = parse_toml(&format!("{big}{small}")).unwrap();
        let out = plan(&spec, &with_room([4, 8, 2]));
        assert_eq!(installs(&out), [("a", 2), ("b", 1)]);

        let two = needing("c", "needs = { memory = \"3g\" }\ncopies = 3");
        let out = plan(&parse_toml(&two).unwrap(), &with_room([4, 8, 2]));
        assert_eq!(out.numbers["c"].values().filter(|on| **on == 2).count(), 2);
        assert_eq!(installs(&out), [("c", 2), ("c", 1)]);
        assert!(out.notes.is_empty(), "{:?}", out.notes);
        assert_eq!(out.short, 1);

        let cores = needing("d", "needs = { cpus = 3 }\ncopies = 4");
        let out = plan(&parse_toml(&cores).unwrap(), &with_room([4, 8, 2]));
        assert_eq!(out.numbers["d"].len(), 3);
        assert!(out.notes[0].text.starts_with("1 of 4 copies is waiting for room. It needs 3 cores"));
    }

    fn like(arch: &str, zone: &str, labels: &[(&str, &str)]) -> Traits {
        Traits {
            arch: Some(arch.into()),
            zone: Some(zone.into()),
            labels: labels.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
        }
    }

    fn zoned() -> World {
        let mut world = world();
        world.servers[0].about = like("amd64", "a", &[("ssd", "true")]);
        world.servers[1].about = like("arm64", "a", &[("ssd", "true")]);
        world.servers[2].about = like("arm64", "b", &[]);
        world
    }

    #[test]
    fn plans_a_thousand_copies_on_fifty_servers() {
        let mut source = needing("big", "copies = 500\nneeds = { memory = \"64m\" }");
        for n in 0..50 {
            source += &needing(&format!("s{n}"), "copies = 10\nneeds = { memory = \"64m\" }");
        }
        let spec = parse_toml(&source).unwrap();
        let mut world = World { stacks: true, listed: (1..=50).collect(), ..World::default() };
        world.servers = (1..=50).map(|id| server(id, &format!("s{id}"))).collect();
        for (at, server) in world.servers.iter_mut().enumerate() {
            server.room = Some(Room { memory: 4 << 30, millis: 4000, gpus: 0 });
            server.about = like("amd64", ["a", "b", "c"][at % 3], &[]);
        }
        let started = std::time::Instant::now();
        let out = plan(&spec, &world);
        assert!(out.notes.is_empty(), "{:?}", out.notes);
        assert_eq!(out.numbers.values().map(BTreeMap::len).sum::<usize>(), 1000);
        let on_one = |id: u64| out.numbers.values().map(|n| numbers_on(Some(n), id).len()).sum::<usize>();
        assert!((1..=50).all(|id| (15..=25).contains(&on_one(id))), "{:?}", (1..=50).map(on_one).collect::<Vec<_>>());
        for name in spec.services.keys() {
            settled(&mut world, &out, &spec, name);
        }
        assert!(plan(&spec, &world).steps.is_empty());
        assert!(started.elapsed() < Duration::from_secs(5), "it took {:?}", started.elapsed());
        let state = serde_json::to_vec(&out.numbers).unwrap().len();
        assert!(state < 64 * 1024, "{state} bytes");
    }

    #[test]
    fn runs_where_the_labels_match() {
        let on = |on: &str| {
            let spec = parse_toml(&needing("api", &format!("on = {on}"))).unwrap();
            plan(&spec, &zoned())
        };
        assert_eq!(installs(&on("{ arch = \"aarch64\", ssd = true }")), [("api", 2)]);
        assert_eq!(installs(&on("{ zone = [\"b\", \"c\"] }")), [("api", 3)]);
        let out = on("{ zone = \"c\" }");
        assert!(out.steps.is_empty());
        assert_eq!(out.notes[0].text, "No server it may run on has zone = c.");
        assert_eq!(out.short, 0);

        let spec = parse_toml(&needing("agent", "copies = \"every\"\non = { ssd = true }")).unwrap();
        let mut world = zoned();
        world.servers[0].entry_only = true;
        assert_eq!(installs(&plan(&spec, &world)).len(), 2);
    }

    #[test]
    fn moves_when_its_server_loses_the_label() {
        let spec = parse_toml(&needing("api", "on = { ssd = true }")).unwrap();
        let mut world = zoned();
        world.servers[1].up = false;
        world.services.insert(1, vec![service("api", "")]);
        assert!(!plan(&spec, &world).steps.iter().any(|s| matches!(s, Step::Move { .. })));
        world.servers[1].up = true;
        world.servers[0].about.labels.clear();
        let out = plan(&spec, &world);
        assert!(matches!(out.steps[..], [Step::Move { from: 1, to: 2, .. }]), "{:?}", out.steps);
    }

    #[test]
    fn copies_spread_over_zones_and_leave_the_fullest_one_first() {
        let spec = |copies: u8| {
            parse_toml(&format!(
                "[services.api]\nimage = \"api\"\ncopies = {copies}\nvolumes = {{ data = \"/data\" }}"
            ))
            .unwrap()
        };
        let mut world = zoned();
        let on: BTreeSet<u64> = installs(&plan(&spec(2), &world)).iter().map(|(_, on)| *on).collect();
        assert!(on.contains(&3), "{on:?}");
        for id in 1..=3 {
            world.services.insert(id, vec![service("api", "")]);
        }
        world.placed.insert("api".into(), [1, 2, 3].into());
        let out = plan(&spec(2), &world);
        assert!(matches!(out.steps[..], [Step::Remove { on: 2, .. }]), "{:?}", out.steps);
    }

    #[test]
    fn a_service_too_big_for_every_server_has_nowhere_to_run() {
        let spec = parse_toml(&needing("api", "cpus = 5")).unwrap();
        let mut world = with_room([4, 4, 4]);
        let why = nowhere(&spec, &world, &plan(&spec, &world)).unwrap();
        assert_eq!(why, "api: It needs 5 cores, and the most any server has free is 4 cores.");
        world.listed.remove(&1);
        world.placed.insert("api".into(), [1].into());
        assert_eq!(nowhere(&spec, &world, &plan(&spec, &world)), None, "it runs already");
        let spec = parse_toml(&needing("api", "cpus = 5\nneeds = { cpus = 1 }")).unwrap();
        world.placed.clear();
        assert_eq!(nowhere(&spec, &world, &plan(&spec, &world)), None);
    }

    #[test]
    fn previewing_a_new_database_says_whats_wrong_with_it_not_that_it_has_no_password() {
        let spec = parse_toml(&format!(
            "[databases.main]\nengine = \"postgres\"\ncpus = 5\n{}",
            needing("api", "databases = { main = \"shop\" }")
        ))
        .unwrap();
        let mut world = with_room([4, 4, 4]);
        world.locked = true;
        world.expect_database_secrets(&spec);
        let out = plan(&spec, &world);
        let said = |service: &str| out.notes.iter().find(|n| n.service == service).map(|n| n.text.as_str());
        assert_eq!(said("main"), Some("It needs 5 cores, and the most any server has free is 4 cores."));
        assert!(!said("api").unwrap_or_default().contains("vault"), "{:?}", out.notes);
    }

    #[test]
    fn an_image_only_goes_where_its_processor_is() {
        let spec = parse_toml(&needing("api", "copies = 3")).unwrap();
        let mut world = zoned();
        world.stacks = false;
        world.platforms.insert("api".into(), ["amd64".to_owned()].into());
        assert_eq!(installs(&plan(&spec, &world)), [("api", 1)]);
        world.servers[0].about.arch = Some("arm64".into());
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty());
        assert_eq!(
            out.notes[0].text,
            "Its image is made for amd64, and no server it may run on has that processor."
        );
        world.new_about = Some(like("arm64", "a", &[]));
        assert_eq!(plan(&spec, &world).short, 0);
        world.new_about = Some(like("amd64", "a", &[]));
        assert_eq!(plan(&spec, &world).short, 3);
    }

    #[test]
    fn asks_for_a_server_only_when_a_new_one_has_the_labels() {
        let spec = parse_toml(&needing("api", "on = { pool = \"extra\" }")).unwrap();
        let mut world = zoned();
        assert_eq!(plan(&spec, &world).short, 0);
        world.new_about = Some(like("amd64", "a", &[("pool", "extra")]));
        assert_eq!(plan(&spec, &world).short, 1);
    }

    #[test]
    fn waits_for_a_server_with_room_and_asks_for_one_that_helps() {
        let spec = parse_toml(&needing("api", "needs = { memory = \"6g\" }")).unwrap();
        let mut world = with_room([4, 1, 2]);
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty());
        assert_eq!(
            out.notes[0].text,
            "It needs 6 GB of memory, and the most any server has free is 4 GB."
        );
        assert_eq!(out.short, 1);
        world.new_server = Some(Room { memory: 2 << 30, millis: 2000, gpus: 0 });
        assert_eq!(plan(&spec, &world).short, 0);
        world.new_server = Some(Room { memory: 8 << 30, millis: 2000, gpus: 0 });
        assert_eq!(plan(&spec, &world).short, 1);
    }

    #[test]
    fn services_that_say_nothing_are_spread_by_count() {
        let source: String = ["a", "b", "c"].map(|name| needing(name, "")).concat();
        let out = plan(&parse_toml(&source).unwrap(), &with_room([4, 64, 4]));
        let on: BTreeSet<u64> = installs(&out).iter().map(|(_, on)| *on).collect();
        assert_eq!(on.len(), 3);
        assert!(out.notes.is_empty());
        let source = format!("{source}{}", needing("d", "memory = \"1g\""));
        let out = plan(&parse_toml(&source).unwrap(), &with_room([4, 64, 4]));
        assert!(out.notes.iter().all(|n| n.text.starts_with("It doesn't say how much memory")));
        assert_eq!(out.notes.len(), 3);
    }

    #[test]
    fn full_servers_keep_what_they_run_and_survivors_take_what_fits() {
        let spec = parse_toml(&needing("web", "needs = { memory = \"2g\" }\ncopies = 3")).unwrap();
        let mut world = with_room([4, 4, 4]);
        world.revisions.insert("web".into(), "r1".into());
        let out = plan(&spec, &world);
        assert_eq!(installs(&out).len(), 3);
        settled(&mut world, &out, &spec, "web");
        for server in &mut world.servers {
            server.room = Some(Room { memory: 1 << 30, millis: 4000, gpus: 0 });
        }
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty(), "{:?}", out.steps);
        assert!(out.notes.iter().all(|n| n.text.ends_with("They stay where they are.")));

        for (server, gigs) in world.servers.iter_mut().zip([4, 3, 4]) {
            server.room = Some(Room { memory: gigs << 30, millis: 4000, gpus: 0 });
        }
        world.listed.remove(&3);
        world.services.remove(&3);
        world.servers[2].up = false;
        world.servers[2].offline_for = Duration::from_secs(600);
        let out = plan(&spec, &world);
        assert_eq!(numbers_on(out.numbers.get("web"), 1).len(), 2);
        assert_eq!(numbers_on(out.numbers.get("web"), 2).len(), 1);
        world.servers[0].room = Some(Room { memory: 3 << 30, millis: 4000, gpus: 0 });
        let out = plan(&spec, &world);
        assert_eq!(out.numbers["web"].len(), 2);
        assert!(out.notes[0].text.starts_with("1 of 3 copies is waiting for room."));
        assert!(out.steps.is_empty(), "{:?}", out.steps);
    }

    #[test]
    fn services_that_matter_less_make_way() {
        let read = |main: &str, web: &str| {
            let main = needing("main", &format!("needs = {{ memory = \"2g\" }}\n{main}"));
            let web = needing("web", &format!("needs = {{ memory = \"1g\" }}\n{web}"));
            parse_toml(&format!("{main}{web}")).unwrap()
        };
        let before = parse_toml(&needing("web", "needs = { memory = \"1g\" }\ncopies = 7")).unwrap();
        let mut world = with_room([3, 2, 2]);
        world.revisions.insert("web".into(), "r1".into());
        let out = plan(&before, &world);
        settled(&mut world, &out, &before, "web");

        let same = plan(&read("", "copies = 7"), &world);
        assert!(same.steps.is_empty() && same.way.is_empty(), "{:?}", same.steps);
        assert!(same.notes[0].text.starts_with("It needs 2 GB of memory"), "{:?}", same.notes);

        for (main, web) in [("priority = \"high\"", "copies = 7"), ("", "copies = 7\npriority = \"low\"")] {
            let (spec, mut world) = (read(main, web), world.clone());
            let out = plan(&spec, &world);
            assert_eq!(out.numbers["web"].len(), 5, "{:?}", out.notes);
            assert!(installs(&out).is_empty());
            assert!(out.notes[0].text.starts_with("It waits for web to make way on"), "{:?}", out.notes);
            settled(&mut world, &out, &spec, "web");
            let out = plan(&spec, &world);
            assert_eq!(installs(&out).iter().map(|(name, _)| *name).collect::<Vec<_>>(), ["main"]);
            assert_eq!(out.numbers["web"].len(), 5);
            let on = installs(&out)[0].1;
            world.services.entry(on).or_default().push(service("main", ""));
            world.placed.insert("main".into(), [on].into());
            let out = plan(&spec, &world);
            assert!(out.steps.is_empty(), "{:?}", out.steps);
            assert!(out.notes.iter().any(|n| n.text.starts_with("2 of 7 copies are waiting for room.")), "{:?}", out.notes);
        }
    }

    #[test]
    fn a_service_that_makes_way_moves_if_it_can_and_volumes_never_do() {
        let file = |web: &str| {
            let main = needing("main", "needs = { memory = \"3g\" }\npriority = \"high\"\non = \"tower\"");
            parse_toml(&format!("{main}{}", needing("web", &format!("needs = {{ memory = \"2g\" }}\n{web}")))).unwrap()
        };
        let mut world = with_room([4, 1, 4]);
        world.services.insert(1, vec![service("web", "")]);
        world.placed.insert("web".into(), [1].into());
        let out = plan(&file(""), &world);
        assert_eq!(out.steps, [Step::Move { service: "web".into(), from: 1, to: 3 }]);

        world.servers[2].room = Some(Room { memory: 1 << 30, millis: 4000, gpus: 0 });
        let out = plan(&file(""), &world);
        assert_eq!(out.steps, [Step::Remove { service: "web".into(), on: 1 }]);
        assert!(out.notes.iter().any(|n| n.text == "It makes way for main on tower."), "{:?}", out.notes);

        let out = plan(&file("volumes = { data = \"/data\" }"), &world);
        assert!(out.steps.is_empty(), "{:?}", out.steps);
        assert!(parse_toml(&needing("web", "priority = \"urgent\"")).is_err());
    }

    #[test]
    fn gpus_are_never_given_out_twice() {
        let two = needing("ai", "gpus = 1\ncopies = 3") + &needing("web", "");
        let spec = parse_toml(&two).unwrap();
        assert!(spec.services["ai"].numbered && !spec.services["ai"].surge);
        let mut world = with_room([4, 4, 4]);
        world.stacks = true;
        let said = |world: &World| plan(&spec, world).notes[0].text.clone();
        assert!(said(&world).contains("none of its servers has one"), "{}", said(&world));
        world.servers[1].room.as_mut().unwrap().gpus = 2;
        let out = plan(&spec, &world);
        assert_eq!(out.numbers["ai"].values().collect::<Vec<_>>(), [&2, &2]);
        assert!(out.notes[0].text.starts_with("1 of 3 copies is waiting for room."), "{:?}", out.notes);
        world.servers[2].room.as_mut().unwrap().gpus = 1;
        assert_eq!(plan(&spec, &world).numbers["ai"].len(), 3);
        for wrong in ["gpus = 0", "gpus = 17", "gpus = 1\ncopies = { min = 1, max = 3 }", "gpus = 1\ncopies = \"every\""] {
            assert!(parse_toml(&needing("ai", wrong)).is_err(), "{wrong}");
        }
    }

    #[test]
    fn stops_first_when_an_extra_copy_would_not_fit() {
        let read = |copies: u8| {
            let extra = format!("needs = {{ memory = \"3g\" }}\ncopies = {copies}");
            parse_toml(&needing("web", &extra)).unwrap()
        };
        let mut world = with_room([4, 8, 1]);
        world.revisions.insert("web".into(), "r1".into());
        let spec = read(2);
        let out = plan(&spec, &world);
        settled(&mut world, &out, &spec, "web");
        world.revisions.insert("web".into(), "r2".into());
        let out = plan(&spec, &world);
        assert_eq!(out.tight, BTreeSet::from([("web".to_owned(), 1)]));

        let mut alone = with_room([4, 1, 1]);
        alone.revisions.insert("web".into(), "r1".into());
        let spec = read(1);
        let out = plan(&spec, &alone);
        settled_alone(&mut alone, 1);
        assert_eq!(installs(&out), [("web", 1)]);
        let out = plan(&spec, &alone);
        assert!(!out.steps.is_empty() && out.tight.is_empty());
    }

    #[test]
    fn a_new_major_version_reaches_the_writer_before_its_standby() {
        let spec = parse_toml("[databases.main]\nengine = \"postgres\"\nversion = \"18\"\ncopies = 2").unwrap();
        let copy = |version: &str, revision: &str| Installed {
            revision: Some(revision.into()),
            background: true,
            database: Some(format!("postgres:{version}")),
            ..service("main", "")
        };
        let mut world = world();
        world.secrets.insert("main".into(), spec.services["main"].secrets.iter().cloned().collect());
        world.revisions.insert("main".into(), "new".into());
        world.placed.insert("main".into(), [1, 2].into());
        world.writers.insert("main".into(), 2);
        let updates = |world: &World| -> Vec<u64> {
            let steps = plan(&spec, world).steps;
            steps.iter().filter(|s| matches!(s, Step::Update { .. })).flat_map(Step::servers).collect()
        };
        world.services.insert(1, vec![copy("17", "old")]);
        world.services.insert(2, vec![copy("17", "old")]);
        assert_eq!(updates(&world), [2]);
        let notes = plan(&spec, &world).notes;
        assert!(notes.iter().any(|n| n.text.starts_with("This upgrades Postgres 17 to 18.")), "{notes:?}");
        assert!(notes.iter().any(|n| n.text.contains("tower is upgraded after")), "{notes:?}");

        world.services.insert(2, vec![copy("18", "new")]);
        assert_eq!(updates(&world), [1]);

        world.services.insert(2, vec![copy("17", "old")]);
        goes_down(&mut world, 2, 5);
        assert!(updates(&world).is_empty(), "the standby waits for the writer to come back");

        world.writers.insert("main".into(), 1);
        assert_eq!(updates(&world), [1], "a standby that took over is upgraded itself");

        let mut same = self::tests::world();
        same.secrets.clone_from(&world.secrets);
        same.revisions.clone_from(&world.revisions);
        same.placed.insert("main".into(), [1, 2].into());
        same.writers.insert("main".into(), 2);
        same.services.insert(1, vec![copy("18", "old")]);
        same.services.insert(2, vec![copy("18", "old")]);
        assert_eq!(updates(&same).len(), 2, "other changes don't wait");
    }

    fn settled_alone(world: &mut World, on: u64) {
        let old = Installed {
            revision: Some("r0".into()),
            ..service("web", "")
        };
        world.services.insert(on, vec![old]);
    }

    const ON_DISK: &str =
        "[services.files]\nimage = \"files\"\nport = 80\nvolumes = { data = { path = \"/data\", disk = \"10g\" } }";

    fn droplets(zones: [&str; 3]) -> World {
        let mut world = with_room([4, 4, 4]);
        for (server, zone) in world.servers.iter_mut().zip(zones) {
            server.machine = (!zone.is_empty()).then(|| Machine {
                cloud: disks::DIGITALOCEAN.into(),
                id: format!("m{}", server.id),
                zone: zone.into(),
                slots: None,
            });
        }
        world.revisions.insert("files".into(), "r1".into());
        world
    }

    fn disk_on(world: &mut World, server: u64) {
        let disk = Disk {
            service: "files".into(),
            volume: "data".into(),
            cloud: disks::DIGITALOCEAN.into(),
            zone: "nyc3".into(),
            size: 10,
            fitted: 10,
            id: Some("d".into()),
            server: Some(server),
            attached: true,
            ready: true,
            filled: true,
            ..Disk::default()
        };
        world.disks.insert("innos-d".into(), disk);
        let files = Installed {
            revision: Some("r1".into()),
            on_disk: true,
            ..service("files", "")
        };
        world.services.insert(server, vec![files]);
        world.placed.insert("files".into(), [server].into());
    }

    fn goes_down(world: &mut World, server: u64, seconds: u64) {
        world.listed.remove(&server);
        world.services.remove(&server);
        let server = world.servers.iter_mut().find(|s| s.id == server).unwrap();
        server.up = false;
        server.offline_for = Duration::from_secs(seconds);
    }

    #[test]
    fn a_disk_follows_its_service_to_a_server_in_the_same_zone() {
        let spec = parse_toml(ON_DISK).unwrap();
        let mut world = droplets(["", "nyc3", "ams3"]);
        world.servers[2].machine = None;
        assert_eq!(installs(&plan(&spec, &world)), [("files", 2)]);

        let mut world = droplets(["nyc3", "nyc3", "ams3"]);
        disk_on(&mut world, 1);
        assert!(plan(&spec, &world).steps.is_empty());
        goes_down(&mut world, 1, 30);
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty());
        assert!(out.notes[0].text.contains("its disk moves to another server"));
        goes_down(&mut world, 1, 121);
        let out = plan(&spec, &world);
        assert_eq!(
            out.steps,
            [Step::Reattach { service: "files".into(), on: 2, lost: 1 }]
        );
        assert!(out.steps[0].describe(&world).contains("since tower is offline"));

        world.servers.remove(0);
        assert!(matches!(plan(&spec, &world).steps[..], [Step::Reattach { on: 2, .. }]));
        world.servers[0].machine = None;
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty());
        assert!(out.notes[0].text.contains("in nyc3"));
    }

    #[test]
    fn a_provider_says_which_servers_can_take_a_disk() {
        let file = format!(
            "[disks.acme]\nurl = \"http://10.0.0.9\"\n{}",
            ON_DISK.replace("\"10g\"", "\"10g\", provider = \"acme\"")
        );
        let spec = parse_toml(&file).unwrap();
        let mut world = droplets(["nyc3", "nyc3", "nyc3"]);
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("hasn't named a server"));
        world.silent_providers.insert("acme".into(), "It didn't answer.".into());
        assert!(plan(&spec, &world).notes[0].text.contains("It didn't answer."));

        let machine = |id: &str, slots| Machine {
            cloud: "acme".into(),
            id: id.into(),
            zone: "a".into(),
            slots: Some(slots),
        };
        world.servers[0].machines.insert("acme".into(), machine("one", 0));
        world.servers[2].machines.insert("acme".into(), machine("three", 1));
        assert_eq!(installs(&plan(&spec, &world)), [("files", 3)]);

        disk_on(&mut world, 1);
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("can't change providers"));
    }

    #[test]
    fn a_server_that_comes_back_gives_up_its_old_copy() {
        let spec = parse_toml(ON_DISK).unwrap();
        let mut world = droplets(["nyc3", "nyc3", "nyc3"]);
        disk_on(&mut world, 1);
        disk_on(&mut world, 2);
        let out = plan(&spec, &world);
        assert_eq!(out.steps, [Step::Remove { service: "files".into(), on: 1 }]);
        world.services.remove(&2);
        let out = plan(&spec, &world);
        assert!(out.steps.contains(&Step::Install { service: "files".into(), on: 2, version: None }));

        world.services.remove(&1);
        world.servers[1].draining = true;
        let out = plan(&spec, &world);
        assert!(matches!(out.steps[..], [Step::Move { from: 2, .. }]), "{:?}", out.steps);
    }

    #[test]
    fn disks_grow_and_are_never_dropped_silently() {
        let mut world = droplets(["nyc3", "nyc3", "nyc3"]);
        disk_on(&mut world, 1);
        let bigger = parse_toml(&ON_DISK.replace("10g", "20g")).unwrap();
        let out = plan(&bigger, &world);
        assert_eq!(out.steps, [Step::Grow { service: "files".into(), on: 1, size: 20 }]);
        let smaller = parse_toml(&ON_DISK.replace("10g", "5g")).unwrap();
        let out = plan(&smaller, &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("not shrink"));
        let plain = "[services.files]\nimage = \"files\"\nport = 80\nvolumes = { data = \"/data\" }";
        let out = plan(&parse_toml(plain).unwrap(), &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("cloud disk"));
    }

    fn database_on_disks(copies: usize, more: &str) -> Spec {
        parse_toml(&format!("[databases.main]\nengine = \"postgres\"\ncopies = {copies}\ndisk = \"10g\"\n{more}")).unwrap()
    }

    fn on_droplets(on: &[u64]) -> World {
        let mut world = droplets(["nyc3", "nyc3", "nyc3"]);
        world.secrets.insert("main".into(), ["PASSWORD", "TLS_CERT", "TLS_KEY"].map(str::to_owned).into());
        world.revisions.insert("main".into(), "r1".into());
        for server in on {
            copy_on(&mut world, *server, &format!("innos-{server}"));
        }
        world.writers.extend(on.first().map(|on| ("main".to_owned(), *on)));
        world
    }

    fn copy_on(world: &mut World, server: u64, disk: &str) {
        disk_on(world, server);
        let made = world.disks.remove("innos-d").unwrap();
        world.disks.insert(disk.into(), Disk { service: "main".into(), ..made });
        let copy = Installed {
            revision: Some("r1".into()),
            database: Some("postgres:18".into()),
            background: true,
            on_disk: true,
            ..service("main", "")
        };
        world.services.insert(server, vec![copy]);
        world.placed.remove("files");
        world.placed.entry("main".into()).or_default().insert(server);
    }

    fn reattach(on: u64, lost: u64) -> Step {
        Step::Reattach { service: "main".into(), on, lost }
    }

    #[test]
    fn each_copy_of_a_database_gets_a_disk_and_a_lost_one_moves() {
        let spec = database_on_disks(2, "");
        assert_eq!(installs(&plan(&spec, &on_droplets(&[]))).len(), 2);
        let mut world = on_droplets(&[1, 2]);
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty() && out.notes.is_empty(), "{:?} {:?}", out.steps, out.notes);

        goes_down(&mut world, 1, 40);
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty(), "the standby takes over first");
        assert!(out.notes[0].text.contains("takes over writes") && out.notes[0].text.contains("its disk moves"));
        goes_down(&mut world, 1, 121);
        assert_eq!(plan(&spec, &world).steps, [reattach(3, 1)]);
        world.writers.insert("main".into(), 2);
        assert_eq!(plan(&spec, &world).steps, [reattach(3, 1)]);

        copy_on(&mut world, 3, "innos-1");
        world.listed.insert(3);
        world.servers[0].up = true;
        world.listed.insert(1);
        let old = world.services[&3].clone();
        world.services.insert(1, old);
        assert_eq!(plan(&spec, &world).steps, [Step::Remove { service: "main".into(), on: 1 }]);
    }

    #[test]
    fn a_database_never_starts_empty_while_a_disk_has_its_data() {
        let spec = database_on_disks(1, "");
        let mut world = on_droplets(&[1]);
        goes_down(&mut world, 1, 30);
        assert!(plan(&spec, &world).steps.is_empty());
        goes_down(&mut world, 1, 121);
        assert!(matches!(plan(&spec, &world).steps[..], [Step::Reattach { lost: 1, .. }]));
        for server in &mut world.servers {
            server.machine.as_mut().unwrap().zone = if server.id == 1 { "nyc3" } else { "ams3" }.into();
        }
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("in nyc3"), "{:?}", out.notes);

        let mut world = on_droplets(&[1]);
        goes_down(&mut world, 1, 121);
        world.disks.get_mut("innos-1").unwrap().server = Some(2);
        assert_eq!(installs(&plan(&spec, &world)), [("main", 2)], "a move that stopped halfway goes on");

        let mut world = on_droplets(&[1]);
        world.disks.get_mut("innos-1").unwrap().filled = false;
        goes_down(&mut world, 1, 121);
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("waits for it to come back"));
        world.disks.clear();
        world.backups.insert("main".into(), vec![Held { server: 2, id: "1".into(), created_at: 1 }]);
        assert!(plan(&spec, &world).steps.is_empty(), "adding disk doesn't bring back an old backup");
    }

    #[test]
    fn a_disk_that_was_only_half_made_is_tried_again_where_it_is() {
        for server in [1, 2, 3] {
            let mut world = on_droplets(&[]);
            for server in &mut world.servers {
                server.machine.as_mut().unwrap().slots = Some(1);
            }
            let half = Disk {
                service: "main".into(),
                volume: "data".into(),
                cloud: disks::DIGITALOCEAN.into(),
                zone: "nyc3".into(),
                size: 10,
                server: Some(server),
                ..Disk::default()
            };
            world.disks.insert("innos-half".into(), half);
            assert_eq!(installs(&plan(&database_on_disks(1, ""), &world)), [("main", server)]);
        }
    }

    #[test]
    fn an_older_disk_never_gets_ahead_of_the_newest() {
        let spec = database_on_disks(2, "");
        let mut world = on_droplets(&[1, 2]);
        goes_down(&mut world, 2, 500);
        goes_down(&mut world, 1, 40);
        assert!(plan(&spec, &world).steps.is_empty(), "the standby's disk is behind");
        goes_down(&mut world, 1, 121);
        assert_eq!(plan(&spec, &world).steps, [reattach(3, 1)]);
        world.servers[2].machine = None;
        assert!(plan(&spec, &world).steps.is_empty());
    }

    #[test]
    fn disks_that_were_left_are_used_again() {
        let mut world = on_droplets(&[1, 2]);
        world.services.clear();
        world.placed.clear();
        world.writers.clear();
        assert_eq!(installs(&plan(&database_on_disks(2, ""), &world)), [("main", 1), ("main", 2)]);
        let out = plan(&database_on_disks(1, ""), &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("which one is the newest"));

        let mut world = on_droplets(&[1, 2]);
        world.services.remove(&2);
        world.placed.insert("main".into(), [1].into());
        assert!(plan(&database_on_disks(1, ""), &world).steps.is_empty());
        assert_eq!(installs(&plan(&database_on_disks(2, ""), &world)), [("main", 2)]);
        world.servers[1].draining = true;
        assert_eq!(plan(&database_on_disks(2, ""), &world).steps, [reattach(3, 2)]);
    }

    #[test]
    fn a_database_moves_onto_disks_and_its_disks_grow() {
        let mut world = on_droplets(&[1, 2]);
        let bigger = parse_toml("[databases.main]\nengine = \"postgres\"\ncopies = 2\ndisk = \"20g\"").unwrap();
        let grow = |on| Step::Grow { service: "main".into(), on, size: 20 };
        assert_eq!(plan(&bigger, &world).steps, [grow(1), grow(2)]);
        let plain = parse_toml("[databases.main]\nengine = \"postgres\"\ncopies = 2").unwrap();
        let out = plan(&plain, &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("Put disk back"));
        world.servers[1].draining = true;
        let moved = Step::Move { service: "main".into(), from: 2, to: 3 };
        assert_eq!(plan(&database_on_disks(2, ""), &world).steps, [moved]);

        let mut world = on_droplets(&[1]);
        world.disks.clear();
        let here = &mut world.services.get_mut(&1).unwrap()[0];
        (here.on_disk, here.revision) = (false, Some("r0".into()));
        let update = Step::Update { service: "main".into(), on: 1, revision: Some("r1".into()) };
        assert_eq!(plan(&database_on_disks(1, ""), &world).steps, [update]);
        world.services.get_mut(&1).unwrap()[0].database = Some("postgres:17".into());
        let out = plan(&database_on_disks(1, ""), &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("Change the version first"));
        world.servers[0].machine = None;
        let out = plan(&database_on_disks(1, ""), &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("stays where it is"));
    }

    #[test]
    fn data_from_a_bucket_is_carried_onto_disks_and_never_left_behind() {
        let spec = database_on_disks(2, "");
        let restored = |on: u64| {
            let mut world = on_droplets(&[on]);
            world.disks.clear();
            world.placed.clear();
            world.writers.clear();
            let here = &mut world.services.get_mut(&on).unwrap()[0];
            (here.on_disk, here.revision) = (false, None);
            world
        };
        for on_a_cloud in [true, false] {
            let mut world = restored(1);
            world.servers[0].witness = true;
            world.servers[0].machine = world.servers[0].machine.take().filter(|_| on_a_cloud);
            let steps = plan(&spec, &world).steps;
            assert!(matches!(steps[..], [Step::Move { from: 1, .. }, Step::Install { .. }]), "{steps:?}");
        }
        let world = restored(1);
        let steps = plan(&spec, &world).steps;
        assert!(steps.iter().any(|s| matches!(s, Step::Update { on: 1, .. })), "{steps:?}");
        assert!(!steps.iter().any(|s| matches!(s, Step::Remove { .. })), "{steps:?}");

        let mut world = on_droplets(&[1]);
        world.disks.clear();
        let steps = plan(&spec, &world).steps;
        assert!(!steps.iter().any(|s| matches!(s, Step::Remove { .. })), "its only copy stays: {steps:?}");

        let mut world = on_droplets(&[1]);
        let here = &mut world.services.get_mut(&1).unwrap()[0];
        (here.on_disk, here.revision) = (false, None);
        let out = plan(&database_on_disks(1, ""), &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("the disk has data too"), "{:?}", out.steps);
    }

    #[test]
    fn volumes_from_a_bucket_are_carried_onto_a_disk() {
        let spec = parse_toml(ON_DISK).unwrap();
        let mut world = droplets(["nyc3", "nyc3", "nyc3"]);
        disk_on(&mut world, 1);
        let here = &mut world.services.get_mut(&1).unwrap()[0];
        (here.on_disk, here.revision) = (false, None);
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty() && out.notes[0].text.contains("the disk has data too"), "{:?}", out.steps);
        world.disks.clear();
        assert!(matches!(plan(&spec, &world).steps[..], [Step::Update { on: 1, .. }]));
        world.servers[0].witness = true;
        world.servers[0].machine = None;
        let steps = plan(&spec, &world).steps;
        assert!(matches!(steps[..], [Step::Move { from: 1, .. }]), "{steps:?}");
    }

    #[test]
    fn only_databases_prefer_the_primary() {
        let source = format!("{}[databases.main]\nengine = \"redis\"\n", needing("web", ""));
        let mut world = world();
        world.secrets.insert("main".into(), ["PASSWORD".to_owned()].into());
        world.services.insert(3, vec![service("one", "1"), service("two", "1")]);
        let out = plan(&parse_toml(&source).unwrap(), &world);
        let on: BTreeMap<&str, u64> = installs(&out).into_iter().collect();
        assert_eq!(on["main"], 3);
        assert_ne!(on["web"], 3);
    }

    #[test]
    fn says_what_a_lost_server_would_take_with_it() {
        let notes = |extra: &str, default: Option<Policy>| {
            let source = format!(
                "[services.web]\nimage = \"web\"\nport = 80\nvolumes = {{ data = \"/data\" }}\n{extra}"
            );
            let world = World {
                default_backups: default,
                ..world()
            };
            let out = plan(&parse_toml(&source).unwrap(), &world);
            out.notes.into_iter().map(|n| n.text).collect::<Vec<_>>()
        };
        let daily = Some(Policy::default());
        assert!(notes("", None).is_empty());
        assert!(notes("", daily)[0].contains("every day"));
        assert!(notes("backups = { every = \"1h\" }", daily).is_empty());
        assert!(notes("backups = { every = \"7d\" }", daily)[0].contains("7 days"));
        assert!(notes("backups = { enabled = false }", daily)[0].contains("aren't backed up"));
        let mut placed = World {
            default_backups: daily,
            ..world()
        };
        placed.placed.insert("web".into(), [1].into());
        placed.services.insert(1, vec![service("web", "1")]);
        let spec = parse_toml("[services.web]\nimage = \"web\"\nvolumes = { data = \"/data\" }\nport = 80").unwrap();
        assert!(plan(&spec, &placed).notes.is_empty());
    }

    #[test]
    fn a_database_with_a_standby_waits_for_takeover_instead_of_restoring() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"
            copies = 2
            "#,
        )
        .unwrap();
        let mut lost = server(2, "nas");
        lost.up = false;
        lost.offline_for = Duration::from_secs(2);
        let mut world = World {
            servers: vec![server(1, "tower"), lost, server(3, "rack")],
            ..World::default()
        };
        world.placed.insert("main".into(), [1, 2].into());
        world
            .secrets
            .insert("main".into(), ["PASSWORD", "TLS_CERT", "TLS_KEY"].map(str::to_owned).into());
        world.writers.insert("main".into(), 2);
        world.backups.insert(
            "main".into(),
            vec![Held {
                server: 3,
                id: "1".into(),
                created_at: 1,
            }],
        );
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty());
        assert_eq!(
            out.notes[0].text,
            "nas is offline. The standby takes over writes as soon as that's safe, and if nas is still offline in 16 seconds, a new standby is made."
        );
        world.servers[1].offline_for = Duration::from_secs(40);
        let out = plan(&spec, &world);
        assert_eq!(
            out.steps,
            vec![Step::Install {
                service: "main".into(),
                on: 3,
                version: None
            }]
        );
    }

    #[test]
    fn installs_on_the_primary_and_spreads_copies() {
        let spec = parse_toml(
            r#"
            [services.immich]
            from = "store:immich"
            on = "primary"
            [services.whoami]
            image = "traefik/whoami"
            copies = 2
            "#,
        )
        .unwrap();
        let plan = plan(&spec, &world());
        assert!(plan.steps.contains(&Step::Install {
            service: "immich".into(),
            on: 3,
            version: None
        }));
        let whoami: BTreeSet<u64> = plan
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Install { service, on, .. } if service == "whoami" => Some(*on),
                _ => None,
            })
            .collect();
        assert_eq!(whoami.len(), 2);
        assert!(plan.notes.is_empty());
    }

    #[test]
    fn numbers_every_copy_and_stacks_them_when_servers_run_out() {
        let spec = parse_toml(
            "[services.gateway]\nbackground = true\nimage = \"gateway\"\ncopies = 4\nnumbered = true",
        )
        .unwrap();
        let out = plan(&spec, &world());
        let installs: BTreeSet<u64> = out
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Install { on, .. } => Some(*on),
                _ => None,
            })
            .collect();
        assert_eq!(installs, BTreeSet::from([1, 2, 3]));
        assert!(out.notes.is_empty(), "{:?}", out.notes);
        let numbers = &out.numbers["gateway"];
        assert_eq!(numbers.keys().copied().collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        for id in [1, 2, 3] {
            assert!(!numbers_on(Some(numbers), id).is_empty());
        }

        let mut world = world();
        world.revisions.insert("gateway".into(), "r1".into());
        let had: Numbers = BTreeMap::from([(0, 1), (1, 2), (2, 3), (3, 1)]);
        for id in [1, 2, 3] {
            let mut installed = service("gateway", "");
            installed.background = true;
            installed.revision = revision_on(Some(&"r1".into()), true, Some(&had), id);
            world.services.insert(id, vec![installed]);
        }
        world.numbers.insert("gateway".into(), had.clone());
        let out = plan(&spec, &world);
        assert!(out.steps.is_empty(), "{:?}", out.steps);
        assert_eq!(out.numbers["gateway"], had);

        let mut grown = world.clone();
        grown.servers.push(server(4, "spare"));
        grown.listed.insert(4);
        let out = plan(&spec, &grown);
        assert_eq!(out.numbers["gateway"][&3], 4);
        assert!(
            matches!(
                out.steps.as_slice(),
                [Step::Update { on: 1, .. }, Step::Install { on: 4, .. }]
            ),
            "{:?}",
            out.steps
        );

        world.listed.remove(&2);
        world.services.remove(&2);
        world.placed.insert("gateway".into(), BTreeSet::from([1, 2, 3]));
        world.servers[1].up = false;
        world.servers[1].offline_for = Duration::from_secs(61);
        let out = plan(&spec, &world);
        assert_eq!(
            out.numbers["gateway"],
            BTreeMap::from([(0, 1), (1, 3), (2, 3), (3, 1)])
        );
        assert_eq!(
            out.steps,
            vec![Step::Update {
                service: "gateway".into(),
                on: 3,
                revision: Some("r1-n1.2".into()),
            }]
        );
    }

    #[test]
    fn numbered_copies_with_ports_share_servers_too() {
        let spec = parse_toml(
            "[services.web]\nimage = \"web\"\nport = 80\ncopies = 4\nnumbered = true",
        )
        .unwrap();
        let out = plan(&spec, &world());
        assert_eq!(out.numbers["web"].len(), 4);
        assert!(out.notes.is_empty());
        let old = World {
            stacks: false,
            ..world()
        };
        let out = plan(&spec, &old);
        assert_eq!(out.numbers["web"].len(), 3);
        assert_eq!(out.short, 1);
        assert!(out.notes[0].text.contains("aren't enough suitable servers"));
    }

    #[test]
    fn upgrades_configures_and_leaves_matching_services_alone() {
        let spec = parse_toml(
            "[services.immich]\nfrom = \"store:immich\"\nversion = \"2.0\"\nsettings = { TZ = \"UTC\" }",
        )
        .unwrap();
        let mut world = world();
        world.services.insert(1, vec![service("immich", "1.0")]);
        let steps = plan(&spec, &world).steps;
        assert_eq!(steps.len(), 2, "{steps:?}");
        assert!(matches!(&steps[0], Step::Upgrade { on: 1, to, .. } if to == "2.0"));
        assert!(
            matches!(&steps[1], Step::Configure { on: 1, settings, .. } if settings["TZ"] == "UTC")
        );

        let mut done = service("immich", "2.0");
        done.settings = Some(BTreeMap::from([("TZ".into(), "UTC".into())]));
        world.services.insert(1, vec![done]);
        assert_eq!(plan(&spec, &world), Plan::default());
    }

    #[test]
    fn moves_services_that_are_on_the_wrong_server() {
        let spec = parse_toml("[services.immich]\nfrom = \"store:immich\"\non = \"nas\"").unwrap();
        let mut world = world();
        world.services.insert(1, vec![service("immich", "1.0")]);
        assert_eq!(
            plan(&spec, &world).steps,
            vec![Step::Move {
                service: "immich".into(),
                from: 1,
                to: 2
            }]
        );
    }

    #[test]
    fn waits_then_restores_the_latest_backup_elsewhere() {
        let spec =
            parse_toml("[services.memos]\nfrom = \"store:memos\"\nheal_after = \"10m\"").unwrap();
        let mut world = world();
        world.listed.remove(&1);
        world.placed.insert("memos".into(), BTreeSet::from([1]));
        world.servers[0].up = false;
        world.servers[0].offline_for = Duration::from_secs(4 * 60);
        world.backups.insert(
            "memos".into(),
            vec![
                Held {
                    server: 2,
                    id: "100".into(),
                    created_at: 100,
                },
                Held {
                    server: 2,
                    id: "200".into(),
                    created_at: 200,
                },
            ],
        );
        let waiting = plan(&spec, &world);
        assert!(waiting.steps.is_empty());
        assert!(
            waiting.notes[0].text.contains("in 6 minutes"),
            "{waiting:?}"
        );

        world.servers[0].offline_for = Duration::from_secs(11 * 60);
        assert_eq!(
            plan(&spec, &world).steps,
            vec![Step::Restore {
                service: "memos".into(),
                on: 2,
                lost: 1,
                backup: "200".into()
            }]
        );

        world.servers[0].up = true;
        world.servers[0].offline_for = Duration::ZERO;
        world.listed.insert(1);
        world.services.insert(1, vec![service("memos", "1.0")]);
        world.services.insert(2, vec![service("memos", "1.0")]);
        world.placed.insert("memos".into(), BTreeSet::from([2]));
        assert_eq!(
            plan(&spec, &world).steps,
            vec![Step::Remove {
                service: "memos".into(),
                on: 1
            }],
            "the stale copy on the returning server goes, not the restored one"
        );
    }

    #[test]
    fn moving_now_skips_the_wait() {
        let spec =
            parse_toml("[services.memos]\nfrom = \"store:memos\"\nheal_after = \"never\"").unwrap();
        let mut world = world();
        world.listed.remove(&1);
        world.placed.insert("memos".into(), BTreeSet::from([1]));
        world.servers[0].up = false;
        world.backups.insert(
            "memos".into(),
            vec![Held {
                server: 2,
                id: "9".into(),
                created_at: 9,
            }],
        );
        assert!(plan(&spec, &world).steps.is_empty());
        world.hurry.insert("memos".into());
        assert!(matches!(
            plan(&spec, &world).steps.as_slice(),
            [Step::Restore { on: 2, lost: 1, .. }]
        ));
    }

    #[test]
    fn says_when_only_secrets_change() {
        let mut world = world();
        let mut have = service("api", "1");
        have.revision = Some("abc123-111111".into());
        world.services.insert(1, vec![have]);
        let step = Step::Update {
            service: "api".into(),
            on: 1,
            revision: Some("abc123-222222".into()),
        };
        assert!(step.describe(&world).contains("new secrets"));
        let step = Step::Update {
            service: "api".into(),
            on: 1,
            revision: Some("def456-222222".into()),
        };
        assert!(step.describe(&world).starts_with("Update api"));
    }

    #[test]
    fn starts_copies_that_stopped() {
        let spec = parse_toml("[services.memos]\nfrom = \"store:memos\"").unwrap();
        let mut world = world();
        let mut stopped = service("memos", "1.0");
        stopped.status = "stopped".into();
        world.services.insert(1, vec![stopped]);
        let steps = plan(&spec, &world).steps;
        assert!(
            matches!(steps.as_slice(), [Step::Start { on: 1, .. }]),
            "{steps:?}"
        );
    }

    #[test]
    fn keeps_services_off_entry_only_servers() {
        let spec = parse_toml("[services.memos]\nfrom = \"store:memos\"\ncopies = 3").unwrap();
        let mut world = world();
        world.servers[0].entry_only = true;
        let steps = plan(&spec, &world).steps;
        assert_eq!(steps.len(), 2, "{steps:?}");
        assert!(
            steps
                .iter()
                .all(|s| !matches!(s, Step::Install { on: 1, .. }))
        );
    }

    #[test]
    fn keeps_everything_off_witnesses_even_when_named() {
        let mut world = world();
        world.servers[0].witness = true;
        let spec = parse_toml("[services.memos]\nfrom = \"store:memos\"\ncopies = 3").unwrap();
        let steps = plan(&spec, &world).steps;
        assert_eq!(steps.len(), 2, "{steps:?}");
        assert!(
            steps
                .iter()
                .all(|s| !matches!(s, Step::Install { on: 1, .. }))
        );
        let named =
            parse_toml("[services.api]\nimage = \"x\"\non = [\"tower\", \"nas\"]").unwrap();
        let planned = plan(&named, &world);
        assert!(
            planned
                .steps
                .iter()
                .all(|s| !matches!(s, Step::Install { on: 1, .. }))
        );
        assert!(
            planned
                .notes
                .iter()
                .any(|n| n.text == "tower is a witness, so it doesn't run services.")
        );
    }

    #[test]
    fn waits_for_missing_secrets() {
        let spec =
            parse_toml("[services.api]\nimage = \"x\"\nsecrets = [\"DB\", \"KEY\"]").unwrap();
        let mut world = world();
        world
            .secrets
            .insert("api".into(), BTreeSet::from(["DB".to_owned()]));
        let waiting = plan(&spec, &world);
        assert!(waiting.steps.is_empty());
        assert_eq!(
            waiting.notes[0].text,
            "It needs the secret KEY. Add it to its secrets."
        );
        world.secrets.get_mut("api").unwrap().insert("KEY".into());
        assert_eq!(plan(&spec, &world).steps.len(), 1);
    }

    #[test]
    fn never_heals_services_set_to_wait_and_never_installs_over_lost_data() {
        let spec =
            parse_toml("[services.memos]\nfrom = \"store:memos\"\nheal_after = \"never\"").unwrap();
        let mut world = world();
        world.listed.remove(&1);
        world.placed.insert("memos".into(), BTreeSet::from([1]));
        world.servers[0].up = false;
        world.servers[0].offline_for = Duration::from_secs(24 * 60 * 60);
        assert!(plan(&spec, &world).steps.is_empty());

        let spec = parse_toml("[services.memos]\nfrom = \"store:memos\"").unwrap();
        let plan = plan(&spec, &world);
        assert!(
            plan.steps.is_empty(),
            "no backup, so nothing fresh is installed"
        );
        assert!(
            plan.notes[0]
                .text
                .contains("no other suitable server has a backup")
        );
    }

    #[test]
    fn an_offline_server_keeps_its_services_instead_of_getting_fresh_copies() {
        let spec = parse_toml("[services.memos]\nfrom = \"store:memos\"").unwrap();
        let mut world = world();
        world.listed.remove(&1);
        world.servers[0].up = false;
        world.servers[0].offline_for = Duration::from_secs(60);
        world.placed.insert("memos".into(), BTreeSet::from([1]));
        let plan = plan(&spec, &world);
        assert!(plan.steps.is_empty(), "{plan:?}");
        assert!(plan.notes[0].text.contains("tower is offline"));
    }

    #[test]
    fn a_stateless_service_gets_a_fresh_copy_when_its_server_is_lost() {
        let spec = parse_toml("[services.api]\nbackground = true\nimage = \"api\"").unwrap();
        let mut world = world();
        world.listed.remove(&1);
        world.servers[0].up = false;
        world.servers[0].offline_for = Duration::from_secs(30);
        world.placed.insert("api".into(), BTreeSet::from([1]));
        assert!(plan(&spec, &world).steps.is_empty());
        world.servers[0].offline_for = Duration::from_secs(61);
        let steps = plan(&spec, &world).steps;
        assert!(
            matches!(steps.as_slice(), [Step::Install { on, .. }] if *on != 1),
            "{steps:?}"
        );

        let spec = parse_toml(
            "[services.api]\nbackground = true\nimage = \"api\"\nvolumes = { data = \"/data\" }",
        )
        .unwrap();
        world.servers[0].offline_for = Duration::from_secs(11 * 60);
        assert!(plan(&spec, &world).steps.is_empty());
    }

    #[test]
    fn updates_services_when_their_revision_or_kind_changes() {
        let spec = parse_toml("[services.backend]\nbackground = true\nbuild = \".\"").unwrap();
        let mut world = world();
        let mut running = service("backend", "1.0");
        running.background = true;
        running.revision = Some("aaaaaaa1".into());
        world.services.insert(1, vec![running.clone()]);
        world.revisions.insert("backend".into(), "bbbbbbb2".into());
        let steps = plan(&spec, &world).steps;
        assert_eq!(
            steps,
            vec![Step::Update {
                service: "backend".into(),
                on: 1,
                revision: Some("bbbbbbb2".into())
            }]
        );
        assert_eq!(
            steps[0].describe(&world),
            "Update backend on tower to bbbbbbb"
        );

        running.revision = Some("bbbbbbb2".into());
        running.background = false;
        world.services.insert(1, vec![running]);
        assert_eq!(
            plan(&spec, &world).steps,
            vec![Step::Update {
                service: "backend".into(),
                on: 1,
                revision: None
            }],
            "a shown service that moved to the background is hidden from the desktop"
        );
    }

    #[test]
    fn removes_services_taken_out_of_the_file_but_leaves_others_alone() {
        let spec = Spec::default();
        let mut world = world();
        world
            .services
            .insert(1, vec![service("old", "1.0"), service("mine", "1.0")]);
        world.retired.insert("old".into());
        assert_eq!(
            plan(&spec, &world).steps,
            vec![Step::Remove {
                service: "old".into(),
                on: 1
            }]
        );
    }

    #[test]
    fn says_when_the_primary_is_missing() {
        let spec = parse_toml("[services.immich]\nfrom = \"store:immich\"\non = \"primary\"").unwrap();
        let mut world = world();
        world.servers[2].primary = false;
        let plan = plan(&spec, &world);
        assert!(plan.steps.is_empty());
        assert_eq!(plan.notes.len(), 1);
    }
}
