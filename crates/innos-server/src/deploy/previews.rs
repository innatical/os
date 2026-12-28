use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use super::{Problem, Spec, address, duration, limits};

pub const NAME: &str = "preview";
const EACH: &str = "each";
const NUMBER: &str = "{number}";
const MOST_IDLE: u64 = 90 * 24 * 60 * 60;

/// Which projects get a copy of themselves for each pull request, and what those may use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Previews {
    pub projects: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Seconds without a new version until one is removed.
    pub idle: u64,
    pub count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub most: Option<limits::Most>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub databases: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub secrets: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawPreviews {
    projects: BTreeSet<String>,
    domain: Option<String>,
    idle: Option<String>,
    count: Option<usize>,
    most: Option<limits::RawMost>,
    #[serde(default)]
    databases: BTreeSet<String>,
    #[serde(default)]
    secrets: BTreeSet<String>,
}

impl RawPreviews {
    pub fn check(self) -> Result<Previews, String> {
        let wrong = |text: &str| format!("In [previews], {text}");
        if self.projects.is_empty() || !self.projects.iter().all(|name| crate::services::valid_name(name)) {
            return Err(wrong("list the projects that may have them, like projects = [\"shop\"]."));
        }
        let domain = self.domain.map(|domain| domain.trim().trim_start_matches("*.").to_lowercase());
        if domain.as_ref().is_some_and(|domain| !address::valid_host(domain)) {
            return Err(wrong("set domain to one that previews get names under, like \"preview.example.com\"."));
        }
        let idle = self.idle.map_or(Some(7 * 24 * 60 * 60), |text| duration(&text).map(|idle| idle.as_secs()));
        let Some(idle) = idle.filter(|idle| (60 * 60..=MOST_IDLE).contains(idle)) else {
            return Err(wrong("set idle to a time between 1h and 90d."));
        };
        let count = self.count.unwrap_or(20);
        if !(1..=500).contains(&count) {
            return Err(wrong("set count to a number from 1 to 500."));
        }
        if self.secrets.iter().any(|name| !name.contains('/')) {
            return Err(wrong("write each secret with its vault in front, like \"shared/NPM_TOKEN\"."));
        }
        Ok(Previews {
            projects: self.projects,
            domain,
            idle,
            count,
            most: self.most.map(limits::RawMost::check).transpose().map_err(wrong)?,
            databases: self.databases,
            secrets: self.secrets,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preview<'a> {
    pub base: &'a str,
    pub number: u64,
    /// The vault that all previews of a project share.
    pub vault: &'a str,
}

fn digits(text: &str) -> Option<u64> {
    let number = text.parse().ok().filter(|number| *number > 0)?;
    (text == u64::to_string(&number)).then_some(number)
}

/// The pull request that an environment is for.
pub fn number(environment: &str) -> Option<u64> {
    digits(environment.strip_prefix(NAME)?.strip_prefix('-')?)
}

pub fn environment(number: u64) -> String {
    format!("{NAME}-{number}")
}

impl Previews {
    pub fn of<'a>(&self, project: &'a str) -> Option<Preview<'a>> {
        let (vault, number) = project.rsplit_once('-')?;
        let base = vault.strip_suffix(NAME)?.strip_suffix('-')?;
        let number = digits(number)?;
        self.projects.contains(base).then_some(Preview { base, number, vault })
    }

    /// Whether a service has a name that only previews use. Their data goes away with them.
    pub fn owns(&self, service: &str) -> bool {
        self.projects.iter().any(|base| {
            let rest = service.strip_prefix(base.as_str()).and_then(|rest| rest.strip_prefix('-'));
            let rest = rest.and_then(|rest| rest.strip_prefix(NAME)?.strip_prefix('-'));
            rest.and_then(|rest| rest.split_once('-')).is_some_and(|(number, _)| digits(number).is_some())
        })
    }
}

pub fn rules(root: &str) -> Option<Previews> {
    let file: Table = toml::from_str(root).ok()?;
    let raw: RawPreviews = file.get("previews")?.clone().try_into().ok()?;
    raw.check().ok()
}

/// What `[environments.preview]` changes for one pull request, if it's for those.
pub(super) fn changes(environments: &Table, number: u64) -> Option<Table> {
    let mut changes = environments.get(NAME)?.as_table()?.clone();
    if changes.remove(EACH)?.as_str() != Some("pull_request") {
        return None;
    }
    changes.iter_mut().for_each(|(_, value)| fill(value, number));
    Some(changes)
}

pub(super) fn is_template(changes: &Table) -> bool {
    changes.contains_key(EACH)
}

fn fill(value: &mut Value, number: u64) {
    match value {
        Value::String(text) if text.contains(NUMBER) => *text = text.replace(NUMBER, &number.to_string()),
        Value::Array(list) => list.iter_mut().for_each(|value| fill(value, number)),
        Value::Table(table) => table.iter_mut().for_each(|(_, value)| fill(value, number)),
        _ => {}
    }
}

fn entries<'a>(file: &'a mut Table, section: &str) -> impl Iterator<Item = (String, &'a mut Table)> {
    let section = file.get_mut(section).and_then(Value::as_table_mut);
    section.into_iter().flatten().filter_map(|(name, entry)| Some((name.clone(), entry.as_table_mut()?)))
}

/// Production's domains under the domain for previews, one name for each host so that paths still work.
fn moved(domains: &Value, preview: Preview, domain: Option<&str>) -> Value {
    let Some(domain) = domain else {
        return Value::Array(Vec::new());
    };
    let mut found = BTreeSet::new();
    for address in domains.as_array().into_iter().flatten().filter_map(Value::as_str) {
        let (host, path) = match address.split_once('/') {
            Some((host, path)) => (host, format!("/{path}")),
            None => (address, String::new()),
        };
        let label = host.trim().split('.').next().unwrap_or_default().to_lowercase();
        if label == "*" || label.is_empty() {
            continue;
        }
        let Preview { base, number, .. } = preview;
        found.insert(match label == base {
            true => format!("{base}-{number}.{domain}{path}"),
            false => format!("{label}-{base}-{number}.{domain}{path}"),
        });
    }
    Value::Array(found.into_iter().map(Value::String).collect())
}

/// Leaves out what a preview can't or shouldn't share with production, unless the file says something else for it.
pub(super) fn adapt(file: &mut Table, changes: &Table, preview: Preview, rules: &Previews) {
    let set = |section: &str, name: &str, key: &str| {
        let entry = changes.get(section).and_then(|section| section.get(name));
        entry.is_some_and(|entry| entry.get(key).is_some())
    };
    for section in ["services", "databases"] {
        for (name, entry) in entries(file, section) {
            let off = Table::from_iter([("enabled".to_owned(), Value::Boolean(false))]);
            entry.insert("backups".into(), Value::Table(off));
            entry.insert("priority".into(), Value::String("low".into()));
            if entry.contains_key("copies") && !set(section, &name, "copies") {
                entry.insert("copies".into(), Value::Integer(1));
                entry.remove("synchronous");
            }
            for key in ["public", "dns", "tunnel", "certificate", "rollout"] {
                if !set(section, &name, key) {
                    entry.remove(key);
                }
            }
            if let Some(domains) = entry.get_mut("domains").filter(|_| !set(section, &name, "domains")) {
                *domains = moved(domains, preview, rules.domain.as_deref());
            }
            if section == "databases" && !set(section, &name, "disk") {
                entry.remove("disk");
            }
            let volumes = entry.get_mut("volumes").and_then(Value::as_table_mut);
            for (_, volume) in volumes.into_iter().flatten() {
                if let Some(path) = volume.get("path").cloned() {
                    *volume = path;
                }
            }
        }
    }
}

impl Spec {
    pub fn preview_of<'a>(&self, project: &'a str) -> Option<Preview<'a>> {
        self.previews.as_ref()?.of(project)
    }

    /// The limits that a project has, of its own or because it's a preview.
    pub(super) fn all_limits(&self) -> BTreeMap<&str, &limits::Most> {
        let mut found: BTreeMap<&str, &limits::Most> = BTreeMap::new();
        if let Some(previews) = &self.previews
            && let Some(most) = &previews.most
        {
            let previews = self.projects.keys().filter(|project| previews.of(project).is_some());
            found.extend(previews.map(|project| (project.as_str(), most)));
        }
        found.extend(self.most.iter().map(|(project, most)| (project.as_str(), most)));
        found
    }

    pub(super) fn preview_problems(&self) -> Vec<Problem> {
        let Some(previews) = &self.previews else {
            return Vec::new();
        };
        let in_preview = |name: &str| self.project_of(name).is_some_and(|project| previews.of(project).is_some());
        let mut problems = Vec::new();
        let mut problem = |name: &str, text: String| problems.push(Problem::service(name, text));
        for name in self.services.keys().chain(self.jobs.keys()) {
            if previews.owns(name) && !in_preview(name) {
                problem(name, format!("Names like {name} are only for previews. Pick another one."));
            }
        }
        for (name, service) in self.services.iter().filter(|(name, _)| in_preview(name)) {
            for host in service.domains.iter().map(|domain| address::host(domain)) {
                let under = |domain: &String| host.strip_suffix(domain.as_str()).is_some_and(|rest| rest.ends_with('.'));
                match &previews.domain {
                    Some(domain) if under(domain) => {}
                    Some(domain) => problem(name, format!("{host} isn't under {domain}, and previews can't use any other domain.")),
                    None => problem(name, "Previews have no domains until [previews] in the cluster file sets domain.".into()),
                }
            }
            for (key, used) in [
                ("public", !service.public.is_empty()),
                ("dns", service.dns.is_some()),
                ("tunnel", service.tunnel.is_some()),
                ("certificate", service.certificate.is_some()),
            ] {
                if used {
                    problem(name, format!("A preview can't use {key}. Leave it out of [environments.preview]."));
                }
            }
        }
        for (name, secrets, databases) in self.users().filter(|(name, _, _)| in_preview(name)) {
            for secret in secrets.iter().filter(|secret| secret.contains('/') && !previews.secrets.contains(*secret)) {
                problem(name, format!("Previews can't read {secret}. Give them a value of their own, or allow it with secrets under [previews] in the cluster file."));
            }
            let others = databases.keys().filter(|database| self.project_of(database) != self.project_of(name));
            for database in others.filter(|database| !previews.databases.contains(*database)) {
                problem(name, format!("Previews can't use {database}. Put a database in the project's own file, or allow it with databases under [previews] in the cluster file."));
            }
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{environments::expand, merge_as, parse_toml, reading::needs};

    const ROOT: &str = r#"
        [previews]
        projects = ["shop"]
        domain = "preview.example.com"
        most = { memory = "2g" }
        [databases.main]
        engine = "postgres"
    "#;

    const SHOP: &str = r#"
        [services.web]
        image = "acme/shop"
        port = 3000
        copies = { min = 2, max = 9 }
        memory = "512m"
        priority = "high"
        public = ["2525"]
        domains = ["shop.example.com", "shop.example.com/api", "www.example.com"]
        volumes = { files = { path = "/files", disk = "20g" }, cache = "/cache" }
        databases = ["store"]
        secrets = ["API_KEY"]

        [databases.store]
        engine = "postgres"
        copies = 2
        disk = "20g"
        synchronous = true
        memory = "512m"

        [environments.preview]
        each = "pull_request"
        [environments.preview.services.web]
        env = { TITLE = "Preview {number}" }
    "#;

    fn problems(found: Vec<Problem>) -> String {
        found.into_iter().map(|problem| problem.message).collect::<Vec<_>>().join("\n")
    }

    fn read(root: &str, shop: &str, environment: &str) -> Result<Spec, String> {
        let project = format!("shop-{environment}");
        let rules = rules(root);
        let source = expand(shop, &project, environment, true, rules.as_ref()).map_err(problems)?;
        let projects = BTreeMap::from([(project.clone(), source)]);
        parse_toml(&merge_as(root, &projects, &BTreeMap::from([(project, true)])).map_err(problems)?).map_err(problems)
    }

    #[test]
    fn a_pull_request_gets_a_small_copy_of_its_own() {
        let spec = read(ROOT, SHOP, "preview-42").unwrap();
        assert!(needs(&spec).contains("previews"));
        let web = &spec.services["shop-preview-42-web"];
        assert_eq!((web.copies, &web.scale, web.public.len(), web.disks.len()), (1, &None, 0, 0));
        assert_eq!(web.priority, crate::deploy::room::Priority::Low);
        let mut domains = web.domains.clone();
        domains.sort();
        assert_eq!(domains, ["shop-42.preview.example.com", "shop-42.preview.example.com/api", "www-shop-42.preview.example.com"]);
        assert_eq!(web.container().unwrap().env["TITLE"], "Preview 42");
        assert_eq!(web.container().unwrap().volumes["files"], "/files");
        assert!(web.backups.as_ref().is_some_and(|policy| !policy.enabled));
        let store = &spec.services["shop-preview-42-store"];
        assert_eq!((store.copies, store.synchronous, store.disks.len()), (1, false, 0));
        let lookup = spec.lookup("shop-preview-42-web");
        assert_eq!((lookup.project, lookup.preview), (Some("shop-preview-42"), Some("shop-preview")));
        assert_eq!(spec.limits_of("shop-preview-42").len(), 1);
    }

    #[test]
    fn a_preview_cant_reach_what_production_has() {
        let refused = |changes: &str| read(ROOT, &format!("{SHOP}{changes}\n"), "preview-42").unwrap_err();
        assert!(refused("secrets = ['billing/STRIPE_KEY']").contains("can't read billing/STRIPE_KEY"));
        assert!(refused("databases = { main = 'shop-{number}' }").contains("can't use main"));
        assert!(refused("domains = ['shop.example.org']").contains("isn't under preview.example.com"));
        assert!(refused("domains = ['evilpreview.example.com']").contains("isn't under"));
        assert!(refused("public = ['2626']").contains("can't use public"));
        assert!(refused("memory = '4g'").contains("may have 2 GB of memory"));

        let allowed = ROOT.replace("[databases", "databases = ['main']\nsecrets = ['billing/STRIPE_KEY']\n[databases");
        let changes = "secrets = ['billing/STRIPE_KEY']\ndatabases = { main = 'shop-{number}' }\n";
        let spec = read(&allowed, &format!("{SHOP}{changes}"), "preview-42").unwrap();
        assert_eq!(spec.services["shop-preview-42-web"].databases["main"].database, "shop-42");
    }

    #[test]
    fn previews_have_to_be_turned_on() {
        assert!(read("", SHOP, "preview-42").unwrap_err().contains("[previews]"));
        assert!(read(&ROOT.replace("'shop'", "'blog'").replace("\"shop\"", "\"blog\""), SHOP, "preview-42").is_err());
        assert!(read(ROOT, SHOP, "preview").unwrap_err().contains("each pull request"));
        assert!(read(ROOT, &SHOP.replace("each = \"pull_request\"", ""), "preview-42").is_err());
        assert!(read(ROOT, SHOP, "preview-042").is_err());
        for wrong in ["projects = []", "projects = ['shop']\nidle = '5m'", "projects = ['shop']\ndomain = 'a b'", "projects = ['shop']\nsecrets = ['KEY']"] {
            assert!(parse_toml(&format!("[previews]\n{wrong}\n")).is_err(), "{wrong}");
        }
    }

    #[test]
    fn knows_which_names_are_previews() {
        let rules = rules(ROOT).unwrap();
        assert_eq!(rules.of("shop-preview-42"), Some(Preview { base: "shop", number: 42, vault: "shop-preview" }));
        for other in ["shop", "shop-preview", "shop-preview-0", "shop-preview-x", "blog-preview-42", "preview-42", "shop-preview-+4"] {
            assert_eq!(rules.of(other), None, "{other}");
        }
        assert!(rules.owns("shop-preview-42-web"));
        for other in ["shop-web", "shop-preview-web", "shop-preview-42", "blog-preview-42-web"] {
            assert!(!rules.owns(other), "{other}");
        }
        let taken = format!("{ROOT}\n[services.shop-preview-7-web]\nimage = 'a'\nport = 80\n");
        assert!(problems(parse_toml(&taken).unwrap_err()).contains("only for previews"));
    }
}
