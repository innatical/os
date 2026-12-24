//! What a program reaches on the network: the internet, and itself. This computer's services and the
//! devices around it need permission. The kernel knows its traffic by the cgroup it can't leave.

use std::{
    fs::{self, File},
    io::{self, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    process::{Child, Command, Stdio},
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

    fn name(self) -> &'static str {
        match (self.computer, self.nearby) {
            (false, false) => "the internet",
            (true, false) => "and this computer",
            (false, true) => "and nearby",
            (true, true) => "and everything",
        }
    }
}

pub struct Network {
    rules: Rules,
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
        let made = File::options()
            .write(true)
            .open(format!("{folder}/cgroup.procs"))
            .and_then(|processes| {
                Ok((Rules::hold(&path, reach)?, processes))
            });
        match made {
            Ok((rules, processes)) => Ok(Self {
                rules,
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
        self.rules.set(&self.path, reach)
    }

    /// Readable once the rules are gone, and the app has to go too.
    pub fn fd(&self) -> RawFd {
        self.rules.alive.as_raw_fd()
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
        unsafe { libc::kill(self.rules.nft.id() as i32, libc::SIGKILL) };
    }
}

/// The app's table belongs to one running `nft`. Until that ends nothing else can change it, not even a VPN's
/// service that may change other rules, and the kernel removes it afterwards.
struct Rules {
    table: String,
    nft: Child,
    alive: OwnedFd,
}

impl Rules {
    fn hold(path: &str, reach: Reach) -> io::Result<Self> {
        let nft = said(
            Command::new("nft")
                .arg("-i")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn(),
            "nft",
        )?;
        let alive = unsafe { libc::syscall(libc::SYS_pidfd_open, nft.id(), 0) } as i32;
        let held = Self {
            table: format!("innos_app_{}", std::process::id()),
            alive: unsafe { OwnedFd::from_raw_fd(check(alive)?) },
            nft,
        };
        if let Err(error) = held.set(path, reach) {
            unsafe { libc::kill(held.nft.id() as i32, libc::SIGKILL) };
            return Err(error);
        }
        Ok(held)
    }

    /// Whether it worked shows in the kernel, since this `nft` doesn't end to say so.
    fn set(&self, path: &str, reach: Reach) -> io::Result<()> {
        let table = &self.table;
        let known = |name: &str| self.listed().is_ok_and(|t| t.contains(&format!("comment \"{name}\"")));
        let name = reach.name();
        if known(name) {
            return Ok(());
        }
        let before = if self.listed().is_ok() {
            format!("delete table inet {table};")
        } else {
            String::new()
        };
        let line = rules(table, name, path, reach).replace('\n', ";");
        let mut to = self.nft.stdin.as_ref().expect("piped");
        to.write_all(format!("{before}{line}\n").as_bytes())?;
        for _ in 0..200 {
            if known(name) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::other(
            "the kernel wouldn't take the app's network rules",
        ))
    }

    fn listed(&self) -> io::Result<String> {
        let listed = Command::new("nft")
            .args(["list", "table", "inet", &self.table])
            .output()?;
        if !listed.status.success() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(String::from_utf8_lossy(&listed.stdout).into_owned())
    }
}

fn rules(table: &str, name: &str, path: &str, reach: Reach) -> String {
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
  comment \"{name}\"
  flags owner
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
