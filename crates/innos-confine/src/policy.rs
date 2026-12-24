//! The kernel policy a program runs under. Its name is the app's identity, which every process the
//! app starts inherits and none can change.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::path::Path;

const PREFIX: &str = "innos.app.";

pub fn label(id: &str) -> String {
    format!("{PREFIX}{id}")
}

/// The ID portals know the app by. It has to look like a Flatpak's, and can't be a real one's.
pub fn portal_id(id: &str) -> String {
    format!("com.innatical.app.{}", id.replace('.', "_"))
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// The bus names services here answer to, which no app may take.
pub fn services(folder: &Path) -> Vec<String> {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    files
        .filter_map(|file| std::fs::read_to_string(file.path()).ok())
        .filter_map(|text| {
            let name = text.lines().find_map(|line| line.strip_prefix("Name="))?;
            valid_id(name.trim()).then(|| name.trim().to_owned())
        })
        .collect()
}

/// Anything not listed is refused, including mounting and network administration. The
/// capabilities are for browsers, and only count inside namespaces an app makes for its own pages.
///
/// Most apps won't start unless they can take their own bus name, and nothing here can tell whether
/// it's theirs. So they may take any but a service's, and still hear nothing from other programs.
pub fn text(id: &str, services: &[String]) -> String {
    let label = label(id);
    let services: String = services
        .iter()
        .map(|name| format!("  deny dbus bind bus=session name=\"{name}\",\n"))
        .collect();
    let own_service = id
        .strip_prefix("store-")
        .map(|app| format!("  unix peer=(label=\"innos.service.{app}\"),\n"))
        .unwrap_or_default();
    format!(
        r#"abi <abi/5.0>,
include <tunables/global>

profile "{label}" flags=(attach_disconnected) {{
  / r,
  /.flatpak-info r,
  /{{usr,bin,sbin,lib,lib64,opt}}/** mrix,
  /{{usr,bin,sbin,lib,lib64,opt,etc,sys,home,run,var}}/ r,
  /etc/** r,
  /sys/** r,
  /run/systemd/resolve/** r,
  /run/innos/program mrix,
  /run/innos/service/ r,
  /run/innos/service/** rw,

  /home/** mrwlkix,
  /tmp/ r,
  /tmp/** mrwlkix,
  deny /var/{{,**}} w,
  /run/user/ r,
  /run/user/** mrwlk,

  /proc/ r,
  /proc/** r,
  owner /proc/@{{pid}}/{{comm,oom_score_adj,coredump_filter}} w,
  owner /proc/@{{pid}}/task/@{{tid}}/comm w,
  owner /proc/@{{pid}}/{{uid_map,gid_map,setgroups}} w,
  deny /proc/**/attr/** w,

  /dev/ r,
  /dev/{{null,zero,full,tty,ptmx}} rw,
  /dev/{{random,urandom}} r,
  /dev/pts/ r,
  /dev/pts/* rw,
  /dev/shm/ r,
  /dev/shm/** mrwlk,
  /dev/dri/ r,
  /dev/dri/* rw,

  userns create,
  capability sys_admin,
  capability sys_chroot,

  network inet stream,
  network inet dgram,
  network inet6 stream,
  network inet6 dgram,
  network netlink raw,
  unix peer=(label="{label}"),
{own_service}  unix (create, bind, listen, getattr, setattr, getopt, setopt, shutdown),

  signal peer="{label}",
  signal receive peer=unconfined,
  ptrace peer="{label}",
  ptrace readby peer=unconfined,

  dbus bind bus=session,
  deny dbus bind bus=session name="org.freedesktop.*",
  deny dbus bind bus=session name="com.innatical.*",
{services}  dbus (send, receive) bus=session peer=(label="{label}"),
  dbus send bus=session path=/org/freedesktop/DBus peer=(name=org.freedesktop.DBus),
  dbus (send, receive) bus=session path=/org/freedesktop/portal/** peer=(label=unconfined),
  dbus (send, receive) bus=session path=/com/innatical/os peer=(label=unconfined),
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_cant_add_rules_of_its_own() {
        assert!(valid_id("org.example.Acme"));
        assert!(valid_id("x-0123abcd"));
        for bad in ["", ".", "../x", "a\" {}", "a b", "a\n", "a/b", "*"] {
            assert!(!valid_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn names_the_profile_after_the_app() {
        assert!(text("org.example.Acme", &[]).contains("profile \"innos.app.org.example.Acme\" "));
    }

    #[test]
    fn a_service_file_cant_add_rules_either() {
        let folder = std::env::temp_dir().join(format!("innos-services-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for (file, name) in [("a", "org.example.Mail"), ("b", "x\", dbus, #")] {
            let text = format!("[D-BUS Service]\nName={name}\nExec=/bin/true\n");
            std::fs::write(folder.join(file), text).unwrap();
        }
        let found = services(&folder);
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(found, ["org.example.Mail"]);
        assert!(
            text("a", &found).contains("deny dbus bind bus=session name=\"org.example.Mail\",")
        );
    }
}
