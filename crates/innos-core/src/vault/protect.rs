use std::{
    fs, io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

use super::hybrid::b64;
use crate::error::{AppError, Result};

const NAME: &str = "innos-vault";
const TPM_PCRS: &str = "7";
const LIMIT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protection {
    Tpm,
    Host,
    None,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    protection: Protection,
    #[serde(with = "b64")]
    sealed: Vec<u8>,
}

pub struct Protector {
    path: PathBuf,
    systemd: bool,
}

impl Protector {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("vault-key.json"),
            systemd: unsafe { libc::geteuid() } == 0
                && Path::new("/run/systemd/system").is_dir()
                && which("systemd-creds"),
        }
    }

    pub async fn load(&self) -> Result<Option<(Vec<u8>, Protection)>> {
        let text = match fs::read(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let saved: Saved = serde_json::from_slice(&text).map_err(AppError::internal)?;
        let secret = match saved.protection {
            Protection::None => saved.sealed,
            _ => {
                self.creds(
                    &["decrypt", &format!("--name={NAME}"), "-", "-"],
                    &saved.sealed,
                )
                .await?
            }
        };
        Ok(Some((secret, saved.protection)))
    }

    pub async fn save(&self, secret: &[u8]) -> Result<Protection> {
        let (protection, sealed) = if !self.systemd {
            tracing::warn!("systemd-creds isn't available to this user, so the vault key is stored unprotected");
            (Protection::None, secret.to_vec())
        } else if self.creds(&["has-tpm2"], &[]).await.is_ok() {
            let args = [
                "encrypt",
                &format!("--name={NAME}"),
                "--with-key=host+tpm2",
                &format!("--tpm2-pcrs={TPM_PCRS}"),
                "-",
                "-",
            ];
            (Protection::Tpm, self.creds(&args, secret).await?)
        } else {
            tracing::warn!("no TPM 2.0 found, so the vault key is protected by the host key only");
            let args = [
                "encrypt",
                &format!("--name={NAME}"),
                "--with-key=host",
                "-",
                "-",
            ];
            (Protection::Host, self.creds(&args, secret).await?)
        };
        let saved =
            serde_json::to_vec(&Saved { protection, sealed }).map_err(AppError::internal)?;
        write_private(&self.path, &saved)?;
        Ok(protection)
    }

    pub fn set_aside(&self) -> Result<()> {
        let aside = self
            .path
            .with_extension(format!("unreadable-{}.json", crate::cluster::now()));
        fs::rename(&self.path, aside)?;
        Ok(())
    }

    async fn creds(&self, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
        let mut command = if in_service() {
            let mut command = Command::new("systemd-run");
            command.args([
                "--quiet",
                "--wait",
                "--pipe",
                "--collect",
                "--service-type=exec",
            ]);
            command.arg("--").arg("systemd-creds");
            command
        } else {
            Command::new("systemd-creds")
        };
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let run = async {
            let mut child = command.spawn()?;
            let mut stdin = child.stdin.take().expect("piped stdin");
            stdin.write_all(input).await?;
            drop(stdin);
            child.wait_with_output().await
        };
        let output = timeout(LIMIT, run)
            .await
            .map_err(|_| AppError::internal("systemd-creds timed out"))??;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(AppError::Internal(format!(
                "systemd-creds {}: {}",
                args[0],
                detail.trim()
            )));
        }
        Ok(output.stdout)
    }
}

fn in_service() -> bool {
    std::env::var_os("INVOCATION_ID").is_some()
}

fn which(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let temporary = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(temporary, path)
}
