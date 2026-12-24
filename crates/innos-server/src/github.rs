use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, body::Bytes, header};
use serde::Deserialize;
use tokio::time::timeout;

use crate::{cluster::Repository, deploy::GithubTrust, node::Node};
use innos::error::{AppError, Result};

const ISSUER: &str = "https://token.actions.githubusercontent.com";
const KEYS_URL: &str = "https://token.actions.githubusercontent.com/.well-known/jwks";
const FRESH_FOR: Duration = Duration::from_secs(60 * 60);
const REFETCH_AFTER: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 64 * 1024;
const SKEW: u64 = 60;

#[derive(Clone, Deserialize)]
pub struct Key {
    kid: String,
    #[serde(default)]
    kty: String,
    n: String,
    e: String,
}

#[derive(Deserialize)]
struct Keys {
    keys: Vec<Key>,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    exp: u64,
    #[serde(default)]
    nbf: Option<u64>,
    repository: String,
    repository_id: String,
    repository_owner: String,
    repository_owner_id: String,
    #[serde(rename = "ref", default)]
    git_ref: String,
}

static CACHE: Mutex<Option<(Instant, Vec<Key>)>> = Mutex::new(None);

pub fn looks_like(token: &str) -> bool {
    token.starts_with("eyJ") && token.split('.').count() == 3
}

fn refused() -> AppError {
    AppError::Api(StatusCode::UNAUTHORIZED, "invalid_github_token")
}

fn untrusted() -> AppError {
    AppError::Api(StatusCode::FORBIDDEN, "github_not_trusted")
}

pub fn may_deploy(
    repositories: &BTreeMap<String, Repository>,
    project: &str,
    repository: &Repository,
) -> Result<()> {
    if let Some(owner) = repositories.get(project)
        && owner.id != repository.id
    {
        return Err(crate::failed::repository(format!(
            "{project} belongs to the {} repository. To let another one deploy it, run `inn os deploy forget-repository {project}` first.",
            owner.name
        )));
    }
    let other = repositories
        .iter()
        .find(|(name, owner)| owner.id == repository.id && *name != project);
    if let Some((other, _)) = other {
        return Err(crate::failed::repository(format!(
            "The {} repository already deploys {other}. If it was renamed, run `inn os deploy forget-repository {other}` to let it deploy {project} instead. {other} keeps running until you remove it.",
            repository.name
        )));
    }
    Ok(())
}

pub async fn project_for(server: &Node, token: &str) -> Result<(String, Repository)> {
    let deployed = server
        .cluster
        .deploy_state()
        .await
        .and_then(|state| state.deployed)
        .ok_or_else(untrusted)?;
    let trust = crate::deploy::github_trust(deployed.cluster_file()).ok_or_else(untrusted)?;
    let kid = header(token)?.kid;
    let keys = keys(server, &kid).await?;
    let (project, repository) = verify(token, &keys, &trust, innos::now())?;
    may_deploy(&deployed.repositories, &project, &repository)?;
    Ok((project, repository))
}

fn header(token: &str) -> Result<Header> {
    let part = token.split('.').next().ok_or_else(refused)?;
    let bytes = URL_SAFE_NO_PAD.decode(part).map_err(|_| refused())?;
    let header: Header = serde_json::from_slice(&bytes).map_err(|_| refused())?;
    if header.alg != "RS256" {
        return Err(refused());
    }
    Ok(header)
}

async fn keys(server: &Node, kid: &str) -> Result<Vec<Key>> {
    let cached = CACHE.lock().unwrap().clone();
    if let Some((at, keys)) = &cached {
        let has = keys.iter().any(|k| k.kid == kid);
        if (has && at.elapsed() < FRESH_FOR) || (!has && at.elapsed() < REFETCH_AFTER) {
            return Ok(keys.clone());
        }
    }
    match fetch(server).await {
        Ok(keys) => {
            *CACHE.lock().unwrap() = Some((Instant::now(), keys.clone()));
            Ok(keys)
        }
        Err(error) => {
            tracing::warn!(error, "fetching GitHub's signing keys");
            cached
                .map(|(_, keys)| keys)
                .ok_or(AppError::Api(StatusCode::BAD_GATEWAY, "github_unreachable"))
        }
    }
}

async fn fetch(server: &Node) -> std::result::Result<Vec<Key>, String> {
    let request = Request::get(KEYS_URL)
        .header(header::USER_AGENT, "innos")
        .body(Full::new(Bytes::new()))
        .map_err(|e| e.to_string())?;
    let response = timeout(TIMEOUT, server.cloud.http().request(request))
        .await
        .map_err(|_| "timed out".to_owned())?
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("GitHub answered {}", response.status()));
    }
    let body = timeout(
        TIMEOUT,
        Limited::new(response.into_body(), MAX_BODY).collect(),
    )
    .await
    .map_err(|_| "timed out".to_owned())?
    .map_err(|e| e.to_string())?
    .to_bytes();
    let keys: Keys = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok(keys.keys)
}

pub fn verify(
    token: &str,
    keys: &[Key],
    trust: &GithubTrust,
    now: u64,
) -> Result<(String, Repository)> {
    let header = header(token)?;
    let (signed, signature) = token.rsplit_once('.').ok_or_else(refused)?;
    let key = keys
        .iter()
        .find(|k| k.kid == header.kid && (k.kty.is_empty() || k.kty == "RSA"))
        .ok_or_else(refused)?;
    let n = URL_SAFE_NO_PAD.decode(&key.n).map_err(|_| refused())?;
    let e = URL_SAFE_NO_PAD.decode(&key.e).map_err(|_| refused())?;
    let signature = URL_SAFE_NO_PAD.decode(signature).map_err(|_| refused())?;
    RsaPublicKeyComponents { n: &n, e: &e }
        .verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
        .map_err(|_| refused())?;
    let payload = signed.split('.').nth(1).ok_or_else(refused)?;
    let payload = URL_SAFE_NO_PAD.decode(payload).map_err(|_| refused())?;
    let claims: Claims = serde_json::from_slice(&payload).map_err(|_| refused())?;
    let audience = match &claims.aud {
        Audience::One(one) => one == &trust.audience,
        Audience::Many(many) => many.contains(&trust.audience),
    };
    if claims.iss != ISSUER
        || !audience
        || claims.exp + SKEW < now
        || claims.nbf.is_some_and(|nbf| nbf > now + SKEW)
    {
        return Err(refused());
    }
    let owner = &claims.repository_owner;
    let (repo_owner, repo) = claims.repository.split_once('/').ok_or_else(refused)?;
    let trusted = repo_owner.eq_ignore_ascii_case(owner)
        && trust
            .owners
            .values()
            .any(|id| id.to_string() == claims.repository_owner_id)
        && trust
            .branches
            .iter()
            .any(|b| claims.git_ref == format!("refs/heads/{b}"));
    if !trusted {
        return Err(untrusted());
    }
    let project = repo.to_ascii_lowercase();
    if !crate::services::valid_name(&project) {
        return Err(AppError::Api(StatusCode::FORBIDDEN, "invalid_project"));
    }
    let id = claims.repository_id.parse().map_err(|_| refused())?;
    let name = claims.repository;
    Ok((project, Repository { id, name }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::{
        rand::SystemRandom,
        rsa::KeySize,
        signature::{KeyPair, RSA_PKCS1_SHA256, RsaKeyPair},
    };
    use serde_json::json;

    fn trust() -> GithubTrust {
        GithubTrust {
            owners: BTreeMap::from([("acme".to_owned(), 7)]),
            audience: "innos".into(),
            branches: vec!["main".into()],
        }
    }

    fn signer() -> (RsaKeyPair, Key) {
        let pair = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        let parts = aws_lc_rs::rsa::PublicKeyComponents::<Vec<u8>>::from(pair.public_key());
        let key = Key {
            kid: "k1".into(),
            kty: "RSA".into(),
            n: URL_SAFE_NO_PAD.encode(&parts.n),
            e: URL_SAFE_NO_PAD.encode(&parts.e),
        };
        (pair, key)
    }

    fn token(pair: &RsaKeyPair, claims: serde_json::Value) -> String {
        let head = URL_SAFE_NO_PAD.encode(json!({ "alg": "RS256", "kid": "k1" }).to_string());
        let body = URL_SAFE_NO_PAD.encode(claims.to_string());
        let signed = format!("{head}.{body}");
        let mut signature = vec![0; pair.public_modulus_len()];
        pair.sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            signed.as_bytes(),
            &mut signature,
        )
        .unwrap();
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
    }

    fn claims(changes: serde_json::Value) -> serde_json::Value {
        let mut claims = json!({
            "iss": ISSUER, "aud": "innos", "exp": 2000, "nbf": 900,
            "repository": "acme/Shop", "repository_id": "42", "repository_owner": "acme", "repository_owner_id": "7",
            "ref": "refs/heads/main",
        });
        for (k, v) in changes.as_object().unwrap() {
            claims[k] = v.clone();
        }
        claims
    }

    #[test]
    fn a_project_belongs_to_the_repository_that_first_deployed_it() {
        let repository = |id, name: &str| Repository {
            id,
            name: name.into(),
        };
        let owners = BTreeMap::from([("shop".to_owned(), repository(42, "acme/shop"))]);
        let refused = |project: &str, by: Repository| match may_deploy(&owners, project, &by) {
            Err(AppError::Failed { code, detail, .. }) => {
                assert_eq!(code, "wrong_repository");
                Some(detail)
            }
            Err(other) => panic!("{other:?}"),
            Ok(()) => None,
        };
        assert_eq!(refused("shop", repository(42, "acme/shop")), None);
        assert_eq!(refused("shop", repository(42, "renamed/shop")), None);
        assert_eq!(refused("blog", repository(7, "acme/blog")), None);
        let taken = refused("shop", repository(7, "other/shop")).unwrap();
        assert!(taken.contains("belongs to the acme/shop repository"), "{taken}");
        let renamed = refused("store", repository(42, "acme/store")).unwrap();
        assert!(renamed.contains("forget-repository shop"), "{renamed}");
    }

    #[test]
    fn a_trusted_repository_deploys_the_project_named_after_it() {
        let (pair, key) = signer();
        let keys = [key];
        let ok = |changes| verify(&token(&pair, claims(changes)), &keys, &trust(), 1000);
        let shop = Repository {
            id: 42,
            name: "acme/Shop".into(),
        };
        assert_eq!(ok(json!({})).unwrap(), ("shop".to_owned(), shop));
        assert!(matches!(
            ok(
                json!({ "repository_owner": "other", "repository": "other/shop", "repository_owner_id": "8" })
            ),
            Err(AppError::Api(_, "github_not_trusted"))
        ));
        assert!(matches!(
            ok(json!({ "repository_owner_id": "8" })),
            Err(AppError::Api(_, "github_not_trusted"))
        ));
        assert_eq!(
            ok(json!({ "repository_owner": "renamed", "repository": "renamed/shop" }))
                .unwrap()
                .0,
            "shop"
        );
        assert!(matches!(
            ok(json!({ "ref": "refs/heads/feature" })),
            Err(AppError::Api(_, "github_not_trusted"))
        ));
        assert!(matches!(
            ok(json!({ "repository": "other/shop" })),
            Err(AppError::Api(_, "github_not_trusted"))
        ));
        assert!(matches!(
            ok(json!({ "aud": "someone-else" })),
            Err(AppError::Api(_, "invalid_github_token"))
        ));
        assert!(matches!(
            ok(json!({ "iss": "https://example.com" })),
            Err(AppError::Api(_, "invalid_github_token"))
        ));
        assert!(matches!(
            ok(json!({ "exp": 100 })),
            Err(AppError::Api(_, "invalid_github_token"))
        ));
        let (other, _) = signer();
        let forged = token(&other, claims(json!({})));
        assert!(matches!(
            verify(&forged, &keys, &trust(), 1000),
            Err(AppError::Api(_, "invalid_github_token"))
        ));
    }
}
