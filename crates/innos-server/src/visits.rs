use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use aws_lc_rs::{
    constant_time, digest, rand,
    signature::{ML_DSA_65, UnparsedPublicKey},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use uuid::Uuid;

use innos::{
    auth::{ADMIN, STANDARD},
    error::{AppError, Result},
};

use crate::store::Link;

const ALG: &str = "ML-DSA-65";
const TYP: &str = "visit+jwt";
const LEEWAY: i64 = 30;
const REFRESH: Duration = Duration::from_secs(600);

pub fn random() -> Result<String> {
    let mut bytes = [0; 32];
    rand::fill(&mut bytes).map_err(AppError::internal)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn sha256(value: &str) -> Vec<u8> {
    digest::digest(&digest::SHA256, value.as_bytes())
        .as_ref()
        .to_vec()
}

pub fn nonce(secret: &str) -> String {
    URL_SAFE_NO_PAD.encode(sha256(secret))
}

pub struct Visitor {
    pub account_id: String,
    pub email: Option<String>,
    pub username: Option<String>,
    pub auth_at: Option<i64>,
    pub access: Option<String>,
    pub roles: Option<Vec<Uuid>>,
    pub purpose: Option<String>,
}

#[derive(Default)]
pub struct Keys {
    keys: Mutex<HashMap<String, Vec<u8>>>,
    fetched: Mutex<Option<Instant>>,
}

impl Keys {
    pub fn stale(&self) -> bool {
        let mut fetched = self.fetched.lock().unwrap();
        if fetched.is_some_and(|at| at.elapsed() < REFRESH) {
            return false;
        }
        *fetched = Some(Instant::now());
        true
    }

    pub fn replace(&self, jwks: &Value) {
        let keys = jwks["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|key| key["kty"] == "AKP" && key["alg"] == ALG)
            .filter_map(|key| {
                let kid = key["kid"].as_str()?.to_owned();
                let public = URL_SAFE_NO_PAD.decode(key["pub"].as_str()?).ok()?;
                Some((kid, public))
            })
            .collect();
        *self.keys.lock().unwrap() = keys;
    }

    pub fn visitor(
        &self,
        token: &str,
        issuer: &str,
        host: &str,
        link: &Link,
        secret: &str,
    ) -> Option<Visitor> {
        let claims = self.claims(token)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let valid = claims["iss"] == issuer
            && claims["aud"] == host
            && claims["exp"]
                .as_i64()
                .is_some_and(|exp| exp + LEEWAY >= now)
            && claims["server"] == link.server_id.as_str()
            && claims["nonce"].as_str().is_some_and(|value| {
                constant_time::verify_slices_are_equal(value.as_bytes(), nonce(secret).as_bytes())
                    .is_ok()
            });
        if !valid {
            return None;
        }
        Some(Visitor {
            account_id: claims["sub"].as_str()?.to_owned(),
            email: claims["email"].as_str().map(str::to_lowercase),
            username: claims["username"].as_str().map(str::to_owned),
            auth_at: claims["auth_time"].as_i64(),
            access: claims["access"]
                .as_str()
                .filter(|access| [ADMIN, STANDARD].contains(access))
                .map(str::to_owned),
            roles: claims["roles"]
                .as_array()
                .map(|roles| roles.iter().filter_map(|role| role.as_str()?.parse().ok()).collect()),
            purpose: claims["purpose"].as_str().map(str::to_owned),
        })
    }

    fn claims(&self, token: &str) -> Option<Value> {
        let decode = |part: &str| URL_SAFE_NO_PAD.decode(part).ok();
        let mut parts = token.split('.');
        let (header, payload, signature) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let head: Value = serde_json::from_slice(&decode(header)?).ok()?;
        if head["alg"] != ALG || head["typ"] != TYP || head.get("crit").is_some() {
            return None;
        }
        let public = self
            .keys
            .lock()
            .unwrap()
            .get(head["kid"].as_str()?)?
            .clone();
        UnparsedPublicKey::new(&ML_DSA_65, &public)
            .verify(
                format!("{header}.{payload}").as_bytes(),
                &decode(signature)?,
            )
            .ok()?;
        serde_json::from_slice(&decode(payload)?).ok()
    }
}
