use serde::{Deserialize, Serialize};

use super::{
    Problem, Source, Spec,
    container::size,
    disks,
    room::{cores_text, memory_text, millis},
};

/// The most that the services and jobs of a project may use together.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Most {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    memory: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    millis: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    copies: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disk: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gpus: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawMost {
    memory: Option<toml::Value>,
    cpus: Option<toml::Value>,
    copies: Option<u64>,
    disk: Option<toml::Value>,
    gpus: Option<u64>,
}

impl RawMost {
    pub fn check(self) -> Result<Most, &'static str> {
        let read = |value: Option<toml::Value>, read: fn(&toml::Value) -> Option<u64>, wrong| match value {
            Some(value) => read(&value).map(Some).ok_or(wrong),
            None => Ok(None),
        };
        let cpus = |value: &toml::Value| {
            let cpus = value.as_float().or(value.as_integer().map(|n| n as f64))?;
            (0.001..=100_000.0).contains(&cpus).then(|| millis(cpus))
        };
        let most = Most {
            memory: read(self.memory, size, "set memory in most to a size like \"8g\".")?,
            millis: read(self.cpus, cpus, "set cpus in most to a number like 4.")?,
            copies: self.copies,
            disk: read(self.disk, disks::gigabytes, "set disk in most to a size in whole gigabytes, like \"100g\".")?,
            gpus: self.gpus,
        };
        match most == Most::default() {
            true => Err("list at least one of memory, cpus, copies, disk and gpus in most."),
            false => Ok(most),
        }
    }
}

struct Part<'a> {
    name: &'a String,
    copies: u64,
    memory: Option<u64>,
    millis: Option<u64>,
    disk: u64,
    gpus: u64,
    every: bool,
}

struct Total {
    what: &'static str,
    used: u64,
    most: u64,
    say: fn(u64) -> String,
}

impl Spec {
    fn parts<'a>(&'a self, project: &'a str) -> impl Iterator<Item = Part<'a>> {
        let services = self.services.iter().map(|(name, service)| {
            let container = service.container();
            let (memory, cpus) = match &service.source {
                Source::Container(c) => c.most(),
                Source::Database => (service.limits.memory, service.limits.cpus.map(millis)),
                Source::Store(_) => {
                    let needs = service.needs.unwrap_or_default();
                    (needs.memory, needs.millis)
                }
            };
            Part {
                name,
                copies: service.scale.as_ref().map_or(service.copies, |scale| scale.max).into(),
                memory,
                millis: cpus,
                disk: service.disks.values().sum(),
                gpus: container.map_or(0, |c| c.gpus),
                every: service.every,
            }
        });
        let jobs = self.jobs.iter().map(|(name, job)| {
            let (memory, millis) = job.container.most();
            Part {
                name,
                copies: job.parallel() as u64,
                memory,
                millis,
                disk: 0,
                gpus: job.container.gpus,
                every: false,
            }
        });
        services.chain(jobs).filter(move |part| self.project_of(part.name) == Some(project))
    }

    fn totals(&self, project: &str) -> Vec<Total> {
        let Some(most) = self.all_limits().remove(project) else {
            return Vec::new();
        };
        let sum = |each: fn(&Part) -> u64| {
            self.parts(project).fold(0u64, |sum, part| sum.saturating_add(each(&part).saturating_mul(part.copies)))
        };
        let totals: [(_, _, fn(&Part) -> u64, fn(u64) -> String); 5] = [
            ("memory", most.memory, |p| p.memory.unwrap_or(0), |n| format!("{} of memory", memory_text(n))),
            ("cpus", most.millis, |p| p.millis.unwrap_or(0), cores_text),
            ("copies", most.copies, |_| 1, |n| if n == 1 { "1 copy".into() } else { format!("{n} copies") }),
            ("disk", most.disk, |p| p.disk, |n| format!("{n} GB on cloud disks")),
            ("gpus", most.gpus, |p| p.gpus, |n| if n == 1 { "1 GPU".into() } else { format!("{n} GPUs") }),
        ];
        totals
            .into_iter()
            .filter_map(|(what, most, each, say)| Some(Total { what, used: sum(each), most: most?, say }))
            .collect()
    }

    /// How much of its limits a project has given out, for people.
    pub fn limits_of(&self, project: &str) -> Vec<String> {
        self.totals(project)
            .iter()
            .map(|total| format!("{} at most, and up to {} in use", (total.say)(total.most), (total.say)(total.used)))
            .collect()
    }

    pub(super) fn limit_problems(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        for (project, most) in self.all_limits() {
            let place = match self.most.contains_key(project) {
                true => format!("[projects.{project}]"),
                false => "[previews]".to_owned(),
            };
            for part in self.parts(project) {
                if part.every {
                    problems.push(Problem::service(
                        part.name,
                        format!("The {project} project has limits, so its services can't run on every server. Set copies to a number, or move this one to the cluster file."),
                    ));
                }
                let unsaid = [
                    ("memory", most.memory.is_some() && part.memory.is_none()),
                    ("cpus", most.millis.is_some() && part.millis.is_none()),
                ];
                for (what, _) in unsaid.iter().filter(|(_, unsaid)| *unsaid) {
                    problems.push(Problem::service(
                        part.name,
                        format!("The {project} project has a limit on {what}, so set {what} to the most that each copy may use."),
                    ));
                }
            }
            for total in self.totals(project).iter().filter(|total| total.used > total.most) {
                problems.push(Problem::file(format!(
                    "The {project} project may have {}, and this adds up to {}. Lower that, or raise {} of most under {place} in the cluster file.",
                    (total.say)(total.most),
                    (total.say)(total.used),
                    total.what
                )));
            }
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::deploy::{Spec, merge, parse_toml, reading::needs};

    const SHOP: &str = r#"
        [services.web]
        image = "acme/web"
        background = true
        memory = "1g"
        cpus = 0.5
        copies = { min = 1, max = 4, cpu = 50 }

        [databases.main]
        engine = "postgres"
        memory = "2g"
        cpus = 1
        copies = 2

        [jobs.tidy]
        image = "acme/web"
        command = ["tidy"]
        schedule = "0 3 * * *"
        memory = "512m"
        cpus = 1
    "#;

    fn read(most: &str, shop: &str) -> Result<Spec, String> {
        let root = format!("[projects.shop]\nmost = {most}\n");
        let merged = merge(&root, &BTreeMap::from([("shop".into(), shop.into())])).unwrap();
        parse_toml(&merged).map_err(|problems| problems.iter().map(|p| p.message.clone()).collect::<Vec<_>>().join("\n"))
    }

    #[test]
    fn a_project_stays_under_its_limits() {
        let spec = read("{ memory = '9g', cpus = 5, copies = 7 }", SHOP).unwrap();
        assert!(needs(&spec).contains("project-limits"));
        assert_eq!(
            spec.limits_of("shop"),
            [
                "9 GB of memory at most, and up to 8.5 GB of memory in use",
                "5 cores at most, and up to 5 cores in use",
                "7 copies at most, and up to 7 copies in use"
            ]
        );
        assert_eq!(
            read("{ memory = '8g' }", SHOP).unwrap_err(),
            "The shop project may have 8 GB of memory, and this adds up to 8.5 GB of memory. Lower that, or raise memory of most under [projects.shop] in the cluster file."
        );
        assert!(read("{ cpus = 4.9 }", SHOP).unwrap_err().contains("may have 4.9 cores"));
        assert!(read("{ copies = 6 }", SHOP).unwrap_err().contains("may have 6 copies"));
        assert!(read("{ disk = '10g', gpus = 0 }", SHOP).is_ok());
    }

    #[test]
    fn a_limit_only_works_when_everything_says_what_it_uses() {
        let quiet = "[services.web]\nimage = 'acme/web'\nbackground = true\n";
        assert_eq!(
            read("{ memory = '8g' }", quiet).unwrap_err(),
            "The shop project has a limit on memory, so set memory to the most that each copy may use."
        );
        assert!(read("{ copies = 1 }", quiet).is_ok());
        assert!(read("{ copies = 9 }", &format!("{quiet}copies = 'every'\n")).unwrap_err().contains("every server"));
    }

    #[test]
    fn says_what_a_limit_looks_like() {
        for wrong in ["{}", "{ memory = 'lots' }", "{ cpus = 0 }", "{ disk = '1m' }", "{ servers = 2 }"] {
            let file = format!("[projects.shop]\nmost = {wrong}\n");
            assert!(parse_toml(&file).is_err(), "{wrong}");
        }
    }
}
