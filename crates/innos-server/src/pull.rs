use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use crate::jobs::Progress;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Waiting,
    Existing,
    Downloading(u64),
    Downloaded,
}

struct Layer {
    state: State,
    total: Option<u64>,
}

#[derive(Default)]
pub struct Pull {
    layers: HashMap<String, Layer>,
    sizes: HashMap<String, u64>,
    problems: Vec<String>,
}

#[derive(Deserialize)]
struct Event {
    id: Option<String>,
    parent_id: Option<String>,
    status: Option<String>,
    text: Option<String>,
    details: Option<String>,
    current: Option<u64>,
    total: Option<u64>,
    #[serde(default)]
    error: bool,
    message: Option<String>,
}

impl Pull {
    pub fn line(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let Ok(event) = serde_json::from_str::<Event>(line) else {
            self.problems.push(line.to_owned());
            return;
        };
        if event.error {
            self.problems.extend(event.message);
            return;
        }
        if event.status.as_deref() == Some("Error") {
            let what = event.id.unwrap_or_default();
            let why = event.details.unwrap_or_default();
            self.problems.push(format!("{what}: {why}"));
            return;
        }
        let (Some(id), Some(_), Some(text)) = (event.id, event.parent_id, event.text) else {
            return;
        };
        let layer = self.layers.entry(id).or_insert(Layer {
            state: State::Waiting,
            total: None,
        });
        if let Some(total) = event.total.filter(|total| *total > 0) {
            layer.total = Some(total);
        }
        layer.state = match (text.as_str(), layer.state) {
            ("Already exists", _) => State::Existing,
            (_, State::Existing) => State::Existing,
            ("Downloading", State::Waiting | State::Downloading(_)) => {
                State::Downloading(event.current.unwrap_or(0))
            }
            ("Verifying Checksum" | "Download complete" | "Extracting" | "Pull complete", _) => {
                State::Downloaded
            }
            (_, state) => state,
        };
    }

    pub fn sizes(&mut self, sizes: HashMap<String, u64>) {
        self.sizes = sizes;
    }

    pub fn progress(&self) -> Option<Progress> {
        let mut done = 0;
        let mut total = Some(0);
        let mut any = false;
        for (id, layer) in &self.layers {
            if layer.state == State::Existing {
                continue;
            }
            any = true;
            let size = layer.total.or_else(|| self.sizes.get(id).copied());
            done += match layer.state {
                State::Downloading(current) => current,
                State::Downloaded => size.unwrap_or(0),
                _ => 0,
            };
            total = total.zip(size).map(|(sum, size)| sum + size);
        }
        any.then(|| Progress {
            done: total.map_or(done, |total| done.min(total)),
            total,
        })
    }

    pub fn downloaded(&self) -> bool {
        let mut layers = self
            .layers
            .values()
            .filter(|layer| layer.state != State::Existing)
            .peekable();
        layers.peek().is_some() && layers.all(|layer| layer.state == State::Downloaded)
    }

    pub fn problem(&self) -> String {
        self.problems.join("\n")
    }
}

pub fn manifest_sizes(manifest: &Value) -> HashMap<String, u64> {
    manifest["layers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|layer| {
            let digest = layer["digest"].as_str()?;
            let hex = digest.strip_prefix("sha256:")?;
            Some((hex.get(..12)?.to_owned(), layer["size"].as_u64()?))
        })
        .collect()
}

pub fn platform_digest(index: &Value, arch: &str) -> Option<String> {
    index["manifests"]
        .as_array()?
        .iter()
        .find(|m| m["platform"]["os"] == "linux" && m["platform"]["architecture"] == arch)?["digest"]
        .as_str()
        .map(str::to_owned)
}

pub fn repository(image: &str) -> &str {
    let image = image.split('@').next().unwrap_or(image);
    let name_start = image.rfind('/').map_or(0, |at| at + 1);
    match image[name_start..].find(':') {
        Some(colon) => &image[..name_start + colon],
        None => image,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn layer(id: &str, text: &str, current: Option<u64>, total: Option<u64>) -> String {
        let mut event =
            json!({"id": id, "parent_id": "Image x:1", "status": "Working", "text": text});
        if let (Some(current), Some(total)) = (current, total) {
            event["current"] = json!(current);
            event["total"] = json!(total);
        }
        event.to_string()
    }

    #[test]
    fn counts_bytes_across_layers_and_skips_ones_already_here() {
        let mut pull = Pull::default();
        pull.line(&layer("aaa", "Already exists", None, None));
        pull.line(&layer("bbb", "Pulling fs layer", None, None));
        pull.line(&layer("ccc", "Pulling fs layer", None, None));
        pull.line(&layer("bbb", "Downloading", Some(40), Some(100)));
        assert_eq!(
            pull.progress(),
            Some(Progress {
                done: 40,
                total: None
            })
        );

        pull.sizes(HashMap::from([
            ("aaa".into(), 7),
            ("bbb".into(), 100),
            ("ccc".into(), 900),
        ]));
        assert_eq!(
            pull.progress(),
            Some(Progress {
                done: 40,
                total: Some(1000)
            })
        );

        pull.line(&layer("bbb", "Download complete", None, None));
        pull.line(&layer("ccc", "Downloading", Some(450), Some(900)));
        assert_eq!(
            pull.progress(),
            Some(Progress {
                done: 550,
                total: Some(1000)
            })
        );
        assert!(!pull.downloaded());

        pull.line(&layer("ccc", "Extracting", Some(10), Some(900)));
        pull.line(&layer("bbb", "Pull complete", None, None));
        assert_eq!(
            pull.progress(),
            Some(Progress {
                done: 1000,
                total: Some(1000)
            })
        );
        assert!(pull.downloaded());
    }

    #[test]
    fn nothing_to_show_when_every_layer_is_already_here() {
        let mut pull = Pull::default();
        pull.line(r#"{"id":"Image x:1","status":"Working","text":"Pulling"}"#);
        pull.line(&layer("aaa", "Already exists", None, None));
        assert_eq!(pull.progress(), None);
        assert!(!pull.downloaded());
    }

    #[test]
    fn keeps_what_went_wrong() {
        let mut pull = Pull::default();
        pull.line(
            r#"{"id":"Image x:1","status":"Error","text":"Error","details":"pull access denied"}"#,
        );
        pull.line(r#"{"error":true,"message":"Error response from daemon: denied"}"#);
        pull.line("not json");
        assert_eq!(
            pull.problem(),
            "Image x:1: pull access denied\nError response from daemon: denied\nnot json"
        );
    }

    #[test]
    fn reads_layer_sizes_for_this_machine() {
        let index = json!({"manifests": [
            {"digest": "sha256:amd", "platform": {"os": "linux", "architecture": "amd64"}},
            {"digest": "sha256:arm", "platform": {"os": "linux", "architecture": "arm64"}},
        ]});
        assert_eq!(
            platform_digest(&index, "arm64").as_deref(),
            Some("sha256:arm")
        );
        assert_eq!(platform_digest(&index, "s390x"), None);

        let manifest = json!({"layers": [
            {"digest": "sha256:0123456789abcdef", "size": 5},
            {"digest": "sha256:fedcba9876543210", "size": 6},
        ]});
        assert_eq!(
            manifest_sizes(&manifest),
            HashMap::from([("0123456789ab".into(), 5), ("fedcba987654".into(), 6)])
        );
    }

    #[test]
    fn finds_the_repository_of_an_image() {
        assert_eq!(
            repository("homeassistant/home-assistant:2026.11.3"),
            "homeassistant/home-assistant"
        );
        assert_eq!(repository("busybox"), "busybox");
        assert_eq!(repository("localhost:5000/app:1"), "localhost:5000/app");
        assert_eq!(repository("ghcr.io/a/b@sha256:abc"), "ghcr.io/a/b");
    }
}
