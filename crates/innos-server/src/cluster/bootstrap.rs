use std::{fs, sync::Arc, time::Duration};

use innos::{edition::Edition, error::AppError};

use super::{Cluster, Joining, identity::MIN_BOOTSTRAP_SECRET};

const DONE_FILE: &str = "bootstrapped";
const RETRY: Duration = Duration::from_secs(10);

impl Cluster {
    pub fn bootstrap(self: &Arc<Self>, name: String, secret: String, join: Option<String>) {
        let done = self.data_dir.join(DONE_FILE);
        if done.exists() {
            return;
        }
        if secret.len() < MIN_BOOTSTRAP_SECRET {
            tracing::warn!("the cluster secret in the config is shorter than {MIN_BOOTSTRAP_SECRET} characters, so it's ignored");
            return;
        }
        let cluster = self.clone();
        tokio::spawn(async move {
            loop {
                let result = match cluster.set_edition(Edition::Pro).await {
                    Ok(()) => match &join {
                        Some(address) => {
                            cluster
                                .join_by(Joining::Secret {
                                    address,
                                    secret: &secret,
                                })
                                .await
                        }
                        None => cluster.create_with(&name, Some(&secret)).await,
                    },
                    Err(error) => Err(error),
                };
                match result {
                    Ok(()) | Err(AppError::Api(_, "already_in_cluster" | "in_cluster")) => {
                        if let Err(error) = fs::write(&done, "") {
                            tracing::warn!(%error, "noting that the cluster is set up");
                        }
                        return;
                    }
                    Err(error) => tracing::warn!(%error, "setting up the cluster from the config"),
                }
                tokio::time::sleep(RETRY).await;
            }
        });
    }
}
