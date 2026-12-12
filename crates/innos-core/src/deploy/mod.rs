pub mod cli;
pub mod git;
pub mod plan;
pub mod run;

use std::{collections::BTreeMap, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    databases::{Database, Engine},
    template,
};

pub const MAX_COPIES: u8 = 5;
const DEFAULT_HEAL: Duration = Duration::from_secs(10 * 60);
const DATABASE_TAKEOVER: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spec {
    pub apps: BTreeMap<String, AppSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppSpec {
    pub kind: Kind,
    pub source: Source,
    pub version: Option<String>,
    pub on: Placement,
    pub copies: u8,
    pub local: bool,
    pub embed: bool,
    pub settings: BTreeMap<String, String>,
    pub heal_after: Option<Duration>,
    pub group: Option<String>,
    pub secrets: Vec<String>,
    pub domains: Vec<String>,
    pub database: Option<Database>,
    pub databases: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    App,
    Service,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Source {
    Store(String),
    Compose(String),
    ComposeFile(String),
}

impl AppSpec {
    pub fn running(&self) -> usize {
        usize::from(self.copies)
    }
}

impl Spec {
    pub fn group(&self, name: &str) -> Option<String> {
        let app = self.apps.get(name)?;
        if let Some(group) = &app.group {
            return Some(group.clone());
        }
        match &app.source {
            Source::ComposeFile(path) => {
                let folders: Vec<&str> = path.split('/').collect();
                (folders.len() >= 3).then(|| folders[folders.len() - 2].to_owned())
            }
            _ => None,
        }
    }

    pub fn routes(&self) -> BTreeMap<String, String> {
        self.apps
            .iter()
            .flat_map(|(name, app)| app.domains.iter().map(|d| (d.clone(), name.clone())))
            .collect()
    }

    pub fn files(&self) -> Vec<(&str, &str)> {
        self.apps
            .iter()
            .filter_map(|(name, app)| match &app.source {
                Source::ComposeFile(path) => Some((name.as_str(), path.as_str())),
                _ => None,
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Placement {
    Any,
    Primary,
    Servers(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Problem {
    pub app: Option<String>,
    pub message: String,
}

impl Problem {
    fn file(message: impl Into<String>) -> Self {
        Self {
            app: None,
            message: message.into(),
        }
    }

    fn app(app: &str, message: impl Into<String>) -> Self {
        Self {
            app: Some(app.to_owned()),
            message: message.into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    apps: BTreeMap<String, RawApp>,
    #[serde(default)]
    services: BTreeMap<String, RawApp>,
    #[serde(default)]
    databases: BTreeMap<String, RawDatabase>,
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawApp {
    from: Option<String>,
    compose: Option<String>,
    version: Option<String>,
    on: Option<RawPlacement>,
    copies: Option<u8>,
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
    databases: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawPlacement {
    One(String),
    Many(Vec<String>),
}

pub fn parse_toml(text: &str) -> Result<Spec, Vec<Problem>> {
    let file: File = toml::from_str(text).map_err(|error| vec![Problem::file(error.message())])?;
    let mut problems = Vec::new();
    let mut apps = BTreeMap::new();
    let entries = file
        .apps
        .into_iter()
        .map(|(name, raw)| (Kind::App, name, raw))
        .chain(
            file.services
                .into_iter()
                .map(|(name, raw)| (Kind::Service, name, raw)),
        );
    for (kind, name, raw) in entries {
        if apps.contains_key(&name) {
            problems.push(Problem::app(
                &name,
                "An app and a service can't share a name.",
            ));
            continue;
        }
        match check(&name, kind, raw) {
            Ok(app) => {
                apps.insert(name, app);
            }
            Err(mut found) => problems.append(&mut found),
        }
    }
    for (name, raw) in file.databases {
        if apps.contains_key(&name) {
            problems.push(Problem::app(
                &name,
                "A database can't share a name with an app or service.",
            ));
            continue;
        }
        match check_database(&name, raw) {
            Ok(app) => {
                apps.insert(name, app);
            }
            Err(mut found) => problems.append(&mut found),
        }
    }
    for (name, app) in &apps {
        for used in &app.databases {
            match apps.get(used) {
                Some(other) if other.database.is_some() && app.database.is_none() => {}
                Some(_) if app.database.is_some() => {
                    problems.push(Problem::app(name, "A database can't use other databases."))
                }
                Some(_) => problems.push(Problem::app(
                    name,
                    format!("{used} isn't a database. List databases from [databases]."),
                )),
                None => problems.push(Problem::app(
                    name,
                    format!("There's no database called {used} in the deploy file."),
                )),
            }
        }
    }
    let mut claimed: BTreeMap<&String, &String> = BTreeMap::new();
    for (name, app) in &apps {
        for domain in &app.domains {
            if let Some(other) = claimed.insert(domain, name) {
                problems.push(Problem::app(
                    name,
                    format!("{domain} is already used by {other}."),
                ));
            }
        }
    }
    if problems.is_empty() {
        Ok(Spec { apps })
    } else {
        Err(problems)
    }
}

fn compose_file(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.contains('\n') && (value.ends_with(".yaml") || value.ends_with(".yml")))
        .then_some(value)
}

fn check(name: &str, kind: Kind, raw: RawApp) -> Result<AppSpec, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut problem = |message: &str| problems.push(Problem::app(name, message));
    if !crate::apps::valid_name(name) {
        problem("Use lowercase letters, numbers and hyphens for the app's name.");
    }
    let source = match (raw.from, raw.compose) {
        (Some(from), None) => match from.strip_prefix("store:") {
            Some(id) if crate::apps::valid_name(id) => Some(Source::Store(id.to_owned())),
            _ => {
                problem("Set from to a store app, like \"store:immich\".");
                None
            }
        },
        (None, Some(compose)) => match compose_file(&compose) {
            Some(path) if git::valid_path(path) => Some(Source::ComposeFile(path.to_owned())),
            Some(_) => {
                problem(
                    "Point compose at a file inside the repository, like \"deploy/backend.yaml\".",
                );
                None
            }
            None if !compose.trim().is_empty() => Some(Source::Compose(compose)),
            None => {
                problem("The compose file is empty.");
                None
            }
        },
        (Some(_), Some(_)) => {
            problem("Use either from or compose, not both.");
            None
        }
        _ => {
            problem("Say where the app comes from with from = \"store:<app>\" or a compose file.");
            None
        }
    };
    if let Some(version) = &raw.version
        && !template::valid_version(version)
    {
        problem("That version isn't valid.");
    }
    if raw.version.is_some() && matches!(source, Some(Source::Compose(_) | Source::ComposeFile(_)))
    {
        problem("Versions only apply to store apps. Put the image tag in the compose file.");
    }
    let on = match raw.on {
        None => Placement::Any,
        Some(RawPlacement::One(one)) if one == "any" => Placement::Any,
        Some(RawPlacement::One(one)) if one == "primary" => Placement::Primary,
        Some(RawPlacement::One(one)) => Placement::Servers(vec![one]),
        Some(RawPlacement::Many(many)) if many.is_empty() => {
            problem("List at least one server in on.");
            Placement::Any
        }
        Some(RawPlacement::Many(many)) => Placement::Servers(many),
    };
    let copies = raw.copies.unwrap_or(1);
    if !(1..=MAX_COPIES).contains(&copies) {
        problem("Run between 1 and 5 copies.");
    }
    if let Placement::Servers(servers) = &on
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
        && !crate::apps::valid_name(group)
    {
        problem("Use lowercase letters, numbers and hyphens for the group.");
    }
    if !raw.secrets.is_empty() && matches!(source, Some(Source::Store(_))) {
        problem("Secrets only apply to compose files. Store apps take settings instead.");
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
    let mut secrets = raw.secrets;
    secrets.sort();
    secrets.dedup();
    for used in &raw.databases {
        if !crate::apps::valid_name(used) {
            problem(&format!("{used} isn't a valid database name."));
        }
    }
    if !raw.databases.is_empty() && matches!(source, Some(Source::Store(_))) {
        problem("Only compose apps and services can use databases.");
    }
    let mut databases = raw.databases;
    databases.sort();
    databases.dedup();
    match source {
        Some(source) if problems.is_empty() => Ok(AppSpec {
            kind,
            source,
            version: raw.version,
            on,
            copies,
            local: raw.local,
            embed: raw.embed,
            settings,
            heal_after,
            group: raw.group,
            secrets,
            domains,
            database: None,
            databases,
        }),
        _ => Err(problems),
    }
}

fn check_database(name: &str, raw: RawDatabase) -> Result<AppSpec, Vec<Problem>> {
    let mut problems = Vec::new();
    let Some(engine) = Engine::parse(&raw.engine) else {
        return Err(vec![Problem::app(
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
        problems.push(Problem::app(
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
        problems.push(Problem::app(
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
                problems.push(Problem::app(
                    name,
                    "Set heal_after to a time like \"30s\" or \"5m\" (at least 10 seconds), or \"never\".",
                ));
                None
            }
        },
    };
    let shell = RawApp {
        from: None,
        compose: Some(database.compose()),
        version: None,
        on: raw.on,
        copies: Some(copies.clamp(1, MAX_COPIES)),
        local: false,
        embed: false,
        settings: BTreeMap::new(),
        heal_after: Some("never".into()),
        group: raw.group,
        secrets: engine.secrets(),
        domains: Vec::new(),
        databases: Vec::new(),
    };
    match check(name, Kind::Service, shell) {
        Ok(app) if problems.is_empty() => Ok(AppSpec {
            heal_after,
            database: Some(database),
            ..app
        }),
        Ok(_) => Err(problems),
        Err(mut found) => {
            problems.append(&mut found);
            Err(problems)
        }
    }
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

fn duration(text: &str) -> Option<Duration> {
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
    fn databases_are_services_the_os_writes_itself() {
        let spec = parse_toml(
            r#"
            [databases.main]
            engine = "postgres"
            copies = 2

            [databases.cache]
            engine = "redis"

            [services.api]
            compose = "api.yaml"
            databases = ["main", "cache"]
            "#,
        )
        .unwrap();
        let main = &spec.apps["main"];
        let db = main.database.as_ref().unwrap();
        assert_eq!((db.engine, db.version.as_str()), (Engine::Postgres, "18"));
        assert_eq!(main.secrets, vec!["PASSWORD".to_owned()]);
        assert_eq!(main.heal_after, Some(DATABASE_TAKEOVER));
        assert!(matches!(&main.source, Source::Compose(text) if text.contains("postgres:18.7")));
        assert_eq!(spec.apps["cache"].heal_after, None);
        assert_eq!(
            spec.apps["api"].databases,
            vec!["cache".to_owned(), "main".to_owned()]
        );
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
            compose = "api.yaml"
            databases = ["missing", "web"]

            [services.web]
            compose = "web.yaml"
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
            [apps.immich]
            from = "store:immich"
            version = "1.122.0"
            on = "primary"
            embed = true
            settings = { TZ = "Europe/London", WORKERS = 2, FAST = true }

            [apps.whoami]
            compose = "services: {web: {image: traefik/whoami}}"
            on = ["tower", "nas"]
            copies = 2
            heal_after = "never"
            "#,
        )
        .unwrap();
        let immich = &spec.apps["immich"];
        assert_eq!(immich.source, Source::Store("immich".into()));
        assert_eq!(immich.on, Placement::Primary);
        assert_eq!(immich.settings["WORKERS"], "2");
        assert_eq!(immich.settings["FAST"], "true");
        assert_eq!(immich.heal_after, Some(Duration::from_secs(600)));
        let whoami = &spec.apps["whoami"];
        assert_eq!(whoami.copies, 2);
        assert_eq!(whoami.heal_after, None);
        assert_eq!(
            whoami.on,
            Placement::Servers(vec!["tower".into(), "nas".into()])
        );
    }

    #[test]
    fn services_and_compose_files_from_the_repository() {
        let spec = parse_toml(
            r#"
            [apps.immich]
            from = "store:immich"

            [services.backend]
            compose = "deploy/backend.yaml"
            on = "primary"
            copies = 2
            "#,
        )
        .unwrap();
        assert_eq!(spec.apps["immich"].kind, Kind::App);
        let backend = &spec.apps["backend"];
        assert_eq!(backend.kind, Kind::Service);
        assert_eq!(
            backend.source,
            Source::ComposeFile("deploy/backend.yaml".into())
        );
        assert_eq!(spec.files(), vec![("backend", "deploy/backend.yaml")]);

        let clash = parse_toml("[apps.x]\nfrom = \"store:x\"\n[services.x]\nfrom = \"store:x\"");
        assert!(clash.is_err());
        assert!(parse_toml("[services.x]\ncompose = \"../outside.yaml\"").is_err());
    }

    #[test]
    fn groups_and_secrets() {
        let spec = parse_toml(
            r#"
            [services.gateway]
            compose = "deploy/api/gateway.yaml"
            secrets = ["DB_PASSWORD", "API_KEY", "DB_PASSWORD"]

            [services.backend]
            compose = "deploy/backend.yaml"

            [services.mailer]
            compose = "deploy/api/mailer.yaml"
            group = "workers"
            "#,
        )
        .unwrap();
        assert_eq!(spec.group("gateway").as_deref(), Some("api"));
        assert_eq!(spec.group("backend"), None);
        assert_eq!(spec.group("mailer").as_deref(), Some("workers"));
        assert_eq!(spec.apps["gateway"].secrets, ["API_KEY", "DB_PASSWORD"]);
        assert!(parse_toml("[apps.x]\nfrom = \"store:x\"\nsecrets = [\"A\"]").is_err());
        assert!(parse_toml("[services.x]\ncompose = \"a.yaml\"\nsecrets = [\"lower\"]").is_err());
        assert!(parse_toml("[services.x]\ncompose = \"a.yaml\"\ngroup = \"Bad Group\"").is_err());
    }

    #[test]
    fn domains_are_checked_and_unique() {
        let spec = parse_toml(
            "[services.web]\ncompose = \"a.yaml\"\ndomains = [\"App.Example.com\", \"www.example.com\"]",
        )
        .unwrap();
        assert_eq!(
            spec.apps["web"].domains,
            ["app.example.com", "www.example.com"]
        );
        assert_eq!(spec.routes()["www.example.com"], "web");
        assert!(
            parse_toml("[services.web]\ncompose = \"a.yaml\"\ndomains = [\"localhost\"]").is_err()
        );
        assert!(
            parse_toml("[services.web]\ncompose = \"a.yaml\"\ndomains = [\"10.0.0.1\"]").is_err()
        );
        assert!(
            parse_toml(
                "[services.a]\ncompose = \"a.yaml\"\ndomains = [\"x.example.com\"]\n[services.b]\ncompose = \"b.yaml\"\ndomains = [\"x.example.com\"]"
            )
            .is_err()
        );
    }

    #[test]
    fn explains_what_is_wrong() {
        let problems = parse_toml(
            r#"
            [apps.Bad_Name]
            from = "store:x"

            [apps.both]
            from = "store:a"
            compose = "services: {}"

            [apps.many]
            from = "store:many"
            copies = 3
            on = ["tower"]
            heal_after = "soon"
            "#,
        )
        .unwrap_err();
        let about = |app: &str| {
            problems
                .iter()
                .filter(|p| p.app.as_deref() == Some(app))
                .count()
        };
        assert_eq!(about("Bad_Name"), 1);
        assert_eq!(about("both"), 1);
        assert_eq!(about("many"), 2);
        assert!(parse_toml("[apps.x]\nfrom = \"store:x\"\ncolour = \"red\"").is_err());
        assert!(parse_toml("not toml at all [").is_err());
    }
}
