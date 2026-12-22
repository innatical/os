use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use innos::{
    api::Boxed,
    auth::ADMIN,
    cloud::{AccountKey, Cloud, GrantedKeys, VaultGrant, VaultWrap},
    error::{AppError, Result},
    vault::{Key, Link, NAMED, PERSON, Vaults, hybrid::Public},
};

pub struct CloudLink {
    cloud: Arc<Cloud>,
    seen_sign_ins: AtomicU64,
}

impl CloudLink {
    pub fn new(cloud: Arc<Cloud>) -> Arc<Self> {
        Arc::new(Self {
            cloud,
            seen_sign_ins: AtomicU64::new(0),
        })
    }

    async fn synced(&self, vaults: &Vaults) -> Result<()> {
        let people: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT c.user_id, c.id, u.role FROM cloud_accounts c JOIN users u ON u.id = c.user_id",
        )
        .fetch_all(vaults.pool())
        .await?;
        let rows = vaults.rows().await?;
        let mut failed = None;
        for (user, account, role) in people {
            let mut wanted = Vec::new();
            for row in &rows {
                let theirs = match row.kind.as_str() {
                    PERSON => row.owner == user,
                    NAMED => vaults
                        .named(&row.owner)
                        .await?
                        .is_some_and(|named| named.members.contains(&user)),
                    _ => role == ADMIN,
                };
                if let Some(key) = vaults.opened(&row.id).filter(|_| theirs)
                    && !vaults.synced(&row.id, &account).await?
                {
                    wanted.push((row.id.clone(), key));
                }
            }
            if wanted.is_empty() {
                continue;
            }
            if let Err(error) = self.sync_account(vaults, &user, &account, &wanted).await {
                failed = Some(error);
            }
        }
        failed.map_or(Ok(()), Err)
    }

    async fn sync_account(
        &self,
        vaults: &Vaults,
        user: &str,
        account: &str,
        wanted: &[(String, Arc<Key>)],
    ) -> Result<()> {
        let account_key = self.cloud.account_key(user).await?;
        if account_key.account_id != account {
            return Err(AppError::Innatical("signed in to another account".into()));
        }
        let public = Public::new(account_key.xwing_public_key)?;
        let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, public.bytes());
        if !vaults.pinned(account, hash.as_ref()).await? {
            tracing::warn!("account encryption key changed; not syncing vault keys to it");
            return Ok(());
        }
        let wraps = wanted
            .iter()
            .map(|(vault, key)| {
                Ok(VaultWrap {
                    vault_id: vault.clone(),
                    account_id: account.to_owned(),
                    key_set_id: account_key.key_set_id.clone(),
                    sealed: key.seal_for(&public, vault, account)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.cloud.put_vault_wraps(user, &wraps, &[]).await?;
        for (vault, _) in wanted {
            vaults.pin(vault, account, hash.as_ref()).await?;
        }
        Ok(())
    }

    async fn forgotten(&self, vaults: &Vaults, old: &[String]) -> Result<()> {
        let users: Vec<String> = sqlx::query_scalar("SELECT user_id FROM cloud_accounts")
            .fetch_all(vaults.pool())
            .await?;
        for user in users {
            if let Err(error) = self.cloud.put_vault_wraps(&user, &[], old).await {
                tracing::warn!(%error, "couldn't remove an old vault key from an innatical account");
            }
        }
        Ok(())
    }

    async fn signed_out(&self, vaults: &Vaults, user: &str) -> Result<()> {
        let Some(account) = vaults.store().cloud_account(user).await? else {
            return Ok(());
        };
        let held: Vec<String> =
            sqlx::query_scalar("SELECT vault_id FROM vault_cloud WHERE account_id = $1")
                .bind(&account.id)
                .fetch_all(vaults.pool())
                .await?;
        if !held.is_empty()
            && let Err(error) = self.cloud.put_vault_wraps(user, &[], &held).await
        {
            tracing::warn!(%error, "couldn't remove vault keys from the innatical account");
        }
        sqlx::query("DELETE FROM vault_cloud WHERE account_id = $1")
            .bind(&account.id)
            .execute(vaults.pool())
            .await?;
        Ok(())
    }
}

impl Link for CloudLink {
    fn account_key<'a>(&'a self, user: &'a str) -> Boxed<'a, Result<Option<AccountKey>>> {
        Box::pin(async move {
            match self.cloud.account_key(user).await {
                Ok(key) => Ok(Some(key)),
                Err(AppError::Api(_, "not_signed_in" | "no_account_key")) => Ok(None),
                Err(error) => Err(error),
            }
        })
    }

    fn put_wrap<'a>(&'a self, user: &'a str, wrap: VaultWrap) -> Boxed<'a, Result<()>> {
        Box::pin(async move { self.cloud.put_vault_wraps(user, &[wrap], &[]).await })
    }

    fn start_request<'a>(
        &'a self,
        user: &'a str,
        holder: &'a Public,
        vault: &'a str,
    ) -> Boxed<'a, Result<VaultGrant>> {
        Box::pin(async move {
            self.cloud
                .start_vault_request(user, holder, &[vault.to_owned()])
                .await
        })
    }

    fn request_status<'a>(
        &'a self,
        user: &'a str,
        id: &'a str,
    ) -> Boxed<'a, Result<Option<GrantedKeys>>> {
        Box::pin(self.cloud.vault_request_status(user, id))
    }

    fn cloud_changed(&self) -> bool {
        let sign_ins = self.cloud.sign_ins();
        self.seen_sign_ins.swap(sign_ins, Ordering::Relaxed) != sign_ins
    }

    fn sync_cloud<'a>(&'a self, vaults: &'a Vaults) -> Boxed<'a, Result<()>> {
        Box::pin(self.synced(vaults))
    }

    fn forget_wraps<'a>(&'a self, vaults: &'a Vaults, old: &'a [String]) -> Boxed<'a, Result<()>> {
        Box::pin(self.forgotten(vaults, old))
    }

    fn forget_account<'a>(&'a self, vaults: &'a Vaults, user: &'a str) -> Boxed<'a, Result<()>> {
        Box::pin(self.signed_out(vaults, user))
    }
}
