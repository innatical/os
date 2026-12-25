use std::collections::{BTreeMap, BTreeSet};

use innos::{
    error::Result,
    vault::{Named, SERVER, Vaults},
};
use serde::Serialize;

const SERVICE: &str = "service";
const PROJECT: &str = "project";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Service,
    Inherited,
    Project,
    Server,
    Vault,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lookup<'a> {
    pub service: &'a str,
    pub from: Option<&'a str>,
    pub project: Option<&'a str>,
    /// The vault for all previews of a project, which they get instead of the one everybody shares.
    pub preview: Option<&'a str>,
}

impl Lookup<'_> {
    pub fn owner(&self, place: Place) -> Option<&str> {
        match place {
            Place::Service => Some(self.service),
            Place::Inherited => self.from,
            Place::Project => self.project,
            Place::Server | Place::Vault => None,
        }
    }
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
    fn resolve_in(
        &self,
        lookup: &Lookup<'_>,
        names: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, (String, Place)>>> + Send;
    fn project_secrets(&self, project: &str) -> impl Future<Output = Result<Option<Vec<Named>>>> + Send;
    fn project_vaults(&self) -> impl Future<Output = Result<Vec<String>>> + Send;
    fn set_project_secret(&self, project: &str, name: &str, value: &str) -> impl Future<Output = Result<()>> + Send;
    fn delete_project_secret(&self, project: &str, name: &str) -> impl Future<Output = Result<bool>> + Send;
    fn forget_project(&self, project: &str) -> impl Future<Output = Result<()>> + Send;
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

    async fn resolve_in(&self, lookup: &Lookup<'_>, names: &[String]) -> Result<BTreeMap<String, (String, Place)>> {
        let chain: Vec<(&str, &str, Place)> = [
            Some((SERVICE, lookup.service, Place::Service)),
            lookup.from.map(|from| (SERVICE, from, Place::Inherited)),
            lookup.project.map(|project| (PROJECT, project, Place::Project)),
            Some(match lookup.preview {
                Some(vault) => (PROJECT, vault, Place::Project),
                None => (SERVER, "", Place::Server),
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        let owners: Vec<(&str, &str)> = chain.iter().map(|(kind, owner, _)| (*kind, *owner)).collect();
        let (qualified, plain): (Vec<String>, Vec<String>) =
            names.iter().cloned().partition(|name| name.contains('/'));
        let mut found: BTreeMap<String, (String, Place)> = self
            .resolve(&owners, &plain)
            .await?
            .into_iter()
            .map(|(name, (value, from))| (name, (value, chain[from].2)))
            .collect();
        for reference in qualified {
            if let Some((vault, name)) = reference.split_once('/')
                && let Some(value) = self.deploy_secret(vault, name).await?
            {
                found.insert(reference.clone(), (value, Place::Vault));
            }
        }
        Ok(found)
    }

    async fn project_secrets(&self, project: &str) -> Result<Option<Vec<Named>>> {
        self.names_in(PROJECT, project).await
    }

    async fn project_vaults(&self) -> Result<Vec<String>> {
        self.owners(PROJECT).await
    }

    async fn set_project_secret(&self, project: &str, name: &str, value: &str) -> Result<()> {
        self.set_secret_in(PROJECT, project, name, value).await
    }

    async fn delete_project_secret(&self, project: &str, name: &str) -> Result<bool> {
        self.delete_secret_in(PROJECT, project, name).await
    }

    async fn forget_project(&self, project: &str) -> Result<()> {
        self.forget_owner(PROJECT, project).await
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
