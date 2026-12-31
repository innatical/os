use std::{
    collections::{HashSet, VecDeque},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use aws_lc_rs::digest;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{RwLock, RwLockReadGuard},
    task::JoinHandle,
};

use innos::error::{AppError, Result};

const MIN: usize = 256 * 1024;
const MAX: usize = 4 * 1024 * 1024;
const MASK: u64 = (1 << 20) - 1;
const IN_FLIGHT: usize = 4;

type Packing = JoinHandle<std::io::Result<(String, Option<Vec<u8>>)>>;

static GEAR: LazyLock<[u64; 256]> = LazyLock::new(|| {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    std::array::from_fn(|_| {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    })
});

pub fn hash(data: &[u8]) -> String {
    digest::digest(&digest::SHA256, data)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn valid(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn cut(data: &[u8]) -> Option<usize> {
    let mut rolling: u64 = 0;
    for (i, byte) in data.iter().enumerate().take(MAX) {
        rolling = (rolling << 1).wrapping_add(GEAR[*byte as usize]);
        if i + 1 >= MIN && rolling & MASK == 0 {
            return Some(i + 1);
        }
    }
    (data.len() >= MAX).then_some(MAX)
}

pub struct Chunks {
    dir: PathBuf,
    collecting: RwLock<()>,
}

impl Chunks {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            collecting: RwLock::new(()),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(&name[..2]).join(name)
    }

    /// Nothing is cleaned up while this is held. A cleanup that starts later sees every backup that was listed before.
    pub async fn writing(&self) -> RwLockReadGuard<'_, ()> {
        self.collecting.read().await
    }

    pub async fn has(&self, name: &str) -> bool {
        valid(name) && fs::try_exists(self.path(name)).await.unwrap_or(false)
    }

    pub async fn file(&self, name: &str) -> Result<PathBuf> {
        if !self.has(name).await {
            return Err(AppError::Api(
                axum::http::StatusCode::NOT_FOUND,
                "backup_not_found",
            ));
        }
        Ok(self.path(name))
    }

    /// How much room these take, and whether all of them are here.
    pub async fn size(&self, names: &HashSet<&String>) -> Result<(u64, bool)> {
        let paths: Vec<PathBuf> = names.iter().map(|name| self.path(name)).collect();
        let measure = move || {
            paths.iter().fold((0, true), |(total, all), path| match std::fs::metadata(path) {
                Ok(meta) => (total + meta.len(), all),
                Err(_) => (total, false),
            })
        };
        tokio::task::spawn_blocking(measure).await.map_err(AppError::internal)
    }

    async fn place(&self, name: &str, packed: &[u8]) -> Result<()> {
        let path = self.path(name);
        if fs::try_exists(&path).await? {
            return Ok(());
        }
        let parent = path.parent().expect("chunks have a folder");
        fs::create_dir_all(parent).await?;
        let partial = path.with_extension(format!("{}.partial", uuid::Uuid::new_v4().simple()));
        fs::write(&partial, packed).await?;
        fs::rename(&partial, &path).await?;
        Ok(())
    }

    pub async fn receive(&self, name: &str, packed: Vec<u8>) -> Result<()> {
        if !valid(name) {
            return Err(AppError::internal("unexpected chunk name"));
        }
        let unpacked =
            tokio::task::spawn_blocking(move || -> std::io::Result<(Vec<u8>, Vec<u8>)> {
                let mut raw = Vec::new();
                GzDecoder::new(packed.as_slice()).read_to_end(&mut raw)?;
                Ok((raw, packed))
            })
            .await
            .map_err(AppError::internal)??;
        let (raw, packed) = unpacked;
        if hash(&raw) != name {
            return Err(AppError::internal("a chunk arrived damaged"));
        }
        let _writing = self.writing().await;
        self.place(name, &packed).await
    }

    pub async fn store(&self, mut from: impl AsyncRead + Unpin) -> Result<Vec<String>> {
        let _writing = self.writing().await;
        let mut names = Vec::new();
        let mut buffer: Vec<u8> = Vec::with_capacity(MAX * 2);
        let mut pending: VecDeque<Packing> = VecDeque::new();
        let mut ended = false;
        loop {
            while !ended && buffer.len() < MAX {
                let start = buffer.len();
                buffer.resize(start + 256 * 1024, 0);
                let read = from.read(&mut buffer[start..]).await?;
                buffer.truncate(start + read);
                ended = read == 0;
            }
            let end = match cut(&buffer) {
                Some(end) => end,
                None if ended && !buffer.is_empty() => buffer.len(),
                None if ended => break,
                None => continue,
            };
            let piece: Vec<u8> = buffer.drain(..end).collect();
            let dir = self.dir.clone();
            pending.push_back(tokio::task::spawn_blocking(move || {
                let name = hash(&piece);
                if dir.join(&name[..2]).join(&name).exists() {
                    return Ok((name, None));
                }
                let mut packed = GzEncoder::new(Vec::new(), Compression::fast());
                packed.write_all(&piece)?;
                Ok((name, Some(packed.finish()?)))
            }));
            if pending.len() >= IN_FLIGHT {
                self.settle(&mut pending, &mut names).await?;
            }
        }
        while !pending.is_empty() {
            self.settle(&mut pending, &mut names).await?;
        }
        Ok(names)
    }

    async fn settle(&self, pending: &mut VecDeque<Packing>, names: &mut Vec<String>) -> Result<()> {
        let job = pending.pop_front().expect("something is pending");
        let (name, packed) = job.await.map_err(AppError::internal)??;
        if let Some(packed) = packed {
            self.place(&name, &packed).await?;
        }
        names.push(name);
        Ok(())
    }

    pub async fn restore(&self, names: &[String], mut to: impl AsyncWrite + Unpin) -> Result<()> {
        let mut pending: VecDeque<JoinHandle<std::io::Result<Vec<u8>>>> = VecDeque::new();
        let mut queue = names.iter();
        loop {
            while pending.len() < IN_FLIGHT {
                let Some(name) = queue.next() else {
                    break;
                };
                let path = self.file(name).await?;
                let expected = name.clone();
                pending.push_back(tokio::task::spawn_blocking(move || {
                    let packed = std::fs::read(path)?;
                    let mut raw = Vec::new();
                    GzDecoder::new(packed.as_slice()).read_to_end(&mut raw)?;
                    if hash(&raw) != expected {
                        return Err(std::io::Error::other("a backup chunk is damaged"));
                    }
                    Ok(raw)
                }));
            }
            let Some(job) = pending.pop_front() else {
                break;
            };
            let raw = job.await.map_err(AppError::internal)??;
            to.write_all(&raw).await?;
        }
        to.shutdown().await?;
        Ok(())
    }

    /// Deletes what no backup needs. `keep` is only asked once nothing else is being written, and `None` leaves everything.
    pub async fn collect(&self, keep: impl Future<Output = Result<Option<HashSet<String>>>>) -> Result<()> {
        let _only = self.collecting.write().await;
        let Some(keep) = keep.await? else {
            return Ok(());
        };
        let Ok(mut folders) = fs::read_dir(&self.dir).await else {
            return Ok(());
        };
        while let Some(folder) = folders.next_entry().await? {
            let mut files = fs::read_dir(folder.path()).await?;
            while let Some(file) = files.next_entry().await? {
                let name = file.file_name().to_string_lossy().into_owned();
                if !keep.contains(&name) {
                    fs::remove_file(file.path()).await?;
                }
            }
        }
        Ok(())
    }
}

pub fn under(backups: &Path) -> PathBuf {
    backups.join(".chunks")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(len: usize, seed: u64) -> Vec<u8> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 33) as u8
            })
            .collect()
    }

    #[tokio::test]
    async fn stores_restores_and_only_adds_what_changed() {
        let dir = std::env::temp_dir().join(format!("innos-chunks-{}", uuid::Uuid::new_v4()));
        let chunks = Chunks::new(dir.clone());
        let original = data(9 * 1024 * 1024, 1);
        let first = chunks.store(original.as_slice()).await.unwrap();
        assert!(first.len() > 2);

        let mut back = Vec::new();
        chunks.restore(&first, &mut back).await.unwrap();
        assert_eq!(back, original);

        let mut changed = original.clone();
        changed.splice(5_000_000..5_000_010, *b"0123456789");
        let second = chunks.store(changed.as_slice()).await.unwrap();
        let new: HashSet<_> = second.iter().filter(|n| !first.contains(n)).collect();
        assert!(
            new.len() <= 2,
            "a small change only adds a chunk or two, got {}",
            new.len()
        );

        chunks
            .collect(async { Ok(Some(second.iter().cloned().collect())) })
            .await
            .unwrap();
        let mut again = Vec::new();
        chunks.restore(&second, &mut again).await.unwrap();
        assert_eq!(again, changed);
        assert!(chunks.restore(&first, &mut Vec::new()).await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_cleanup_decides_after_whoever_is_writing() {
        let dir = std::env::temp_dir().join(format!("innos-chunks-{}", uuid::Uuid::new_v4()));
        let chunks = std::sync::Arc::new(Chunks::new(dir.clone()));
        let listed = std::sync::Arc::new(std::sync::Mutex::new(HashSet::new()));
        let writing = chunks.writing().await;
        let cleaning = tokio::spawn({
            let (chunks, listed) = (chunks.clone(), listed.clone());
            async move { chunks.collect(async { Ok(Some(listed.lock().unwrap().clone())) }).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let name = hash(b"hello");
        chunks.place(&name, b"packed").await.unwrap();
        listed.lock().unwrap().insert(name.clone());
        drop(writing);
        cleaning.await.unwrap().unwrap();
        assert!(chunks.has(&name).await, "it deleted a piece of a backup that was just written");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn refuses_a_damaged_chunk() {
        let dir = std::env::temp_dir().join(format!("innos-chunks-{}", uuid::Uuid::new_v4()));
        let chunks = Chunks::new(dir.clone());
        let mut packed = GzEncoder::new(Vec::new(), Compression::fast());
        packed.write_all(b"hello").unwrap();
        let packed = packed.finish().unwrap();
        assert!(
            chunks
                .receive(&hash(b"other"), packed.clone())
                .await
                .is_err()
        );
        chunks.receive(&hash(b"hello"), packed).await.unwrap();
        assert!(chunks.has(&hash(b"hello")).await);
        let _ = std::fs::remove_dir_all(dir);
    }
}
