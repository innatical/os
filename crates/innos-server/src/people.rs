use innos::{
    accounts::{self, Accounts},
    auth::ADMIN,
    error::{AppError, Result},
    store::{Store, User},
};

use crate::{
    store::{Hosting as _, Link},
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
    if account_id == link.account_id {
        return Ok(Some(owner(link)));
    }
    Ok(store.member(account_id).await?.map(|member| User {
        id: account_id.to_owned(),
        username: member.email,
        role: member.role,
    }))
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
        if !member.via_org {
            return Ok(true);
        }
        let Some(access) = &visitor.access else {
            return Ok(false);
        };
        if &member.role != access {
            store.set_member_role(&member.email, access).await?;
            sudo(accounts, &member.linux_user, access)?;
        }
        return Ok(true);
    }
    let (Some(access), Some(email)) = (&visitor.access, &visitor.email) else {
        return Ok(false);
    };
    if link.account_email.eq_ignore_ascii_case(email) {
        return Ok(false);
    }
    let name = free_name(store, accounts, email).await?;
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

fn sudo(accounts: &Accounts, name: &str, access: &str) -> Result<()> {
    if access != ADMIN {
        return accounts.revoke_admin(name);
    }
    if accounts.find(name).is_some() {
        accounts.allow_admin(name, true)?;
    }
    Ok(())
}

async fn free_name(store: &Store, accounts: &Accounts, email: &str) -> Result<String> {
    let base = accounts::suggest(email);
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
