use std::path::{Path, PathBuf};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use tokio::fs;

use crate::{services::Services, tls::write_private};
use innos::error::{AppError, Result};

use crate::visits::sha256;

pub const IMAGE: &str =
    "alpine/git:v2.54.1@sha256:27279f417b0d0f6267fe22468fb12ecc2dd84783e6b44a6642d1c31f61e174b7";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Repo {
    pub url: String,
    pub branch: String,
    pub path: String,
    pub access: Access,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Access {
    Public,
    Key { private: String, public: String },
    Token { token: String },
}

impl Access {
    pub fn kind(&self) -> &'static str {
        match self {
            Access::Public => "public",
            Access::Key { .. } => "key",
            Access::Token { .. } => "token",
        }
    }
}

pub fn valid_url(url: &str) -> bool {
    let ssh = url
        .split_once('@')
        .is_some_and(|(user, rest)| !user.is_empty() && rest.contains(':'));
    let https = url.starts_with("https://") && url.len() > "https://".len();
    (ssh || https)
        && url.len() <= 500
        && !url.starts_with('-')
        && url.chars().all(|c| c.is_ascii_graphic())
}

pub fn valid_branch(branch: &str) -> bool {
    (1..=200).contains(&branch.len())
        && !branch.starts_with('-')
        && !branch.contains("..")
        && branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
}

pub fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 300
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
}

pub fn valid_commit(commit: &str) -> bool {
    commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit())
}

pub struct Git<'a> {
    pub services: &'a Services,
    pub dir: PathBuf,
}

fn slug(url: &str) -> String {
    sha256(url)
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Git<'_> {
    pub fn new<'a>(services: &'a Services, data_dir: &Path) -> Git<'a> {
        Git {
            services,
            dir: data_dir.join("deploy"),
        }
    }

    async fn run(&self, repo: &Repo, work: &Path, args: &[&str]) -> Result<String> {
        let keys = self.dir.join("keys").join(slug(&repo.url));
        fs::create_dir_all(&keys).await?;
        let mut command: Vec<String> = vec![
            "run".into(),
            "--rm".into(),
            "--volume".into(),
            format!("{}:/work", work.display()),
            "--workdir".into(),
            "/work".into(),
            "--volume".into(),
            format!("{}:/keys", keys.display()),
        ];
        let mut git: Vec<String> = Vec::new();
        match &repo.access {
            Access::Public => {}
            Access::Key { private, .. } => {
                write_private(&keys.join("id"), &format!("{}\n", private.trim()))?;
                command.extend([
                    "--env".into(),
                    "GIT_SSH_COMMAND=ssh -i /keys/id -o IdentitiesOnly=yes \
                     -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=/keys/known_hosts"
                        .into(),
                ]);
            }
            Access::Token { token } => {
                let basic = STANDARD.encode(format!("x-access-token:{token}"));
                git.extend([
                    "-c".into(),
                    format!("http.extraHeader=Authorization: Basic {basic}"),
                ]);
            }
        }
        command.extend(["--env".into(), "GIT_TERMINAL_PROMPT=0".into()]);
        command.push(IMAGE.into());
        command.extend(git);
        command.extend(args.iter().map(|a| (*a).to_owned()));
        let refs: Vec<&str> = command.iter().map(String::as_str).collect();
        let output = self.services.docker(&refs).await.map_err(|error| match error {
            AppError::Failed {
                code: "compose_failed",
                detail,
                ..
            } => crate::failed::git(explain(&detail)),
            other => other,
        })?;
        Ok(String::from_utf8_lossy(&output).trim().to_owned())
    }

    pub async fn head(&self, repo: &Repo) -> Result<String> {
        let scratch = self.dir.join("scratch");
        fs::create_dir_all(&scratch).await?;
        let reference = format!("refs/heads/{}", repo.branch);
        let listed = self
            .run(repo, &scratch, &["ls-remote", "--", &repo.url, &reference])
            .await?;
        let commit = listed.split_whitespace().next().unwrap_or_default();
        if !valid_commit(commit) {
            return Err(crate::failed::git(format!(
                "there's no branch called {} in that repository",
                repo.branch
            )));
        }
        Ok(commit.to_owned())
    }

    pub fn checkout_dir(&self, repo: &Repo, commit: &str) -> PathBuf {
        self.dir.join("src").join(slug(&repo.url)).join(commit)
    }

    pub async fn checkout(&self, repo: &Repo, commit: &str) -> Result<PathBuf> {
        if !valid_commit(commit) {
            return Err(crate::failed::git("that isn't a commit".into()));
        }
        static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = ONE_AT_A_TIME.lock().await;
        let dir = self.checkout_dir(repo, commit);
        if fs::try_exists(dir.join(".git")).await? {
            return Ok(dir);
        }
        let partial = dir.with_extension("partial");
        if fs::try_exists(&partial).await? {
            fs::remove_dir_all(&partial).await?;
        }
        fs::create_dir_all(&partial).await?;
        let steps: [&[&str]; 4] = [
            &["init", "--quiet"],
            &["remote", "add", "origin", "--", &repo.url],
            &["fetch", "--quiet", "--depth", "1", "origin", commit],
            &["checkout", "--quiet", "--detach", "FETCH_HEAD"],
        ];
        for step in steps {
            if let Err(error) = self.run(repo, &partial, step).await {
                let _ = fs::remove_dir_all(&partial).await;
                return Err(error);
            }
        }
        fs::rename(&partial, &dir).await?;
        self.tidy(repo, commit).await;
        Ok(dir)
    }

    pub async fn describe(&self, repo: &Repo, commit: &str) -> Result<(String, Option<String>)> {
        let dir = self.checkout(repo, commit).await?;
        let line = self
            .run(
                repo,
                &dir,
                &[
                    "-c",
                    "safe.directory=/work",
                    "log",
                    "-1",
                    "--format=%s%x1f%an",
                ],
            )
            .await?;
        let (title, author) = line.split_once('\u{1f}').unwrap_or((&line, ""));
        let title: String = title.trim().chars().take(200).collect();
        let author =
            Some(author.trim().chars().take(100).collect::<String>()).filter(|a| !a.is_empty());
        Ok((title, author))
    }

    async fn tidy(&self, repo: &Repo, keep: &str) {
        let Ok(mut entries) = fs::read_dir(self.dir.join("src").join(slug(&repo.url))).await else {
            return;
        };
        let mut old = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            if entry.file_name().to_string_lossy() != keep
                && let Ok(meta) = entry.metadata().await
                && let Ok(modified) = meta.modified()
            {
                old.push((modified, entry.path()));
            }
        }
        old.sort();
        let extra = old.len().saturating_sub(2);
        for (_, path) in old.into_iter().take(extra) {
            let _ = fs::remove_dir_all(path).await;
        }
    }

    pub async fn keygen(&self) -> Result<(String, String)> {
        let scratch = self
            .dir
            .join("keygen")
            .join(uuid::Uuid::new_v4().simple().to_string());
        fs::create_dir_all(&scratch).await?;
        let made = self
            .services
            .docker(&[
                "run",
                "--rm",
                "--volume",
                &format!("{}:/out", scratch.display()),
                "--entrypoint",
                "ssh-keygen",
                IMAGE,
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "innos-deploy",
                "-f",
                "/out/key",
            ])
            .await;
        let read = async {
            made?;
            let private = fs::read_to_string(scratch.join("key")).await?;
            let public = fs::read_to_string(scratch.join("key.pub")).await?;
            Ok::<_, AppError>((private.trim().to_owned(), public.trim().to_owned()))
        }
        .await;
        let _ = fs::remove_dir_all(&scratch).await;
        read
    }
}

fn explain(problem: &str) -> String {
    let lower = problem.to_lowercase();
    if lower.contains("permission denied (publickey)") || lower.contains("host key verification") {
        "the repository didn't accept the deploy key. Add it to the repository with read access."
            .into()
    } else if lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("403")
    {
        "the repository didn't accept the access token, or it can't read this repository.".into()
    } else if lower.contains("not found") || lower.contains("does not appear to be a git") {
        "couldn't find that repository. Check the address, and that it can be read with the access you chose."
            .into()
    } else if lower.contains("could not resolve host") {
        "couldn't reach the repository's host. Check the address and this server's internet.".into()
    } else {
        let last = problem.lines().last().unwrap_or(problem).trim();
        last.trim_start_matches("fatal: ").to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_what_people_type() {
        assert!(valid_url("https://github.com/innatical/infra.git"));
        assert!(valid_url("git@github.com:innatical/infra.git"));
        assert!(!valid_url("--upload-pack=evil"));
        assert!(!valid_url("file:///etc"));
        assert!(!valid_url("https://"));
        assert!(valid_branch("main"));
        assert!(valid_branch("release/2.0"));
        assert!(!valid_branch("-x"));
        assert!(!valid_branch("a..b"));
        assert!(valid_path("innos.toml"));
        assert!(valid_path("deploy/cluster.toml"));
        assert!(!valid_path("../secrets"));
        assert!(!valid_path("/etc/passwd"));
    }

    #[test]
    fn explains_git_failures_in_plain_words() {
        assert!(explain("git@github.com: Permission denied (publickey).").contains("deploy key"));
        assert!(explain("fatal: Authentication failed for 'https://x'").contains("access token"));
        assert!(explain("fatal: repository 'https://x' not found").contains("couldn't find"));
        assert_eq!(explain("fatal: something odd"), "something odd");
    }
}
