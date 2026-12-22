use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use openraft::{ChangeMembers, async_runtime::WatchReceiver};

use super::{Cluster, Command, Health, Running, write_error};
use innos::error::{AppError, Result};

const SETTLED: Duration = Duration::from_secs(30);
const CAUGHT_UP: u64 = 10;

impl Cluster {
    pub async fn primary(&self) -> Option<u64> {
        let running = self.running.read().await.clone()?;
        running.shared.borrow().primary
    }

    pub async fn set_primary(&self, server: Option<u64>) -> Result<()> {
        let running = self.current().await?;
        if let Some(id) = server {
            let membership = running
                .raft
                .metrics()
                .borrow_watched()
                .membership_config
                .clone();
            if membership.membership().get_node(&id).is_none() {
                return Err(AppError::Api(StatusCode::NOT_FOUND, "server_not_found"));
            }
            if running.shared.borrow().autoscale.temporary().contains(&id) {
                return Err(AppError::Api(StatusCode::CONFLICT, "server_temporary"));
            }
            if running.shared.borrow().witnesses.contains(&id) {
                return Err(AppError::Api(StatusCode::CONFLICT, "server_witness"));
            }
        }
        self.write(Command::SetPrimary(server)).await
    }

    pub async fn witnesses(&self) -> BTreeSet<u64> {
        let Some(running) = self.running.read().await.clone() else {
            return BTreeSet::new();
        };
        running.shared.borrow().witnesses.clone()
    }

    pub async fn set_witness(&self, id: u64, witness: bool) -> Result<()> {
        let running = self.current().await?;
        let membership = running
            .raft
            .metrics()
            .borrow_watched()
            .membership_config
            .clone();
        if membership.membership().get_node(&id).is_none() {
            return Err(AppError::Api(StatusCode::NOT_FOUND, "server_not_found"));
        }
        if witness {
            let shared = running.shared.borrow().clone();
            if shared.autoscale.temporary().contains(&id) {
                return Err(AppError::Api(StatusCode::CONFLICT, "server_temporary"));
            }
            if shared.primary == Some(id) {
                return Err(AppError::Api(StatusCode::CONFLICT, "server_primary"));
            }
            if shared.traffic.entries.contains_key(&id) {
                return Err(AppError::Api(StatusCode::CONFLICT, "server_entry"));
            }
        }
        self.write(Command::SetWitness { node: id, witness }).await
    }

    pub(super) async fn refuse_if_primary_online(&self, id: u64) -> Result<()> {
        if self.primary().await != Some(id) {
            return Ok(());
        }
        let health = self.health().await.unwrap_or_default();
        if health.get(&id) == Some(&Health::Up) {
            return Err(AppError::Api(StatusCode::CONFLICT, "primary_online"));
        }
        Ok(())
    }

    pub(super) async fn steer_toward_primary(&self, running: &Running) -> Result<bool> {
        let me = running.identity.node;
        let metrics = running.raft.metrics().borrow_watched().clone();
        let membership = metrics.membership_config.membership().clone();
        let health = self.health().await?;
        let last = metrics.last_log_index.unwrap_or_default();
        let caught_up = |id: u64| {
            metrics
                .replication
                .as_ref()
                .and_then(|replication| replication.get(&id))
                .and_then(|matched| matched.as_ref())
                .is_some_and(|matched| matched.index() + CAUGHT_UP >= last)
        };
        let (preferred, witnesses) = {
            let shared = running.shared.borrow();
            (shared.primary, shared.witnesses.clone())
        };
        let Some(primary) = preferred.or_else(|| {
            witnesses.contains(&me).then(|| {
                membership
                    .voter_ids()
                    .filter(|id| *id != me && !witnesses.contains(id))
                    .find(|id| health.get(id) == Some(&Health::Up) && caught_up(*id))
            })?
        }) else {
            *self.primary_ready.lock().unwrap() = None;
            return Ok(false);
        };
        let ready = primary != me && health.get(&primary) == Some(&Health::Up) && caught_up(primary);
        if !ready {
            *self.primary_ready.lock().unwrap() = None;
            return Ok(false);
        }
        let voters: BTreeSet<u64> = membership.voter_ids().collect();
        if !voters.contains(&primary) {
            let mut wanted = voters.clone();
            if voters.len() >= super::voter_target(membership.nodes().count()) {
                let stepping_down = voters
                    .iter()
                    .copied()
                    .filter(|id| *id != me && !witnesses.contains(id))
                    .max()
                    .unwrap_or(me);
                wanted.remove(&stepping_down);
            }
            wanted.insert(primary);
            running
                .raft
                .change_membership(ChangeMembers::ReplaceAllVoters(wanted), true)
                .await
                .map_err(write_error)?;
            return Ok(true);
        }
        let since = *self
            .primary_ready
            .lock()
            .unwrap()
            .get_or_insert_with(Instant::now);
        if since.elapsed() < SETTLED {
            return Ok(false);
        }
        *self.primary_ready.lock().unwrap() = None;
        tracing::info!(primary, "handing leadership to {}", if preferred.is_some() { "the primary server" } else { "a server that isn't a witness" });
        running
            .raft
            .trigger()
            .transfer_leader(primary)
            .await
            .map_err(AppError::internal)?;
        Ok(true)
    }
}
