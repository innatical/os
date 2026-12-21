mod boot;
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(not(any(windows, target_os = "linux")), path = "other.rs")]
mod system;

use std::{fs, io::Write, path::Path};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

pub use system::{inspect, name, restart, SUPPORTED};
#[cfg(target_os = "linux")]
pub use system::{is_helper, serve};

pub const EXPERIMENTAL: bool = cfg!(target_os = "linux");

use crate::{
    image::Arch,
    iso::{Entry, Iso},
    job::{Job, Phase},
};

const MIB: u64 = 1 << 20;
pub const GIB: u64 = 1 << 30;
/// innaticalOS's own minimum, its boot partition, and an EFI partition if the disk has none.
const SMALLEST: u64 = 22 * GIB;
const KEEP_FREE: u64 = 10 * GIB;

#[cfg(test)]
thread_local! {
    static KEEP: std::cell::Cell<u64> = const { std::cell::Cell::new(KEEP_FREE) };
}

fn keep_free() -> u64 {
    #[cfg(test)]
    return KEEP.with(std::cell::Cell::get);
    #[cfg(not(test))]
    KEEP_FREE
}
const MARK: &str = "# innos-installer 1";
const GRUB: &str = "boot/grub/grub.cfg";

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Part {
    pub offset: u64,
    pub size: u64,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Computer {
    pub arch: Arch,
    pub uefi: bool,
    pub secure_boot: bool,
    pub gpt: bool,
    pub unsupported: Option<String>,
    pub can_shrink: bool,
    pub memory: u64,
    pub on_battery: bool,
    pub bitlocker: bool,
    pub disk: String,
    pub disk_name: String,
    pub disk_size: u64,
    pub sector: u64,
    pub system: Part,
    pub system_min: u64,
    pub parts: Vec<Part>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Layout {
    pub system: Option<u64>,
    pub setup: Part,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Room {
    end: u64,
    loose: u64,
    shrink: u64,
}

fn up(n: u64) -> u64 {
    n.next_multiple_of(MIB)
}

fn down(n: u64) -> u64 {
    n / MIB * MIB
}

fn gb(bytes: u64) -> String {
    ui::format::bytes(bytes as f64)
}

fn setup_size(image: u64) -> u64 {
    up(image + 256 * MIB)
}

impl Computer {
    pub fn blocked(&self) -> Option<String> {
        if !self.uefi {
            return Some(
                "This PC starts in its old legacy mode, so it needs a USB stick instead.".into(),
            );
        }
        if let Some(why) = &self.unsupported {
            return Some(why.clone());
        }
        if !self.gpt {
            return Some(format!(
                "{}'s disk uses an older layout (MBR), so it needs a USB stick instead.",
                name()
            ));
        }
        if self.arch == Arch::Arm && self.secure_boot {
            return Some("innaticalOS can't start on this ARM PC while Secure Boot is on.".into());
        }
        None
    }

    fn rooms(&self) -> Vec<Room> {
        let mut parts = self.parts.clone();
        parts.sort_by_key(|p| p.offset);
        let mut rooms = Vec::new();
        let mut at = MIB;
        let last = Part {
            offset: self.disk_size.saturating_sub(MIB),
            size: 0,
        };
        let shrink = if self.can_shrink {
            down(
                self.system
                    .size
                    .saturating_sub(self.system_min + keep_free()),
            )
        } else {
            0
        };
        let mut behind_system = false;
        for part in parts.iter().chain([&last]) {
            let (start, end) = (up(at), down(part.offset));
            rooms.push(Room {
                end,
                loose: end.saturating_sub(start),
                shrink: if behind_system { shrink } else { 0 },
            });
            behind_system = part.offset == self.system.offset;
            at = at.max(part.offset + part.size);
        }
        rooms
    }

    fn best(&self) -> Option<Room> {
        self.rooms()
            .into_iter()
            .max_by_key(|r| (r.loose + r.shrink, r.shrink))
    }

    /// How much space innaticalOS can get next to the current system, smallest and largest.
    pub fn space(&self, image: u64) -> Result<(u64, u64), String> {
        let setup = setup_size(image);
        self.best()
            .map(|r| (SMALLEST.max(r.loose.saturating_sub(setup)), (r.loose + r.shrink).saturating_sub(setup)))
            .filter(|(low, high)| low <= high)
            .ok_or_else(|| {
                let missing = gb(self.missing(setup));
                if self.can_shrink {
                    format!("{} needs at least {missing} more free space to make room. Delete or move some files, then check again.", name())
                } else {
                    format!("{} can't make itself smaller while it's running, and the disk needs {missing} more free space. Use a USB stick instead.", name())
                }
            })
    }

    fn missing(&self, setup: u64) -> u64 {
        let have = self.best().map_or(0, |r| r.loose + r.shrink);
        (SMALLEST + setup)
            .saturating_sub(have)
            .next_multiple_of(GIB)
    }

    pub fn layout(&self, size: u64, image: u64) -> Option<Layout> {
        let setup = setup_size(image);
        let room = self.best()?;
        let need = up(size) + setup;
        let take = need.saturating_sub(room.loose);
        if take > room.shrink {
            return None;
        }
        Some(Layout {
            system: (take > 0).then(|| down(self.system.size - take)),
            setup: Part {
                offset: room.end - setup,
                size: setup,
            },
        })
    }

    fn same_disk(&self, other: &Self) -> bool {
        (&self.disk, self.disk_size, self.system, &self.parts)
            == (&other.disk, other.disk_size, other.system, &other.parts)
    }
}

/// What's been changed so far, saved before each change so it can be undone after a crash or restart.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Prepared {
    pub version: String,
    pub bitlocker: bool,
    pub ready: bool,
    disk: String,
    system: u64,
    shrunk: bool,
    setup: Part,
    partition: Option<String>,
    entry: Option<u16>,
}

impl Prepared {
    fn save(&self) -> Result<()> {
        let path = system::folder()?.join("prepared.json");
        let partial = path.with_extension("part");
        let mut file = fs::File::create(&partial)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        drop(file);
        Ok(fs::rename(partial, path)?)
    }

    fn forget() -> Result<()> {
        Ok(fs::remove_file(system::folder()?.join("prepared.json"))?)
    }
}

/// Finds an earlier setup that's still waiting, and tidies up after one that went on to install.
pub fn resume() -> Result<Option<Prepared>> {
    let Ok(text) = fs::read(system::folder()?.join("prepared.json")) else {
        return Ok(None);
    };
    let state: Prepared = serde_json::from_slice(&text)?;
    if !state.ready {
        return Ok(Some(state));
    }
    let Some(id) = &state.partition else {
        return Ok(Some(state));
    };
    if system::installed(&state.disk, state.setup)? || !system::exists(id)? {
        system::forget_entry(state.entry)?;
        Prepared::forget()?;
        return Ok(None);
    }
    Ok(Some(state))
}

pub fn prepare(
    image: &Path,
    version: &str,
    expected: &Computer,
    space: u64,
    size: u64,
    job: &Job,
) -> Result<Prepared> {
    let mut iso = Iso::open(image)?;
    let files = wanted(&iso.text(GRUB)?, &iso.files, expected.arch)?;
    job.start(Phase::Room, 0);
    let computer = inspect()?;
    if !computer.same_disk(expected) {
        bail!("This computer's disk changed since you chose. Go back and choose again.");
    }
    let layout = computer
        .layout(space, size)
        .context("There isn't enough room anymore. Go back and choose again.")?;
    let mut state = Prepared {
        version: version.to_owned(),
        bitlocker: computer.bitlocker,
        ready: false,
        disk: computer.disk.clone(),
        system: computer.system.size,
        shrunk: layout.system.is_some(),
        setup: layout.setup,
        partition: None,
        entry: None,
    };
    state.save()?;
    let result = change(&mut iso, &files, &computer, layout, &mut state, job);
    if let Err(error) = result {
        log::warn!("getting ready: {error:#}");
        if let Err(undo) = undo(&state) {
            log::warn!("undoing: {undo:#}");
            return Err(error.context("Something went wrong, and the changes couldn't all be undone. Open this app again to finish undoing them."));
        }
        return Err(error);
    }
    Ok(state)
}

fn change(
    iso: &mut Iso,
    files: &[Entry],
    computer: &Computer,
    layout: Layout,
    state: &mut Prepared,
    job: &Job,
) -> Result<()> {
    job.advance(0)?;
    if let Some(size) = layout.system {
        system::shrink(size)
            .with_context(|| format!("{name} couldn't free up enough space. Choose a smaller size, or restart {name} and try again.", name = name()))?;
    }
    job.advance(0)?;
    let (id, folder) = system::create(&computer.disk, layout.setup)?;
    state.partition = Some(id.clone());
    state.save()?;
    let copied = copy(iso, files, &folder, &argument(&id), job);
    system::close(&id, &folder)?;
    copied?;
    let loader = if computer.arch == Arch::Arm {
        boot::LOADER_ARM
    } else {
        boot::LOADER_PC
    };
    state.entry = Some(system::add_entry(
        &computer.disk,
        computer.sector,
        &id,
        loader,
    )?);
    state.ready = true;
    state.save()
}

fn argument(id: &str) -> String {
    format!("innos.setup={}", id.trim_matches(['{', '}']))
}

fn wanted(grub: &str, files: &[Entry], arch: Arch) -> Result<Vec<Entry>> {
    if !grub.lines().any(|l| l.trim() == MARK) {
        bail!("This version of innaticalOS can't be installed without a USB stick yet.");
    }
    let loader = if arch == Arch::Arm {
        "bootaa64.efi"
    } else {
        "bootx64.efi"
    };
    if !files
        .iter()
        .any(|f| f.path.eq_ignore_ascii_case(&format!("EFI/boot/{loader}")))
    {
        bail!("That image is for a different kind of computer.");
    }
    let keep = |path: &str| {
        let (top, name) = (
            path.split('/').next().unwrap_or_default(),
            path.rsplit('/').next().unwrap_or_default(),
        );
        let kernel = path.starts_with("live/")
            && (name.starts_with("vmlinuz") || name.starts_with("initrd"));
        matches!(top, "EFI" | "boot" | "live" | ".disk")
            && name != "efi.img"
            && (!kernel || grub.split_whitespace().any(|w| w == format!("/{path}")))
    };
    Ok(files.iter().filter(|f| keep(&f.path)).cloned().collect())
}

fn arrange(grub: &str, argument: &str) -> String {
    grub.lines()
        .map(|line| {
            if line.trim_start().starts_with("linux /live/") {
                format!("{} {argument}\n", line.trim_end())
            } else {
                format!("{line}\n")
            }
        })
        .collect()
}

fn copy(iso: &mut Iso, files: &[Entry], folder: &Path, argument: &str, job: &Job) -> Result<()> {
    job.start(Phase::Copy, files.iter().map(|f| f.size).sum());
    let mut done = 0;
    for entry in files {
        let path = entry
            .path
            .split('/')
            .fold(folder.to_path_buf(), |at, part| at.join(part));
        fs::create_dir_all(path.parent().context("bad path")?)?;
        let mut out = fs::File::create(&path).context("Couldn't write the setup files.")?;
        if entry.path == GRUB {
            out.write_all(arrange(&iso.text(GRUB)?, argument).as_bytes())?;
        } else {
            iso.copy(entry, |part| {
                out.write_all(part)
                    .context("Couldn't write the setup files.")?;
                done += part.len() as u64;
                job.advance(done)
            })?;
        }
        out.sync_all()?;
    }
    Ok(())
}

pub fn undo(state: &Prepared) -> Result<()> {
    system::forget_entry(state.entry)?;
    system::remove(&state.disk, state.partition.as_deref(), state.setup)?;
    if state.shrunk {
        system::grow(state.system)?;
    }
    Prepared::forget()
}

/// Starts the installer on the next restart, once. After that the computer starts as usual.
pub fn start_next(state: &Prepared) -> Result<()> {
    let id = state.partition.as_deref().context("Setup isn't ready.")?;
    if !system::exists(id)? {
        bail!("The setup files are gone. Undo this and start again.");
    }
    if state.bitlocker {
        system::pause_bitlocker()?;
    }
    system::boot_once(state.entry.context("Setup isn't ready.")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: u64 = 2000 * MIB;

    fn pc() -> Computer {
        let system = Part {
            offset: 117 * MIB,
            size: 400 * GIB,
        };
        let recovery = Part {
            offset: system.offset + system.size,
            size: 800 * MIB,
        };
        Computer {
            arch: Arch::Pc,
            uefi: true,
            secure_boot: true,
            gpt: true,
            unsupported: None,
            can_shrink: true,
            memory: 16 * GIB,
            on_battery: false,
            bitlocker: false,
            disk: "0".into(),
            disk_name: "SSD".into(),
            disk_size: recovery.offset + recovery.size + MIB,
            sector: 512,
            system,
            system_min: 100 * GIB,
            parts: vec![
                Part {
                    offset: MIB,
                    size: 100 * MIB,
                },
                Part {
                    offset: 101 * MIB,
                    size: 16 * MIB,
                },
                system,
                recovery,
            ],
        }
    }

    #[test]
    fn makes_room_right_after_the_system() {
        let pc = pc();
        let (low, high) = pc.space(IMAGE).unwrap();
        assert_eq!((low, high), (SMALLEST, 290 * GIB - setup_size(IMAGE)));
        for size in [low, 100 * GIB, high] {
            let layout = pc.layout(size, IMAGE).unwrap();
            let system = layout.system.unwrap();
            assert!(system >= pc.system_min + KEEP_FREE);
            assert_eq!(layout.setup.offset - (pc.system.offset + system), size);
            assert_eq!(layout.setup.offset + layout.setup.size, pc.parts[3].offset);
        }
        assert!(pc.layout(high + MIB, IMAGE).is_none());
    }

    #[test]
    fn uses_space_thats_already_free() {
        let mut pc = pc();
        pc.system.size = 300 * GIB;
        pc.parts[2].size = 300 * GIB;
        pc.system_min = 295 * GIB;
        let (low, high) = pc.space(IMAGE).unwrap();
        assert_eq!(
            (low, high),
            (100 * GIB - setup_size(IMAGE), 100 * GIB - setup_size(IMAGE))
        );
        let layout = pc.layout(high, IMAGE).unwrap();
        assert_eq!(layout.system, None);
        assert_eq!(layout.setup.offset + layout.setup.size, pc.parts[3].offset);
    }

    #[test]
    fn explains_what_is_missing() {
        let mut full = pc();
        full.system_min = 385 * GIB;
        assert!(full
            .space(IMAGE)
            .unwrap_err()
            .contains("20.0 GB more free space"));
        let fixed = Computer {
            can_shrink: false,
            ..pc()
        };
        assert!(fixed
            .space(IMAGE)
            .unwrap_err()
            .contains("can't make itself smaller"));
    }

    #[test]
    fn only_supported_pcs_go_ahead() {
        assert_eq!(pc().blocked(), None);
        assert!(Computer {
            uefi: false,
            ..pc()
        }
        .blocked()
        .is_some());
        assert!(Computer { gpt: false, ..pc() }.blocked().is_some());
        assert!(Computer {
            unsupported: Some("no".into()),
            ..pc()
        }
        .blocked()
        .is_some());
        assert!(Computer {
            arch: Arch::Arm,
            ..pc()
        }
        .blocked()
        .is_some());
        assert!(Computer {
            arch: Arch::Arm,
            secure_boot: false,
            ..pc()
        }
        .blocked()
        .is_none());
    }

    #[test]
    fn tells_every_entry_how_it_was_started() {
        let grub = "set default=0\nmenuentry \"Install\" {\n\tlinux /live/vmlinuz-7 boot=live \n\tinitrd /live/initrd.img-7\n}\n";
        let arranged = arrange(grub, &argument("{AB-CD}"));
        assert!(arranged.contains(
            "\tlinux /live/vmlinuz-7 boot=live innos.setup=AB-CD\n\tinitrd /live/initrd.img-7\n"
        ));
    }

    #[test]
    #[ignore = "needs a built image in INNOS_ISO"]
    fn copies_a_real_image() {
        let mut iso = Iso::open(Path::new(&std::env::var("INNOS_ISO").unwrap())).unwrap();
        let grub = format!("{MARK}\n{}", iso.text(GRUB).unwrap());
        let arch = if iso.files.iter().any(|f| f.path == "EFI/boot/bootaa64.efi") {
            Arch::Arm
        } else {
            Arch::Pc
        };
        let files = wanted(&grub, &iso.files, arch).unwrap();
        let to = std::path::PathBuf::from(std::env::var("INNOS_OUT").unwrap());
        copy(&mut iso, &files, &to, "innos.setup=x", &Job::default()).unwrap();
    }

    /// Changes this PC's disk and boot entries, then puts them back. Only for throwaway machines.
    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    #[ignore = "repartitions the disk the running system is on; needs an image in INNOS_ISO"]
    fn prepares_this_pc_and_undoes_it() {
        let image = std::path::PathBuf::from(std::env::var("INNOS_ISO").unwrap());
        let size = fs::metadata(&image).unwrap().len();
        let before = inspect().unwrap();
        println!("{before:#?}");
        let space = GIB;
        let shrinkable = before.system.size - before.system_min;
        assert!(
            shrinkable > space + setup_size(size) + GIB,
            "{} can only shrink by {} here",
            name(),
            gb(shrinkable)
        );
        // A CI machine's disk can be too full for the room the app leaves Windows, and that doesn't matter here.
        KEEP.with(|keep| keep.set(0));
        let layout = before.layout(space, size).unwrap();
        println!("{layout:?}");
        match prepare(&image, "test", &before, space, size, &Job::default()) {
            Ok(prepared) => {
                let after = inspect().unwrap();
                assert!(after.parts.contains(&layout.setup));
                assert!(layout.system.is_none_or(|size| after.system.size == size));
                assert_eq!(resume().unwrap().as_ref(), Some(&prepared));
                start_next(&prepared).unwrap();
                undo(&prepared).unwrap();
            }
            Err(error) => {
                println!("{error:#}");
                assert!(!before.uefi, "{error:#}");
            }
        }
        let after = inspect().unwrap();
        assert_eq!(after.parts.len(), before.parts.len());
        assert!(after.system.size.abs_diff(before.system.size) <= MIB);
        assert_eq!(resume().unwrap(), None);
    }
}
