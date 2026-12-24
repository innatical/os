//! Keeps the copy of a program that runs, where only root can write and the kernel checks every
//! page against the hash it had when it was added.

use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    package,
    sys::{check, said},
};

pub const ROOT: &str = "/var/lib/innos/programs";
const FS_IOC_ENABLE_VERITY: libc::Ioctl = 0x40806685_u32 as libc::Ioctl;
const FS_IOC_MEASURE_VERITY: libc::Ioctl = 0xc0046686_u32 as libc::Ioctl;
const SHA256: u32 = 1;

pub struct Program {
    /// The program, or the folder of a package's files.
    pub path: PathBuf,
    pub package: bool,
    pub sha256: String,
}

#[derive(Serialize, Deserialize)]
struct Added {
    /// Nothing for a package.
    verity: Option<String>,
}

#[repr(C)]
struct Enable {
    version: u32,
    hash_algorithm: u32,
    block_size: u32,
    salt_size: u32,
    salt_ptr: u64,
    sig_size: u32,
    reserved1: u32,
    sig_ptr: u64,
    reserved2: [u64; 11],
}

#[repr(C)]
struct Measured {
    algorithm: u16,
    size: u16,
    digest: [u8; 64],
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn seal(path: &Path) -> io::Result<()> {
    let file = File::open(path)?;
    let mut ask: Enable = unsafe { std::mem::zeroed() };
    (ask.version, ask.hash_algorithm, ask.block_size) = (1, SHA256, 4096);
    check(unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_ENABLE_VERITY, &ask) }).map(drop)
}

fn measure(path: &Path) -> io::Result<String> {
    let file = File::open(path)?;
    let mut found = Measured {
        algorithm: 0,
        size: 64,
        digest: [0; 64],
    };
    check(unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_MEASURE_VERITY, &mut found) })?;
    Ok(hex(&found.digest[..usize::from(found.size).min(64)]))
}

/// Copies and hashes in one pass, so what's hashed is what runs even if the original changes meanwhile.
/// With `expected`, only a program with that hash is kept.
pub fn add(source: File, root: &Path, expected: Option<&str>) -> io::Result<Program> {
    keep(source, root, expected, None)
}

/// Keeps a Debian package's files, if it has the `program` that starts it.
pub fn add_package(source: File, root: &Path, sha256: &str, program: &str) -> io::Result<Program> {
    keep(source, root, Some(sha256), Some(program))
}

fn keep(
    source: File,
    root: &Path,
    expected: Option<&str>,
    package: Option<&str>,
) -> io::Result<Program> {
    fs::create_dir_all(root)?;
    let staging = root.join(format!(".new-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir(&staging)?;
    let added = place(source, &staging, root, expected, package);
    if added.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    added
}

fn place(
    mut source: File,
    staging: &Path,
    root: &Path,
    expected: Option<&str>,
    package: Option<&str>,
) -> io::Result<Program> {
    if !source.metadata()?.is_file() {
        return Err(io::Error::other("that isn't a file"));
    }
    let copy = staging.join("program");
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&copy)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        out.write_all(&buffer[..n])?;
    }
    out.sync_all()?;
    drop(out);
    fs::set_permissions(&copy, Permissions::from_mode(0o555))?;
    let sha256 = hex(&hash.finalize());
    if expected.is_some_and(|expected| expected != sha256) {
        return Err(io::Error::other("that isn't the expected program"));
    }
    let home = root.join(&sha256);
    if home.exists() {
        fs::remove_dir_all(staging)?;
        return open(&sha256, root);
    }
    let verity = match package {
        Some(program) => {
            let files = staging.join("files");
            package::unpack(&copy, &files)?;
            fs::remove_file(&copy)?;
            if !package::has(&files, program) {
                return Err(io::Error::other("the package doesn't have the app's program"));
            }
            None
        }
        None => {
            said(seal(&copy), "sealing the program")?;
            Some(measure(&copy)?)
        }
    };
    let added = Added { verity };
    fs::write(staging.join("added.json"), serde_json::to_vec(&added)?)?;
    fs::set_permissions(staging, Permissions::from_mode(0o755))?;
    fs::rename(staging, &home)?;
    open(&sha256, root)
}

pub fn open(sha256: &str, root: &Path) -> io::Result<Program> {
    let home = root.join(sha256);
    let added: Added = serde_json::from_slice(&fs::read(home.join("added.json"))?)?;
    let package = added.verity.is_none();
    let path = home.join(if package { "files" } else { "program" });
    if let Some(verity) = added.verity
        && measure(&path)? != verity
    {
        return Err(io::Error::other("the program changed since it was added"));
    }
    Ok(Program {
        path,
        package,
        sha256: sha256.to_owned(),
    })
}
