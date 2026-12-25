use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
    time::{Duration, Instant},
};

use super::{Container, Spec, plan::World, run::secrets};
use crate::node::Hosted;

const KEPT_FOR: Duration = Duration::from_secs(24 * 60 * 60);
const ASK_SOON: Duration = Duration::from_secs(5 * 60);

type Processors = BTreeSet<String>;

/// The processors each image was made for, as its registry says.
#[derive(Default)]
pub struct Platforms(Mutex<BTreeMap<String, (Option<Processors>, Instant)>>);

impl Platforms {
    /// The processors that every image of a container is made for, going by the ones that are known.
    pub fn of(&self, container: &Container) -> Option<Processors> {
        let known = self.0.lock().unwrap();
        container
            .all()
            .filter_map(|c| known.get(c.image.as_ref()?)?.0.clone())
            .reduce(|all, one| all.intersection(&one).cloned().collect())
    }

    pub fn fill(&self, spec: &Spec, world: &mut World) {
        let known = |(name, service): (&String, &super::ServiceSpec)| {
            Some((name.clone(), self.of(service.container()?)?))
        };
        world.platforms = spec.services.iter().filter_map(known).collect();
    }

    fn due(&self, image: &str) -> bool {
        let known = self.0.lock().unwrap();
        known.get(image).is_none_or(|(_, again)| Instant::now() >= *again)
    }

    fn learned(&self, image: String, found: Option<Processors>) {
        let mut known = self.0.lock().unwrap();
        let now = Instant::now();
        match found {
            Some(found) => {
                known.insert(image, (Some(found), now + KEPT_FOR));
            }
            None => known.entry(image).or_insert((None, now)).1 = now + ASK_SOON,
        }
    }
}

/// Only matters once a cluster has more than one kind of processor.
async fn mixed(server: &Hosted, spec: &Spec) -> bool {
    let about = server.cluster.about().await;
    let new = spec.servers.as_ref().and_then(|servers| servers.new_about(None).arch);
    let kinds: BTreeSet<String> = about.into_values().filter_map(|facts| facts.own.arch).chain(new).collect();
    kinds.len() > 1
}

pub async fn learn(server: &Hosted, spec: &Spec) {
    let platforms = &server.deployer.platforms;
    let services = spec.services.iter().filter_map(|(name, s)| Some((name, s.container()?)));
    let used: Vec<(&String, &Container)> = services
        .chain(spec.jobs.iter().map(|(name, job)| (name, &job.container)))
        .flat_map(|(name, container)| container.all().map(move |c| (name, c)))
        .filter(|(_, container)| container.image.is_some())
        .collect();
    let images: BTreeSet<&String> = used.iter().filter_map(|(_, c)| c.image.as_ref()).collect();
    platforms.0.lock().unwrap().retain(|image, _| images.contains(image));
    let mut due: BTreeMap<&String, (&String, &Container)> = BTreeMap::new();
    for (name, container) in used {
        if let Some(image) = container.image.as_ref().filter(|image| platforms.due(image)) {
            due.entry(image).or_insert((name, container));
        }
    }
    if due.is_empty() || !mixed(server, spec).await {
        return;
    }
    let secrets = match due.values().any(|(_, c)| c.registry.is_some()) {
        true => secrets(server, spec).await,
        false => Default::default(),
    };
    let asked = due.into_iter().map(|(image, (name, container))| {
        let login = container.login(&secrets.for_service(name));
        async move {
            let found = server.services.processors(image, login).await;
            platforms.learned(image.clone(), found);
        }
    });
    futures_util::future::join_all(asked).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::parse_toml;

    fn made_for(all: &[&str]) -> Option<Processors> {
        Some(all.iter().map(|arch| (*arch).to_owned()).collect())
    }

    #[test]
    fn a_service_runs_where_all_its_images_do() {
        let spec = parse_toml(
            "[services.api]\nimage = \"acme/api:1\"\n[services.api.with.proxy]\nimage = \"acme/proxy:1\"\n[services.web]\nimage = \"acme/web:1\"",
        )
        .unwrap();
        let platforms = Platforms::default();
        let mut world = World::default();
        platforms.fill(&spec, &mut world);
        assert!(world.platforms.is_empty());
        platforms.learned("acme/api:1".into(), made_for(&["amd64", "arm64"]));
        platforms.learned("acme/proxy:1".into(), made_for(&["amd64"]));
        platforms.learned("acme/web:1".into(), None);
        platforms.fill(&spec, &mut world);
        assert_eq!(world.platforms, BTreeMap::from([("api".into(), made_for(&["amd64"]).unwrap())]));
    }

    #[test]
    fn a_registry_that_stops_answering_keeps_the_last_answer() {
        let platforms = Platforms::default();
        assert!(platforms.due("acme/api:1"));
        platforms.learned("acme/api:1".into(), made_for(&["arm64"]));
        platforms.learned("acme/api:1".into(), None);
        assert!(!platforms.due("acme/api:1"));
        assert_eq!(platforms.0.lock().unwrap()["acme/api:1"].0, made_for(&["arm64"]));
    }
}
