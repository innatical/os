use std::collections::{BTreeMap, BTreeSet};

use innos::{
    error::Result,
    vault::{Named, SERVER, Vaults},
};
use serde::Serialize;

const SERVICE: &str = "service";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Service,
    Server,
}

pub trait ServiceVaults {
    fn service_secrets(&self, service: &str) -> impl Future<Output = Result<Option<Vec<Named>>>> + Send;
    fn service_vaults(&self) -> impl Future<Output = Result<Vec<String>>> + Send;
    fn set_service_secret(&self, service: &str, name: &str, value: &str) -> impl Future<Output = Result<()>> + Send;
    fn delete_service_secret(&self, service: &str, name: &str) -> impl Future<Output = Result<bool>> + Send;
    fn forget_service(&self, service: &str) -> impl Future<Output = Result<()>> + Send;
    fn resolve_for(
        &self,
        service: &str,
        names: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, (String, Place)>>> + Send;
    fn mark_node(&self, node: &str) -> impl Future<Output = Result<()>> + Send;
    fn forget_departed(&self, members: &BTreeSet<String>) -> impl Future<Output = Result<()>> + Send;
}

impl ServiceVaults for Vaults {
    async fn service_secrets(&self, service: &str) -> Result<Option<Vec<Named>>> {
        self.names_in(SERVICE, service).await
    }

    async fn service_vaults(&self) -> Result<Vec<String>> {
        self.owners(SERVICE).await
    }

    async fn set_service_secret(&self, service: &str, name: &str, value: &str) -> Result<()> {
        self.set_secret_in(SERVICE, service, name, value).await
    }

    async fn delete_service_secret(&self, service: &str, name: &str) -> Result<bool> {
        self.delete_secret_in(SERVICE, service, name).await
    }

    async fn forget_service(&self, service: &str) -> Result<()> {
        self.forget_owner(SERVICE, service).await
    }

    async fn resolve_for(&self, service: &str, names: &[String]) -> Result<BTreeMap<String, (String, Place)>> {
        let found = self.resolve(&[(SERVICE, service), (SERVER, "")], names).await?;
        Ok(found
            .into_iter()
            .map(|(name, (value, from))| {
                let place = if from == 0 { Place::Service } else { Place::Server };
                (name, (value, place))
            })
            .collect())
    }

    async fn mark_node(&self, node: &str) -> Result<()> {
        let holder = self.keys()?.public.id();
        let marked =
            sqlx::query("UPDATE vault_holders SET node = $2 WHERE id = $1 AND node IS NOT $2")
                .bind(&holder)
                .bind(node)
                .execute(self.pool())
                .await?;
        if marked.rows_affected() > 0 {
            self.store().touched("vault_holders", "id", holder.as_str());
        }
        Ok(())
    }

    async fn forget_departed(&self, members: &BTreeSet<String>) -> Result<()> {
        let marked: Vec<(String, String)> =
            sqlx::query_as("SELECT id, node FROM vault_holders WHERE node IS NOT NULL")
                .fetch_all(self.pool())
                .await?;
        let gone: Vec<String> = marked
            .into_iter()
            .filter(|(_, node)| !members.contains(node))
            .map(|(holder, _)| holder)
            .collect();
        if gone.is_empty() {
            return Ok(());
        }
        for holder in &gone {
            sqlx::query("DELETE FROM vault_keys WHERE holder_id = $1")
                .bind(holder)
                .execute(self.pool())
                .await?;
            sqlx::query("DELETE FROM vault_holders WHERE id = $1")
                .bind(holder)
                .execute(self.pool())
                .await?;
            self.store()
                .touched("vault_keys", "holder_id", holder.as_str());
            self.store().touched("vault_holders", "id", holder.as_str());
        }
        tracing::info!(
            servers = gone.len(),
            "a server left; changing every vault's key"
        );
        self.rotate_open().await;
        Ok(())
    }
}
