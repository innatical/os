use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    deploy::{Container, Spec, env_name},
    identity,
    node::{Hosted, Node},
    vaults::ServiceVaults,
};
use innos::error::{AppError, Result};

/// Outside /run/innos, because systemd empties that when innos restarts and containers go on without it.
const DIR: &str = "/run/innos-secrets";
const EVERY: Duration = Duration::from_secs(10);

pub fn place(service: &str, name: &str) -> PathBuf {
    Path::new(DIR).join(service).join(name)
}

pub fn private_folder(at: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(at)
}

/// Containers hold on to the file itself, so it has to be written over and never replaced.
fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        private_folder(dir)?;
    }
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o644).open(path)?;
    file.write_all(text.as_bytes())?;
    file.set_len(text.len() as u64)
}

/// Puts a service's secret files and tokens in memory before its containers start.
pub async fn hold(server: &Hosted, service: &str, container: &Container, secrets: &BTreeMap<String, String>) -> Result<()> {
    if !crate::services::valid_name(service) || !container.kept.keys().all(|name| crate::deploy::valid_secret(name)) {
        return Err(AppError::internal("a secret's name can't be a file's"));
    }
    for name in container.kept.keys() {
        let text = secrets.get(name).ok_or_else(|| AppError::internal(format!("{name} wasn't sent")))?;
        write(&place(service, name), text)?;
    }
    identity::hold(server, service, container).await
}

#[derive(Debug, Default, PartialEq)]
struct Changed {
    missing: bool,
    differs: bool,
}

fn refresh(service: &str, values: &BTreeMap<String, String>, reloads: bool) -> io::Result<Changed> {
    let mut changed = Changed::default();
    for (name, text) in values {
        let path = place(service, name);
        match std::fs::read(&path) {
            Ok(had) if had == text.as_bytes() => continue,
            // Without reload, a changed secret waits for the copies that get it.
            Ok(_) if !reloads => continue,
            Ok(_) => changed.differs = true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => changed.missing = true,
            Err(error) => return Err(error),
        }
        write(&path, text)?;
    }
    Ok(changed)
}

async fn keep_service(server: &Hosted, spec: &Spec, name: &str) -> Result<()> {
    let service = &spec.services[name];
    let Some(container) = service.container().filter(|c| !c.kept.is_empty() || c.identity.is_some()) else {
        return Ok(());
    };
    if !server.services.exists(name).await {
        return Ok(());
    }
    let mut missing = false;
    if let Some((gone, old)) = identity::state(name, container) {
        missing = gone;
        if gone || old {
            identity::hold(server, name, container).await?;
        }
    }
    let mut wanted = service.secrets.clone();
    wanted.retain(|secret| container.kept.contains_key(env_name(secret)));
    let values = server.vaults.resolve_in(&spec.lookup(name), &wanted).await?;
    let values = values.into_iter().map(|(secret, (value, _))| (env_name(&secret).to_owned(), value)).collect();
    let changed = refresh(name, &values, service.reload.is_some())?;
    if missing || changed.missing {
        server.services.start_stopped(name).await?;
    } else if changed.differs
        && let Some(signal) = &service.reload
    {
        tracing::info!(service = name, "a secret changed, so the service reads it again");
        server.services.signal(name, signal).await?;
    }
    Ok(())
}

fn forget(used: &BTreeSet<&String>) -> io::Result<()> {
    let found = match std::fs::read_dir(DIR) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        found => found?,
    };
    for entry in found {
        let entry = entry?;
        if !used.contains(&entry.file_name().to_string_lossy().into_owned()) {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

async fn keep(server: &Hosted) -> Result<()> {
    let reading = server.cluster.deploy_reading().await;
    let Some(spec) = reading.spec().filter(|_| reading.is_current()) else {
        return Ok(());
    };
    for name in spec.services.keys() {
        if let Err(error) = keep_service(server, spec, name).await {
            tracing::debug!(%error, service = name, "keeping a service's secret files");
        }
    }
    for (name, job) in &spec.jobs {
        if place(name, "").exists()
            && identity::state(name, &job.container).is_some_and(|(gone, old)| gone || old)
            && let Err(error) = identity::hold(server, name, &job.container).await
        {
            tracing::debug!(%error, job = name, "keeping a job's tokens");
        }
    }
    Ok(forget(&spec.services.keys().chain(spec.jobs.keys()).collect())?)
}

/// Memory is empty after a restart, and secrets change. Every server looks after the files of its own services.
pub async fn keep_kept(server: Node) {
    loop {
        if let Err(error) = keep(&server).await {
            tracing::debug!(%error, "keeping secret files");
        }
        tokio::time::sleep(EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_written_over_in_place() {
        use std::os::unix::fs::MetadataExt;
        let dir = std::env::temp_dir().join(format!("innos-kept-{}", uuid::Uuid::new_v4().simple()));
        let path = dir.join("web").join("KEY");
        write(&path, "a long secret").unwrap();
        let before = std::fs::metadata(&path).unwrap().ino();
        write(&path, "short").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "short");
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), before);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
