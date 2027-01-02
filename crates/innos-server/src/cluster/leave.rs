use std::{
    collections::BTreeMap,
    net::{SocketAddr, UdpSocket},
    time::Duration,
};

use tokio::net::lookup_host;

use axum::http::StatusCode;
use openraft::{ChangeMembers, async_runtime::WatchReceiver};
use serde::{Deserialize, Serialize};

use super::{Cluster, Health, Member, cloud, host_name, net::Link, write_error};
use crate::store::Hosting as _;
use innos::{
    error::{AppError, Result},
    store::Mode,
};

pub(super) const REMOVED_AFTER: Duration = if cfg!(test) {
    Duration::from_secs(3)
} else {
    Duration::from_secs(60)
};
const HANDOVER: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
pub(super) struct Refusal {
    pub error: String,
    #[serde(default)]
    pub epoch: String,
    #[serde(default)]
    pub quorum: Option<bool>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct NewDetails {
    pub id: u64,
    pub address: String,
    #[serde(default)]
    pub name: Option<String>,
}

impl Cluster {
    pub async fn leave(&self) -> Result<()> {
        let running = self.current().await?;
        let me = running.identity.node;
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        let alone = membership.membership().nodes().all(|(id, _)| *id == me);
        if !alone && running.shared.borrow().primary == Some(me) {
            return Err(AppError::Api(StatusCode::CONFLICT, "primary_online"));
        }
        if !alone {
            if Self::is_leader(&running) {
                self.hand_over(&running).await?;
            }
            super::retry(|| async {
                let running = self.current().await?;
                if Self::is_leader(&running) {
                    return Err(AppError::Api(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "membership_changing",
                    ));
                }
                self.forward::<_, ()>(&running, "/forward/remove", &me)
                    .await
            })
            .await?;
        }
        drop(running);
        self.depart(alone).await
    }

    pub(super) async fn hand_over(&self, running: &super::Running) -> Result<()> {
        let me = running.identity.node;
        let metrics = running.raft.metrics().borrow_watched().clone();
        let membership = metrics.membership_config.membership().clone();
        let health = self.health().await.unwrap_or_default();
        let up = |id: &u64| *id != me && health.get(id) == Some(&Health::Up);
        let last_choice = |id: &u64| {
            let shared = running.shared.borrow();
            (shared.about.get(id).is_some_and(|facts| facts.empty), shared.witnesses.contains(id))
        };
        let next = match membership.voter_ids().filter(up).min_by_key(last_choice) {
            Some(voter) => voter,
            None => {
                let learner = membership
                    .non_write_voter_ids()
                    .find(up)
                    .ok_or(AppError::Api(StatusCode::CONFLICT, "no_one_to_hand_over"))?;
                running
                    .raft
                    .change_membership(
                        ChangeMembers::AddVoterIds([learner].into_iter().collect()),
                        true,
                    )
                    .await
                    .map_err(write_error)?;
                learner
            }
        };
        self.hand_to(running, next).await
    }

    pub async fn hand_to_a_reader(&self) -> Result<bool> {
        let running = self.current().await?;
        if !Self::is_leader(&running) {
            return Ok(false);
        }
        let voters: Vec<u64> = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .voter_ids()
            .collect();
        let me = running.identity.node;
        let health = self.health().await.unwrap_or_default();
        let Some(next) = voters.into_iter().find(|id| {
            *id != me && health.get(id) == Some(&Health::Up) && self.reads_deploy(*id) == Some(true)
        }) else {
            return Ok(false);
        };
        tracing::info!(next, "handing leadership to a server that can read the deploy file");
        self.hand_to(&running, next).await?;
        Ok(true)
    }

    async fn hand_to(&self, running: &super::Running, next: u64) -> Result<()> {
        let me = running.identity.node;
        running
            .raft
            .trigger()
            .transfer_leader(next)
            .await
            .map_err(AppError::internal)?;
        let mut metrics = running.raft.metrics();
        let handed = tokio::time::timeout(HANDOVER, async {
            while metrics.borrow_watched().current_leader == Some(me) {
                if metrics.changed().await.is_err() {
                    return;
                }
            }
        })
        .await;
        if handed.is_err() {
            return Err(AppError::Api(
                StatusCode::SERVICE_UNAVAILABLE,
                "membership_changing",
            ));
        }
        Ok(())
    }

    pub(super) async fn depart(&self, keep_cloud: bool) -> Result<()> {
        let _busy = self.busy.lock().await;
        if let Some(running) = self.running.write().await.take() {
            running.halt().await;
        }
        self.set_aside(&[
            "identity.json",
            "cluster.db",
            "cluster.db-wal",
            "cluster.db-shm",
        ])?;
        self.heard.0.lock().unwrap().clear();
        self.found.0.lock().unwrap().clear();
        *self.standby.lock().unwrap() = super::peers::Standby::default();
        if !keep_cloud && let Some(store) = self.store.get() {
            cloud::forget(&self.data_dir, store).await?;
            if store.link().await?.is_some() {
                store.delete_link().await?;
            }
            if store.mode().await? == Mode::Cloud {
                store.set_mode(Mode::Setup).await?;
            }
        }
        tracing::warn!("this server left the cluster and now runs on its own");
        Ok(())
    }

    pub(super) fn set_aside(&self, names: &[&str]) -> Result<()> {
        let departed = self.dir.join("departed");
        let mut stamp = super::unix_now();
        let aside = loop {
            let aside = departed.join(stamp.to_string());
            if !aside.exists() {
                break aside;
            }
            stamp += 1;
        };
        for name in names {
            let from = self.dir.join(name);
            if !from.exists() {
                continue;
            }
            std::fs::create_dir_all(&aside)?;
            match std::fs::rename(from, aside.join(name)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            }
        }
        if aside.exists() {
            tracing::warn!(to = %aside.display(), "set aside this server's old cluster state");
        }
        Ok(())
    }

    pub(super) async fn refusal(&self) -> Refusal {
        let epoch = match self.running.read().await.as_ref() {
            Some(running) => running.shared.borrow().epoch.clone(),
            None => String::new(),
        };
        Refusal {
            error: "not_a_member".into(),
            epoch,
            quorum: Some(self.reaches_quorum().await),
        }
    }

    pub(super) async fn knows_members(&self) -> bool {
        let Some(running) = self.running.read().await.clone() else {
            return false;
        };
        let me = running.identity.node;
        running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .membership()
            .nodes()
            .any(|(id, _)| *id == me)
    }

    pub(super) async fn epoch(&self) -> Option<String> {
        let running = self.running.read().await.clone()?;
        Some(running.shared.borrow().epoch.clone())
    }

    pub(super) async fn keep_details(&self) -> Result<()> {
        let running = self.current().await?;
        let me = running.identity.node;
        let metrics = running.raft.metrics().borrow_watched().clone();
        let membership = metrics.membership_config.membership().clone();
        let Some(mine) = membership.get_node(&me).cloned() else {
            return Ok(());
        };
        let toward = metrics
            .current_leader
            .filter(|leader| *leader != me)
            .or_else(|| membership.nodes().map(|(id, _)| *id).find(|id| *id != me))
            .and_then(|id| membership.get_node(&id))
            .map(|member| member.address.clone());
        let address = match (&self.advertise, toward) {
            (_, None) => mine.address.clone(),
            (Some(address), _) => address.clone(),
            (None, Some(toward)) => match route_to(&toward).await {
                Some(ip) => SocketAddr::new(ip, self.listen.port()).to_string(),
                None => mine.address.clone(),
            },
        };
        let name = host_name();
        if address == mine.address && name == mine.name {
            return Ok(());
        }
        tracing::info!(
            from = mine.address,
            to = address,
            was = mine.name,
            name,
            "this server's address or name changed"
        );
        let update = NewDetails { id: me, address, name: Some(name) };
        if Self::is_leader(&running) {
            return self.set_details(&mine.fingerprint, update).await;
        }
        if metrics.current_leader.is_some()
            && self
                .forward::<_, ()>(&running, "/forward/address", &update)
                .await
                .is_ok()
        {
            return Ok(());
        }
        for (id, member) in membership.nodes().filter(|(id, _)| **id != me) {
            let mut link = Link::new(
                &member.address,
                &super::identity::node_name(*id),
                running.tls.clone(),
            );
            let sent: std::result::Result<(), _> = link
                .call("/forward/address", &update, Duration::from_secs(5))
                .await;
            if sent.is_ok() {
                return Ok(());
            }
        }
        Err(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader"))
    }

    pub(super) async fn set_details(&self, peer: &str, update: NewDetails) -> Result<()> {
        let running = self.current().await?;
        if !Self::is_leader(&running) {
            return Err(AppError::Api(StatusCode::SERVICE_UNAVAILABLE, "no_leader"));
        }
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        let member = membership
            .membership()
            .get_node(&update.id)
            .cloned()
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "server_not_found"))?;
        if member.fingerprint != peer || update.address.len() > 255 {
            return Err(AppError::Api(StatusCode::FORBIDDEN, "not_a_member"));
        }
        let name = update.name.unwrap_or_else(|| member.name.clone());
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
        }
        let changed = Member {
            name,
            address: update.address,
            ..member
        };
        running
            .raft
            .change_membership(
                ChangeMembers::SetNodes(BTreeMap::from([(update.id, changed)])),
                true,
            )
            .await
            .map_err(write_error)?;
        Ok(())
    }
}

async fn route_to(address: &str) -> Option<std::net::IpAddr> {
    let target = lookup_host(address).await.ok()?.next()?;
    let unspecified: SocketAddr = if target.is_ipv4() {
        ([0, 0, 0, 0], 0).into()
    } else {
        (std::net::Ipv6Addr::UNSPECIFIED, 0).into()
    };
    let socket = UdpSocket::bind(unspecified).ok()?;
    socket.connect(target).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn a_renamed_server_tells_the_cluster_its_new_name() {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::path::PathBuf::from("/tmp").join(format!("innos-rename-{}", &id[..12]));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("edition"), "pro").unwrap();
        let store = crate::store::open(&dir.join("innos.db")).await.unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let address = format!("127.0.0.1:{port}");
        let cluster = Cluster::new(&dir, address.parse().unwrap(), Some(address.clone()));
        cluster.replicate(&store, None);
        cluster.create("Docky").await.unwrap();

        let me = cluster.me().await.unwrap();
        let running = cluster.current().await.unwrap();
        // One of these also calls keep_details, which would undo the names below.
        for task in &running.tasks {
            task.abort();
            while !task.is_finished() {
                tokio::task::yield_now().await;
            }
        }
        let fingerprint = running.identity.own_fingerprint().unwrap();
        let named = async || cluster.view().await.unwrap().unwrap().servers[0].name.clone();
        let update = |name: Option<&str>| NewDetails {
            id: me,
            address: address.clone(),
            name: name.map(str::to_owned),
        };
        cluster.set_details(&fingerprint, update(Some("before"))).await.unwrap();
        assert_eq!(named().await, "before");
        cluster.set_details(&fingerprint, update(None)).await.unwrap();
        assert_eq!(named().await, "before", "older servers don't send a name");
        assert!(cluster.set_details(&fingerprint, update(Some(""))).await.is_err());
        assert!(cluster.set_details("someone else", update(Some("after"))).await.is_err());

        cluster.keep_details().await.unwrap();
        assert_eq!(named().await, host_name());
        cluster.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
