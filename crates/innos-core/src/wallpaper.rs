use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use aws_lc_rs::digest::{SHA256, digest};
use axum::http::StatusCode;
use innos_look::{Accent, PHOTOS, Shape, Wallpaper};
use tokio::sync::Semaphore;

use crate::{
    VERSION,
    error::{AppError, Result},
};

/// Only the desktop comes with these.
const PHOTO_DIR: &str = "/usr/share/innos/wallpapers";

const KEEP: usize = 48;

static RENDERING: Semaphore = Semaphore::const_new(1);

pub struct Wanted {
    pub kind: Wallpaper,
    pub accent: Accent,
    pub dark: bool,
    pub width: u32,
    pub shape: Option<Shape>,
}

impl Wanted {
    pub fn parse(style: &str, accent: &str, dark: bool, width: u32, shape: Option<Shape>) -> Option<Self> {
        let kind = Wallpaper::named(style);
        let known = kind.name() == style && kind != Wallpaper::Custom;
        let fits = innos_look::WIDTHS.contains(&width) && shape.is_none_or(Shape::known);
        let accent = Accent::from_param(accent)?;
        (known && fits).then_some(Self {
            kind,
            accent,
            dark,
            width,
            shape,
        })
    }

    fn key(&self) -> String {
        if let Wallpaper::Photo(photo) = self.kind {
            return format!("{VERSION}\n{}\n{}\n{:?}", photo.id, self.width, self.shape);
        }
        format!(
            "{VERSION}\n{}\n{}\n{}\n{}\n{:?}",
            self.kind.name(),
            self.accent.param(),
            self.dark,
            self.width,
            self.shape
        )
    }
}

fn file(dir: &Path, key: &[u8]) -> PathBuf {
    let hash = digest(&SHA256, key);
    let name: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{name}.jpg"))
}

/// The photos this computer has.
pub fn photos() -> Vec<&'static str> {
    photos_in(Path::new(PHOTO_DIR))
}

fn photos_in(dir: &Path) -> Vec<&'static str> {
    PHOTOS.iter().map(|photo| photo.id).filter(|id| photo_file(dir, id).is_file()).collect()
}

fn photo_file(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.jpg"))
}

pub async fn image(data_dir: &Path, wanted: Wanted) -> Result<Vec<u8>> {
    image_from(Path::new(PHOTO_DIR), data_dir, wanted).await
}

async fn image_from(photos: &Path, data_dir: &Path, wanted: Wanted) -> Result<Vec<u8>> {
    let dir = data_dir.join("wallpapers");
    let file = file(&dir, wanted.key().as_bytes());
    if let Wallpaper::Photo(photo) = wanted.kind {
        let original = photo_file(photos, photo.id);
        if wanted.width == innos_look::WIDTHS[0]
            && wanted.shape.is_none()
            && let Some(small) = cached(&photo_file(&photos.join("small"), photo.id))?
        {
            return Ok(small);
        }
        return kept(dir, file, move || {
            let bytes = fs::read(original).map_err(|e| e.to_string())?;
            innos_look::photo(bytes, wanted.width, wanted.shape)
        })
        .await;
    }
    kept(dir, file, move || {
        innos_look::render(&wanted.accent, wanted.dark, wanted.kind, wanted.width, wanted.shape)
    })
    .await
}

/// Someone's own picture, sized for their screen. It's kept by what's in it, so a file that changes is sized again.
pub async fn picture(data_dir: &Path, original: Vec<u8>, shape: Shape) -> Result<Vec<u8>> {
    let dir = data_dir.join("wallpapers");
    let key = format!("{VERSION}\n{shape:?}\n");
    let file = file(&dir, &[key.as_bytes(), &original].concat());
    kept(dir, file, move || innos_look::picture(&original, shape)).await
}

async fn kept(
    dir: PathBuf,
    file: PathBuf,
    make: impl FnOnce() -> std::result::Result<Vec<u8>, String> + Send + 'static,
) -> Result<Vec<u8>> {
    if let Some(bytes) = cached(&file)? {
        return Ok(bytes);
    }
    let _turn = RENDERING.acquire().await.map_err(AppError::internal)?;
    if let Some(bytes) = cached(&file)? {
        return Ok(bytes);
    }
    let rendered = tokio::task::spawn_blocking(move || {
        let bytes = make().map_err(|_| AppError::Api(StatusCode::BAD_REQUEST, "invalid_wallpaper"))?;
        fs::create_dir_all(&dir)?;
        let partial = file.with_extension("partial");
        fs::write(&partial, &bytes)?;
        fs::rename(&partial, &file)?;
        trim(&dir)?;
        Ok::<_, AppError>(bytes)
    })
    .await
    .map_err(AppError::internal)??;
    Ok(rendered)
}

fn cached(file: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(file) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn trim(dir: &Path) -> io::Result<()> {
    let mut files: Vec<(SystemTime, PathBuf)> = fs::read_dir(dir)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.path()))
        })
        .collect();
    if files.len() <= KEEP {
        return Ok(());
    }
    files.sort();
    for (_, path) in &files[..files.len() - KEEP] {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOSS: &str = "1f9a5c,7fd9a4,03110a,f2fbf5";

    #[test]
    fn only_known_wallpapers_and_widths() {
        assert!(Wanted::parse("aurora", MOSS, true, 1920, None).is_some());
        assert!(Wanted::parse("custom", MOSS, true, 1920, None).is_none());
        assert!(Wanted::parse("nope", MOSS, true, 1920, None).is_none());
        assert!(Wanted::parse("lines", MOSS, true, 1921, None).is_none());
        assert!(Wanted::parse("lines", "1f9a5c", true, 1920, None).is_none());
        let shape = |across| Some(Shape { across, down: 2400 });
        assert!(Wanted::parse("lines", MOSS, true, 1920, shape(1200)).is_some());
        assert!(Wanted::parse("lines", MOSS, true, 1920, shape(1201)).is_none());
    }

    #[tokio::test]
    async fn photos_are_sized_whatever_the_accent() {
        let dir = std::env::temp_dir().join(format!("innos-photos-{}", uuid::Uuid::new_v4()));
        let photos = dir.join("photos");
        let wanted = |accent, width, shape| Wanted::parse("milky-way", accent, true, width, shape).unwrap();
        assert!(photos_in(&photos).is_empty());
        assert!(image_from(&photos, &dir, wanted(MOSS, 480, None)).await.is_err());

        fs::create_dir_all(&photos).unwrap();
        let drawn = Wanted::parse("lines", MOSS, true, 1440, None).unwrap();
        let original = image(&dir, drawn).await.unwrap();
        fs::write(photo_file(&photos, "milky-way"), &original).unwrap();
        assert_eq!(photos_in(&photos), ["milky-way"]);

        assert_eq!(image_from(&photos, &dir, wanted(MOSS, 3840, None)).await.unwrap(), original);
        let small = image_from(&photos, &dir, wanted(MOSS, 480, None)).await.unwrap();
        assert!(small.len() < original.len());
        let tall = Some(Shape { across: 240, down: 480 });
        assert_ne!(image_from(&photos, &dir, wanted(MOSS, 480, tall)).await.unwrap(), small);
        let plum = "8b3fd9,cba4f2,0d0416,f8f2fd";
        assert_eq!(wanted(plum, 480, None).key(), wanted(MOSS, 480, None).key());

        fs::create_dir_all(photos.join("small")).unwrap();
        fs::write(photo_file(&photos.join("small"), "milky-way"), b"small").unwrap();
        assert_eq!(image_from(&photos, &dir, wanted(MOSS, 480, None)).await.unwrap(), b"small");
        assert_ne!(image_from(&photos, &dir, wanted(MOSS, 480, tall)).await.unwrap(), b"small");
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn renders_once_and_keeps_a_few() {
        let dir = std::env::temp_dir().join(format!("innos-wallpaper-{}", uuid::Uuid::new_v4()));
        let wanted = || Wanted::parse("lines", MOSS, false, 480, None).unwrap();
        let first = image(&dir, wanted()).await.unwrap();
        let file = file(&dir.join("wallpapers"), wanted().key().as_bytes());
        assert_eq!(fs::read(&file).unwrap(), first);
        assert_eq!(image(&dir, wanted()).await.unwrap(), first);
        let shape = Shape { across: 240, down: 480 };
        let sized = picture(&dir, first.clone(), shape).await.unwrap();
        assert!(sized.len() < first.len());
        assert_eq!(picture(&dir, first.clone(), shape).await.unwrap(), sized);
        assert_eq!(fs::read_dir(dir.join("wallpapers")).unwrap().count(), 2);
        assert!(picture(&dir, b"not a picture".to_vec(), shape).await.is_err());
        for i in 0..KEEP + 3 {
            fs::write(dir.join("wallpapers").join(format!("old-{i}.jpg")), b"x").unwrap();
        }
        trim(&dir.join("wallpapers")).unwrap();
        assert_eq!(fs::read_dir(dir.join("wallpapers")).unwrap().count(), KEEP);
        fs::remove_dir_all(dir).unwrap();
    }
}
