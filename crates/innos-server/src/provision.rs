use std::time::Duration;

use crate::cluster::{EntryRole, TrafficChange};
use crate::node::Node;
use innos::error::Result;

const EVERY: Duration = Duration::from_secs(10);
const TAILSCALE_DONE: &str = "tailscale-provisioned";

pub struct Provision {
    pub tailscale_auth_key: Option<String>,
    pub entry: bool,
}

pub async fn keep_provisioned(server: Node, mut wanted: Provision) {
    loop {
        if let Err(error) = step(&server, &mut wanted).await {
            tracing::warn!(%error, "applying the server's config");
        }
        if wanted.tailscale_auth_key.is_none() && !wanted.entry {
            return;
        }
        tokio::time::sleep(EVERY).await;
    }
}

async fn step(server: &Node, wanted: &mut Provision) -> Result<()> {
    if let Some(key) = &wanted.tailscale_auth_key {
        let done = server.data_dir.join(TAILSCALE_DONE);
        if done.exists() || server.tailscale.view().connected() {
            std::fs::write(&done, "")?;
            wanted.tailscale_auth_key = None;
        } else {
            server.tailscale.connect(Some(key.clone())).await?;
        }
    }
    let (Some(me), Some(traffic)) = (
        server.cluster.me().await,
        server.cluster.traffic_state().await,
    ) else {
        return Ok(());
    };
    if wanted.entry {
        if !traffic.entries.contains_key(&me) {
            server
                .cluster
                .traffic_change(TrafficChange::Entry {
                    node: me,
                    entry: Some(EntryRole {
                        ports: false,
                        only: false,
                    }),
                })
                .await?;
        }
        wanted.entry = false;
    }
    Ok(())
}
