use std::path::Path;

use super::*;

pub const LABEL: &str = "innos.gpus";
pub(super) const FILE: &str = "innos.gpus.yaml";
pub const MOST: u64 = 16;
const HOOK: &str = "nvidia-container-runtime-hook";

static ASSIGNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn counted(dir: &Path) -> u64 {
    std::fs::read_dir(dir).map_or(0, |found| found.flatten().count() as u64)
}

/// Docker can only pass a GPU on when NVIDIA's container toolkit is there too.
pub fn here() -> u64 {
    let usable = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(HOOK).is_file()));
    let dir = std::env::var("INNOS_NVIDIA_GPUS").unwrap_or_else(|_| "/proc/driver/nvidia/gpus".into());
    match usable {
        true => counted(Path::new(&dir)),
        false => 0,
    }
}

type Held = BTreeMap<String, Vec<u64>>;

fn wanted(compose: &Value) -> BTreeMap<String, u64> {
    let parts = compose["services"].as_object();
    parts
        .into_iter()
        .flatten()
        .filter_map(|(part, entry)| Some((part.clone(), entry["labels"][LABEL].as_str()?.parse().ok()?)))
        .collect()
}

fn held(overlay: &Value) -> Held {
    let parts = overlay["services"].as_object();
    parts
        .into_iter()
        .flatten()
        .map(|(part, entry)| {
            let ids = &entry["deploy"]["resources"]["reservations"]["devices"][0]["device_ids"];
            let ids = ids.as_array().into_iter().flatten();
            (part.clone(), ids.filter_map(|id| id.as_str()?.parse().ok()).collect())
        })
        .collect()
}

fn overlay(held: &Held) -> Value {
    let parts: serde_json::Map<String, Value> = held
        .iter()
        .map(|(part, ids)| {
            let ids: Vec<String> = ids.iter().map(u64::to_string).collect();
            let device = json!({ "driver": "nvidia", "device_ids": ids, "capabilities": ["gpu"] });
            let limits = json!({ "resources": { "reservations": { "devices": [device] } } });
            (part.clone(), json!({ "deploy": limits }))
        })
        .collect();
    json!({ "services": parts })
}

fn assign(wanted: &BTreeMap<String, u64>, had: &Held, taken: &BTreeSet<u64>, total: u64) -> Option<Held> {
    let mut out = Held::new();
    let mut used = taken.clone();
    for (part, count) in wanted {
        let kept: Vec<u64> = had
            .get(part)
            .into_iter()
            .flatten()
            .copied()
            .filter(|id| *id < total && !used.contains(id))
            .take(*count as usize)
            .collect();
        used.extend(&kept);
        out.insert(part.clone(), kept);
    }
    for (part, count) in wanted {
        let mine = out.get_mut(part)?;
        while (mine.len() as u64) < *count {
            let next = (0..total).find(|id| !used.contains(id))?;
            used.insert(next);
            mine.push(next);
        }
    }
    Some(out)
}

async fn read(path: &Path) -> Value {
    let text = fs::read(path).await.unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

fn fits(overlay: &Value, compose: &Value) -> bool {
    let held = held(overlay);
    !held.is_empty() && held.keys().all(|part| !compose["services"][part].is_null())
}

/// An update replaces the compose file first, and its parts can have new names until GPUs are given out again.
pub(super) async fn matches(dir: &Path) -> bool {
    let overlay = read(&dir.join(FILE)).await;
    !overlay.is_null() && fits(&overlay, &read(&dir.join(COMPOSE_FILE)).await)
}

impl Services {
    pub(super) async fn give_gpus(&self, dir: &Path) -> Result<()> {
        let path = dir.join(FILE);
        let wanted = wanted(&read(&dir.join(COMPOSE_FILE)).await);
        if wanted.is_empty() {
            if fs::try_exists(&path).await? {
                fs::remove_file(&path).await?;
            }
            return Ok(());
        }
        let _guard = ASSIGNING.lock().await;
        let mut taken = BTreeSet::new();
        for parent in [self.dir.clone(), self.dir.with_file_name("runs")] {
            let Ok(mut found) = fs::read_dir(&parent).await else {
                continue;
            };
            while let Some(other) = found.next_entry().await? {
                if other.path() != dir {
                    let others = held(&read(&other.path().join(FILE)).await);
                    taken.extend(others.into_values().flatten());
                }
            }
        }
        let had = held(&read(&path).await);
        let given = assign(&wanted, &had, &taken, here()).ok_or_else(|| {
            crate::failed::compose("this server doesn't have enough free GPUs for it".into())
        })?;
        Ok(write_private(&path, &overlay(&given).to_string()).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_copy_gets_gpus_of_its_own_and_keeps_them() {
        let compose = json!({ "services": {
            "ai-1": { "labels": { LABEL: "1" } },
            "ai-2": { "labels": { LABEL: "2" } },
            "db": { "labels": { "other": "1" } },
        } });
        let wanted = wanted(&compose);
        assert_eq!(wanted.len(), 2);
        let taken = BTreeSet::from([1]);
        let first = assign(&wanted, &Held::new(), &taken, 4).unwrap();
        assert_eq!(first, Held::from([("ai-1".into(), vec![0]), ("ai-2".into(), vec![2, 3])]));
        assert_eq!(held(&overlay(&first)), first, "what's written can be read back");
        assert!(fits(&overlay(&first), &compose));
        assert!(!fits(&overlay(&first), &json!({ "services": { "ai-1": {} } })));
        assert!(!fits(&Value::Null, &compose));
        assert_eq!(assign(&wanted, &first, &BTreeSet::new(), 5).unwrap(), first);
        let had = Held::from([("ai-2".into(), vec![0, 1])]);
        let kept = assign(&wanted, &had, &BTreeSet::new(), 4).unwrap();
        assert_eq!(kept["ai-2"], [0, 1], "a new copy doesn't take what another one has");
        assert!(assign(&wanted, &first, &BTreeSet::from([1, 4]), 4).is_some());
        assert!(assign(&wanted, &first, &BTreeSet::from([1, 2]), 4).is_none());
    }
}
