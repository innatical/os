use std::{
    collections::VecDeque,
    sync::{Mutex, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use hyper::{
    HeaderMap, Method,
    header::{self, HeaderValue},
};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::{
    alerts::{Raise, Severity},
    deploy::{
        Spec,
        outlet::{self, Sent, To},
        traces::Traces,
    },
    logbook::{self, settings::Send},
    node::Node,
};

const PARENT: &str = "traceparent";
const STATE: &str = "tracestate";
const EVERY: Duration = Duration::from_secs(2);
const AFTER_FAILING: Duration = Duration::from_secs(20);
const WAIT: Duration = Duration::from_secs(30);
const BEHIND: Duration = Duration::from_secs(10 * 60);
const BATCH: usize = 512;
/// Requests keep coming when nothing takes their traces, so only the newest wait.
const MOST: usize = 8192;
const ALERT: &str = "traces";

#[derive(Default)]
pub struct Tracer {
    share: RwLock<Option<f64>>,
    waiting: Mutex<VecDeque<Value>>,
}

pub struct Span {
    trace: [u8; 16],
    id: [u8; 8],
    parent: Option<[u8; 8]>,
    began: SystemTime,
    name: String,
    about: Vec<Value>,
}

/// One request that came in, for the span it gets.
pub struct Asked<'a> {
    pub method: &'a Method,
    pub path: &'a str,
    pub host: &'a str,
    pub service: &'a str,
    pub secure: bool,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N || !text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    let mut found = [0; N];
    for (at, byte) in found.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok()?;
    }
    (found != [0; N]).then_some(found)
}

fn parent(headers: &HeaderMap) -> Option<([u8; 16], [u8; 8])> {
    let text = headers.get(PARENT)?.to_str().ok()?.trim();
    let mut parts = text.split('-');
    let (version, trace, span, flags) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let known = version.len() == 2 && version != "ff" && flags.len() == 2 && (version != "00" || parts.next().is_none());
    known.then(|| Some((unhex(trace)?, unhex(span)?))).flatten()
}

fn attribute(key: &str, value: Value) -> Value {
    json!({ "key": key, "value": value })
}

fn text(key: &str, value: &str) -> Value {
    attribute(key, json!({ "stringValue": value }))
}

fn nanos(at: SystemTime) -> String {
    at.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().to_string()
}

impl Tracer {
    pub fn set(&self, traces: Option<&Traces>) {
        *self.share.write().unwrap() = traces.map(|traces| traces.share);
        if traces.is_none() {
            self.waiting.lock().unwrap().clear();
        }
    }

    /// Goes on with the trace a request is part of, or starts one. The visitor doesn't get to say whether it's kept.
    pub fn start(&self, headers: &mut HeaderMap, asked: Asked) -> Option<Span> {
        let share = (*self.share.read().unwrap())?;
        let mut random = [0; 24];
        aws_lc_rs::rand::fill(&mut random).ok()?;
        let before = parent(headers);
        let mut trace: [u8; 16] = random[..16].try_into().ok()?;
        let id: [u8; 8] = random[16..].try_into().ok()?;
        match &before {
            Some((known, _)) => trace = *known,
            None => drop(headers.remove(STATE)),
        }
        let place = u64::from_be_bytes(trace[8..].try_into().ok()?) as f64 / u64::MAX as f64;
        let kept = place < share || share >= 1.0;
        let value = format!("00-{}-{}-0{}", hex(&trace), hex(&id), u8::from(kept));
        headers.insert(PARENT, HeaderValue::from_str(&value).ok()?);
        let Asked { method, path, host, service, secure } = asked;
        let mut about = vec![
            text("http.request.method", method.as_str()),
            text("url.path", path),
            text("url.scheme", if secure { "https" } else { "http" }),
            text("server.address", host),
            text("innos.service", service),
        ];
        if let Some(agent) = headers.get(header::USER_AGENT).and_then(|value| value.to_str().ok()) {
            about.push(text("user_agent.original", agent));
        }
        kept.then(|| Span {
            trace,
            id,
            parent: before.map(|(_, span)| span),
            began: SystemTime::now(),
            name: format!("{method} {service}"),
            about,
        })
    }

    pub fn finish(&self, span: Option<Span>, status: u16) {
        let Some(mut span) = span else { return };
        span.about.push(attribute("http.response.status_code", json!({ "intValue": status.to_string() })));
        let mut value = json!({
            "traceId": hex(&span.trace),
            "spanId": hex(&span.id),
            "name": span.name,
            "kind": 2,
            "startTimeUnixNano": nanos(span.began),
            "endTimeUnixNano": nanos(SystemTime::now().max(span.began)),
            "attributes": span.about,
            "status": if status >= 500 { json!({ "code": 2 }) } else { json!({}) },
        });
        if let Some(parent) = span.parent {
            value["parentSpanId"] = json!(hex(&parent));
        }
        let mut waiting = self.waiting.lock().unwrap();
        if waiting.len() >= MOST {
            waiting.pop_front();
        }
        waiting.push_back(value);
    }

    fn take(&self) -> Vec<Value> {
        let mut waiting = self.waiting.lock().unwrap();
        let count = waiting.len().min(BATCH);
        waiting.drain(..count).collect()
    }

    fn put_back(&self, spans: Vec<Value>) {
        let mut waiting = self.waiting.lock().unwrap();
        let room = MOST.saturating_sub(waiting.len());
        for span in spans.into_iter().rev().take(room) {
            waiting.push_front(span);
        }
    }
}

fn batch(host: &str, spans: &[Value]) -> Value {
    json!({
        "resourceSpans": [{
            "resource": { "attributes": [text("service.name", "innos-entry"), text("host.name", host)] },
            "scopeSpans": [{ "scope": { "name": "innos" }, "spans": spans }],
        }],
    })
}

async fn send(node: &Node, traces: &Traces, body: &Value) -> Result<(), String> {
    const PATH: &str = "/v1/traces";
    match &traces.to {
        To::Url(url) => {
            let to = Send { url: format!("{url}{PATH}"), headers: traces.headers.clone() };
            logbook::deliver(node, &to, body).await
        }
        To::Service(service) => {
            let sent = Sent { method: Method::POST, path: PATH.into(), headers: Vec::new(), body: body.to_string().into_bytes() };
            let (status, _) = outlet::send(node, &traces.to, traces.port, sent).await?;
            status.is_success().then_some(()).ok_or_else(|| format!("{service} answered {status}."))
        }
    }
}

async fn note(node: &Node, problem: Option<String>) {
    let alerts = &node.services.alerts;
    let noted = match problem {
        None => alerts.resolve(ALERT).await,
        Some(problem) => {
            let raise = Raise {
                key: ALERT.into(),
                kind: "server",
                severity: Severity::Warn,
                title: format!("{} isn't sending its traces", crate::cluster::host_name()),
                text: format!("{problem} Only the newest ones wait until it works again."),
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
    let host = crate::cluster::host_name();
    let mut troubled = true;
    loop {
        sleep(EVERY).await;
        let spec: Spec = node.cluster.deploy_reading().await.or_default();
        let Some(traces) = &spec.traces else {
            if std::mem::take(&mut troubled) {
                note(&node, None).await;
            }
            continue;
        };
        let tracer = &node.deployer.front.traces;
        let spans = tracer.take();
        if spans.is_empty() {
            continue;
        }
        let sent = timeout(WAIT, send(&node, traces, &batch(&host, &spans))).await;
        let problem = sent.unwrap_or_else(|_| Err("It didn't get an answer in time.".into())).err();
        if problem.is_some() || troubled {
            note(&node, problem.clone()).await;
        }
        troubled = problem.is_some();
        if troubled {
            tracer.put_back(spans);
            sleep(AFTER_FAILING).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracer(share: f64) -> Tracer {
        let tracer = Tracer::default();
        let to = To::Url("https://otel.example.com".into());
        tracer.set(Some(&Traces { to, port: 0, headers: Default::default(), share }));
        tracer
    }

    fn asked() -> Asked<'static> {
        Asked { method: &Method::GET, path: "/cart", host: "shop.example.com", service: "web", secure: true }
    }

    const GIVEN: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-00";

    #[test]
    fn a_request_goes_on_with_its_trace() {
        let tracer = tracer(1.0);
        let mut headers = HeaderMap::from_iter([(PARENT.parse().unwrap(), HeaderValue::from_static(GIVEN))]);
        let span = tracer.start(&mut headers, asked());
        let passed = headers[PARENT].to_str().unwrap().to_owned();
        assert!(passed.starts_with("00-0af7651916cd43dd8448eb211c80319c-") && passed.ends_with("-01"), "{passed}");
        assert!(!passed.contains("b7ad6b7169203331"));
        tracer.finish(span, 502);
        let spans = tracer.take();
        assert_eq!(spans[0]["parentSpanId"], "b7ad6b7169203331");
        assert_eq!(spans[0]["spanId"], passed.split('-').nth(2).unwrap());
        assert_eq!((&spans[0]["status"]["code"], &spans[0]["name"]), (&json!(2), &json!("GET web")));
        assert!(tracer.take().is_empty());
        tracer.put_back(spans);
        assert_eq!(tracer.take().len(), 1);
    }

    #[test]
    fn a_bad_trace_starts_over() {
        for wrong in ["", "00-0-0-00", "00-00000000000000000000000000000000-b7ad6b7169203331-01", "ff-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01", "00-0AF7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"] {
            let mut headers = HeaderMap::from_iter([
                (PARENT.parse().unwrap(), HeaderValue::from_str(wrong).unwrap()),
                (STATE.parse().unwrap(), HeaderValue::from_static("a=b")),
            ]);
            let span = tracer(1.0).start(&mut headers, asked()).unwrap();
            assert_eq!(span.parent, None, "{wrong}");
            assert!(!headers.contains_key(STATE));
            assert_eq!(headers[PARENT].len(), 55);
        }
    }

    #[test]
    fn only_a_share_is_kept_and_nothing_changes_when_its_off() {
        let some = tracer(0.5);
        let kept = (0..400).filter(|_| some.start(&mut HeaderMap::new(), asked()).is_some()).count();
        assert!((100..300).contains(&kept), "{kept}");
        let mut headers = HeaderMap::new();
        assert!(tracer(0.0).start(&mut headers, asked()).is_none());
        assert!(headers[PARENT].to_str().unwrap().ends_with("-00"));
        let mut headers = HeaderMap::new();
        assert!(Tracer::default().start(&mut headers, asked()).is_none() && headers.is_empty());
    }
}
