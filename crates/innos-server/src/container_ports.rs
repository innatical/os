//! Keeps containers away from the ports that manage servers, on this one and on the others in the cluster.

use std::{
    collections::BTreeSet,
    net::IpAddr,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::{io::AsyncWriteExt, process::Command, time::sleep};

use crate::cluster::Cluster;

const LOOK_EVERY: Duration = Duration::from_secs(2);
const APPLY_EVERY: Duration = Duration::from_secs(30);
const HERE: &str = "INNOS-HERE";
const OUT: &str = "INNOS-OUT";
const SERVERS: &str = "INNOS-SERVERS";
/// Where cloudflared puts its metrics, the first of these that's free.
const TUNNEL_METRICS: &str = "20241:20245";
const MOST_SSH: usize = 8;

static ADDRESSES: Mutex<BTreeSet<IpAddr>> = Mutex::new(BTreeSet::new());

/// Every address other servers could reach this one at.
pub fn addresses() -> BTreeSet<IpAddr> {
    ADDRESSES.lock().unwrap().clone()
}

/// Docker's own bridges. A bridge someone made for their network can start with br- too, and has to stay open.
fn is_docker_bridge(name: &str) -> bool {
    let id = name.strip_prefix("br-");
    name == "docker0" || id.is_some_and(|id| id.len() == 12 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

fn bridges() -> BTreeSet<String> {
    let found = std::fs::read_dir("/sys/class/net").into_iter().flatten().flatten();
    let names = found.filter_map(|entry| entry.file_name().into_string().ok());
    names.filter(|name| is_docker_bridge(name)).collect()
}

fn read_addresses(listed: &str) -> BTreeSet<IpAddr> {
    let found = listed.lines().filter_map(|line| {
        let mut words = line.split_whitespace().skip(1);
        let name = words.next()?.split('@').next()?;
        let ip: IpAddr = words.nth(1)?.split('/').next()?.parse().ok()?;
        let local = matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local());
        let ours = name != "lo" && !name.starts_with("veth") && !is_docker_bridge(name);
        (ours && !local && !ip.is_loopback()).then_some(ip)
    });
    found.collect()
}

fn ssh_ports(config: &str) -> BTreeSet<u16> {
    let found = config.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let port = words.next()?.eq_ignore_ascii_case("port");
        port.then(|| words.next()?.parse().ok()).flatten()
    });
    found.take(MOST_SSH).collect()
}

fn ssh() -> BTreeSet<u16> {
    let more = std::fs::read_dir("/etc/ssh/sshd_config.d").into_iter().flatten().flatten();
    let files = more.map(|entry| entry.path()).chain([Path::new("/etc/ssh/sshd_config").to_owned()]);
    let text: Vec<String> = files.filter_map(|path| std::fs::read_to_string(path).ok()).collect();
    let mut ports = ssh_ports(&text.join("\n"));
    ports.insert(22);
    ports
}

fn rules(bridges: &BTreeSet<String>, ports: &BTreeSet<u16>, servers: &BTreeSet<IpAddr>, six: bool) -> String {
    let ports: Vec<String> = ports.iter().map(u16::to_string).chain([TUNNEL_METRICS.to_owned()]).collect();
    let ports = format!("-p tcp -m multiport --dports {}", ports.join(","));
    let refuse = "-j REJECT --reject-with tcp-reset";
    let mut text = format!("*filter\n:{HERE} - [0:0]\n:{OUT} - [0:0]\n:{SERVERS} - [0:0]\n");
    for bridge in bridges {
        text.push_str(&format!("-A {HERE} -i {bridge} {ports} {refuse}\n"));
        text.push_str(&format!("-A {OUT} -i {bridge} {ports} -j {SERVERS}\n"));
    }
    for ip in servers.iter().filter(|ip| ip.is_ipv6() == six) {
        text.push_str(&format!("-A {SERVERS} -d {ip} -p tcp {refuse}\n"));
    }
    text.push_str("COMMIT\n");
    text
}

async fn run(program: &str, args: &[&str], input: &str) -> Result<String, String> {
    let failed = |error: std::io::Error| format!("{program}: {error}");
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(failed)?;
    if let Some(mut stdin) = child.stdin.take()
        && !input.is_empty()
    {
        stdin.write_all(input.as_bytes()).await.map_err(failed)?;
    }
    let output = child.wait_with_output().await.map_err(failed)?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => Err(format!("{program}: {}", String::from_utf8_lossy(&output.stderr).trim())),
    }
}

async fn jump(iptables: &str, from: &str, to: &str) -> Result<(), String> {
    let rule = |action| ["-w", "5", action, from, "-j", to];
    match run(iptables, &rule("-C"), "").await {
        Ok(_) => Ok(()),
        Err(_) => run(iptables, &rule("-I"), "").await.map(drop),
    }
}

async fn apply(iptables: &str, rules: &str) -> Result<(), String> {
    run(&format!("{iptables}-restore"), &["-w", "5", "--noflush"], rules).await?;
    let here = jump(iptables, "INPUT", HERE).await;
    let out = jump(iptables, "DOCKER-USER", OUT).await;
    here.and(out)
}

pub async fn open() {
    for iptables in ["iptables", "ip6tables"] {
        for (from, to) in [("INPUT", HERE), ("DOCKER-USER", OUT)] {
            let _ = run(iptables, &["-w", "5", "-D", from, "-j", to], "").await;
        }
    }
}

/// Services reach each other on ports of their own, so none of this is in their way.
pub async fn keep_closed(cluster: Arc<Cluster>, mut ports: BTreeSet<u16>) {
    ports.extend(ssh());
    let mut applied: Option<(BTreeSet<String>, Instant)> = None;
    let mut warned = false;
    loop {
        let bridges = bridges();
        let due = applied.as_ref().is_none_or(|(had, at)| *had != bridges || at.elapsed() >= APPLY_EVERY);
        if due {
            if let Ok(listed) = run("ip", &["-o", "addr", "show"], "").await {
                *ADDRESSES.lock().unwrap() = read_addresses(&listed);
            }
            let servers = cluster.other_addresses().await;
            let closed = apply("iptables", &rules(&bridges, &ports, &servers, false)).await;
            if let Err(error) = apply("ip6tables", &rules(&bridges, &ports, &servers, true)).await {
                tracing::debug!(error, "keeping services away from the servers' ports over IPv6");
            }
            if let Err(error) = &closed
                && !warned
            {
                tracing::warn!(error, "keeping services away from the servers' own ports");
            }
            warned = closed.is_err();
            applied = Some((bridges, Instant::now()));
        }
        sleep(LOOK_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dockers_bridges_are_closed() {
        for ours in ["docker0", "br-346f19a1dd11"] {
            assert!(is_docker_bridge(ours), "{ours}");
        }
        for theirs in ["br0", "br-lan", "br-ext", "br-346f19a1dd1", "br-346f19a1dd1g", "vmbr0", "eth0"] {
            assert!(!is_docker_bridge(theirs), "{theirs}");
        }
    }

    #[test]
    fn finds_the_addresses_others_can_reach() {
        let listed = "1: lo    inet 127.0.0.1/8 scope host lo\n\
            2: eth0    inet 203.0.113.5/20 brd 203.0.113.255 scope global eth0\n\
            2: eth0    inet6 2001:db8::5/64 scope global \n\
            2: eth0    inet6 fe80::1/64 scope link \n\
            3: eth1    inet 10.30.0.3/20 scope global eth1\n\
            4: tailscale0    inet 100.64.0.9/32 scope global tailscale0\n\
            5: docker0    inet 172.17.0.1/16 scope global docker0\n\
            6: br-346f19a1dd11    inet 172.18.0.1/16 scope global br-346f19a1dd11\n";
        let wanted = ["203.0.113.5", "2001:db8::5", "10.30.0.3", "100.64.0.9"];
        assert_eq!(read_addresses(listed), wanted.iter().map(|ip| ip.parse().unwrap()).collect());
    }

    #[test]
    fn finds_ssh_on_another_port() {
        assert_eq!(ssh_ports("#Port 22\nPort 2222\n port 2200 # home\nPermitRootLogin no"), [2222, 2200].into());
    }

    #[test]
    fn closes_this_server_and_the_others() {
        let servers = ["10.30.0.4".parse().unwrap(), "2001:db8::4".parse().unwrap()].into();
        let text = rules(&["docker0".to_owned()].into(), &[22, 8091].into(), &servers, false);
        assert_eq!(
            text,
            "*filter\n:INNOS-HERE - [0:0]\n:INNOS-OUT - [0:0]\n:INNOS-SERVERS - [0:0]\n\
            -A INNOS-HERE -i docker0 -p tcp -m multiport --dports 22,8091,20241:20245 -j REJECT --reject-with tcp-reset\n\
            -A INNOS-OUT -i docker0 -p tcp -m multiport --dports 22,8091,20241:20245 -j INNOS-SERVERS\n\
            -A INNOS-SERVERS -d 10.30.0.4 -p tcp -j REJECT --reject-with tcp-reset\nCOMMIT\n"
        );
        assert!(rules(&BTreeSet::new(), &[22].into(), &servers, true).contains("-d 2001:db8::4 "));
    }
}
