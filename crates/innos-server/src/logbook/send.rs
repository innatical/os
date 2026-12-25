use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, StatusCode, body::Bytes, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use super::{LOCAL, Logbook, parse, settings::Send};
use crate::{
    alerts::{Raise, Severity},
    deploy::{Spec, container::fill},
    node::Node,
};

const EVERY: Duration = Duration::from_secs(5);
const AFTER_FAILING: Duration = Duration::from_secs(30);
const WAIT: Duration = Duration::from_secs(60);
const BATCH: usize = 512 * 1024;
const BEHIND: Duration = Duration::from_secs(10 * 60);
const ALERT: &str = "logs";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Sent {
    source: String,
    done: BTreeMap<String, u64>,
}

fn records(source: &str, text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|raw| {
            let line = parse(source, raw)?;
            let at: jiff::Timestamp = line.at.parse().ok()?;
            Some(json!({
                "timeUnixNano": at.as_nanosecond().to_string(),
                "body": { "stringValue": line.text },
                "attributes": [{ "key": "container.name", "value": { "stringValue": line.container } }],
            }))
        })
        .collect()
}

fn batch(service: &str, project: Option<&str>, host: &str, records: Vec<Value>) -> Value {
    let attributes: Vec<Value> = [
        ("service.name", Some(service)),
        ("service.namespace", project),
        ("host.name", Some(host)),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some(json!({ "key": key, "value": { "stringValue": value? } })))
    .collect();
    json!({
        "resourceLogs": [{
            "resource": { "attributes": attributes },
            "scopeLogs": [{ "scope": { "name": "innos" }, "logRecords": records }],
        }],
    })
}

#[derive(Debug, PartialEq)]
enum Answer {
    Taken,
    Refused(String),
    Failed(String),
}

fn judge(status: StatusCode, host: &str) -> Answer {
    match status.as_u16() {
        200..=299 => Answer::Taken,
        400 | 413 | 422 => Answer::Refused(format!("{host} refused some lines and answered {status}.")),
        401 | 403 => Answer::Failed(format!("{host} didn't accept the token and answered {status}.")),
        _ => Answer::Failed(format!("{host} answered {status}.")),
    }
}

struct Sender {
    http: innos::cloud::Http,
    accepted: bool,
}

impl Sender {
    async fn post(&self, to: &Send, headers: &[(String, String)], body: &Value) -> Answer {
        let host = to.host();
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(&to.url)
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let request = match request.body(Full::new(Bytes::from(body.to_string()))) {
            Ok(request) => request,
            Err(error) => return Answer::Failed(error.to_string()),
        };
        match timeout(WAIT, self.http.request(request)).await {
            Err(_) => Answer::Failed(format!("{host} didn't answer in time.")),
            Ok(Err(error)) => Answer::Failed(format!("This server couldn't reach {host}: {error}")),
            Ok(Ok(response)) => {
                let status = response.status();
                let _ = timeout(WAIT, Limited::new(response.into_body(), 1 << 20).collect()).await;
                judge(status, &host)
            }
        }
    }

    async fn round(
        &mut self,
        book: &Logbook,
        spec: &Spec,
        to: &Send,
        headers: &[(String, String)],
        host: &str,
    ) -> Result<(), String> {
        let source = book.source();
        let mut sent = match book.sent().await {
            Some(sent) if sent.source == source => sent,
            _ => {
                let sent = Sent {
                    done: book.have(&source).await,
                    source: source.clone(),
                };
                book.save_sent(&sent).await.map_err(|e| e.to_string())?;
                sent
            }
        };
        let mut own = book.own(&source).await;
        own.sort_by(|a, b| a.1.cmp(&b.1));
        let live: std::collections::BTreeSet<String> =
            own.iter().map(|(service, hour, _)| format!("{service}/{hour}")).collect();
        sent.done.retain(|key, _| live.contains(key));
        let mut refused = None;
        for (service, hour, len) in &own {
            let key = format!("{service}/{hour}");
            let mut at = sent.done.get(&key).copied().unwrap_or(0);
            while at < *len {
                let Ok(text) = book.chunk(&source, service, hour, at, BATCH).await else {
                    break;
                };
                if text.is_empty() {
                    break;
                }
                let records = records(&source, &text);
                let answer = if records.is_empty() {
                    Answer::Taken
                } else {
                    let body = batch(service, spec.project_of(service), host, records);
                    self.post(to, headers, &body).await
                };
                match answer {
                    Answer::Taken => self.accepted = true,
                    Answer::Refused(why) if self.accepted => {
                        tracing::warn!(service, why, "skipping log lines");
                        refused = Some(why);
                    }
                    Answer::Refused(why) => {
                        refused = Some(why);
                        break;
                    }
                    Answer::Failed(why) => return Err(why),
                }
                at += text.len() as u64;
                sent.done.insert(key.clone(), at);
                book.save_sent(&sent).await.map_err(|e| e.to_string())?;
            }
        }
        refused.map_or(Ok(()), Err)
    }
}

/// Sends one thing to an OpenTelemetry address, with the secrets that its headers name.
pub async fn deliver(node: &Node, to: &Send, body: &Value) -> Result<(), String> {
    let headers = headers(node, to).await?;
    let http = innos::cloud::http_client(None)?;
    match (Sender { http, accepted: true }).post(to, &headers, body).await {
        Answer::Taken => Ok(()),
        Answer::Refused(why) | Answer::Failed(why) => Err(why),
    }
}

async fn headers(node: &Node, to: &Send) -> Result<Vec<(String, String)>, String> {
    let mut secrets = BTreeMap::new();
    for name in to.secrets() {
        match node.vaults.server_secret(&name).await {
            Ok(Some(value)) => secrets.insert(name, value.trim().to_owned()),
            Ok(None) => return Err(format!("Add {name} to the server vault.")),
            Err(_) => return Err("This server can't open the server vault yet.".into()),
        };
    }
    Ok(to
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), fill(value, &secrets)))
        .collect())
}

async fn note(node: &Node, problem: Option<&str>) {
    let alerts = &node.services.alerts;
    let noted = match problem {
        None => alerts.resolve(ALERT).await,
        Some(problem) => {
            let raise = Raise {
                key: ALERT.into(),
                kind: "server",
                severity: Severity::Warn,
                title: format!("{} isn't sending its logs", crate::cluster::host_name()),
                text: format!("{problem} It keeps trying from where it stopped, for as long as the logs are kept."),
                service: None,
                server: None,
            };
            alerts.raise_after(raise, BEHIND).await
        }
    };
    if let Err(error) = noted {
        tracing::warn!(%error, "noting an alert");
    }
}

pub async fn keep_sending(node: Node) {
    let book = node.services.logbook.clone();
    let host = crate::cluster::host_name();
    let mut sender: Option<(Send, Sender)> = None;
    let mut troubled = true;
    loop {
        sleep(EVERY).await;
        let reading = node.cluster.deploy_reading().await;
        if !reading.is_current() || book.source() == LOCAL {
            continue;
        }
        let spec = reading.or_default();
        let Some(to) = spec.logs.as_ref().and_then(|logs| logs.send.as_ref()) else {
            sender = None;
            book.forget_sent().await;
            if std::mem::take(&mut troubled) {
                note(&node, None).await;
            }
            continue;
        };
        if sender.as_ref().is_none_or(|(known, _)| known != to) {
            match innos::cloud::http_client(None) {
                Ok(http) => sender = Some((to.clone(), Sender { http, accepted: false })),
                Err(error) => {
                    tracing::warn!(error, "preparing to send logs");
                    continue;
                }
            }
        }
        let Some((_, ready)) = &mut sender else {
            continue;
        };
        let began = Instant::now();
        let result = match headers(&node, to).await {
            Ok(headers) => ready.round(&book, &spec, to, &headers, &host).await,
            Err(problem) => Err(problem),
        };
        let result = match result {
            Ok(()) if began.elapsed() > BEHIND => Err(format!("{} takes them slower than they come in.", to.host())),
            result => result,
        };
        if result.is_err() || troubled {
            note(&node, result.as_ref().err().map(String::as_str)).await;
        }
        troubled = result.is_err();
        if troubled {
            sleep(AFTER_FAILING).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    async fn collector(answers: Vec<u16>) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/logs", listener.local_addr().unwrap());
        let got: Arc<Mutex<Vec<Value>>> = Arc::default();
        let kept = got.clone();
        tokio::spawn(async move {
            for status in answers {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut asked = Vec::new();
                let body = loop {
                    let mut some = [0; 4096];
                    let read = stream.read(&mut some).await.unwrap();
                    asked.extend_from_slice(&some[..read]);
                    let text = String::from_utf8_lossy(&asked).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                    let head = head.to_lowercase();
                    assert!(head.contains("authorization: bearer hush"), "{head}");
                    let length: usize =
                        head.split("content-length: ").nth(1).unwrap().lines().next().unwrap().parse().unwrap();
                    if body.len() >= length {
                        break body.to_owned();
                    }
                };
                kept.lock().unwrap().push(serde_json::from_str(&body).unwrap());
                let reply = format!("HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (url, got)
    }

    fn bodies(sent: &Value) -> Vec<String> {
        sent["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["body"]["stringValue"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn sends_each_line_once_and_goes_on_after_an_outage() {
        let dir = std::env::temp_dir().join(format!("innos-logbook-send-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let book = Logbook::new(dir.clone());
        book.set_source("1".into());
        let at = |ago: i64| {
            let now = jiff::Timestamp::now();
            super::super::fixed(now.checked_sub(jiff::SignedDuration::from_secs(ago)).unwrap())
        };
        let (url, got) = collector(vec![200, 503, 200, 400]).await;
        let to = Send { url, headers: BTreeMap::new() };
        let headers = [("Authorization".to_owned(), "Bearer hush".to_owned())];
        let http = innos::cloud::http_client(None).unwrap();
        let mut sender = Sender { http, accepted: false };
        let spec = Spec::default();

        book.take("c", "api", "api-1", vec![format!("{} before", at(50))]).await;
        assert_eq!(sender.round(&book, &spec, &to, &headers, "tower").await, Ok(()));
        assert!(got.lock().unwrap().is_empty(), "older lines aren't sent when it's turned on");

        book.take("c", "api", "api-1", vec![format!("{} one", at(40)), format!("{} two", at(30))]).await;
        sender.round(&book, &spec, &to, &headers, "tower").await.unwrap();
        let first = got.lock().unwrap()[0].clone();
        assert_eq!(bodies(&first), ["one", "two"]);
        let resource = first["resourceLogs"][0]["resource"].to_string();
        assert!(resource.contains("\"api\"") && resource.contains("\"tower\""), "{resource}");

        book.take("c", "api", "api-1", vec![format!("{} three", at(20))]).await;
        assert!(sender.round(&book, &spec, &to, &headers, "tower").await.is_err());
        let again = Logbook::new(dir.clone());
        again.set_source("1".into());
        again.load().await;
        sender.round(&again, &spec, &to, &headers, "tower").await.unwrap();
        assert_eq!(bodies(&got.lock().unwrap()[2]), ["three"]);

        again.take("c", "api", "api-1", vec![format!("{} bad", at(10))]).await;
        assert!(sender.round(&again, &spec, &to, &headers, "tower").await.is_err());
        assert_eq!(sender.round(&again, &spec, &to, &headers, "tower").await, Ok(()), "a refused batch isn't sent forever");
        assert_eq!(got.lock().unwrap().len(), 4);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_lines_the_service_refuses_are_skipped() {
        assert_eq!(judge(StatusCode::ACCEPTED, "x"), Answer::Taken);
        assert!(matches!(judge(StatusCode::BAD_REQUEST, "x"), Answer::Refused(_)));
        for status in [401, 403, 404, 429, 500, 503] {
            let status = StatusCode::from_u16(status).unwrap();
            assert!(matches!(judge(status, "x"), Answer::Failed(_)), "{status}");
        }
    }
}
