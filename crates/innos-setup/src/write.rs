use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::{
    drives::{self, Drive},
    job::{Job, Phase},
};

const CHUNK: usize = 4 << 20;
/// Written last, so the drive has no partition table for the system to mount until everything else is there.
const FIRST: u64 = 1 << 20;
const SECTOR: usize = 4096;

fn padded(len: usize) -> usize {
    len.div_ceil(SECTOR) * SECTOR
}

fn fill(source: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut read = 0;
    while read < buf.len() {
        match source.read(&mut buf[read..])? {
            0 => break,
            n => read += n,
        }
    }
    Ok(read)
}

fn lost(error: io::Error) -> anyhow::Error {
    anyhow::Error::new(error).context("The drive stopped responding. Plug it straight into the computer, not through a hub, and try again.")
}

/// Erases the drive and writes the image to it, then reads it back to check. `expect` is the
/// image's SHA-256 when it's known ahead of time.
pub fn write(image: &Path, drive: &Drive, expect: Option<&str>, job: &Job) -> Result<()> {
    let mut source = File::open(image).context("Couldn't open the image.")?;
    let len = source.metadata()?.len();
    if len > drive.size {
        bail!("The image is bigger than this drive.");
    }
    if !drives::list()?.contains(drive) {
        bail!("The drive changed since you picked it. Pick it again.");
    }
    job.start(Phase::Write, len);
    let mut device = drives::open(drive)?;
    let head = len.min(FIRST) as usize;
    let mut first = vec![0; padded(head)];
    source.read_exact(&mut first[..head])?;
    let mut hasher = Sha256::new();
    hasher.update(&first[..head]);
    let mut buf = vec![0; CHUNK];
    let mut done = head as u64;
    device.seek(SeekFrom::Start(head as u64)).map_err(lost)?;
    while done < len {
        let n = fill(&mut source, &mut buf[..CHUNK.min((len - done) as usize)])?;
        if n == 0 {
            bail!("The image ended early.");
        }
        hasher.update(&buf[..n]);
        let size = padded(n);
        buf[n..size].fill(0);
        device.write_all(&buf[..size]).map_err(lost)?;
        done += n as u64;
        job.advance(done)?;
    }
    device.seek(SeekFrom::Start(0)).map_err(lost)?;
    device.write_all(&first).map_err(lost)?;
    drives::flush(&device).map_err(lost)?;
    let written = format!("{:x}", hasher.finalize());
    if expect.is_some_and(|e| e != written) {
        crate::image::forget(image);
        bail!("The saved download was damaged. Try again to download it fresh.");
    }
    drives::settle(&device);
    job.start(Phase::Verify, len);
    device.seek(SeekFrom::Start(0)).map_err(lost)?;
    let mut checker = Sha256::new();
    let mut read = 0u64;
    while read < len {
        let want = CHUNK.min((len - read) as usize);
        let n = fill(&mut device, &mut buf[..padded(want)]).map_err(lost)?;
        if n < want {
            bail!("The drive is smaller than it says.");
        }
        checker.update(&buf[..want]);
        read += want as u64;
        job.advance(read)?;
    }
    drop(device);
    if format!("{:x}", checker.finalize()) != written {
        bail!("What's on the drive doesn't match the image. Try again, or use another USB stick.");
    }
    drives::finish(drive);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pads_to_whole_sectors() {
        assert_eq!(padded(1), 4096);
        assert_eq!(padded(4096), 4096);
        assert_eq!(padded(CHUNK), CHUNK);
    }
}
