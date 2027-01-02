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

use crate::{
    cluster::{Commit, Repository},
    deploy::{GithubTrust, environments, git::valid_commit, previews, run::Reason},
    node::Node,
};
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
    #[serde(default)]
    sha: Option<String>,
    #[serde(default)]
    actor: Option<String>,
}

/// Which commit GitHub says a workflow runs for, and who started it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Push {
    commit: Option<String>,
    actor: Option<String>,
}

/// What a workflow says about the commit it deploys.
#[derive(Deserialize)]
pub struct Described {
    id: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    author: String,
}

fn one_line(text: &str, most: usize) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(line.chars().filter(|c| !c.is_control()).take(most).collect())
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
    let main = base(project, repository);
    let other = repositories
        .iter()
        .find(|(name, owner)| owner.id == repository.id && base(name, owner) != main);
    if let Some((other, _)) = other {
        return Err(crate::failed::repository(format!(
            "The {} repository already deploys {other}. If it was renamed, run `inn os deploy forget-repository {other}` to let it deploy {project} instead. {other} keeps running until you remove it.",
            repository.name
        )));
    }
    Ok(())
}

fn base<'a>(project: &'a str, repository: &Repository) -> &'a str {
    repository
        .environment
        .as_deref()
        .and_then(|environment| environments::base(project, environment))
        .unwrap_or(project)
}

/// What a workflow runs for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum From {
    Branch(String),
    Pull(u64),
}

impl From {
    fn read(git_ref: &str) -> Option<Self> {
        if let Some(branch) = git_ref.strip_prefix("refs/heads/") {
            return Some(Self::Branch(branch.to_owned()));
        }
        let number = git_ref.strip_prefix("refs/pull/")?.strip_suffix("/merge")?;
        number.parse().ok().map(Self::Pull)
    }
}

#[derive(Clone, Debug)]
pub struct Workflow {
    pub project: String,
    pub repository: Repository,
    from: From,
    push: Push,
    trust: GithubTrust,
    repositories: BTreeMap<String, Repository>,
}

impl Workflow {
    /// What its deploy is about. GitHub vouches for a branch's commit, so words about any other one don't count.
    pub fn reason(&self, described: Option<Described>) -> Reason {
        let pull = matches!(self.from, From::Pull(_));
        let described = described
            .filter(|told| valid_commit(&told.id) && (pull || self.push.commit.as_ref() == Some(&told.id)));
        let id = match &described {
            Some(told) => Some(told.id.clone()),
            None => self.push.commit.clone().filter(|_| !pull),
        };
        // Anyone can open a pull request in someone else's name, so its author is whoever GitHub says it is.
        let author = described.as_ref().filter(|_| !pull).and_then(|told| one_line(&told.author, 100));
        Reason {
            title: described.and_then(|told| one_line(&told.message, 200)),
            author: author.or_else(|| self.push.actor.clone()),
            commit: id.map(|id| Commit { id, repository: self.repository.name.clone() }),
            rollback_of: None,
        }
    }

    pub fn may(&self, project: &str) -> Result<Repository> {
        let environment = match project.strip_prefix(&self.project) {
            Some("") => None,
            Some(rest) => match rest.strip_prefix('-') {
                Some(environment) if !environment.is_empty() => Some(environment.to_owned()),
                _ => return Err(wrong_project()),
            },
            None => return Err(wrong_project()),
        };
        let trusted = match &self.from {
            From::Branch(branch) => self.trust.branches_for(environment.as_deref()).contains(branch),
            // Anyone who can open a pull request writes what its workflow does, so it only gets its own preview.
            From::Pull(number) => environment == Some(previews::environment(*number)),
        };
        if !trusted {
            return Err(untrusted());
        }
        let repository = Repository {
            environment,
            ..self.repository.clone()
        };
        may_deploy(&self.repositories, project, &repository)?;
        Ok(repository)
    }
}

pub fn wrong_project() -> AppError {
    AppError::Api(StatusCode::FORBIDDEN, "wrong_project")
}

pub async fn workflow(server: &Node, token: &str) -> Result<Workflow> {
    let deployed = server
        .cluster
        .deploy_state()
        .await
        .and_then(|state| state.deployed)
        .ok_or_else(untrusted)?;
    let trust = crate::deploy::github_trust(deployed.cluster_file()).ok_or_else(untrusted)?;
    let kid = header(token)?.kid;
    let keys = keys(server, &kid).await?;
    let (project, repository, from, push) = verify(token, &keys, &trust, innos::now())?;
    let previews = previews::rules(deployed.cluster_file());
    if matches!(from, From::Pull(_)) && previews.is_none_or(|rules| !rules.projects.contains(&project)) {
        return Err(untrusted());
    }
    Ok(Workflow {
        project,
        repository,
        from,
        push,
        trust,
        repositories: deployed.repositories,
    })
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
) -> Result<(String, Repository, From, Push)> {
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
            .any(|id| id.to_string() == claims.repository_owner_id);
    let from = From::read(&claims.git_ref)
        .filter(|from| match from {
            From::Branch(branch) => {
                let mut every = trust.environments.values().chain([&trust.branches]);
                trusted && every.any(|branches| branches.contains(branch))
            }
            From::Pull(_) => trusted,
        })
        .ok_or_else(untrusted)?;
    let project = repo.to_ascii_lowercase();
    if !crate::services::valid_name(&project) {
        return Err(AppError::Api(StatusCode::FORBIDDEN, "invalid_project"));
    }
    let id = claims.repository_id.parse().map_err(|_| refused())?;
    let repository = Repository {
        id,
        name: claims.repository,
        environment: None,
    };
    let push = Push {
        commit: claims.sha.filter(|sha| valid_commit(sha)),
        actor: claims.actor.as_deref().and_then(|actor| one_line(actor, 100)),
    };
    Ok((project, repository, from, push))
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
            environments: BTreeMap::from([("staging".to_owned(), vec!["develop".to_owned()])]),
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
            environment: None,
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
    fn a_branch_only_deploys_the_environments_that_trust_it() {
        let workflow = |id: u64, project: &str, branch: &str, owned: &[(&str, u64, Option<&str>)]| Workflow {
            project: project.into(),
            repository: Repository {
                id,
                name: format!("acme/{project}"),
                environment: None,
            },
            from: From::read(branch).unwrap_or_else(|| From::Branch(branch.into())),
            push: Push::default(),
            trust: trust(),
            repositories: owned
                .iter()
                .map(|(project, id, environment)| {
                    let owner = Repository {
                        id: *id,
                        name: "acme/owner".into(),
                        environment: environment.map(str::to_owned),
                    };
                    ((*project).to_owned(), owner)
                })
                .collect(),
        };
        let untrusted = |result| matches!(result, Err(AppError::Api(_, "github_not_trusted")));
        let taken = |result| matches!(result, Err(AppError::Failed { code: "wrong_repository", .. }));
        let both = [("shop", 42, None), ("shop-staging", 42, Some("staging"))];

        let main = workflow(42, "shop", "main", &both);
        assert_eq!(main.may("shop").unwrap().environment, None);
        assert!(untrusted(main.may("shop-staging")));
        assert_eq!(main.may("shop-preview").unwrap().environment.as_deref(), Some("preview"));
        for other in ["blog", "shopping", "shop-", "sho"] {
            assert!(matches!(main.may(other), Err(AppError::Api(_, "wrong_project"))), "{other}");
        }

        let develop = workflow(42, "shop", "develop", &both);
        assert_eq!(develop.may("shop-staging").unwrap().environment.as_deref(), Some("staging"));
        assert!(untrusted(develop.may("shop")));
        assert!(untrusted(develop.may("shop-preview")));

        let pull = workflow(42, "shop", "refs/pull/8/merge", &both);
        assert_eq!(pull.may("shop-preview-8").unwrap().environment.as_deref(), Some("preview-8"));
        for other in ["shop", "shop-staging", "shop-preview", "shop-preview-9", "shop-preview-08"] {
            assert!(untrusted(pull.may(other)), "{other}");
        }

        assert!(taken(workflow(7, "shop-staging", "main", &both).may("shop-staging")));
        let theirs = [("shop-staging", 7, None)];
        assert!(taken(workflow(42, "shop", "develop", &theirs).may("shop-staging")));
        let renamed = workflow(42, "store", "develop", &both);
        assert!(taken(renamed.may("store-staging")));
    }

    #[test]
    fn a_deploy_is_described_by_the_commit_github_vouches_for() {
        let (ours, other) = ("9f".repeat(20), "ab".repeat(20));
        let workflow = |git_ref: &str| Workflow {
            project: "shop".into(),
            repository: Repository { id: 42, name: "acme/shop".into(), environment: None },
            from: From::read(git_ref).unwrap(),
            push: Push { commit: Some(ours.clone()), actor: Some("ada".into()) },
            trust: trust(),
            repositories: BTreeMap::new(),
        };
        let described = |id: &str, message: &str| {
            Some(Described { id: id.into(), message: message.into(), author: "Grace".into() })
        };
        let commit = |id: &str| Some(Commit { id: id.into(), repository: "acme/shop".into() });

        let main = workflow("refs/heads/main");
        let told = main.reason(described(&ours, "\nFix the cart total\n\nIt was wrong."));
        assert_eq!(told.title.as_deref(), Some("Fix the cart total"));
        assert_eq!((told.author.as_deref(), told.commit), (Some("Grace"), commit(&ours)));
        for unknown in [None, described(&other, "Something else"), described("main", "Something else")] {
            let told = main.reason(unknown);
            assert_eq!((told.title, told.author.as_deref(), told.commit), (None, Some("ada"), commit(&ours)));
        }

        let pull = workflow("refs/pull/8/merge");
        let told = pull.reason(described(&other, "Try a new cart (#8)"));
        assert_eq!(told.title.as_deref(), Some("Try a new cart (#8)"));
        assert_eq!((told.author.as_deref(), told.commit), (Some("ada"), commit(&other)));
        assert_eq!(pull.reason(None).commit, None);
    }

    #[test]
    fn a_trusted_repository_deploys_the_project_named_after_it() {
        let (pair, key) = signer();
        let keys = [key];
        let ok = |changes| verify(&token(&pair, claims(changes)), &keys, &trust(), 1000);
        let shop = Repository {
            id: 42,
            name: "acme/Shop".into(),
            environment: None,
        };
        assert_eq!(
            ok(json!({})).unwrap(),
            ("shop".to_owned(), shop, From::Branch("main".to_owned()), Push::default())
        );
        let sha = "9f".repeat(20);
        let push = ok(json!({ "sha": sha, "actor": "ada" })).unwrap().3;
        assert_eq!(push, Push { commit: Some(sha), actor: Some("ada".into()) });
        assert_eq!(ok(json!({ "ref": "refs/heads/develop" })).unwrap().2, From::Branch("develop".to_owned()));
        assert_eq!(ok(json!({ "ref": "refs/pull/8/merge" })).unwrap().2, From::Pull(8));
        assert!(matches!(
            ok(json!({ "ref": "refs/heads/refs/pull/8/merge" })),
            Err(AppError::Api(_, "github_not_trusted"))
        ));
        assert!(matches!(
            ok(json!({ "ref": "refs/tags/main" })),
            Err(AppError::Api(_, "github_not_trusted"))
        ));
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
