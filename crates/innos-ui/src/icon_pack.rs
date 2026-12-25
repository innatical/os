//! Finds the person's icon pack, which is a file they keep in their home folder like a wallpaper.

use std::sync::Arc;

use api::{Api, FilesAt, WallpaperImage};
use gpui::App;

use crate::{
    compositor,
    errors::error_text,
    icon_set::{self, Pack},
    picker::{self, Pick, PickFilter},
    prefs,
    session::Session,
};

#[derive(Default)]
struct Chosen {
    source: Option<WallpaperImage>,
    problem: Option<String>,
}

impl gpui::Global for Chosen {}

/// Uses the pack at `source`, or the built-in icons. It takes a moment, as it's read from the person's files.
pub fn show(source: Option<WallpaperImage>, cx: &mut App) {
    if cx.try_global::<Chosen>().and_then(|chosen| chosen.source.as_ref()) == source.as_ref() {
        return;
    }
    match source {
        None => {
            cx.global_mut::<Chosen>().source = None;
            icon_set::set_pack(None);
            cx.refresh_windows();
        }
        Some(source) => load(source, cx),
    }
}

fn load(source: WallpaperImage, cx: &mut App) {
    let Some(api) = cx.try_global::<Session>().map(|s| s.api.clone()) else { return };
    cx.default_global::<Chosen>().source = Some(source.clone());
    cx.spawn(async move |cx| {
        if source.server.is_some() && api.me().is_none() {
            let _ = api.servers().await;
        }
        let at = FilesAt { server: source.server.clone(), system: false };
        let bytes = api.file_bytes(&at, &source.path, None).await.map_err(|error| error_text(&error).to_string());
        cx.update(|cx| {
            if cx.default_global::<Chosen>().source.as_ref() != Some(&source) {
                return;
            }
            match bytes.and_then(|bytes| Pack::read(&bytes, &cx.svg_renderer())) {
                Ok(pack) => use_pack(pack, cx),
                Err(error) => {
                    let chosen = cx.global_mut::<Chosen>();
                    chosen.source = None;
                    chosen.problem = Some(error);
                    icon_set::set_pack(None);
                    cx.refresh_windows();
                }
            }
        });
    })
    .detach();
}

fn use_pack(pack: Pack, cx: &mut App) {
    cx.default_global::<Chosen>().problem = None;
    icon_set::set_pack(Some(Arc::new(pack)));
    cx.refresh_windows();
}

/// Calls `changed` when a pack has been read or put away, for what keeps its own list of icons.
pub fn on_change(cx: &mut App, mut changed: impl FnMut(&mut App) + 'static) {
    cx.observe_global::<Chosen>(move |cx| changed(cx)).detach();
}

pub fn problem(cx: &App) -> Option<String> {
    cx.try_global::<Chosen>()?.problem.clone()
}

pub fn can_choose(cx: &App) -> bool {
    compositor::present(cx) || cx.try_global::<Session>().is_some_and(|s| s.pick_file.is_some())
}

pub fn forget(cx: &mut App) {
    cx.default_global::<Chosen>().problem = None;
    prefs::set_look(|look| look.icon_pack = None, cx);
}

/// Asks for a pack and uses it. In a browser it's uploaded to the person's home first.
pub fn choose(cx: &mut App) {
    let Some(session) = cx.try_global::<Session>() else { return };
    let api = session.api.clone();
    let upload = session.pick_file.clone();
    let local = compositor::present(cx).then(|| {
        let filter = PickFilter {
            name: "Icon packs".into(),
            globs: vec!["*.json".into()],
            mimes: vec!["application/json".into()],
        };
        let pick = Pick {
            title: Some("Choose an icon pack".into()),
            accept_label: Some("Choose".into()),
            filters: vec![filter],
            ..Default::default()
        };
        picker::pick(pick, None, cx)
    });
    let stays = local.is_some();
    cx.spawn(async move |cx| {
        let picked = match (local, upload) {
            (Some(picked), _) => match picked.await {
                Ok(paths) => match paths.and_then(|paths| paths.into_iter().next()) {
                    Some(path) => read(&api, path).await,
                    None => return,
                },
                Err(error) => Err(error),
            },
            (None, Some(pick)) => match pick(".json,application/json", false).await.into_iter().next() {
                Some((name, bytes)) => Ok((name, bytes)),
                None => return,
            },
            (None, None) => return,
        };
        let checked = picked.and_then(|(path, bytes)| {
            let pack = cx.update(|cx| Pack::read(&bytes, &cx.svg_renderer()))?;
            Ok((path, bytes, pack))
        });
        let kept = match checked {
            Ok((path, _, pack)) if stays => Ok((path, pack)),
            Ok((name, bytes, pack)) => keep(&api, &name, bytes).await.map(|path| (path, pack)),
            Err(error) => Err(error),
        };
        cx.update(|cx| match kept {
            Ok((path, pack)) => {
                let source = WallpaperImage { server: api.me(), path };
                cx.default_global::<Chosen>().source = Some(source.clone());
                use_pack(pack, cx);
                prefs::set_look(|look| look.icon_pack = Some(source), cx);
            }
            Err(error) => {
                cx.default_global::<Chosen>().problem = Some(error);
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

async fn read(api: &Api, path: String) -> Result<(String, Vec<u8>), String> {
    let bytes = api.file_bytes(&FilesAt::default(), &path, None).await.map_err(|error| error_text(&error).to_string())?;
    Ok((path, bytes))
}

async fn keep(api: &Api, name: &str, bytes: Vec<u8>) -> Result<String, String> {
    let at = FilesAt::default();
    let places = api.file_places(&at).await.map_err(|error| error_text(&error).to_string())?;
    let home = places.home.ok_or("You don't have a home folder to keep it in.")?;
    let folder = format!("{}/Icon packs", home.trim_end_matches('/'));
    let _ = api.create_folder(&at, &folder).await;
    let path = format!("{folder}/{name}");
    api.upload_file(&at, &path, bytes, true).await.map_err(|error| error_text(&error).to_string())?;
    Ok(path)
}
