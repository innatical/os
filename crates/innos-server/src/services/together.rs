use super::*;

/// On a container beside a copy: the name of the part it runs with.
pub const WITH: &str = "innos.with";
pub const FIRST: &str = "innos.first";
/// On copies that aren't numbered but still need a part each, because others run beside them.
pub const COPY: &str = "innos.copy";

pub(crate) const PART: &str = "com.docker.compose.service";

pub(crate) fn runs_first(container: &Container) -> bool {
    container.labels.contains_key(FIRST)
}

pub(crate) fn finished(container: &Container) -> bool {
    runs_first(container) && container.state == "exited" && container.status.starts_with("Exited (0)")
}

fn place<'a>(container: &'a Container, label: &str) -> Option<(&'a String, &'a String)> {
    Some((container.labels.get(PROJECT_LABEL)?, container.labels.get(label)?))
}

pub(crate) fn main_of<'a>(container: &Container, all: &'a [Container]) -> Option<&'a Container> {
    let main = place(container, WITH)?;
    all.iter().find(|c| place(c, PART) == Some(main))
}

/// A copy only gets traffic while everything beside it is well too.
pub(crate) fn fold(containers: &mut [Container]) {
    let sick: HashSet<(String, String)> = containers
        .iter()
        .filter(|c| !runs_first(c) && !(c.state == "running" && ready(std::slice::from_ref(c))))
        .filter_map(|c| place(c, WITH))
        .map(|(project, main)| (project.clone(), main.clone()))
        .collect();
    for container in containers {
        container.beside = container.labels.get(WITH).cloned();
        let own = place(container, PART).map(|(project, part)| (project.clone(), part.clone()));
        if own.is_some_and(|own| sick.contains(&own)) {
            container.ready = Some(false);
        }
    }
}

/// Whether a volume is a copy's scratch folder, like `api-2.work`.
pub(super) fn is_scratch(name: &str, volume: &str) -> bool {
    volume
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(number, _)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn keeps_data(name: &str, config: &Value) -> bool {
    let volumes = config["volumes"].as_object();
    let shared = |volume: &Value| volume["name"].as_str().is_some_and(crate::deploy::shared::is_shared);
    volumes.into_iter().flatten().any(|(key, volume)| !is_scratch(name, key) && !shared(volume))
}

pub(super) fn any_first(config: &Value) -> bool {
    parts(config).any(|(_, entry)| !entry["labels"][FIRST].is_null())
}

pub(super) fn lasting_parts(config: &Value) -> Vec<String> {
    let lasting = parts(config).filter(|(_, entry)| entry["labels"][FIRST].is_null());
    lasting.map(|(part, _)| part.clone()).collect()
}

fn parts(config: &Value) -> impl Iterator<Item = (&String, &Value)> {
    config["services"].as_object().into_iter().flatten()
}

/// What to start for each copy. Those that run first come along because the copy waits for them.
pub(super) fn groups(name: &str, config: &Value) -> Vec<Vec<String>> {
    let mains = parts(config).filter(|(_, entry)| entry["labels"][COPY] == *name);
    mains
        .map(|(main, _)| {
            let beside = parts(config).filter(|(_, entry)| {
                entry["labels"][WITH] == **main && entry["labels"][FIRST].is_null()
            });
            std::iter::once(main).chain(beside.map(|(part, _)| part)).cloned().collect()
        })
        .collect()
}

fn numbers(name: &str, config: &Value) -> Vec<usize> {
    let mut found: Vec<usize> = groups(name, config)
        .iter()
        .filter_map(|group| group[0].strip_prefix(name)?.strip_prefix('-')?.parse().ok())
        .collect();
    found.sort_unstable();
    found
}

fn renamed(text: &str, from: &str, to: &str) -> String {
    match text.strip_prefix(from) {
        Some(rest) if rest.is_empty() || rest.starts_with('.') => format!("{to}{rest}"),
        _ => text.to_owned(),
    }
}

/// The parts and scratch folders of one copy, under another number.
fn numbered(config: &Value, from: &str, to: &str) -> (serde_json::Map<String, Value>, serde_json::Map<String, Value>) {
    let mine = |key: &str| renamed(key, from, "") != key;
    let mut services = serde_json::Map::new();
    for (part, entry) in parts(config).filter(|(part, _)| mine(part)) {
        let mut entry = entry.clone();
        if let Some(target) = entry["network_mode"].as_str().and_then(|mode| mode.strip_prefix("service:")) {
            entry["network_mode"] = json!(format!("service:{}", renamed(target, from, to)));
        }
        if let Some(with) = entry["labels"][WITH].as_str() {
            entry["labels"][WITH] = json!(renamed(with, from, to));
        }
        if let Some(before) = entry["depends_on"].as_object() {
            let before: serde_json::Map<String, Value> =
                before.iter().map(|(part, how)| (renamed(part, from, to), how.clone())).collect();
            entry["depends_on"] = Value::Object(before);
        }
        for mount in entry.get_mut("volumes").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(source) = mount["source"].as_str() {
                mount["source"] = json!(renamed(source, from, to));
            }
        }
        services.insert(renamed(part, from, to), entry);
    }
    let volumes = config["volumes"].as_object().into_iter().flatten();
    let volumes = volumes
        .filter(|(volume, _)| mine(volume))
        .map(|(volume, how)| (renamed(volume, from, to), how.clone()))
        .collect();
    (services, volumes)
}

fn rest(name: &str, config: &Value) -> Value {
    let mut rest = config.clone();
    rest["services"] = json!({});
    if let Some(volumes) = rest.get_mut("volumes").and_then(Value::as_object_mut) {
        volumes.retain(|volume, _| !is_scratch(name, volume));
    }
    rest
}

pub(super) struct Fitted {
    pub compose: String,
    /// Only the number of copies changes, so the ones that stay aren't touched.
    pub scales: bool,
}

/// Gives a new version numbers that the running one doesn't use, so both can run while one replaces the other.
pub(super) fn fit(name: &str, previous: &str, compose: &str) -> Option<Fitted> {
    let wanted: Value = serde_json::from_str(compose).ok()?;
    let count = numbers(name, &wanted).len();
    let template = format!("{name}-{}", numbers(name, &wanted).first()?);
    let had: Value = serde_json::from_str(previous).unwrap_or_default();
    let taken = numbers(name, &had);
    let same = taken.first().is_some_and(|first| {
        let first = format!("{name}-{first}");
        numbered(&had, &first, name) == numbered(&wanted, &template, name)
            && rest(name, &had) == rest(name, &wanted)
    });
    let scales = same && taken.len() != count;
    let kept = if scales { &taken[..count.min(taken.len())] } else { &[] };
    let free = (1..).filter(|number| !taken.contains(number));
    let chosen = kept.iter().copied().chain(free).take(count);
    let mut fitted = rest(name, &wanted);
    let mut volumes = fitted["volumes"].as_object().cloned().unwrap_or_default();
    let mut services = serde_json::Map::new();
    for number in chosen {
        let (parts, scratch) = numbered(&wanted, &template, &format!("{name}-{number}"));
        services.extend(parts);
        volumes.extend(scratch);
    }
    fitted["services"] = Value::Object(services);
    if !volumes.is_empty() {
        fitted["volumes"] = Value::Object(volumes);
    }
    Some(Fitted { compose: serde_json::to_string_pretty(&fitted).ok()?, scales })
}

/// The containers of one running copy, replaced or removed together.
pub(super) struct Copied {
    pub part: String,
    pub ids: Vec<String>,
}

/// None when some of the containers aren't copies that another version can run next to.
pub(super) fn copied(name: &str, part: &str, containers: &[Container]) -> Option<Vec<Copied>> {
    let mut copies: BTreeMap<(String, String), Copied> = BTreeMap::new();
    for container in containers {
        let own = container.labels.get(PART)?;
        let main = container.labels.get(WITH).unwrap_or(own);
        let grouped = container.labels.get(COPY).is_some_and(|of| of == name)
            || main_of(container, containers).is_some_and(|main| main.labels.contains_key(COPY));
        if own != part && !grouped {
            return None;
        }
        let number = container.labels.get("com.docker.compose.container-number").cloned();
        let key = (main.clone(), number.filter(|_| !grouped).unwrap_or_default());
        let copy = copies.entry(key).or_insert_with(|| Copied { part: main.clone(), ids: Vec::new() });
        copy.ids.push(container.id.clone());
    }
    Some(copies.into_values().collect())
}

impl Services {
    /// A container that joined another one's network is left behind in the old one when that restarts.
    pub(super) async fn rejoin(&self, containers: &[Container]) {
        for container in containers.iter().filter(|c| !runs_first(c)) {
            let Some(main) = main_of(container, containers).filter(|main| main.state == "running") else {
                continue;
            };
            let behind = match container.state.as_str() {
                "exited" => true,
                "running" => match (self.started(&container.id).await, self.started(&main.id).await) {
                    (Some(own), Some(main)) => own < main,
                    _ => false,
                },
                _ => false,
            };
            let name = container.labels.get(PROJECT_LABEL).and_then(|project| project.strip_prefix(PREFIX));
            let (true, Some(name)) = (behind, name) else {
                continue;
            };
            let lock = self.locks.lock().unwrap().entry(name.to_owned()).or_default().clone();
            let Ok(_guard) = lock.try_lock_owned() else {
                continue;
            };
            tracing::info!(service = name, container = container.id, "joining a container to its copy's network again");
            if let Err(error) = self.docker(&["restart", &container.id]).await {
                tracing::warn!(%error, service = name, "restarting a container beside a copy");
            }
        }
    }

    async fn started(&self, id: &str) -> Option<String> {
        let inspected = self.docker.inspect(id).await.ok()?;
        let started = inspected["State"]["StartedAt"].as_str()?;
        Some(started.trim_end_matches('Z').to_owned())
    }

    pub(super) async fn forget_scratch(&self, name: &str, keep: &Value) {
        let project = format!("{PREFIX}{name}");
        let filter = format!("label={PROJECT_LABEL}={project}");
        let Ok(listed) = self.docker(&["volume", "ls", "--quiet", "--filter", &filter]).await else {
            return;
        };
        for volume in String::from_utf8_lossy(&listed).lines().map(str::trim) {
            let key = volume.strip_prefix(&format!("{project}_")).unwrap_or_default();
            if is_scratch(name, key)
                && keep["volumes"].get(key).is_none()
                && let Err(error) = self.docker(&["volume", "rm", volume]).await
            {
                tracing::debug!(%error, service = name, volume, "removing a scratch folder");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compose(numbers: &[usize], image: &str) -> String {
        let mut services = serde_json::Map::new();
        let mut volumes = serde_json::Map::new();
        for number in numbers {
            let copy = format!("api-{number}");
            services.insert(copy.clone(), json!({
                "image": image,
                "labels": { COPY: "api" },
                "depends_on": { format!("{copy}.setup"): { "condition": "service_completed_successfully" } },
                "volumes": [{ "type": "volume", "source": format!("{copy}.work"), "target": "/work" }],
            }));
            services.insert(format!("{copy}.setup"), json!({ "image": "x", "labels": { WITH: copy, FIRST: "true" } }));
            services.insert(format!("{copy}.proxy"), json!({
                "image": "y", "labels": { WITH: copy }, "network_mode": format!("service:{copy}"),
            }));
            volumes.insert(format!("{copy}.work"), json!({}));
        }
        json!({ "services": services, "volumes": volumes }).to_string()
    }

    fn fitted(previous: &str, wanted: &str) -> (Value, bool) {
        let fitted = fit("api", previous, wanted).unwrap();
        (serde_json::from_str(&fitted.compose).unwrap(), fitted.scales)
    }

    fn value(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn a_new_version_gets_numbers_that_are_free() {
        let (next, scales) = fitted(&compose(&[1, 2], "a"), &compose(&[1, 2], "b"));
        assert_eq!((next, scales), (value(&compose(&[3, 4], "b")), false));
        let (next, _) = fitted(&compose(&[3, 4], "b"), &compose(&[1, 2, 3], "c"));
        assert_eq!(next, value(&compose(&[1, 2, 5], "c")));
        let (next, scales) = fitted("{}", &compose(&[1, 2], "a"));
        assert_eq!((next, scales), (value(&compose(&[1, 2], "a")), false));
        let (next, scales) = fitted(&compose(&[1], "a"), &compose(&[1], "a"));
        assert_eq!((next, scales), (value(&compose(&[2], "a")), false), "the same version can be started again");
    }

    #[test]
    fn copies_that_stay_keep_their_numbers() {
        let (more, scales) = fitted(&compose(&[3, 4], "a"), &compose(&[1, 2, 3], "a"));
        assert_eq!((more, scales), (value(&compose(&[1, 3, 4], "a")), true));
        let (fewer, scales) = fitted(&compose(&[3, 4], "a"), &compose(&[1], "a"));
        assert_eq!((fewer, scales), (value(&compose(&[3], "a")), true));
        assert!(fit("api", "{}", r#"{ "services": { "api": { "image": "a" } } }"#).is_none());
    }

    #[test]
    fn starts_each_copy_with_what_runs_beside_it() {
        let config = value(&compose(&[1, 2], "a"));
        assert_eq!(groups("api", &config), [["api-1", "api-1.proxy"], ["api-2", "api-2.proxy"]]);
        assert!(any_first(&config) && !keeps_data("api", &config));
        assert_eq!(lasting_parts(&config).len(), 4);
        assert!(is_scratch("api", "api-12.work"));
        for other in ["data", "api-1", "api-x.work", "other-1.work", "api-.work"] {
            assert!(!is_scratch("api", other), "{other}");
        }
    }

    fn container(id: &str, state: &str, labels: &[(&str, &str)]) -> Container {
        let mut labels: BTreeMap<&str, &str> = labels.iter().copied().collect();
        labels.insert(PROJECT_LABEL, "innos-api");
        serde_json::from_value(json!({
            "Id": id, "Names": [id], "Image": "i", "State": state, "Status": "Exited (0) 1s ago", "Labels": labels,
        }))
        .unwrap()
    }

    #[test]
    fn a_copy_is_only_as_well_as_what_runs_beside_it() {
        let mut all = [
            container("a", "running", &[(PART, "api-1"), (COPY, "api")]),
            container("b", "exited", &[(PART, "api-1.setup"), (WITH, "api-1"), (FIRST, "true")]),
            container("c", "running", &[(PART, "api-1.proxy"), (WITH, "api-1")]),
            container("d", "running", &[(PART, "api-2"), (COPY, "api")]),
            container("e", "restarting", &[(PART, "api-2.proxy"), (WITH, "api-2")]),
        ];
        fold(&mut all);
        assert_eq!((all[0].ready, all[3].ready), (None, Some(false)));
        assert_eq!(all[2].beside.as_deref(), Some("api-1"));
        assert!(finished(&all[1]) && !finished(&all[0]));
        let copies = copied("api", "api", &all).unwrap();
        assert_eq!(copies.iter().map(|c| c.ids.clone()).collect::<Vec<_>>(), [vec!["a", "b", "c"], vec!["d", "e"]]);
        let plain = [
            container("a", "running", &[(PART, "api"), ("com.docker.compose.container-number", "1")]),
            container("b", "running", &[(PART, "api"), ("com.docker.compose.container-number", "2")]),
        ];
        assert_eq!(copied("api", "api", &plain).unwrap().len(), 2);
        assert!(copied("api", "web", &plain).is_none());
    }
}
