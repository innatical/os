use innos::{
    auth::ADMIN,
    error::Result,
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

pub async fn admit(store: &Store, link: &Link, visitor: &Visitor) -> Result<bool> {
    if cloud_user(store, link, &visitor.account_id)
        .await?
        .is_some()
    {
        return Ok(true);
    }
    let Some(email) = &visitor.email else {
        return Ok(false);
    };
    Ok(store
        .claim_member(email, &visitor.account_id)
        .await?
        .is_some())
}
