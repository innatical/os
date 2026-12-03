use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use aws_lc_rs::{constant_time, digest, rand};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    error::{AppError, Result},
    store::Link,
};

const TYP: &str = "visit+jwt";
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

#[derive(Deserialize)]
struct Claims {
    sub: String,
    server: String,
    nonce: String,
}

#[derive(Default)]
pub struct Keys {
    keys: Mutex<HashMap<String, DecodingKey>>,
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
            .filter_map(|key| {
                let kid = key["kid"].as_str()?.to_owned();
                let x = key["x"].as_str()?;
                Some((kid, DecodingKey::from_ed_components(x).ok()?))
            })
            .collect();
        *self.keys.lock().unwrap() = keys;
    }

    pub fn allows(&self, token: &str, issuer: &str, host: &str, link: &Link, secret: &str) -> bool {
        let Ok(header) = jsonwebtoken::decode_header(token) else {
            return false;
        };
        if header.typ.as_deref() != Some(TYP) {
            return false;
        }
        let key = header
            .kid
            .and_then(|kid| self.keys.lock().unwrap().get(&kid).cloned());
        let Some(key) = key else {
            return false;
        };
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_issuer(&[issuer]);
        validation.set_audience(&[host]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.leeway = 30;
        jsonwebtoken::decode::<Claims>(token, &key, &validation).is_ok_and(|data| {
            data.claims.server == link.server_id
                && data.claims.sub == link.account_id
                && constant_time::verify_slices_are_equal(
                    data.claims.nonce.as_bytes(),
                    nonce(secret).as_bytes(),
                )
                .is_ok()
        })
    }
}
