use innos::{
    accounts::{self, Accounts},
    auth::{ADMIN, LIMITED, STANDARD},
    error::{AppError, Result},
    store::{Mode, Store, User},
};

use crate::{
    store::{Hosting as _, Link, Member},
    visits::Visitor,
};

pub fn owner(link: &Link) -> User {
    User {
        id: link.account_id.clone(),
        username: link.account_email.clone(),
        role: ADMIN.into(),
    }
}

pub async fn cloud_user(store: &Store, link: &Link, account_id: &str) -> Result<Option<User>> {
    if store.mode().await? == Mode::Local {
        return store.user_by_cloud_id(account_id).await;
    }
    if account_id == link.account_id {
        return Ok(Some(owner(link)));
    }
    Ok(store.member(account_id).await?.map(|member| User {
        id: account_id.to_owned(),
        username: member.email,
        role: member.role,
    }))
}

pub async fn account_for(
    store: &Store,
    accounts: &Accounts,
    link: &Link,
    visitor: &Visitor,
) -> Result<Option<User>> {
    if let Some(user) = store.user_by_cloud_id(&visitor.account_id).await? {
        return Ok(Some(user));
    }
    if !admit(store, accounts, link, visitor).await? {
        return Ok(None);
    }
    let (name, role) = match store.member(&visitor.account_id).await? {
        Some(member) => (member.linux_user, member.role),
        None => {
            let wanted = visitor
                .username
                .as_deref()
                .or(visitor.email.as_deref())
                .unwrap_or(&link.account_email);
            (free_name(store, accounts, wanted).await?, ADMIN.to_owned())
        }
    };
    if accounts.find(&name).is_none() {
        accounts.create(&name, &name, None).await?;
    }
    sudo(accounts, &name, &role)?;
    store
        .create_linked_user(&name, &role, &visitor.account_id)
        .await?
        .map(Some)
        .ok_or_else(|| AppError::Api(axum::http::StatusCode::CONFLICT, "account_name_taken"))
}

pub async fn admit(
    store: &Store,
    accounts: &Accounts,
    link: &Link,
    visitor: &Visitor,
) -> Result<bool> {
    if visitor.account_id == link.account_id {
        return Ok(true);
    }
    let member = match (store.member(&visitor.account_id).await?, &visitor.email) {
        (Some(member), _) => Some(member),
        (None, Some(email)) => store.claim_member(email, &visitor.account_id).await?,
        (None, None) => None,
    };
    if let Some(member) = member {
        follow_username(store, accounts, &member, visitor.username.as_deref()).await;
        if !member.via_org {
            return Ok(true);
        }
        let Some(access) = &visitor.access else {
            return Ok(false);
        };
        follow_access(store, accounts, &member, access).await?;
        return Ok(true);
    }
    let (Some(access), Some(email)) = (&visitor.access, &visitor.email) else {
        return Ok(false);
    };
    if link.account_email.eq_ignore_ascii_case(email) {
        return Ok(false);
    }
    let name = free_name(
        store,
        accounts,
        visitor.username.as_deref().unwrap_or(email),
    )
    .await?;
    if !store
        .add_org_member(email, access, &name, &visitor.account_id)
        .await?
    {
        return Ok(false);
    }
    let made = async {
        if accounts.find(&name).is_none() {
            accounts.create(&name, &name, None).await?;
        }
        sudo(accounts, &name, access)
    }
    .await;
    if let Err(error) = made {
        store.remove_member(email).await?;
        return Err(error);
    }
    Ok(true)
}

/// Gives someone the account type their organization says. Limited people only change by becoming admins.
pub async fn follow_access(
    store: &Store,
    accounts: &Accounts,
    member: &Member,
    access: &str,
) -> Result<bool> {
    let access = match (member.role.as_str(), access) {
        (LIMITED, STANDARD) => LIMITED,
        (_, access) => access,
    };
    let changed = member.role != access;
    if changed {
        store.set_member_role(&member.email, access).await?;
        if member.role == LIMITED && accounts.find(&member.linux_user).is_some() {
            accounts.set_login(&member.linux_user, true).await?;
        }
    }
    sudo(accounts, &member.linux_user, access)?;
    Ok(changed)
}

fn sudo(accounts: &Accounts, name: &str, access: &str) -> Result<()> {
    if access != ADMIN {
        return accounts.revoke_admin(name);
    }
    if accounts.find(name).is_some() {
        accounts.allow_admin(name, true)?;
    }
    Ok(())
}

async fn follow_username(
    store: &Store,
    accounts: &Accounts,
    member: &Member,
    username: Option<&str>,
) {
    let Some(username) = username else { return };
    let wanted = accounts::suggest(username);
    let fallback = wanted == "owner" && !username.eq_ignore_ascii_case("owner");
    if wanted == member.linux_user || fallback {
        return;
    }
    let renamed = async {
        let owner = store.linux_user().await?;
        let members = store.members().await?;
        let taken = accounts.find(&wanted).is_some()
            || owner.as_deref() == Some(wanted.as_str())
            || members.iter().any(|m| m.linux_user == wanted);
        if taken || accounts.find(&member.linux_user).is_none() {
            return Ok(false);
        }
        accounts.rename(&member.linux_user, &wanted).await?;
        store.set_member_account(&member.email, &wanted).await?;
        Ok::<_, AppError>(true)
    };
    if let Err(error) = renamed.await {
        tracing::warn!(%error, from = member.linux_user, to = wanted, "renaming a person's account");
    }
}

pub async fn free_name(store: &Store, accounts: &Accounts, wanted: &str) -> Result<String> {
    let base = accounts::suggest(wanted);
    let owner = store.linux_user().await?;
    let members = store.members().await?;
    let taken = |name: &str| {
        accounts.find(name).is_some()
            || owner.as_deref() == Some(name)
            || members.iter().any(|member| member.linux_user == name)
    };
    (1..)
        .map(|n: u32| {
            if n == 1 {
                base.clone()
            } else {
                let suffix = n.to_string();
                let keep = base.len().min(32 - suffix.len());
                format!("{}{suffix}", base[..keep].trim_end_matches('-'))
            }
        })
        .find(|name| accounts::valid_name(name) && !taken(name))
        .ok_or_else(|| AppError::internal("no free account name"))
}
