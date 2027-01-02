use std::collections::{BTreeMap, BTreeSet};

use toml::{Table, Value};

use super::{PROJECT_SECTIONS, Spec, environments, project_names};
use crate::{
    cluster::DeployState,
    databases::{Engine, READS, address},
};

pub fn full(project: &str, name: &str) -> String {
    format!("{project}-{name}")
}

/// Whether each project has names of its own. Projects from before that keep theirs, because their data is filed under them.
pub fn naming(state: &DeployState, project: Option<&str>) -> BTreeMap<String, bool> {
    let mut naming = state.naming.clone();
    for name in state.deployed.iter().flat_map(|d| d.projects.keys()) {
        naming.entry(name.clone()).or_insert(false);
    }
    if let Some(project) = project {
        let deployed_before = state.history.iter().any(|r| r.project.as_deref() == Some(project));
        naming.entry(project.to_owned()).or_insert(!deployed_before);
    }
    naming
}

pub(super) struct Names<'a> {
    projects: BTreeMap<&'a str, BTreeSet<String>>,
    naming: &'a BTreeMap<String, bool>,
}

impl<'a> Names<'a> {
    pub fn of(projects: &'a BTreeMap<String, String>, naming: &'a BTreeMap<String, bool>) -> Self {
        let projects = projects.iter().map(|(name, source)| (name.as_str(), project_names(source)));
        Self { projects: projects.collect(), naming }
    }

    pub fn own(&self, project: &str) -> bool {
        self.naming.get(project).copied().unwrap_or(false)
    }

    fn found(&self, project: &str, name: &str) -> Option<String> {
        let known = self.projects.get(project)?.contains(name);
        known.then(|| match self.own(project) {
            true => full(project, name),
            false => name.to_owned(),
        })
    }

    /// What `name` means in the project's file, or in the cluster file without one.
    pub fn meant(&self, project: Option<&str>, name: &str) -> String {
        let found = match name.split_once('/') {
            Some((other, name)) => self.found(other, name),
            None => project.and_then(|project| self.found(project, name)),
        };
        found.unwrap_or_else(|| name.to_owned())
    }

    pub fn rename(&self, project: Option<&str>, file: &mut Table) {
        let own = project.filter(|project| self.own(project));
        let login = |login: &str| own.map_or_else(|| login.to_owned(), |project| full(project, login));
        rename(file, &|name| self.meant(project, name), &login);
    }
}

pub(super) fn rename(file: &mut Table, meant: &dyn Fn(&str) -> String, login: &dyn Fn(&str) -> String) {
    let in_value = |value: &mut Value| match value {
        Value::String(name) => *name = meant(name),
        Value::Array(list) => {
            for value in list {
                if let Value::String(name) = value {
                    *name = meant(name);
                }
            }
        }
        _ => {}
    };
    for section in PROJECT_SECTIONS {
        let Some(Value::Table(entries)) = file.get_mut(section) else {
            continue;
        };
        for (name, mut entry) in std::mem::take(entries) {
            if let Value::Table(entry) = &mut entry {
                let from = (section == "jobs").then_some("from");
                for key in ["before", "reached_by", "reaches"].into_iter().chain(from) {
                    if let Some(value) = entry.get_mut(key) {
                        in_value(value);
                    }
                }
                if let Some(service) = entry.get_mut("dns").and_then(|dns| dns.get_mut("service")) {
                    in_value(service);
                }
                match entry.get_mut("databases") {
                    Some(Value::Table(used)) => {
                        *used = std::mem::take(used)
                            .into_iter()
                            .map(|(server, grant)| (meant(&server), grant))
                            .collect();
                    }
                    Some(list) => in_value(list),
                    None => {}
                }
            }
            entries.insert(meant(&name), entry);
        }
    }
    for section in ["disks", "webhooks", "checks"] {
        if let Some(Value::Table(entries)) = file.get_mut(section) {
            for (_, entry) in entries.iter_mut() {
                if let Some(service) = entry.get_mut("service") {
                    in_value(service);
                }
            }
        }
    }
    if let Some(service) = file.get_mut("traces").and_then(|traces| traces.get_mut("service")) {
        in_value(service);
    }
    if let Some(Value::Table(databases)) = file.get_mut("logins") {
        for (_, logins) in databases.iter_mut() {
            if let Value::Table(logins) = logins {
                *logins = std::mem::take(logins)
                    .into_iter()
                    .map(|(name, grant)| (login(&name), grant))
                    .collect();
            }
        }
    }
}

pub(super) fn in_environment(file: &mut Table, names: &BTreeSet<String>, environment: &str) {
    let ending = |name: &str| environments::project(name, environment);
    let meant = |name: &str| match names.contains(name) {
        true => ending(name),
        false => name.to_owned(),
    };
    rename(file, &meant, &ending);
}

/// The hosts in a variable. A bare word only counts with a scheme or a port, so `LEVEL=api` isn't one.
fn hosts(value: &str) -> impl Iterator<Item = &str> {
    value.split(|c: char| c.is_whitespace() || c == ',').filter_map(|part| {
        let (scheme, rest) = part.split_once("://").map_or((false, part), |(_, rest)| (true, rest));
        let authority = rest.split(['/', '?', '#']).next()?;
        let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
        let (host, port) = authority.split_once(':').map_or((authority, ""), |(host, port)| (host, port));
        let numbered = !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
        (!host.is_empty() && (scheme || numbered || host.contains('.'))).then_some(host)
    })
}

impl Spec {
    fn owner(&self, name: &str) -> Option<&str> {
        self.project_of(name).filter(|project| self.own.contains(*project))
    }

    /// The name a service has in its own project's file, for projects with names of their own.
    pub fn short<'a>(&self, name: &'a str) -> &'a str {
        self.owner(name)
            .and_then(|project| name.strip_prefix(project)?.strip_prefix('-'))
            .unwrap_or(name)
    }

    pub fn short_for<'a>(&self, user: &str, name: &'a str) -> &'a str {
        match self.owner(user) == self.owner(name) {
            true => self.short(name),
            false => name,
        }
    }

    fn answers_to(&self, name: &str) -> bool {
        let read_from = |database: &str| {
            let database = self.services.get(database).and_then(|s| s.database.as_ref());
            database.is_some_and(|db| db.engine == Engine::Postgres)
        };
        self.services.contains_key(name) || name.strip_suffix(READS).is_some_and(read_from)
    }

    /// The names that `caller` reaches `service` by. `name` is the service itself, or its address for reading.
    pub fn aliases(&self, name: &str, service: &str, caller: &str) -> BTreeSet<String> {
        let home = self.owner(caller);
        let shadowed = |bare: &str| {
            home.map(|project| full(project, bare)).is_some_and(|near| near != name && self.answers_to(&near))
        };
        let mut found = BTreeSet::new();
        let mut add = |bare: &str| {
            if !shadowed(bare) {
                found.extend([bare.to_owned(), address(bare)]);
            }
        };
        add(name);
        if let Some(project) = self.owner(service)
            && let Some(short) = name.strip_prefix(project).and_then(|rest| rest.strip_prefix('-'))
        {
            if home == Some(project) {
                add(short);
            }
            found.insert(address(&format!("{short}.{project}")));
        }
        found
    }

    /// The services `caller` says it reaches, or has the address of in its variables.
    pub fn uses(&self, caller: &str) -> BTreeSet<&str> {
        let Some(service) = self.services.get(caller) else {
            return BTreeSet::new();
        };
        let values = service.container().into_iter().flat_map(|container| container.env.values());
        let hosts: BTreeSet<&str> = values.flat_map(|value| hosts(value)).collect();
        let listed = service.reaches.as_ref().map(|reaches| &reaches.services);
        let others = self.services.keys().filter(|name| *name != caller);
        others
            .filter(|name| {
                listed.is_some_and(|listed| listed.contains(*name))
                    || self.aliases(name, name, caller).iter().any(|alias| hosts.contains(alias.as_str()))
            })
            .map(String::as_str)
            .collect()
    }

    /// Every other name a certificate for this database needs.
    pub fn other_names(&self, database: &str) -> Vec<String> {
        let Some(project) = self.owner(database) else {
            return Vec::new();
        };
        let short = self.short(database);
        [short.to_owned(), crate::databases::read_name(short)]
            .into_iter()
            .flat_map(|name| [address(&name), address(&format!("{name}.{project}")), name])
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{merge_as, parse_toml, reading::needs};

    const CLUSTER: &str = "[services.api]\nimage = \"cluster\"\nreached_by = [\"shop/api\", \"old/web\"]\n\
                           [databases.main]\nengine = \"postgres\"\n\
                           [disks.acme]\nservice = \"shop/disks\"\n";
    const SHOP: &str = "[services.api]\nimage = \"api\"\nreached_by = [\"web\", \"blog/api\"]\n\
                        databases = { main = \"shop\", cache = \"shop\" }\n\
                        [services.web]\nimage = \"web\"\nreaches = [\"api\", \"main\", \"internet\"]\n\
                        [services.disks]\nimage = \"disks\"\nport = 80\n\
                        [databases.cache]\nengine = \"postgres\"\n\
                        [jobs.migrate]\nfrom = \"api\"\nbefore = [\"api\"]\ncommand = [\"migrate\"]\n\
                        [logins.main]\nreports = { name = \"shop\", access = \"read\" }\n";
    const BLOG: &str = "[services.api]\nimage = \"blog\"\nreached_by = [\"shop/web\", \"api\"]\n";
    const OLD: &str = "[services.web]\nimage = \"old\"\n";

    fn spec() -> Spec {
        let projects = [("shop", SHOP), ("blog", BLOG), ("old", OLD)];
        let projects = projects.map(|(name, source)| (name.to_owned(), source.to_owned())).into();
        let naming = [("shop", true), ("blog", true), ("old", false)];
        let naming = naming.map(|(name, own)| (name.to_owned(), own)).into();
        parse_toml(&merge_as(CLUSTER, &projects, &naming).unwrap()).unwrap()
    }
    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn two_projects_can_have_a_service_with_the_same_name() {
        let spec = spec();
        assert!(needs(&spec).contains("own-names"));
        for name in ["api", "web", "main", "shop-api", "shop-web", "shop-cache", "blog-api"] {
            assert!(spec.services.contains_key(name), "{name}");
        }
        assert_eq!(spec.services["api"].reached_by, Some(set(&["shop-api", "web"])));
        assert_eq!(spec.services["shop-api"].reached_by, Some(set(&["shop-web", "blog-api"])));
        assert_eq!(spec.services["blog-api"].reached_by, Some(set(&["shop-web", "blog-api"])), "its own comes first");
        let reaches = spec.services["shop-web"].reaches.as_ref().unwrap();
        assert_eq!(reaches.services, set(&["shop-api", "main"]));
        let databases: Vec<&String> = spec.services["shop-api"].databases.keys().collect();
        assert_eq!(databases, ["main", "shop-cache"]);
        let job = &spec.jobs["shop-migrate"];
        assert_eq!((job.from.as_deref(), &job.before), (Some("shop-api"), &set(&["shop-api"])));
        assert!(spec.logins("main").contains_key("shop-reports"));
        assert_eq!((spec.project_of("shop-api"), spec.short("shop-api")), (Some("shop"), "api"));
        assert_eq!((spec.project_of("web"), spec.short("web")), (Some("old"), "web"));
        assert_eq!(spec.short_for("shop-api", "shop-cache"), "cache");
        assert_eq!(spec.short_for("api", "shop-cache"), "shop-cache");
    }

    #[test]
    fn finds_what_a_service_connects_to() {
        let found = |value: &str| hosts(value).map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(found("http://api.innos:3000/v1"), ["api.innos"]);
        assert_eq!(found("redis://me:${PASSWORD}@cache:6379/0"), ["cache"]);
        assert_eq!(found("api:3000, web.innos"), ["api", "web.innos"]);
        assert!(found("api").is_empty() && found("info:debug").is_empty());

        let shop = format!("{SHOP}[services.web.env]\nAPI = \"http://api.innos\"\nNAME = \"blog\"\n");
        let projects = [("shop", shop.as_str()), ("blog", BLOG)];
        let projects = projects.map(|(name, source)| (name.to_owned(), source.to_owned())).into();
        let naming = [("shop".to_owned(), true), ("blog".to_owned(), true)].into();
        let spec = parse_toml(&merge_as("[databases.main]\nengine = \"postgres\"\n", &projects, &naming).unwrap()).unwrap();
        assert_eq!(spec.uses("shop-web"), ["main", "shop-api"].into());
        assert!(spec.uses("blog-api").is_empty());
    }

    #[test]
    fn everyone_reaches_their_own_service_first() {
        let spec = spec();
        let near = set(&["shop-api", "shop-api.innos", "api", "api.innos", "api.shop.innos"]);
        assert_eq!(spec.aliases("shop-api", "shop-api", "shop-web"), near);
        assert_eq!(spec.aliases("shop-api", "shop-api", "shop-migrate"), near);
        let far = set(&["shop-api", "shop-api.innos", "api.shop.innos"]);
        assert_eq!(spec.aliases("shop-api", "shop-api", "blog-api"), far);
        assert_eq!(spec.aliases("shop-api", "shop-api", "web"), far);
        assert_eq!(spec.aliases("api", "api", "web"), set(&["api", "api.innos"]));
        assert_eq!(spec.aliases("api", "api", "shop-web"), set(&[]), "it has an api of its own");
        assert_eq!(spec.aliases("main", "main", "shop-web"), set(&["main", "main.innos"]));
        let reads = spec.aliases("shop-cache-read", "shop-cache", "shop-web");
        assert!(reads.contains("cache-read.innos") && reads.contains("cache-read.shop.innos"));
        assert_eq!(spec.other_names("main"), Vec::<String>::new());
        assert!(spec.other_names("shop-cache").contains(&"cache.innos".to_owned()));
    }

    #[test]
    fn projects_from_before_keep_the_names_they_have() {
        let mut state = DeployState::default();
        assert_eq!(naming(&state, Some("shop")), BTreeMap::from([("shop".to_owned(), true)]));
        state.naming.insert("gone".into(), false);
        assert!(!naming(&state, Some("gone"))["gone"], "its data is still under its old names");
        assert!(naming(&state, Some("shop"))["shop"]);
    }
}
