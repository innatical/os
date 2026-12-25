use innos::error::{AppError, Result};
use serde::Deserialize;

use super::{COMPOSE_FILE, PREFIX, Services, backups::HELPER};
use crate::deploy::disks::{AZURE, Mounted, device, file_system, volume_name};

#[derive(Deserialize)]
pub struct Prepare {
    service: String,
    volume: String,
    #[serde(flatten)]
    disk: Mounted,
    #[serde(default)]
    slot: Option<u32>,
    #[serde(default)]
    size: u64,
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
"#;

/// Azure only says which slot a disk is in. The slot is on one of its controllers for data disks, or namespace slot + 2 on NVMe.
const SEEK: &str = r#"set -u
link=$dev
seek() {
  for at in /sys/bus/vmbus/devices/f8b3781[bcd]-1e82-4818-a1c3-63d806ec15bb/host*/target*/*:0:0:$slot/block/*; do
    [ -b "/dev/${at##*/}" ] && echo "/dev/${at##*/}"
  done
  for at in /sys/class/block/nvme*n$((slot + 2)); do
    grep -q "MSFT NVMe Accelerator" "$at/device/model" 2>/dev/null && [ -b "/dev/${at##*/}" ] && echo "/dev/${at##*/}"
  done
}
n=0
while [ "$(seek | wc -l)" -ne 1 ]; do
  n=$((n + 1))
  if [ $n -gt 60 ]; then echo "The disk didn't show up in slot $slot on the server." >&2; exit 1; fi
  sleep 1
done
dev=$(seek)
real=$dev
if [ "$new" = yes ] && ! blkid -p "$dev" >/dev/null 2>&1 && [ "$(blockdev --getsize64 "$dev")" != "$bytes" ]; then
  echo "The disk in slot $slot isn't the size it should be, so it wasn't formatted." >&2
  exit 1
fi
"#;

const SAME: &str = r#"if [ "$(blkid -p -s UUID -o value "$dev")" != "$id" ]; then
  echo "The disk in slot $slot isn't the one this service uses. It wasn't changed." >&2
  exit 1
fi
n=0
while [ "$(readlink -f "$link")" != "$real" ]; do
  n=$((n + 1))
  if [ $n -gt 30 ]; then echo "The server doesn't list the disk's file system." >&2; exit 1; fi
  [ $((n % 5)) -eq 0 ] && udevadm trigger --action=change "$dev"
  sleep 1
done
"#;

const HOLD: &str = r#"at=$(mktemp -d /run/innos-disk.XXXXXX) || exit 1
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
  mkfs.ext4 -q -m 1 ${id:+-U "$id"} "$dev" || exit 1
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
echo 1 > "/sys/class/block/$(basename "$real")/device/rescan_controller" 2>/dev/null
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

fn preparing(device: &str, disk: &Prepare, from: Option<&str>) -> Option<String> {
    let slotted = disk.disk.cloud == AZURE;
    let mut script = if slotted {
        let (id, slot) = (file_system(&disk.disk.name)?, disk.slot?);
        let new = if disk.format { "yes" } else { "no" };
        let bytes = u128::from(disk.size) << 30;
        format!("dev={}\nid={id}\nslot={slot}\nnew={new}\nbytes={bytes}\n{SEEK}{HOLD}", quoted(device))
    } else {
        format!("dev={}\nid=\n{WAIT}{HOLD}", quoted(device))
    };
    script.push_str(if disk.format { FORMAT } else { CHECK });
    if slotted {
        script.push_str(SAME);
    }
    if disk.grow {
        script.push_str(GROW);
    }
    if let Some(from) = from {
        script.push_str(&format!("from={}\n{COPY}", quoted(from)));
    }
    Some(script)
}

impl Services {
    async fn on_host(&self, script: &str) -> Result<()> {
        let mut command = tokio::process::Command::new(&self.program);
        command.args(["run", "--rm", "--privileged", "--pid", "host", "--network", "none", HELPER]);
        command.args(["nsenter", "-t", "1", "-m", "sh", "-c", script]);
        Self::run_helper(self.run(command)).await.map(drop)
    }

    pub async fn prepare_disk(&self, disk: &Prepare) -> Result<()> {
        let device = device(&disk.disk).ok_or_else(refused)?;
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
        let script = preparing(&device, disk, from.as_deref()).ok_or_else(refused)?;
        if from.is_some() {
            self.compose(&disk.service, &["stop"]).await?;
        }
        let done = self.on_host(&script).await;
        if done.is_err() && from.is_some() {
            self.compose(&disk.service, &["start"]).await?;
        }
        done
    }

    pub async fn release_disk(&self, disk: &Mounted) -> Result<()> {
        let device = device(disk).ok_or_else(refused)?;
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
                device: None,
            },
            slot: None,
            size: 10,
            format,
            grow,
            copy: false,
        }
    }

    fn on_azure(slot: Option<u32>) -> Prepare {
        let mut disk = prepare(true, true);
        disk.disk.cloud = AZURE.into();
        disk.slot = slot;
        disk
    }

    fn script(disk: &Prepare, from: Option<&str>) -> String {
        preparing("/dev/x", disk, from).unwrap()
    }

    #[test]
    fn only_formats_disks_that_never_held_anything() {
        assert!(script(&prepare(true, false), None).contains("mkfs.ext4"));
        let later = script(&prepare(false, true), Some("/from"));
        assert!(!later.contains("mkfs") && later.contains("resize2fs"));
        assert!(script(&prepare(true, false), Some("/a'b")).contains(r"from='/a'\''b'"));
    }

    #[test]
    fn a_disk_known_by_its_slot_is_checked_before_anything_uses_it() {
        assert!(preparing("/dev/x", &on_azure(None), None).is_none());
        let script = script(&on_azure(Some(3)), Some("/from"));
        let id = file_system("innos-a").unwrap();
        assert!(script.contains(&format!("id={id}\nslot=3\nnew=yes\nbytes=10737418240\n")));
        let at = |text: &str| script.find(text).unwrap();
        assert!(at("mkfs.ext4") < at("isn't the one") && at("isn't the one") < at("resize2fs"));
        assert!(at("resize2fs") < at("cp -a"));
        assert_eq!(device(&on_azure(Some(3)).disk).unwrap(), format!("/dev/disk/by-uuid/{id}"));
    }

    #[test]
    fn scripts_are_valid_shell() {
        for script in [
            script(&prepare(true, true), Some("/from")),
            script(&prepare(false, false), None),
            script(&on_azure(Some(0)), Some("/from")),
            format!("dev=/dev/x\n{RELEASE}"),
        ] {
            let checked = std::process::Command::new("sh").args(["-n", "-c", &script]).output().unwrap();
            assert!(checked.status.success(), "{}", String::from_utf8_lossy(&checked.stderr));
        }
    }
}
