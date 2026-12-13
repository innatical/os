use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use super::{Computer, Part};

pub const SUPPORTED: bool = false;

pub fn name() -> &'static str {
    "macOS"
}

macro_rules! unsupported {
    ($(fn $name:ident($($arg:ident: $kind:ty),*) -> $out:ty;)*) => {
        $(pub fn $name($($arg: $kind),*) -> Result<$out> {
            $(let _ = $arg;)*
            bail!("Use a USB stick on this computer.")
        })*
    };
}

unsupported! {
    fn inspect() -> Computer;
    fn folder() -> PathBuf;
    fn installed(disk: &str, setup: Part) -> bool;
    fn exists(id: &str) -> bool;
    fn shrink(size: u64) -> ();
    fn grow(size: u64) -> ();
    fn create(disk: &str, part: Part) -> (String, PathBuf);
    fn close(id: &str, folder: &Path) -> ();
    fn remove(disk: &str, id: Option<&str>, part: Part) -> ();
    fn add_entry(disk: &str, sector: u64, id: &str, loader: &str) -> u16;
    fn forget_entry(number: Option<u16>) -> ();
    fn boot_once(number: u16) -> ();
    fn pause_bitlocker() -> ();
    fn restart() -> ();
}
