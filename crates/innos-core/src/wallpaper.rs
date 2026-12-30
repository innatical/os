use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use aws_lc_rs::digest::{SHA256, digest};
use axum::http::StatusCode;
use innos_look::{Accent, Shape, Wallpaper};
use tokio::sync::Semaphore;

use crate::{
    VERSION,
    error::{AppError, Result},
};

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

pub async fn image(data_dir: &Path, wanted: Wanted) -> Result<Vec<u8>> {
    let dir = data_dir.join("wallpapers");
    let file = file(&dir, wanted.key().as_bytes());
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
