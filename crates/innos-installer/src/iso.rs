use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use anyhow::{bail, Context, Result};

const SECTOR: u64 = 2048;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    extents: Vec<(u64, u64)>,
}

/// Reads an ISO 9660 image with Rock Ridge names, which Windows doesn't show.
pub struct Iso<R = File> {
    source: R,
    skip: usize,
    pub files: Vec<Entry>,
}

struct Record {
    name: String,
    extent: (u64, u64),
    dir: bool,
    more: bool,
}

impl Iso {
    pub fn open(path: &Path) -> Result<Self> {
        Self::read(File::open(path).context("Couldn't open the image.")?)
    }
}

impl<R: Read + Seek> Iso<R> {
    fn read(source: R) -> Result<Self> {
        let mut iso = Self {
            source,
            skip: 0,
            files: Vec::new(),
        };
        let volume = iso
            .bytes(16 * SECTOR, SECTOR)
            .context("That isn't an innaticalOS image.")?;
        if &volume[..6] != b"\x01CD001" {
            bail!("That isn't an innaticalOS image.");
        }
        let root = extent(&volume[156..190]);
        let first = iso.bytes(root.0, SECTOR)?;
        let area = &first[34..usize::from(first[0]).max(34)];
        if area.starts_with(b"SP") && area.len() >= 7 {
            iso.skip = area[6].into();
        }
        iso.walk(root, "", 0)?;
        Ok(iso)
    }

    pub fn copy(&mut self, entry: &Entry, mut each: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let mut buf = vec![0; 4 << 20];
        for &(at, len) in &entry.extents {
            self.source.seek(SeekFrom::Start(at))?;
            let mut left = len;
            while left > 0 {
                let want = buf.len().min(left as usize);
                self.source
                    .read_exact(&mut buf[..want])
                    .context("The image ended early.")?;
                each(&buf[..want])?;
                left -= want as u64;
            }
        }
        Ok(())
    }

    pub fn text(&mut self, path: &str) -> Result<String> {
        let entry = self
            .files
            .iter()
            .find(|f| f.path == path)
            .cloned()
            .with_context(|| format!("The image has no {path}."))?;
        let mut out = Vec::new();
        self.copy(&entry, |part| {
            out.extend_from_slice(part);
            Ok(())
        })?;
        Ok(String::from_utf8(out)?)
    }

    fn bytes(&mut self, at: u64, len: u64) -> Result<Vec<u8>> {
        let mut buf = vec![0; len as usize];
        self.source.seek(SeekFrom::Start(at))?;
        self.source.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn walk(&mut self, dir: (u64, u64), parent: &str, depth: usize) -> Result<()> {
        if depth > 16 || dir.1 > 64 << 20 {
            bail!("The image's folders aren't readable.");
        }
        let data = self.bytes(dir.0, dir.1)?;
        let mut open: Option<Entry> = None;
        for sector in data.chunks(SECTOR as usize) {
            let mut at = 0;
            while at < sector.len() && sector[at] != 0 {
                let len = usize::from(sector[at]);
                if len < 34 || at + len > sector.len() {
                    bail!("The image's folders aren't readable.");
                }
                let raw = &sector[at..at + len];
                at += len;
                let Some(record) = self.record(raw)? else {
                    continue;
                };
                if record.name.is_empty()
                    || record.name.contains(['/', '\\', ':'])
                    || record.name == ".."
                {
                    bail!("The image has a file with an unusable name.");
                }
                let path = if parent.is_empty() {
                    record.name
                } else {
                    format!("{parent}/{}", record.name)
                };
                if record.dir {
                    self.walk(record.extent, &path, depth + 1)?;
                    continue;
                }
                let entry = open.get_or_insert_with(|| Entry {
                    path,
                    size: 0,
                    extents: Vec::new(),
                });
                entry.size += record.extent.1;
                entry.extents.push(record.extent);
                if !record.more {
                    self.files.extend(open.take());
                }
            }
        }
        Ok(())
    }

    fn record(&mut self, raw: &[u8]) -> Result<Option<Record>> {
        let length = usize::from(raw[32]);
        let Some(plain) = raw.get(33..33 + length) else {
            bail!("The image's folders aren't readable.")
        };
        if matches!(plain, [0] | [1]) {
            return Ok(None);
        }
        let extra = 33 + length + usize::from(length % 2 == 0) + self.skip;
        let name = match self.long_name(raw.get(extra..).unwrap_or_default().to_vec())? {
            Some(name) => name,
            None => String::from_utf8_lossy(plain)
                .split(';')
                .next()
                .unwrap_or_default()
                .trim_end_matches('.')
                .to_owned(),
        };
        Ok(Some(Record {
            name,
            extent: extent(raw),
            dir: raw[25] & 2 != 0,
            more: raw[25] & 0x80 != 0,
        }))
    }

    fn long_name(&mut self, mut area: Vec<u8>) -> Result<Option<String>> {
        let mut name = Vec::new();
        for _ in 0..16 {
            let mut next = None;
            let mut rest = area.as_slice();
            while rest.len() >= 4 {
                let len = usize::from(rest[2]);
                if len < 4 || len > rest.len() {
                    break;
                }
                match &rest[..2] {
                    b"NM" if len > 5 => name.extend_from_slice(&rest[5..len]),
                    b"CE" if len >= 28 => {
                        next = Some((word(&rest[4..]), word(&rest[12..]), word(&rest[20..])))
                    }
                    b"ST" => break,
                    _ => {}
                }
                rest = &rest[len..];
            }
            let Some((block, offset, len)) = next else {
                break;
            };
            if len > 1 << 16 {
                bail!("The image's folders aren't readable.");
            }
            area = self.bytes(block * SECTOR + offset, len)?;
        }
        Ok((!name.is_empty()).then(|| String::from_utf8_lossy(&name).into_owned()))
    }
}

fn word(bytes: &[u8]) -> u64 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]).into()
}

fn extent(record: &[u8]) -> (u64, u64) {
    (word(&record[2..]) * SECTOR, word(&record[10..]))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn record(name: &[u8], long: &str, at: u32, size: u32, flags: u8) -> Vec<u8> {
        let mut r = vec![0; 33];
        r[2..6].copy_from_slice(&at.to_le_bytes());
        r[10..14].copy_from_slice(&size.to_le_bytes());
        r[25] = flags;
        r[32] = name.len() as u8;
        r.extend_from_slice(name);
        if name.len().is_multiple_of(2) {
            r.push(0);
        }
        if !long.is_empty() {
            r.extend_from_slice(&[b'N', b'M', long.len() as u8 + 5, 1, 0]);
            r.extend_from_slice(long.as_bytes());
        }
        if r.len() % 2 == 1 {
            r.push(0);
        }
        r[0] = r.len() as u8;
        r
    }

    fn image() -> Vec<u8> {
        let mut image = vec![0; 24 * 2048];
        image[16 * 2048..][..6].copy_from_slice(b"\x01CD001");
        let root = record(&[0], "", 18, 2048, 2);
        image[16 * 2048 + 156..][..34].copy_from_slice(&root[..34]);
        let entries: Vec<u8> = [
            root.clone(),
            record(&[1], "", 18, 2048, 2),
            record(b"LIVE", "live", 19, 2048, 2),
            record(b"README.;1", "", 20, 5, 0),
        ]
        .concat();
        image[18 * 2048..][..entries.len()].copy_from_slice(&entries);
        let live: Vec<u8> = [
            record(b"BIG.;1", "filesystem.squashfs", 21, 2048, 0x80),
            record(b"BIG.;1", "filesystem.squashfs", 22, 3, 0),
        ]
        .concat();
        image[19 * 2048..][..live.len()].copy_from_slice(&live);
        image[20 * 2048..][..5].copy_from_slice(b"hello");
        image[22 * 2048..][..3].copy_from_slice(b"end");
        image
    }

    #[test]
    fn reads_long_names_folders_and_split_files() {
        let mut iso = Iso::read(Cursor::new(image())).unwrap();
        let names: Vec<_> = iso
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.size))
            .collect();
        assert_eq!(names, [("live/filesystem.squashfs", 2051), ("README", 5)]);
        assert_eq!(iso.text("README").unwrap(), "hello");
        let big = iso.files[0].clone();
        let mut out = Vec::new();
        iso.copy(&big, |part| {
            out.extend_from_slice(part);
            Ok(())
        })
        .unwrap();
        assert_eq!((out.len(), &out[2048..]), (2051, b"end".as_slice()));
    }

    #[test]
    fn refuses_other_files() {
        assert!(Iso::read(Cursor::new(vec![0; 40 * 2048])).is_err());
        assert!(Iso::read(Cursor::new(b"short".to_vec())).is_err());
    }
}
