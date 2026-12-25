use std::{
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use aws_lc_rs::{
    encoding::AsDer,
    rand::SystemRandom,
    rsa::{KeySize, PublicKeyComponents},
    signature::{KeyPair, RSA_PKCS1_SHA256, RsaKeyPair},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    deploy::{Container, Spec, identity::Identity},
    kept,
    node::Hosted,
    visits::sha256,
};
use innos::error::{AppError, Result};

pub const KEYS: &str = "INNOS_IDENTITY_KEYS";
pub const CONFIG_PATH: &str = "/.well-known/openid-configuration";
pub const KEYS_PATH: &str = "/.well-known/jwks.json";
const DAY: u64 = 24 * 60 * 60;
const NEW_KEY_EVERY: u64 = 90 * DAY;
/// How long clouds may go on using the keys they fetched before.
const SETTLES: u64 = DAY;
const LASTS: u64 = 60 * 60;
const FRESH_FOR: Duration = Duration::from_secs(20 * 60);
/// How long a new key or deploy may take to reach this server.
const SPREADS: Duration = Duration::from_secs(15);

#[derive(Clone, Serialize, Deserialize)]
struct Signer {
    made: u64,
    key: String,
}

impl Signer {
    fn new(now: u64) -> Result<Self> {
        let pair = RsaKeyPair::generate(KeySize::Rsa2048).map_err(AppError::internal)?;
        let der: aws_lc_rs::encoding::Pkcs8V1Der = pair.as_der().map_err(AppError::internal)?;
        Ok(Self { made: now, key: URL_SAFE_NO_PAD.encode(der.as_ref()) })
    }

    fn pair(&self) -> Result<RsaKeyPair> {
        let der = URL_SAFE_NO_PAD.decode(&self.key).map_err(AppError::internal)?;
        RsaKeyPair::from_pkcs8(&der).map_err(AppError::internal)
    }
}

fn read(text: &str) -> Result<Vec<Signer>> {
    serde_json::from_str(text).map_err(AppError::internal)
}

/// The newest key that every cloud has had time to fetch.
fn signing(keys: &[Signer], now: u64) -> usize {
    keys.iter().rposition(|key| key.made + SETTLES <= now).unwrap_or(0)
}

/// The keys to keep from now on, if that's different.
fn rotated(mut keys: Vec<Signer>, now: u64) -> Result<Option<Vec<Signer>>> {
    let before = keys.len();
    let used = signing(&keys, now);
    if keys.get(used).is_some_and(|key| key.made + 2 * SETTLES <= now) {
        keys.drain(..used);
    }
    let dropped = keys.len() != before;
    let due = keys.last().is_none_or(|key| key.made + NEW_KEY_EVERY <= now);
    if due {
        keys.push(Signer::new(now)?);
    }
    Ok((due || dropped).then_some(keys))
}

/// The leader makes the keys that sign services' tokens, and replaces them. Deleting them from the server vault starts over.
pub async fn set_up(server: &Hosted) -> Result<()> {
    let had = server.vaults.server_secret(KEYS).await?;
    let keys = had.as_deref().map(read).transpose()?.unwrap_or_default();
    if let Some(keys) = rotated(keys, innos::now())? {
        let text = serde_json::to_string(&keys).map_err(AppError::internal)?;
        crate::offsite::set_secret(server, KEYS, &text).await?;
        tracing::info!("made a key for services to prove who they are");
    }
    Ok(())
}

fn public(pair: &RsaKeyPair) -> (String, Value) {
    let parts = PublicKeyComponents::<Vec<u8>>::from(pair.public_key());
    let n = URL_SAFE_NO_PAD.encode(&parts.n);
    let id = URL_SAFE_NO_PAD.encode(&sha256(&n)[..12]);
    let key = json!({
        "kty": "RSA",
        "use": "sig",
        "alg": "RS256",
        "kid": id,
        "n": n,
        "e": URL_SAFE_NO_PAD.encode(&parts.e),
    });
    (id, key)
}

/// What the domain in [identity] answers with, so that clouds can check tokens.
#[derive(Clone, Debug, PartialEq)]
pub struct Published {
    pub domain: String,
    from: String,
    config: String,
    keys: String,
}

impl Published {
    fn new(domain: &str, from: &str) -> Result<Self> {
        let keys: Result<Vec<Value>> = read(from)?.iter().map(|key| Ok(public(&key.pair()?).1)).collect();
        let issuer = format!("https://{domain}");
        Ok(Self {
            domain: domain.to_owned(),
            from: from.to_owned(),
            config: json!({
                "issuer": issuer,
                "jwks_uri": format!("{issuer}{KEYS_PATH}"),
                "response_types_supported": ["id_token"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"],
                "claims_supported": ["iss", "sub", "aud", "exp", "iat", "nbf", "project", "service"],
            })
            .to_string(),
            keys: json!({ "keys": keys? }).to_string(),
        })
    }

    pub fn answer(&self, path: &str) -> Option<&str> {
        match path {
            CONFIG_PATH => Some(&self.config),
            KEYS_PATH => Some(&self.keys),
            _ => None,
        }
    }
}

pub async fn published(server: &Hosted, spec: &Spec, before: Option<&Published>) -> Option<Published> {
    let domain = spec.identity.as_ref()?;
    let Ok(Some(text)) = server.vaults.server_secret(KEYS).await else {
        return before.filter(|before| before.domain == *domain).cloned();
    };
    if let Some(before) = before.filter(|before| before.domain == *domain && before.from == text) {
        return Some(before.clone());
    }
    Published::new(domain, &text).inspect_err(|error| tracing::warn!(%error, "reading the keys for services' tokens")).ok()
}

fn token(keys: &[Signer], domain: &str, spec: &Spec, name: &str, audience: &str, now: u64) -> Result<String> {
    let pair = keys.get(signing(keys, now)).ok_or_else(|| AppError::internal("there's no key for services' tokens"))?.pair()?;
    let header = json!({ "alg": "RS256", "typ": "JWT", "kid": public(&pair).0 });
    let claims = json!({
        "iss": format!("https://{domain}"),
        "sub": spec.subject(name),
        "aud": audience,
        "iat": now,
        "nbf": now.saturating_sub(60),
        "exp": now + LASTS,
        "project": spec.project_of(spec.known_as(name)),
        "service": spec.short(spec.known_as(name)),
    });
    let signed = format!("{}.{}", URL_SAFE_NO_PAD.encode(header.to_string()), URL_SAFE_NO_PAD.encode(claims.to_string()));
    let mut signature = vec![0; pair.public_modulus_len()];
    pair.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), signed.as_bytes(), &mut signature).map_err(AppError::internal)?;
    Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

pub fn folder(service: &str) -> PathBuf {
    kept::place(service, "identity")
}

fn replace(folder: &Path, name: &str, text: &str) -> io::Result<()> {
    let new = folder.join(format!(".{name}"));
    std::fs::write(&new, text)?;
    std::fs::set_permissions(&new, PermissionsExt::from_mode(0o444))?;
    std::fs::rename(new, folder.join(name))
}

/// Writes a service's tokens, before its containers start and again long before they run out.
pub async fn hold(server: &Hosted, name: &str, container: &Container) -> Result<()> {
    let Some(identity) = &container.identity else {
        return Ok(());
    };
    let started = Instant::now();
    while let Err(error) = sign(server, name, identity).await {
        if started.elapsed() >= SPREADS {
            return Err(error);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(())
}

async fn sign(server: &Hosted, name: &str, identity: &Identity) -> Result<()> {
    let reading = server.cluster.deploy_reading().await;
    let known = reading.spec().filter(|spec| spec.services.contains_key(name) || spec.jobs.contains_key(name));
    let Some((spec, domain)) = known.and_then(|spec| Some((spec, spec.identity.as_ref()?))) else {
        return Err(AppError::internal(format!("this server doesn't know {name} yet")));
    };
    let keys = server.vaults.server_secret(KEYS).await?;
    let keys = read(&keys.ok_or_else(|| AppError::internal("the key for services' tokens isn't ready"))?)?;
    let folder = folder(name);
    kept::private_folder(&kept::place(name, ""))?;
    std::fs::create_dir_all(&folder)?;
    std::fs::set_permissions(&folder, PermissionsExt::from_mode(0o755))?;
    for (file, audience) in identity.tokens() {
        replace(&folder, file, &token(&keys, domain, spec, name, &audience, innos::now())?)?;
    }
    if let Some(text) = identity.google_file() {
        replace(&folder, "google.json", &text)?;
    }
    Ok(())
}

/// Whether a service's tokens are gone, or old enough to replace.
pub fn state(name: &str, container: &Container) -> Option<(bool, bool)> {
    let identity = container.identity.as_ref()?;
    let ages: Vec<Option<Duration>> = identity
        .tokens()
        .into_iter()
        .map(|(file, _)| std::fs::metadata(folder(name).join(file)).ok()?.modified().ok()?.elapsed().ok())
        .collect();
    let missing = ages.iter().any(Option::is_none);
    Some((missing, ages.into_iter().flatten().any(|age| age >= FRESH_FOR)))
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};

    use super::*;
    use crate::deploy::parse_toml;

    #[test]
    fn a_new_key_waits_until_clouds_know_it() {
        let start = 1_000 * DAY;
        let keys = rotated(Vec::new(), start).unwrap().unwrap();
        assert_eq!((keys.len(), signing(&keys, start)), (1, 0));
        assert!(rotated(keys.clone(), start + 89 * DAY).unwrap().is_none());

        let due = start + 90 * DAY;
        let two = rotated(keys, due).unwrap().unwrap();
        assert_eq!((two.len(), signing(&two, due), signing(&two, due + DAY)), (2, 0, 1));
        assert!(rotated(two.clone(), due + DAY).unwrap().is_none());
        let one = rotated(two, due + 2 * DAY).unwrap().unwrap();
        assert_eq!((one.len(), one[0].made), (1, due));
    }

    #[test]
    fn clouds_can_check_a_token_with_the_published_keys() {
        let now = 1_000 * DAY;
        let keys = rotated(Vec::new(), now).unwrap().unwrap();
        let published = Published::new("id.example.com", &serde_json::to_string(&keys).unwrap()).unwrap();
        let config: Value = serde_json::from_str(published.answer(CONFIG_PATH).unwrap()).unwrap();
        assert_eq!(config["issuer"], "https://id.example.com");
        assert_eq!(config["jwks_uri"], "https://id.example.com/.well-known/jwks.json");
        assert!(published.answer("/").is_none());

        let spec = parse_toml("[services.web]\nimage = 'a'\nport = 80\n").unwrap();
        let token = token(&keys, "id.example.com", &spec, "web", "sts.amazonaws.com", now).unwrap();
        let (signed, signature) = token.rsplit_once('.').unwrap();
        let (header, claims) = signed.split_once('.').unwrap();
        let part = |text: &str| -> Value { serde_json::from_slice(&URL_SAFE_NO_PAD.decode(text).unwrap()).unwrap() };
        assert_eq!((&part(claims)["sub"], &part(claims)["aud"]), (&json!("cluster:web"), &json!("sts.amazonaws.com")));
        let set: Value = serde_json::from_str(published.answer(KEYS_PATH).unwrap()).unwrap();
        let key = &set["keys"][0];
        assert_eq!(key["kid"], part(header)["kid"]);
        assert!(!set.to_string().contains(&keys[0].key));
        let bytes = |name: &str| URL_SAFE_NO_PAD.decode(key[name].as_str().unwrap()).unwrap();
        RsaPublicKeyComponents { n: bytes("n"), e: bytes("e") }
            .verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &URL_SAFE_NO_PAD.decode(signature).unwrap())
            .unwrap();
    }
}
