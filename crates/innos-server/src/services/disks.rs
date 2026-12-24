use innos::error::{AppError, Result};
use serde::Deserialize;

use super::{COMPOSE_FILE, PREFIX, Services, backups::HELPER};
use crate::deploy::disks::{Mounted, device, volume_name};

#[derive(Deserialize)]
pub struct Prepare {
    service: String,
    volume: String,
    #[serde(flatten)]
    disk: Mounted,
    format: bool,
    grow: bool,
    copy: bool,
}

const WAIT: &str = r#"set -u
n=0
while [ ! -b "$dev" ]; do
  n=$((n + 1))
  if [ $n -gt 60 ]; then echo "The disk didn't show up on the server." >&2; exit 1; fi
  sleep 1
done
real=$(readlink -f "$dev")
at=$(mktemp -d /run/innos-disk.XXXXXX) || exit 1
trap 'umount "${at:?}" 2>/dev/null; rmdir "${at:?}"' EXIT
hold() { mount -t ext4 "$dev" "${at:?}"; }
"#;

const FORMAT: &str = r#"blkid -p "$dev" >/dev/null 2>&1
found=$?
if [ $found -ne 0 ]; then
  if [ "$(head -c 4194304 "$dev" | wc -c)" -ne 4194304 ]; then echo "The disk can't be read." >&2; exit 1; fi
  used=$(head -c 4194304 "$dev" | tr -d '\0' | head -c 1 | wc -c)
  if [ $found -ne 2 ] || [ "$used" -ne 0 ]; then
    echo "The disk has something on it that isn't a file system innaticalOS knows, so it wasn't formatted." >&2
    exit 1
  fi
  mkfs.ext4 -q -m 1 "$dev" || exit 1
  hold || exit 1
  rmdir "${at:?}/lost+found"
  umount "${at:?}" || exit 1
fi
"#;

const CHECK: &str = r#"blkid -p "$dev" >/dev/null 2>&1 || {
  echo "The disk should have data on it, but it has no file system. It wasn't changed." >&2
  exit 1
}
"#;

const GROW: &str = r#"echo 1 > "/sys/class/block/$(basename "$real")/device/rescan" 2>/dev/null
if ! findmnt -n -S "$real" >/dev/null; then
  e2fsck -fp "$dev" >&2
  [ $? -le 1 ] || exit 1
fi
resize2fs "$dev" >&2 || exit 1
"#;

const COPY: &str = r#"hold || exit 1
mountpoint -q "${at:?}" || exit 1
find "${at:?}" -xdev -mindepth 1 -delete || exit 1
cp -a "$from/." "${at:?}/" && chown --reference="$from" "${at:?}" && chmod --reference="$from" "${at:?}"
copied=$?
umount "${at:?}" || exit 1
[ $copied -eq 0 ] || exit 1
"#;

const RELEASE: &str = r#"[ -b "$dev" ] || exit 0
real=$(readlink -f "$dev")
findmnt -rn -S "$real" -o TARGET | while read -r at; do umount "$at"; done
if findmnt -n -S "$real" >/dev/null; then echo "The disk is still in use on its old server." >&2; exit 1; fi
sync
"#;

fn refused() -> AppError {
    AppError::Api(axum::http::StatusCode::BAD_REQUEST, "invalid_disk")
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn preparing(device: &str, disk: &Prepare, from: Option<&str>) -> String {
    let mut script = format!("dev={}\n{WAIT}", quoted(device));
    script.push_str(if disk.format { FORMAT } else { CHECK });
    if disk.grow {
        script.push_str(GROW);
    }
    if let Some(from) = from {
        script.push_str(&format!("from={}\n{COPY}", quoted(from)));
    }
    script
}

impl Services {
    async fn on_host(&self, script: &str) -> Result<()> {
        let mut command = tokio::process::Command::new(&self.program);
        command.args(["run", "--rm", "--privileged", "--pid", "host", "--network", "none", HELPER]);
        command.args(["nsenter", "-t", "1", "-m", "sh", "-c", script]);
        Self::run_helper(self.run(command)).await.map(drop)
    }

    pub async fn prepare_disk(&self, disk: &Prepare) -> Result<()> {
        let device = device(&disk.disk.cloud, &disk.disk.name).ok_or_else(refused)?;
        let _guard = self.lock(&disk.service).await;
        let compose = self.service_dir(&disk.service)?.join(COMPOSE_FILE);
        let on_plain_volume = tokio::fs::read_to_string(compose)
            .await
            .is_ok_and(|compose| !compose.contains(&volume_name(&disk.disk.name)));
        let mut from = None;
        if disk.copy && on_plain_volume {
            let volume = format!("{PREFIX}{}_{}", disk.service, disk.volume);
            let inspect = ["volume", "inspect", "--format", "{{.Mountpoint}}", &volume];
            if let Ok(found) = self.docker(&inspect).await {
                let at = String::from_utf8_lossy(&found).trim().to_owned();
                from = Some(at).filter(|at| at.starts_with('/'));
            }
        }
        if from.is_some() {
            self.compose(&disk.service, &["stop"]).await?;
        }
        let done = self.on_host(&preparing(&device, disk, from.as_deref())).await;
        if done.is_err() && from.is_some() {
            self.compose(&disk.service, &["start"]).await?;
        }
        done
    }

    pub async fn release_disk(&self, disk: &Mounted) -> Result<()> {
        let device = device(&disk.cloud, &disk.name).ok_or_else(refused)?;
        let volume = format!("volume={}", volume_name(&disk.name));
        if !self.docker(&["ps", "--quiet", "--filter", &volume]).await?.trim_ascii().is_empty() {
            return Err(crate::failed::disk("A service is still using the disk.".into()));
        }
        self.on_host(&format!("dev={}\n{RELEASE}", quoted(&device))).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepare(format: bool, grow: bool) -> Prepare {
        Prepare {
            service: "web".into(),
            volume: "data".into(),
            disk: Mounted {
                cloud: "digitalocean".into(),
                name: "innos-a".into(),
            },
            format,
            grow,
            copy: false,
        }
    }

    #[test]
    fn only_formats_disks_that_never_held_anything() {
        assert!(preparing("/dev/x", &prepare(true, false), None).contains("mkfs.ext4"));
        let later = preparing("/dev/x", &prepare(false, true), Some("/from"));
        assert!(!later.contains("mkfs") && later.contains("resize2fs"));
        assert!(preparing("/dev/x", &prepare(true, false), Some("/a'b")).contains(r"from='/a'\''b'"));
    }

    #[test]
    fn scripts_are_valid_shell() {
        for script in [
            preparing("/dev/x", &prepare(true, true), Some("/from")),
            preparing("/dev/x", &prepare(false, false), None),
            format!("dev=/dev/x\n{RELEASE}"),
        ] {
            let checked = std::process::Command::new("sh").args(["-n", "-c", &script]).output().unwrap();
            assert!(checked.status.success(), "{}", String::from_utf8_lossy(&checked.stderr));
        }
    }
}
