use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    agreement::{self, UnparsedPublicKey, X25519},
    digest::{SHA3_256, SHA256, digest},
    encoding::AsBigEndian,
    hkdf::{HKDF_SHA256, KeyType, Salt},
    kem::{Ciphertext, DecapsulationKey, EncapsulationKey, ML_KEM_768},
    rand,
};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

const PREFIX: &str = "innatical-id/v1/";
const VERSION: u8 = 3;
const XWING_LABEL: &[u8] = b"\\.//^\\";
const KEM_PUBLIC: usize = 1184;
const KEM_SECRET: usize = 2400;
const KEM_CIPHERTEXT: usize = 1088;
const X25519_LEN: usize = 32;
pub const PUBLIC: usize = KEM_PUBLIC + X25519_LEN;
const CIPHERTEXT: usize = KEM_CIPHERTEXT + X25519_LEN;
const TAG: usize = 16;
pub const MIN_SEALED: usize = 1 + CIPHERTEXT + NONCE_LEN + TAG;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Public(#[serde(with = "b64")] Vec<u8>);

impl Public {
    pub fn new(key: Vec<u8>) -> Result<Self> {
        if key.len() != PUBLIC {
            return Err(AppError::Api(
                axum::http::StatusCode::BAD_REQUEST,
                "invalid_public_key",
            ));
        }
        Ok(Self(key))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn id(&self) -> String {
        b64::encode(&digest(&SHA256, &self.0).as_ref()[..16])
    }

    fn kem(&self) -> &[u8] {
        &self.0[..KEM_PUBLIC]
    }

    fn x25519(&self) -> &[u8] {
        &self.0[KEM_PUBLIC..]
    }
}

pub struct Keys {
    kem: DecapsulationKey,
    x25519: agreement::PrivateKey,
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
        let kem = DecapsulationKey::generate(&ML_KEM_768).map_err(AppError::internal)?;
        let x25519 = agreement::PrivateKey::generate(&X25519).map_err(AppError::internal)?;
        let kem_public = kem
            .encapsulation_key()
            .and_then(|key| key.key_bytes())
            .map_err(AppError::internal)?;
        let x_public = x25519.compute_public_key().map_err(AppError::internal)?;
        let public = Public::new([kem_public.as_ref(), x_public.as_ref()].concat())?;
        Ok(Self {
            kem,
            x25519,
            public,
        })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let x25519: aws_lc_rs::encoding::Curve25519SeedBin =
            self.x25519.as_be_bytes().map_err(AppError::internal)?;
        let stored = Stored {
            kem: self
                .kem
                .key_bytes()
                .map_err(AppError::internal)?
                .as_ref()
                .to_vec(),
            x25519: x25519.as_ref().to_vec(),
            public: self.public.clone(),
        };
        serde_json::to_vec(&stored).map_err(AppError::internal)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let stored: Stored = serde_json::from_slice(bytes).map_err(AppError::internal)?;
        if stored.kem.len() != KEM_SECRET {
            return Err(AppError::internal("bad vault key"));
        }
        let kem = DecapsulationKey::new(&ML_KEM_768, &stored.kem).map_err(AppError::internal)?;
        let x25519 = agreement::PrivateKey::from_private_key(&X25519, &stored.x25519)
            .map_err(AppError::internal)?;
        let x_public = x25519.compute_public_key().map_err(AppError::internal)?;
        let public = Public::new(stored.public.0)?;
        if public.x25519() != x_public.as_ref() {
            return Err(AppError::internal("vault key doesn't match its public key"));
        }
        Ok(Self {
            kem,
            x25519,
            public,
        })
    }

    fn decapsulate(&self, cipher_text: &[u8]) -> Result<[u8; 32]> {
        let (kem_ct, x_ct) = cipher_text.split_at(KEM_CIPHERTEXT);
        let kem_shared = self
            .kem
            .decapsulate(Ciphertext::from(kem_ct))
            .map_err(|_| bad_sealed())?;
        let x_shared = x25519(&self.x25519, x_ct)?;
        Ok(combine(
            kem_shared.as_ref(),
            &x_shared,
            x_ct,
            self.public.x25519(),
        ))
    }

    pub fn open(&self, sealed: &[u8], context: &str) -> Result<Vec<u8>> {
        if sealed.len() < MIN_SEALED || sealed[0] != VERSION {
            return Err(bad_sealed());
        }
        let cipher_text = &sealed[1..1 + CIPHERTEXT];
        let shared = self.decapsulate(cipher_text)?;
        let key = box_key(&shared, &self.public, context)?;
        open_box(
            &key,
            &sealed[1 + CIPHERTEXT..],
            &format!("xwing-v3/{context}"),
        )
    }
}

fn encapsulate(to: &Public) -> Result<(Vec<u8>, [u8; 32])> {
    let (kem_ct, kem_shared) = EncapsulationKey::new(&ML_KEM_768, to.kem())
        .map_err(|_| bad_public())?
        .encapsulate()
        .map_err(AppError::internal)?;
    let ephemeral = agreement::PrivateKey::generate(&X25519).map_err(AppError::internal)?;
    let x_ct = ephemeral.compute_public_key().map_err(AppError::internal)?;
    let x_shared = x25519(&ephemeral, to.x25519())?;
    let shared = combine(kem_shared.as_ref(), &x_shared, x_ct.as_ref(), to.x25519());
    Ok(([kem_ct.as_ref(), x_ct.as_ref()].concat(), shared))
}

fn combine(kem_shared: &[u8], x_shared: &[u8], x_ct: &[u8], x_public: &[u8]) -> [u8; 32] {
    let hash = digest(
        &SHA3_256,
        &[kem_shared, x_shared, x_ct, x_public, XWING_LABEL].concat(),
    );
    hash.as_ref().try_into().expect("SHA3-256 is 32 bytes")
}

fn x25519(private: &agreement::PrivateKey, public: &[u8]) -> Result<Vec<u8>> {
    agreement::agree(
        private,
        UnparsedPublicKey::new(&X25519, public),
        bad_sealed(),
        |shared| Ok(shared.to_vec()),
    )
}

fn box_key(shared: &[u8; 32], to: &Public, context: &str) -> Result<[u8; 32]> {
    derive(
        shared,
        &format!("xwing-v3/{context}"),
        digest(&SHA256, to.bytes()).as_ref(),
    )
}

pub fn seal(to: &Public, data: &[u8], context: &str) -> Result<Vec<u8>> {
    let (cipher_text, shared) = encapsulate(to)?;
    let key = box_key(&shared, to, context)?;
    let boxed = seal_box(&key, data, &format!("xwing-v3/{context}"))?;
    Ok([&[VERSION][..], &cipher_text, &boxed].concat())
}

fn bad_sealed() -> AppError {
    AppError::Api(axum::http::StatusCode::BAD_REQUEST, "invalid_sealed_key")
}

fn bad_public() -> AppError {
    AppError::Api(axum::http::StatusCode::BAD_REQUEST, "invalid_public_key")
}

struct Len(usize);

impl KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

pub fn derive(secret: &[u8], label: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let info = format!("{PREFIX}{label}");
    let info = [info.as_bytes()];
    let mut out = [0; 32];
    Salt::new(HKDF_SHA256, salt)
        .extract(secret)
        .expand(&info, Len(32))
        .and_then(|okm| okm.fill(&mut out))
        .map_err(AppError::internal)?;
    Ok(out)
}

pub fn seal_box(key: &[u8; 32], data: &[u8], context: &str) -> Result<Vec<u8>> {
    let mut iv = [0; NONCE_LEN];
    rand::fill(&mut iv).map_err(AppError::internal)?;
    let aad = format!("{PREFIX}{context}");
    let mut buffer = data.to_vec();
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(AppError::internal)?)
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(iv),
            Aad::from(aad.as_bytes()),
            &mut buffer,
        )
        .map_err(AppError::internal)?;
    Ok([&iv[..], &buffer].concat())
}

pub fn open_box(key: &[u8; 32], boxed: &[u8], context: &str) -> Result<Vec<u8>> {
    if boxed.len() < NONCE_LEN + TAG {
        return Err(bad_sealed());
    }
    let (iv, data) = boxed.split_at(NONCE_LEN);
    let nonce = Nonce::try_assume_unique_for_key(iv).map_err(|_| bad_sealed())?;
    let aad = format!("{PREFIX}{context}");
    let mut buffer = data.to_vec();
    let plain = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(AppError::internal)?)
        .open_in_place(nonce, Aad::from(aad.as_bytes()), &mut buffer)
        .map_err(|_| bad_sealed())?;
    Ok(plain.to_vec())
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

    pub mod option {
        use serde::{Deserialize, Deserializer, Serializer, de::Error};

        pub fn serialize<S: Serializer>(
            bytes: &Option<Vec<u8>>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match bytes {
                Some(bytes) => serializer.serialize_some(&super::encode(bytes)),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<Vec<u8>>, D::Error> {
            Option::<String>::deserialize(deserializer)?
                .map(|text| super::decode(&text).ok_or_else(|| D::Error::custom("invalid base64url")))
                .transpose()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let keys = Keys::generate().unwrap();
        let sealed = seal(&keys.public, b"vault key", "vault/a").unwrap();
        assert_eq!(sealed.len(), MIN_SEALED + 9);
        assert_eq!(keys.open(&sealed, "vault/a").unwrap(), b"vault key");
        assert!(keys.open(&sealed, "vault/b").is_err());
        let restored = Keys::from_bytes(&keys.to_bytes().unwrap()).unwrap();
        assert_eq!(restored.public, keys.public);
        assert_eq!(restored.open(&sealed, "vault/a").unwrap(), b"vault key");
        let other = Keys::generate().unwrap();
        assert!(other.open(&sealed, "vault/a").is_err());
    }

    #[test]
    fn matches_the_app() {
        let ours = Keys::generate().unwrap();
        let theirs = innos_seal::Keys::generate().unwrap();
        let to_them = Public::new(theirs.public.bytes().to_vec()).unwrap();
        let sealed = seal(&to_them, b"to the app", "ctx").unwrap();
        assert_eq!(theirs.open(&sealed, "ctx").unwrap(), b"to the app");
        let to_us = innos_seal::Public::new(ours.public.bytes().to_vec()).unwrap();
        let sealed = innos_seal::seal(&to_us, b"to the server", "ctx").unwrap();
        assert_eq!(ours.open(&sealed, "ctx").unwrap(), b"to the server");
        let restored = Keys::from_bytes(&theirs.to_bytes()).unwrap();
        assert_eq!(restored.public.bytes(), theirs.public.bytes());
        let key = [9; 32];
        let boxed = innos_seal::seal_box(&key, b"box", "c").unwrap();
        assert_eq!(open_box(&key, &boxed, "c").unwrap(), b"box");
        assert_eq!(derive(b"s", "l", b"salt").unwrap(), innos_seal::derive(b"s", "l", b"salt"));
        assert_eq!(
            crate::vault::locked::wrap_context("v", "p"),
            innos_seal::context::wrap("v", "p")
        );
    }

    #[test]
    fn matches_the_browser() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("testdata/browser.json")).unwrap();
        let text = |name: &str| fixture[name].as_str().unwrap();
        let hex = |name: &str| {
            let s = text(name);
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect::<Vec<u8>>()
        };
        let keys = Keys::from_bytes(&b64::decode(text("holder_key")).unwrap()).unwrap();
        assert_eq!(keys.public.id(), text("holder_id"));
        assert_eq!(
            keys.decapsulate(&hex("xwing_ct")).unwrap().to_vec(),
            hex("xwing_ss")
        );
        let context = crate::vault::holder_context(text("vault"), text("holder_id"));
        let opened = keys
            .open(&b64::decode(text("sealed")).unwrap(), &context)
            .unwrap();
        assert_eq!(opened, text("plaintext").as_bytes());
    }
}
