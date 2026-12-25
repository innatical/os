use std::{collections::BTreeMap, time::Duration};

use hyper::header::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

use crate::deploy::container::{references, size};

const MOST: Duration = Duration::from_secs(90 * 24 * 3600);
const LEAST: Duration = Duration::from_secs(3600);
const LEAST_BYTES: u64 = 100 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keep {
    pub hours: u32,
    pub bytes: u64,
}

impl Default for Keep {
    fn default() -> Self {
        Self {
            hours: 7 * 24,
            bytes: 4 << 30,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Send {
    pub url: String,
    pub headers: BTreeMap<String, String>,
}

impl Send {
    pub fn secrets(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .headers
            .values()
            .flat_map(|value| references(value))
            .map(str::to_owned)
            .collect();
        names.sort();
        names.dedup();
        names
    }

    pub fn host(&self) -> String {
        let uri = self.url.parse::<hyper::Uri>().ok();
        uri.and_then(|uri| Some(uri.host()?.to_owned())).unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub keep: Keep,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<Send>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawSettings {
    keep: Option<String>,
    space: Option<toml::Value>,
    send: Option<RawSend>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSend {
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

pub fn check(raw: RawSettings) -> Result<Settings, Vec<String>> {
    let mut problems = Vec::new();
    let mut keep = Keep::default();
    if let Some(text) = &raw.keep {
        match crate::deploy::duration(text) {
            Some(time) if (LEAST..=MOST).contains(&time) => keep.hours = (time.as_secs() / 3600) as u32,
            _ => problems.push(
                "Set keep in logs to a time between \"1h\" and \"90d\". To have them for longer, send them to a log service.".into(),
            ),
        }
    }
    if let Some(space) = &raw.space {
        match size(space) {
            Some(bytes) if bytes >= LEAST_BYTES => keep.bytes = bytes,
            _ => problems.push("Set space in logs to a size of at least \"100m\", like \"20g\".".into()),
        }
    }
    let send = raw.send.map(|raw| {
        if crate::alerts::valid_webhook(&raw.url).is_err() {
            problems.push(
                "Set url in logs.send to the full address of an OpenTelemetry endpoint, like \"https://logs.example.com/v1/logs\".".into(),
            );
        }
        for (name, value) in &raw.headers {
            if HeaderName::try_from(name.as_str()).is_err() || HeaderValue::from_str(value).is_err() {
                problems.push(format!("The header {name} in logs.send isn't valid."));
            }
            for secret in references(value) {
                if !crate::deploy::valid_secret(secret) {
                    problems.push(format!(
                        "{secret} isn't a valid secret name. Use capital letters, numbers and _."
                    ));
                }
            }
        }
        Send {
            url: raw.url,
            headers: raw.headers,
        }
    });
    if problems.is_empty() {
        Ok(Settings { keep, send })
    } else {
        Err(problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{parse_toml, reading::needs};

    #[test]
    fn a_deploy_file_says_how_long_logs_stay_and_where_they_go() {
        let spec = parse_toml(
            r#"
            [logs]
            keep = "30d"
            space = "20g"

            [logs.send]
            url = "https://logs.acme.com/v1/logs"
            headers = { Authorization = "Bearer ${LOGS_TOKEN}" }
            "#,
        )
        .unwrap();
        assert!(needs(&spec).contains("logs"));
        let logs = spec.logs.unwrap();
        assert_eq!(logs.keep, Keep { hours: 720, bytes: 20 << 30 });
        let send = logs.send.unwrap();
        assert_eq!(send.secrets(), ["LOGS_TOKEN"]);
        assert_eq!(send.host(), "logs.acme.com");
    }

    #[test]
    fn log_settings_that_make_no_sense_are_refused() {
        for (source, says) in [
            ("[logs]\nkeep = \"400d\"", "keep"),
            ("[logs]\nkeep = \"5m\"", "keep"),
            ("[logs]\nspace = \"1m\"", "space"),
            ("[logs.send]\nurl = \"logs.acme.com\"", "url"),
            ("[logs.send]\nurl = \"https://a.com\"\nheaders = { \"a b\" = \"c\" }", "header"),
            ("[logs.send]\nurl = \"https://a.com\"\nheaders = { a = \"${lower}\" }", "secret"),
        ] {
            let problems = parse_toml(source).unwrap_err();
            assert!(problems.iter().any(|p| p.message.contains(says)), "{source}: {problems:?}");
        }
    }
}
