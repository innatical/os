use std::sync::LazyLock;

use serde_json::{Map, Value};

static EMPTY: LazyLock<Map<String, Value>> = LazyLock::new(Map::new);

const TOP: &[&str] = &["name", "services", "volumes", "networks"];

const SERVICE: &[&str] = &[
    "build",
    "cap_add",
    "cap_drop",
    "command",
    "cpus",
    "depends_on",
    "deploy",
    "dns",
    "entrypoint",
    "environment",
    "expose",
    "extra_hosts",
    "healthcheck",
    "hostname",
    "image",
    "init",
    "labels",
    "links",
    "logging",
    "mem_limit",
    "mem_reservation",
    "network_mode",
    "networks",
    "pids_limit",
    "platform",
    "ports",
    "privileged",
    "profiles",
    "pull_policy",
    "read_only",
    "restart",
    "security_opt",
    "shm_size",
    "stdin_open",
    "stop_grace_period",
    "stop_signal",
    "sysctls",
    "tmpfs",
    "tty",
    "ulimits",
    "user",
    "volumes",
    "working_dir",
];

const DEFAULT_CAPS: &[&str] = &[
    "AUDIT_WRITE",
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "KILL",
    "MKNOD",
    "NET_BIND_SERVICE",
    "NET_RAW",
    "SETFCAP",
    "SETGID",
    "SETPCAP",
    "SETUID",
    "SYS_CHROOT",
];

type Checked = Result<(), String>;

fn object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, String> {
    match value {
        Value::Object(map) => Ok(map),
        Value::Null => Ok(&EMPTY),
        _ => Err(format!("{what} must be a mapping")),
    }
}

fn only(map: &Map<String, Value>, allowed: &[&str], what: &str) -> Checked {
    match map
        .keys()
        .find(|k| !k.starts_with("x-") && !allowed.contains(&k.as_str()))
    {
        Some(key) => Err(format!("use {key} in {what}")),
        None => Ok(()),
    }
}

fn owned(map: &Map<String, Value>, project: &str, kind: &str) -> Checked {
    for (key, entry) in map {
        let entry = object(entry, kind)?;
        only(entry, &["name", "labels", "driver", "ipam"], kind)?;
        let expected = format!("{project}_{key}");
        if entry.get("name").and_then(Value::as_str) != Some(expected.as_str()) {
            return Err(format!("share the {kind} {key} with something else"));
        }
        match entry.get("driver").and_then(Value::as_str) {
            None | Some("local" | "bridge") => {}
            Some(driver) => return Err(format!("use the {driver} driver")),
        }
        if entry
            .get("ipam")
            .is_some_and(|ipam| ipam != &Value::Object(Map::new()))
        {
            return Err(format!("set addresses for the {kind} {key}"));
        }
    }
    Ok(())
}

fn network_mode(mode: &str, services: &Map<String, Value>) -> Checked {
    let sibling = mode
        .strip_prefix("service:")
        .is_some_and(|name| services.contains_key(name));
    match mode {
        "host" | "none" | "bridge" => Ok(()),
        _ if sibling => Ok(()),
        _ => Err(format!("use network_mode {mode}")),
    }
}

fn mounts(volumes: &Value) -> Checked {
    for mount in volumes.as_array().into_iter().flatten() {
        match mount["type"].as_str() {
            Some("volume" | "tmpfs") => {}
            Some(kind) => return Err(format!("mount a {kind} from the server")),
            None => return Err("mount something from the server".into()),
        }
    }
    Ok(())
}

fn caps(added: &Value) -> Checked {
    for cap in added.as_array().into_iter().flatten() {
        let cap = cap.as_str().unwrap_or_default().to_ascii_uppercase();
        let cap = cap.strip_prefix("CAP_").unwrap_or(&cap);
        if !DEFAULT_CAPS.contains(&cap) {
            return Err(format!("add the {cap} capability"));
        }
    }
    Ok(())
}

fn deploy(value: &Value) -> Checked {
    let deploy = object(value, "deploy")?;
    only(
        deploy,
        &["resources", "restart_policy", "replicas"],
        "deploy",
    )?;
    let resources = object(deploy.get("resources").unwrap_or(&Value::Null), "resources")?;
    only(resources, &["limits", "reservations"], "resources")?;
    for limit in resources.values() {
        only(
            object(limit, "resources")?,
            &["cpus", "memory", "pids"],
            "resources",
        )?;
    }
    Ok(())
}

fn build(value: &Value, dirs: &[&str]) -> Checked {
    let build = object(value, "build")?;
    only(build, &["context", "dockerfile_inline", "args"], "build")?;
    let context = build.get("context").and_then(Value::as_str);
    if !context.is_some_and(|c| dirs.contains(&c.trim_end_matches('/'))) {
        return Err("build from files on the server".into());
    }
    let Some(dockerfile) = build.get("dockerfile_inline").and_then(Value::as_str) else {
        return Err("build without a dockerfile_inline".into());
    };
    for line in dockerfile.lines() {
        let mut words = line.split_whitespace();
        let instruction = words.next().unwrap_or_default().to_ascii_uppercase();
        if line.contains("--mount") {
            return Err("mount files while building".into());
        }
        match instruction.as_str() {
            "COPY" | "ADD" => return Err("copy files from the server into an image".into()),
            "FROM" => {
                let image = words.find(|w| !w.starts_with("--")).unwrap_or_default();
                if !image.contains("@sha256:") {
                    return Err(format!("build from {image} without pinning it"));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn service(
    name: &str,
    value: &Value,
    services: &Map<String, Value>,
    dirs: &[&str],
) -> Checked {
    let service = object(value, name)?;
    let field = |key: &str| service.get(key).unwrap_or(&Value::Null);
    only(service, SERVICE, &format!("service {name}"))?;
    if service
        .get("privileged")
        .is_some_and(|p| p != &Value::Bool(false))
    {
        return Err("run privileged".into());
    }
    if let Some(mode) = service.get("network_mode").and_then(Value::as_str) {
        network_mode(mode, services)?;
    }
    if let Some(volumes) = service.get("volumes") {
        mounts(volumes)?;
    }
    if let Some(added) = service.get("cap_add") {
        caps(added)?;
    }
    if let Some(value) = service.get("deploy") {
        deploy(value)?;
    }
    if let Some(value) = service.get("build") {
        build(value, dirs)?;
    }
    for option in field("security_opt").as_array().into_iter().flatten() {
        let option = option.as_str().unwrap_or_default().replace('=', ":");
        if option != "no-new-privileges" && option != "no-new-privileges:true" {
            return Err(format!("set security_opt {option}"));
        }
    }
    for (key, _) in object(field("sysctls"), "sysctls")? {
        if !key.starts_with("net.") {
            return Err(format!("set the sysctl {key}"));
        }
    }
    if let Some(driver) = field("logging")["driver"].as_str()
        && !["json-file", "local", "none"].contains(&driver)
    {
        return Err(format!("send logs to {driver}"));
    }
    Ok(())
}

pub fn check(config: &Value, project: &str, dirs: &[&str]) -> Checked {
    let top = object(config, "compose.yaml")?;
    only(top, TOP, "compose.yaml")?;
    if top.get("name").and_then(Value::as_str) != Some(project) {
        return Err("rename the project".into());
    }
    owned(object(&config["volumes"], "volumes")?, project, "volume")?;
    owned(object(&config["networks"], "networks")?, project, "network")?;
    let services = object(&config["services"], "services")?;
    for (name, value) in services {
        service(name, value, services, dirs)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn freshrss() -> Value {
        json!({
            "name": "innos-freshrss",
            "networks": { "default": { "name": "innos-freshrss_default", "ipam": {} } },
            "services": {
                "freshrss": {
                    "command": null,
                    "entrypoint": null,
                    "environment": { "TZ": "UTC" },
                    "image": "freshrss/freshrss:1.0.0",
                    "networks": { "default": null },
                    "ports": [{ "mode": "ingress", "target": 80, "published": "8080", "protocol": "tcp" }],
                    "restart": "unless-stopped",
                    "volumes": [{ "type": "volume", "source": "data", "target": "/data", "volume": {} }]
                },
                "ha": { "image": "homeassistant/home-assistant:1.0.0", "network_mode": "host" }
            },
            "volumes": { "data": { "name": "innos-freshrss_data" } }
        })
    }

    fn refused(change: impl FnOnce(&mut Value)) -> String {
        let mut config = freshrss();
        change(&mut config);
        check(&config, "innos-freshrss", DIRS).unwrap_err()
    }

    const DIRS: &[&str] = &["/var/lib/innos/apps/freshrss"];

    #[test]
    fn allows_ordinary_apps() {
        assert_eq!(check(&freshrss(), "innos-freshrss", DIRS), Ok(()));
    }

    #[test]
    fn refuses_anything_that_reaches_the_server() {
        for (key, value) in [
            ("privileged", json!(true)),
            ("cap_add", json!(["SYS_ADMIN"])),
            (
                "devices",
                json!([{ "source": "/dev/sda", "target": "/dev/sda" }]),
            ),
            ("pid", json!("host")),
            ("ipc", json!("host")),
            ("userns_mode", json!("host")),
            ("cgroup", json!("host")),
            ("env_file", json!([{ "path": "/etc/shadow" }])),
            ("configs", json!([{ "source": "x" }])),
            ("build", json!({ "context": "/" })),
            ("volumes_from", json!(["other"])),
            ("external_links", json!(["other"])),
            ("security_opt", json!(["apparmor:unconfined"])),
            ("sysctls", json!({ "kernel.core_pattern": "|/x" })),
            ("network_mode", json!("container:other")),
            (
                "post_start",
                json!([{ "command": "x", "privileged": true }]),
            ),
            (
                "deploy",
                json!({ "resources": { "reservations": { "devices": [{}] } } }),
            ),
            ("logging", json!({ "driver": "syslog" })),
        ] {
            let mut config = freshrss();
            config["services"]["freshrss"] = json!({ "image": "x:1", key: value });
            assert!(check(&config, "innos-freshrss", DIRS).is_err(), "{key}");
        }
        let bind = json!([{ "type": "bind", "source": "/", "target": "/host" }]);
        refused(|c| c["services"]["freshrss"]["volumes"] = bind);
    }

    #[test]
    fn refuses_reaching_other_apps_or_server_folders() {
        refused(|c| {
            c["volumes"]["data"]["driver_opts"] =
                json!({ "type": "none", "o": "bind", "device": "/" });
        });
        refused(|c| c["volumes"]["data"]["external"] = json!(true));
        refused(|c| c["volumes"]["data"]["name"] = json!("innos-vaultwarden_data"));
        refused(|c| c["networks"]["default"]["name"] = json!("innos-other_default"));
        refused(|c| c["configs"] = json!({ "x": { "file": "/etc/shadow" } }));
        refused(|c| c["name"] = json!("innos-vaultwarden"));
    }

    #[test]
    fn builds_only_from_a_pinned_inline_dockerfile() {
        let pinned = format!("FROM alpine:3.25.0@sha256:{}\nARG VERSION\nRUN wget x\n", "0".repeat(64));
        let built = |build: Value| {
            let mut config = freshrss();
            config["services"]["freshrss"]["build"] = build;
            check(&config, "innos-freshrss", DIRS)
        };
        let context = DIRS[0];
        assert_eq!(
            built(json!({ "context": context, "dockerfile_inline": pinned, "args": { "VERSION": "1" } })),
            Ok(())
        );
        for bad in [
            json!({ "context": "/", "dockerfile_inline": pinned }),
            json!({ "context": context, "dockerfile": "Dockerfile" }),
            json!({ "context": context, "dockerfile_inline": pinned, "network": "host" }),
            json!({ "context": context, "dockerfile_inline": "FROM alpine:3.25.0\n" }),
            json!({ "context": context, "dockerfile_inline": format!("{pinned}COPY compose.yaml /x\n") }),
            json!({ "context": context, "dockerfile_inline": format!("{pinned}add . /x\n") }),
            json!({ "context": context, "dockerfile_inline": format!("{pinned}RUN --mount=type=bind,target=/x cat /x\n") }),
        ] {
            assert!(built(bad.clone()).is_err(), "{bad}");
        }
    }
}
