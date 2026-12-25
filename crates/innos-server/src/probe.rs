use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use http_body_util::Empty;
use hyper::{Request, body::Bytes, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use serde_json::{Map, Value, json};
use tokio::{
    net::TcpStream,
    time::{Instant, MissedTickBehavior, timeout},
};

use crate::{
    deploy::container::{Command, Health},
    docker::{Container, Docker},
};

const TICK: Duration = Duration::from_secs(1);

/// Health decides restarts, and Ready only decides traffic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Health,
    Ready,
}

impl Kind {
    fn label(self, key: &str) -> String {
        match self {
            Self::Health => format!("innos.health.{key}"),
            Self::Ready => format!("innos.ready.{key}"),
        }
    }

    pub fn labels(self, health: &Health, port: Option<u16>) -> Map<String, Value> {
        let command = health.command.as_ref().map(|command| match command {
            Command::Line(line) => json!(["sh", "-c", line]).to_string(),
            Command::Args(args) => json!(args).to_string(),
        });
        let port = health.port.or(port).filter(|_| health.http.is_some());
        [
            ("http", health.http.clone()),
            ("command", command),
            ("port", port.map(|p| p.to_string())),
            ("interval", health.interval.map(|s| s.to_string())),
            ("timeout", health.timeout.map(|s| s.to_string())),
            ("start", health.start.map(|s| s.to_string())),
            ("retries", health.retries.map(|r| r.to_string())),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((self.label(key), json!(value?))))
        .collect()
    }
}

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

#[derive(Clone, Debug, PartialEq)]
enum Ask {
    Http { path: String, port: u16 },
    Command(Vec<String>),
}

#[derive(Debug, PartialEq)]
struct Rules {
    ask: Ask,
    interval: Duration,
    timeout: Duration,
    start: Duration,
    retries: u32,
}

impl Rules {
    fn read(labels: &HashMap<String, String>, kind: Kind) -> Option<Self> {
        let label = |key: &str| labels.get(&kind.label(key));
        let ask = match label("http") {
            Some(path) => Ask::Http {
                path: Some(path).filter(|p| valid_path(p))?.clone(),
                port: label("port")?.parse().ok()?,
            },
            None if kind == Kind::Ready => {
                let command: Vec<String> = serde_json::from_str(label("command")?).ok()?;
                Ask::Command(Some(command).filter(|c| !c.is_empty())?)
            }
            None => return None,
        };
        let seconds = |key: &str, default: u64| {
            Duration::from_secs(label(key).and_then(|v| v.parse().ok()).unwrap_or(default))
        };
        Some(Self {
            ask,
            interval: seconds("interval", 10),
            timeout: seconds("timeout", 5),
            start: seconds("start", 0),
            retries: label("retries")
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

#[derive(Debug)]
struct Due {
    id: String,
    kind: Kind,
    rules: Rules,
    address: Option<IpAddr>,
}

#[derive(Default)]
pub struct Probes {
    checks: Mutex<HashMap<(String, Kind), Check>>,
}

impl Probes {
    pub fn overlay(&self, containers: &mut [Container]) {
        let checks = self.checks.lock().unwrap();
        for container in containers.iter_mut().filter(|c| c.state == "running") {
            let verdict = |kind| {
                Rules::read(&container.labels, kind)?;
                let check = checks.get(&(container.id.clone(), kind));
                Some(check.map_or(Verdict::Starting, |c| c.verdict))
            };
            let (health, ready) = (verdict(Kind::Health), verdict(Kind::Ready));
            if let Some(health) = health {
                container.status = format!("{} ({})", container.status, health.text());
            }
            container.ready = ready.map(|v| v == Verdict::Healthy);
        }
    }

    pub fn forget(&self, id: &str) {
        self.checks.lock().unwrap().retain(|(of, _), _| of != id);
    }

    fn due(&self, containers: &[Container], now: Instant) -> Vec<Due> {
        let mut checks = self.checks.lock().unwrap();
        checks.retain(|(id, _), _| {
            containers
                .iter()
                .any(|c| &c.id == id && c.state == "running")
        });
        containers
            .iter()
            .filter(|c| c.state == "running")
            .flat_map(|c| [(c, Kind::Health), (c, Kind::Ready)])
            .filter_map(|(c, kind)| {
                let rules = Rules::read(&c.labels, kind)?;
                let check = checks
                    .entry((c.id.clone(), kind))
                    .or_insert_with(|| Check::new(now));
                if check.busy || check.next > now {
                    return None;
                }
                let shared = || address(crate::services::together::main_of(c, containers)?);
                let address = address(c).or_else(shared);
                if address.is_none() && matches!(rules.ask, Ask::Http { .. }) {
                    check.record(false, now, &rules);
                    return None;
                }
                check.busy = true;
                Some(Due {
                    id: c.id.clone(),
                    kind,
                    rules,
                    address,
                })
            })
            .collect()
    }

    fn record(&self, due: &Due, ok: bool, done: bool) {
        let mut checks = self.checks.lock().unwrap();
        if let Some(check) = checks.get_mut(&(due.id.clone(), due.kind)) {
            check.record(ok, Instant::now(), &due.rules);
            check.busy = !done;
        }
    }
}

pub(crate) fn address(container: &Container) -> Option<IpAddr> {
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

pub async fn keep_probing(docker: Arc<Docker>, program: PathBuf) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let Ok(containers) = docker.listed().await else {
            continue;
        };
        for due in docker.probes.due(&containers, Instant::now()) {
            let (docker, program) = (docker.clone(), program.clone());
            tokio::spawn(async move {
                match (&due.rules.ask, due.address) {
                    (Ask::Http { path, port }, Some(ip)) => {
                        let ok = http(SocketAddr::new(ip, *port), path, due.rules.timeout).await;
                        docker.probes.record(&due, ok, true);
                    }
                    (Ask::Http { .. }, None) => docker.probes.record(&due, false, true),
                    (Ask::Command(command), _) => {
                        command_check(&docker, &program, &due, command).await;
                    }
                }
            });
        }
    }
}

/// Docker leaves the command running if we stop waiting, so a stuck one is never joined by a second.
async fn command_check(docker: &Docker, program: &Path, due: &Due, command: &[String]) {
    let mut asked = tokio::process::Command::new(program);
    asked
        .args(["exec", &due.id])
        .args(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut asked = crate::services::docker_env(asked, &docker.socket);
    let running = asked.status();
    tokio::pin!(running);
    if let Ok(ended) = timeout(due.rules.timeout, &mut running).await {
        docker.probes.record(due, ended.is_ok_and(|s| s.success()), true);
        return;
    }
    loop {
        docker.probes.record(due, false, false);
        if timeout(due.rules.interval, &mut running).await.is_ok() {
            docker.probes.record(due, false, true);
            return;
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
            ask: Ask::Http {
                path: "/healthz".into(),
                port: 80,
            },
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
            (Kind::Health.label("http"), "/healthz".to_owned()),
            (Kind::Health.label("port"), "3000".to_owned()),
            (Kind::Health.label("start"), "30".to_owned()),
        ]);
        assert!(Rules::read(&labels, Kind::Ready).is_none());
        let read = Rules::read(&labels, Kind::Health).unwrap();
        let path = "/healthz".to_owned();
        assert_eq!(read.ask, Ask::Http { path, port: 3000 });
        assert_eq!(read.interval, Duration::from_secs(10));
        assert_eq!(read.start, Duration::from_secs(30));
        assert_eq!(read.retries, 3);
        let bad = HashMap::from([
            (Kind::Health.label("http"), "healthz".to_owned()),
            (Kind::Health.label("port"), "3000".to_owned()),
        ]);
        assert!(Rules::read(&bad, Kind::Health).is_none());
        let ready = Health {
            command: Some(Command::Line("bin/ready".into())),
            http: None,
            port: None,
            interval: Some(2),
            timeout: None,
            start: None,
            retries: None,
        };
        let labels: HashMap<String, String> = Kind::Ready
            .labels(&ready, Some(3000))
            .into_iter()
            .map(|(key, value)| (key, value.as_str().unwrap().to_owned()))
            .collect();
        let read = Rules::read(&labels, Kind::Ready).unwrap();
        assert_eq!(read.ask, Ask::Command(["sh", "-c", "bin/ready"].map(str::to_owned).into()));
        assert_eq!(read.interval, Duration::from_secs(2));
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
        assert_eq!(due[0].address, "172.19.0.9".parse().ok());
        assert!(probes.due(&listed, now).is_empty());
        probes.overlay(&mut listed);
        assert_eq!(listed[0].status, "Up 3 seconds (health: starting)");
        assert_eq!(listed[1].status, "Up 3 seconds");
        probes.record(&due[0], true, true);
        let mut again = vec![container("a", labels)];
        probes.overlay(&mut again);
        assert_eq!(again[0].status, "Up 3 seconds (healthy)");
        probes.due(&[], now);
        assert!(probes.checks.lock().unwrap().is_empty());
    }

    #[test]
    fn a_copy_that_isnt_ready_stays_healthy() {
        let probes = Probes::default();
        let labels = json!({
            "innos.health.http": "/healthz", "innos.health.port": "3000",
            "innos.ready.command": "[\"bin/ready\"]", "innos.ready.retries": "1",
        });
        let seen = || {
            let mut listed = vec![container("a", labels.clone())];
            probes.overlay(&mut listed);
            (listed[0].status.contains("(healthy)"), listed[0].ready)
        };
        let due = probes.due(&[container("a", labels.clone())], Instant::now());
        assert_eq!(due.len(), 2);
        assert_eq!(seen(), (false, Some(false)));
        due.iter().for_each(|d| probes.record(d, true, true));
        assert_eq!(seen(), (true, Some(true)));
        probes.record(&due[1], false, false);
        assert_eq!(seen(), (true, Some(false)));
        let later = Instant::now() + Duration::from_secs(60);
        assert_eq!(probes.due(&[container("a", labels.clone())], later).len(), 1);
        probes.record(&due[1], true, true);
        assert_eq!(seen(), (true, Some(true)));
        probes.forget("a");
        assert_eq!(seen(), (false, Some(false)));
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
