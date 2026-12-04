use std::{
    fs, io,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use aws_lc_rs::{constant_time, digest, rand};
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use tokio::{sync::Semaphore, task::spawn_blocking};

use crate::{
    accounts::Accounts,
    error::{AppError, Result},
    store::{DevToken, FilePassword, Mode, Store, User},
};

pub const ADMIN: &str = "admin";
const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

static HASHING: Semaphore = Semaphore::const_new(2);
static DUMMY: LazyLock<String> = LazyLock::new(|| hash_sync("placeholder").expect("argon2"));

pub const DEV_TOKEN_PREFIX: &str = "innd_";

pub struct Auth {
    store: Store,
    data_dir: PathBuf,
    accounts: Accounts,
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    rand::fill(&mut bytes).map_err(AppError::internal)?;
    Ok(bytes)
}

fn sha256(value: &str) -> digest::Digest {
    digest::digest(&digest::SHA256, value.as_bytes())
}

fn hash_sync(password: &str) -> Result<String> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(AppError::internal)
}

async fn hash(password: String) -> Result<String> {
    let _slot = HASHING.acquire().await.map_err(AppError::internal)?;
    spawn_blocking(move || hash_sync(&password))
        .await
        .map_err(AppError::internal)?
}

async fn verify(password: String, hash: Option<String>) -> Result<bool> {
    let _slot = HASHING.acquire().await.map_err(AppError::internal)?;
    spawn_blocking(move || {
        let known = hash.is_some();
        let hash = hash.unwrap_or_else(|| DUMMY.clone());
        let parsed = PasswordHash::new(&hash).map_err(AppError::internal)?;
        let valid = Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok();
        Ok(known && valid)
    })
    .await
    .map_err(AppError::internal)?
}

fn new_code() -> Result<String> {
    let bytes = random::<16>()?;
    let chars: Vec<u8> = bytes
        .iter()
        .map(|b| CODE_ALPHABET[usize::from(b % 32)])
        .collect();
    Ok(chars
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("-"))
}

fn normalize(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect()
}

pub fn setup_code(data_dir: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(data_dir.join("setup-code")) {
        Ok(code) => Ok(Some(code.trim().to_owned())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn new_setup_code(data_dir: &Path) -> Result<String> {
    let path = data_dir.join("setup-code");
    remove(&path)?;
    let code = new_code()?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    writeln!(file, "{code}")?;
    Ok(code)
}

impl Auth {
    pub async fn new(store: Store, data_dir: &Path, accounts: Accounts) -> Result<Self> {
        let auth = Self {
            store,
            data_dir: data_dir.to_owned(),
            accounts,
        };
        if !auth.setup_required().await? {
            auth.remove_code()?;
        } else if setup_code(data_dir)?.is_none_or(|code| normalize(&code).len() != 16) {
            new_setup_code(data_dir)?;
        }
        Ok(auth)
    }

    pub fn accounts(&self) -> &Accounts {
        &self.accounts
    }

    pub async fn linux_user(&self) -> Result<Option<String>> {
        self.store.linux_user().await
    }

    pub async fn set_linux_user(&self, name: &str) -> Result<()> {
        self.store.set_linux_user(name).await
    }

    pub async fn has_password(&self, user: &User) -> Result<bool> {
        Ok(self.store.password_of(&user.id).await?.is_some())
    }

    pub async fn confirm(&self, user: &User, password: &str) -> Result<bool> {
        let saved = self.store.password_of(&user.id).await?;
        verify(password.to_owned(), saved).await
    }

    pub async fn set_password(&self, user: &User, password: &str) -> Result<()> {
        let hash = hash(password.to_owned()).await?;
        self.store.set_password(&user.id, &hash).await
    }

    pub async fn mode(&self) -> Result<Mode> {
        self.store.mode().await
    }

    pub async fn setup_required(&self) -> Result<bool> {
        Ok(match self.store.mode().await? {
            Mode::Setup => true,
            Mode::Local => !self.store.has_users().await?,
            Mode::Cloud => false,
        })
    }

    fn remove_code(&self) -> Result<()> {
        Ok(remove(&self.data_dir.join("setup-code"))?)
    }

    pub async fn check_code(&self, code: &str) -> Result<()> {
        let done = || AppError::Api(StatusCode::CONFLICT, "already_set_up");
        if !self.setup_required().await? {
            return Err(done());
        }
        let expected = setup_code(&self.data_dir)?.ok_or_else(done)?;
        constant_time::verify_slices_are_equal(
            sha256(&normalize(&expected)).as_ref(),
            sha256(&normalize(code)).as_ref(),
        )
        .map_err(|_| AppError::Api(StatusCode::FORBIDDEN, "wrong_setup_code"))
    }

    pub async fn choose_local(&self) -> Result<()> {
        new_setup_code(&self.data_dir)?;
        self.store.set_mode(Mode::Local).await
    }

    pub async fn setup(&self, code: &str, username: &str, password: &str) -> Result<String> {
        self.check_code(code).await?;
        if self.store.has_users().await? {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_set_up"));
        }
        if self.accounts.find(username).is_none() {
            self.accounts
                .create(username, username, Some(password))
                .await?;
        }
        let hash = hash(password.to_owned()).await?;
        let user = self
            .store
            .create_first_user(username, &hash, ADMIN)
            .await?
            .ok_or(AppError::Api(StatusCode::CONFLICT, "already_set_up"))?;
        self.store.set_linux_user(username).await?;
        self.remove_code()?;
        self.start_session(&user.id).await
    }

    pub async fn login(&self, username: &str, password: String) -> Result<String> {
        let user = self.store.password(username).await?;
        let (id, hash) = user.map_or((None, None), |(id, hash)| (Some(id), hash));
        let valid = verify(password, hash).await?;
        match id {
            Some(id) if valid => self.start_session(&id).await,
            _ => Err(AppError::Api(
                StatusCode::UNAUTHORIZED,
                "invalid_credentials",
            )),
        }
    }

    async fn start_session(&self, user_id: &str) -> Result<String> {
        let token = URL_SAFE_NO_PAD.encode(random::<32>()?);
        self.store
            .create_session(
                sha256(&token).as_ref(),
                sha256(&media_key(&token)).as_ref(),
                user_id,
                SESSION_TTL,
            )
            .await?;
        Ok(token)
    }

    pub async fn create_dev_token(&self, name: &str) -> Result<(DevToken, String)> {
        let secret = format!("{DEV_TOKEN_PREFIX}{}", crate::visits::random()?);
        let token = self
            .store
            .add_dev_token(name, &crate::visits::sha256(&secret))
            .await?;
        Ok((token, secret))
    }

    pub async fn home(&self, user: &str) -> Result<Option<String>> {
        self.store.home(user).await
    }

    pub async fn set_home(&self, user: &str, layout: &str) -> Result<()> {
        self.store.set_home(user, layout).await
    }

    pub async fn dev_tokens(&self) -> Result<Vec<DevToken>> {
        self.store.dev_tokens().await
    }

    pub async fn delete_dev_token(&self, id: &str) -> Result<bool> {
        self.store.delete_dev_token(id).await
    }

    pub async fn is_dev_token(&self, token: &str) -> Result<bool> {
        if !token.starts_with(DEV_TOKEN_PREFIX) {
            return Ok(false);
        }
        self.store
            .use_dev_token(&crate::visits::sha256(token))
            .await
    }

    pub async fn file_passwords(&self, user: &User) -> Result<Vec<FilePassword>> {
        self.store.file_passwords(&user.id).await
    }

    pub async fn create_file_password(
        &self,
        user: &User,
        name: &str,
    ) -> Result<(FilePassword, String)> {
        let password = new_code()?;
        let saved = self
            .store
            .add_file_password(user, name, sha256(&normalize(&password)).as_ref())
            .await?;
        Ok((saved, password))
    }

    pub async fn delete_file_password(&self, user: &User, id: &str) -> Result<bool> {
        self.store.delete_file_password(&user.id, id).await
    }

    pub async fn file_user(&self, username: &str, password: &str) -> Result<Option<User>> {
        let code = normalize(password);
        if code.len() != 16 || username.chars().count() > 320 {
            return Ok(None);
        }
        let Some(login) = self.store.file_login(sha256(&code).as_ref()).await? else {
            return Ok(None);
        };
        if !login.username.trim().eq_ignore_ascii_case(username.trim()) {
            return Ok(None);
        }
        let user = match self.store.mode().await? {
            Mode::Cloud => self
                .store
                .link()
                .await?
                .filter(|link| link.account_id == login.user_id)
                .map(|link| User {
                    id: link.account_id,
                    username: link.account_email,
                    role: ADMIN.into(),
                }),
            Mode::Local => self
                .store
                .user(&login.user_id)
                .await?
                .filter(|user| user.role == ADMIN),
            Mode::Setup => None,
        };
        if user.is_some() {
            self.store.used_file_password(&login.id).await?;
        }
        Ok(user)
    }

    pub async fn user(&self, token: &str) -> Result<Option<User>> {
        self.store.session_user(sha256(token).as_ref()).await
    }

    pub async fn media_user(&self, key: &str) -> Result<Option<User>> {
        self.store.media_user(sha256(key).as_ref()).await
    }

    pub async fn logout(&self, token: &str) -> Result<()> {
        self.store.delete_session(sha256(token).as_ref()).await
    }
}

pub fn media_key(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(sha256(&format!("innos media\n{token}")))
}

pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_codes_forgive_typing() {
        let code = new_code().unwrap();
        assert_eq!(code.len(), 19);
        assert_eq!(normalize(&code.to_lowercase().replace('-', " ")).len(), 16);
        assert_eq!(normalize("o-i-l"), "011");
    }
}
