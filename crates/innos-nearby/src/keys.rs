use std::{fmt, io};

use aws_lc_rs::{
    digest::{SHA256, digest},
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD as BASE64};

/// What comes before an Ed25519 key in its SubjectPublicKeyInfo.
const SPKI: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey([u8; 32]);

impl PublicKey {
    pub fn from_text(text: &str) -> Option<Self> {
        Some(Self(BASE64.decode(text).ok()?.try_into().ok()?))
    }

    pub fn text(&self) -> String {
        BASE64.encode(self.0)
    }

    /// A short name for the key, which doesn't say whose it is.
    pub fn id(&self) -> String {
        digest(&SHA256, &self.0).as_ref()[..10]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub(crate) fn spki(&self) -> Vec<u8> {
        [&SPKI[..], &self.0].concat()
    }

    pub(crate) fn from_spki(spki: &[u8]) -> Option<Self> {
        Some(Self(spki.strip_prefix(&SPKI)?.try_into().ok()?))
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.id())
    }
}

/// A computer's or a phone's own key.
#[derive(Clone)]
pub struct Identity {
    pkcs8: Vec<u8>,
    key: PublicKey,
}

impl Identity {
    pub fn new() -> io::Result<Self> {
        let made = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| io::Error::other("couldn't make a key"))?;
        Self::from_pkcs8(made.as_ref().to_vec())
            .ok_or_else(|| io::Error::other("made a broken key"))
    }

    fn from_pkcs8(pkcs8: Vec<u8>) -> Option<Self> {
        let pair = Ed25519KeyPair::from_pkcs8(&pkcs8).ok()?;
        let key = PublicKey(pair.public_key().as_ref().try_into().ok()?);
        Some(Self { pkcs8, key })
    }

    /// Reads what [`Identity::secret_text`] wrote.
    pub fn from_secret_text(text: &str) -> Option<Self> {
        Self::from_pkcs8(BASE64.decode(text).ok()?)
    }

    pub fn secret_text(&self) -> String {
        BASE64.encode(&self.pkcs8)
    }

    pub fn key(&self) -> PublicKey {
        self.key
    }

    pub(crate) fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_survive_being_written_down() {
        let made = Identity::new().unwrap();
        let read = Identity::from_secret_text(&made.secret_text()).unwrap();
        assert_eq!(read.key(), made.key());
        assert_eq!(PublicKey::from_text(&made.key().text()), Some(made.key()));
        assert_eq!(PublicKey::from_spki(&made.key().spki()), Some(made.key()));
        assert_ne!(Identity::new().unwrap().key(), made.key());
        assert!(Identity::from_secret_text("bm90IGEga2V5").is_none());
        assert!(PublicKey::from_text("dG9vIHNob3J0").is_none());
    }
}
