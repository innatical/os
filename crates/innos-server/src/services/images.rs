use super::*;
use crate::{
    deploy::Spec,
    docker::Image,
    node::Hosted,
    space::{self, Level},
};

const FILE: &str = "images.json";
const KEEP_FOR: u64 = 7 * 24 * 3600;
const KEEP_AT_LEAST: u64 = 3600;
const CLEAN_EVERY: Duration = Duration::from_secs(3600);
const CLEAN_WHEN_LOW: Duration = Duration::from_secs(5 * 60);

/// When a service or job here last used each image. Images that aren't in it belong to someone else.
#[derive(Default)]
pub struct Used(tokio::sync::Mutex<Option<BTreeMap<String, u64>>>);

fn full_name(image: &str) -> String {
    let image = image.strip_prefix("docker.io/").unwrap_or(image);
    let image = image.strip_prefix("library/").unwrap_or(image);
    let (name, digest) = match image.split_once('@') {
        Some((name, digest)) => (name, Some(digest)),
        None => (image, None),
    };
    let slash = name.rfind('/').map_or(0, |at| at + 1);
    let tag = name[slash..].find(':').map(|at| slash + at);
    match (digest, tag) {
        (Some(digest), tag) => format!("{}@{digest}", &name[..tag.unwrap_or(name.len())]),
        (None, Some(_)) => name.to_owned(),
        (None, None) => format!("{name}:latest"),
    }
}

fn named_in(compose: &str) -> Vec<String> {
    if let Ok(config) = serde_json::from_str::<Value>(compose) {
        let parts = config["services"].as_object().into_iter().flatten();
        return parts.filter_map(|(_, part)| part["image"].as_str().map(full_name)).collect();
    }
    let lines = compose.lines().filter_map(|line| line.trim().strip_prefix("image:"));
    lines.map(|name| full_name(name.trim().trim_matches(['"', '\'']))).collect()
}

fn deployed(spec: &Spec) -> impl Iterator<Item = String> {
    let services = spec.services.values().filter_map(|s| s.container());
    let jobs = spec.jobs.values().map(|job| &job.container);
    services
        .chain(jobs)
        .flat_map(|container| std::iter::once(container).chain(container.with.values()))
        .filter_map(|container| container.image.as_deref().map(full_name))
}

fn unwanted<'a>(
    images: &'a [Image],
    used: &BTreeMap<String, u64>,
    running: &HashSet<&str>,
    kept: &BTreeSet<String>,
    now: u64,
    keep_for: u64,
) -> Vec<&'a Image> {
    let mut found: Vec<(u64, &Image)> = images
        .iter()
        .filter(|image| !running.contains(image.id.as_str()))
        .filter(|image| !image.names().any(|name| kept.contains(&full_name(name))))
        .filter_map(|image| Some((*used.get(&image.id)?, image)))
        .filter(|(at, _)| now.saturating_sub(*at) >= keep_for)
        .collect();
    found.sort_by_key(|(at, image)| (*at, std::cmp::Reverse(image.size)));
    found.into_iter().map(|(_, image)| image).collect()
}

impl Services {
    fn used_file(&self) -> PathBuf {
        self.dir.with_file_name(FILE)
    }

    pub(super) async fn note_images(&self) -> Result<()> {
        let containers = self.docker.listed().await?;
        let mut guard = self.used.0.lock().await;
        let used = match guard.as_mut() {
            Some(used) => used,
            None => {
                let kept = fs::read(self.used_file()).await.unwrap_or_default();
                guard.insert(serde_json::from_slice(&kept).unwrap_or_default())
            }
        };
        let now = innos::now();
        let mut new = false;
        for container in containers {
            let ours = container.labels.get(PROJECT_LABEL).is_some_and(|p| p.starts_with(PREFIX));
            if ours && !container.image_id.is_empty() {
                new |= used.insert(container.image_id, now).is_none();
            }
        }
        if new {
            write_private(&self.used_file(), &json!(used).to_string()).await?;
        }
        Ok(())
    }

    async fn installed_images(&self) -> Result<BTreeSet<String>> {
        let mut kept = BTreeSet::new();
        for parent in [self.dir.clone(), self.dir.with_file_name("runs")] {
            let Ok(mut entries) = fs::read_dir(&parent).await else {
                continue;
            };
            while let Some(entry) = entries.next_entry().await? {
                for file in [COMPOSE_FILE, PREVIOUS_FILE] {
                    let compose = fs::read_to_string(entry.path().join(file)).await.unwrap_or_default();
                    kept.extend(named_in(&compose));
                }
            }
        }
        Ok(kept)
    }

    pub(crate) async fn keep_images(&self, server: &Hosted, cleaned: &mut Option<Instant>) {
        if let Err(error) = self.note_images().await {
            tracing::debug!(%error, "listing the images in use");
            return;
        }
        let level = space::look(self.dir.clone()).await.map_or(Level::Fine, space::Space::level);
        let every = if level == Level::Fine { CLEAN_EVERY } else { CLEAN_WHEN_LOW };
        if cleaned.is_some_and(|at| at.elapsed() < every) {
            return;
        }
        *cleaned = Some(Instant::now());
        if let Err(error) = self.clean_images(server, level).await {
            tracing::warn!(%error, "removing images that nothing uses");
        }
    }

    async fn clean_images(&self, server: &Hosted, level: Level) -> Result<()> {
        let images = self.docker.images().await?;
        let mut used = self.used.0.lock().await.clone().unwrap_or_default();
        used.retain(|id, _| images.iter().any(|image| &image.id == id));

        let mut kept = self.installed_images().await?;
        let low = level != Level::Fine;
        if !low {
            let reading = server.cluster.deploy_reading().await;
            kept.extend(reading.spec().into_iter().flat_map(deployed));
        }
        let containers = self.docker.listed().await?;
        let running = containers.iter().map(|c| c.image_id.as_str()).collect();
        let keep_for = if low { KEEP_AT_LEAST } else { KEEP_FOR };
        for image in unwanted(&images, &used, &running, &kept, innos::now(), keep_for) {
            if low && space::look(self.dir.clone()).await.is_some_and(|s| s.level() == Level::Fine) {
                break;
            }
            let names = image.removable();
            let mut args = vec!["image", "rm"];
            args.extend(&names);
            match self.docker(&args).await {
                Ok(_) => tracing::info!(image = names[0], size = image.size, "removed an image that nothing uses"),
                Err(error) => tracing::debug!(%error, image = names[0], "removing an image"),
            }
        }

        let built = |image: &&Image| image.labels.get(PROJECT_LABEL).is_some_and(|p| p.starts_with(PREFIX));
        if images.iter().any(|image| built(&image)) {
            let age = if low { "until=1h" } else { "until=168h" };
            self.docker(&["builder", "prune", "--force", "--filter", age]).await?;
        }
        let mut guard = self.used.0.lock().await;
        if let Some(all) = guard.as_mut() {
            all.retain(|id, _| used.contains_key(id));
            write_private(&self.used_file(), &json!(all).to_string()).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(id: &str, tags: &[&str], digests: &[&str]) -> Image {
        serde_json::from_value(json!({ "Id": id, "RepoTags": tags, "RepoDigests": digests, "Size": 1 })).unwrap()
    }

    #[test]
    fn names_compare_however_they_are_written() {
        assert_eq!(full_name("nginx"), "nginx:latest");
        assert_eq!(full_name("docker.io/library/nginx:1"), "nginx:1");
        assert_eq!(full_name("localhost:5000/web"), "localhost:5000/web:latest");
        assert_eq!(full_name("ghcr.io/acme/web:2@sha256:ab"), "ghcr.io/acme/web@sha256:ab");
        assert_eq!(named_in(r#"{"services":{"web":{"image":"acme/web:1"}}}"#), ["acme/web:1"]);
        assert_eq!(named_in("services:\n  web:\n    image: \"acme/web\"\n"), ["acme/web:latest"]);
    }

    #[test]
    fn only_old_images_that_a_service_used_go() {
        let images = [
            image("old", &["acme/web:1"], &["acme/web@sha256:1"]),
            image("older", &["acme/web:0"], &[]),
            image("recent", &["acme/web:2"], &[]),
            image("running", &["acme/api:1"], &[]),
            image("installed", &[], &["acme/db@sha256:9"]),
            image("theirs", &["someone/tool:1"], &[]),
        ];
        let now = 100 * KEEP_FOR;
        let used = [
            ("old", now - KEEP_FOR),
            ("older", now - 2 * KEEP_FOR),
            ("recent", now - 2 * KEEP_AT_LEAST),
            ("running", 0),
            ("installed", 0),
        ];
        let used = used.map(|(id, at)| (id.to_owned(), at)).into();
        let kept = ["acme/db@sha256:9".to_owned()].into();
        let ids = |keep_for| -> Vec<&str> {
            let found = unwanted(&images, &used, &HashSet::from(["running"]), &kept, now, keep_for);
            found.into_iter().map(|i| i.id.as_str()).collect()
        };
        assert_eq!(ids(KEEP_FOR), ["older", "old"]);
        assert_eq!(ids(KEEP_AT_LEAST), ["older", "old", "recent"]);
    }

    #[test]
    fn an_image_goes_by_its_tags_first() {
        assert_eq!(image("a", &["w:1", "w:2"], &["w@sha256:1"]).removable(), ["w:1", "w:2"]);
        assert_eq!(image("a", &[], &["w@sha256:1"]).removable(), ["w@sha256:1"]);
        assert_eq!(image("a", &["<none>:<none>"], &["<none>@<none>"]).removable(), ["a"]);
    }
}
