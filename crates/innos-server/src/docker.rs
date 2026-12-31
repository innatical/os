use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{net::UnixStream, time::timeout};

use crate::services::subnets::Subnet;
use innos::error::Result;

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BODY: usize = 16 * 1024 * 1024;
const RECENT: Duration = Duration::from_secs(1);
const WATCHED: Duration = Duration::from_secs(10);

pub struct Docker {
    pub socket: PathBuf,
    pub probes: crate::probe::Probes,
    leaving: Mutex<HashSet<String>>,
    listing: Last<Container>,
    networks: Last<Network>,
    changed: Mutex<Instant>,
    watching: AtomicBool,
}

type Last<T> = tokio::sync::Mutex<Option<Listing<T>>>;

struct Listing<T> {
    began: Instant,
    found: std::result::Result<Vec<T>, String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Network {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "IPAM", default)]
    addresses: Addresses,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Addresses {
    #[serde(rename = "Config", default)]
    ranges: Option<Vec<Range>>,
}

#[derive(Clone, Debug, Deserialize)]
struct Range {
    #[serde(rename = "Subnet")]
    subnet: Option<String>,
    #[serde(rename = "Gateway")]
    gateway: Option<String>,
}

impl Network {
    fn ranges(&self) -> impl Iterator<Item = &Range> {
        self.addresses.ranges.iter().flatten()
    }

    pub fn gateway(&self) -> Option<&str> {
        self.ranges().find_map(|range| range.gateway.as_deref()).filter(|gateway| !gateway.is_empty())
    }
}

/// Containers that get no new connections, because they're about to stop.
pub(crate) struct Leaving<'a> {
    docker: &'a Docker,
    ids: Vec<String>,
}

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        self.docker.leaving.lock().unwrap().retain(|id| !self.ids.contains(id));
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Port {
    #[serde(rename(deserialize = "PublicPort"))]
    pub public: Option<u16>,
    #[serde(rename(deserialize = "PrivatePort"))]
    pub private: u16,
    #[serde(rename(deserialize = "Type"))]
    pub protocol: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Mount {
    #[serde(rename = "Type")]
    pub kind: String,
    #[serde(rename = "Source", default)]
    pub source: PathBuf,
    #[serde(rename = "Destination", default)]
    pub destination: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Container {
    #[serde(rename(deserialize = "Id"))]
    pub id: String,
    #[serde(rename(deserialize = "Names"))]
    pub names: Vec<String>,
    #[serde(rename(deserialize = "Image"))]
    pub image: String,
    #[serde(rename(deserialize = "ImageID"), default, skip_serializing)]
    pub image_id: String,
    #[serde(rename(deserialize = "State"))]
    pub state: String,
    #[serde(rename(deserialize = "Status"))]
    pub status: String,
    #[serde(rename(deserialize = "Labels"), default, skip_serializing)]
    pub labels: HashMap<String, String>,
    #[serde(rename(deserialize = "Ports"), default)]
    pub ports: Vec<Port>,
    #[serde(rename(deserialize = "Mounts"), default, skip_serializing)]
    pub mounts: Vec<Mount>,
    #[serde(rename(deserialize = "NetworkSettings"), default, skip_serializing)]
    pub network: NetworkSettings,
    /// Whether it passes its own check for traffic, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<bool>,
    /// The part this container runs next to, when it isn't a copy itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beside: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Image {
    #[serde(rename = "Id")]
    pub id: String,
    #[serde(rename = "RepoTags", default)]
    tags: Option<Vec<String>>,
    #[serde(rename = "RepoDigests", default)]
    digests: Option<Vec<String>>,
    #[serde(rename = "Size", default)]
    pub size: i64,
    #[serde(rename = "Labels", default, deserialize_with = "or_empty")]
    pub labels: HashMap<String, String>,
}

fn or_empty<'de, D: serde::Deserializer<'de>>(from: D) -> std::result::Result<HashMap<String, String>, D::Error> {
    Ok(Option::deserialize(from)?.unwrap_or_default())
}

impl Image {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let both = self.tags.iter().chain(&self.digests).flatten();
        both.map(String::as_str).filter(|name| !name.contains("<none>"))
    }

    /// What to pass to `docker image rm`, which refuses an id with several names.
    pub fn removable(&self) -> Vec<&str> {
        let (digests, tags): (Vec<&str>, Vec<&str>) = self.names().partition(|name| name.contains('@'));
        match (tags.is_empty(), digests.is_empty()) {
            (false, _) => tags,
            (true, false) => digests,
            (true, true) => vec![&self.id],
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct NetworkSettings {
    #[serde(rename = "Networks", default)]
    pub networks: HashMap<String, Endpoint>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Endpoint {
    #[serde(rename = "IPAddress", default)]
    pub ip: String,
}

impl Docker {
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            probes: Default::default(),
            leaving: Default::default(),
            listing: Default::default(),
            networks: Default::default(),
            changed: Mutex::new(Instant::now()),
            watching: Default::default(),
        }
    }

    pub(crate) fn leave(&self, ids: Vec<String>) -> Leaving<'_> {
        self.leaving.lock().unwrap().extend(ids.iter().cloned());
        self.note_change();
        Leaving { docker: self, ids }
    }

    pub(crate) fn note_change(&self) {
        *self.changed.lock().unwrap() = Instant::now();
    }

    fn mark_leaving(&self, containers: &mut [Container]) {
        let leaving = self.leaving.lock().unwrap();
        for container in containers.iter_mut().filter(|c| leaving.contains(&c.id)) {
            container.ready = Some(false);
        }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        ask(&self.socket, "docker", path, TIMEOUT).await.map_err(crate::failed::docker)
    }

    pub async fn log_stream(&self, id: &str, query: &str) -> Result<hyper::body::Incoming> {
        let failed = |e: &dyn std::fmt::Display| crate::failed::docker(e.to_string());
        let request = async {
            let stream = UnixStream::connect(&self.socket)
                .await
                .map_err(|e| failed(&e))?;
            let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|e| failed(&e))?;
            tokio::spawn(connection);
            let path = format!("/containers/{id}/logs?{query}");
            let request = Request::get(&path)
                .header("host", "docker")
                .body(Empty::<Bytes>::new())
                .map_err(|e| failed(&e))?;
            let response = sender.send_request(request).await.map_err(|e| failed(&e))?;
            if !response.status().is_success() {
                return Err(failed(&format!("{path}: {}", response.status())));
            }
            Ok(response.into_body())
        };
        timeout(TIMEOUT, request).await.map_err(|e| failed(&e))?
    }

    /// Follows container lifecycle events, ending when docker closes the stream.
    pub async fn watch_containers(&self, each: impl FnMut()) -> Result<()> {
        let watched = self.follow_events(each).await;
        self.watching.store(false, Ordering::SeqCst);
        watched
    }

    async fn follow_events(&self, mut each: impl FnMut()) -> Result<()> {
        let failed = |e: &dyn std::fmt::Display| crate::failed::docker(e.to_string());
        let stream = UnixStream::connect(&self.socket).await.map_err(|e| failed(&e))?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(|e| failed(&e))?;
        tokio::spawn(connection);
        let filters = serde_json::json!({
            "type": ["container", "network"],
            "event": ["create", "start", "restart", "stop", "die", "kill", "oom", "pause", "unpause",
                      "destroy", "rename", "update", "health_status", "connect", "disconnect"],
        });
        let path = format!("/events?filters={}", innos::files::encode(&filters.to_string(), false));
        let request = Request::get(&path)
            .header("host", "docker")
            .body(Empty::<Bytes>::new())
            .map_err(|e| failed(&e))?;
        let response = timeout(TIMEOUT, sender.send_request(request))
            .await
            .map_err(|e| failed(&e))?
            .map_err(|e| failed(&e))?;
        if !response.status().is_success() {
            return Err(failed(&format!("{path}: {}", response.status())));
        }
        self.note_change();
        self.watching.store(true, Ordering::SeqCst);
        let mut body = response.into_body();
        while let Some(frame) = body.frame().await {
            if frame.map_err(|e| failed(&e))?.is_data() {
                self.note_change();
                each();
            }
        }
        Ok(())
    }

    pub async fn ping(&self) -> Result<()> {
        self.get::<serde_json::Value>("/version").await.map(drop)
    }

    pub async fn arch(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Version {
            #[serde(rename = "Arch")]
            arch: String,
        }
        Ok(self.get::<Version>("/version").await?.arch)
    }

    /// Whether health checks can run more often while a container starts, which Docker 25 added.
    pub(crate) async fn checks_starts(&self) -> bool {
        #[derive(Deserialize)]
        struct Version {
            #[serde(rename = "ApiVersion")]
            api: String,
        }
        self.get::<Version>("/version").await.is_ok_and(|version| at_least(&version.api, (1, 44)))
    }

    pub async fn containers(&self) -> Result<Vec<Container>> {
        Ok(self.judged(self.listed().await?))
    }

    /// Like `containers`, but reuses the last listing while docker's events say nothing changed.
    pub(crate) async fn known_containers(&self) -> Result<Vec<Container>> {
        Ok(self.judged(self.known().await?))
    }

    /// Like `known_containers`, but up to a second old when docker's events can't be followed.
    pub(crate) async fn recent_containers(&self) -> Result<Vec<Container>> {
        Ok(self.judged(self.unchanged(RECENT).await?))
    }

    pub(crate) async fn known(&self) -> Result<Vec<Container>> {
        self.unchanged(Duration::ZERO).await
    }

    /// The container with this name, whatever state it's in.
    pub(crate) async fn named(&self, name: &str) -> Result<Option<Container>> {
        let mut known = self.known().await?.into_iter();
        Ok(known.find(|c| c.names.iter().any(|n| n.strip_prefix('/') == Some(name))))
    }

    pub(crate) async fn known_networks(&self) -> Result<Vec<Network>> {
        let asked = Instant::now();
        shared(&self.networks, |listing| self.still_true(listing, asked, Duration::ZERO), self.get("/networks")).await
    }

    fn still_true<T>(&self, listing: &Listing<T>, asked: Instant, unwatched: Duration) -> bool {
        let keep = if self.watching.load(Ordering::SeqCst) { WATCHED } else { unwatched };
        listing.began >= asked
            || listing.found.is_ok()
                && listing.began.elapsed() < keep
                && listing.began > *self.changed.lock().unwrap()
    }

    async fn unchanged(&self, unwatched: Duration) -> Result<Vec<Container>> {
        let asked = Instant::now();
        self.shared_listing(|listing| self.still_true(listing, asked, unwatched)).await
    }

    fn judged(&self, mut containers: Vec<Container>) -> Vec<Container> {
        self.probes.overlay(&mut containers);
        crate::services::together::fold(&mut containers);
        self.mark_leaving(&mut containers);
        containers
    }

    pub(crate) async fn listed(&self) -> Result<Vec<Container>> {
        let asked = Instant::now();
        self.shared_listing(|listing| listing.began >= asked).await
    }

    async fn shared_listing(&self, fresh: impl Fn(&Listing<Container>) -> bool) -> Result<Vec<Container>> {
        shared(&self.listing, fresh, self.get("/containers/json?all=1")).await
    }

    pub(crate) async fn images(&self) -> Result<Vec<Image>> {
        self.get("/images/json").await
    }

    /// Every network's address ranges.
    pub(crate) async fn networks(&self) -> Result<HashMap<String, Vec<Subnet>>> {
        let networks: Vec<Network> = self.get("/networks").await?;
        let ranges = |network: &Network| network.ranges().filter_map(|range| Subnet::parse(range.subnet.as_deref()?)).collect();
        Ok(networks.iter().map(|network| (network.name.clone(), ranges(network))).collect())
    }

    pub async fn stats(&self, id: &str) -> Result<serde_json::Value> {
        self.get(&format!("/containers/{id}/stats?stream=false"))
            .await
    }

    pub async fn inspect(&self, id: &str) -> Result<serde_json::Value> {
        self.get(&format!("/containers/{id}/json")).await
    }
}

fn at_least(version: &str, wanted: (u32, u32)) -> bool {
    let parts = version.split_once('.').and_then(|(major, minor)| Some((major.parse().ok()?, minor.parse().ok()?)));
    parts.is_some_and(|have: (u32, u32)| have >= wanted)
}

pub(crate) async fn ask<T: DeserializeOwned>(
    socket: &Path,
    host: &str,
    path: &str,
    within: Duration,
) -> std::result::Result<T, String> {
    let failed = |e: &dyn std::fmt::Display| e.to_string();
    let request = async {
        let stream = UnixStream::connect(socket).await.map_err(|e| failed(&e))?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(|e| failed(&e))?;
        tokio::spawn(connection);
        let request = Request::get(path)
            .header("host", host)
            .body(Empty::<Bytes>::new())
            .map_err(|e| failed(&e))?;
        let response = sender.send_request(request).await.map_err(|e| failed(&e))?;
        let status = response.status();
        let body = Limited::new(response.into_body(), MAX_BODY)
            .collect()
            .await
            .map_err(|e| failed(&e))?
            .to_bytes();
        if !status.is_success() {
            return Err(format!("{path}: {status}"));
        }
        serde_json::from_slice(&body).map_err(|e| failed(&e))
    };
    timeout(within, request).await.map_err(|e| failed(&e))?
}

/// Lists once at a time: everyone who asked before a listing began gets its answer.
async fn shared<T: Clone>(
    last: &Last<T>,
    fresh: impl Fn(&Listing<T>) -> bool,
    list: impl Future<Output = Result<Vec<T>>>,
) -> Result<Vec<T>> {
    let mut last = last.lock().await;
    let listing = match last.take() {
        Some(listing) if fresh(&listing) => listing,
        _ => Listing {
            began: Instant::now(),
            found: list.await.map_err(|error| error.to_string()),
        },
    };
    let found = listing.found.clone().map_err(crate::failed::docker);
    *last = Some(listing);
    found
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    #[test]
    fn compares_api_versions_as_numbers() {
        assert!(at_least("1.44", (1, 44)) && at_least("1.100", (1, 44)) && at_least("2.0", (1, 44)));
        assert!(!at_least("1.41", (1, 44)) && !at_least("", (1, 44)));
    }

    #[tokio::test]
    async fn a_crowd_shares_listings_and_still_sees_changes() {
        let dir = std::env::temp_dir().join(format!("innos-listing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("docker.sock");
        let _ = std::fs::remove_file(&socket);
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let fake = axum::Router::new().fallback(async move || {
            let turn = count.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(50)).await;
            axum::Json(serde_json::json!([{
                "Id": format!("c{turn}"), "Names": ["/web"], "Image": "web", "State": "running", "Status": "Up",
            }]))
        });
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move { axum::serve(listener, fake).await });
        let docker = Docker::new(socket);
        let crowd = futures_util::future::join_all((0..500).map(|_| docker.containers())).await;
        assert!(crowd.iter().all(|found| found.is_ok()));
        assert!(asked.load(Ordering::SeqCst) <= 2);

        let latest = async || docker.recent_containers().await.unwrap()[0].id.clone();
        let before = latest().await;
        assert_eq!(latest().await, before);
        let leaving = docker.leave(vec![before.clone()]);
        assert_ne!(latest().await, before);
        drop(leaving);
        let shown = latest().await;
        assert_ne!(docker.containers().await.unwrap()[0].id, shown);

        let known = async || docker.known_containers().await.unwrap()[0].id.clone();
        assert_ne!(known().await, known().await, "reused a listing without following events");
        docker.watching.store(true, Ordering::SeqCst);
        let kept = known().await;
        assert_eq!(known().await, kept);
        docker.note_change();
        assert_ne!(known().await, kept);
        assert_eq!(docker.named("web").await.unwrap().unwrap().state, "running");
        assert!(docker.named("we").await.unwrap().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_networks_with_and_without_addresses() {
        let networks: Vec<Network> = serde_json::from_value(serde_json::json!([
            { "Name": "host", "IPAM": { "Driver": "default", "Options": null, "Config": null } },
            { "Name": "bare", "IPAM": { "Config": [] } },
            { "Name": "odd", "IPAM": { "Config": [{ "Subnet": "10.1.0.0/24" }] } },
            { "Name": "mesh", "IPAM": { "Config": [{ "Subnet": "172.18.0.0/16", "Gateway": "172.18.0.1" }] } },
        ]))
        .unwrap();
        let gateways: Vec<_> = networks.iter().map(Network::gateway).collect();
        assert_eq!(gateways, [None, None, None, Some("172.18.0.1")]);
    }
}
