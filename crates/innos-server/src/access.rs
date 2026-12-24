use innos::{
    auth::{ADMIN, new_code, normalize, sha256},
    error::Result,
    store::{Mode, Store, User},
};

use crate::{
    people,
    store::{DevToken, FilePassword, Hosting as _},
    visits,
};

pub const DEV_TOKEN_PREFIX: &str = "innd_";

pub async fn create_dev_token(
    store: &Store,
    name: &str,
    project: Option<&str>,
) -> Result<(DevToken, String)> {
    let secret = format!("{DEV_TOKEN_PREFIX}{}", visits::random()?);
    let token = store
        .add_dev_token(name, &visits::sha256(&secret), project)
        .await?;
    Ok((token, secret))
}

pub async fn keep_dev_token(store: &Store, name: &str, token: &str) -> Result<()> {
    if !token.starts_with(DEV_TOKEN_PREFIX) || token.len() < DEV_TOKEN_PREFIX.len() + 32 {
        tracing::warn!("the developer token in the config needs to start with {DEV_TOKEN_PREFIX} and be at least 32 characters after it, so it's ignored");
        return Ok(());
    }
    if store.use_dev_token(&visits::sha256(token)).await?.is_none() {
        store
            .add_dev_token(name, &visits::sha256(token), None)
            .await?;
    }
    Ok(())
}

pub async fn dev_token(store: &Store, token: &str) -> Result<Option<DevToken>> {
    if !token.starts_with(DEV_TOKEN_PREFIX) {
        return Ok(None);
    }
    store.use_dev_token(&visits::sha256(token)).await
}

pub async fn create_file_password(
    store: &Store,
    user: &User,
    name: &str,
) -> Result<(FilePassword, String)> {
    let password = new_code()?;
    let saved = store
        .add_file_password(user, name, sha256(&normalize(&password)).as_ref())
        .await?;
    Ok((saved, password))
}

pub async fn file_user(store: &Store, username: &str, password: &str) -> Result<Option<User>> {
    let code = normalize(password);
    if code.len() != 16 || username.chars().count() > 320 {
        return Ok(None);
    }
    let Some(login) = store.file_login(sha256(&code).as_ref()).await? else {
        return Ok(None);
    };
    if !login.username.trim().eq_ignore_ascii_case(username.trim()) {
        return Ok(None);
    }
    let user = match store.mode().await? {
        Mode::Cloud => match store.link().await? {
            Some(link) => people::cloud_user(store, &link, &login.user_id).await?,
            None => None,
        },
        Mode::Local => store.user(&login.user_id).await?,
        Mode::Setup => None,
    }
    .filter(|user| user.role == ADMIN);
    if user.is_some() {
        store.used_file_password(&login.id).await?;
    }
    Ok(user)
}
