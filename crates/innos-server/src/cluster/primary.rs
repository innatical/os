use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use openraft::{ChangeMembers, async_runtime::WatchReceiver};

use super::{Cluster, Command, Health, Running, write_error};
use crate::deploy::disks::Disk;
use innos::error::{AppError, Result};

const SETTLED: Duration = Duration::from_secs(30);
const FOLLOW_WRITER: Duration = Duration::from_secs(5);
const CAUGHT_UP: u64 = 10;
const OUTAGE_HOLD: Duration = Duration::from_secs(120);
const DISKS_HOLD: Duration = Duration::from_secs(10 * 60);

/// A new leader starts over with waiting for the lost server, so disks that are about to move would wait twice.
fn disks_move<'a>(mut disks: impl Iterator<Item = &'a Disk>, up: impl Fn(u64) -> bool) -> bool {
    disks.any(|disk| disk.server.is_some_and(|on| !disk.attached || !up(on)))
}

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
        let (preferred, witnesses, writers, emptied, hold) = {
            let shared = running.shared.borrow();
            let hold = match disks_move(shared.deploy.disks.values(), |id| health.get(&id) == Some(&Health::Up)) {
                true => DISKS_HOLD,
                false => OUTAGE_HOLD,
            };
            let writers: Vec<u64> = shared.deploy.writers.values().map(|w| w.server).collect();
            let emptied: BTreeSet<u64> =
                shared.about.iter().filter(|(_, facts)| facts.empty).map(|(id, _)| *id).collect();
            let preferred = shared.primary.filter(|id| !emptied.contains(id));
            (preferred, shared.witnesses.clone(), writers, emptied, hold)
        };
        let writes = |id: u64| writers.iter().filter(|w| **w == id).count();
        let Some(primary) = preferred.or_else(|| {
            let best = membership
                .voter_ids()
                .filter(|id| *id != me && !witnesses.contains(id) && !emptied.contains(id))
                .filter(|id| health.get(id) == Some(&Health::Up) && caught_up(*id))
                .filter(|id| self.reads_deploy(*id) != Some(false))
                .max_by_key(|id| (writes(*id), std::cmp::Reverse(*id)))?;
            (witnesses.contains(&me) || writes(best) > writes(me)).then_some(best)
        }) else {
            *self.primary_ready.lock().unwrap() = None;
            return Ok(false);
        };
        let outage = {
            let mut since = self.outage_since.lock().unwrap();
            if membership
                .voter_ids()
                .any(|id| health.get(&id) != Some(&Health::Up))
            {
                Some(*since.get_or_insert_with(Instant::now))
            } else {
                *since = None;
                None
            }
        };
        let ready = primary != me
            && health.get(&primary) == Some(&Health::Up)
            && caught_up(primary)
            && self.reads_deploy(primary) != Some(false)
            && outage.is_none_or(|at| at.elapsed() >= hold);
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
        let settle = match preferred.is_none() && writes(primary) > writes(me) {
            true => FOLLOW_WRITER,
            false => SETTLED,
        };
        if since.elapsed() < settle {
            return Ok(false);
        }
        *self.primary_ready.lock().unwrap() = None;
        let to = match preferred {
            Some(_) => "the primary server",
            None if writes(primary) > 0 => "the server that takes database writes",
            None => "a server that isn't a witness",
        };
        tracing::info!(primary, "handing leadership to {to}");
        running
            .raft
            .trigger()
            .transfer_leader(primary)
            .await
            .map_err(AppError::internal)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leadership_stays_while_a_disk_is_about_to_move() {
        let on = |server, attached| Disk { server, attached, ..Disk::default() };
        let moves = |disk: Disk| disks_move([&disk].into_iter(), |id| id == 1);
        assert!(moves(on(Some(2), true)), "its server is offline");
        assert!(moves(on(Some(1), false)), "it's changing servers");
        assert!(!moves(on(Some(1), true)) && !moves(on(None, false)));
    }
}
