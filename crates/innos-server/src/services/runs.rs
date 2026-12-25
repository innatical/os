use std::{collections::HashMap, future::Future, sync::Mutex};

use super::*;

const RUN_PREFIX: &str = "innos-run-";
const RUN_LABEL: &str = "innos.run";
const LOG_LINES: &str = "100";
const LOG_BYTES: usize = 4096;

#[derive(Default)]
pub struct Runs(Mutex<HashMap<String, Option<String>>>);

pub fn valid_run(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn checked(id: &str) -> Result<String> {
    match valid_run(id) {
        true => Ok(format!("{RUN_PREFIX}{id}")),
        false => Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_run")),
    }
}

pub fn tail(text: &str) -> String {
    let start = text.len().saturating_sub(LOG_BYTES);
    let start = (start..=text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(text.len());
    text[start..].to_owned()
}

fn merged(stdout: &[u8], stderr: &[u8]) -> String {
    let mut lines: Vec<&str> = std::str::from_utf8(stdout)
        .unwrap_or_default()
        .lines()
        .chain(std::str::from_utf8(stderr).unwrap_or_default().lines())
        .collect();
    lines.sort_by_key(|line| line.split_once(' ').map_or("", |(at, _)| at));
    let text: Vec<&str> = lines
        .into_iter()
        .map(|line| line.split_once(' ').map_or(line, |(_, rest)| rest))
        .collect();
    tail(&text.join("\n"))
}

impl Services {
    fn run_dir(&self, id: &str) -> PathBuf {
        self.dir.with_file_name("runs").join(id)
    }

    async fn run_exists(&self, name: &str) -> Result<bool> {
        let found = self
            .docker(&[
                "ps",
                "--all",
                "--quiet",
                "--filter",
                &format!("name=^{name}$"),
            ])
            .await?;
        Ok(!String::from_utf8_lossy(&found).trim().is_empty())
    }

    pub async fn start_run(
        self: &Arc<Self>,
        id: &str,
        job: &str,
        build: bool,
        cut: bool,
        compose: impl Future<Output = Result<String>> + Send + 'static,
    ) -> Result<()> {
        let name = checked(id)?;
        if !valid_name(job) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_name"));
        }
        if self.runs.0.lock().unwrap().contains_key(id) || self.run_exists(&name).await? {
            return Ok(());
        }
        if self.runs.0.lock().unwrap().insert(id.to_owned(), None).is_some() {
            return Ok(());
        }
        let (this, id, job) = (self.clone(), id.to_owned(), job.to_owned());
        tokio::spawn(async move {
            let started = async {
                let compose = compose.await?;
                this.make_network(&network_of(&job, cut)).await?;
                this.start_now(&id, &job, build, &compose).await
            }
            .await;
            let mut runs = this.runs.0.lock().unwrap();
            match started {
                Ok(()) => {
                    runs.remove(&id);
                }
                Err(error) => {
                    tracing::warn!(%error, job, run = id, "starting a job run");
                    runs.insert(id, Some(error.to_string()));
                }
            }
            drop(runs);
            innos::changes::emit(&["deploy"]);
        });
        Ok(())
    }

    async fn start_now(&self, id: &str, job: &str, build: bool, compose: &str) -> Result<()> {
        let name = checked(id)?;
        let dir = self.run_dir(id);
        fs::create_dir_all(&dir).await?;
        let file = dir.join(COMPOSE_FILE);
        if !fs::try_exists(&file).await? {
            write_private(&file, compose).await?;
        }
        self.give_gpus(&dir).await?;
        let gpus = dir.join(gpus::FILE);
        let mut command = Command::new(&self.program);
        command
            .arg("compose")
            .args(["--project-name", &name])
            .arg("--project-directory")
            .arg(&dir)
            .arg("--file")
            .arg(&file);
        if fs::try_exists(&gpus).await? {
            command.arg("--file").arg(&gpus);
        }
        command
            .args(["run", "--detach", "--no-deps", "--name", &name])
            .args(["--label", &format!("{RUN_LABEL}={id}")]);
        if build {
            command.arg("--build");
        }
        command.arg(job);
        let login = registry_login(&dir).await?;
        let mut command = self.run(command);
        if let Some(config) = login {
            command.env("DOCKER_CONFIG", config);
        }
        output(command).await?;
        if let Err(error) = self.note_images().await {
            tracing::debug!(%error, "noting the images in use");
        }
        Ok(())
    }

    pub async fn run_status(&self, id: &str) -> Result<Value> {
        let name = checked(id)?;
        if let Some(starting) = self.runs.0.lock().unwrap().get(id) {
            return Ok(match starting {
                None => json!({ "state": "starting" }),
                Some(error) => json!({ "state": "failed", "error": error }),
            });
        }
        if !self.run_exists(&name).await? {
            return Ok(json!({ "state": "missing" }));
        }
        let found = self
            .docker(&["inspect", "--format", "{{json .State}}", &name])
            .await?;
        let state: Value = serde_json::from_slice(&found).map_err(AppError::internal)?;
        if !matches!(state["Status"].as_str(), Some("exited" | "dead")) {
            return Ok(json!({ "state": "running" }));
        }
        let finished_at = state["FinishedAt"]
            .as_str()
            .and_then(|at| at.parse::<jiff::Timestamp>().ok())
            .and_then(|at| u64::try_from(at.as_second()).ok());
        Ok(json!({
            "state": "exited",
            "exit": state["ExitCode"].as_i64(),
            "finished_at": finished_at,
            "log": self.run_log(&name).await.unwrap_or_default(),
        }))
    }

    async fn run_log(&self, name: &str) -> Result<String> {
        let mut command = Command::new(&self.program);
        command.args(["logs", "--timestamps", "--tail", LOG_LINES, name]);
        let found = timeout(Duration::from_secs(30), self.run(command).output())
            .await
            .map_err(|_| crate::failed::compose("reading the job's log timed out".into()))??;
        Ok(merged(&found.stdout, &found.stderr))
    }

    pub async fn stop_run(&self, id: &str) -> Result<()> {
        let name = checked(id)?;
        if self.run_exists(&name).await? {
            self.docker(&["stop", &name]).await?;
        }
        Ok(())
    }

    pub async fn remove_run(&self, id: &str) -> Result<()> {
        let name = checked(id)?;
        if self.run_exists(&name).await? {
            self.docker(&["rm", "--force", &name]).await?;
        }
        let dir = self.run_dir(id);
        if fs::try_exists(&dir).await? {
            fs::remove_dir_all(&dir).await?;
        }
        self.runs.0.lock().unwrap().remove(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_ids_are_plain_hex_and_logs_keep_their_end() {
        assert!(valid_run(&uuid::Uuid::new_v4().simple().to_string()));
        assert!(!valid_run("../../etc"));
        assert!(!valid_run(&"A".repeat(32)));
        let long = format!("{}é{}", "a".repeat(LOG_BYTES), "end");
        let kept = tail(&long);
        assert!(kept.len() <= LOG_BYTES && kept.ends_with("end"));
        let log = merged(
            b"2026-01-01T00:00:01Z first\n2026-01-01T00:00:03Z third\n",
            b"2026-01-01T00:00:02Z second\n",
        );
        assert_eq!(log, "first\nsecond\nthird");
    }
}
