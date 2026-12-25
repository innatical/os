use std::{
    collections::{BTreeMap, BTreeSet},
    net::Ipv6Addr,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Problem, RawVolume, Spec};

const NAMED: &str = "innos-shared-";
const VERSIONS: [&str; 4] = ["3", "4", "4.1", "4.2"];
const DEFAULT_VERSION: &str = "4.1";

/// A folder on a file server, which every copy can use at once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shared {
    pub path: String,
    pub from: Folder,
    pub version: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Folder {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawShared {
    pub path: String,
    shared: String,
    #[serde(default)]
    read_only: bool,
    version: Option<toml::Value>,
}

impl Folder {
    pub fn read(text: &str) -> Option<Self> {
        let (host, path) = text.strip_prefix("nfs://")?.split_once('/')?;
        let (host, port) = match host.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
            Some((address, rest)) => {
                address.parse::<Ipv6Addr>().ok()?;
                (address, rest.strip_prefix(':').map_or(rest.is_empty().then_some(None), |p| Some(Some(p)))?)
            }
            None => host.split_once(':').map_or((host, None), |(host, port)| (host, Some(port))),
        };
        let port = match port {
            Some(port) => Some(port.parse().ok().filter(|port| *port > 0)?),
            None => None,
        };
        let named = |c: u8| c.is_ascii_alphanumeric() || b".-".contains(&c);
        let host_ok = (1..=253).contains(&host.len()) && (host.contains(':') || host.bytes().all(named));
        let path = path.trim_end_matches('/');
        let path_ok = path.len() <= 1000
            && !path.contains(|c: char| c.is_control() || c == ',')
            && path.split('/').all(|part| part != ".." && part != ".")
            && !path.contains("//");
        (host_ok && !host.starts_with(['-', '.']) && path_ok).then(|| Self {
            host: host.to_lowercase(),
            port,
            path: format!("/{path}"),
        })
    }

    /// Whether `other` is this folder or one inside it.
    fn holds(&self, other: &Self) -> bool {
        let inside = other.path.strip_prefix(self.path.trim_end_matches('/'));
        (&self.host, self.port) == (&other.host, other.port)
            && inside.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }
}

impl std::fmt::Display for Folder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.host.contains(':') {
            true => write!(f, "nfs://[{}]", self.host)?,
            false => write!(f, "nfs://{}", self.host)?,
        }
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        f.write_str(&self.path)
    }
}

impl Shared {
    fn options(&self) -> String {
        let mut options = vec![
            format!("addr={}", self.from.host),
            format!("vers={}", self.version),
            "hard".into(),
            "timeo=600".into(),
            "retrans=2".into(),
        ];
        let old = self.version == "3";
        if old {
            options.extend(["nolock".into(), "proto=tcp".into()]);
        }
        if let Some(port) = self.from.port {
            options.push(format!("port={port}"));
            if old {
                options.extend([format!("mountport={port}"), "mountproto=tcp".into()]);
            }
        }
        options.push(if self.read_only { "ro" } else { "rw" }.into());
        options.join(",")
    }

    pub fn mount(&self, volume: &str) -> Value {
        json!({
            "type": "volume",
            "source": volume,
            "target": self.path,
            "read_only": self.read_only,
            "volume": { "nocopy": true },
        })
    }

    /// The volume for Docker. Its name changes with the address, because Docker keeps the options a volume was made with.
    pub fn volume(&self, service: &str) -> Value {
        let (options, device) = (self.options(), format!(":{}", self.from.path));
        let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, format!("{options}\n{device}").as_bytes());
        let short: String = hash.as_ref().iter().take(6).map(|b| format!("{b:02x}")).collect();
        json!({
            "name": format!("{NAMED}{service}-{short}"),
            "driver": "local",
            "driver_opts": { "type": "nfs", "o": options, "device": device },
        })
    }
}

pub fn is_shared(volume: &str) -> bool {
    volume.starts_with(NAMED)
}

pub(super) fn check(volumes: &BTreeMap<String, RawVolume>, problem: &mut impl FnMut(&str)) -> BTreeMap<String, Shared> {
    let mut found = BTreeMap::new();
    for (name, volume) in volumes {
        let RawVolume::Shared(raw) = volume else {
            continue;
        };
        let Some(from) = Folder::read(&raw.shared) else {
            problem(&format!("Set shared of {name} to a folder on a file server, like \"nfs://10.0.0.5/media\"."));
            continue;
        };
        let version = match &raw.version {
            None => DEFAULT_VERSION.to_owned(),
            Some(toml::Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
        };
        if !VERSIONS.contains(&version.as_str()) {
            problem(&format!("Set the NFS version of {name} to \"3\", \"4\", \"4.1\" or \"4.2\"."));
        }
        found.insert(name.clone(), Shared { path: raw.path.clone(), from, version, read_only: raw.read_only });
    }
    found
}

pub(super) fn allowed(storage: Vec<String>) -> Result<BTreeSet<Folder>, String> {
    let read = |text: String| {
        Folder::read(&text).ok_or_else(|| format!("{text} in storage isn't a folder on a file server, like \"nfs://10.0.0.5/media\"."))
    };
    storage.into_iter().map(read).collect()
}

impl Spec {
    fn sharing(&self) -> impl Iterator<Item = (&String, &Shared)> {
        let services = self.services.iter().filter_map(|(name, s)| Some((name, s.container()?)));
        let jobs = self.jobs.iter().map(|(name, job)| (name, &job.container));
        services.chain(jobs).flat_map(|(name, container)| container.shared.values().map(move |shared| (name, shared)))
    }

    pub fn shares_storage(&self) -> bool {
        self.sharing().next().is_some() || !self.storage.is_empty()
    }

    /// Servers mount these folders themselves, so a project may only use the ones it was given.
    pub(super) fn storage_problems(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        for (name, shared) in self.sharing() {
            let Some(project) = self.project_of(name) else {
                continue;
            };
            let given = self.storage.get(project);
            if !given.is_some_and(|given| given.iter().any(|folder| folder.holds(&shared.from))) {
                problems.push(Problem::service(
                    name,
                    format!(
                        "The {project} project may not use {0}. To let it, add storage = [\"{0}\"] to [projects.{project}] in the cluster file.",
                        shared.from
                    ),
                ));
            }
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{merge, parse_toml, reading::needs};

    #[test]
    fn folders_are_read_from_addresses() {
        let read = |text: &str| Folder::read(text).map(|folder| folder.to_string());
        for good in ["nfs://10.0.0.5/media", "nfs://nas.local:2049/a/b", "nfs://[fd00::5]/media", "nfs://[fd00::5]:99/x", "nfs://fs-1/"] {
            assert_eq!(read(good).as_deref(), Some(good), "{good}");
        }
        assert_eq!(read("nfs://NAS/media/").as_deref(), Some("nfs://nas/media"));
        for bad in [
            "10.0.0.5/media",
            "nfs://10.0.0.5",
            "nfs:///media",
            "nfs://a/b,rw",
            "nfs://a/../b",
            "nfs://a,b/c",
            "nfs://a:0/b",
            "nfs://a:port/b",
            "nfs://[nope]/b",
            "nfs://-o/b",
            "smb://a/b",
        ] {
            assert!(read(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn every_copy_can_use_shared_storage() {
        let text = r#"
            [services.web]
            image = "acme/web"
            port = 80
            copies = { min = 2, max = 60 }
            volumes = { media = { path = "/media", shared = "nfs://10.0.0.5/media" } }

            [services.web.with.scan]
            image = "acme/scan"
            volumes = { media = "/in" }

            [jobs.tidy]
            from = "web"
            command = ["tidy"]
            schedule = "@daily"

            [jobs.count]
            image = "acme/count"
            schedule = "@daily"
            volumes = { media = { path = "/m", shared = "nfs://10.0.0.5/media", read_only = true, version = 3 } }
        "#;
        let spec = parse_toml(text).unwrap();
        assert!(needs(&spec).contains("shared-storage"));
        let web = &spec.services["web"];
        assert!(web.stateless() && web.stacks());
        let container = web.container().unwrap();
        assert!(container.volumes.is_empty());
        assert_eq!(container.with["scan"].shared["media"].path, "/in");
        assert_eq!(spec.jobs["tidy"].container.shared["media"].path, "/media");
        let count = &spec.jobs["count"].container.shared["media"];
        assert!(count.options().ends_with("vers=3,hard,timeo=600,retrans=2,nolock,proto=tcp,ro"), "{}", count.options());

        let shared = &container.shared["media"];
        let volume = shared.volume("web");
        assert_eq!(volume["driver_opts"]["device"], ":/media");
        assert_eq!(volume["driver_opts"]["o"], "addr=10.0.0.5,vers=4.1,hard,timeo=600,retrans=2,rw");
        assert!(is_shared(volume["name"].as_str().unwrap()));
        let moved = Shared { from: Folder::read("nfs://10.0.0.6/media").unwrap(), ..shared.clone() };
        assert_ne!(moved.volume("web")["name"], volume["name"]);
    }

    #[test]
    fn it_can_be_next_to_other_volumes() {
        let with = |volumes: &str| parse_toml(&format!("[services.web]\nimage = \"a\"\nbackground = true\n{volumes}"));
        let both = "volumes = { data = \"/data\", media = { path = \"/media\", shared = \"nfs://nas/media\" } }";
        let spec = with(both).unwrap();
        assert!(!spec.services["web"].stateless());
        assert_eq!(spec.services["web"].container().unwrap().volumes.len(), 1);
        for wrong in [
            "volumes = { data = \"/data\", media = { path = \"/data\", shared = \"nfs://nas/media\" } }",
            "volumes = { media = { path = \"/media\", shared = \"nas/media\" } }",
            "volumes = { media = { path = \"media\", shared = \"nfs://nas/media\" } }",
            "volumes = { media = { path = \"/media\", shared = \"nfs://nas/media\", version = 5 } }",
        ] {
            assert!(with(wrong).is_err(), "{wrong}");
        }
        assert!(parse_toml("[jobs.x]\nimage = \"a\"\nschedule = \"@daily\"\nvolumes = { a = \"/a\" }").is_err());
    }

    #[test]
    fn a_project_only_uses_folders_it_was_given() {
        let shop = "[services.web]\nimage = 'a'\nbackground = true\nvolumes = { media = { path = '/m', shared = 'nfs://nas/media/shop' } }\n";
        let read = |root: &str| parse_toml(&merge(root, &BTreeMap::from([("shop".into(), shop.into())])).unwrap());
        let refused = read("[projects.shop]\nstorage = ['nfs://nas/media/sh']\n").unwrap_err();
        assert_eq!(
            refused[0].message,
            "The shop project may not use nfs://nas/media/shop. To let it, add storage = [\"nfs://nas/media/shop\"] to [projects.shop] in the cluster file."
        );
        assert!(read("[projects.shop]\n").is_err());
        assert!(read("[projects.shop]\nstorage = ['nfs://nas/media']\n").is_ok());
        assert!(read("[projects.shop]\nstorage = ['nfs://nas/']\n").is_ok());
        assert!(read("[projects.shop]\nstorage = ['nas']\n").is_err());
    }
}
