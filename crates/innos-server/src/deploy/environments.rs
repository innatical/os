use std::collections::{BTreeMap, BTreeSet};

use toml::{Table, Value};

use super::{
    PROJECT_SECTIONS, Problem,
    previews::{self, Previews},
};

pub const SECTION: &str = "environments";

pub fn listed(source: &str) -> BTreeSet<String> {
    toml::from_str::<Table>(source)
        .ok()
        .and_then(|file| Some(file.get(SECTION)?.as_table()?.keys().cloned().collect()))
        .unwrap_or_default()
}

pub fn project(base: &str, environment: &str) -> String {
    format!("{base}-{environment}")
}

pub fn base<'a>(project: &'a str, environment: &str) -> Option<&'a str> {
    project
        .strip_suffix(environment)?
        .strip_suffix('-')
        .filter(|base| !base.is_empty())
}

pub fn expand(
    source: &str,
    into: &str,
    environment: &str,
    own_names: bool,
    previews: Option<&Previews>,
) -> Result<String, Vec<Problem>> {
    if !crate::services::valid_name(environment) {
        return Err(vec![Problem::file(
            "Use lowercase letters, numbers and hyphens for an environment's name.",
        )]);
    }
    let mut file: Table =
        toml::from_str(source).map_err(|error| vec![Problem::file(error.message())])?;
    let environments = match file.remove(SECTION) {
        Some(Value::Table(environments)) => environments,
        _ => Table::new(),
    };
    let for_pull = previews::number(environment).and_then(|number| previews::changes(&environments, number));
    let preview = match &for_pull {
        Some(_) => {
            let found = previews.and_then(|rules| Some((rules, rules.of(into)?)));
            let Some(found) = found else {
                let base = base(into, environment).unwrap_or(into);
                return Err(vec![Problem::file(format!(
                    "The cluster doesn't make previews of {base}. Add it to projects under [previews] in the cluster file."
                ))]);
            };
            Some(found)
        }
        None => None,
    };
    let changes = match (&for_pull, environments.get(environment)) {
        (Some(changes), _) => changes,
        (None, Some(Value::Table(changes))) if previews::is_template(changes) => {
            return Err(vec![Problem::file(format!(
                "[environments.{environment}] is for each pull request, so deploy it with the number of one, like {environment}-42. Only [environments.preview] can have each = \"pull_request\"."
            ))]);
        }
        (None, Some(Value::Table(changes))) => changes,
        _ => {
            return Err(vec![Problem::file(format!(
                "There's no [environments.{environment}] in this file."
            ))]);
        }
    };
    if let Some(section) = changes
        .keys()
        .find(|s| !PROJECT_SECTIONS.contains(&s.as_str()) && *s != "logins")
    {
        return Err(vec![Problem::file(format!(
            "The {environment} environment can only change services, databases, jobs and logins, not {section}."
        ))]);
    }
    let production = file.clone();
    for (key, change) in changes {
        overlay(&mut file, key, change);
    }
    if let Some((rules, preview)) = preview {
        previews::adapt(&mut file, changes, preview, rules);
    }
    let mut problems = shared(&production, &file, environment);
    let names: BTreeSet<String> = PROJECT_SECTIONS
        .iter()
        .flat_map(|section| entries(&file, section).map(|(name, _)| name.clone()))
        .collect();
    for name in names.iter().filter(|_| !own_names) {
        let suffixed = project(name, environment);
        if crate::services::valid_name(name) && !crate::services::valid_name(&suffixed) {
            problems.push(Problem::service(
                name,
                format!("{suffixed} is too long. Use a shorter name for it or for the environment."),
            ));
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    if !own_names {
        super::names::in_environment(&mut file, &names, environment);
    }
    toml::to_string(&file).map_err(|error| vec![Problem::file(error.to_string())])
}

fn overlay(into: &mut Table, key: &str, change: &Value) {
    match (into.get_mut(key), change) {
        (Some(Value::Table(kept)), Value::Table(changes)) => {
            for (key, change) in changes {
                overlay(kept, key, change);
            }
        }
        _ => {
            into.insert(key.to_owned(), change.clone());
        }
    }
}

fn entries<'a>(file: &'a Table, section: &str) -> impl Iterator<Item = (&'a String, &'a Table)> {
    file.get(section)
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(name, entry)| Some((name, entry.as_table()?)))
}

fn database_name(grant: &Value) -> Option<&str> {
    match grant {
        Value::String(name) => Some(name),
        Value::Table(full) => full.get("name")?.as_str(),
        _ => None,
    }
}

fn domains(file: &Table) -> BTreeMap<String, String> {
    entries(file, "services")
        .flat_map(|(name, service)| {
            service
                .get("domains")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(move |domain| {
                    (domain.trim().trim_end_matches('/').to_lowercase(), name.clone())
                })
        })
        .collect()
}

struct Used<'a> {
    server: &'a str,
    name: &'a str,
    user: &'a str,
    named: bool,
}

// Names inside the project's own databases can stay the same, because each environment has its own server for those.
fn databases(file: &Table) -> Vec<Used<'_>> {
    let own: BTreeSet<&str> = entries(file, "databases")
        .map(|(name, _)| name.as_str())
        .collect();
    let mut found = Vec::new();
    for section in ["services", "jobs"] {
        for (user, entry) in entries(file, section) {
            let grants: Vec<(&str, Option<&str>)> = match entry.get("databases") {
                Some(Value::Table(named)) => named
                    .iter()
                    .map(|(server, grant)| (server.as_str(), database_name(grant)))
                    .collect(),
                Some(Value::Array(list)) => {
                    list.iter().filter_map(Value::as_str).map(|server| (server, None)).collect()
                }
                _ => Vec::new(),
            };
            found.extend(grants.into_iter().filter(|(server, _)| !own.contains(server)).map(
                |(server, name)| Used {
                    server,
                    name: name.unwrap_or(user),
                    user,
                    named: name.is_some(),
                },
            ));
        }
    }
    for (server, logins) in entries(file, "logins") {
        found.extend(logins.iter().filter_map(|(user, grant)| {
            Some(Used {
                server,
                name: database_name(grant)?,
                user,
                named: true,
            })
        }));
    }
    found
}

fn shared(production: &Table, file: &Table, environment: &str) -> Vec<Problem> {
    let mut problems = Vec::new();
    let taken = domains(production);
    for (domain, service) in domains(file) {
        if taken.contains_key(&domain) {
            problems.push(Problem::service(
                &service,
                format!(
                    "{service} would use {domain} in {environment} too. Set its own domains in [environments.{environment}.services.{service}], or domains = [] for none."
                ),
            ));
        }
    }
    let taken = databases(production);
    for Used { server, name, user, .. } in databases(file).into_iter().filter(|used| used.named) {
        if taken.iter().any(|t| t.server == server && t.name == name) {
            problems.push(Problem::service(
                user,
                format!(
                    "{user} would use the {name} database in {server} in {environment} too. Give {environment} a database of its own, like {server} = \"{name}-{environment}\"."
                ),
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{Access, merge, parse_toml};

    const SHOP: &str = r#"
        [services.web]
        image = "ghcr.io/acme/shop:latest"
        port = 3000
        copies = 3
        domains = ["shop.example.com"]
        databases = { main = { name = "shop", access = "read" }, cache = "web" }
        reached_by = ["worker", "gateway"]
        env = { LEVEL = "info", REGION = "eu" }

        [services.worker]
        image = "ghcr.io/acme/shop:latest"
        databases = ["main"]

        [databases.cache]
        engine = "postgres"

        [jobs.migrate]
        from = "web"
        command = ["migrate"]
        before = ["web", "worker"]

        [logins.main]
        reports = { name = "shop", access = "read" }

        [environments.staging.services.web]
        copies = 1
        domains = ["staging.shop.example.com"]
        databases = { main = { name = "shop-staging" } }
        env = { LEVEL = "debug" }

        [environments.staging.logins.main]
        reports = { name = "shop-staging" }

        [environments.bare.services.web]
        copies = 1
    "#;

    const CLUSTER: &str = "[databases.main]\nengine = \"postgres\"\n[services.gateway]\nimage = \"gateway\"\n";

    fn refused(source: &str, environment: &str) -> String {
        expand(source, &project("shop", environment), environment, false, None)
            .unwrap_err()
            .into_iter()
            .map(|p| p.message)
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn an_environment_runs_beside_production() {
        let staging = expand(SHOP, "shop-staging", "staging", false, None).unwrap();
        assert!(listed(&staging).is_empty());
        let projects = BTreeMap::from([
            ("shop".to_owned(), SHOP.to_owned()),
            ("shop-staging".to_owned(), staging),
        ]);
        let spec = parse_toml(&merge(CLUSTER, &projects).unwrap()).unwrap();
        assert_eq!(spec.project_of("web-staging"), Some("shop-staging"));
        assert_eq!(spec.project_of("cache-staging"), Some("shop-staging"));

        let (web, production) = (&spec.services["web-staging"], &spec.services["web"]);
        assert_eq!((web.copies, production.copies), (1, 3));
        assert_eq!(web.domains, ["staging.shop.example.com"]);
        assert_eq!(web.databases["main"].database, "shop-staging");
        assert_eq!(web.databases["main"].access, Access::Read);
        assert_eq!(web.databases["cache-staging"].database, "web");
        assert_eq!(
            web.reached_by,
            Some(["gateway".to_owned(), "worker-staging".to_owned()].into())
        );
        let env = &web.container().unwrap().env;
        assert_eq!((env["LEVEL"].as_str(), env["REGION"].as_str()), ("debug", "eu"));

        assert_eq!(spec.services["worker-staging"].databases["main"].database, "worker-staging");
        let job = &spec.jobs["migrate-staging"];
        assert_eq!(job.from.as_deref(), Some("web-staging"));
        assert_eq!(
            job.before,
            ["web-staging".to_owned(), "worker-staging".to_owned()].into()
        );
        let logins = &spec.services["main"].logins;
        assert_eq!(logins["reports"].database, "shop");
        assert_eq!(logins["reports-staging"].database, "shop-staging");
    }

    #[test]
    fn an_environment_with_names_of_its_own_needs_no_ending() {
        let projects = BTreeMap::from([
            ("shop".to_owned(), SHOP.to_owned()),
            ("shop-staging".to_owned(), expand(SHOP, "shop-staging", "staging", true, None).unwrap()),
        ]);
        let naming = BTreeMap::from([("shop".to_owned(), false), ("shop-staging".to_owned(), true)]);
        let spec = parse_toml(&crate::deploy::merge_as(CLUSTER, &projects, &naming).unwrap()).unwrap();
        let web = &spec.services["shop-staging-web"];
        assert_eq!(web.domains, ["staging.shop.example.com"]);
        assert_eq!(web.reached_by, Some(["gateway".to_owned(), "shop-staging-worker".to_owned()].into()));
        assert!(web.databases.contains_key("shop-staging-cache"));
        assert_eq!(spec.jobs["shop-staging-migrate"].from.as_deref(), Some("shop-staging-web"));
        assert!(spec.services["main"].logins.contains_key("shop-staging-reports"));
        assert!(spec.services.contains_key("web"), "production keeps its names");
        assert!(spec.aliases("shop-staging-web", "shop-staging-web", "shop-staging-worker").contains("web.innos"));
        assert!(spec.aliases("web", "web", "shop-staging-worker").is_empty(), "staging can't reach production by mistake");
    }

    #[test]
    fn an_environment_cant_share_production() {
        let problems = refused(SHOP, "bare");
        assert!(problems.contains("shop.example.com in bare too"), "{problems}");
        assert!(problems.contains("web would use the shop database in main"), "{problems}");
        assert!(problems.contains("reports would use the shop database"), "{problems}");
        assert!(!problems.contains("cache"), "{problems}");
        assert!(refused(SHOP, "preview").contains("no [environments.preview]"));
        let odd = "[environments.staging.servers]\nmax = 2\n";
        assert!(refused(odd, "staging").contains("not servers"));
        let long = format!("[services.{}]\nimage = \"x\"\n[environments.staging]\n", "a".repeat(60));
        assert!(refused(&long, "staging").contains("too long"));
    }

    #[test]
    fn production_ignores_its_environments() {
        let projects = BTreeMap::from([("shop".to_owned(), SHOP.to_owned())]);
        let merged = merge(CLUSTER, &projects).unwrap();
        let spec = parse_toml(&merged).unwrap();
        assert!(!spec.services.contains_key("web-staging"));
        assert_eq!(spec.services["web"].domains, ["shop.example.com"]);
        let needs = crate::deploy::reading::needs(&spec);
        assert!(needs.contains("environments"), "{needs:?}");
    }

    #[test]
    fn finds_the_project_an_environment_is_of() {
        assert_eq!(base("shop-staging", "staging"), Some("shop"));
        assert_eq!(base("staging", "staging"), None);
        assert_eq!(base("-staging", "staging"), None);
        assert_eq!(base("shopstaging", "staging"), None);
    }
}
