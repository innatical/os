use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

const SERVICE: &str = "innatical-cli";
const KEY_LEN: usize = 32;

type Key = [u8; KEY_LEN];

/// A key in this device's keychain that encrypts a file. Some keychains can't hold a whole sign-in.
pub struct Keychain {
    name: &'static str,
    known: Mutex<Option<Key>>,
}

impl Keychain {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            known: Mutex::new(None),
        }
    }

    fn key(&self) -> Result<Option<Key>> {
        if let Some(key) = *self.known.lock().unwrap() {
            return Ok(Some(key));
        }
        if std::env::var("INNATICAL_KEYCHAIN").is_ok_and(|set| set == "off") {
            bail!("INNATICAL_KEYCHAIN is off");
        }
        let key = match device::get(self.name)? {
            Some(text) => Some(decode(&text).context("the key in the keychain is damaged")?),
            None => None,
        };
        *self.known.lock().unwrap() = key;
        Ok(key)
    }

    fn key_or_new(&self) -> Result<Key> {
        if let Some(key) = self.key()? {
            return Ok(key);
        }
        let mut key = [0; KEY_LEN];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| anyhow!("couldn't make a key"))?;
        device::set(self.name, &URL_SAFE_NO_PAD.encode(key))?;
        if self.key()? != Some(key) {
            bail!("the keychain didn't keep the key");
        }
        Ok(key)
    }

    pub fn seal(&self, plain: &[u8]) -> Result<String> {
        seal(&self.key_or_new()?, self.name, plain)
    }

    /// None when the key that sealed it is gone from the keychain.
    pub fn open(&self, sealed: &str) -> Result<Option<Vec<u8>>> {
        let key = self
            .key()
            .context("couldn't open this computer's keychain")?;
        Ok(key.and_then(|key| open(&key, self.name, sealed)))
    }

    pub fn forget(&self) {
        self.known.lock().unwrap().take();
        if std::env::var_os("INNATICAL_KEYCHAIN").is_none() {
            device::delete(self.name);
        }
    }
}

fn decode(text: &str) -> Option<Key> {
    URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()
}

fn cipher(key: &Key) -> Option<LessSafeKey> {
    UnboundKey::new(&AES_256_GCM, key)
        .ok()
        .map(LessSafeKey::new)
}

fn seal(key: &Key, name: &str, plain: &[u8]) -> Result<String> {
    let mut nonce = [0; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| anyhow!("couldn't make a nonce"))?;
    let mut data = plain.to_vec();
    cipher(key)
        .and_then(|cipher| {
            let nonce = Nonce::assume_unique_for_key(nonce);
            cipher
                .seal_in_place_append_tag(nonce, Aad::from(name.as_bytes()), &mut data)
                .ok()
        })
        .context("couldn't encrypt the sign-in")?;
    Ok(URL_SAFE_NO_PAD.encode([&nonce[..], &data].concat()))
}

fn open(key: &Key, name: &str, sealed: &str) -> Option<Vec<u8>> {
    let mut data = URL_SAFE_NO_PAD.decode(sealed).ok()?;
    let mut sealed = data.split_off(NONCE_LEN.min(data.len()));
    let nonce = Nonce::try_assume_unique_for_key(&data).ok()?;
    let plain = cipher(key)?
        .open_in_place(nonce, Aad::from(name.as_bytes()), &mut sealed)
        .ok()?;
    Some(plain.to_vec())
}

/// macOS ties an item to the signature of the program that made it. Unsigned builds change with every build, so theirs go through Apple's tool.
#[cfg(target_os = "macos")]
mod device {
    use std::sync::LazyLock;

    use anyhow::Result;
    use security_framework::{
        os::macos::code_signing::{Flags, SecCode, SecRequirement},
        passwords::{delete_generic_password, get_generic_password, set_generic_password},
    };

    use super::SERVICE;

    const MISSING: i32 = -25300;

    static SIGNED: LazyLock<bool> = LazyLock::new(|| {
        let check = || {
            let requirement: SecRequirement = "anchor apple generic".parse()?;
            SecCode::for_self(Flags::NONE)?.check_validity(Flags::NONE, &requirement)
        };
        check().is_ok()
    });

    pub fn get(name: &str) -> Result<Option<String>> {
        if !*SIGNED {
            return tool::get(name);
        }
        match get_generic_password(SERVICE, name) {
            Ok(value) => Ok(Some(String::from_utf8_lossy(&value).into_owned())),
            Err(error) if error.code() == MISSING => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn set(name: &str, value: &str) -> Result<()> {
        if !*SIGNED {
            return tool::set(name, value);
        }
        Ok(set_generic_password(SERVICE, name, value.as_bytes())?)
    }

    pub fn delete(name: &str) {
        if !*SIGNED {
            return tool::delete(tool::SERVICE, name);
        }
        // macOS refuses when the program's file has been renamed.
        if delete_generic_password(SERVICE, name).is_err_and(|error| error.code() != MISSING) {
            tool::delete(SERVICE, name);
        }
    }

    mod tool {
        use std::{
            io::Write,
            process::{Command, Output, Stdio},
        };

        use anyhow::{Result, bail};

        pub const SERVICE: &str = "innatical-cli-unsigned";
        const TOOL: &str = "/usr/bin/security";
        const MISSING: i32 = 44;

        fn problem(output: &Output) -> String {
            let text = String::from_utf8_lossy(&output.stderr);
            let line = text
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("the keychain refused");
            line.trim_start_matches("security: ")
                .chars()
                .take(200)
                .collect()
        }

        pub fn get(name: &str) -> Result<Option<String>> {
            let output = Command::new(TOOL)
                .args(["find-generic-password", "-s", SERVICE, "-a", name, "-w"])
                .stdin(Stdio::null())
                .output()?;
            match output.status.code() {
                Some(0) => Ok(Some(
                    String::from_utf8_lossy(&output.stdout).trim().to_owned(),
                )),
                Some(MISSING) => Ok(None),
                _ => bail!("{}", problem(&output)),
            }
        }

        /// The key goes in through stdin, since other programs can see arguments.
        pub fn set(name: &str, value: &str) -> Result<()> {
            let mut tool = Command::new(TOOL)
                .arg("-i")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?;
            if let Some(mut stdin) = tool.stdin.take() {
                writeln!(
                    stdin,
                    "add-generic-password -U -s {SERVICE} -a {name} -w {value}"
                )?;
            }
            let output = tool.wait_with_output()?;
            if !output.status.success() {
                bail!("{}", problem(&output));
            }
            Ok(())
        }

        pub fn delete(service: &str, name: &str) {
            let _ = Command::new(TOOL)
                .args(["delete-generic-password", "-s", service, "-a", name])
                .stdin(Stdio::null())
                .output();
        }
    }
}

/// The Secret Service, which GNOME, KDE and innaticalOS have.
#[cfg(not(target_os = "macos"))]
mod device {
    use std::{collections::HashMap, thread};

    use anyhow::{Result, anyhow};
    use secret_service::{
        EncryptionType, Error,
        blocking::{Collection, SecretService},
    };

    use super::SERVICE;

    /// The client blocks, which async runtimes don't allow on their own threads.
    fn with<T: Send>(work: impl FnOnce(&Collection) -> Result<T, Error> + Send) -> Result<T> {
        let work = || {
            // innaticalOS only takes plain sessions, which never leave this computer.
            let service = SecretService::connect(EncryptionType::Dh)
                .or_else(|_| SecretService::connect(EncryptionType::Plain))?;
            let collection = service.get_default_collection()?;
            collection
                .ensure_unlocked()
                .or_else(|_| collection.unlock())?;
            work(&collection)
        };
        thread::scope(|scope| scope.spawn(work).join())
            .map_err(|_| anyhow!("the keychain client crashed"))?
            .map_err(|error| match error {
                Error::Prompt => anyhow!("the keychain wasn't unlocked"),
                Error::Unavailable | Error::Zbus(_) | Error::ZbusFdo(_) => {
                    anyhow!("this computer doesn't have one running")
                }
                error => anyhow!("{error}"),
            })
    }

    fn attributes(name: &str) -> HashMap<&str, &str> {
        HashMap::from([("service", SERVICE), ("username", name)])
    }

    pub fn get(name: &str) -> Result<Option<String>> {
        with(|collection| {
            let found = collection.search_items(attributes(name))?;
            let secret = found.first().map(|item| item.get_secret()).transpose()?;
            Ok(secret.map(|secret| String::from_utf8_lossy(&secret).into_owned()))
        })
    }

    pub fn set(name: &str, value: &str) -> Result<()> {
        with(|collection| {
            collection
                .create_item(
                    "innatical CLI",
                    attributes(name),
                    value.as_bytes(),
                    true,
                    "text/plain",
                )
                .map(drop)
        })
    }

    pub fn delete(name: &str) {
        let _ = with(|collection| {
            collection
                .search_items(attributes(name))?
                .iter()
                .try_for_each(|item| item.delete())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_key_and_name_open_it() {
        let sealed = seal(&[1; KEY_LEN], "a", b"token").unwrap();
        assert!(!sealed.contains("token"));
        assert_eq!(open(&[1; KEY_LEN], "a", &sealed).unwrap(), b"token");
        assert_ne!(seal(&[1; KEY_LEN], "a", b"token").unwrap(), sealed);
        for (key, name) in [([2; KEY_LEN], "a"), ([1; KEY_LEN], "b")] {
            assert!(open(&key, name, &sealed).is_none());
        }
        for broken in ["", "AAAA", "not base64!", &sealed[..20]] {
            assert!(open(&[1; KEY_LEN], "a", broken).is_none());
        }
    }
}
