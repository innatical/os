//! Apps' icons as [`Picture::glyph`](crate::picture::Picture::glyph) draws them. That takes a while and has nothing to
//! do with the accent color, so each is only made once, and kept on disk where there's a folder for it.

use std::{
    collections::HashMap,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Kind {
    Dark,
    Light,
    /// One that came as a glyph, which is the same for both.
    Ready,
}

#[derive(Default)]
pub(crate) struct Glyphs {
    made: HashMap<u64, Option<Arc<str>>>,
    folder: Option<PathBuf>,
}

/// Changes whenever the code that draws glyphs does, so the ones drawn by older code aren't used.
const VERSION: u64 = fingerprint(include_bytes!("regions.rs"), fingerprint(include_bytes!("picture.rs"), 0xcbf2_9ce4_8422_2325));
const PNG: &str = "data:image/png;base64,";

const fn fingerprint(bytes: &[u8], mut hash: u64) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        hash = (hash ^ bytes[i] as u64).wrapping_mul(0x100_0000_01b3);
        i += 1;
    }
    hash
}

impl Glyphs {
    /// Keeps them in `folder`, and clears out what older versions left there.
    pub fn keep_in(&mut self, folder: &Path) {
        let current = folder.join(format!("{VERSION:016x}"));
        for old in fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()) {
            if old != current {
                let _ = fs::remove_dir_all(old);
            }
        }
        self.folder = fs::create_dir_all(&current).is_ok().then_some(current);
    }

    pub fn get(&mut self, image: &str, kind: Kind, make: impl FnOnce() -> Option<String>) -> Option<Arc<str>> {
        let mut hasher = DefaultHasher::new();
        (image, kind).hash(&mut hasher);
        let key = hasher.finish();
        let folder = self.folder.as_deref();
        self.made
            .entry(key)
            .or_insert_with(|| {
                let file = folder.map(|folder| folder.join(format!("{key:016x}")));
                let kept = file.as_ref().and_then(|file| fs::read_to_string(file).ok()).filter(|glyph| glyph.starts_with(PNG));
                if let Some(glyph) = kept {
                    return Some(glyph.into());
                }
                let glyph = make()?;
                if let Some(file) = file {
                    let partial = file.with_extension(std::process::id().to_string());
                    let _ = fs::write(&partial, &glyph).and_then(|()| fs::rename(&partial, &file));
                }
                Some(glyph.into())
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("innos-glyphs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        folder
    }

    fn glyph(text: &str) -> Option<String> {
        Some(format!("{PNG}{text}"))
    }

    #[test]
    fn each_glyph_is_made_once() {
        let mut glyphs = Glyphs::default();
        let first = glyphs.get("a", Kind::Dark, || glyph("AAAA"));
        assert_eq!(glyphs.get("a", Kind::Dark, || panic!("it was made already")), first);
        assert_ne!(glyphs.get("a", Kind::Light, || glyph("BBBB")), first);
        assert_eq!(glyphs.get("b", Kind::Dark, || None), None);
        assert_eq!(glyphs.get("b", Kind::Dark, || panic!("it can't be made")), None);
    }

    #[test]
    fn they_last_until_the_code_that_draws_them_changes() {
        let folder = folder("kept");
        fs::create_dir_all(folder.join("older")).unwrap();
        let open = || {
            let mut glyphs = Glyphs::default();
            glyphs.keep_in(&folder);
            glyphs
        };
        let first = open().get("a", Kind::Dark, || glyph("AAAA"));
        assert_eq!(open().get("a", Kind::Dark, || panic!("it was kept")), first);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);

        let kept = fs::read_dir(folder.join(format!("{VERSION:016x}"))).unwrap().next().unwrap().unwrap().path();
        fs::write(kept, "").unwrap();
        assert_eq!(open().get("a", Kind::Dark, || glyph("AAAA")), first);
        fs::remove_dir_all(folder).unwrap();
    }
}
