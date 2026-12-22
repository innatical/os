pub mod container;
pub mod git;
pub mod jobs;
pub mod plan;
pub mod run;
pub mod scale;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    databases::{Database, Engine},
    template,
};

pub use crate::databases::accounts::{Access, Rules};
pub use container::Container;
pub use jobs::JobSpec;

pub const MAX_COPIES: u8 = 5;
pub const MAX_SCALE: u8 = 20;
const DEFAULT_TARGET: u8 = 70;
const DEFAULT_HEAL: Duration = Duration::from_secs(10 * 60);
const STATELESS_HEAL: Duration = Duration::from_secs(60);
const DATABASE_TAKEOVER: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spec {
    pub services: BTreeMap<String, ServiceSpec>,
    pub servers: Option<crate::autoscale::Servers>,
    #[serde(default)]
    pub jobs: BTreeMap<String, JobSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServiceSpec {
    pub kind: Kind,
    pub source: Source,
    pub version: Option<String>,
    pub on: Placement,
    pub copies: u8,
    pub scale: Option<Scale>,
    pub local: bool,
    pub embed: bool,
    pub settings: BTreeMap<String, String>,
    pub heal_after: Option<Duration>,
    pub group: Option<String>,
    pub secrets: Vec<String>,
    pub domains: Vec<String>,
    pub database: Option<Database>,
    pub databases: BTreeMap<String, Grant>,
    #[serde(default)]
    pub synchronous: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached_by: Option<BTreeSet<String>>,
    #[serde(default)]
    pub tls: bool,
    #[serde(default)]
    pub numbered: bool,
    #[serde(default)]
    pub surge: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tailnet: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub logins: BTreeMap<String, Grant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scale {
    pub min: u8,
    pub max: u8,
    pub cpu: Option<u8>,
    pub memory: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub database: String,
    pub access: Access,
    #[serde(default, skip_serializing_if = "Rules::is_empty")]
    pub rules: Rules,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Shown,
    Background,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Source {
    Store(String),
    Container(Box<Container>),
    Database,
}

impl ServiceSpec {
    pub fn running(&self) -> usize {
        usize::from(self.copies)
    }

    pub fn stacks(&self) -> bool {
        self.numbered
            && self
                .container()
                .is_some_and(|c| c.port.is_none() && c.ports.is_empty())
    }

    pub fn stateless(&self) -> bool {
        self.container().is_some_and(|c| c.volumes.is_empty())
    }

    pub fn container(&self) -> Option<&Container> {
        match &self.source {
            Source::Container(container) => Some(container),
            _ => None,
        }
    }

    pub fn from_repo(&self) -> bool {
        self.container().is_some_and(Container::from_repo)
    }

    pub fn port(&self) -> Option<u16> {
        self.container().and_then(|c| c.port)
    }
}

impl Spec {
    pub fn users(&self) -> impl Iterator<Item = (&String, &[String], &BTreeMap<String, Grant>)> {
        self.services
            .iter()
            .map(|(name, s)| (name, s.secrets.as_slice(), &s.databases))
            .chain(
                self.jobs
                    .iter()
                    .map(|(name, j)| (name, j.secrets.as_slice(), &j.databases)),
            )
    }

    pub fn reachers(&self, target: &str) -> Option<BTreeSet<String>> {
        let service = self.services.get(target)?;
        if service.database.is_some() {
            return Some(
                self.users()
                    .filter(|(_, _, databases)| databases.contains_key(target))
                    .map(|(name, _, _)| name.clone())
                    .collect(),
            );
        }
        service.reached_by.clone()
    }

    pub fn scaled(mut self, counts: &BTreeMap<String, u8>) -> Self {
        for (name, service) in &mut self.services {
            if let Some(scale) = service.scale {
                let count = counts.get(name).copied().unwrap_or(scale.min);
                service.copies = count.clamp(scale.min, scale.max);
            }
        }
        self
    }

    pub fn group(&self, name: &str) -> Option<String> {
        self.services.get(name)?.group.clone()
    }

    pub fn logins(&self, server: &str) -> BTreeMap<String, Grant> {
        let sql = self
            .services
            .get(server)
            .and_then(|db| db.database.as_ref())
            .is_some_and(|db| db.engine != Engine::Redis);
        let own = self
            .services
            .get(server)
            .into_iter()
            .flat_map(|db| db.logins.clone());
        self.users()
            .filter(|_| sql)
            .filter_map(|(name, _, databases)| Some((name.clone(), databases.get(server)?.clone())))
            .chain(own.filter(|_| sql))
            .collect()
    }

    pub fn routes(&self) -> BTreeMap<String, String> {
        self.services
            .iter()
            .flat_map(|(name, service)| service.domains.iter().map(|d| (d.clone(), name.clone())))
            .collect()
    }

    pub fn from_repo(&self) -> Vec<&str> {
        self.services
            .iter()
            .filter(|(_, service)| service.from_repo())
            .map(|(name, _)| name.as_str())
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Placement {
    Any,
    Primary,
    Servers(Vec<String>),
}

impl Placement {
    pub fn allows(&self, server: &plan::Server) -> bool {
        match self {
            Placement::Any => !server.entry_only && !server.draining,
            Placement::Primary => server.primary,
            Placement::Servers(names) => names
                .iter()
                .any(|n| *n == server.name || *n == server.id.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Problem {
    pub service: Option<String>,
    pub message: String,
}

impl Problem {
    fn file(message: impl Into<String>) -> Self {
        Self {
            service: None,
            message: message.into(),
        }
    }

    fn service(service: &str, message: impl Into<String>) -> Self {
        Self {
            service: Some(service.to_owned()),
            message: message.into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    services: BTreeMap<String, RawService>,
    #[serde(default)]
    databases: BTreeMap<String, RawDatabase>,
    #[serde(default)]
    jobs: BTreeMap<String, jobs::RawJob>,
    servers: Option<crate::autoscale::RawServers>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDatabase {
    engine: String,
    version: Option<toml::Value>,
    on: Option<RawPlacement>,
    copies: Option<u8>,
    heal_after: Option<String>,
    group: Option<String>,
    synchronous: Option<bool>,
    #[serde(default)]
    settings: BTreeMap<String, toml::Value>,
    tls: Option<bool>,
    #[serde(default)]
    tailnet: bool,
    #[serde(default)]
    logins: BTreeMap<String, RawGrant>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawService {
    from: Option<String>,
    #[serde(default)]
    background: bool,
    version: Option<String>,
    on: Option<RawPlacement>,
    copies: Option<RawCopies>,
    #[serde(default)]
    local: bool,
    #[serde(default)]
    embed: bool,
    #[serde(default)]
    settings: BTreeMap<String, toml::Value>,
    heal_after: Option<String>,
    group: Option<String>,
    #[serde(default)]
    secrets: Vec<String>,
    #[serde(default)]
    domains: Vec<String>,
    #[serde(default)]
    databases: RawUses,
    image: Option<String>,
    build: Option<container::RawBuild>,
    command: Option<container::Command>,
    entrypoint: Option<container::Command>,
    workdir: Option<String>,
    user: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, toml::Value>,
    port: Option<u16>,
    #[serde(default)]
    ports: Vec<u16>,
    #[serde(default)]
    volumes: BTreeMap<String, String>,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    tmpfs: Vec<String>,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    init: bool,
    health: Option<container::RawHealth>,
    stop_signal: Option<String>,
    stop_timeout: Option<String>,
    memory: Option<toml::Value>,
    cpus: Option<toml::Value>,
    shm: Option<toml::Value>,
    registry: Option<container::Registry>,
    capabilities: Option<Vec<String>>,
    reached_by: Option<Vec<String>>,
    #[serde(default)]
    numbered: bool,
    surge: Option<bool>,
}

impl RawService {
    fn split(self) -> (Self, container::Raw) {
        let container = container::Raw {
            image: self.image,
            build: self.build,
            command: self.command,
            entrypoint: self.entrypoint,
            workdir: self.workdir,
            user: self.user,
            env: self.env,
            port: self.port,
            ports: self.ports,
            volumes: self.volumes,
            files: self.files,
            tmpfs: self.tmpfs,
            read_only: self.read_only,
            init: self.init,
            health: self.health,
            stop_signal: self.stop_signal,
            stop_timeout: self.stop_timeout,
            memory: self.memory,
            cpus: self.cpus,
            shm: self.shm,
            registry: self.registry,
            capabilities: self.capabilities,
        };
        let rest = Self {
            from: self.from,
            background: self.background,
            version: self.version,
            on: self.on,
            copies: self.copies,
            local: self.local,
            embed: self.embed,
            settings: self.settings,
            heal_after: self.heal_after,
            group: self.group,
            secrets: self.secrets,
            domains: self.domains,
            databases: self.databases,
            reached_by: self.reached_by,
            numbered: self.numbered,
            surge: self.surge,
            ..Self::default()
        };
        (rest, container)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RawUses {
    List(Vec<String>),
    Named(BTreeMap<String, RawGrant>),
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RawGrant {
    Name(String),
    Full(RawGrantFull),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawGrantFull {
    name: Option<String>,
    access: Option<String>,
    #[serde(default)]
    hide: Vec<String>,
    #[serde(default)]
    hide_columns: BTreeMap<String, Vec<String>>,
    connections: Option<i64>,
    statement_timeout: Option<String>,
}

impl Default for RawUses {
    fn default() -> Self {
        Self::List(Vec::new())
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawCopies {
    Fixed(u8),
    Range(RawScale),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScale {
    min: Option<u8>,
    max: u8,
    cpu: Option<toml::Value>,
    memory: Option<toml::Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RawPlacement {
    One(String),
    Many(Vec<String>),
}

pub fn parse_toml(text: &str) -> Result<Spec, Vec<Problem>> {
    let file: File = toml::from_str(text).map_err(|error| vec![Problem::file(error.message())])?;
    let mut problems = Vec::new();
    let mut services = BTreeMap::new();
    for (name, raw) in file.services {
        match check(&name, raw) {
            Ok(service) => {
                services.insert(name, service);
            }
            Err(mut found) => problems.append(&mut found),
        }
    }
    for (name, raw) in file.databases {
        if services.contains_key(&name) {
            problems.push(Problem::service(
                &name,
                "A database can't share a name with a service.",
            ));
            continue;
        }
        match check_database(&name, raw) {
            Ok(service) => {
                services.insert(name, service);
            }
            Err(mut found) => problems.append(&mut found),
        }
    }
    let mut jobs = BTreeMap::new();
    for (name, raw) in file.jobs {
        if services.contains_key(&name) {
            problems.push(Problem::service(
                &name,
                "A job can't share a name with a service or database.",
            ));
            continue;
        }
        match jobs::check(&name, raw, &services) {
            Ok(job) => {
                jobs.insert(name, job);
            }
            Err(mut found) => problems.append(&mut found),
        }
    }
    for (db, service) in &services {
        for login in service.logins.keys() {
            let user = services
                .iter()
                .any(|(name, s)| s.databases.contains_key(db) && name == login)
                || jobs.iter().any(|(name, j)| j.databases.contains_key(db) && name == login);
            if user {
                problems.push(Problem::service(
                    db,
                    format!("{login} already uses this database, so give the login another name."),
                ));
            }
        }
    }
    let users = services
        .iter()
        .map(|(name, s)| (name, s.database.is_some(), &s.databases))
        .chain(jobs.iter().map(|(name, j)| (name, false, &j.databases)));
    for (name, is_database, databases) in users {
        for (used, grant) in databases {
            match services.get(used) {
                Some(other)
                    if !is_database
                        && let Some(db) = &other.database =>
                {
                    if let Some(message) = grant_problem(db.engine, name, grant) {
                        problems.push(Problem::service(name, message));
                    }
                    let owner = services
                        .get(&grant.database)
                        .and_then(|o| o.databases.get(used))
                        .filter(|_| grant.database != *name);
                    if db.engine != Engine::Redis
                        && let Some(theirs) = owner
                        && (theirs.database != grant.database || theirs.access != Access::Full)
                    {
                        problems.push(Problem::service(
                            &grant.database,
                            format!(
                                "{name} uses a database called {db} in {used}, which shares this service's name. Use it with full access, or give the database another name.",
                                db = grant.database
                            ),
                        ));
                    }
                }
                Some(_) if is_database => problems.push(Problem::service(
                    name,
                    "A database can't use other databases.",
                )),
                Some(_) => problems.push(Problem::service(
                    name,
                    format!("{used} isn't a database. List databases from [databases]."),
                )),
                None => problems.push(Problem::service(
                    name,
                    format!("There's no database called {used} in the deploy file."),
                )),
            }
        }
    }
    for (name, service) in &services {
        for reacher in service.reached_by.iter().flatten() {
            if !services.contains_key(reacher) && !jobs.contains_key(reacher) {
                problems.push(Problem::service(
                    name,
                    format!("There's no service called {reacher} in the deploy file."),
                ));
            }
        }
    }
    let mut claimed: BTreeMap<&String, &String> = BTreeMap::new();
    for (name, service) in &services {
        for domain in &service.domains {
            if let Some(other) = claimed.insert(domain, name) {
                problems.push(Problem::service(
                    name,
                    format!("{domain} is already used by {other}."),
                ));
            }
        }
    }
    let servers = file
        .servers
        .and_then(|raw| match crate::autoscale::check(raw) {
            Ok(servers) => Some(servers),
            Err(found) => {
                problems.extend(found.into_iter().map(Problem::file));
                None
            }
        });
    if problems.is_empty() {
        Ok(Spec {
            services,
            servers,
            jobs,
        })
    } else {
        Err(problems)
    }
}

fn check(name: &str, raw: RawService) -> Result<ServiceSpec, Vec<Problem>> {
    let kind = if raw.background {
        Kind::Background
    } else {
        Kind::Shown
    };
    let mut problems = Vec::new();
    let mut problem = |message: &str| problems.push(Problem::service(name, message));
    if !crate::services::valid_name(name) {
        problem("Use lowercase letters, numbers and hyphens for the service's name.");
    }
    let (raw, container) = raw.split();
    let container_portless = container.port.is_none() && container.ports.is_empty();
    let mut secrets = raw.secrets.clone();
    secrets.sort();
    secrets.dedup();
    let source = match raw.from {
        Some(_) if !container.is_empty() => {
            problem(
                "Store services are set up by the store. Use settings to change them, or drop from to run your own image.",
            );
            None
        }
        Some(from) => match from.strip_prefix("store:") {
            Some(id) if crate::services::valid_name(id) => Some(Source::Store(id.to_owned())),
            _ => {
                problem("Set from to a store service, like \"store:immich\".");
                None
            }
        },
        None => container
            .check(&secrets, &mut problem)
            .map(|c| Source::Container(Box::new(c))),
    };
    if let Some(version) = &raw.version
        && !template::valid_version(version)
    {
        problem("That version isn't valid.");
    }
    if raw.version.is_some() && !matches!(source, Some(Source::Store(_))) {
        problem(
            "Versions only apply to store services. Put the tag in image, like \"nginx:1.27\".",
        );
    }
    if !raw.settings.is_empty() && !matches!(source, Some(Source::Store(_))) {
        problem("Settings only apply to store services. Use env for your own services.");
    }
    let on = placement(raw.on, &mut problem);
    let (copies, scale) = match raw.copies {
        None => (1, None),
        Some(RawCopies::Fixed(copies)) if raw.numbered => {
            if !(1..=MAX_SCALE).contains(&copies) {
                problem("Run between 1 and 20 numbered copies.");
            }
            (copies, None)
        }
        Some(RawCopies::Fixed(copies)) => {
            if !(1..=MAX_COPIES).contains(&copies) {
                problem("Run between 1 and 5 copies.");
            }
            (copies, None)
        }
        Some(RawCopies::Range(_)) if raw.numbered => {
            problem("Numbered copies need a fixed count, since each copy keeps its number.");
            (1, None)
        }
        Some(RawCopies::Range(range)) => {
            let scale = scale(range, &mut problem);
            if !matches!(source, Some(Source::Container(_))) {
                problem("Only your own services can change their copies on their own.");
            }
            (scale.min, Some(scale))
        }
    };
    if raw.numbered && !matches!(source, Some(Source::Container(_))) {
        problem("Only your own services can number their copies.");
    }
    if !raw.numbered
        && let Some(Source::Container(c)) = &source
        && c.env.values().any(|v| {
            v.contains(&format!("${{{}}}", container::COPY))
                || v.contains(&format!("${{{}}}", container::COPIES))
        })
    {
        problem("Set numbered = true to use INNOS_COPY or INNOS_COPIES.");
    }
    let stacks = raw.numbered && container_portless;
    let stateless = matches!(&source, Some(Source::Container(c)) if c.volumes.is_empty());
    if raw.surge == Some(true) && !stateless {
        problem("Only your own services without volumes can start a new copy before stopping the old one.");
    }
    if raw.surge == Some(true) && raw.numbered {
        problem("Numbered copies stop before they start again, so a number never runs twice.");
    }
    if let Placement::Servers(servers) = &on
        && !stacks
        && servers.len() < usize::from(copies)
    {
        problem("List at least as many servers in on as copies.");
    }
    let mut settings = BTreeMap::new();
    for (key, value) in raw.settings {
        let value = match value {
            toml::Value::String(text) => text,
            toml::Value::Integer(n) => n.to_string(),
            toml::Value::Float(n) => n.to_string(),
            toml::Value::Boolean(b) => b.to_string(),
            _ => {
                problem("Settings are plain values, like text, numbers or true and false.");
                continue;
            }
        };
        if !template::valid_setting(&key, &value) {
            problem(&format!("The setting {key} isn't valid."));
        }
        settings.insert(key, value);
    }
    let heal_after = match raw.heal_after.as_deref() {
        None if matches!(&source, Some(Source::Container(c)) if c.volumes.is_empty()) => {
            Some(STATELESS_HEAL)
        }
        None => Some(DEFAULT_HEAL),
        Some("never") => None,
        Some(text) => match duration(text) {
            Some(after) if after >= Duration::from_secs(60) => Some(after),
            _ => {
                problem(
                    "Set heal_after to a time like \"10m\" or \"1h\" (at least a minute), or \"never\".",
                );
                None
            }
        },
    };
    if let Some(group) = &raw.group
        && !crate::services::valid_name(group)
    {
        problem("Use lowercase letters, numbers and hyphens for the group.");
    }
    if !raw.secrets.is_empty() && matches!(source, Some(Source::Store(_))) {
        problem("Secrets only apply to your own services. Store services take settings instead.");
    }
    for secret in &raw.secrets {
        if !valid_secret(secret) {
            problem(&format!(
                "The secret {secret} isn't a valid name. Use capital letters, numbers and underscores."
            ));
        }
    }
    let mut domains: Vec<String> = raw
        .domains
        .iter()
        .map(|d| d.trim().to_lowercase())
        .collect();
    for domain in &domains {
        if !valid_domain(domain) {
            problem(&format!(
                "{domain} isn't a domain name, like app.example.com."
            ));
        }
    }
    domains.sort();
    domains.dedup();
    let databases = uses(name, raw.databases, &mut problem);
    if !databases.is_empty() && matches!(source, Some(Source::Store(_))) {
        problem("Only your own services can use databases.");
    }
    match source {
        Some(source) if problems.is_empty() => Ok(ServiceSpec {
            kind,
            source,
            version: raw.version,
            on,
            copies,
            scale,
            local: raw.local,
            embed: raw.embed,
            settings,
            heal_after,
            group: raw.group,
            secrets,
            domains,
            database: None,
            databases,
            synchronous: false,
            reached_by: raw.reached_by.map(|names| names.into_iter().collect()),
            tls: false,
            numbered: raw.numbered,
            surge: stateless && !raw.numbered && raw.surge != Some(false),
            tailnet: false,
            logins: BTreeMap::new(),
        }),
        _ => Err(problems),
    }
}

pub(super) fn placement(raw: Option<RawPlacement>, problem: &mut impl FnMut(&str)) -> Placement {
    match raw {
        None => Placement::Any,
        Some(RawPlacement::One(one)) if one == "any" => Placement::Any,
        Some(RawPlacement::One(one)) if one == "primary" => Placement::Primary,
        Some(RawPlacement::One(one)) => Placement::Servers(vec![one]),
        Some(RawPlacement::Many(many)) if many.is_empty() => {
            problem("List at least one server in on.");
            Placement::Any
        }
        Some(RawPlacement::Many(many)) => Placement::Servers(many),
    }
}

pub(super) fn uses(
    name: &str,
    raw: RawUses,
    problem: &mut impl FnMut(&str),
) -> BTreeMap<String, Grant> {
    let own = |database: Option<String>, access| Grant {
        database: database.unwrap_or_else(|| name.to_owned()),
        access,
        rules: Rules::default(),
    };
    let databases: BTreeMap<String, Grant> = match raw {
        RawUses::List(list) => list
            .into_iter()
            .map(|db| (db, own(None, Access::Full)))
            .collect(),
        RawUses::Named(named) => named
            .into_iter()
            .map(|(db, grant)| {
                let grant = match grant {
                    RawGrant::Name(database) => own(Some(database), Access::Full),
                    RawGrant::Full(full) => {
                        let access = match full.access.as_deref() {
                            None | Some("full") => Access::Full,
                            Some("read") => Access::Read,
                            Some(_) => {
                                problem("Set access to \"full\" or \"read\".");
                                Access::Full
                            }
                        };
                        let rules = grant_rules(full.hide, full.hide_columns, full.connections, full.statement_timeout, problem);
                        Grant { rules, ..own(full.name, access) }
                    }
                };
                (db, grant)
            })
            .collect(),
    };
    for used in databases.keys() {
        if !crate::services::valid_name(used) {
            problem(&format!("{used} isn't a valid database name."));
        }
    }
    databases
}

fn grant_rules(
    hide: Vec<String>,
    hide_columns: BTreeMap<String, Vec<String>>,
    connections: Option<i64>,
    statement_timeout: Option<String>,
    problem: &mut impl FnMut(&str),
) -> Rules {
    use crate::databases::accounts::{LONGEST_STATEMENT, MOST_CONNECTIONS, valid_identifier, valid_table};
    for table in hide.iter().chain(hide_columns.keys()) {
        if !valid_table(table) {
            problem(&format!(
                "{table} isn't a table name. Use a name like \"sessions\" or \"billing.invoices\" with letters, numbers and underscores."
            ));
        }
    }
    for (table, columns) in &hide_columns {
        if columns.is_empty() {
            problem(&format!("List the columns to hide in {table}, or take it out of hide_columns."));
        }
        if hide.iter().any(|t| crate::databases::accounts::qualified(t) == crate::databases::accounts::qualified(table)) {
            problem(&format!("{table} is already hidden, so take it out of hide_columns."));
        }
        for column in columns {
            if !valid_identifier(column) {
                problem(&format!("{column} isn't a column name. Use letters, numbers and underscores."));
            }
        }
    }
    let connections = connections.and_then(|n| match u32::try_from(n) {
        Ok(n) if (1..=MOST_CONNECTIONS).contains(&n) => Some(n),
        _ => {
            problem(&format!("Set connections between 1 and {MOST_CONNECTIONS}."));
            None
        }
    });
    let statement_timeout = statement_timeout.and_then(|text| {
        match duration(&text).map(|d| d.as_secs()).filter(|s| (1..=LONGEST_STATEMENT).contains(s)) {
            Some(seconds) => Some(seconds),
            None => {
                problem("Set statement_timeout to a time like \"30s\" or \"5m\", up to a day.");
                None
            }
        }
    });
    Rules {
        hide: hide.into_iter().collect(),
        hide_columns: hide_columns
            .into_iter()
            .map(|(table, columns)| (table, columns.into_iter().collect()))
            .collect(),
        connections,
        statement_timeout,
    }
}

fn scale(raw: RawScale, problem: &mut impl FnMut(&str)) -> Scale {
    let min = raw.min.unwrap_or(1);
    if min < 1 || raw.max > MAX_SCALE || min >= raw.max {
        problem(
            "Set copies to a range like { min = 1, max = 5 }, with max above min and at most 20.",
        );
    }
    let mut target = |value: Option<toml::Value>, what: &str| {
        let value = value?;
        let percent = match &value {
            toml::Value::Integer(n) => u8::try_from(*n).ok(),
            toml::Value::String(text) => text
                .trim()
                .strip_suffix('%')
                .and_then(|n| n.trim().parse().ok()),
            _ => None,
        };
        match percent {
            Some(percent @ 10..=95) => Some(percent),
            _ => {
                problem(&format!(
                    "Set {what} to a percentage between 10% and 95%, like \"70%\"."
                ));
                None
            }
        }
    };
    let cpu = target(raw.cpu, "cpu");
    let memory = target(raw.memory, "memory");
    Scale {
        min: min.max(1),
        max: raw.max.max(min.max(1)),
        cpu: cpu.or(memory.is_none().then_some(DEFAULT_TARGET)),
        memory,
    }
}

fn check_database(name: &str, raw: RawDatabase) -> Result<ServiceSpec, Vec<Problem>> {
    let mut problems = Vec::new();
    let Some(engine) = Engine::parse(&raw.engine) else {
        return Err(vec![Problem::service(
            name,
            "Set engine to \"postgres\", \"mysql\" or \"redis\".",
        )]);
    };
    let version = match raw.version {
        None => engine.default_version().to_owned(),
        Some(toml::Value::String(text)) => text,
        Some(toml::Value::Integer(n)) => n.to_string(),
        Some(toml::Value::Float(n)) => n.to_string(),
        Some(_) => String::new(),
    };
    let database = Database { engine, version };
    if database.image().is_none() {
        problems.push(Problem::service(
            name,
            format!(
                "{} {} isn't available. Use {}.",
                engine.name(),
                database.version,
                engine.versions().join(" or ")
            ),
        ));
    }
    let copies = raw.copies.unwrap_or(1);
    if !(1..=2).contains(&copies) {
        problems.push(Problem::service(
            name,
            "Run 1 copy, or 2 for a standby that takes over.",
        ));
    }
    let heal_after = match raw.heal_after.as_deref() {
        None if copies > 1 => Some(DATABASE_TAKEOVER),
        None | Some("never") => None,
        Some(text) => match duration(text) {
            Some(after) if after >= Duration::from_secs(10) => Some(after),
            _ => {
                problems.push(Problem::service(
                    name,
                    "Set heal_after to a time like \"30s\" or \"5m\" (at least 10 seconds), or \"never\".",
                ));
                None
            }
        },
    };
    let mut tuned = BTreeMap::new();
    for (key, value) in raw.settings {
        if engine != Engine::Postgres {
            problems.push(Problem::service(name, "Only Postgres takes settings."));
            break;
        }
        let value = match value {
            toml::Value::String(text) => text,
            toml::Value::Integer(n) => n.to_string(),
            toml::Value::Float(n) => n.to_string(),
            toml::Value::Boolean(b) => if b { "on" } else { "off" }.to_owned(),
            _ => String::new(),
        };
        match crate::databases::setting_problem(&key, &value) {
            Some(problem) => problems.push(Problem::service(name, problem)),
            None => {
                tuned.insert(key, value);
            }
        }
    }
    let tls = raw.tls.unwrap_or(engine == Engine::Postgres);
    if tls && engine != Engine::Postgres {
        problems.push(Problem::service(
            name,
            "Only Postgres connections use TLS so far. Remove tls.",
        ));
    }
    let mut secrets = engine.secrets();
    if tls {
        secrets.extend([
            crate::databases::tls::CERT.to_owned(),
            crate::databases::tls::KEY.to_owned(),
        ]);
    }
    let synchronous = raw.synchronous.unwrap_or(false);
    if synchronous && engine != Engine::Postgres {
        problems.push(Problem::service(
            name,
            "Only Postgres can wait for its standby. Remove synchronous.",
        ));
    }
    if synchronous && copies < 2 {
        problems.push(Problem::service(
            name,
            "Set copies = 2 so there's a standby to wait for.",
        ));
    }
    if raw.tailnet && engine == Engine::Redis {
        problems.push(Problem::service(
            name,
            "Only Postgres and MySQL can open on the tailnet so far. Remove tailnet.",
        ));
    }
    if !raw.logins.is_empty() && engine == Engine::Redis {
        problems.push(Problem::service(
            name,
            "Redis has one shared password, so it can't have its own logins. Remove logins.",
        ));
    }
    let mut logins = BTreeMap::new();
    for (login, grant) in raw.logins {
        let mut problem = |message: &str| problems.push(Problem::service(name, format!("The login {login}: {message}")));
        let named = match &grant {
            RawGrant::Name(_) => true,
            RawGrant::Full(full) => full.name.is_some(),
        };
        if !named {
            problem("Say which database it opens, like { name = \"shop\", access = \"read\" }.");
            continue;
        }
        if !crate::services::valid_name(&login) {
            problem("Use lowercase letters, numbers and hyphens for its name.");
            continue;
        }
        let granted = uses(&login, RawUses::Named(BTreeMap::from([(name.to_owned(), grant)])), &mut problem);
        if let Some(grant) = granted.into_values().next() {
            if let Some(message) = grant_problem(engine, &login, &grant) {
                problem(&message);
            }
            logins.insert(login, grant);
        }
    }
    let service = RawService {
        image: Some(database.image().unwrap_or("none").to_owned()),
        on: raw.on,
        copies: Some(RawCopies::Fixed(copies.clamp(1, MAX_COPIES))),
        heal_after: Some("never".into()),
        group: raw.group,
        secrets,
        background: true,
        ..RawService::default()
    };
    match check(name, service) {
        Ok(service) if problems.is_empty() => Ok(ServiceSpec {
            source: Source::Database,
            heal_after,
            database: Some(database),
            synchronous,
            settings: tuned,
            tls,
            surge: false,
            tailnet: raw.tailnet,
            logins,
            ..service
        }),
        Ok(_) => Err(problems),
        Err(mut found) => {
            problems.append(&mut found);
            Err(problems)
        }
    }
}

fn grant_problem(engine: Engine, service: &str, grant: &Grant) -> Option<String> {
    let database = &grant.database;
    if engine == Engine::Redis {
        return (database != service || grant.access != Access::Full || !grant.rules.is_empty())
            .then(|| {
                "Redis is shared by every service that uses it, so list it without a name, access or limits."
                    .into()
            });
    }
    if engine != Engine::Postgres && (grant.rules.hides() || grant.rules.statement_timeout.is_some()) {
        return Some("hide, hide_columns and statement_timeout only work with Postgres.".into());
    }
    if grant.rules.hides() && grant.access != Access::Read {
        return Some("hide and hide_columns only go with access = \"read\", since full access can change what it reads.".into());
    }
    let longest = if engine == Engine::Mysql { 32 } else { 63 };
    if !crate::services::valid_name(database) || database.len() > longest {
        return Some(format!(
            "{database} can't name a database. Use lowercase letters, numbers and hyphens, up to {longest}."
        ));
    }
    if service.len() > longest {
        return Some(format!(
            "{} logins can be at most {longest} letters, so give this service a shorter name.",
            engine.name()
        ));
    }
    if crate::databases::RESERVED.contains(&service) {
        return Some(format!(
            "{} keeps the name {service} for itself, so rename this service to use it.",
            engine.name()
        ));
    }
    crate::databases::RESERVED.contains(&database.as_str()).then(|| {
        format!(
            "{} can't have a database called {database}. Pick another name, like databases = {{ db = \"{service}-data\" }}.",
            engine.name()
        )
    })
}

pub fn valid_domain(domain: &str) -> bool {
    let labels: Vec<&str> = domain.split('.').collect();
    (4..=253).contains(&domain.len())
        && labels.len() >= 2
        && domain.parse::<std::net::IpAddr>().is_err()
        && labels.iter().all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && labels
            .last()
            .is_some_and(|tld| tld.bytes().any(|b| b.is_ascii_lowercase()))
}

pub fn valid_secret(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

pub(crate) fn duration(text: &str) -> Option<Duration> {
    let split = text.find(|c: char| !c.is_ascii_digit())?;
    let (number, unit) = text.split_at(split);
    let number: u64 = number.parse().ok()?;
    let seconds = match unit {
        "s" => number,
        "m" => number.checked_mul(60)?,
        "h" => number.checked_mul(60 * 60)?,
        "d" => number.checked_mul(24 * 60 * 60)?,
        _ => return None,
    };
    Some(Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn databases_open_on_the_tailnet_with_their_own_logins() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"
            tailnet = true
            logins = { analyst = { name = "shop", access = "read", hide = ["sessions"], connections = 3 }, admin = "shop" }

            [services.api]
            background = true
            image = "ghcr.io/acme/api:1"
            databases = { main = "shop" }
            "#,
        )
        .unwrap();
        let main = &spec.services["main"];
        assert!(main.tailnet);
        let logins = spec.logins("main");
        assert_eq!(logins.len(), 3);
        assert_eq!(logins["analyst"].access, Access::Read);
        assert_eq!(logins["analyst"].database, "shop");
        assert_eq!(logins["analyst"].rules.connections, Some(3));
        assert_eq!(logins["admin"].access, Access::Full);
        assert!(!spec.users().any(|(name, _, _)| name == "analyst"));

        let about = |text: &str| -> Vec<String> {
            parse_toml(text)
                .err()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.message)
                .collect()
        };
        assert!(about("[databases.c]\nengine = \"redis\"\ntailnet = true")[0].contains("Only Postgres and MySQL"));
        assert!(about("[databases.c]\nengine = \"redis\"\nlogins = { a = \"x\" }")[0].contains("can't have its own logins"));
        assert!(about("[databases.m]\nengine = \"postgres\"\nlogins = { a = { access = \"read\" } }")[0].contains("Say which database"));
        assert!(about("[databases.m]\nengine = \"postgres\"\nlogins = { a = { name = \"shop\", hide = [\"x\"] } }")[0].contains("only go with access"));
        assert!(about("[databases.m]\nengine = \"postgres\"\nlogins = { Bad = \"shop\" }")[0].contains("lowercase letters"));
        assert!(
            about("[databases.m]\nengine = \"postgres\"\nlogins = { api = \"shop\" }\n[services.api]\nbackground = true\nimage = \"a\"\ndatabases = [\"m\"]")
                .iter()
                .any(|p| p.contains("api already uses this database"))
        );
    }

    #[test]
    fn reads_limits_on_a_database_login() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"

            [services.reports]
            background = true
            image = "ghcr.io/acme/reports:1"
            databases = { main = { name = "shop", access = "read", hide = ["sessions", "billing.cards"], hide_columns = { settings = ["api_key", "token"] }, connections = 5, statement_timeout = "30s" } }
            "#,
        )
        .unwrap();
        let rules = &spec.services["reports"].databases["main"].rules;
        assert_eq!(rules.hide, BTreeSet::from(["sessions".to_owned(), "billing.cards".to_owned()]));
        assert_eq!(rules.hide_columns["settings"].len(), 2);
        assert_eq!(rules.connections, Some(5));
        assert_eq!(rules.statement_timeout, Some(30));

        let about = |grant: &str, engine: &str| -> Vec<String> {
            parse_toml(&format!(
                "[databases.main]\nengine = \"{engine}\"\n[services.r]\nbackground = true\nimage = \"r\"\ndatabases = {{ main = {grant} }}"
            ))
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.message)
            .collect()
        };
        assert!(about(r#"{ access = "read", connections = 5, statement_timeout = "1m" }"#, "postgres").is_empty());
        assert!(about(r#"{ connections = 5 }"#, "mysql").is_empty());
        assert!(about(r#"{ hide = ["sessions"] }"#, "postgres")[0].contains("only go with access = \"read\""));
        assert!(about(r#"{ access = "read", hide = ["sessions"] }"#, "mysql")[0].contains("only work with Postgres"));
        assert!(about(r#"{ access = "read", hide = ["drop table x"] }"#, "postgres")[0].contains("isn't a table name"));
        assert!(about(r#"{ access = "read", hide_columns = { t = ["a-b"] } }"#, "postgres")[0].contains("isn't a column name"));
        assert!(about(r#"{ access = "read", hide = ["t"], hide_columns = { t = ["a"] } }"#, "postgres")[0].contains("already hidden"));
        assert!(about(r#"{ connections = 0 }"#, "postgres")[0].contains("Set connections"));
        assert!(about(r#"{ statement_timeout = "2d" }"#, "postgres")[0].contains("Set statement_timeout"));
        assert!(about(r#"{ connections = 5 }"#, "redis")[0].contains("Redis is shared"));
    }

    #[test]
    fn databases_are_services_the_os_writes_itself() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"
            copies = 2

            [databases.cache]
            engine = "redis"

            [services.api]
            background = true
            image = "ghcr.io/acme/api:1"
            databases = ["main", "cache"]
            "#,
        )
        .unwrap();
        let main = &spec.services["main"];
        let db = main.database.as_ref().unwrap();
        assert_eq!((db.engine, db.version.as_str()), (Engine::Postgres, "18"));
        assert_eq!(main.secrets, ["PASSWORD", "TLS_CERT", "TLS_KEY"].map(str::to_owned));
        assert!(main.tls);
        assert!(!spec.services["cache"].tls);
        assert_eq!(main.heal_after, Some(DATABASE_TAKEOVER));
        assert_eq!(main.source, Source::Database);
        assert!(main.container().is_none());
        assert_eq!(spec.services["cache"].heal_after, None);
        let own = Grant {
            database: "api".into(),
            access: Access::Full,
            rules: Rules::default(),
        };
        assert_eq!(
            spec.services["api"].databases,
            BTreeMap::from([
                ("cache".to_owned(), own.clone()),
                ("main".to_owned(), own.clone())
            ])
        );
        assert_eq!(
            spec.logins("main"),
            BTreeMap::from([("api".to_owned(), own)])
        );
        assert!(spec.logins("cache").is_empty());
    }

    #[test]
    fn services_share_a_database_server_with_their_own_accounts() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"

            [databases.cache]
            engine = "redis"

            [services.api]
            background = true
            image = "api"
            databases = ["main", "cache"]

            [services.worker]
            background = true
            image = "worker"
            databases = { main = "shop" }

            [services.reports]
            background = true
            image = "reports"
            databases = { main = { name = "shop", access = "read" } }

            [services.shop]
            background = true
            image = "shop"
            databases = ["main"]

            [services.billing]
            background = true
            image = "billing"
            databases = ["main"]
            "#,
        )
        .unwrap();
        let logins = spec.logins("main");
        assert_eq!(logins.len(), 5);
        assert_eq!(logins["worker"].database, "shop");
        assert_eq!(logins["worker"].access, Access::Full);
        assert_eq!(logins["reports"].access, Access::Read);
        assert_eq!(logins["billing"].database, "billing");

        let clash = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"

            [services.api]
            background = true
            image = "api"
            databases = { main = "billing" }

            [services.billing]
            background = true
            image = "billing"
            databases = { main = { name = "billing", access = "read" } }
            "#,
        )
        .unwrap_err();
        assert!(
            clash[0].message.contains("shares this service's name"),
            "{clash:?}"
        );
        assert!(parse_toml(
            "[databases.main]\nengine = \"postgres\"\n[services.a]\nbackground = true\nimage = \"a\"\ndatabases = { main = { access = \"write\" } }"
        )
        .is_err());

        let problems = parse_toml(
            r#"
            [databases.main]
            engine = "mysql"

            [databases.cache]
            engine = "redis"

            [services.app]
            background = true
            image = "x"
            databases = ["main"]

            [services.long]
            background = true
            image = "x"
            databases = { main = "a-name-that-is-far-too-long-for-mysql" }

            [services.named]
            background = true
            image = "x"
            databases = { cache = "mine" }
            "#,
        )
        .unwrap_err();
        let text: Vec<&str> = problems.iter().map(|p| p.message.as_str()).collect();
        assert!(
            text.iter()
                .any(|t| t.starts_with("mysql keeps the name app for itself"))
        );
        assert!(text.iter().any(|t| t.contains("up to 32")));
        assert!(text.iter().any(|t| t.starts_with("Redis is shared")));
    }

    #[test]
    fn databases_are_reached_only_by_services_that_use_them() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"

            [services.api]
            background = true
            image = "api"
            databases = ["main"]

            [services.admin]
            background = true
            image = "admin"
            reached_by = ["api"]

            [services.web]
            background = true
            image = "web"
            "#,
        )
        .unwrap();
        assert_eq!(spec.reachers("main"), Some(BTreeSet::from(["api".to_owned()])));
        assert_eq!(spec.reachers("admin"), Some(BTreeSet::from(["api".to_owned()])));
        assert_eq!(spec.reachers("web"), None);
        let problems = parse_toml(
            "[services.a]\nbackground = true\nimage = \"a\"\nreached_by = [\"ghost\"]",
        )
        .unwrap_err();
        assert_eq!(
            problems[0].message,
            "There's no service called ghost in the deploy file."
        );
    }

    #[test]
    fn numbered_copies_are_fixed_and_belong_to_own_services() {
        let spec = parse_toml(
            "[services.gateway]\nbackground = true\nimage = \"gateway\"\ncopies = 16\nnumbered = true",
        )
        .unwrap();
        let gateway = &spec.services["gateway"];
        assert!(gateway.numbered && gateway.stacks());
        assert_eq!(gateway.copies, 16);
        assert!(parse_toml("[services.web]\nimage = \"web\"\ncopies = 6").is_err());
        let problems = |text: &str| -> Vec<String> {
            parse_toml(text)
                .unwrap_err()
                .into_iter()
                .map(|p| p.message)
                .collect()
        };
        assert!(problems("[services.a]\nimage = \"a\"\nnumbered = true\ncopies = { max = 3 }")
            .contains(&"Numbered copies need a fixed count, since each copy keeps its number.".to_owned()));
        assert!(problems("[services.a]\nfrom = \"store:memos\"\nnumbered = true")
            .contains(&"Only your own services can number their copies.".to_owned()));
        let web = parse_toml("[services.web]\nimage = \"web\"\nport = 80\ncopies = 2\nnumbered = true").unwrap();
        assert!(!web.services["web"].stacks());
    }

    #[test]
    fn stateless_services_start_their_new_copy_first() {
        let spec = parse_toml(
            r#"
            [services.api]
            image = "api"
            [services.files]
            image = "files"
            volumes = { data = "/data" }
            [services.worker]
            image = "worker"
            surge = false
            [services.gateway]
            image = "gateway"
            numbered = true
            [databases.main]
            engine = "postgres"
            "#,
        )
        .unwrap();
        let surges = |name: &str| spec.services[name].surge;
        assert!(surges("api"));
        assert!(!surges("files") && !surges("worker") && !surges("gateway") && !surges("main"));
        assert!(parse_toml("[services.files]\nimage = \"files\"\nvolumes = { data = \"/data\" }\nsurge = true").is_err());
    }

    #[test]
    fn only_postgres_with_a_standby_can_wait_for_it() {
        let spec = parse_toml(
            "[databases.main]\nengine = \"postgres\"\ncopies = 2\nsynchronous = true",
        )
        .unwrap();
        assert!(spec.services["main"].synchronous);
        let problems = parse_toml(
            "[databases.main]\nengine = \"postgres\"\nsynchronous = true\n[databases.cache]\nengine = \"redis\"\ncopies = 2\nsynchronous = true",
        )
        .unwrap_err();
        let text: Vec<&str> = problems.iter().map(|p| p.message.as_str()).collect();
        assert!(text.contains(&"Set copies = 2 so there's a standby to wait for."));
        assert!(text.contains(&"Only Postgres can wait for its standby. Remove synchronous."));
    }

    #[test]
    fn databases_must_exist_and_have_a_known_engine() {
        let problems = parse_toml(
            r#"
            [databases.old]
            engine = "mysql"
            version = "5.7"

            [databases.weird]
            engine = "mongo"

            [services.api]
            background = true
            image = "api"
            databases = ["missing", "web"]

            [services.web]
            background = true
            image = "web"
            "#,
        )
        .unwrap_err();
        let text: Vec<&str> = problems.iter().map(|p| p.message.as_str()).collect();
        assert!(text.contains(&"mysql 5.7 isn't available. Use 8.4 or 9.7."));
        assert!(text.contains(&"Set engine to \"postgres\", \"mysql\" or \"redis\"."));
        assert!(text.contains(&"There's no database called missing in the deploy file."));
        assert!(text.contains(&"web isn't a database. List databases from [databases]."));
    }

    #[test]
    fn reads_a_deploy_file() {
        let spec = parse_toml(
            r#"
            [services.immich]
            from = "store:immich"
            version = "1.122.0"
            on = "primary"
            embed = true
            settings = { TZ = "Europe/London", WORKERS = 2, FAST = true }

            [services.whoami]
            image = "traefik/whoami"
            port = 80
            on = ["tower", "nas"]
            copies = 2
            heal_after = "never"
            "#,
        )
        .unwrap();
        let immich = &spec.services["immich"];
        assert_eq!(immich.source, Source::Store("immich".into()));
        assert_eq!(immich.on, Placement::Primary);
        assert_eq!(immich.settings["WORKERS"], "2");
        assert_eq!(immich.settings["FAST"], "true");
        assert_eq!(immich.heal_after, Some(Duration::from_secs(600)));
        let whoami = &spec.services["whoami"];
        assert_eq!(whoami.port(), Some(80));
        assert!(!whoami.from_repo());
        assert_eq!(whoami.copies, 2);
        assert_eq!(whoami.heal_after, None);
        assert_eq!(
            whoami.on,
            Placement::Servers(vec!["tower".into(), "nas".into()])
        );
    }

    #[test]
    fn services_built_from_the_repository() {
        let spec = parse_toml(
            r#"
            [services.immich]
            from = "store:immich"

            [services.backend]
            background = true
            build = { context = "backend", dockerfile = "Dockerfile.prod" }
            files = { "/etc/backend.toml" = "deploy/backend.toml" }
            on = "primary"
            copies = 2
            "#,
        )
        .unwrap();
        assert_eq!(spec.services["immich"].kind, Kind::Shown);
        let backend = &spec.services["backend"];
        assert_eq!(backend.kind, Kind::Background);
        assert_eq!(
            backend.container().unwrap().repo_paths(),
            ["backend/Dockerfile.prod", "deploy/backend.toml"]
        );
        assert_eq!(spec.from_repo(), vec!["backend"]);

        let clash =
            parse_toml("[services.x]\nfrom = \"store:x\"\n[databases.x]\nengine = \"redis\"");
        assert!(clash.is_err());
        assert!(parse_toml("[services.x]\nbuild = \"../outside\"").is_err());
        assert!(parse_toml("[services.x]\ncompose = \"a.yaml\"").is_err());
    }

    #[test]
    fn groups_and_secrets() {
        let spec = parse_toml(
            r#"
            [services.gateway]
            background = true
            image = "gateway"
            secrets = ["DB_PASSWORD", "API_KEY", "DB_PASSWORD"]
            env = { DSN = "postgres://app:${DB_PASSWORD}@main.innos/app" }

            [services.backend]
            background = true
            image = "backend"

            [services.mailer]
            background = true
            image = "mailer"
            group = "workers"
            "#,
        )
        .unwrap();
        assert_eq!(spec.group("gateway"), None);
        assert_eq!(spec.group("backend"), None);
        assert_eq!(spec.group("mailer").as_deref(), Some("workers"));
        assert_eq!(spec.services["gateway"].secrets, ["API_KEY", "DB_PASSWORD"]);
        assert!(parse_toml("[services.x]\nfrom = \"store:x\"\nsecrets = [\"A\"]").is_err());
        assert!(parse_toml("[services.x]\nimage = \"a\"\nsecrets = [\"lower\"]").is_err());
        assert!(parse_toml("[services.x]\nimage = \"a\"\ngroup = \"Bad Group\"").is_err());
        assert!(parse_toml("[services.x]\nimage = \"a\"\nenv = { A = \"${NOPE}\" }").is_err());
        assert!(parse_toml("[services.x]\nfrom = \"store:x\"\nimage = \"a\"").is_err());
        assert!(parse_toml("[services.x]\nimage = \"a\"\nsettings = { A = 1 }").is_err());
    }

    #[test]
    fn domains_are_checked_and_unique() {
        let spec = parse_toml(
            "[services.web]\nimage = \"a\"\ndomains = [\"App.Example.com\", \"www.example.com\"]",
        )
        .unwrap();
        assert_eq!(
            spec.services["web"].domains,
            ["app.example.com", "www.example.com"]
        );
        assert_eq!(spec.routes()["www.example.com"], "web");
        assert!(parse_toml("[services.web]\nimage = \"a\"\ndomains = [\"localhost\"]").is_err());
        assert!(parse_toml("[services.web]\nimage = \"a\"\ndomains = [\"10.0.0.1\"]").is_err());
        assert!(
            parse_toml(
                "[services.a]\nimage = \"a\"\ndomains = [\"x.example.com\"]\n[services.b]\nimage = \"b\"\ndomains = [\"x.example.com\"]"
            )
            .is_err()
        );
    }

    #[test]
    fn explains_what_is_wrong() {
        let problems = parse_toml(
            r#"
            [services.Bad_Name]
            from = "store:x"

            [services.both]
            from = "store:a"
            image = "nginx"

            [services.many]
            from = "store:many"
            copies = 3
            on = ["tower"]
            heal_after = "soon"
            "#,
        )
        .unwrap_err();
        let about = |service: &str| {
            problems
                .iter()
                .filter(|p| p.service.as_deref() == Some(service))
                .count()
        };
        assert_eq!(about("Bad_Name"), 1);
        assert_eq!(about("both"), 1);
        assert_eq!(about("many"), 2);
        assert!(parse_toml("[services.x]\nfrom = \"store:x\"\ncolour = \"red\"").is_err());
        assert!(parse_toml("not toml at all [").is_err());
    }

    #[test]
    fn copies_can_be_a_range_that_follows_load() {
        let spec = parse_toml(
            r#"
            [services.web]
            background = true
            image = "nginx"
            copies = { min = 2, max = 8, cpu = "60%" }

            [services.worker]
            background = true
            image = "worker"
            copies = { max = 4, memory = 80 }

            [services.fixed]
            background = true
            image = "nginx"
            copies = 3
            "#,
        )
        .unwrap();
        let web = &spec.services["web"];
        assert_eq!(web.copies, 2);
        assert_eq!(
            web.scale,
            Some(Scale {
                min: 2,
                max: 8,
                cpu: Some(60),
                memory: None
            })
        );
        let worker = spec.services["worker"].scale.unwrap();
        assert_eq!((worker.min, worker.cpu, worker.memory), (1, None, Some(80)));
        assert_eq!(spec.services["fixed"].scale, None);
        let scaled = spec.scaled(&BTreeMap::from([("web".into(), 12), ("worker".into(), 3)]));
        assert_eq!(scaled.services["web"].copies, 8);
        assert_eq!(scaled.services["worker"].copies, 3);
        assert_eq!(scaled.services["fixed"].copies, 3);
    }

    #[test]
    fn only_your_own_services_scale_and_ranges_must_make_sense() {
        let problems = parse_toml(
            r#"
            [services.photos]
            from = "store:immich"
            copies = { max = 3 }

            [services.upside]
            background = true
            image = "nginx"
            copies = { min = 4, max = 2 }

            [services.greedy]
            background = true
            image = "nginx"
            copies = { max = 40, cpu = "100%" }
            "#,
        )
        .unwrap_err();
        let about = |service: &str| {
            problems
                .iter()
                .filter(|p| p.service.as_deref() == Some(service))
                .count()
        };
        assert_eq!(about("photos"), 1);
        assert_eq!(about("upside"), 1);
        assert_eq!(about("greedy"), 2);
    }

    #[test]
    fn a_deploy_file_can_say_where_to_make_servers() {
        let spec = parse_toml(
            r#"
            [services.web]
            background = true
            image = "nginx"
            copies = { max = 10 }

            [servers]
            max = 5
            [servers.digitalocean]
            region = "nyc3"
            size = "s-2vcpu-4gb"
            "#,
        )
        .unwrap();
        assert_eq!(spec.servers.unwrap().max, 5);
        let problems = parse_toml("[servers]\nmax = 5\n").unwrap_err();
        assert_eq!(problems[0].service, None);
    }
}
