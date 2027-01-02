use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use sysinfo::{
    DiskKind, DiskRefreshKind, Disks, MINIMUM_CPU_UPDATE_INTERVAL, Pid, ProcessRefreshKind,
    ProcessesToUpdate, System,
};

mod spikes;

pub use spikes::Spike;

const TICK: Duration = Duration::from_secs(2);
const STEADY: usize = 5;
const SPIKES: usize = 200;
const RECENT: usize = 1800;
const DAY: usize = 1440;
const WATCHED: Duration = Duration::from_secs(20);
const MINUTE: u64 = 60_000;

#[derive(Clone, Copy, Default, Serialize)]
pub struct Sample {
    t: u64,
    cpu: f32,
    mem: u64,
    swap: u64,
    rx: u64,
    tx: u64,
    read: u64,
    write: u64,
}

#[derive(Clone, Serialize)]
pub struct Cpu {
    brand: String,
    cores: Vec<f32>,
    physical: Option<usize>,
    frequency: u64,
    load: [f64; 3],
}

#[derive(Clone, Serialize)]
pub struct Memory {
    used: u64,
    available: u64,
    total: u64,
    swap_used: u64,
    swap_total: u64,
}

#[derive(Clone, Serialize)]
pub struct Disk {
    name: String,
    mount: String,
    fs: String,
    kind: &'static str,
    used: u64,
    total: u64,
    read: u64,
    write: u64,
    data: bool,
}

#[derive(Clone, Serialize)]
pub struct Interface {
    name: String,
    rx: u64,
    tx: u64,
    total_rx: u64,
    total_tx: u64,
}

#[derive(Clone, Serialize)]
pub struct Process {
    pid: u32,
    parent: Option<u32>,
    name: String,
    cpu: f32,
    memory: u64,
    read: u64,
    write: u64,
    runtime: u64,
    #[serde(skip)]
    pub container: Option<String>,
    pub app: Option<String>,
}

#[derive(Serialize)]
pub struct Stats {
    hostname: Option<String>,
    os: Option<String>,
    arch: &'static str,
    version: &'static str,
    uptime: u64,
    step: u64,
    cpu: Cpu,
    memory: Memory,
    disks: Vec<Disk>,
    networks: Vec<Interface>,
    history: Vec<Sample>,
}

pub struct HostDisk {
    pub mount: String,
    pub used: u64,
    pub total: u64,
}

pub struct HostInterface {
    pub name: String,
    pub received: u64,
    pub sent: u64,
}

pub struct Host {
    pub cpu: f32,
    pub cores: usize,
    pub load: [f64; 3],
    pub memory_used: u64,
    pub memory_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub uptime: u64,
    pub disks: Vec<HostDisk>,
    pub interfaces: Vec<HostInterface>,
}

#[derive(Serialize)]
pub struct Processes {
    pub processes: Vec<Process>,
    pub total: usize,
}

#[derive(Clone, Copy)]
pub enum Range {
    Hour,
    Day,
}

struct Latest {
    cpu: Cpu,
    memory: Memory,
    disks: Vec<Disk>,
    networks: Vec<Interface>,
    processes: Vec<Process>,
}

struct Shared {
    latest: Option<Latest>,
    recent: VecDeque<Sample>,
    day: VecDeque<Sample>,
    watched: Instant,
    spikes: VecDeque<Spike>,
}

pub struct Sampler {
    shared: Mutex<Shared>,
}

static SAMPLER: OnceLock<Arc<Sampler>> = OnceLock::new();

pub fn start(data_dir: &Path) -> Arc<Sampler> {
    SAMPLER
        .get_or_init(|| {
            let sampler = Arc::new(Sampler {
                shared: Mutex::new(Shared {
                    latest: None,
                    recent: VecDeque::with_capacity(RECENT),
                    day: VecDeque::with_capacity(DAY),
                    watched: Instant::now() - WATCHED,
                    spikes: VecDeque::new(),
                }),
            });
            let running = sampler.clone();
            let data_dir = data_dir.to_owned();
            thread::Builder::new()
                .name("stats".into())
                .spawn(move || running.run(data_dir))
                .expect("start stats sampler");
            sampler
        })
        .clone()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

fn rate(bytes: u64, elapsed: f64) -> u64 {
    (bytes as f64 / elapsed.max(0.001)) as u64
}

fn counted(interface: &str) -> bool {
    !([
        "lo", "veth", "docker", "br-", "cni", "flannel", "virbr", "vnet", "tap",
    ]
    .iter()
    .any(|prefix| interface.starts_with(prefix)))
}

/// What each network interface received and sent since it appeared.
fn traffic(table: &str) -> HashMap<String, (u64, u64)> {
    let counters = |line: &str| {
        let (name, values) = line.split_once(':')?;
        let values: Vec<u64> = values.split_whitespace().map_while(|value| value.parse().ok()).collect();
        Some((name.trim().to_owned(), (*values.first()?, *values.get(8)?)))
    };
    table.lines().filter_map(counters).filter(|(name, _)| counted(name)).collect()
}

fn shown(fs: &str, mount: &Path) -> bool {
    !["overlay", "tmpfs", "devtmpfs", "squashfs", "nsfs", "autofs"].contains(&fs)
        && !mount.starts_with("/var/lib/docker")
        && !mount.starts_with("/snap")
        && !mount.starts_with("/run")
        && !mount.starts_with("/boot")
}

fn container_of(pid: Pid) -> Option<String> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    text.split(|c: char| !c.is_ascii_hexdigit())
        .find(|run| run.len() == 64)
        .map(str::to_owned)
}

fn average(bucket: &[Sample]) -> Sample {
    let n = bucket.len().max(1) as u64;
    let sum = |f: fn(&Sample) -> u64| bucket.iter().map(f).sum::<u64>() / n;
    Sample {
        t: bucket
            .first()
            .map(|s| s.t / MINUTE * MINUTE)
            .unwrap_or_default(),
        cpu: bucket.iter().map(|s| s.cpu).sum::<f32>() / n as f32,
        mem: sum(|s| s.mem),
        swap: sum(|s| s.swap),
        rx: sum(|s| s.rx),
        tx: sum(|s| s.tx),
        read: sum(|s| s.read),
        write: sum(|s| s.write),
    }
}

impl Sampler {
    fn run(&self, data_dir: PathBuf) {
        let mut system = System::new();
        let mut disks = Disks::new_with_refreshed_list();
        let interfaces = || traffic(&std::fs::read_to_string("/proc/net/dev").unwrap_or_default());
        let mut networks = interfaces();
        let physical = System::physical_core_count();
        let mut containers: HashMap<Pid, Option<String>> = HashMap::new();
        let mut watching = false;
        let mut bucket: Vec<Sample> = Vec::new();
        let mut watch = spikes::Watch::default();
        system.refresh_cpu_all();
        thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
        let mut last = Instant::now();
        loop {
            system.refresh_cpu_all();
            system.refresh_memory();
            disks.refresh_specifics(
                true,
                DiskRefreshKind::nothing()
                    .with_kind()
                    .with_storage()
                    .with_io_usage(),
            );
            let before = std::mem::replace(&mut networks, interfaces());
            let watched = self.shared.lock().unwrap().watched.elapsed() < WATCHED;
            if watched {
                system.refresh_processes_specifics(
                    ProcessesToUpdate::All,
                    true,
                    ProcessRefreshKind::nothing()
                        .with_cpu()
                        .with_memory()
                        .with_disk_usage()
                        .without_tasks(),
                );
            }
            let fresh = watched && watching;
            watching = watched;
            let elapsed = last.elapsed().as_secs_f64();
            last = Instant::now();

            let mut seen = HashSet::new();
            let mut listed: Vec<Disk> = disks
                .iter()
                .filter(|d| seen.insert(d.name().to_owned()))
                .map(|d| {
                    let usage = d.usage();
                    Disk {
                        name: d.name().to_string_lossy().into_owned(),
                        mount: d.mount_point().to_string_lossy().into_owned(),
                        fs: d.file_system().to_string_lossy().into_owned(),
                        kind: match d.kind() {
                            DiskKind::SSD => "ssd",
                            DiskKind::HDD => "hdd",
                            _ => "unknown",
                        },
                        used: d.total_space().saturating_sub(d.available_space()),
                        total: d.total_space(),
                        read: rate(usage.read_bytes, elapsed),
                        write: rate(usage.written_bytes, elapsed),
                        data: false,
                    }
                })
                .collect();
            let read = listed.iter().map(|d| d.read).sum();
            let write = listed.iter().map(|d| d.write).sum();
            listed.retain(|d| shown(&d.fs, Path::new(&d.mount)));
            if let Some(data) = listed
                .iter_mut()
                .filter(|d| data_dir.starts_with(&d.mount))
                .max_by_key(|d| d.mount.len())
            {
                data.data = true;
            }

            let mut interfaces: Vec<Interface> = networks
                .iter()
                .filter(|(_, (received, sent))| received + sent > 0)
                .map(|(name, &(received, sent))| {
                    let (rx, tx) = before.get(name).copied().unwrap_or((received, sent));
                    Interface {
                        name: name.clone(),
                        rx: rate(received.saturating_sub(rx), elapsed),
                        tx: rate(sent.saturating_sub(tx), elapsed),
                        total_rx: received,
                        total_tx: sent,
                    }
                })
                .collect();
            interfaces.sort_by_key(|i| std::cmp::Reverse(i.total_rx + i.total_tx));

            let processes: Vec<Process> = if fresh {
                containers.retain(|pid, _| system.process(*pid).is_some());
                system
                    .processes()
                    .iter()
                    .map(|(pid, p)| {
                        let usage = p.disk_usage();
                        Process {
                            pid: pid.as_u32(),
                            parent: p.parent().map(Pid::as_u32),
                            name: p.name().to_string_lossy().into_owned(),
                            cpu: p.cpu_usage(),
                            memory: p.memory(),
                            read: rate(usage.read_bytes, elapsed),
                            write: rate(usage.written_bytes, elapsed),
                            runtime: p.run_time(),
                            container: containers
                                .entry(*pid)
                                .or_insert_with(|| container_of(*pid))
                                .clone(),
                            app: None,
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };

            let cpu = Cpu {
                brand: system
                    .cpus()
                    .first()
                    .map(|c| c.brand().trim().to_owned())
                    .unwrap_or_default(),
                cores: system.cpus().iter().map(|c| c.cpu_usage()).collect(),
                physical,
                frequency: system
                    .cpus()
                    .first()
                    .map(|c| c.frequency())
                    .unwrap_or_default(),
                load: {
                    let load = System::load_average();
                    [load.one, load.five, load.fifteen]
                },
            };
            let memory = Memory {
                used: system.used_memory(),
                available: system.available_memory(),
                total: system.total_memory(),
                swap_used: system.used_swap(),
                swap_total: system.total_swap(),
            };
            let sample = Sample {
                t: now_ms(),
                cpu: system.global_cpu_usage(),
                mem: memory.used,
                swap: memory.swap_used,
                rx: interfaces.iter().map(|i| i.rx).sum(),
                tx: interfaces.iter().map(|i| i.tx).sum(),
                read,
                write,
            };

            let finished = bucket
                .first()
                .filter(|first| first.t / MINUTE != sample.t / MINUTE)
                .map(|_| average(&bucket));
            if finished.is_some() {
                bucket.clear();
            }
            bucket.push(sample);
            let spike = watch.look(sample.t);
            if let Some(spike) = &spike {
                tracing::info!(seconds = spike.seconds, peak = spike.peak, causes = spike.summary(), "the processor was busy");
            }

            {
                let mut shared = self.shared.lock().unwrap();
                if let Some(spike) = spike {
                    if shared.spikes.len() == SPIKES {
                        shared.spikes.pop_back();
                    }
                    shared.spikes.push_front(spike);
                }
                if shared.recent.len() == RECENT {
                    shared.recent.pop_front();
                }
                shared.recent.push_back(sample);
                if let Some(minute) = finished {
                    if shared.day.len() == DAY {
                        shared.day.pop_front();
                    }
                    shared.day.push_back(minute);
                }
                shared.latest = Some(Latest {
                    cpu,
                    memory,
                    disks: listed,
                    networks: interfaces,
                    processes,
                });
            }

            thread::sleep(TICK.saturating_sub(last.elapsed()));
        }
    }

    pub fn stats(&self, range: Range) -> Option<Stats> {
        let shared = self.shared.lock().unwrap();
        let latest = shared.latest.as_ref()?;
        let (history, step) = match range {
            Range::Hour => (shared.recent.iter().copied().collect(), TICK.as_secs()),
            Range::Day => (shared.day.iter().copied().collect(), MINUTE / 1000),
        };
        Some(Stats {
            hostname: System::host_name(),
            os: System::long_os_version(),
            arch: std::env::consts::ARCH,
            version: crate::VERSION,
            uptime: System::uptime(),
            step,
            cpu: latest.cpu.clone(),
            memory: latest.memory.clone(),
            disks: latest.disks.clone(),
            networks: latest.networks.clone(),
            history,
        })
    }

    /// The processor's average over the last few seconds.
    pub fn cpu(&self) -> Option<f32> {
        let shared = self.shared.lock().unwrap();
        let recent: Vec<Sample> = shared.recent.iter().rev().take(STEADY).copied().collect();
        (!recent.is_empty()).then(|| average(&recent).cpu)
    }

    /// The last times the processor was busy, newest first.
    pub fn spikes(&self) -> Vec<Spike> {
        self.shared.lock().unwrap().spikes.iter().cloned().collect()
    }

    pub fn host(&self) -> Option<Host> {
        let shared = self.shared.lock().unwrap();
        let latest = shared.latest.as_ref()?;
        Some(Host {
            cpu: shared.recent.back().map_or(0.0, |s| s.cpu),
            cores: latest.cpu.cores.len(),
            load: latest.cpu.load,
            memory_used: latest.memory.used,
            memory_total: latest.memory.total,
            swap_used: latest.memory.swap_used,
            swap_total: latest.memory.swap_total,
            uptime: System::uptime(),
            disks: latest
                .disks
                .iter()
                .map(|d| HostDisk {
                    mount: d.mount.clone(),
                    used: d.used,
                    total: d.total,
                })
                .collect(),
            interfaces: latest
                .networks
                .iter()
                .map(|i| HostInterface {
                    name: i.name.clone(),
                    received: i.total_rx,
                    sent: i.total_tx,
                })
                .collect(),
        })
    }

    pub fn processes(&self) -> Processes {
        let mut shared = self.shared.lock().unwrap();
        shared.watched = Instant::now();
        let processes = shared
            .latest
            .as_ref()
            .map(|l| l.processes.clone())
            .unwrap_or_default();
        Processes {
            total: processes.len(),
            processes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traffic_is_read_for_real_interfaces_only() {
        let table = "Inter-|   Receive                            |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:     900       9    0    0    0     0          0         0      900       9    0    0    0     0       0          0
  eth0: 1234567    1000    0    0    0     0          0         0   765432     900    0    0    0     0       0          0
vethab1:     50       1    0    0    0     0          0         0       60       1    0    0    0     0       0          0
  eth1:9876543210 1 0 0 0 0 0 0 5 1 0 0 0 0 0 0
";
        let expected = [("eth0", (1234567, 765432)), ("eth1", (9876543210, 5))];
        assert_eq!(traffic(table), expected.map(|(name, counts)| (name.to_owned(), counts)).into());
    }
}
