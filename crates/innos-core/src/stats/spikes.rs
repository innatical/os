use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read,
};

use serde::Serialize;

const BUSY: f32 = 50.;
const QUIET_TICKS: usize = 2;
const LONGEST: u64 = 5 * 60 * 1000;
const CAUSES: usize = 6;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Cause {
    pub name: String,
    pub cpu: f32,
    #[serde(skip)]
    pub container: Option<String>,
    pub app: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Spike {
    pub at: u64,
    pub seconds: u64,
    pub peak: f32,
    pub average: f32,
    /// Processor time other machines on the same host took.
    pub stolen: f32,
    pub causes: Vec<Cause>,
}

#[derive(Clone, Copy, Default)]
struct Totals {
    all: u64,
    idle: u64,
    stolen: u64,
}

#[derive(Clone)]
struct Proc {
    parent: u32,
    name: String,
    own: u64,
    ended: u64,
    started: u64,
}

#[derive(Default)]
struct Reading {
    totals: Totals,
    procs: HashMap<u32, Proc>,
}

type Who = (String, Option<String>);

struct Open {
    at: u64,
    until: u64,
    quiet: usize,
    peak: f32,
    ticks: Vec<(u64, u64, u64)>,
    used: HashMap<Who, u64>,
}

#[derive(Default)]
pub struct Watch {
    last: Option<Reading>,
    open: Option<Open>,
}

fn totals(stat: &str) -> Option<Totals> {
    let line = stat.lines().next()?.strip_prefix("cpu ")?;
    let values: Vec<u64> = line.split_whitespace().take(8).filter_map(|v| v.parse().ok()).collect();
    (values.len() == 8).then(|| Totals {
        all: values.iter().sum(),
        idle: values[3] + values[4],
        stolen: values[7],
    })
}

fn process(stat: &str) -> Option<Proc> {
    let (start, rest) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let number = |at: usize| fields.get(at)?.parse::<u64>().ok();
    Some(Proc {
        parent: number(1)? as u32,
        name: start.split_once('(')?.1.to_owned(),
        own: number(11)? + number(12)?,
        ended: number(13)? + number(14)?,
        started: number(19)?,
    })
}

fn first<'a>(path: &str, room: &'a mut [u8]) -> Option<&'a str> {
    let read = File::open(path).ok()?.read(room).ok()?;
    str::from_utf8(&room[..read]).ok()
}

fn read() -> Option<Reading> {
    let mut room = [0; 1024];
    let totals = totals(first("/proc/stat", &mut room)?)?;
    let procs = fs::read_dir("/proc")
        .ok()?
        .filter_map(|entry| {
            let pid: u32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            Some((pid, process(first(&format!("/proc/{pid}/stat"), &mut room)?)?))
        })
        .collect();
    Some(Reading { totals, procs })
}

fn container(pid: u32) -> Option<String> {
    let find = |text: String| {
        text.split(|c: char| !c.is_ascii_hexdigit()).find(|run| run.len() == 64).map(str::to_owned)
    };
    ["cgroup", "cmdline"]
        .into_iter()
        .find_map(|file| find(fs::read_to_string(format!("/proc/{pid}/{file}")).ok()?))
}

/// What each process used since the last reading. Commands that started and ended in between count for their parent.
fn used(before: &Reading, now: &Reading) -> HashMap<u32, u64> {
    let same = |pid: &u32, proc: &Proc| before.procs.get(pid).filter(|old| old.started == proc.started);
    let gone = |pid: &u32| {
        before.procs.get(pid).filter(|old| now.procs.get(pid).is_none_or(|proc| proc.started != old.started))
    };
    let mut counted: HashMap<u32, u64> = HashMap::new();
    for old in before.procs.keys().filter_map(gone) {
        let mut parent = old.parent;
        for _ in 0..before.procs.len() {
            match gone(&parent) {
                Some(between) => parent = between.parent,
                None => break,
            }
        }
        *counted.entry(parent).or_default() += old.own + old.ended;
    }
    now.procs
        .iter()
        .map(|(pid, proc)| {
            let old = same(pid, proc);
            let own = proc.own.saturating_sub(old.map_or(0, |old| old.own));
            let ended = old.map_or(0, |old| proc.ended.saturating_sub(old.ended));
            (*pid, own + ended.saturating_sub(counted.get(pid).copied().unwrap_or_default()))
        })
        .filter(|(_, ticks)| *ticks > 0)
        .collect()
}

fn percent(part: u64, all: u64) -> f32 {
    100. * part as f32 / all.max(1) as f32
}

impl Spike {
    pub fn summary(&self) -> String {
        let causes = self.causes.iter().map(|cause| format!("{} {:.0}%", cause.name, cause.cpu));
        causes.collect::<Vec<_>>().join(", ")
    }
}

impl Watch {
    pub fn look(&mut self, at: u64) -> Option<Spike> {
        self.take(at, read()?, container)
    }

    fn take(&mut self, at: u64, now: Reading, container: impl Fn(u32) -> Option<String>) -> Option<Spike> {
        let before = self.last.replace(now)?;
        let now = self.last.as_ref()?;
        let all = now.totals.all.saturating_sub(before.totals.all);
        let busy = all.saturating_sub(now.totals.idle.saturating_sub(before.totals.idle));
        let stolen = now.totals.stolen.saturating_sub(before.totals.stolen);
        let high = percent(busy, all) >= BUSY;
        if high {
            let open = self.open.get_or_insert_with(|| Open {
                at,
                until: at,
                quiet: 0,
                peak: 0.,
                ticks: Vec::new(),
                used: HashMap::new(),
            });
            open.until = at;
            open.quiet = 0;
            open.peak = open.peak.max(percent(busy, all));
            open.ticks.push((all, busy, stolen));
            for (pid, ticks) in used(&before, now) {
                let who = (now.procs[&pid].name.clone(), container(pid));
                *open.used.entry(who).or_default() += ticks;
            }
        } else if let Some(open) = &mut self.open {
            open.quiet += 1;
        }
        let over = self.open.as_ref().is_some_and(|open| open.quiet >= QUIET_TICKS || at - open.at >= LONGEST);
        Some(self.open.take_if(|_| over)?.finish())
    }
}

impl Open {
    fn finish(self) -> Spike {
        let sum = |pick: fn(&(u64, u64, u64)) -> u64| self.ticks.iter().map(pick).sum::<u64>();
        let all = sum(|tick| tick.0);
        let mut causes: Vec<Cause> = self
            .used
            .into_iter()
            .map(|((name, container), ticks)| Cause { name, cpu: percent(ticks, all), container, app: None })
            .filter(|cause| cause.cpu >= 1.)
            .collect();
        causes.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then_with(|| a.name.cmp(&b.name)));
        causes.truncate(CAUSES);
        Spike {
            at: self.at,
            seconds: (self.until - self.at) / 1000 + super::TICK.as_secs(),
            peak: self.peak,
            average: percent(sum(|tick| tick.1), all),
            stolen: percent(sum(|tick| tick.2), all),
            causes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(busy: u64, all: u64, procs: &[(u32, u32, &str, u64, u64)]) -> Reading {
        let procs = procs.iter().map(|(pid, parent, name, own, ended)| {
            (*pid, Proc { parent: *parent, name: (*name).into(), own: *own, ended: *ended, started: 1 })
        });
        Reading { totals: Totals { all, idle: all - busy, stolen: 0 }, procs: procs.collect() }
    }

    #[test]
    fn a_spike_says_how_long_it_was_and_what_caused_it() {
        let mut watch = Watch::default();
        let mut take = |at, now| watch.take(at, now, |pid| (pid == 7).then(|| "web".into()));
        assert_eq!(take(0, reading(0, 0, &[(7, 1, "api", 0, 0)])), None);
        assert_eq!(take(2000, reading(300, 400, &[(7, 1, "api", 200, 0), (8, 1, "db", 80, 0)])), None);
        assert_eq!(take(4000, reading(500, 800, &[(7, 1, "api", 300, 0), (8, 1, "db", 160, 0)])), None);
        assert_eq!(take(6000, reading(510, 1200, &[(7, 1, "api", 305, 0), (8, 1, "db", 160, 0)])), None);
        let spike = take(8000, reading(520, 1600, &[(7, 1, "api", 310, 0), (8, 1, "db", 160, 0)])).unwrap();
        assert_eq!((spike.at, spike.seconds, spike.peak, spike.average), (2000, 4, 75., 62.5));
        let causes: Vec<_> = spike.causes.iter().map(|c| (c.name.as_str(), c.container.as_deref(), c.cpu)).collect();
        assert_eq!(causes, [("api", Some("web"), 37.5), ("db", None, 20.)]);
    }

    #[test]
    #[ignore = "keeps every core of a Linux computer busy for a few seconds"]
    fn a_busy_computer_is_noticed() {
        let mut watch = Watch::default();
        let mut found = None;
        let busy = || (0..8).map(|_| std::process::Command::new("timeout").args(["5", "yes"]).stdout(std::process::Stdio::null()).spawn().unwrap());
        let mut running: Vec<_> = busy().collect();
        for tick in 0..8 {
            found = found.or(watch.look(tick * 2000));
            std::thread::sleep(super::super::TICK);
        }
        running.iter_mut().for_each(|child| drop(child.wait()));
        let spike = found.expect("a spike");
        println!("{} ({spike:?})", spike.summary());
        assert!(spike.peak > 90. && spike.seconds <= 8);
        assert_eq!(spike.causes[0].name, "yes");
        assert!(spike.causes[0].cpu > 50. && spike.causes.iter().map(|cause| cause.cpu).sum::<f32>() < 105.);
    }

    #[test]
    fn a_command_that_ended_counts_once_for_its_parent() {
        let before = reading(0, 0, &[(7, 1, "shim", 10, 0), (9, 7, "check", 30, 0)]);
        let now = reading(0, 0, &[(7, 1, "shim", 12, 75)]);
        assert_eq!(used(&before, &now), HashMap::from([(7, 2 + 45)]));
    }

    #[test]
    fn commands_that_end_together_arent_counted_twice() {
        let before = reading(0, 0, &[(7, 1, "sshd", 10, 0), (8, 7, "session", 40, 0), (9, 8, "upload", 300, 0)]);
        let now = reading(0, 0, &[(7, 1, "sshd", 10, 355)]);
        assert_eq!(used(&before, &now), HashMap::from([(7, 15)]));
    }

    #[test]
    fn names_with_brackets_and_spaces_are_read() {
        let stat = "42 (runc:[2:INIT] (x)) S 7 42 42 0 -1 4194560 1 0 0 0 11 5 3 2 20 0 9 0 555 1 1";
        let proc = process(stat).unwrap();
        assert_eq!((proc.name.as_str(), proc.parent, proc.own, proc.ended, proc.started), ("runc:[2:INIT] (x)", 7, 16, 5, 555));
        assert_eq!(totals("cpu  10 0 5 80 5 0 0 3 0 0\ncpu0 1").map(|t| (t.all, t.idle, t.stolen)), Some((103, 85, 3)));
    }
}
