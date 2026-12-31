use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    cluster::Health,
    docker::Container,
    node::Node,
    services::Services,
};
use innos::error::{AppError, Result};

pub const TOKEN: &str = "INNOS_METRICS_TOKEN";
pub const TOKEN_PREFIX: &str = "innm_";
const FRESH_FOR: Duration = Duration::from_secs(5);
const ASK_WAIT: Duration = Duration::from_secs(5);

const FAMILIES: &[(&str, &str, &str)] = &[
    ("innos_up", "gauge", "Whether the server answered the cluster-wide scrape."),
    ("innos_build_info", "gauge", "The innos version the server runs."),
    ("innos_service_up", "gauge", "Whether every container of the service on the server is running."),
    ("innos_service_healthy", "gauge", "Whether every running container of the service passes its health check."),
    ("innos_service_containers", "gauge", "How many containers the service has on the server."),
    ("innos_service_restarts_total", "counter", "How many times Docker restarted the service's containers."),
    ("innos_database_writer", "gauge", "Whether this copy of the database takes writes."),
    ("innos_database_standby", "gauge", "Whether this copy of the database is a standby."),
    ("innos_database_following", "gauge", "Whether this standby streams changes from the writer."),
    ("innos_database_fenced", "gauge", "Whether this copy of the database is fenced read-only."),
    ("innos_database_synchronous", "gauge", "Whether writes wait for a standby to confirm them."),
    ("innos_database_archive_failing", "gauge", "Whether the database can't archive its change log."),
    ("innos_database_replication_lag_seconds", "gauge", "How far this standby's replay is behind the writer, in seconds."),
    ("innos_database_replication_lag_bytes", "gauge", "How far this standby is behind the writer, in bytes."),
    ("innos_database_position_bytes", "gauge", "This copy's position in the change log, in bytes."),
    ("innos_database_standbys", "gauge", "How many standbys stream from this copy."),
    ("innos_database_size_bytes", "gauge", "How much space the database takes."),
    ("innos_database_connections", "gauge", "How many clients are connected to the database."),
    ("innos_database_max_connections", "gauge", "How many clients the database accepts."),
    ("innos_database_last_log_shipped_timestamp_seconds", "gauge", "When the server last shipped the database's change log offsite."),
    ("innos_backup_last_timestamp_seconds", "gauge", "When the service's newest backup on the server was taken."),
    ("innos_offsite_configured", "gauge", "Whether backups are copied to an offsite bucket."),
    ("innos_offsite_problem", "gauge", "Whether the last offsite run failed."),
    ("innos_offsite_waiting_backups", "gauge", "How many backups are waiting to be copied offsite."),
    ("innos_offsite_last_upload_timestamp_seconds", "gauge", "When the server last copied a backup offsite."),
    ("innos_offsite_last_log_timestamp_seconds", "gauge", "When the server last shipped any database change log offsite."),
    ("innos_alerts_active", "gauge", "How many alerts are active on the server."),
    ("innos_cluster_has_leader", "gauge", "Whether the server sees a cluster leader."),
    ("innos_cluster_is_leader", "gauge", "Whether the server leads the cluster."),
    ("innos_cluster_term", "gauge", "The cluster's current election term."),
    ("innos_cluster_voters", "gauge", "How many servers vote in the cluster."),
    ("innos_cluster_voters_up", "gauge", "How many voting servers are up."),
    ("innos_cluster_servers", "gauge", "How many servers are in the cluster."),
    ("innos_cluster_servers_up", "gauge", "How many servers in the cluster are up."),
    ("innos_cluster_quorum", "gauge", "Whether more than half of the voting servers are up."),
    ("innos_host_cpu_usage_percent", "gauge", "How busy the server's processors are."),
    ("innos_host_cpu_cores", "gauge", "How many processor cores the server has."),
    ("innos_host_load1", "gauge", "The server's load average over one minute."),
    ("innos_host_load5", "gauge", "The server's load average over five minutes."),
    ("innos_host_load15", "gauge", "The server's load average over fifteen minutes."),
    ("innos_host_memory_used_bytes", "gauge", "How much memory is in use."),
    ("innos_host_memory_total_bytes", "gauge", "How much memory the server has."),
    ("innos_host_swap_used_bytes", "gauge", "How much swap is in use."),
    ("innos_host_swap_total_bytes", "gauge", "How much swap the server has."),
    ("innos_host_uptime_seconds", "gauge", "How long the server has been up."),
    ("innos_host_disk_used_bytes", "gauge", "How much of the disk is in use."),
    ("innos_host_disk_total_bytes", "gauge", "How big the disk is."),
    ("innos_host_network_received_bytes_total", "counter", "How much the network interface has received."),
    ("innos_host_network_transmitted_bytes_total", "counter", "How much the network interface has sent."),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub name: String,
    pub labels: Vec<(String, String)>,
    pub value: f64,
}

impl Sample {
    fn label(&self, name: &str) -> Option<&str> {
        self.labels
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

struct Samples {
    server: String,
    list: Vec<Sample>,
}

impl Samples {
    fn new(server: String) -> Self {
        Self {
            server,
            list: Vec::new(),
        }
    }

    fn add(&mut self, name: &str, labels: &[(&str, &str)], value: f64) {
        let mut all = vec![("server".to_owned(), self.server.clone())];
        all.extend(labels.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
        self.list.push(Sample {
            name: name.to_owned(),
            labels: all,
            value,
        });
    }

    fn flag(&mut self, name: &str, labels: &[(&str, &str)], on: bool) {
        self.add(name, labels, if on { 1.0 } else { 0.0 });
    }
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

fn number(value: f64) -> String {
    if value.is_nan() {
        "NaN".into()
    } else if value.is_infinite() {
        if value > 0.0 { "+Inf" } else { "-Inf" }.into()
    } else if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

pub fn render(samples: &[Sample]) -> String {
    let mut out = String::new();
    for (name, kind, help) in FAMILIES {
        let mut family: Vec<&Sample> = samples.iter().filter(|s| s.name == *name).collect();
        if family.is_empty() {
            continue;
        }
        family.sort_by(|a, b| a.labels.cmp(&b.labels));
        family.dedup_by(|a, b| a.labels == b.labels);
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} {kind}");
        for sample in family {
            out.push_str(name);
            if !sample.labels.is_empty() {
                let labels: Vec<String> = sample
                    .labels
                    .iter()
                    .map(|(k, v)| format!("{k}=\"{}\"", escape(v)))
                    .collect();
                let _ = write!(out, "{{{}}}", labels.join(","));
            }
            let _ = writeln!(out, " {}", number(sample.value));
        }
    }
    out
}

pub fn lag_bytes(samples: &[Sample]) -> Vec<Sample> {
    let mut writers: BTreeMap<&str, f64> = BTreeMap::new();
    let mut positions: Vec<(&Sample, f64)> = Vec::new();
    let flag = |name: &str, of: &Sample| {
        samples.iter().any(|s| {
            s.name == name
                && s.value == 1.0
                && s.label("service") == of.label("service")
                && s.label("server") == of.label("server")
        })
    };
    for sample in samples.iter().filter(|s| s.name == "innos_database_position_bytes") {
        let Some(service) = sample.label("service") else {
            continue;
        };
        if flag("innos_database_writer", sample) {
            writers.insert(service, sample.value);
        } else if flag("innos_database_standby", sample) {
            positions.push((sample, sample.value));
        }
    }
    positions
        .into_iter()
        .filter_map(|(sample, at)| {
            let writer = writers.get(sample.label("service")?)?;
            Some(Sample {
                name: "innos_database_replication_lag_bytes".into(),
                labels: sample.labels.clone(),
                value: (writer - at).max(0.0),
            })
        })
        .collect()
}

static CACHE: Mutex<Option<(Instant, Vec<Sample>)>> = Mutex::new(None);

pub async fn local(node: &Node) -> Vec<Sample> {
    if let Some((at, samples)) = CACHE.lock().unwrap().as_ref()
        && at.elapsed() < FRESH_FOR
    {
        return samples.clone();
    }
    let samples = gather(node).await;
    *CACHE.lock().unwrap() = Some((Instant::now(), samples.clone()));
    samples
}

async fn gather(node: &Node) -> Vec<Sample> {
    let view = node.cluster.view().await.ok().flatten();
    let name = view
        .as_ref()
        .and_then(|v| v.servers.iter().find(|s| s.me))
        .map_or_else(crate::cluster::host_name, |s| s.name.clone());
    let mut out = Samples::new(name);
    out.flag("innos_build_info", &[("version", innos::VERSION)], true);
    let copies = node.services.known_copies().await.unwrap_or_default();
    services(node, &copies, &mut out).await;
    databases(node, &copies, &mut out).await;
    backups(node, &mut out).await;
    alerts(node, &mut out).await;
    cluster(node, view.as_ref(), &mut out).await;
    host(node, &mut out);
    out.list
}

async fn services(node: &Node, copies: &[(String, Container)], out: &mut Samples) {
    let restarts = futures_util::future::join_all(copies.iter().map(|(_, c)| async {
        node.docker
            .inspect(&c.id)
            .await
            .ok()
            .and_then(|i| i["RestartCount"].as_u64())
            .unwrap_or(0)
    }))
    .await;
    let mut by_service: BTreeMap<&str, (usize, usize, usize, u64)> = BTreeMap::new();
    for ((service, container), restarts) in copies.iter().zip(restarts) {
        if crate::services::together::finished(container) {
            continue;
        }
        let entry = by_service.entry(service).or_default();
        let running = container.state == "running";
        let sick = container.status.contains("(unhealthy)") || container.status.contains("(health: starting)");
        entry.0 += 1;
        entry.1 += usize::from(running);
        entry.2 += usize::from(running && !sick);
        entry.3 += restarts;
    }
    for (service, (total, running, healthy, restarts)) in by_service {
        let labels = [("service", service)];
        out.flag("innos_service_up", &labels, running == total);
        out.flag("innos_service_healthy", &labels, running == total && healthy == total);
        out.add("innos_service_containers", &labels, total as f64);
        out.add("innos_service_restarts_total", &labels, restarts as f64);
    }
}

async fn databases(node: &Node, copies: &[(String, Container)], out: &mut Samples) {
    let names: BTreeSet<&str> = copies
        .iter()
        .filter(|(_, c)| Services::is_database(c) && c.state == "running")
        .map(|(name, _)| name.as_str())
        .collect();
    let found = futures_util::future::join_all(names.iter().map(|name| async move {
        let stats = tokio::time::timeout(ASK_WAIT, node.services.database_stats(name)).await;
        (*name, stats.ok().and_then(|s| s.ok()).flatten())
    }))
    .await;
    let shipped = node.services.offsite.status().logs_shipped;
    for (service, stats) in found {
        if let Some(at) = shipped.get(service) {
            out.add("innos_database_last_log_shipped_timestamp_seconds", &[("service", service)], *at as f64);
        }
        let Some((database, stats)) = stats else {
            continue;
        };
        let labels = [("service", service), ("engine", database.engine.name())];
        out.flag("innos_database_writer", &labels, !stats.standby && !stats.fenced);
        out.flag("innos_database_standby", &labels, stats.standby);
        out.flag("innos_database_following", &labels, stats.standby && stats.following);
        out.flag("innos_database_fenced", &labels, stats.fenced);
        out.flag("innos_database_synchronous", &labels, stats.synchronous);
        out.flag("innos_database_archive_failing", &labels, stats.archive_failing);
        if let Some(lag) = stats.lag {
            out.add("innos_database_replication_lag_seconds", &labels, lag);
        }
        if let Some(position) = stats.position {
            out.add("innos_database_position_bytes", &labels, position as f64);
        }
        out.add("innos_database_standbys", &labels, stats.standbys as f64);
        out.add("innos_database_size_bytes", &labels, stats.size as f64);
        out.add("innos_database_connections", &labels, stats.connections as f64);
        if let Some(max) = stats.max_connections {
            out.add("innos_database_max_connections", &labels, max as f64);
        }
    }
}

async fn backups(node: &Node, out: &mut Samples) {
    if let Ok(latest) = node.services.latest_backups().await {
        for (service, at) in latest {
            out.add("innos_backup_last_timestamp_seconds", &[("service", &service)], (at / 1000) as f64);
        }
    }
    let configured = node.services.backup_target().await.ok().flatten().is_some();
    out.flag("innos_offsite_configured", &[], configured);
    if !configured {
        return;
    }
    let status = node.services.offsite.status();
    out.flag("innos_offsite_problem", &[], status.problem.is_some());
    out.add("innos_offsite_waiting_backups", &[], status.waiting as f64);
    if let Some(at) = status.last_upload {
        out.add("innos_offsite_last_upload_timestamp_seconds", &[], at as f64);
    }
    if let Some(at) = status.last_log {
        out.add("innos_offsite_last_log_timestamp_seconds", &[], at as f64);
    }
}

async fn alerts(node: &Node, out: &mut Samples) {
    let Ok(list) = node.services.alerts.list().await else {
        return;
    };
    for severity in ["info", "warn", "bad"] {
        let active = list
            .iter()
            .filter(|a| a.resolved_at.is_none() && a.severity == severity)
            .count();
        out.add("innos_alerts_active", &[("severity", severity)], active as f64);
    }
}

async fn cluster(node: &Node, view: Option<&crate::cluster::View>, out: &mut Samples) {
    let Some(view) = view else {
        return;
    };
    let voters: Vec<_> = view
        .servers
        .iter()
        .filter(|s| s.role == crate::cluster::Role::Voter)
        .collect();
    let voters_up = voters.iter().filter(|s| s.health == Health::Up).count();
    let up = view.servers.iter().filter(|s| s.health == Health::Up).count();
    out.flag("innos_cluster_has_leader", &[], view.servers.iter().any(|s| s.leader));
    out.flag("innos_cluster_is_leader", &[], view.servers.iter().any(|s| s.leader && s.me));
    if let Some(term) = node.cluster.term().await {
        out.add("innos_cluster_term", &[], term as f64);
    }
    out.add("innos_cluster_voters", &[], voters.len() as f64);
    out.add("innos_cluster_voters_up", &[], voters_up as f64);
    out.add("innos_cluster_servers", &[], view.servers.len() as f64);
    out.add("innos_cluster_servers_up", &[], up as f64);
    out.flag("innos_cluster_quorum", &[], voters_up * 2 > voters.len());
}

fn host(node: &Node, out: &mut Samples) {
    let Some(host) = innos::stats::start(&node.data_dir).host() else {
        return;
    };
    out.add("innos_host_cpu_usage_percent", &[], f64::from(host.cpu));
    out.add("innos_host_cpu_cores", &[], host.cores as f64);
    out.add("innos_host_load1", &[], host.load[0]);
    out.add("innos_host_load5", &[], host.load[1]);
    out.add("innos_host_load15", &[], host.load[2]);
    out.add("innos_host_memory_used_bytes", &[], host.memory_used as f64);
    out.add("innos_host_memory_total_bytes", &[], host.memory_total as f64);
    out.add("innos_host_swap_used_bytes", &[], host.swap_used as f64);
    out.add("innos_host_swap_total_bytes", &[], host.swap_total as f64);
    out.add("innos_host_uptime_seconds", &[], host.uptime as f64);
    for disk in &host.disks {
        let labels = [("mount", disk.mount.as_str())];
        out.add("innos_host_disk_used_bytes", &labels, disk.used as f64);
        out.add("innos_host_disk_total_bytes", &labels, disk.total as f64);
    }
    for interface in &host.interfaces {
        let labels = [("interface", interface.name.as_str())];
        out.add("innos_host_network_received_bytes_total", &labels, interface.received as f64);
        out.add("innos_host_network_transmitted_bytes_total", &labels, interface.sent as f64);
    }
}

pub async fn cluster_wide(node: &Node) -> Vec<Sample> {
    let Some(view) = node.cluster.view().await.ok().flatten() else {
        return local(node).await;
    };
    let asked = view.servers.iter().map(|server| async move {
        let found = if server.me {
            Some(local(node).await)
        } else {
            match server.id.parse() {
                Ok(id) => tokio::time::timeout(ASK_WAIT, ask(node, id)).await.ok().and_then(|r| r.ok()),
                Err(_) => None,
            }
        };
        (server.name.clone(), found)
    });
    let mut all = Vec::new();
    for (name, found) in futures_util::future::join_all(asked).await {
        all.push(Sample {
            name: "innos_up".into(),
            labels: vec![("server".into(), name)],
            value: if found.is_some() { 1.0 } else { 0.0 },
        });
        all.extend(found.into_iter().flatten());
    }
    let lag = lag_bytes(&all);
    all.extend(lag);
    all
}

async fn ask(node: &Node, id: u64) -> Result<Vec<Sample>> {
    let response = crate::api::relayed(
        node,
        id,
        &crate::copies::robot(),
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        "GET",
        "/api/metrics/local".into(),
        None,
    )
    .await?;
    serde_json::from_value(crate::api::relayed_json(response).await?).map_err(AppError::internal)
}

pub fn scrape_token(header: Option<&str>) -> Option<&str> {
    header
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|token| token.starts_with(TOKEN_PREFIX))
}

pub fn new_token() -> Result<String> {
    Ok(format!("{TOKEN_PREFIX}{}", crate::visits::random()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(name: &str, labels: &[(&str, &str)], value: f64) -> Sample {
        Sample {
            name: name.into(),
            labels: labels.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
            value,
        }
    }

    #[test]
    fn renders_the_text_format() {
        let samples = vec![
            sample("innos_service_up", &[("server", "b"), ("service", "web")], 1.0),
            sample("innos_host_load1", &[("server", "a")], 0.25),
            sample("innos_service_up", &[("server", "a"), ("service", "web")], 0.0),
            sample("innos_service_up", &[("server", "a"), ("service", "web")], 0.0),
            sample("innos_unknown", &[], 1.0),
            sample("innos_host_disk_used_bytes", &[("server", "a"), ("mount", "/mnt/\"x\"\\y\nz")], 1e15),
        ];
        assert_eq!(
            render(&samples),
            "# HELP innos_service_up Whether every container of the service on the server is running.\n\
             # TYPE innos_service_up gauge\n\
             innos_service_up{server=\"a\",service=\"web\"} 0\n\
             innos_service_up{server=\"b\",service=\"web\"} 1\n\
             # HELP innos_host_load1 The server's load average over one minute.\n\
             # TYPE innos_host_load1 gauge\n\
             innos_host_load1{server=\"a\"} 0.25\n\
             # HELP innos_host_disk_used_bytes How much of the disk is in use.\n\
             # TYPE innos_host_disk_used_bytes gauge\n\
             innos_host_disk_used_bytes{server=\"a\",mount=\"/mnt/\\\"x\\\"\\\\y\\nz\"} 1000000000000000\n"
        );
    }

    #[test]
    fn numbers_follow_the_format() {
        assert_eq!(number(3.0), "3");
        assert_eq!(number(-2.0), "-2");
        assert_eq!(number(0.5), "0.5");
        assert_eq!(number(f64::NAN), "NaN");
        assert_eq!(number(f64::INFINITY), "+Inf");
        assert_eq!(number(f64::NEG_INFINITY), "-Inf");
        assert_eq!(number(1.7e18), "1700000000000000000");
    }

    #[test]
    fn every_family_is_named_and_typed_once() {
        let mut names: Vec<&str> = FAMILIES.iter().map(|(name, _, _)| *name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), FAMILIES.len());
        for (name, kind, help) in FAMILIES {
            assert!(name.starts_with("innos_"));
            assert!(name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
            assert!(["gauge", "counter"].contains(kind));
            assert_eq!(kind == &"counter", name.ends_with("_total"));
            assert!(!help.contains('\n'));
        }
    }

    #[test]
    fn standbys_lag_behind_the_writer_in_bytes() {
        fn db(server: &str) -> [(&str, &str); 3] {
            [("server", server), ("service", "main"), ("engine", "postgres")]
        }
        let samples = vec![
            sample("innos_database_writer", &db("a"), 1.0),
            sample("innos_database_position_bytes", &db("a"), 5000.0),
            sample("innos_database_standby", &db("b"), 1.0),
            sample("innos_database_position_bytes", &db("b"), 4200.0),
            sample("innos_database_standby", &db("c"), 1.0),
            sample("innos_database_position_bytes", &db("c"), 6000.0),
            sample("innos_database_standby", &[("server", "d"), ("service", "other")], 1.0),
            sample("innos_database_position_bytes", &[("server", "d"), ("service", "other")], 10.0),
        ];
        let lag = lag_bytes(&samples);
        assert_eq!(
            lag,
            vec![
                sample("innos_database_replication_lag_bytes", &db("b"), 800.0),
                sample("innos_database_replication_lag_bytes", &db("c"), 0.0),
            ]
        );
    }

    #[test]
    fn scrape_tokens_need_the_prefix() {
        assert_eq!(scrape_token(Some("Bearer innm_abc")), Some("innm_abc"));
        assert_eq!(scrape_token(Some("Bearer session")), None);
        assert_eq!(scrape_token(Some("innm_abc")), None);
        assert_eq!(scrape_token(None), None);
        assert!(new_token().unwrap().starts_with(TOKEN_PREFIX));
    }
}
