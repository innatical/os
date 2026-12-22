use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use http_body_util::Empty;
use hyper::{Request, body::Bytes, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use tokio::{
    net::TcpStream,
    time::{Instant, MissedTickBehavior, timeout},
};

use crate::docker::{Container, Docker};

pub const HTTP: &str = "innos.health.http";
pub const PORT: &str = "innos.health.port";
pub const INTERVAL: &str = "innos.health.interval";
pub const TIMEOUT: &str = "innos.health.timeout";
pub const START: &str = "innos.health.start";
pub const RETRIES: &str = "innos.health.retries";

const TICK: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Starting,
    Healthy,
    Unhealthy,
}

impl Verdict {
    fn text(self) -> &'static str {
        match self {
            Self::Starting => "health: starting",
            Self::Healthy => "healthy",
            Self::Unhealthy => "unhealthy",
        }
    }
}

#[derive(Debug, PartialEq)]
struct Rules {
    path: String,
    port: u16,
    interval: Duration,
    timeout: Duration,
    start: Duration,
    retries: u32,
}

impl Rules {
    fn read(labels: &HashMap<String, String>) -> Option<Self> {
        let path = labels.get(HTTP).filter(|p| valid_path(p))?.clone();
        let port = labels.get(PORT)?.parse().ok()?;
        let seconds = |key: &str, default: u64| {
            Duration::from_secs(
                labels
                    .get(key)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(default),
            )
        };
        Some(Self {
            path,
            port,
            interval: seconds(INTERVAL, 10),
            timeout: seconds(TIMEOUT, 5),
            start: seconds(START, 0),
            retries: labels
                .get(RETRIES)
                .and_then(|v| v.parse().ok())
                .filter(|r| *r > 0)
                .unwrap_or(3),
        })
    }
}

#[derive(Debug)]
struct Check {
    started: Instant,
    next: Instant,
    failures: u32,
    verdict: Verdict,
    busy: bool,
}

impl Check {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            next: now,
            failures: 0,
            verdict: Verdict::Starting,
            busy: false,
        }
    }

    fn record(&mut self, ok: bool, now: Instant, rules: &Rules) {
        self.busy = false;
        self.next = now + rules.interval;
        if ok {
            self.failures = 0;
            self.verdict = Verdict::Healthy;
        } else if now.duration_since(self.started) >= rules.start {
            self.failures += 1;
            if self.failures >= rules.retries {
                self.verdict = Verdict::Unhealthy;
            }
        }
    }
}

#[derive(Default)]
pub struct Probes {
    checks: Mutex<HashMap<String, Check>>,
}

impl Probes {
    pub fn overlay(&self, containers: &mut [Container]) {
        let checks = self.checks.lock().unwrap();
        for container in containers
            .iter_mut()
            .filter(|c| c.state == "running" && c.labels.contains_key(HTTP))
        {
            let verdict = checks
                .get(&container.id)
                .map_or(Verdict::Starting, |c| c.verdict);
            container.status = format!("{} ({})", container.status, verdict.text());
        }
    }

    pub fn forget(&self, id: &str) {
        self.checks.lock().unwrap().remove(id);
    }

    fn due(&self, containers: &[Container], now: Instant) -> Vec<(String, Rules, SocketAddr)> {
        let mut checks = self.checks.lock().unwrap();
        checks.retain(|id, _| {
            containers
                .iter()
                .any(|c| &c.id == id && c.state == "running")
        });
        containers
            .iter()
            .filter(|c| c.state == "running")
            .filter_map(|c| {
                let rules = Rules::read(&c.labels)?;
                let check = checks
                    .entry(c.id.clone())
                    .or_insert_with(|| Check::new(now));
                if check.busy || check.next > now {
                    return None;
                }
                let Some(ip) = address(c) else {
                    check.record(false, now, &rules);
                    return None;
                };
                check.busy = true;
                let port = rules.port;
                Some((c.id.clone(), rules, SocketAddr::new(ip, port)))
            })
            .collect()
    }

    fn record(&self, id: &str, ok: bool, rules: &Rules) {
        if let Some(check) = self.checks.lock().unwrap().get_mut(id) {
            check.record(ok, Instant::now(), rules);
        }
    }
}

fn address(container: &Container) -> Option<IpAddr> {
    let networks = &container.network.networks;
    networks
        .get(crate::services::MESH_NETWORK)
        .into_iter()
        .chain(networks.values())
        .find_map(|n| n.ip.parse().ok())
}

pub fn valid_path(path: &str) -> bool {
    path.starts_with('/') && path.len() <= 1024 && path.bytes().all(|b| b.is_ascii_graphic())
}

pub async fn keep_probing(docker: Arc<Docker>) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let Ok(containers) = docker.listed().await else {
            continue;
        };
        for (id, rules, address) in docker.probes.due(&containers, Instant::now()) {
            let docker = docker.clone();
            tokio::spawn(async move {
                let ok = http(address, &rules.path, rules.timeout).await;
                docker.probes.record(&id, ok, &rules);
            });
        }
    }
}

async fn http(address: SocketAddr, path: &str, wait: Duration) -> bool {
    let probe = async {
        let stream = TcpStream::connect(address).await.ok()?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.ok()?;
        tokio::spawn(connection);
        let request = Request::get(path)
            .header(header::HOST, address.to_string())
            .header(header::USER_AGENT, "innos-health")
            .body(Empty::<Bytes>::new())
            .ok()?;
        let response = sender.send_request(request).await.ok()?;
        Some((200..400).contains(&response.status().as_u16()))
    };
    matches!(timeout(wait, probe).await, Ok(Some(true)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    fn rules(start: u64, retries: u32) -> Rules {
        Rules {
            path: "/healthz".into(),
            port: 80,
            interval: Duration::from_secs(10),
            timeout: Duration::from_secs(5),
            start: Duration::from_secs(start),
            retries,
        }
    }

    fn container(id: &str, labels: serde_json::Value) -> Container {
        serde_json::from_value(json!({
            "Id": id, "Names": ["/a"], "Image": "i", "State": "running", "Status": "Up 3 seconds",
            "Labels": labels,
            "NetworkSettings": { "Networks": {
                "innos-svc-api": { "IPAddress": "172.20.0.5" },
                "innos-mesh": { "IPAddress": "172.19.0.9" },
            } },
        }))
        .unwrap()
    }

    #[test]
    fn reads_rules_from_labels_with_defaults() {
        let labels = HashMap::from([
            (HTTP.to_owned(), "/healthz".to_owned()),
            (PORT.to_owned(), "3000".to_owned()),
            (START.to_owned(), "30".to_owned()),
        ]);
        let read = Rules::read(&labels).unwrap();
        assert_eq!(read.port, 3000);
        assert_eq!(read.interval, Duration::from_secs(10));
        assert_eq!(read.start, Duration::from_secs(30));
        assert_eq!(read.retries, 3);
        let bad = HashMap::from([
            (HTTP.to_owned(), "healthz".to_owned()),
            (PORT.to_owned(), "3000".to_owned()),
        ]);
        assert!(Rules::read(&bad).is_none());
    }

    #[test]
    fn failures_in_the_start_period_dont_count() {
        let now = Instant::now();
        let rules = rules(60, 2);
        let mut check = Check::new(now);
        for _ in 0..5 {
            check.record(false, now + Duration::from_secs(10), &rules);
        }
        assert_eq!(check.verdict, Verdict::Starting);
        check.record(false, now + Duration::from_secs(61), &rules);
        assert_eq!(check.verdict, Verdict::Starting);
        check.record(false, now + Duration::from_secs(71), &rules);
        assert_eq!(check.verdict, Verdict::Unhealthy);
        check.record(true, now + Duration::from_secs(81), &rules);
        assert_eq!(check.verdict, Verdict::Healthy);
    }

    #[test]
    fn a_success_during_start_is_healthy_and_one_failure_isnt_enough() {
        let now = Instant::now();
        let rules = rules(60, 3);
        let mut check = Check::new(now);
        check.record(true, now + Duration::from_secs(1), &rules);
        assert_eq!(check.verdict, Verdict::Healthy);
        check.record(false, now + Duration::from_secs(90), &rules);
        assert_eq!(check.verdict, Verdict::Healthy);
        assert_eq!(check.next, now + Duration::from_secs(100));
    }

    #[test]
    fn overlays_the_status_docker_would_show() {
        let probes = Probes::default();
        let labels = json!({ "innos.health.http": "/healthz", "innos.health.port": "3000" });
        let mut listed = vec![container("a", labels.clone()), container("b", json!({}))];
        let now = Instant::now();
        let due = probes.due(&listed, now);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].2, "172.19.0.9:3000".parse().unwrap());
        assert!(probes.due(&listed, now).is_empty());
        probes.overlay(&mut listed);
        assert_eq!(listed[0].status, "Up 3 seconds (health: starting)");
        assert_eq!(listed[1].status, "Up 3 seconds");
        probes.record("a", true, &due[0].1);
        let mut again = vec![container("a", labels)];
        probes.overlay(&mut again);
        assert_eq!(again[0].status, "Up 3 seconds (healthy)");
        probes.due(&[], now);
        assert!(probes.checks.lock().unwrap().is_empty());
    }

    async fn serve(reply: &'static str) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = [0; 1024];
                let _ = socket.read(&mut buffer).await;
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        address
    }

    #[tokio::test]
    async fn probes_over_http() {
        let wait = Duration::from_secs(2);
        let ok = serve("HTTP/1.1 204 No Content\r\n\r\n").await;
        assert!(http(ok, "/healthz", wait).await);
        let failing = serve("HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n").await;
        assert!(!http(failing, "/healthz", wait).await);
        let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = silent.local_addr().unwrap();
        assert!(!http(address, "/healthz", Duration::from_millis(200)).await);
    }
}
