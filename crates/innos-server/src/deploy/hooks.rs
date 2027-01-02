use std::{collections::BTreeMap, time::Duration};

use hyper::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::{
    Problem, ServiceSpec, Spec, duration,
    outlet::{self, Sent, To, secret_in},
};
use crate::{cluster::About, events, node::Hosted};
use innos::error::{AppError, Result};

const ANSWER: Duration = Duration::from_secs(10);
const LONGEST: Duration = Duration::from_secs(60);
const REASON: usize = 500;

/// An address that's told what happens in the cluster.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Webhook {
    pub to: To,
    pub path: String,
    pub events: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

/// Something that's asked before a deploy starts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub to: To,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub timeout: Duration,
    /// Whether the deploy goes ahead when there's no answer.
    pub open: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawWebhook {
    service: Option<String>,
    url: Option<String>,
    path: Option<String>,
    #[serde(default)]
    events: Vec<String>,
    project: Option<String>,
    secret: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawCheck {
    service: Option<String>,
    url: Option<String>,
    path: Option<String>,
    token: Option<String>,
    timeout: Option<String>,
    otherwise: Option<String>,
}

fn place(
    place: &str,
    service: Option<String>,
    url: Option<String>,
    path: Option<String>,
    services: &BTreeMap<String, ServiceSpec>,
    problem: &mut impl FnMut(String),
) -> Option<(To, String)> {
    let to = To::read(place, service, url, services, problem)?;
    if let To::Url(url) = &to
        && crate::alerts::valid_webhook(url).is_err()
    {
        problem(format!("Set url in [{place}] to a full address, like \"https://hooks.example.com\"."));
    }
    let path = match (&to, path) {
        (To::Url(_), None) => String::new(),
        (To::Url(_), Some(_)) => {
            problem(format!("Put the path in the url in [{place}], because path only goes with a service."));
            String::new()
        }
        (To::Service(_), None) => "/".into(),
        (To::Service(_), Some(path)) if path.starts_with('/') && path.parse::<hyper::Uri>().is_ok() => path,
        (To::Service(_), Some(_)) => {
            problem(format!("Set path in [{place}] to a path that starts with /, like \"/events\"."));
            "/".into()
        }
    };
    Some((to, path))
}

fn named(kind: &str, name: &str, problem: &mut impl FnMut(String)) {
    if !crate::services::valid_name(name) {
        problem(format!("{name} isn't a valid name for a {kind}. Use lowercase letters, numbers and dashes."));
    }
}

pub(super) fn webhooks(
    raw: BTreeMap<String, RawWebhook>,
    services: &BTreeMap<String, ServiceSpec>,
) -> std::result::Result<BTreeMap<String, Webhook>, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut found = BTreeMap::new();
    let mut problem = |text: String| problems.push(Problem::file(text));
    for (name, raw) in raw {
        let at = format!("webhooks.{name}");
        named("webhook", &name, &mut problem);
        for wanted in &raw.events {
            if !events::known(wanted) {
                problem(format!(
                    "{wanted:?} in [{at}] isn't an event. Use names like \"deploy.failed\", or \"deploy.*\" for all of a kind."
                ));
            }
        }
        let secret = raw.secret.as_deref().and_then(|text| {
            let secret = secret_in(text);
            if secret.is_none() {
                problem(format!("Set secret in [{at}] to the name of a secret, like \"${{HOOK_SECRET}}\"."));
            }
            secret
        });
        if let Some((to, path)) = place(&at, raw.service, raw.url, raw.path, services, &mut problem) {
            let hook = Webhook { to, path, events: raw.events, project: raw.project, secret };
            found.insert(name, hook);
        }
    }
    match problems.is_empty() {
        true => Ok(found),
        false => Err(problems),
    }
}

pub(super) fn checks(
    raw: BTreeMap<String, RawCheck>,
    services: &BTreeMap<String, ServiceSpec>,
) -> std::result::Result<BTreeMap<String, Check>, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut found = BTreeMap::new();
    let mut problem = |text: String| problems.push(Problem::file(text));
    for (name, raw) in raw {
        let at = format!("checks.{name}");
        named("check", &name, &mut problem);
        let token = raw.token.as_deref().and_then(|text| {
            let token = secret_in(text);
            if token.is_none() {
                problem(format!("Set token in [{at}] to the name of a secret, like \"${{CHECK_TOKEN}}\"."));
            }
            token
        });
        let wait = match raw.timeout.as_deref() {
            None => ANSWER,
            Some(text) => match duration(text) {
                Some(wait) if (Duration::from_secs(1)..=LONGEST).contains(&wait) => wait,
                _ => {
                    problem(format!("Set timeout in [{at}] to a time between \"1s\" and \"60s\"."));
                    ANSWER
                }
            },
        };
        let open = match raw.otherwise.as_deref() {
            None | Some("refuse") => false,
            Some("allow") => true,
            Some(_) => {
                problem(format!(
                    "Set otherwise in [{at}] to \"refuse\" or \"allow\", which is what happens when the check doesn't answer."
                ));
                false
            }
        };
        if let Some((to, path)) = place(&at, raw.service, raw.url, raw.path, services, &mut problem) {
            found.insert(name, Check { to, path, token, timeout: wait, open });
        }
    }
    match problems.is_empty() {
        true => Ok(found),
        false => Err(problems),
    }
}

#[derive(Debug, PartialEq)]
enum Answer {
    Allowed,
    Refused(String),
    Unclear(String),
}

fn answer(status: StatusCode, body: &[u8]) -> Answer {
    if !status.is_success() {
        return Answer::Unclear(format!("It answered {status}."));
    }
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    match body["allow"].as_bool() {
        Some(true) => Answer::Allowed,
        Some(false) => {
            let reason: String = body["reason"].as_str().unwrap_or_default().trim().chars().take(REASON).collect();
            Answer::Refused(if reason.is_empty() { "It didn't say why.".into() } else { reason })
        }
        None => Answer::Unclear("It answered without \"allow\".".into()),
    }
}

impl Check {
    async fn ask(&self, server: &Hosted, spec: &Spec, body: &Value) -> Answer {
        let asked = async {
            let mut headers = Vec::new();
            if let Some(token) = &self.token {
                headers.push(("authorization", format!("Bearer {}", outlet::secret(server, token).await?)));
            }
            let sent = Sent {
                method: Method::POST,
                path: self.path.clone(),
                headers,
                body: body.to_string().into_bytes(),
            };
            outlet::send(server, &self.to, self.to.port(spec), sent).await
        };
        match timeout(self.timeout, asked).await {
            Ok(Ok((status, body))) => answer(status, &body),
            Ok(Err(error)) => Answer::Unclear(error),
            Err(_) => Answer::Unclear("It didn't answer in time.".into()),
        }
    }
}

/// Asks every check in the file that's deployed now, not the new one, so a deploy can't leave out its own checks.
pub async fn ask(server: &Hosted, by: &str, commit: Option<&str>, about: &About, source: &str, after: &Spec) -> Result<()> {
    let now = server.cluster.deploy_reading().await.or_default();
    if now.checks.is_empty() {
        return Ok(());
    }
    let body = json!({
        "deploy": {
            "by": by,
            "title": about.title,
            "author": about.author,
            "project": about.project,
            "commit": about.commit.as_ref().map(|own| own.id.as_str()).or(commit),
            "rollback_of": about.rollback_of,
            "changes": about.changes,
        },
        "services": after.services.keys().chain(after.jobs.keys()).collect::<Vec<_>>(),
        "file": source,
    });
    let (now, body) = (&now, &body);
    let asked = now.checks.iter().map(|(name, check)| async move {
        match check.ask(server, now, body).await {
            Answer::Allowed => None,
            Answer::Refused(reason) => Some(format!("{name} refused this deploy. {reason}")),
            Answer::Unclear(why) if check.open => {
                tracing::warn!(check = name, why, "going ahead without a check's answer");
                None
            }
            Answer::Unclear(why) => Some(format!("{name} has to approve deploys, and it couldn't be asked. {why}")),
        }
    });
    let refused: Vec<String> = futures_util::future::join_all(asked).await.into_iter().flatten().collect();
    match refused.is_empty() {
        true => Ok(()),
        false => Err(AppError::Failed {
            status: StatusCode::CONFLICT,
            code: "check_refused",
            detail: refused.join(" "),
            shown: true,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{parse_toml, reading::needs};

    const FILE: &str = r#"
        [services.guard]
        image = "acme/guard"
        background = true
        port = 8080

        [webhooks.chat]
        url = "https://hooks.example.com/abc?thread=1"
        events = ["deploy.failed", "alert.*"]
        secret = "${HOOK_SECRET}"

        [webhooks.log]
        service = "guard"
        path = "/events"
        project = "shop"

        [checks.policy]
        service = "guard"
        path = "/check"
        timeout = "5s"
        otherwise = "allow"

        [checks.budget]
        url = "https://budget.example.com/check"
        token = "${BUDGET_TOKEN}"
    "#;

    #[test]
    fn webhooks_and_checks_are_read_from_the_file() {
        let spec = parse_toml(FILE).unwrap();
        assert!(needs(&spec).contains("hooks"));
        let chat = &spec.webhooks["chat"];
        assert_eq!(chat.to, To::Url("https://hooks.example.com/abc?thread=1".into()));
        assert_eq!((chat.path.as_str(), chat.secret.as_deref()), ("", Some("HOOK_SECRET")));
        assert_eq!(spec.webhooks["log"].path, "/events");
        let policy = &spec.checks["policy"];
        assert!(policy.open && policy.timeout == Duration::from_secs(5));
        assert_eq!(policy.to.port(&spec), 8080);
        assert!(!spec.checks["budget"].open);
    }

    #[test]
    fn mistakes_in_them_are_explained() {
        for (extra, says) in [
            ("[webhooks.a]\nevents = ['deploy.*']", "Set either service or url in [webhooks.a]"),
            ("[webhooks.a]\nurl = 'https://a.com'\nevents = ['deploys']", "isn't an event"),
            ("[webhooks.a]\nurl = 'https://a.com'\nsecret = 'plain'", "the name of a secret"),
            ("[checks.a]\nservice = 'gone'", "There's no service called gone"),
            ("[checks.a]\nurl = 'https://a.com'\npath = '/b'", "path only goes with a service"),
            ("[checks.a]\nservice = 'guard'\ntimeout = '5m'", "between \"1s\" and \"60s\""),
            ("[checks.a]\nservice = 'guard'\notherwise = 'maybe'", "\"refuse\" or \"allow\""),
        ] {
            let problems = parse_toml(&format!("{FILE}\n{extra}\n")).unwrap_err();
            assert!(problems.iter().any(|p| p.message.contains(says)), "{extra}: {problems:?}");
        }
    }

    #[test]
    fn only_a_clear_answer_counts() {
        let ok = StatusCode::OK;
        assert_eq!(answer(ok, br#"{"allow":true}"#), Answer::Allowed);
        assert_eq!(answer(ok, br#"{"allow":false,"reason":"No."}"#), Answer::Refused("No.".into()));
        assert!(matches!(answer(ok, b"yes"), Answer::Unclear(_)));
        assert!(matches!(answer(StatusCode::BAD_GATEWAY, br#"{"allow":true}"#), Answer::Unclear(_)));
    }
}
