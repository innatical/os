pub(crate) mod aws;
pub(crate) mod aws_disks;
pub(crate) mod azure;
pub(crate) mod azure_disks;
mod digitalocean;
pub(crate) mod disks;
pub(crate) mod google;
pub(crate) mod google_disks;

use crate::node::Hosted;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
    time::{Duration, Instant},
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, body::Bytes};
use serde::{Deserialize, Serialize};

pub use aws::Aws;
pub use azure::Azure;
pub use digitalocean::DigitalOcean;
pub use google::Google;

use crate::{
    cluster::{AutoscaleChange, AutoscaleState, Made, Traits},
    deploy::{plan::holders, room::Room, run::Current},
};

pub const INSTALL: &str = "https://innatical.cloud/install";
pub const MAX_SERVERS: u8 = 50;
const JOIN_LIFE: Duration = Duration::from_secs(30 * 60);
const LOST_AFTER: Duration = Duration::from_secs(10 * 60);
const DEFAULT_IDLE: Duration = Duration::from_secs(10 * 60);
const AT_ONCE: usize = 3;
const FIRST_WAIT: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Servers {
    pub cloud: Cloud,
    pub min: u8,
    pub max: u8,
    pub idle_after: Duration,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Cloud {
    DigitalOcean(DigitalOcean),
    Aws(Aws),
    Google(Google),
    Azure(Azure),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawServers {
    min: Option<u8>,
    max: u8,
    idle_after: Option<String>,
    #[serde(default)]
    labels: BTreeMap<String, toml::Value>,
    digitalocean: Option<DigitalOcean>,
    aws: Option<Aws>,
    google: Option<Google>,
    azure: Option<Azure>,
}

impl Servers {
    /// What a new server will be like, going by one that was made before where the settings don't say.
    pub fn new_about(&self, before: Option<&Traits>) -> Traits {
        let (arch, zone) = self.cloud.traits();
        Traits {
            arch: arch.map(str::to_owned).or_else(|| before?.arch.clone()),
            zone: zone.map(str::to_owned).or_else(|| before?.zone.clone()),
            labels: self.labels.clone(),
        }
    }
}

pub fn check(raw: RawServers) -> Result<Servers, Vec<String>> {
    let mut problems = Vec::new();
    let mut clouds: Vec<Cloud> = [
        raw.digitalocean.map(Cloud::DigitalOcean),
        raw.aws.map(Cloud::Aws),
        raw.google.map(Cloud::Google),
        raw.azure.map(Cloud::Azure),
    ]
    .into_iter()
    .flatten()
    .collect();
    let cloud = match clouds.len() {
        1 => clouds.pop(),
        0 => {
            problems.push("Add a [servers.digitalocean], [servers.aws], [servers.google] or [servers.azure] section for where to make servers.".into());
            None
        }
        _ => {
            problems.push("Make servers in one cloud at a time.".into());
            None
        }
    };
    let min = raw.min.unwrap_or(0);
    if raw.max == 0 || raw.max > MAX_SERVERS || min > raw.max {
        problems.push(format!(
            "Set servers max between 1 and {MAX_SERVERS}, and min no higher than max."
        ));
    }
    let idle_after = match raw.idle_after.as_deref() {
        None => DEFAULT_IDLE,
        Some(text) => match crate::deploy::duration(text) {
            Some(after) if after >= Duration::from_secs(60) => after,
            _ => {
                problems.push(
                    "Set servers idle_after to a time like \"10m\" (at least a minute).".into(),
                );
                DEFAULT_IDLE
            }
        },
    };
    if let Some(cloud) = &cloud {
        problems.extend(cloud.problems());
    }
    let labels: Option<BTreeMap<String, String>> = raw
        .labels
        .into_iter()
        .map(|(key, value)| Some((key, crate::deploy::label_text(value)?)))
        .collect();
    let labels = labels.filter(crate::cluster::valid_labels).unwrap_or_else(|| {
        problems.push(
            "Set servers labels to short names and values, like { pool = \"extra\" }. zone and arch are set by the server itself.".into(),
        );
        BTreeMap::new()
    });
    match cloud {
        Some(cloud) if problems.is_empty() => Ok(Servers {
            cloud,
            min,
            max: raw.max,
            idle_after,
            labels,
        }),
        _ => Err(problems),
    }
}

pub(crate) fn plain(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 200
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn path(text: &str) -> bool {
    text.split('/').all(plain)
}

type Checked<'a> = Vec<(&'static str, &'a str)>;

pub(crate) struct Keys(BTreeMap<&'static str, String>);

impl Keys {
    fn get(&self, name: &str) -> Result<&str, String> {
        self.0
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| format!("Add {name} to the server vault."))
    }
}

impl Cloud {
    pub fn name(&self) -> &'static str {
        match self {
            Cloud::DigitalOcean(_) => "DigitalOcean",
            Cloud::Aws(_) => "AWS",
            Cloud::Google(_) => "Google Cloud",
            Cloud::Azure(_) => "Azure",
        }
    }

    /// What's known about a new server's processor and zone before there is one.
    fn traits(&self) -> (Option<&'static str>, Option<&str>) {
        let named = |arm: bool| Some(if arm { "arm64" } else { "amd64" });
        match self {
            Cloud::DigitalOcean(c) => (named(false), Some(&c.region)),
            Cloud::Aws(c) => (named(aws::arm(&c.size)), None),
            Cloud::Google(c) => (named(google::arm(&c.size)), Some(&c.zone)),
            Cloud::Azure(_) => (None, None),
        }
    }

    pub fn secrets(&self) -> &'static [&'static str] {
        match self {
            Cloud::DigitalOcean(_) => &["DIGITALOCEAN_TOKEN"],
            Cloud::Aws(_) => &["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"],
            Cloud::Google(_) => &["GOOGLE_CREDENTIALS"],
            Cloud::Azure(_) => &["AZURE_TENANT_ID", "AZURE_CLIENT_ID", "AZURE_CLIENT_SECRET"],
        }
    }

    fn problems(&self) -> Vec<String> {
        let (fields, paths): (Checked, Checked) = match self {
            Cloud::DigitalOcean(c) => (
                [("region", c.region.as_str()), ("size", c.size.as_str())]
                    .into_iter()
                    .chain(c.vpc.as_deref().map(|v| ("vpc", v)))
                    .chain(c.image.as_deref().map(|v| ("image", v)))
                    .collect(),
                Vec::new(),
            ),
            Cloud::Aws(c) => (
                [("region", c.region.as_str()), ("size", c.size.as_str())]
                    .into_iter()
                    .chain(c.subnet.as_deref().map(|v| ("subnet", v)))
                    .chain(
                        c.security_groups
                            .iter()
                            .map(|v| ("security_groups", v.as_str())),
                    )
                    .collect(),
                Vec::new(),
            ),
            Cloud::Google(c) => (
                [("zone", c.zone.as_str()), ("size", c.size.as_str())]
                    .into_iter()
                    .chain(c.project.as_deref().map(|v| ("project", v)))
                    .chain(c.tags.iter().map(|v| ("tags", v.as_str())))
                    .collect(),
                [
                    c.image.as_deref().map(|v| ("image", v)),
                    c.network.as_deref().map(|v| ("network", v)),
                    c.subnet.as_deref().map(|v| ("subnet", v)),
                ]
                .into_iter()
                .flatten()
                .collect(),
            ),
            Cloud::Azure(c) => (
                [
                    ("subscription", c.subscription.as_str()),
                    ("resource_group", c.resource_group.as_str()),
                    ("location", c.location.as_str()),
                    ("size", c.size.as_str()),
                ]
                .into_iter()
                .collect(),
                [("subnet", c.subnet.as_str())]
                    .into_iter()
                    .chain(
                        c.network_security_group
                            .as_deref()
                            .map(|v| ("network_security_group", v)),
                    )
                    .collect(),
            ),
        };
        let mut problems: Vec<String> = fields
            .into_iter()
            .filter(|(_, value)| !plain(value))
            .chain(
                paths
                    .into_iter()
                    .filter(|(_, value)| !path(value.trim_start_matches('/'))),
            )
            .map(|(field, _)| format!("The {} {field} isn't valid.", self.name()))
            .collect();
        if let Cloud::Azure(c) = self
            && c.image
                .as_deref()
                .is_some_and(|i| i.split(':').count() != 4 || !i.split(':').all(plain))
        {
            problems.push("Set the Azure image to publisher:offer:sku:version.".into());
        }
        problems.dedup();
        problems
    }

    async fn create(&self, keys: &Keys, name: &str, script: &str) -> Result<(), String> {
        match self {
            Cloud::DigitalOcean(c) => c.create(keys, name, script).await,
            Cloud::Aws(c) => c.create(keys, name, script).await,
            Cloud::Google(c) => c.create(keys, name, script).await,
            Cloud::Azure(c) => c.create(keys, name, script).await,
        }
    }

    async fn room(&self, keys: &Keys) -> Result<Option<Room>, String> {
        let size = match self {
            Cloud::DigitalOcean(c) => c.megabytes(keys).await,
            Cloud::Aws(c) => c.megabytes(keys).await,
            Cloud::Google(c) => c.megabytes(keys).await,
            Cloud::Azure(c) => c.megabytes(keys).await,
        }?;
        Ok(size.map(|(megabytes, cores)| Room::usable((megabytes << 20) / 20 * 19, cores)))
    }

    async fn delete(&self, keys: &Keys, name: &str) -> Result<(), String> {
        match self {
            Cloud::DigitalOcean(c) => c.delete(keys, name).await,
            Cloud::Aws(c) => c.delete(keys, name).await,
            Cloud::Google(c) => c.delete(keys, name).await,
            Cloud::Azure(c) => c.delete(keys, name).await,
        }
    }
}

pub fn script(name: &str, token: &str) -> Option<String> {
    let safe = |text: &str| {
        text.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '='))
    };
    (safe(name) && safe(token)).then(|| {
        format!(
            "#!/bin/sh\n\
             set -eu\n\
             [ -e /usr/local/bin/innos ] && exit 0\n\
             hostnamectl set-hostname {name} || hostname {name}\n\
             install -d -m 0700 /var/lib/innos\n\
             (umask 077 && printf '%s\\n' '{token}' > /var/lib/innos/join)\n\
             curl -fsSL --proto '=https' --retry 5 {INSTALL} | sh\n"
        )
    })
}

pub(crate) struct Reply {
    pub status: hyper::StatusCode,
    pub body: Vec<u8>,
    pub location: Option<String>,
}

impl Reply {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_default()
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body)
            .chars()
            .take(300)
            .collect()
    }
}

pub(crate) async fn call(
    method: Method,
    url: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
) -> Result<Reply, String> {
    let http = innos::cloud::http_client(None)?;
    let mut request = Request::builder().method(method).uri(url);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let request = request
        .body(Full::new(Bytes::from(body)))
        .map_err(|e| e.to_string())?;
    let host = request.uri().host().unwrap_or_default().to_owned();
    let response = tokio::time::timeout(Duration::from_secs(60), http.request(request))
        .await
        .map_err(|_| format!("{host} didn't answer in time."))?
        .map_err(|e| format!("couldn't reach {host}: {e}"))?;
    let status = response.status();
    let location = response.headers().get(hyper::header::LOCATION);
    let location = location.and_then(|url| url.to_str().ok()).map(str::to_owned);
    let body = Limited::new(response.into_body(), 4 * 1024 * 1024)
        .collect()
        .await
        .map_err(|e| e.to_string())?
        .to_bytes()
        .to_vec();
    Ok(Reply { status, body, location })
}

pub(crate) fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", aws::encode(k), aws::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Status {
    pub problem: Option<String>,
    pub retry_at: Option<u64>,
}

#[derive(Default)]
pub struct Autoscaler {
    idle: Mutex<BTreeMap<u64, Instant>>,
    wait: Mutex<Option<(Instant, Duration)>>,
    status: Mutex<Status>,
    size: Mutex<Option<(Cloud, Option<Room>)>>,
}

impl Autoscaler {
    pub fn new_server(&self) -> Option<Room> {
        self.size.lock().unwrap().as_ref().and_then(|(_, room)| *room)
    }

    fn learned(&self, cloud: &Cloud, room: Option<Room>) {
        *self.size.lock().unwrap() = Some((cloud.clone(), room));
    }

    fn knows(&self, cloud: &Cloud) -> bool {
        self.size.lock().unwrap().as_ref().is_some_and(|(known, _)| known == cloud)
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    fn waiting(&self) -> bool {
        self.wait
            .lock()
            .unwrap()
            .is_some_and(|(until, _)| Instant::now() < until)
    }

    fn failed(&self, problem: String) {
        tracing::warn!(problem, "autoscaling servers");
        let mut wait = self.wait.lock().unwrap();
        let next = wait.map_or(FIRST_WAIT, |(_, last)| (last * 2).min(LONGEST_WAIT));
        *wait = Some((Instant::now() + next, next));
        *self.status.lock().unwrap() = Status {
            problem: Some(problem),
            retry_at: Some(innos::now() + next.as_secs()),
        };
        innos::changes::emit(&["deploy"]);
    }

    fn worked(&self) {
        *self.wait.lock().unwrap() = None;
        let had = std::mem::take(&mut *self.status.lock().unwrap());
        if had.problem.is_some() {
            innos::changes::emit(&["deploy"]);
        }
    }
}

async fn keys(server: &Hosted, cloud: &Cloud) -> Result<Keys, String> {
    named_keys(server, cloud.secrets()).await
}

async fn disk_keys(server: &Hosted, names: &[&'static str]) -> Result<Keys, String> {
    named_keys(server, names).await.map_err(|problem| format!("Cloud disks can't be used yet. {problem}"))
}

async fn named_keys(server: &Hosted, names: &[&'static str]) -> Result<Keys, String> {
    let mut found = BTreeMap::new();
    for name in names {
        match server.vaults.server_secret(name).await {
            Ok(Some(value)) => {
                found.insert(*name, value.trim().to_owned());
            }
            Ok(None) => return Err(format!("Add {name} to the server vault.")),
            Err(_) => return Err("This server can't open the server vault yet.".into()),
        }
    }
    Ok(Keys(found))
}

fn new_name() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("innos-{}", &id[..10])
}

pub async fn adjust(server: &Hosted, now: &Current) {
    let Some(state) = server.cluster.autoscale_state().await else {
        return;
    };
    if state.servers.is_empty() && now.spec.servers.is_none() {
        server.deployer.autoscaler.worked();
        return;
    }
    if let Err(problem) = round(server, now, &state).await {
        server.deployer.autoscaler.failed(problem);
    }
}

async fn round(server: &Hosted, now: &Current, state: &AutoscaleState) -> Result<(), String> {
    let scaler = &server.deployer.autoscaler;
    let world = &now.world;
    let busy: BTreeSet<u64> = now
        .spec
        .services
        .iter()
        .filter(|(_, spec)| !spec.every)
        .map(|(service, _)| service)
        .chain(world.retired.iter())
        .flat_map(|service| holders(world, service))
        .map(|s| s.id)
        .chain(world.rolling.values().flatten().copied())
        .collect();
    let member = |id: u64| world.servers.iter().find(|s| s.id == id);

    for (name, made) in &state.servers {
        let gone = match made.node {
            None => innos::now().saturating_sub(made.created_at) > JOIN_LIFE.as_secs(),
            Some(node) => match member(node) {
                None => true,
                Some(s) => s.offline_for > LOST_AFTER || (made.draining && !busy.contains(&node)),
            },
        };
        let stale = made.draining && made.node.is_none();
        if !gone && !stale {
            continue;
        }
        if let Some(node) = made.node
            && member(node).is_some()
        {
            match server.cluster.remove(node).await {
                Ok(()) => {}
                Err(innos::error::AppError::Api(_, "server_not_found")) => {}
                Err(error) => {
                    return Err(format!("Couldn't take {name} out of the cluster: {error}"));
                }
            }
        }
        let keys = keys(server, &made.cloud).await?;
        made.cloud
            .delete(&keys, name)
            .await
            .map_err(|e| format!("Couldn't delete {name} from {}: {e}", made.cloud.name()))?;
        tracing::info!(name, "deleted a made server");
        scaler
            .idle
            .lock()
            .unwrap()
            .retain(|id, _| Some(*id) != made.node);
        server
            .cluster
            .autoscale_change(AutoscaleChange::Gone(name.clone()))
            .await
            .map_err(|e| e.to_string())?;
        if made.node.is_none() && !made.draining {
            return Err(format!(
                "{name} didn't join the cluster within {} minutes, so it was deleted. Check that it can reach the cluster's addresses.",
                JOIN_LIFE.as_secs() / 60
            ));
        }
    }

    let Some(wanted) = &now.spec.servers else {
        for (name, made) in &state.servers {
            if !made.draining {
                server
                    .cluster
                    .autoscale_change(AutoscaleChange::Drain(name.clone()))
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        scaler.worked();
        return Ok(());
    };

    let live: Vec<(&String, &Made)> = state.servers.iter().filter(|(_, m)| !m.draining).collect();
    let joining = live
        .iter()
        .filter(|(_, m)| {
            m.node
                .is_none_or(|node| !member(node).is_some_and(|s| s.up))
        })
        .count();
    let seen = live
        .iter()
        .filter(|(_, m)| m.cloud == wanted.cloud)
        .find_map(|(_, m)| member(m.node?)?.room);
    if let Some(room) = seen {
        scaler.learned(&wanted.cloud, Some(room));
    } else if !scaler.knows(&wanted.cloud) && now.plan.short > 0 {
        let keys = keys(server, &wanted.cloud).await?;
        let room = wanted.cloud.room(&keys).await.unwrap_or_else(|error| {
            tracing::warn!(error, "asking how big a new server is");
            None
        });
        scaler.learned(&wanted.cloud, room);
        return Ok(());
    }
    let short = now.plan.short.saturating_sub(joining);
    let below = usize::from(wanted.min).saturating_sub(live.len());
    let room = usize::from(wanted.max).saturating_sub(live.len());
    let make = short.max(below).min(room).min(AT_ONCE);
    if make > 0 && !scaler.waiting() {
        let keys = keys(server, &wanted.cloud).await?;
        for _ in 0..make {
            let name = new_name();
            let (token, ticket) = server
                .cluster
                .ticket_lasting(JOIN_LIFE)
                .await
                .map_err(|e| e.to_string())?;
            let script = script(&name, &token).ok_or("The join ticket isn't usable.")?;
            server
                .cluster
                .autoscale_change(AutoscaleChange::Made {
                    name: name.clone(),
                    made: Box::new(Made {
                        cloud: wanted.cloud.clone(),
                        ticket,
                        created_at: innos::now(),
                        node: None,
                        draining: false,
                    }),
                })
                .await
                .map_err(|e| e.to_string())?;
            tracing::info!(name, cloud = wanted.cloud.name(), "making a server");
            if let Err(error) = wanted.cloud.create(&keys, &name, &script).await {
                let _ = wanted.cloud.delete(&keys, &name).await;
                server
                    .cluster
                    .autoscale_change(AutoscaleChange::Gone(name.clone()))
                    .await
                    .map_err(|e| e.to_string())?;
                return Err(format!(
                    "Couldn't make a server on {}: {error}",
                    wanted.cloud.name()
                ));
            }
        }
    }

    let drain = {
        let mut idle = scaler.idle.lock().unwrap();
        let mut spare = live.len().saturating_sub(usize::from(wanted.min));
        let mut drain = None;
        for (name, made) in &live {
            let Some(node) = made.node else {
                continue;
            };
            let up = member(node).is_some_and(|s| s.up && world.listed.contains(&node));
            if !up || busy.contains(&node) || short > 0 {
                idle.remove(&node);
                continue;
            }
            let since = *idle.entry(node).or_insert_with(Instant::now);
            if spare > 0 && drain.is_none() && since.elapsed() >= wanted.idle_after {
                spare -= 1;
                idle.remove(&node);
                drain = Some((*name).clone());
            }
        }
        idle.retain(|node, _| live.iter().any(|(_, m)| m.node == Some(*node)));
        drain
    };
    if let Some(name) = drain {
        tracing::info!(name, "draining an idle made server");
        server
            .cluster
            .autoscale_change(AutoscaleChange::Drain(name))
            .await
            .map_err(|e| e.to_string())?;
    }
    if make == 0 || !scaler.waiting() {
        scaler.worked();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Servers, Vec<String>> {
        check(toml::from_str(text).map_err(|e| vec![e.to_string()])?)
    }

    #[test]
    fn reads_a_digitalocean_fleet() {
        let servers = parse(
            r#"
            max = 4
            idle_after = "15m"
            [digitalocean]
            region = "nyc3"
            size = "s-2vcpu-4gb"
            vpc = "5a4981aa-9653-4bd1-bef5-d6bff52042e4"
            tags = ["web"]
            "#,
        )
        .unwrap();
        assert_eq!(servers.min, 0);
        assert_eq!(servers.max, 4);
        assert_eq!(servers.idle_after, Duration::from_secs(900));
        let Cloud::DigitalOcean(c) = servers.cloud else {
            panic!("expected DigitalOcean");
        };
        assert_eq!(c.region, "nyc3");
    }

    #[test]
    fn wants_exactly_one_cloud() {
        assert!(parse("max = 2").is_err());
        let both = parse(
            r#"
            max = 2
            [digitalocean]
            region = "nyc3"
            size = "s-1vcpu-1gb"
            [aws]
            region = "us-east-1"
            size = "t3.small"
            "#,
        );
        assert_eq!(both.unwrap_err(), ["Make servers in one cloud at a time."]);
    }

    #[test]
    fn refuses_values_that_could_change_the_request() {
        let bad = parse(
            r#"
            max = 2
            [google]
            project = "mine/../../other"
            zone = "us-central1-a"
            size = "e2-medium"
            "#,
        );
        assert_eq!(bad.unwrap_err(), ["The Google Cloud project isn't valid."]);
        let azure = parse(
            r#"
            max = 2
            [azure]
            subscription = "00000000-0000-0000-0000-000000000000"
            resource_group = "innos"
            location = "eastus"
            size = "Standard_B2s"
            subnet = "/subscriptions/x/resourceGroups/innos/providers/Microsoft.Network/virtualNetworks/net/subnets/default"
            image = "Debian:debian-12"
            "#,
        );
        assert_eq!(
            azure.unwrap_err(),
            ["Set the Azure image to publisher:offer:sku:version."]
        );
    }

    #[test]
    fn the_startup_script_installs_and_joins() {
        let script = script("innos-abc", "eyJ0b2tlbiI6MX0").unwrap();
        assert!(script.contains("printf '%s\\n' 'eyJ0b2tlbiI6MX0' > /var/lib/innos/join"));
        assert!(script.contains("hostnamectl set-hostname innos-abc"));
        assert!(script.contains(INSTALL));
        assert!(super::script("innos-abc", "x'; rm -rf /").is_none());
    }
}
