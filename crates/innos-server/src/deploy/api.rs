use std::collections::BTreeSet;

use innos::roles::{Permission, Reach};
use serde::{Deserialize, Serialize};

use super::{Problem, Spec};

/// The name the API has on the service network.
pub const HOST: &str = "innos";
pub const URL: &str = "http://innos/api/v1";
pub const TOKEN_ENV: &str = "INNOS_TOKEN";
pub const URL_ENV: &str = "INNOS_API_URL";
const GIVEN: [Permission; 4] = [
    Permission::See,
    Permission::Logs,
    Permission::Operate,
    Permission::Deploy,
];

/// What a service or job may ask of the cluster with the token it's given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiAccess {
    pub allow: BTreeSet<Permission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RawApi {
    List(Vec<String>),
    In(RawIn),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawIn {
    allow: Vec<String>,
    project: Option<String>,
}

pub(super) fn permissions(names: Vec<String>) -> Result<BTreeSet<Permission>, String> {
    names
        .iter()
        .map(|name| Permission::named(name).filter(|p| GIVEN.contains(p)).ok_or(name))
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(|name| format!("{name:?} isn't something api can allow. Use \"see\", \"logs\", \"operate\" or \"deploy\"."))
}

impl RawApi {
    pub fn check(self, problem: &mut impl FnMut(&str)) -> Option<ApiAccess> {
        let (allow, project) = match self {
            Self::List(allow) => (allow, None),
            Self::In(RawIn { allow, project }) => (allow, project),
        };
        match permissions(allow) {
            Ok(allow) if allow.is_empty() => {
                problem("List at least one permission in api, like api = [\"see\"].");
                None
            }
            Ok(allow) => Some(ApiAccess { allow, project }),
            Err(message) => {
                problem(&message);
                None
            }
        }
    }
}

impl Spec {
    fn asking(&self) -> impl Iterator<Item = (&String, &ApiAccess)> {
        let services = self.services.iter().filter_map(|(name, s)| Some((name, s.api.as_ref()?)));
        services.chain(self.jobs.iter().filter_map(|(name, j)| Some((name, j.api.as_ref()?))))
    }

    /// The services and jobs with a token for the API.
    pub fn api_users(&self) -> BTreeSet<String> {
        self.asking().map(|(name, _)| name.clone()).collect()
    }

    pub fn uses_api(&self) -> bool {
        self.asking().next().is_some() || !self.api.is_empty()
    }

    pub fn api_reach(&self, name: &str) -> Option<Reach> {
        let wanted = match self.services.get(name) {
            Some(service) => service.api.as_ref()?,
            None => self.jobs.get(name)?.api.as_ref()?,
        };
        let project = self.project_of(name).or(wanted.project.as_deref());
        Some(Reach::of(wanted.allow.iter().copied(), project))
    }

    pub(super) fn api_problems(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        for (name, wanted) in self.asking() {
            if let Some(project) = self.project_of(name) {
                if wanted.project.as_ref().is_some_and(|other| other != project) {
                    problems.push(Problem::service(
                        name,
                        format!("A service in the {project} project can only use the API for that project, so leave out project."),
                    ));
                }
                let given = self.api.get(project);
                let refused: Vec<String> = wanted
                    .allow
                    .iter()
                    .filter(|p| !given.is_some_and(|given| given.contains(p)))
                    .map(|p| format!("{:?}", p.name()))
                    .collect();
                if !refused.is_empty() {
                    let all: BTreeSet<Permission> = given.into_iter().flatten().chain(&wanted.allow).copied().collect();
                    let all: Vec<String> = all.iter().map(|p| format!("{:?}", p.name())).collect();
                    problems.push(Problem::service(
                        name,
                        format!(
                            "The {project} project may not use {} of the API. To let it, add api = [{}] to [projects.{project}] in the cluster file.",
                            refused.join(" and "),
                            all.join(", ")
                        ),
                    ));
                }
            } else if let Some(project) = &wanted.project
                && !crate::services::valid_name(project)
            {
                problems.push(Problem::service(name, "Set project in api to a project's name."));
            }
        }
        let taken = self.services.contains_key(HOST) || self.jobs.contains_key(HOST);
        if taken && self.asking().next().is_some() {
            problems.push(Problem::service(
                HOST,
                "innos is the address of the API, which other services in this file use. Give this one another name.",
            ));
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::deploy::{merge, parse_toml, reading::needs};

    #[test]
    fn a_service_asks_for_the_api() {
        let spec = parse_toml(
            r#"
            [services.report]
            image = "acme/report"
            background = true
            api = ["see", "logs"]

            [services.deployer]
            image = "acme/deployer"
            background = true
            api = { allow = ["deploy"], project = "shop" }

            [services.web]
            image = "acme/web"
            background = true

            [jobs.tidy]
            from = "report"
            command = ["tidy"]
            schedule = "0 3 * * *"
            "#,
        )
        .unwrap();
        assert!(needs(&spec).contains("api"));
        assert_eq!(spec.api_users().into_iter().collect::<Vec<_>>(), ["deployer", "report", "tidy"]);
        assert!(spec.api_reach("report").unwrap().may(Permission::Logs));
        let deployer = spec.api_reach("deployer").unwrap();
        assert!(deployer.may_in(Permission::Deploy, Some("shop")));
        assert!(!deployer.may_in(Permission::Deploy, Some("blog")));
        assert!(!deployer.may_in(Permission::See, Some("shop")));
        assert!(spec.api_reach("web").is_none());
    }

    #[test]
    fn a_project_only_gets_what_the_cluster_file_allows() {
        let shop = "[services.report]\nimage = 'acme/report'\nbackground = true\napi = ['see', 'operate']\n";
        let read = |root: &str| parse_toml(&merge(root, &BTreeMap::from([("shop".into(), shop.into())])).unwrap());
        let refused = read("[projects.shop]\napi = ['see']\n").unwrap_err();
        assert_eq!(
            refused[0].message,
            "The shop project may not use \"operate\" of the API. To let it, add api = [\"see\", \"operate\"] to [projects.shop] in the cluster file."
        );
        assert!(read("").is_err());
        let reach = read("[projects.shop]\napi = ['see', 'operate']\n").unwrap().api_reach("report").unwrap();
        assert!(reach.may_in(Permission::Operate, Some("shop")));
        assert!(!reach.may(Permission::Operate));
    }

    #[test]
    fn people_and_secrets_are_never_given_away() {
        for api in ["['people']", "['reveal']", "['root']", "[]", "{ allow = ['see'], as = 'admin' }"] {
            let file = format!("[services.a]\nimage = 'acme/a'\nbackground = true\napi = {api}\n");
            assert!(parse_toml(&file).is_err(), "{api}");
        }
        let taken = "[services.innos]\nimage = 'a'\nbackground = true\n";
        assert!(parse_toml(taken).is_ok());
        assert!(parse_toml(&format!("{taken}api = ['see']\n")).is_err());
    }
}
