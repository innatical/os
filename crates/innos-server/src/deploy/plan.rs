use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use serde::Serialize;

use super::{ServiceSpec, Kind, Placement, Source, Spec};
use crate::{services::policy::Policy, visits::sha256};

#[derive(Clone, Debug, Default)]
pub struct World {
    pub servers: Vec<Server>,
    pub services: BTreeMap<u64, Vec<Installed>>,
    pub listed: BTreeSet<u64>,
    pub backups: BTreeMap<String, Vec<Held>>,
    pub placed: BTreeMap<String, BTreeSet<u64>>,
    pub retired: BTreeSet<String>,
    pub revisions: BTreeMap<String, String>,
    pub secrets: BTreeMap<String, BTreeSet<String>>,
    pub accounts: BTreeMap<String, BTreeSet<String>>,
    pub locked: bool,
    pub hurry: BTreeSet<String>,
    pub writers: BTreeMap<String, u64>,
    pub numbers: BTreeMap<String, Numbers>,
    pub default_backups: Option<Policy>,
}

pub type Numbers = BTreeMap<u8, u64>;

pub fn numbers_on(numbers: Option<&Numbers>, server: u64) -> Vec<u8> {
    numbers
        .into_iter()
        .flatten()
        .filter(|(_, on)| **on == server)
        .map(|(number, _)| *number)
        .collect()
}

pub fn revision_on(revision: Option<&String>, numbers: Option<&Numbers>, server: u64) -> Option<String> {
    let revision = revision?;
    if numbers.is_none() {
        return Some(revision.clone());
    }
    let mine: Vec<String> = numbers_on(numbers, server)
        .iter()
        .map(u8::to_string)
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
}

#[derive(Clone, Debug)]
pub struct Installed {
    pub name: String,
    pub version: Option<String>,
    pub settings: Option<BTreeMap<String, String>>,
    pub background: bool,
    pub revision: Option<String>,
    pub status: String,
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
}

impl Step {
    pub fn service(&self) -> &str {
        match self {
            Step::Install { service, .. }
            | Step::Upgrade { service, .. }
            | Step::Configure { service, .. }
            | Step::Move { service, .. }
            | Step::Restore { service, .. }
            | Step::Remove { service, .. }
            | Step::Update { service, .. }
            | Step::Start { service, .. } => service,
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
            Step::Start { service, on } => format!("Start {service} on {}, which had stopped", name(on)),
            Step::Update { service, on, revision } => match revision {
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
}

pub fn plan(spec: &Spec, world: &World) -> Plan {
    let mut out = Plan::default();
    let mut load: BTreeMap<u64, usize> = world.services.iter().map(|(id, a)| (*id, a.len())).collect();
    for (service, wanted) in &spec.services {
        plan_service(service, wanted, world, &mut load, &mut out);
    }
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

fn installed<'a>(world: &'a World, server: u64, service: &str) -> Option<&'a Installed> {
    world.services.get(&server)?.iter().find(|a| a.name == service)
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

fn plan_service(
    service: &str,
    wanted: &ServiceSpec,
    world: &World,
    load: &mut BTreeMap<u64, usize>,
    out: &mut Plan,
) {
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
        return;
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
        return;
    }
    if wanted.on == Placement::Primary && !world.servers.iter().any(|s| s.primary) {
        note(
            out,
            "It's set to run on the primary, but no server is the primary.".into(),
        );
        return;
    }
    let eligible = |server: &Server| wanted.on.allows(server);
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
    let placed = world.placed.get(service);
    let mut holders = holders(world, service);
    let writer = world.writers.get(service).copied();
    holders.sort_by_key(|s| {
        (
            Some(s.id) != writer,
            !placed.is_some_and(|p| p.contains(&s.id)),
            !s.primary,
            s.temporary,
            s.id,
        )
    });
    let hurry = world.hurry.contains(service);
    let healing = |server: &Server| {
        !server.up
            && (hurry
                || wanted
                    .heal_after
                    .is_some_and(|after| server.offline_for >= after))
    };

    let mut kept: Vec<&Server> = Vec::new();
    let mut misplaced: Vec<&Server> = Vec::new();
    let mut lost: Vec<&Server> = Vec::new();
    for server in &holders {
        if !eligible(server) {
            if server.up {
                misplaced.push(server);
            }
        } else if healing(server) {
            lost.push(server);
        } else {
            kept.push(server);
        }
    }

    let available = world.servers.iter().filter(|s| s.up && eligible(s)).count()
        + kept.iter().filter(|s| !s.up).count();
    let copies = match wanted.stacks() {
        true => wanted.running().min(available.max(1)),
        false => wanted.running(),
    };
    let first_step = out.steps.len();
    let mut taken: BTreeSet<u64> = holders.iter().map(|s| s.id).collect();
    let pick = |taken: &mut BTreeSet<u64>, load: &mut BTreeMap<u64, usize>| {
        let chosen = world
            .servers
            .iter()
            .filter(|s| s.up && eligible(s) && !taken.contains(&s.id))
            .min_by_key(|s| {
                (
                    !s.primary,
                    s.temporary,
                    load.get(&s.id).copied().unwrap_or(0),
                    sha256(&format!("{service}:{}", s.id)),
                )
            })?
            .id;
        taken.insert(chosen);
        *load.entry(chosen).or_default() += 1;
        Some(chosen)
    };

    while kept.len() > copies {
        let Some(at) = kept.iter().rposition(|s| s.up && Some(s.id) != writer) else {
            break;
        };
        let extra = kept.remove(at);
        out.steps.push(Step::Remove {
            service: service.to_owned(),
            on: extra.id,
        });
    }
    let mut need = copies - kept.len().min(copies);

    for server in &misplaced {
        if need == 0 {
            out.steps.push(Step::Remove {
                service: service.to_owned(),
                on: server.id,
            });
            continue;
        }
        match pick(&mut taken, load) {
            Some(to) => {
                out.steps.push(Step::Move {
                    service: service.to_owned(),
                    from: server.id,
                    to,
                });
                need -= 1;
            }
            None => note(
                out,
                format!(
                    "It should move off {}, but no suitable server is online.",
                    server.name
                ),
            ),
        }
    }

    let standby = wanted.database.is_some() && copies > 1;
    for server in &lost {
        if need == 0 || standby {
            break;
        }
        let backup = world.backups.get(service).and_then(|held| {
            held.iter()
                .filter(|b| {
                    world
                        .servers
                        .iter()
                        .any(|s| s.id == b.server && s.up && eligible(s) && !taken.contains(&s.id))
                })
                .max_by_key(|b| b.created_at)
        });
        match backup {
            Some(backup) => {
                taken.insert(backup.server);
                *load.entry(backup.server).or_default() += 1;
                out.steps.push(Step::Restore {
                    service: service.to_owned(),
                    on: backup.server,
                    lost: server.id,
                    backup: backup.id.clone(),
                });
                need -= 1;
            }
            None if wanted.stateless() => {}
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
        let text = match wanted.heal_after {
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
        && let Some(text) = at_risk(wanted, wanted.backups.as_ref().unwrap_or(default))
    {
        note(out, text);
    }

    for placed in 0..need {
        match pick(&mut taken, load) {
            Some(on) => out.steps.push(Step::Install {
                service: service.to_owned(),
                on,
                version: wanted.version.clone(),
            }),
            None => {
                note(
                    out,
                    "There aren't enough suitable servers online for every copy.".into(),
                );
                if wanted.on == Placement::Any {
                    out.short = out.short.max(need - placed);
                }
                break;
            }
        }
    }

    let numbers = wanted.numbered.then(|| {
        let mut hosts: Vec<(u64, bool)> = kept
            .iter()
            .filter(|s| {
                !out.steps[first_step..].iter().any(
                    |step| matches!(step, Step::Remove { on, .. } if *on == s.id),
                )
            })
            .map(|s| (s.id, s.up))
            .collect();
        for step in &out.steps[first_step..] {
            if let Step::Install { on, .. } | Step::Move { to: on, .. } | Step::Restore { on, .. } =
                step
            {
                hosts.push((*on, true));
            }
        }
        number(
            world.numbers.get(service),
            wanted.running(),
            &hosts,
            wanted.stacks(),
        )
    });
    let background = wanted.kind == Kind::Background;
    let base = world.revisions.get(service);
    for server in kept.iter().filter(|s| s.up) {
        let Some(current) = installed(world, server.id, service) else {
            continue;
        };
        let revision = revision_on(base, numbers.as_ref(), server.id);
        let stale = revision.is_some() && current.revision != revision;
        if stale || current.background != background {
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
        out.steps[first_step..].sort_by_key(|step| match step {
            Step::Update { on, .. } | Step::Remove { on, .. } => !sheds(*on),
            _ => true,
        });
        out.numbers.insert(service.to_owned(), numbers);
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

fn number(had: Option<&Numbers>, copies: usize, hosts: &[(u64, bool)], stacks: bool) -> Numbers {
    let mut numbers: Numbers = had
        .into_iter()
        .flatten()
        .filter(|(number, on)| usize::from(**number) < copies && hosts.iter().any(|(id, _)| id == *on))
        .map(|(number, on)| (*number, *on))
        .collect();
    if !stacks {
        let mut seen = BTreeSet::new();
        numbers.retain(|_, on| seen.insert(*on));
    }
    let count = |numbers: &Numbers, id: u64| numbers.values().filter(|on| **on == id).count();
    let limit = if stacks { usize::MAX } else { 1 };
    for missing in (0..copies).filter_map(|n| u8::try_from(n).ok()) {
        if numbers.contains_key(&missing) {
            continue;
        }
        let Some((id, _)) = hosts
            .iter()
            .filter(|(id, _)| count(&numbers, *id) < limit)
            .min_by_key(|(id, up)| (!up, count(&numbers, *id), *id))
        else {
            break;
        };
        numbers.insert(missing, *id);
    }
    let up: Vec<u64> = hosts.iter().filter(|(_, up)| *up).map(|(id, _)| *id).collect();
    loop {
        let Some(&most) = up.iter().max_by_key(|id| (count(&numbers, **id), std::cmp::Reverse(**id))) else {
            break;
        };
        let Some(&least) = up.iter().min_by_key(|id| (count(&numbers, **id), **id)) else {
            break;
        };
        if count(&numbers, most) <= count(&numbers, least) + 1 {
            break;
        }
        let Some(moved) = numbers.iter().rev().find(|(_, on)| **on == most).map(|(n, _)| *n) else {
            break;
        };
        numbers.insert(moved, least);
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
        }
    }

    fn world() -> World {
        let mut beast = server(3, "beast");
        beast.primary = true;
        World {
            servers: vec![server(1, "tower"), server(2, "nas"), beast],
            listed: BTreeSet::from([1, 2, 3]),
            ..World::default()
        }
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
            installed.revision = revision_on(Some(&"r1".into()), Some(&had), id);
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
    fn numbered_copies_with_ports_keep_one_per_server() {
        let spec = parse_toml(
            "[services.web]\nimage = \"web\"\nport = 80\ncopies = 4\nnumbered = true",
        )
        .unwrap();
        let out = plan(&spec, &world());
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
