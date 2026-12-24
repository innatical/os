use super::*;
use crate::docker::Mount;

const CONFIG_LABEL: &str = "com.docker.compose.project.config_files";
const WORKING_DIR_LABEL: &str = "com.docker.compose.project.working_dir";
const CASAOS_APPS: &str = "/var/lib/casaos/apps/";

#[derive(Serialize)]
pub struct Found {
    project: String,
    from: &'static str,
    name: Option<String>,
    problem: Option<&'static str>,
    role: Option<&'static str>,
    containers: Vec<Container>,
}

#[derive(Serialize)]
pub struct Others {
    found: Vec<Found>,
}

struct Source {
    project: String,
    files: Vec<PathBuf>,
    working_dir: PathBuf,
}

impl Services {
    pub async fn others(&self) -> Result<Others> {
        let containers = self.docker.containers().await?;
        let mut projects: BTreeMap<String, Vec<Container>> = BTreeMap::new();
        let mut loose = Vec::new();
        for container in &containers {
            match container.labels.get(PROJECT_LABEL) {
                Some(project) if project.starts_with(PREFIX) => {}
                Some(project) => projects
                    .entry(project.clone())
                    .or_default()
                    .push(container.clone()),
                None => loose.push(container.clone()),
            }
        }
        let mut found = Vec::new();
        for (project, members) in projects {
            let source = source(&project, &containers);
            let casaos = members[0]
                .labels
                .get(CONFIG_LABEL)
                .is_some_and(|files| files.starts_with(CASAOS_APPS));
            let from = if casaos { "casaos" } else { "compose" };
            let name = suggested(&project);
            let problem = if source.is_none() {
                Some("compose_file_missing")
            } else if name.is_none() {
                Some("invalid_name")
            } else if fs::try_exists(self.dir.join(name.as_deref().unwrap_or_default())).await? {
                Some("service_exists")
            } else {
                None
            };
            found.push(Found {
                project,
                from,
                name,
                problem,
                role: None,
                containers: members,
            });
        }
        for container in loose {
            let project = container
                .names
                .first()
                .map(|n| n.trim_start_matches('/').to_owned())
                .unwrap_or_else(|| container.id.chars().take(12).collect());
            let role = role(&container);
            found.push(Found {
                project,
                from: if role.is_some() { "innos" } else { "container" },
                name: None,
                problem: Some(if role.is_some() {
                    "managed"
                } else {
                    "not_compose"
                }),
                role,
                containers: vec![container],
            });
        }
        Ok(Others { found })
    }

    pub async fn import(&self, job: Running, project: &str, name: &str, embed: bool) -> Result<()> {
        let result = self.import_now(&job, project, name, embed).await;
        job.finish(&result);
        result
    }

    async fn import_now(
        &self,
        job: &Running,
        project: &str,
        name: &str,
        embed: bool,
    ) -> Result<()> {
        let dir = self.service_dir(name)?;
        let _guard = self.lock(name).await;
        job.step("preparing");
        let containers = self.docker.containers().await?;
        let source = source(project, &containers)
            .filter(|_| !project.starts_with(PREFIX))
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "project_gone"))?;
        let compose = self.foreign(&source, &["config"]).await?;
        let compose = String::from_utf8(compose).map_err(AppError::internal)?;

        fs::create_dir_all(&self.dir).await?;
        match fs::create_dir(&dir).await {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(AppError::Api(StatusCode::CONFLICT, "service_exists"));
            }
            result => result?,
        }
        let saved = self.access(name).await?;
        self.store
            .set_service_access(&ServiceAccess {
                local: true,
                embed,
                ..saved
            })
            .await?;
        let moved = self.move_in(job, name, &dir, &source, &compose).await;
        if moved.is_err() {
            fs::remove_dir_all(&dir).await?;
            self.store.forget_service(name).await?;
        }
        moved
    }

    async fn move_in(
        &self,
        job: &Running,
        name: &str,
        dir: &Path,
        source: &Source,
        compose: &str,
    ) -> Result<()> {
        write_private(&dir.join(COMPOSE_FILE), compose).await?;
        write_private(&dir.join(FOLDER_FILE), &source.working_dir.to_string_lossy()).await?;
        if let Some(port) = web_port(&self.config(name).await?) {
            let access = self.access(name).await?;
            self.store
                .set_service_access(&ServiceAccess {
                    port: Some(port),
                    ..access
                })
                .await?;
        }
        self.match_mode(name, dir).await?;
        job.step("stopping");
        let started = async {
            self.foreign(source, &["down", "--remove-orphans"]).await?;
            job.step("starting");
            self.compose(name, &["up", "--detach", "--remove-orphans"])
                .await?;
            self.settle(job, name).await
        }
        .await;
        if started.is_err() {
            job.step("restoring");
            if let Err(error) = self.compose(name, &["down", "--remove-orphans"]).await {
                tracing::warn!(name, %error, "cleaning up a failed import");
            }
            if let Err(error) = self.foreign(source, &["up", "--detach"]).await {
                tracing::warn!(project = source.project, %error, "starting the original again");
            }
        }
        started
    }

    async fn foreign(&self, source: &Source, args: &[&str]) -> Result<Vec<u8>> {
        let mut command = Command::new(&self.program);
        command
            .arg("compose")
            .args(["--project-name", &source.project])
            .arg("--project-directory")
            .arg(&source.working_dir);
        for file in &source.files {
            command.arg("--file").arg(file);
        }
        command.args(args);
        output(self.run(command)).await
    }
}

fn role(container: &Container) -> Option<&'static str> {
    [
        (crate::tailscale::SPEC_LABEL, "tailscale"),
        (crate::entry::TUNNEL_LABEL, "tunnel"),
        (crate::mesh::SPEC_LABEL, "mesh"),
    ]
    .into_iter()
    .find(|(label, _)| container.labels.contains_key(*label))
    .map(|(_, role)| role)
}

fn web_port(config: &Value) -> Option<u16> {
    match &config["x-casaos"]["port_map"] {
        Value::String(port) => port.trim().parse().ok(),
        port => port.as_u64()?.try_into().ok(),
    }
    .filter(|port| *port > 0)
}

fn suggested(project: &str) -> Option<String> {
    let name: String = project
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let name = name.trim_matches('-').to_owned();
    valid_name(&name).then_some(name)
}

fn source(project: &str, containers: &[Container]) -> Option<Source> {
    let member = containers
        .iter()
        .find(|c| c.labels.get(PROJECT_LABEL).map(String::as_str) == Some(project))?;
    let files = member
        .labels
        .get(CONFIG_LABEL)?
        .split(',')
        .map(|file| on_host(Path::new(file.trim()), containers))
        .collect::<Option<Vec<_>>>()?;
    let working_dir = member
        .labels
        .get(WORKING_DIR_LABEL)
        .map(PathBuf::from)
        .or_else(|| files.first()?.parent().map(Path::to_owned))?;
    Some(Source {
        project: project.to_owned(),
        files,
        working_dir,
    })
}

fn on_host(path: &Path, containers: &[Container]) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    if path.is_file() {
        return Some(path.to_owned());
    }
    containers
        .iter()
        .flat_map(|c| &c.mounts)
        .filter_map(|mount: &Mount| {
            let rest = path.strip_prefix(&mount.destination).ok()?;
            (mount.kind == "bind" || mount.kind == "volume").then(|| mount.source.join(rest))
        })
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_casaos_web_port() {
        assert_eq!(
            web_port(&json!({ "x-casaos": { "port_map": "8581" } })),
            Some(8581)
        );
        assert_eq!(
            web_port(&json!({ "x-casaos": { "port_map": 81 } })),
            Some(81)
        );
        assert_eq!(web_port(&json!({ "x-casaos": { "port_map": "" } })), None);
        assert_eq!(web_port(&json!({ "services": {} })), None);
    }

    #[test]
    fn knows_its_own_containers() {
        let with = |labels: Value| -> Container {
            serde_json::from_value(json!({ "Id": "a", "Names": ["/a"], "Image": "i", "State": "running", "Status": "Up", "Labels": labels })).unwrap()
        };
        assert_eq!(
            role(&with(json!({ "innos.tailscale": "x" }))),
            Some("tailscale")
        );
        assert_eq!(role(&with(json!({ "innos.tunnel": "x" }))), Some("tunnel"));
        assert_eq!(
            role(&with(
                json!({ "innos.mesh": "x", "innos.mesh.service": "db" })
            )),
            Some("mesh")
        );
        assert_eq!(role(&with(json!({ "maintainer": "me" }))), None);
    }

    #[test]
    fn suggests_valid_names() {
        assert_eq!(suggested("homebridge").as_deref(), Some("homebridge"));
        assert_eq!(suggested("My_App").as_deref(), Some("my-app"));
        assert_eq!(suggested("local"), None);
        assert_eq!(suggested("___"), None);
    }
}
