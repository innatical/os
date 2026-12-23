//! What a program reaches on the network: the internet, and itself. This computer's services and the
//! devices around it need permission. The kernel knows its traffic by the cgroup it can't leave.

use std::{
    fs::{self, File},
    io::{self, Write},
    os::fd::AsRawFd,
    process::{Command, Stdio},
    time::Duration,
};

use crate::{
    grants::Answers,
    sys::{self, check, said},
};

pub const COMPUTER: &str = "This computer";
pub const NEARBY: &str = "Local network";
const CGROUPS: &str = "/sys/fs/cgroup";
const NEARBY_4: &str = "0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 169.254.0.0/16, 172.16.0.0/12, \
     192.168.0.0/16, 224.0.0.0/3";
// The 64:ff9b ranges are the same IPv4 addresses, through a NAT64 gateway.
const NEARBY_6: &str = "fc00::/7, fe80::/9, ff00::/8, 64:ff9b::a00:0/104, 64:ff9b::6440:0/106, \
     64:ff9b::a9fe:0/112, 64:ff9b::ac10:0/108, 64:ff9b::c0a8:0/112";

#[derive(Clone, Copy, PartialEq)]
pub struct Reach {
    computer: bool,
    nearby: bool,
}

impl Reach {
    pub fn from(answers: &Answers) -> Self {
        let allowed = |what: &str| answers.get(what) == Some(&true);
        Self {
            computer: allowed(COMPUTER),
            nearby: allowed(NEARBY),
        }
    }
}

pub struct Network {
    table: String,
    path: String,
    group: String,
    parent: File,
    processes: File,
}

impl Network {
    pub fn new(reach: Reach) -> io::Result<Self> {
        let own = fs::read_to_string("/proc/self/cgroup")?;
        let own = own
            .lines()
            .find_map(|l| l.strip_prefix("0::"))
            .ok_or_else(|| io::Error::other("this computer has no unified cgroups"))?;
        let group = format!("innos-app-{}", std::process::id());
        let path = format!("{}/{group}", own.trim_end_matches('/'));
        let folder = format!("{CGROUPS}{path}");
        let parent = File::open(format!("{CGROUPS}{own}"))?;
        match fs::create_dir(&folder) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                return said(Err(e), "making the app's cgroup");
            }
            _ => {}
        }
        let table = format!("innos_app_{}", std::process::id());
        let made = File::options()
            .write(true)
            .open(format!("{folder}/cgroup.procs"))
            .and_then(|processes| {
                nft(&rules(&table, &path, reach))?;
                Ok(processes)
            });
        match made {
            Ok(processes) => Ok(Self {
                table,
                path,
                group,
                parent,
                processes,
            }),
            Err(error) => {
                let _ = fs::remove_dir(&folder);
                Err(error)
            }
        }
    }

    pub fn change(&self, reach: Reach) -> io::Result<()> {
        let table = &self.table;
        let new = rules(table, &self.path, reach);
        nft(&format!("delete table inet {table}\n{new}"))
    }

    pub fn join(&self) -> io::Result<()> {
        said(
            (&self.processes).write_all(b"0"),
            "joining the app's cgroup",
        )
    }

    pub fn close(&self) {
        for _ in 0..50 {
            let name = sys::c(&self.group);
            let gone = check(unsafe {
                libc::unlinkat(self.parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR)
            });
            match gone {
                // The kernel is still clearing out the app's last processes.
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => break,
            }
        }
        if let Err(error) = nft(&format!("delete table inet {}\n", self.table)) {
            eprintln!("innos-confine: {error}");
        }
    }
}

fn nft(rules: &str) -> io::Result<()> {
    let mut nft = said(
        Command::new("nft")
            .args(["-f", "-"])
            .stdin(Stdio::piped())
            .spawn(),
        "nft",
    )?;
    nft.stdin
        .take()
        .expect("piped")
        .write_all(rules.as_bytes())?;
    if !nft.wait()?.success() {
        return Err(io::Error::other(
            "the kernel wouldn't take the app's network rules",
        ));
    }
    Ok(())
}

fn rules(table: &str, path: &str, reach: Reach) -> String {
    let path = path.trim_start_matches('/');
    let app = format!(
        "socket cgroupv2 level {} \"{path}\"",
        path.split('/').count()
    );
    let computer = if reach.computer {
        "fib daddr type local accept"
    } else {
        "fib daddr type local update @inside { ct id } accept
    fib daddr type local reject"
    };
    let (nearby_out, nearby_in) = if reach.nearby {
        ("", String::new())
    } else {
        (
            "ip daddr @nearby4 reject
    ip6 daddr @nearby6 reject
    fib daddr type { broadcast, multicast, anycast } reject",
            format!(
                "iif != lo ct direction original ip saddr @nearby4 {app} drop
    iif != lo ct direction original ip6 saddr @nearby6 {app} drop"
            ),
        )
    };
    format!(
        "table inet {table} {{
  set nearby4 {{ type ipv4_addr; flags interval; elements = {{ {NEARBY_4} }}; }}
  set nearby6 {{ type ipv6_addr; flags interval; elements = {{ {NEARBY_6} }}; }}
  set inside {{ typeof ct id; flags dynamic,timeout; timeout 2m; size 65535; }}
  chain app {{
    ct direction reply accept
    ip daddr 127.0.0.53 meta l4proto {{ tcp, udp }} th dport 53 accept
    {computer}
    {nearby_out}
  }}
  chain out {{
    type filter hook output priority filter; policy accept;
    {app} jump app
  }}
  chain in {{
    type filter hook input priority filter; policy accept;
    ct direction original ct id @inside {app} accept
    ct direction original ct id @inside ct state new reject
    ct direction original ct id @inside meta l4proto != tcp reject
    {nearby_in}
  }}
}}
"
    )
}
