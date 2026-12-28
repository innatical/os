use std::{collections::BTreeMap, time::Duration};

use crate::cluster::{EntryRole, TrafficChange};
use crate::node::Node;
use crate::offsite::{self, seal};
use crate::store::BackupTarget;
use innos::{config::BackupSetup, error::Result};

const EVERY: Duration = Duration::from_secs(10);
const TAILSCALE_DONE: &str = "tailscale-provisioned";
const BACKUPS_DONE: &str = "backups-provisioned";
const WEBHOOK_DONE: &str = "alert-webhook-provisioned";
const SECRETS_DONE: &str = "secrets-provisioned";

pub struct Provision {
    pub tailscale_auth_key: Option<String>,
    pub entry: bool,
    pub backups: Option<BackupSetup>,
    pub alert_webhook: Option<String>,
    pub secrets: BTreeMap<String, String>,
    pub clustered: bool,
}

pub async fn keep_provisioned(server: Node, mut wanted: Provision) {
    loop {
        if let Err(error) = step(&server, &mut wanted).await {
            tracing::warn!(%error, "applying the server's config");
        }
        if let Err(error) = connect_backups(&server, &mut wanted).await {
            tracing::warn!(%error, "connecting the backup bucket from the config");
        }
        if let Err(error) = set_alert_webhook(&server, &mut wanted).await {
            tracing::warn!(%error, "setting the alert webhook from the config");
        }
        if let Err(error) = save_secrets(&server, &mut wanted).await {
            tracing::warn!(%error, "saving the secrets from the config");
        }
        if wanted.tailscale_auth_key.is_none()
            && !wanted.entry
            && wanted.backups.is_none()
            && wanted.alert_webhook.is_none()
            && wanted.secrets.is_empty()
        {
            return;
        }
        tokio::time::sleep(EVERY).await;
    }
}

async fn connect_backups(server: &Node, wanted: &mut Provision) -> Result<()> {
    let Some(setup) = &wanted.backups else {
        return Ok(());
    };
    let done = server.data_dir.join(BACKUPS_DONE);
    if !done.exists() {
        if wanted.clustered && !server.cluster.in_cluster() {
            return Ok(());
        }
        if server.services.backup_target().await?.is_none() {
            let master = match &setup.key {
                Some(key) => seal::parse_recovery(key).map_err(crate::failed::compose)?,
                None => match server.vaults.server_secret(offsite::BACKUP_KEY).await? {
                    Some(key) => seal::parse_recovery(&key).map_err(crate::failed::compose)?,
                    None => seal::random_master(),
                },
            };
            let target = BackupTarget {
                endpoint: setup.endpoint.trim().trim_end_matches('/').to_owned(),
                region: setup.region.trim().to_owned(),
                bucket: setup.bucket.trim().to_owned(),
                prefix: offsite::prefix(&setup.prefix),
                path_style: setup.path_style,
            };
            offsite::save(
                server,
                &target,
                setup.access_key.trim(),
                setup.secret_key.trim(),
                &master,
            )
            .await?;
        }
        std::fs::write(&done, "")?;
    }
    wanted.backups = None;
    Ok(())
}

async fn set_alert_webhook(server: &Node, wanted: &mut Provision) -> Result<()> {
    let Some(url) = &wanted.alert_webhook else {
        return Ok(());
    };
    let done = server.data_dir.join(WEBHOOK_DONE);
    if !done.exists() {
        if wanted.clustered && !server.cluster.in_cluster() {
            return Ok(());
        }
        let alerts = &server.services.alerts;
        if alerts.webhook().await?.is_none() {
            alerts.set_webhook(Some(url.trim())).await?;
        }
        std::fs::write(&done, "")?;
    }
    wanted.alert_webhook = None;
    Ok(())
}

async fn save_secrets(server: &Node, wanted: &mut Provision) -> Result<()> {
    if wanted.secrets.is_empty() {
        return Ok(());
    }
    let done = server.data_dir.join(SECRETS_DONE);
    if !done.exists() {
        if wanted.clustered && !server.cluster.in_cluster() {
            return Ok(());
        }
        for (name, value) in &wanted.secrets {
            if server.vaults.server_secret(name).await?.is_none() {
                offsite::set_secret(server, name, value.trim()).await?;
            }
        }
        std::fs::write(&done, "")?;
    }
    wanted.secrets.clear();
    Ok(())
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
