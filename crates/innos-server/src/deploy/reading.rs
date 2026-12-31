use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use super::{Placement, ServiceSpec, Spec, parse_toml};
use crate::cluster::Deployed;

pub struct Feature {
    pub name: &'static str,
    pub used: fn(&Spec) -> bool,
}

// Every new deploy file key needs an entry, or servers that haven't updated yet can't read the file.
pub const FEATURES: &[Feature] = &[
    Feature {
        name: STACKED_COPIES,
        used: |spec| spec.services.values().any(ServiceSpec::needs_stacking),
    },
    Feature {
        name: "cloud-disks",
        used: |spec| spec.services.values().any(|s| !s.disks.is_empty()),
    },
    Feature {
        name: "database-disks",
        used: |spec| spec.services.values().any(|s| s.database.is_some() && !s.disks.is_empty()),
    },
    Feature {
        name: "disk-providers",
        used: |spec| !spec.providers.is_empty(),
    },
    Feature {
        name: "needs",
        used: |spec| {
            spec.services.values().any(|s| s.needs.is_some())
                || spec.jobs.values().any(|j| j.needs.is_some())
        },
    },
    Feature {
        name: "ready",
        used: |spec| {
            spec.services
                .values()
                .any(|s| s.container().is_some_and(|c| c.ready.is_some()))
        },
    },
    Feature {
        name: "h2c",
        used: |spec| spec.services.values().any(|s| s.h2c),
    },
    Feature {
        name: "own-encryption",
        used: |spec| spec.services.values().any(|s| s.sealed),
    },
    Feature {
        name: "proxy-datagrams",
        used: |spec| {
            let mut told = spec.services.values().filter(|s| s.visitors.as_ref().is_some_and(|v| v.proxy));
            told.any(|s| s.public.iter().any(|port| port.udp))
        },
    },
    Feature {
        name: "paths",
        used: |spec| spec.routes().keys().any(|address| address.contains('/')),
    },
    Feature {
        name: "wildcards",
        used: |spec| spec.routes().keys().any(|address| address.starts_with('*')),
    },
    Feature {
        name: "shared-domains",
        used: |spec| !spec.shares.is_empty(),
    },
    Feature {
        name: "dns",
        used: |spec| spec.services.values().any(|s| s.dns.is_some()),
    },
    Feature {
        name: "own-names",
        used: |spec| !spec.own.is_empty(),
    },
    Feature {
        name: "environments",
        used: |spec| !spec.environments.is_empty(),
    },
    Feature {
        name: "pool",
        used: |spec| spec.services.values().any(|s| s.limits.pool.is_some()),
    },
    Feature {
        name: "second-standby",
        used: |spec| spec.services.values().any(|s| s.database.is_some() && s.copies > 2),
    },
    Feature {
        name: "postgis",
        used: |spec| spec.services.values().any(|s| s.limits.postgis),
    },
    Feature {
        name: "scale-on-load",
        used: |spec| {
            spec.services
                .values()
                .filter_map(|s| s.scale.as_ref())
                .any(|scale| scale.requests.is_some() || scale.metric.is_some())
        },
    },
    Feature {
        name: "logs",
        used: |spec| spec.logs.is_some(),
    },
    Feature {
        name: "public-ports",
        used: |spec| spec.services.values().any(|s| !s.public.is_empty()),
    },
    Feature {
        name: "udp-between-services",
        used: |spec| {
            let mut all = spec.services.values().filter_map(|s| s.container());
            all.any(|c| !c.udp.is_empty())
        },
    },
    Feature {
        name: "sticky",
        used: |spec| spec.services.values().any(ServiceSpec::sticky),
    },
    Feature {
        name: "cloudflare-only",
        used: |spec| spec.services.values().any(ServiceSpec::only_cloudflare),
    },
    Feature {
        name: "every-server",
        used: |spec| spec.services.values().any(|s| s.every),
    },
    Feature {
        name: "tls-everywhere",
        used: |spec| {
            let engines = spec.services.values().filter(|s| s.tls).filter_map(|s| s.database.as_ref());
            engines.into_iter().any(|db| db.engine != crate::databases::Engine::Postgres)
        },
    },
    Feature {
        name: "rollout",
        used: Spec::has_rollouts,
    },
    Feature {
        name: "more-copies",
        used: |spec| spec.services.values().any(ServiceSpec::past_old_limits),
    },
    Feature {
        name: LABELS,
        used: |spec| {
            let mut on = spec.services.values().map(|s| &s.on).chain(spec.jobs.values().map(|j| &j.on));
            on.any(|on| matches!(on, Placement::Labels(_)))
                || spec.servers.as_ref().is_some_and(|servers| !servers.labels.is_empty())
        },
    },
    Feature {
        name: "several-containers",
        used: |spec| {
            let mut all = spec.services.values().filter_map(|s| s.container());
            all.any(|c| !c.with.is_empty())
        },
    },
    Feature {
        name: "gpus",
        used: |spec| {
            let jobs = spec.jobs.values().map(|j| &j.container);
            let mut all = spec.services.values().filter_map(|s| s.container()).chain(jobs);
            all.any(|c| c.gpus > 0)
        },
    },
    Feature {
        name: "reaches",
        used: |spec| {
            spec.services.values().any(|s| s.reaches.is_some())
                || spec.jobs.values().any(|j| j.reaches.is_some())
        },
    },
    Feature {
        name: "api",
        used: Spec::uses_api,
    },
    Feature {
        name: "shared-storage",
        used: Spec::shares_storage,
    },
    Feature {
        name: "dns-providers",
        used: |spec| spec.services.values().any(|s| s.dns_at.is_some()),
    },
    Feature {
        name: "own-certificates",
        used: |spec| spec.services.values().any(|s| s.certificate.is_some()),
    },
    Feature {
        name: "visitors",
        used: |spec| spec.services.values().any(|s| s.visitors.is_some()),
    },
    Feature {
        name: "project-limits",
        used: |spec| !spec.most.is_empty(),
    },
    Feature {
        name: "scale-to-zero",
        used: |spec| spec.services.values().filter_map(|s| s.scale.as_ref()).any(|scale| scale.min == 0),
    },
    Feature {
        name: "traces",
        used: |spec| spec.traces.is_some(),
    },
    Feature {
        name: "previews",
        used: |spec| spec.previews.is_some(),
    },
    Feature {
        name: "identity",
        used: |spec| spec.identity.is_some(),
    },
    Feature {
        name: "secret-files",
        used: |spec| {
            let jobs = spec.jobs.values().map(|j| &j.container);
            let mut all = spec.services.values().filter_map(|s| s.container()).chain(jobs);
            all.any(|c| !c.kept.is_empty())
        },
    },
    Feature {
        name: "priority",
        used: |spec| spec.services.values().any(|s| !s.priority.is_normal()),
    },
    Feature {
        name: "hooks",
        used: |spec| !spec.webhooks.is_empty() || !spec.checks.is_empty(),
    },
    Feature {
        name: JOB_RUNS,
        used: |spec| spec.jobs.values().any(super::JobSpec::queues),
    },
    Feature {
        name: crate::events::FEATURE,
        used: |_| false,
    },
    Feature {
        name: RECOVERY,
        used: |_| false,
    },
    Feature {
        name: READ_ADDRESSES,
        used: |_| false,
    },
    Feature {
        name: ROLES,
        used: |_| false,
    },
    Feature {
        name: ORG_ROLES,
        used: |_| false,
    },
    Feature {
        name: EMPTYING,
        used: |_| false,
    },
    Feature {
        name: FLEET_UPDATES,
        used: |_| false,
    },
];

pub const EMPTYING: &str = "empty-servers";
pub const FLEET_UPDATES: &str = "fleet-updates";

pub const JOB_RUNS: &str = "job-runs";
pub const RECOVERY: &str = "recovery";
pub const LABELS: &str = "labels";
pub const STACKED_COPIES: &str = "stacked-copies";
pub const READ_ADDRESSES: &str = "read-addresses";
pub const ROLES: &str = "roles";
pub const ORG_ROLES: &str = "org-roles";

pub fn known() -> Vec<String> {
    FEATURES.iter().map(|f| f.name.to_owned()).collect()
}

pub fn needs(spec: &Spec) -> BTreeSet<&'static str> {
    FEATURES
        .iter()
        .filter(|feature| (feature.used)(spec))
        .map(|feature| feature.name)
        .collect()
}

#[derive(Clone, Debug)]
pub enum Reading {
    Nothing,
    Current(Arc<Spec>),
    Stale(Arc<Spec>),
    Unreadable,
}

impl Reading {
    pub fn spec(&self) -> Option<&Spec> {
        match self {
            Self::Current(spec) | Self::Stale(spec) => Some(spec),
            Self::Nothing | Self::Unreadable => None,
        }
    }

    pub fn map(self, change: impl FnOnce(Arc<Spec>) -> Arc<Spec>) -> Self {
        match self {
            Self::Current(spec) => Self::Current(change(spec)),
            Self::Stale(spec) => Self::Stale(change(spec)),
            other => other,
        }
    }

    pub fn or_default(&self) -> Spec {
        self.spec().cloned().unwrap_or_default()
    }

    pub fn is_current(&self) -> bool {
        matches!(self, Self::Nothing | Self::Current(_))
    }
}

#[derive(Default)]
struct Held {
    source: Option<String>,
    read: bool,
    good: Option<Arc<Spec>>,
}

#[derive(Default)]
pub struct Book(Mutex<Held>);

impl Book {
    pub fn read(&self, deployed: Option<&Deployed>) -> Reading {
        let Some(deployed) = deployed else {
            return Reading::Nothing;
        };
        let mut held = self.0.lock().unwrap();
        if held.source.as_ref() != Some(&deployed.source) {
            match parse_toml(&deployed.source) {
                Ok(spec) => {
                    held.good = Some(Arc::new(spec));
                    held.read = true;
                }
                Err(problems) => {
                    held.read = false;
                    tracing::warn!(
                        problem = problems.first().map(|p| p.message.as_str()),
                        "this server can't read the deploy file"
                    );
                }
            }
            held.source = Some(deployed.source.clone());
        }
        match &held.good {
            Some(spec) if held.read => Reading::Current(spec.clone()),
            Some(spec) => {
                let mut spec = Spec::clone(spec);
                spec.services.retain(|name, _| deployed.services.contains(name));
                Reading::Stale(Arc::new(spec))
            }
            None => Reading::Unreadable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deployed(source: &str, services: &[&str]) -> Deployed {
        Deployed {
            source: source.into(),
            format: "toml".into(),
            services: services.iter().map(|s| (*s).to_owned()).collect(),
            applied_at: 1,
            by: "ada".into(),
            origin: crate::cluster::Origin::Editor,
            root: None,
            projects: Default::default(),
            claims: Default::default(),
            naming: Default::default(),
            repositories: Default::default(),
        }
    }

    const OLD: &str = "[services.web]\nimage = \"web\"\nport = 80\ndomains = [\"example.com\"]\nreached_by = [\"api\"]\n\
                       [services.api]\nimage = \"api\"\n[services.gone]\nimage = \"gone\"\n";
    const NEWER: &str = "[services.web]\nimage = \"web\"\nfrom_the_future = true\n[services.api]\nimage = \"api\"\n";

    #[test]
    fn keeps_the_last_file_it_could_read() {
        let book = Book::default();
        assert!(matches!(book.read(None), Reading::Nothing));
        let old = book.read(Some(&deployed(OLD, &["web", "api", "gone"])));
        assert!(old.is_current());
        let newer = book.read(Some(&deployed(NEWER, &["web", "api"])));
        assert!(!newer.is_current());
        let Reading::Stale(spec) = &newer else {
            panic!("{newer:?}");
        };
        assert_eq!(spec.routes().get("example.com").map(String::as_str), Some("web"));
        assert_eq!(spec.reachers("web"), Some(["api".to_owned()].into()));
        assert!(!spec.services.contains_key("gone"));
        assert!(book.read(Some(&deployed(OLD, &["web", "api", "gone"]))).is_current());
    }

    #[test]
    fn says_so_when_it_never_read_one() {
        let reading = Book::default().read(Some(&deployed(NEWER, &["web", "api"])));
        assert!(matches!(reading, Reading::Unreadable));
        assert!(!reading.is_current() && reading.spec().is_none());
    }

    #[test]
    fn files_only_need_the_features_they_use() {
        let spec = parse_toml(OLD).unwrap();
        assert!(needs(&spec).iter().all(|name| known().iter().any(|k| k == name)));
        let names = known().into_iter().collect::<BTreeSet<_>>();
        assert_eq!(names.len(), FEATURES.len(), "each feature has a name of its own");
    }
}
