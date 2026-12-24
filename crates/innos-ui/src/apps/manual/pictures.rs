use std::{collections::HashMap, io::Cursor, sync::{Arc, LazyLock}};

use gpui::{Image, ImageFormat};

type Picture = (Arc<Image>, (u32, u32));

macro_rules! pictures {
    ($list:ident: $($name:literal),* $(,)?) => {
        const $list: &[(&str, &[u8])] = &[$((
            concat!($name, ".webp"),
            include_bytes!(concat!("../../../../../docs/manual/images/", $name, ".webp")),
        )),*];
    };
}

pictures! { SERVER:
    "backups",
    "cluster",
    "domains",
    "migration",
    "project",
    "reach",
    "secrets",
    "server-alerts",
    "server-app",
    "server-backups",
    "server-database",
    "server-deploy",
    "server-deploy-secrets",
    "server-deploys",
    "server-files",
    "server-home",
    "server-notifications",
    "server-offline",
    "server-people",
    "server-servers",
    "server-services",
    "server-shared",
    "server-source",
    "server-stats",
    "server-tailscale",
    "server-traffic",
    "standby",
}

#[cfg(not(target_arch = "wasm32"))]
pictures! { DESKTOP:
    "desktop-apps",
    "desktop-ask",
    "desktop-control",
    "desktop-files",
    "desktop-home",
    "desktop-keyboard",
    "desktop-lock",
    "desktop-login",
    "desktop-look",
    "desktop-people",
    "desktop-permissions",
    "desktop-search",
    "desktop-secrets",
    "desktop-signin",
    "desktop-split",
    "install-disk",
    "install-how",
    "install-key",
    "install-review",
    "install-start",
    "snap",
    "unlock",
}

#[cfg(target_arch = "wasm32")]
const DESKTOP: &[(&str, &[u8])] = &[];

pub fn files() -> impl Iterator<Item = &'static (&'static str, &'static [u8])> {
    SERVER.iter().chain(DESKTOP)
}

static READ: LazyLock<HashMap<&'static str, Picture>> = LazyLock::new(|| {
    let read = |bytes: &[u8]| {
        let size = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::WebP).into_dimensions().ok()?;
        Some((Arc::new(Image::from_bytes(ImageFormat::Webp, bytes.to_vec())), size))
    };
    files().filter_map(|(name, bytes)| Some((*name, read(bytes)?))).collect()
});

pub fn get(file: &str) -> Option<Picture> {
    READ.get(file).cloned()
}
