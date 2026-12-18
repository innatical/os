use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use aws_lc_rs::digest::{SHA256, digest};
use axum::http::StatusCode;
use innos_look::{Accent, Wallpaper};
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
}

impl Wanted {
    pub fn parse(style: &str, accent: &str, dark: bool, width: u32) -> Option<Self> {
        let kind = Wallpaper::named(style);
        let known = kind.name() == style && kind != Wallpaper::Custom;
        let fits = innos_look::WIDTHS.contains(&width);
        let accent = Accent::from_param(accent)?;
        (known && fits).then_some(Self {
            kind,
            accent,
            dark,
            width,
        })
    }

    fn file(&self, dir: &Path) -> PathBuf {
        let key = format!(
            "{VERSION}\n{}\n{}\n{}\n{}",
            self.kind.name(),
            self.accent.param(),
            self.dark,
            self.width
        );
        let hash = digest(&SHA256, key.as_bytes());
        let name: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        dir.join(format!("{name}.jpg"))
    }
}

pub async fn image(data_dir: &Path, wanted: Wanted) -> Result<Vec<u8>> {
    let dir = data_dir.join("wallpapers");
    let file = wanted.file(&dir);
    if let Some(bytes) = cached(&file)? {
        return Ok(bytes);
    }
    let _turn = RENDERING.acquire().await.map_err(AppError::internal)?;
    if let Some(bytes) = cached(&file)? {
        return Ok(bytes);
    }
    let rendered = tokio::task::spawn_blocking(move || {
        let bytes = innos_look::render(&wanted.accent, wanted.dark, wanted.kind, wanted.width)
            .map_err(|_| AppError::Api(StatusCode::BAD_REQUEST, "invalid_wallpaper"))?;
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
        assert!(Wanted::parse("aurora", MOSS, true, 1920).is_some());
        assert!(Wanted::parse("custom", MOSS, true, 1920).is_none());
        assert!(Wanted::parse("nope", MOSS, true, 1920).is_none());
        assert!(Wanted::parse("lines", MOSS, true, 1921).is_none());
        assert!(Wanted::parse("lines", "1f9a5c", true, 1920).is_none());
    }

    #[tokio::test]
    async fn renders_once_and_keeps_a_few() {
        let dir = std::env::temp_dir().join(format!("innos-wallpaper-{}", uuid::Uuid::new_v4()));
        let wanted = || Wanted::parse("lines", MOSS, false, 480).unwrap();
        let first = image(&dir, wanted()).await.unwrap();
        let file = wanted().file(&dir.join("wallpapers"));
        assert_eq!(fs::read(&file).unwrap(), first);
        assert_eq!(image(&dir, wanted()).await.unwrap(), first);
        for i in 0..KEEP + 3 {
            fs::write(dir.join("wallpapers").join(format!("old-{i}.jpg")), b"x").unwrap();
        }
        trim(&dir.join("wallpapers")).unwrap();
        assert_eq!(fs::read_dir(dir.join("wallpapers")).unwrap().count(), KEEP);
        fs::remove_dir_all(dir).unwrap();
    }
}
