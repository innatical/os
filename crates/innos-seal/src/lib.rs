#![allow(deprecated)]

pub mod context;
pub mod generate;
pub mod totp;

use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Payload},
};
use argon2::{Algorithm, Argon2, Params, Version};
use hkdf::Hkdf;
use ml_kem::{
    B32, ExpandedKeyEncoding, Seed,
    kem::Decapsulate,
    ml_kem_768::{Ciphertext, DecapsulationKey, EncapsulationKey, ExpandedDecapsulationKey},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sha3::Sha3_256;

const PREFIX: &str = "innatical-id/v1/";
const VERSION: u8 = 3;
const XWING_LABEL: &[u8] = b"\\.//^\\";
const KEM_PUBLIC: usize = 1184;
const KEM_SECRET: usize = 2400;
const KEM_CIPHERTEXT: usize = 1088;
const X25519_LEN: usize = 32;
const NONCE: usize = 12;
const TAG: usize = 16;
pub const PUBLIC: usize = KEM_PUBLIC + X25519_LEN;
const CIPHERTEXT: usize = KEM_CIPHERTEXT + X25519_LEN;
pub const MIN_SEALED: usize = 1 + CIPHERTEXT + NONCE + TAG;
pub const SALT: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BadKey,
    BadSealed,
    Random,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::BadKey => "invalid key",
            Self::BadSealed => "couldn't open the sealed data",
            Self::Random => "no randomness available",
        })
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0; N];
    getrandom::fill(&mut out).map_err(|_| Error::Random)?;
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Public(#[serde(with = "b64")] Vec<u8>);

impl Public {
    pub fn new(key: Vec<u8>) -> Result<Self> {
        if key.len() != PUBLIC {
            return Err(Error::BadKey);
        }
        Ok(Self(key))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn id(&self) -> String {
        b64::encode(&Sha256::digest(&self.0)[..16])
    }

    fn kem(&self) -> &[u8] {
        &self.0[..KEM_PUBLIC]
    }

    fn x25519(&self) -> [u8; 32] {
        self.0[KEM_PUBLIC..].try_into().expect("public key length is checked")
    }
}

pub struct Keys {
    kem: DecapsulationKey,
    x25519: [u8; 32],
    pub public: Public,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(with = "b64")]
    kem: Vec<u8>,
    #[serde(with = "b64")]
    x25519: Vec<u8>,
    public: Public,
}

impl Keys {
    pub fn generate() -> Result<Self> {
        let seed: [u8; 64] = random()?;
        let kem = DecapsulationKey::from_seed(Seed::from(seed));
        Self::assemble(kem, random()?)
    }

    fn assemble(kem: DecapsulationKey, x25519: [u8; 32]) -> Result<Self> {
        let kem_public = ml_kem::kem::KeyExport::to_bytes(kem.encapsulation_key());
        let x_public = x25519_dalek::x25519(x25519, x25519_dalek::X25519_BASEPOINT_BYTES);
        let public = Public::new([kem_public.as_slice(), &x_public].concat())?;
        Ok(Self {
            kem,
            x25519,
            public,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let stored = Stored {
            kem: self.kem.to_expanded_bytes().to_vec(),
            x25519: self.x25519.to_vec(),
            public: self.public.clone(),
        };
        serde_json::to_vec(&stored).expect("keys serialize")
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let stored: Stored = serde_json::from_slice(bytes).map_err(|_| Error::BadKey)?;
        if stored.kem.len() != KEM_SECRET {
            return Err(Error::BadKey);
        }
        let expanded =
            ExpandedDecapsulationKey::try_from(stored.kem.as_slice()).map_err(|_| Error::BadKey)?;
        let kem = DecapsulationKey::from_expanded_bytes(&expanded).map_err(|_| Error::BadKey)?;
        let x25519: [u8; 32] = stored.x25519.try_into().map_err(|_| Error::BadKey)?;
        let keys = Self::assemble(kem, x25519)?;
        if keys.public != stored.public {
            return Err(Error::BadKey);
        }
        Ok(keys)
    }

    pub fn decapsulate(&self, cipher_text: &[u8]) -> Result<[u8; 32]> {
        if cipher_text.len() != CIPHERTEXT {
            return Err(Error::BadSealed);
        }
        let (kem_ct, x_ct) = cipher_text.split_at(KEM_CIPHERTEXT);
        let kem_ct = Ciphertext::try_from(kem_ct).map_err(|_| Error::BadSealed)?;
        let kem_shared = self.kem.decapsulate(&kem_ct);
        let x_ct: [u8; 32] = x_ct.try_into().map_err(|_| Error::BadSealed)?;
        let x_shared = x25519_dalek::x25519(self.x25519, x_ct);
        Ok(combine(&kem_shared, &x_shared, &x_ct, &self.public.x25519()))
    }

    pub fn open(&self, sealed: &[u8], context: &str) -> Result<Vec<u8>> {
        if sealed.len() < MIN_SEALED || sealed[0] != VERSION {
            return Err(Error::BadSealed);
        }
        let shared = self.decapsulate(&sealed[1..1 + CIPHERTEXT])?;
        let key = box_key(&shared, &self.public, context);
        open_box(&key, &sealed[1 + CIPHERTEXT..], &format!("xwing-v3/{context}"))
    }
}

fn encapsulate(to: &Public) -> Result<(Vec<u8>, [u8; 32])> {
    let kem_public = ml_kem::array::Array::try_from(to.kem()).map_err(|_| Error::BadKey)?;
    let kem = EncapsulationKey::new(&kem_public).map_err(|_| Error::BadKey)?;
    let (kem_ct, kem_shared) = kem.encapsulate_deterministic(&B32::from(random::<32>()?));
    let ephemeral = random::<32>()?;
    let x_ct = x25519_dalek::x25519(ephemeral, x25519_dalek::X25519_BASEPOINT_BYTES);
    let x_shared = x25519_dalek::x25519(ephemeral, to.x25519());
    let shared = combine(&kem_shared, &x_shared, &x_ct, &to.x25519());
    Ok(([kem_ct.as_slice(), &x_ct].concat(), shared))
}

fn combine(kem_shared: &[u8], x_shared: &[u8], x_ct: &[u8], x_public: &[u8]) -> [u8; 32] {
    Sha3_256::new()
        .chain_update(kem_shared)
        .chain_update(x_shared)
        .chain_update(x_ct)
        .chain_update(x_public)
        .chain_update(XWING_LABEL)
        .finalize()
        .into()
}

fn box_key(shared: &[u8; 32], to: &Public, context: &str) -> [u8; 32] {
    derive(shared, &format!("xwing-v3/{context}"), &Sha256::digest(to.bytes()))
}

pub fn seal(to: &Public, data: &[u8], context: &str) -> Result<Vec<u8>> {
    let (cipher_text, shared) = encapsulate(to)?;
    let key = box_key(&shared, to, context);
    let boxed = seal_box(&key, data, &format!("xwing-v3/{context}"))?;
    Ok([&[VERSION][..], &cipher_text, &boxed].concat())
}

pub fn derive(secret: &[u8], label: &str, salt: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    Hkdf::<Sha256>::new(Some(salt), secret)
        .expand(format!("{PREFIX}{label}").as_bytes(), &mut out)
        .expect("32 bytes is a valid HKDF length");
    out
}

pub fn seal_box(key: &[u8; 32], data: &[u8], context: &str) -> Result<Vec<u8>> {
    let iv = random::<NONCE>()?;
    let aad = format!("{PREFIX}{context}");
    let sealed = Aes256Gcm::new(key.into())
        .encrypt(
            &iv.into(),
            Payload {
                msg: data,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| Error::BadKey)?;
    Ok([&iv[..], &sealed].concat())
}

pub fn open_box(key: &[u8; 32], boxed: &[u8], context: &str) -> Result<Vec<u8>> {
    if boxed.len() < NONCE + TAG {
        return Err(Error::BadSealed);
    }
    let (iv, data) = boxed.split_at(NONCE);
    let iv: [u8; NONCE] = iv.try_into().map_err(|_| Error::BadSealed)?;
    let aad = format!("{PREFIX}{context}");
    Aes256Gcm::new(key.into())
        .decrypt(
            &iv.into(),
            Payload {
                msg: data,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| Error::BadSealed)
}

pub fn password_key(password: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let params = Params::new(64 * 1024, 3, 1, Some(32)).map_err(|_| Error::BadKey)?;
    let mut out = [0; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|_| Error::BadKey)?;
    Ok(out)
}

pub mod b64 {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn encode(bytes: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(bytes)
    }

    pub fn decode(text: &str) -> Option<Vec<u8>> {
        URL_SAFE_NO_PAD.decode(text).ok()
    }

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        decode(&text).ok_or_else(|| D::Error::custom("invalid base64url"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn round_trip() {
        let keys = Keys::generate().unwrap();
        let sealed = seal(&keys.public, b"vault key", "vault/a").unwrap();
        assert_eq!(sealed.len(), MIN_SEALED + 9);
        assert_eq!(keys.open(&sealed, "vault/a").unwrap(), b"vault key");
        assert!(keys.open(&sealed, "vault/b").is_err());
        let restored = Keys::from_bytes(&keys.to_bytes()).unwrap();
        assert_eq!(restored.public, keys.public);
        assert_eq!(restored.open(&sealed, "vault/a").unwrap(), b"vault key");
        assert!(Keys::generate().unwrap().open(&sealed, "vault/a").is_err());
    }

    #[test]
    fn matches_the_browser() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../innos-core/src/vault/testdata/browser.json"
        ))
        .unwrap();
        let text = |name: &str| fixture[name].as_str().unwrap().to_owned();
        let keys = Keys::from_bytes(&b64::decode(&text("holder_key")).unwrap()).unwrap();
        assert_eq!(keys.public.id(), text("holder_id"));
        assert_eq!(
            keys.decapsulate(&hex(&text("xwing_ct"))).unwrap().to_vec(),
            hex(&text("xwing_ss"))
        );
        let context = format!("innos-vault/{}/holder/{}", text("vault"), text("holder_id"));
        let opened = keys
            .open(&b64::decode(&text("sealed")).unwrap(), &context)
            .unwrap();
        assert_eq!(opened, text("plaintext").as_bytes());
    }

    #[test]
    fn passwords_make_stable_keys() {
        let salt = [7; SALT];
        let key = password_key("correct horse", &salt).unwrap();
        assert_eq!(key, password_key("correct horse", &salt).unwrap());
        assert_ne!(key, password_key("correct horse!", &salt).unwrap());
        let boxed = seal_box(&key, b"ring", "ring").unwrap();
        assert_eq!(open_box(&key, &boxed, "ring").unwrap(), b"ring");
    }
}
