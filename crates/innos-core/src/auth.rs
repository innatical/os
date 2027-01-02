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
    store::{Mode, SignedInDevice, Store, User},
};

pub const ADMIN: &str = "admin";
pub const STANDARD: &str = "standard";
/// Someone who only gets what their roles allow, without files, a terminal or a desktop.
pub const LIMITED: &str = "limited";
const TOKEN_ID: &str = "token:";

/// The id that stands for a token wherever a person's would.
pub fn token_id(token: &str) -> String {
    format!("{TOKEN_ID}{token}")
}

pub fn token_of(user: &User) -> Option<&str> {
    user.id.strip_prefix(TOKEN_ID)
}

pub fn is_token(user: &User) -> bool {
    token_of(user).is_some()
}
const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// The account a live USB is used as. It has no password, so only the screen can sign in to it.
pub const LIVE_USER: &str = "demo";

static HASHING: Semaphore = Semaphore::const_new(2);
static DUMMY: LazyLock<String> = LazyLock::new(|| {
    let secret = URL_SAFE_NO_PAD.encode(random::<32>().expect("random"));
    hash_sync(&secret).expect("argon2")
});


pub struct Auth {
    store: Store,
    data_dir: PathBuf,
    accounts: Accounts,
    live: tokio::sync::Mutex<()>,
}

/// Whether this is a live USB rather than an installed system.
pub fn live_boot() -> bool {
    fs::read_to_string("/proc/cmdline").is_ok_and(|line| line.split_whitespace().any(|arg| arg == "boot=live"))
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    rand::fill(&mut bytes).map_err(AppError::internal)?;
    Ok(bytes)
}

pub fn sha256(value: &str) -> digest::Digest {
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

pub fn new_code() -> Result<String> {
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

pub fn normalize(code: &str) -> String {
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
            live: tokio::sync::Mutex::new(()),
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

    pub async fn set_linux_user(&self, name: &str) -> Result<()> {
        self.store.set_linux_user(name).await
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub async fn add_local(&self, username: &str, password: &str, role: &str) -> Result<User> {
        let taken = || AppError::Api(StatusCode::CONFLICT, "account_exists");
        if self.store.password(username).await?.is_some() || self.accounts.find(username).is_some()
        {
            return Err(taken());
        }
        let hash = hash(password.to_owned()).await?;
        self.accounts
            .create(username, username, Some(password))
            .await?;
        if role == ADMIN {
            self.accounts.allow_admin(username, false)?;
        } else if role == LIMITED {
            self.accounts.set_login(username, false).await?;
        }
        self.store
            .create_user(username, &hash, role)
            .await?
            .ok_or_else(taken)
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

    /// Changes someone's password and signs them out everywhere but the session with the token `keep`.
    pub async fn change_password(&self, user: &User, password: &str, keep: Option<&str>) -> Result<()> {
        let hash = hash(password.to_owned()).await?;
        let keep = keep.map(sha256);
        self.store.change_password(&user.id, &hash, keep.as_ref().map(AsRef::as_ref)).await
    }

    pub async fn sessions(&self, user: &User, current: Option<&str>) -> Result<Vec<SignedInDevice>> {
        let current = current.map(sha256);
        self.store.sessions(&user.id, current.as_ref().map(AsRef::as_ref)).await
    }

    pub async fn end_session(&self, user: &User, id: &str) -> Result<bool> {
        self.store.end_session(&user.id, id).await
    }

    pub async fn end_other_sessions(&self, user: &User, keep: Option<&str>) -> Result<()> {
        let keep = keep.map(sha256);
        self.store.end_other_sessions(&user.id, keep.as_ref().map(AsRef::as_ref)).await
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

    pub async fn setup(&self, code: &str, username: &str, password: &str, device: Option<&str>) -> Result<String> {
        self.check_code(code).await?;
        self.create_owner(username, password, device).await
    }

    pub async fn setup_at_screen(&self, username: &str, password: &str) -> Result<String> {
        self.create_owner(username, password, None).await
    }

    async fn create_owner(&self, username: &str, password: &str, device: Option<&str>) -> Result<String> {
        if self.store.has_users().await? {
            return Err(AppError::Api(StatusCode::CONFLICT, "already_set_up"));
        }
        if self.accounts.find(username).is_none() {
            self.accounts
                .create(username, username, Some(password))
                .await?;
            self.accounts.allow_admin(username, false)?;
        }
        let hash = hash(password.to_owned()).await?;
        let user = self
            .store
            .create_first_user(username, &hash, ADMIN)
            .await?
            .ok_or(AppError::Api(StatusCode::CONFLICT, "already_set_up"))?;
        self.store.set_linux_user(username).await?;
        self.remove_code()?;
        self.start_session(&user.id, device).await
    }

    pub async fn login(&self, username: &str, password: String, device: Option<&str>) -> Result<String> {
        let user = self.store.password(username).await?;
        let (id, hash) = user.map_or((None, None), |(id, hash)| (Some(id), hash));
        let hash = hash.filter(|hash| !hash.is_empty());
        let valid = verify(password, hash).await?;
        match id {
            Some(id) if valid => self.start_session(&id, device).await,
            _ => Err(AppError::Api(
                StatusCode::UNAUTHORIZED,
                "invalid_credentials",
            )),
        }
    }

    pub async fn session_for(&self, user_id: &str, device: Option<&str>) -> Result<String> {
        self.start_session(user_id, device).await
    }

    pub async fn user_for_linux(&self, linux: &str) -> Result<Option<User>> {
        match self.store.mode().await? {
            Mode::Local => self.store.user_named(linux).await,
            Mode::Setup | Mode::Cloud => Ok(None),
        }
    }

    pub async fn live_session(&self) -> Result<String> {
        let user = self.live_user().await?;
        self.start_session(&user.id, None).await
    }

    /// A live USB's account, made the first time it's needed.
    pub async fn live_user(&self) -> Result<User> {
        let _making = self.live.lock().await;
        Ok(match self.store.user_named(LIVE_USER).await? {
            Some(user) => user,
            None => {
                if self.accounts.find(LIVE_USER).is_none() {
                    self.accounts.create(LIVE_USER, "Live", None).await?;
                    self.accounts.allow_admin(LIVE_USER, true)?;
                }
                let unknowable = URL_SAFE_NO_PAD.encode(random::<32>()?);
                let hash = hash(unknowable).await?;
                let user = self
                    .store
                    .create_first_user(LIVE_USER, &hash, ADMIN)
                    .await?
                    .ok_or(AppError::Api(StatusCode::CONFLICT, "already_set_up"))?;
                self.store.set_linux_user(LIVE_USER).await?;
                self.remove_code()?;
                user
            }
        })
    }

    pub async fn seat_session(&self, user: &User) -> Result<String> {
        self.start_session(&user.id, None).await
    }

    async fn start_session(&self, user_id: &str, device: Option<&str>) -> Result<String> {
        let token = URL_SAFE_NO_PAD.encode(random::<32>()?);
        self.store
            .create_session(
                sha256(&token).as_ref(),
                sha256(&media_key(&token)).as_ref(),
                user_id,
                device,
                SESSION_TTL,
            )
            .await?;
        Ok(token)
    }

    pub async fn home(&self, user: &str) -> Result<Option<String>> {
        self.store.home(user).await
    }

    pub async fn set_home(&self, user: &str, layout: &str) -> Result<()> {
        self.store.set_home(user, layout).await
    }

    pub async fn look(&self, user: &str) -> Result<Option<String>> {
        self.store.look(user).await
    }

    pub async fn set_look(&self, user: &str, look: &str) -> Result<()> {
        self.store.set_look(user, look).await
    }

    pub async fn windows(&self, user: &str) -> Result<Option<String>> {
        self.store.windows(user).await
    }

    pub async fn set_windows(&self, user: &str, session: &str) -> Result<()> {
        self.store.set_windows(user, session).await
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
