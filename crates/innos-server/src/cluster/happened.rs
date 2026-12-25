use std::{collections::BTreeSet, time::Duration};

use super::{Cluster, Command};
use crate::{
    deploy::jobs::Status,
    events::{self, Note, Page},
};
use innos::error::{AppError, Result};

impl Cluster {
    pub async fn events(&self, after: Option<u64>, limit: usize) -> Result<Page> {
        let running = self.current().await?;
        events::page(&running.pool, after, limit).await.map_err(AppError::from)
    }

    pub async fn note(&self, note: Note) -> Result<()> {
        self.write(Command::Noted(note)).await
    }

    /// Returns once the cluster's state changes.
    pub async fn something_happened(&self) {
        let running = self.running.read().await.clone();
        if let Some(running) = running {
            let mut shared = running.shared.clone();
            shared.mark_unchanged();
            if shared.changed().await.is_ok() {
                return;
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    /// Returns once there's a run to start that isn't in `seen`.
    pub async fn new_run(&self, seen: &BTreeSet<String>) {
        let running = self.running.read().await.clone();
        if let Some(running) = running {
            let mut shared = running.shared.clone();
            let found = shared.wait_for(|shared| {
                let mut runs = shared.deploy.jobs.values().flat_map(|job| &job.runs);
                runs.any(|run| matches!(run.status, Status::Waiting | Status::Pending) && !seen.contains(&run.id))
            });
            if found.await.is_ok() {
                return;
            }
        }
        std::future::pending::<()>().await;
    }
}
