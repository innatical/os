use crate::store::Hosting as _;
use crate::vaults::ServiceVaults as _;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::Deref,
    sync::Arc,
};

use axum::extract::FromRef;
use innos::{
    api::{Asked, Boxed, Role, Server, Standing},
    auth::ADMIN,
    cloud::{GrantedKeys, VaultGrant, VaultWrap},
    error::Result,
    roles::{Caller, Reach},
    store::User,
    vault::{Link, NAMED, PERSON, Vaults, hybrid::Public},
};

use crate::{
    cluster::Cluster,
    docker::Docker,
    remote::{AccountKey, Remote},
    services::Services,
};

#[derive(Clone)]
pub struct Node(Arc<Hosted>);

pub struct Hosted {
    pub core: Arc<Server>,
    pub services: Arc<Services>,
    pub docker: Arc<Docker>,
    pub remote: Arc<Remote>,
    pub embeds: Arc<crate::embeds::Embeds>,
    pub cluster: Arc<Cluster>,
    pub sync: Arc<crate::sync::Syncer>,
    pub deployer: crate::deploy::run::Deployer,
    pub packages: Arc<crate::packages::Packages>,
    pub tailscale: Arc<crate::tailscale::Tailscale>,
    pub terminals: Arc<crate::terminal::Terminals>,
}

impl Node {
    pub fn new(hosted: Hosted) -> Self {
        Self(Arc::new(hosted))
    }
}

impl Deref for Node {
    type Target = Hosted;

    fn deref(&self) -> &Hosted {
        &self.0
    }
}

impl Deref for Hosted {
    type Target = Server;

    fn deref(&self) -> &Server {
        &self.core
    }
}

impl FromRef<Node> for Arc<Server> {
    fn from_ref(node: &Node) -> Self {
        node.core.clone()
    }
}

pub struct Hooks {
    pub docker: Arc<Docker>,
    pub remote: Arc<Remote>,
    pub cluster: Arc<Cluster>,
}

impl Role for Hooks {
    fn server(&self) -> bool {
        true
    }

    fn standing<'a>(&'a self, _: &'a Server, cloud: bool) -> Boxed<'a, Standing> {
        Box::pin(async move {
            Standing {
                cloud_url: cloud.then(|| self.remote.cloud_url()).flatten(),
                edition: self.cluster.edition(),
                cluster: self
                    .cluster
                    .summary()
                    .await
                    .and_then(|summary| serde_json::to_value(summary).ok()),
            }
        })
    }

    fn takes_roles(&self) -> Boxed<'_, Result<()>> {
        Box::pin(async {
            let behind = self
                .cluster
                .lacking(&[crate::deploy::reading::ROLES].into())
                .await;
            if behind.is_empty() {
                return Ok(());
            }
            Err(crate::failed::behind_on(
                "Not every server knows about roles yet.",
                &behind,
            ))
        })
    }

    fn reach<'a>(&'a self, server: &'a Server, user: &'a User) -> Boxed<'a, Result<Reach>> {
        Box::pin(crate::roles::reach(server.auth.store(), user))
    }

    fn token_caller<'a>(
        &'a self,
        server: &'a Server,
        token: &'a str,
    ) -> Boxed<'a, Result<Option<Caller>>> {
        Box::pin(async move {
            let store = server.auth.store();
            match crate::access::dev_token(store, token).await? {
                Some(token) => crate::roles::token_caller(store, token).await.map(Some),
                None => Ok(None),
            }
        })
    }

    fn person_removed<'a>(&'a self, server: &'a Server, name: &'a str) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let subject = name.trim().to_lowercase();
            crate::roles::set_grants(server.auth.store(), &subject, &[]).await
        })
    }

    fn audit(&self, asked: Asked) -> Boxed<'_, ()> {
        Box::pin(crate::audit::asked(self.remote.store(), asked))
    }

    fn linked(&self) -> Option<&dyn innos::api::Linked> {
        Some(self)
    }

    fn containers(&self) -> Boxed<'_, BTreeMap<String, String>> {
        Box::pin(async move {
            self.docker
                .containers()
                .await
                .unwrap_or_default()
                .into_iter()
                .filter_map(|c| {
                    let project = c.labels.get("com.docker.compose.project")?;
                    Some((
                        c.id,
                        project.strip_prefix("innos-").unwrap_or(project).to_owned(),
                    ))
                })
                .collect()
        })
    }
}

pub struct VaultLink {
    pub remote: Arc<Remote>,
    pub cluster: Arc<Cluster>,
}

enum Duty {
    Alone,
    Lead(BTreeSet<String>),
    Follow,
}

impl VaultLink {
    async fn duty(&self) -> Duty {
        match self.cluster.view().await {
            Ok(None) => Duty::Alone,
            Ok(Some(view)) if view.servers.iter().any(|s| s.me && s.leader) => {
                Duty::Lead(view.servers.into_iter().map(|s| s.id).collect())
            }
            _ => Duty::Follow,
        }
    }

    async fn tended(&self, vaults: &Vaults) -> Result<()> {
        if let Some(node) = self.cluster.me().await {
            vaults.mark_node(&node.to_string()).await?;
        }
        match self.duty().await {
            Duty::Alone => vaults.check_admins().await?,
            Duty::Lead(members) => {
                vaults.forget_departed(&members).await?;
                vaults.check_admins().await?;
            }
            Duty::Follow => {}
        }
        Ok(())
    }

    async fn synced(&self, vaults: &Vaults) -> Result<()> {
        let store = vaults.store();
        let Some(link) = store.link().await? else {
            return Ok(());
        };
        let admins: Vec<String> = std::iter::once(link.account_id.clone())
            .chain(
                store
                    .members()
                    .await?
                    .into_iter()
                    .filter(|member| member.role == ADMIN)
                    .filter_map(|member| member.account_id),
            )
            .collect();
        let mut wanted = Vec::new();
        for row in vaults.rows().await? {
            let Some(key) = vaults.opened(&row.id) else {
                continue;
            };
            let accounts = match row.kind.as_str() {
                PERSON => vec![row.owner.clone()],
                NAMED => match vaults.named(&row.owner).await? {
                    Some(named) => named.members.iter().cloned().collect(),
                    None => Vec::new(),
                },
                _ => admins.clone(),
            };
            for account in accounts {
                if !vaults.synced(&row.id, &account).await? {
                    wanted.push((row.id.clone(), account, key.clone()));
                }
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        let mut accounts: Vec<String> = wanted.iter().map(|(_, a, _)| a.clone()).collect();
        accounts.sort();
        accounts.dedup();
        let keys: HashMap<String, AccountKey> = self
            .remote
            .account_keys(&accounts)
            .await?
            .into_iter()
            .map(|key| (key.account_id.clone(), key))
            .collect();
        let mut wraps = Vec::new();
        let mut pins = Vec::new();
        for (vault, account, key) in wanted {
            let Some(account_key) = keys.get(&account) else {
                continue;
            };
            let Ok(public) = Public::new(account_key.xwing_public_key.clone()) else {
                continue;
            };
            let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, public.bytes());
            if !vaults.pinned(&account, hash.as_ref()).await? {
                tracing::warn!(
                    account,
                    "account encryption key changed; not syncing vault keys to it"
                );
                continue;
            }
            wraps.push(VaultWrap {
                vault_id: vault.clone(),
                account_id: account.clone(),
                key_set_id: account_key.key_set_id.clone(),
                sealed: key.seal_for(&public, &vault, &account)?,
            });
            pins.push((vault, account, hash.as_ref().to_vec()));
        }
        if wraps.is_empty() {
            return Ok(());
        }
        self.remote.put_vault_wraps(&wraps).await?;
        for (vault, account, hash) in pins {
            vaults.pin(&vault, &account, &hash).await?;
        }
        Ok(())
    }
}

impl Link for VaultLink {
    fn admins(&self) -> Boxed<'_, Result<BTreeSet<String>>> {
        Box::pin(async move {
            let store = self.remote.store();
            let mut ids = BTreeSet::new();
            if let Some(link) = store.link().await? {
                ids.insert(format!("account:{}", link.account_id));
            }
            for member in store.members().await? {
                if member.role == ADMIN {
                    ids.insert(format!("member:{}", member.email.to_lowercase()));
                }
            }
            Ok(ids)
        })
    }

    fn people(&self) -> Boxed<'_, Result<Option<Vec<(String, String)>>>> {
        Box::pin(async move {
            let store = self.remote.store();
            let Some(link) = store.link().await? else {
                return Ok(None);
            };
            let mut people = vec![(link.account_id, link.account_email)];
            for member in store.members().await? {
                if let Some(account) = member.account_id {
                    people.push((account, member.email));
                }
            }
            Ok(Some(people))
        })
    }

    fn account_key<'a>(&'a self, user: &'a str) -> Boxed<'a, Result<Option<AccountKey>>> {
        Box::pin(async move {
            if self.remote.store().link().await?.is_none() {
                return Ok(None);
            }
            Ok(self
                .remote
                .account_keys(&[user.to_owned()])
                .await?
                .into_iter()
                .find(|key| key.account_id == user))
        })
    }

    fn put_wrap<'a>(&'a self, _: &'a str, wrap: VaultWrap) -> Boxed<'a, Result<()>> {
        Box::pin(async move { self.remote.put_vault_wraps(&[wrap]).await })
    }

    fn start_request<'a>(
        &'a self,
        user: &'a str,
        holder: &'a Public,
        vault: &'a str,
    ) -> Boxed<'a, Result<VaultGrant>> {
        Box::pin(async move {
            self.remote
                .start_vault_request(user, holder, &[vault.to_owned()])
                .await
        })
    }

    fn request_status<'a>(
        &'a self,
        _: &'a str,
        id: &'a str,
    ) -> Boxed<'a, Result<Option<GrantedKeys>>> {
        Box::pin(self.remote.vault_request_status(id))
    }

    fn tend<'a>(&'a self, vaults: &'a Vaults) -> Boxed<'a, Result<()>> {
        Box::pin(self.tended(vaults))
    }

    fn sync_cloud<'a>(&'a self, vaults: &'a Vaults) -> Boxed<'a, Result<()>> {
        Box::pin(self.synced(vaults))
    }

    fn forget_wraps<'a>(&'a self, vaults: &'a Vaults, old: &'a [String]) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            if vaults.store().link().await?.is_some()
                && let Err(error) = self.remote.forget_vault_wraps(old).await
            {
                tracing::warn!(%error, "couldn't remove the old vault key from innaticalCloud");
            }
            Ok(())
        })
    }
}
