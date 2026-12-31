use hyper::{Method, StatusCode};
use serde_json::{Value, json};

use crate::alerts::{Alert, accepted, message, send};
use innos::{cloud::Http, error::Result};

const COMPONENTS_V2: u32 = 1 << 15;
const CONTAINER: u8 = 17;
const TEXT: u8 = 10;
const SEPARATOR: u8 = 14;
const RED: u32 = 0xef4444;
const AMBER: u32 = 0xf59e0b;
const GREEN: u32 = 0x22c55e;
const BLUE: u32 = 0x3b82f6;
const MOST_TITLE: usize = 200;
const MOST_PROSE: usize = 1200;
const MOST_OUTPUT: usize = 900;
const MOST_NAME: usize = 60;
const MOST_PLAIN: usize = 1900;

pub struct Discord {
    webhook: String,
    query: String,
}

impl Discord {
    pub fn at(url: &str) -> Option<Self> {
        let uri: hyper::Uri = url.parse().ok()?;
        let host = uri.host()?.to_ascii_lowercase();
        let theirs = ["discord.com", "discordapp.com"].iter().any(|name| {
            host.strip_suffix(name)
                .is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
        });
        let path = uri.path().trim_end_matches('/');
        let parts: Vec<&str> = path.split('/').skip(1).collect();
        let hook = match parts.as_slice() {
            ["api", "webhooks", _, _] => true,
            ["api", version, "webhooks", _, _] => version.starts_with('v'),
            _ => false,
        };
        (theirs && hook).then(|| Self {
            webhook: format!("https://{host}{path}"),
            query: uri
                .query()
                .into_iter()
                .flat_map(|query| query.split('&'))
                .filter(|pair| pair.starts_with("thread_id="))
                .map(|pair| format!("&{pair}"))
                .collect(),
        })
    }

    /// Changes the earlier message when a problem is over, and posts a new one if that's gone.
    pub async fn deliver(
        &self,
        http: &Http,
        alert: &Alert,
        resolved: bool,
        cluster: &str,
        earlier: Option<&str>,
    ) -> Result<Option<String>> {
        let body = card(alert, resolved, cluster);
        let Self { webhook, query } = self;
        if let Some(id) = earlier {
            let url = format!("{webhook}/messages/{id}?with_components=true{query}");
            let (status, _) = send(http, Method::PATCH, &url, None, &body).await?;
            if !matches!(status, StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST) {
                accepted(status)?;
                return Ok(None);
            }
        }
        let url = format!("{webhook}?wait=true&with_components=true{query}");
        let (status, said) = send(http, Method::POST, &url, None, &body).await?;
        if status == StatusCode::BAD_REQUEST {
            tracing::warn!(said = %String::from_utf8_lossy(&said), "Discord refused an alert's layout, so it's sent as text");
            let line = message(alert, resolved, cluster)["content"]
                .as_str()
                .map(|line| cut(line, MOST_PLAIN));
            let plain = json!({ "content": line, "allowed_mentions": { "parse": [] } });
            let (status, _) = send(http, Method::POST, &url, None, &plain).await?;
            accepted(status)?;
            return Ok(None);
        }
        accepted(status)?;
        let made: Value = serde_json::from_slice(&said).unwrap_or_default();
        Ok(made["id"].as_str().map(str::to_owned))
    }
}

fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.to_owned(),
    }
}

fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '*' | '_' | '~' | '`' | '|' | '<' | '>' | '[' | ']' | '#') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn lasted(seconds: i64) -> String {
    let count = |n: i64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    match seconds {
        ..60 => "less than a minute".into(),
        60..3600 => count(seconds / 60, "minute"),
        3600..86400 => count(seconds / 3600, "hour"),
        _ => count(seconds / 86400, "day"),
    }
}

fn card(alert: &Alert, resolved: bool, cluster: &str) -> Value {
    let (mark, color) = match (resolved, alert.severity.as_str()) {
        (true, _) => ("Resolved", GREEN),
        (false, "bad") => ("Problem", RED),
        (false, "warn") => ("Warning", AMBER),
        _ => ("Notice", BLUE),
    };
    let text = |content: String| json!({ "type": TEXT, "content": content });
    let title = escaped(&cut(&alert.title, MOST_TITLE));
    let mut parts = vec![text(match resolved {
        true => format!("### ~~{title}~~"),
        false => format!("### {title}"),
    })];
    let over = alert.resolved_at.filter(|_| resolved);
    if let Some(over) = over {
        parts.push(text(format!(
            "This is over. It lasted {}.",
            lasted(over - alert.raised_at)
        )));
    } else {
        let (prose, output) = alert.text.split_once('\n').unwrap_or((&alert.text, ""));
        if !prose.trim().is_empty() {
            parts.push(text(escaped(&cut(prose.trim(), MOST_PROSE))));
        }
        let output = output.trim_matches('\n').replace("```", "'''");
        if !output.trim().is_empty() {
            parts.push(text(format!("```\n{}\n```", cut(&output, MOST_OUTPUT))));
        }
    }
    let at = over.unwrap_or(alert.raised_at);
    let mut about = vec![format!("**{mark}**"), escaped(&cut(cluster, MOST_NAME))];
    about.extend(alert.server.as_deref().map(|server| escaped(&cut(server, MOST_NAME))));
    about.push(format!("<t:{at}:R>"));
    parts.push(json!({ "type": SEPARATOR, "divider": true, "spacing": 1 }));
    parts.push(text(format!("-# {}", about.join("  ·  "))));
    json!({
        "flags": COMPONENTS_V2,
        "allowed_mentions": { "parse": [] },
        "components": [{ "type": CONTAINER, "accent_color": color, "components": parts }],
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Json, Router, extract::State, http::Uri};

    use super::*;

    fn alert() -> Alert {
        Alert {
            id: "1".into(),
            key: "k".into(),
            kind: "service".into(),
            severity: "bad".into(),
            title: "my_api couldn't be deployed".into(),
            text: "Update my_api on box-1:\nError: no space left\n```".into(),
            service: Some("my_api".into()),
            server: Some("box-1".into()),
            raised_at: 1000,
            resolved_at: None,
            dismissed_at: None,
        }
    }

    #[test]
    fn only_discord_webhooks_count() {
        let found = Discord::at("https://discord.com/api/webhooks/1/abc?thread_id=9&wait=false").unwrap();
        assert_eq!(found.webhook, "https://discord.com/api/webhooks/1/abc");
        assert_eq!(found.query, "&thread_id=9");
        assert!(Discord::at("https://ptb.discord.com/api/v10/webhooks/1/abc").is_some());
        assert!(Discord::at("https://discord.com/api/webhooks/1/abc/slack").is_none());
        assert!(Discord::at("https://notdiscord.com/api/webhooks/1/abc").is_none());
        assert!(Discord::at("https://hooks.slack.com/services/T/B/X").is_none());
    }

    #[test]
    fn cards_separate_what_happened_from_the_output() {
        let mut alert = alert();
        let raised = card(&alert, false, "Lab");
        assert_eq!(raised["flags"], 32768);
        assert!(raised.get("content").is_none());
        let inside = &raised["components"][0];
        assert_eq!(inside["accent_color"], RED);
        assert_eq!(inside["components"][0]["content"], "### my\\_api couldn't be deployed");
        assert_eq!(inside["components"][1]["content"], "Update my\\_api on box-1:");
        assert_eq!(inside["components"][2]["content"], "```\nError: no space left\n'''\n```");
        assert_eq!(
            inside["components"][4]["content"],
            "-# **Problem**  ·  Lab  ·  box-1  ·  <t:1000:R>"
        );

        alert.resolved_at = Some(1130);
        let over = card(&alert, true, "Lab");
        let inside = &over["components"][0];
        assert_eq!(inside["accent_color"], GREEN);
        assert_eq!(
            inside["components"][1]["content"],
            "This is over. It lasted 2 minutes."
        );
        assert!(!over.to_string().contains("no space left"));
    }

    #[test]
    fn cards_stay_under_the_limit() {
        let mut alert = alert();
        let long = "_".repeat(5000);
        alert.title.clone_from(&long);
        alert.server = Some(long.clone());
        alert.text = format!("{long}\n{long}");
        let card = card(&alert, false, &long);
        let parts = card["components"][0]["components"].as_array().unwrap();
        let total: usize = parts
            .iter()
            .filter_map(|p| p["content"].as_str())
            .map(|c| c.chars().count())
            .sum();
        assert!(total <= 4000, "{total}");
    }

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    async fn answer(
        State(seen): State<Seen>,
        method: Method,
        uri: Uri,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let status = match uri.path() {
            path if path.contains("gone") => StatusCode::NOT_FOUND,
            path if path.contains("picky") && body.get("components").is_some() => StatusCode::BAD_REQUEST,
            path if path.contains("busy") => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::OK,
        };
        seen.lock().unwrap().push((format!("{method} {uri}"), body));
        (status, Json(json!({ "id": "77" })))
    }

    #[tokio::test]
    async fn a_problem_and_its_end_are_one_message() {
        let seen = Seen::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().fallback(answer).with_state(seen.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = innos::cloud::http_client(None).unwrap();
        let at = |name: &str| Discord {
            webhook: format!("http://{address}/{name}"),
            query: "&thread_id=9".into(),
        };
        let mut alert = alert();

        let id = at("hook").deliver(&http, &alert, false, "Lab", None).await.unwrap();
        assert_eq!(id.as_deref(), Some("77"));
        assert!(at("busy").deliver(&http, &alert, false, "Lab", None).await.is_err());
        at("picky").deliver(&http, &alert, false, "Lab", None).await.unwrap();
        alert.resolved_at = Some(1130);
        at("hook").deliver(&http, &alert, true, "Lab", Some("77")).await.unwrap();
        at("hook").deliver(&http, &alert, true, "Lab", Some("gone")).await.unwrap();

        let seen = seen.lock().unwrap();
        let calls: Vec<&str> = seen.iter().map(|(call, _)| call.as_str()).collect();
        assert_eq!(
            calls,
            [
                "POST /hook?wait=true&with_components=true&thread_id=9",
                "POST /busy?wait=true&with_components=true&thread_id=9",
                "POST /picky?wait=true&with_components=true&thread_id=9",
                "POST /picky?wait=true&with_components=true&thread_id=9",
                "PATCH /hook/messages/77?with_components=true&thread_id=9",
                "PATCH /hook/messages/gone?with_components=true&thread_id=9",
                "POST /hook?wait=true&with_components=true&thread_id=9",
            ]
        );
        assert!(
            seen[3].1["content"]
                .as_str()
                .unwrap()
                .starts_with("Problem on Lab: ")
        );
    }
}
