use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use super::{Computer, Part};

pub const SUPPORTED: bool = false;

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
    fn installed(disk: u32, setup: Part) -> bool;
    fn exists(id: &str) -> bool;
    fn shrink(size: u64) -> ();
    fn grow(size: u64) -> ();
    fn create(disk: u32, part: Part) -> (String, PathBuf);
    fn close(id: &str, folder: &Path) -> ();
    fn remove(disk: u32, id: Option<&str>, part: Part) -> ();
    fn add_entry(disk: u32, sector: u64, id: &str, loader: &str) -> u16;
    fn forget_entry(number: Option<u16>) -> ();
    fn boot_once(number: u16) -> ();
    fn pause_bitlocker() -> ();
    fn restart() -> ();
}
