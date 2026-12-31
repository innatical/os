use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::IpAddr,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use futures_util::future::join_all;
use openraft::async_runtime::WatchReceiver;
use serde::{Deserialize, Serialize};
use tokio::time::{interval, timeout};

use axum::http::StatusCode;

use super::{
    Cluster, about::Traits, identity,
    leave::{REMOVED_AFTER, Refusal},
    net::{CallError, Link},
};
use crate::deploy::{
    disks::{self, Machine},
    providers::{self, Hardware},
    room::Room,
};
use crate::space::{self, Space};
use innos::error::Result;

const EVERY: Duration = Duration::from_secs(1);
const PATIENCE: Duration = Duration::from_millis(1500);
pub(crate) const ALIVE: Duration = Duration::from_secs(4);
const DOWN: Duration = Duration::from_secs(2);
pub(super) const STANDBY_AFTER: Duration = Duration::from_secs(5);
const RECHECK: Duration = Duration::from_secs(15);
const RECENT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hello {
    pub node: u64,
    pub leader: Option<u64>,
    pub holding: bool,
    #[serde(default)]
    pub seals: bool,
    #[serde(default)]
    pub login_rules: bool,
    #[serde(default)]
    pub leases: bool,
    #[serde(default)]
    pub knows: Vec<String>,
    #[serde(default)]
    pub reads: Option<bool>,
    #[serde(default)]
    pub room: Option<Room>,
    #[serde(default)]
    pub machine: Option<Machine>,
    #[serde(default)]
    pub public: BTreeSet<IpAddr>,
    #[serde(default)]
    pub addresses: BTreeSet<IpAddr>,
    #[serde(default)]
    pub hardware: Hardware,
    #[serde(default)]
    pub about: Option<Traits>,
    #[serde(default)]
    pub disk: Option<Space>,
}

#[derive(Default)]
pub(super) struct Peer {
    hello: Option<(Hello, Instant)>,
    failing: Option<Instant>,
}

#[cfg(test)]
impl Peer {
    pub(super) fn hello_mut(&mut self) -> Option<&mut Hello> {
        self.hello.as_mut().map(|(hello, _)| hello)
    }
}

#[derive(Default)]
pub(super) struct Heard(pub(super) std::sync::Mutex<HashMap<u64, Peer>>);

#[derive(Default)]
pub(super) struct Standby {
    pub leaderless: Option<Instant>,
    pub checked: Option<(Instant, bool)>,
}

impl Cluster {
    pub(super) async fn hello(&self) -> Result<Hello> {
        let running = self.current().await?;
        let leader = running.raft.metrics().borrow_watched().current_leader;
        let reads = self.read_deploy(&running.shared.borrow().deploy).is_current();
        Ok(Hello {
            node: running.identity.node,
            leader,
            holding: *self.gate.borrow(),
            seals: true,
            login_rules: true,
            leases: true,
            knows: crate::deploy::reading::known(),
            reads: Some(reads),
            room: Some(Room::here()),
            machine: disks::machine(),
            public: crate::dns::here(),
            addresses: crate::container_ports::addresses(),
            hardware: providers::hardware(),
            about: Some(super::about::here()),
            disk: space::here(),
        })
    }

    pub(super) fn disks(&self, me: u64) -> BTreeMap<u64, Space> {
        let heard = self.heard.0.lock().unwrap();
        let said = heard.iter().filter_map(|(id, peer)| Some((*id, peer.hello.as_ref()?.0.disk?)));
        said.chain(space::here().map(|space| (me, space))).collect()
    }

    pub async fn identities(&self) -> BTreeMap<u64, Hardware> {
        let mut found: BTreeMap<u64, Hardware> = {
            let heard = self.heard.0.lock().unwrap();
            let known = heard.iter().filter_map(|(id, peer)| Some((*id, peer.hello.as_ref()?.0.hardware.clone())));
            known.collect()
        };
        if let Some(me) = self.me().await {
            found.insert(me, providers::hardware());
        }
        found
    }

    /// Everywhere the other servers can be reached, even while they don't answer.
    pub async fn other_addresses(&self) -> BTreeSet<IpAddr> {
        let Some(running) = self.running.read().await.clone() else {
            return BTreeSet::new();
        };
        let me = running.identity.node;
        let members: Vec<String> = {
            let membership = running.raft.metrics().borrow_watched().membership_config.clone();
            let nodes = membership.membership().nodes();
            nodes.filter(|(id, _)| **id != me).map(|(_, member)| member.address.clone()).collect()
        };
        let looked_up = members.iter().map(|address| timeout(PATIENCE, tokio::net::lookup_host(address)));
        let looked_up = join_all(looked_up).await;
        let mut found: BTreeSet<IpAddr> =
            looked_up.into_iter().flatten().flatten().flatten().map(|at| at.ip().to_canonical()).collect();
        let heard = self.heard.0.lock().unwrap();
        for (hello, _) in heard.iter().filter(|(id, _)| **id != me).filter_map(|(_, peer)| peer.hello.as_ref()) {
            found.extend(hello.addresses.iter().chain(&hello.public));
        }
        found.retain(|ip| !ip.is_loopback() && !ip.is_unspecified());
        found
    }

    pub async fn public_addresses(&self) -> BTreeMap<u64, BTreeSet<IpAddr>> {
        let mut found: BTreeMap<u64, BTreeSet<IpAddr>> = self
            .heard
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, peer)| {
                let (hello, at) = peer.hello.as_ref()?;
                (at.elapsed() < ALIVE).then(|| (*id, hello.public.clone()))
            })
            .collect();
        if let Some(me) = self.me().await {
            found.insert(me, crate::dns::here());
        }
        found
    }

    pub async fn hardware(&self) -> BTreeMap<u64, (Option<Room>, Option<Machine>)> {
        let mut found: BTreeMap<u64, _> = self
            .heard
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, peer)| {
                let hello = &peer.hello.as_ref()?.0;
                Some((*id, (hello.room, hello.machine.clone())))
            })
            .collect();
        if let Some(me) = self.me().await {
            found.insert(me, (Some(Room::here()), disks::machine()));
        }
        found
    }

    pub async fn lacking(&self, needs: &BTreeSet<&'static str>) -> Vec<String> {
        if needs.is_empty() {
            return Vec::new();
        }
        let Some(running) = self.running.read().await.clone() else {
            return Vec::new();
        };
        let me = running.identity.node;
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .clone();
        let heard = self.heard.0.lock().unwrap();
        membership
            .nodes()
            .filter(|(id, _)| **id != me)
            .filter(|(id, _)| {
                let hello = heard.get(id).and_then(|peer| peer.hello.as_ref());
                !hello.is_some_and(|(hello, _)| {
                    needs
                        .iter()
                        .all(|need| hello.knows.iter().any(|known| known == need))
                })
            })
            .map(|(_, member)| member.name.clone())
            .collect()
    }

    pub(super) fn reads_deploy(&self, node: u64) -> Option<bool> {
        let heard = self.heard.0.lock().unwrap();
        heard
            .get(&node)
            .and_then(|peer| peer.hello.as_ref())
            .filter(|(_, at)| at.elapsed() < ALIVE)
            .and_then(|(hello, _)| hello.reads)
    }

    pub(super) fn heard(&self) -> Vec<Hello> {
        let heard = self.heard.0.lock().unwrap();
        heard
            .values()
            .filter_map(|peer| peer.hello.as_ref())
            .filter(|(_, at)| at.elapsed() < ALIVE)
            .map(|(hello, _)| hello.clone())
            .collect()
    }

    pub(super) fn alive(&self, node: u64) -> bool {
        let heard = self.heard.0.lock().unwrap();
        heard
            .get(&node)
            .and_then(|peer| peer.hello.as_ref())
            .is_some_and(|(_, at)| at.elapsed() < ALIVE)
    }

    pub async fn applies_login_rules(&self, node: u64) -> bool {
        if self.me().await == Some(node) {
            return true;
        }
        let heard = self.heard.0.lock().unwrap();
        heard
            .get(&node)
            .and_then(|peer| peer.hello.as_ref())
            .is_some_and(|(hello, at)| at.elapsed() < ALIVE && hello.login_rules)
    }

    pub(super) fn all_seal(&self, members: &[u64]) -> Option<bool> {
        let heard = self.heard.0.lock().unwrap();
        let mut all = true;
        for id in members {
            match heard.get(id).and_then(|peer| peer.hello.as_ref()) {
                Some((hello, at)) if at.elapsed() < ALIVE => {
                    if !hello.seals {
                        return Some(false);
                    }
                }
                _ => all = false,
            }
        }
        all.then_some(true)
    }

    pub(super) async fn others_answer(&self, running: &super::Running) -> bool {
        let me = running.identity.node;
        let others: Vec<(u64, String)> = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .nodes()
            .filter(|(id, _)| **id != me)
            .map(|(id, member)| (*id, member.address.clone()))
            .collect();
        let recent = {
            let heard = self.heard.0.lock().unwrap();
            others.iter().any(|(id, _)| {
                heard
                    .get(id)
                    .and_then(|peer| peer.hello.as_ref())
                    .is_some_and(|(_, at)| at.elapsed() < RECENT)
            })
        };
        if recent {
            return true;
        }
        let asked = join_all(others.iter().map(|(id, address)| async move {
            let mut link = Link::new(address, &identity::node_name(*id), running.tls.clone());
            let reply = timeout(PATIENCE, link.call::<_, Hello>("/hello", &(), PATIENCE)).await;
            matches!(reply, Ok(Ok(hello)) if hello.node == *id)
        }))
        .await;
        asked.into_iter().any(|answered| answered)
    }

    pub fn unreachable(&self, node: u64) -> bool {
        self.down(node)
    }

    pub async fn reaches_quorum(&self) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return true;
        };
        let me = running.identity.node;
        let metrics = running.raft.metrics().borrow_watched().clone();
        let membership = metrics.membership_config.membership().clone();
        if membership.nodes().count() < 2 {
            return true;
        }
        let voters: Vec<u64> = membership.voter_ids().collect();
        let heard = voters
            .iter()
            .filter(|id| **id == me || self.alive(**id))
            .count();
        let leader = metrics
            .current_leader
            .is_some_and(|leader| leader == me || self.alive(leader));
        leader && heard * 2 > voters.len()
    }

    pub(super) fn down(&self, node: u64) -> bool {
        let heard = self.heard.0.lock().unwrap();
        heard
            .get(&node)
            .and_then(|peer| peer.failing)
            .is_some_and(|since| since.elapsed() >= DOWN)
    }

    pub fn watch_cloud(&self, remote: Arc<crate::remote::Remote>) {
        let _ = self.remote.set(remote);
    }

    pub(super) async fn standby_may_hold(&self, me: u64, holding: bool) -> bool {
        let heard = self.heard();
        if heard.iter().any(|peer| peer.leader == Some(peer.node)) {
            return false;
        }
        if heard.iter().any(|peer| peer.node < me) {
            return false;
        }
        if let Some((at, free)) = self.standby.lock().unwrap().checked
            && at.elapsed() < RECHECK
        {
            return free;
        }
        let free = self.nobody_else_holds(me, holding).await;
        self.standby.lock().unwrap().checked = Some((Instant::now(), free));
        free
    }

    async fn nobody_else_holds(&self, me: u64, holding: bool) -> bool {
        let Some(remote) = self.remote.get() else {
            return true;
        };
        match remote.holder().await {
            Some(node) if node != me => {
                if holding {
                    tracing::info!(
                        node,
                        "another server holds the Cloud address, so stepping back"
                    );
                }
                false
            }
            _ => true,
        }
    }
}

pub(super) async fn keep_listening(cluster: Weak<Cluster>) {
    let mut links: HashMap<u64, (String, Link)> = HashMap::new();
    let mut tick = interval(EVERY);
    let mut refused_since: Option<Instant> = None;
    let mut ticks: u64 = 0;
    loop {
        tick.tick().await;
        ticks += 1;
        let Some(cluster) = cluster.upgrade() else {
            return;
        };
        let Some(running) = cluster.running.read().await.clone() else {
            continue;
        };
        let me = running.identity.node;
        let members: Vec<(u64, String)> = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .nodes()
            .filter(|(id, _)| **id != me)
            .map(|(id, member)| (*id, member.address.clone()))
            .collect();
        drop(running);
        links.retain(|id, (address, _)| members.iter().any(|m| m.0 == *id && m.1 == *address));
        for (id, address) in &members {
            if !links.contains_key(id) {
                let tls = match cluster.running.read().await.as_ref() {
                    Some(running) => running.tls.clone(),
                    None => break,
                };
                let link = Link::new(address, &identity::node_name(*id), tls);
                links.insert(*id, (address.clone(), link));
            }
        }
        let asked = join_all(links.iter_mut().map(|(id, (_, link))| async move {
            let reply = timeout(PATIENCE, link.call::<_, Hello>("/hello", &(), PATIENCE)).await;
            (*id, reply.ok())
        }))
        .await;
        let epoch = cluster.epoch().await.unwrap_or_default();
        let (mut accepted, mut refused, mut overtaken) = (0, 0, false);
        {
            let mut heard = cluster.heard.0.lock().unwrap();
            heard.retain(|id, _| members.iter().any(|(member, _)| member == id));
            for (id, reply) in asked {
                let peer = heard.entry(id).or_default();
                match reply {
                    Some(Ok(hello)) if hello.node == id => {
                        accepted += 1;
                        cluster.leases.heard(id, hello.leases);
                        peer.hello = Some((hello, Instant::now()));
                        peer.failing = None;
                    }
                    Some(Err(CallError::Status(StatusCode::FORBIDDEN, body))) => {
                        if let Ok(refusal) = serde_json::from_slice::<Refusal>(&body)
                            && refusal.error == "not_a_member"
                        {
                            refused += 1;
                            overtaken |= refusal.epoch != epoch && refusal.quorum != Some(false);
                        }
                        peer.failing.get_or_insert_with(Instant::now);
                    }
                    _ => {
                        peer.failing.get_or_insert_with(Instant::now);
                    }
                }
            }
        }
        if removed(refused, accepted, members.len()) || overtaken {
            let since = *refused_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= REMOVED_AFTER {
                tracing::warn!(
                    "the cluster no longer counts this server as a member, so it's leaving"
                );
                if let Err(error) = cluster.depart(false).await {
                    tracing::warn!(%error, "leaving the cluster");
                }
                refused_since = None;
                links.clear();
            }
            continue;
        }
        refused_since = None;
        if ticks.is_multiple_of(10)
            && let Err(error) = cluster.keep_details().await
        {
            tracing::warn!(%error, "checking this server's address and name");
        }
    }
}

pub(super) fn removed(refused: usize, accepted: usize, peers: usize) -> bool {
    accepted == 0 && refused * 2 > peers
}
