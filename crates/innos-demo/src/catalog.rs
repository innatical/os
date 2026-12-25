use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

pub const STORE: &str = "https://api.innatical.com/store";
const FRESH: Duration = Duration::from_secs(24 * 60 * 60);
/// The checkout of the store's own repo, when it's beside this one.
const LISTINGS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../apps");

pub fn get(agent: &ureq::Agent, url: &str) -> Result<(Option<String>, Vec<u8>)> {
    let mut reply = agent.get(url).header("user-agent", "innos").call()?;
    let kind = reply.headers().get("content-type").and_then(|v| v.to_str().ok()).map(str::to_owned);
    Ok((kind, reply.body_mut().with_config().limit(32 * 1024 * 1024).read_to_vec()?))
}

/// One of the store's lists, fetched again once a day. An older copy will do when there's no connection.
fn list(agent: &ureq::Agent, name: &str, path: &str) -> Option<Value> {
    let folder = std::env::temp_dir().join("innos-demo");
    let file = folder.join(name);
    let kept = || serde_json::from_slice::<Value>(&std::fs::read(&file).ok()?).ok();
    let age = std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok());
    if age.is_some_and(|age| age < FRESH) && let Some(list) = kept() {
        return Some(list);
    }
    let fetched = get(agent, &format!("{STORE}{path}")).and_then(|(_, body)| Ok((serde_json::from_slice(&body)?, body)));
    match fetched {
        Ok((list, body)) => {
            let _ = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&file, body));
            Some(list)
        }
        Err(error) => {
            eprintln!("couldn't get the store's apps: {error:#}");
            kept()
        }
    }
}

pub fn services(agent: &ureq::Agent) -> Option<Value> {
    list(agent, "services.json", "/services?domains=1")
}

pub fn desktop(agent: &ureq::Agent) -> Option<Value> {
    let mut store = list(agent, "desktop.json", "/desktop?downloads=1")?;
    if let Some(apps) = store["linux"].as_array_mut() {
        add_listings(Path::new(LISTINGS), apps);
    }
    Some(store)
}

fn data_url(kind: &str, file: PathBuf) -> Option<Value> {
    Some(format!("data:{kind};base64,{}", STANDARD.encode(std::fs::read(file).ok()?)).into())
}

/// Adds the icons we've drawn and the apps that aren't from Flathub as the store's repo has them, so
/// they show before they're published.
fn add_listings(repo: &Path, apps: &mut Vec<Value>) {
    let read = |path: PathBuf| serde_json::from_slice::<Value>(&std::fs::read(path).ok()?).ok();
    let Some(listed) = read(repo.join("desktop.json")) else { return };
    for app in listed["downloads"].as_array().into_iter().flatten() {
        let Some(id) = app["id"].as_str() else { continue };
        let folder = repo.join("downloads").join(id);
        let Some(release) = read(folder.join("release.json")) else { continue };
        if apps.iter().any(|a| a["id"] == id) {
            continue;
        }
        let mut entry = app.clone();
        entry["icon"] = data_url("image/png", folder.join("icon.png")).unwrap_or_default();
        entry["art"] = Value::Null;
        entry["verified"] = true.into();
        entry["arches"] = release["files"].as_object().into_iter().flat_map(|files| files.keys().cloned()).collect();
        entry["download"] = json!({ "version": release["version"], "publisher": app["developer"] });
        apps.push(entry);
    }
    for app in apps.iter_mut() {
        if let Some(background) = app["id"].as_str().and_then(|id| listed["backgrounds"].get(id)) {
            app["background"] = background.clone();
        }
    }
    let drawn = [("linux", "flatpak"), ("downloads", "id")]
        .into_iter()
        .flat_map(|(list, key)| listed[list].as_array().into_iter().flatten().map(move |app| (app, key)))
        .filter(|(app, _)| app["art"] == true)
        .filter_map(|(app, key)| app[key].as_str());
    for id in drawn {
        let icon = |name| data_url("image/svg+xml", repo.join("icons").join(id).join(name));
        if let Some(app) = apps.iter_mut().find(|a| a["id"] == id)
            && let (Some(tile), Some(glyph)) = (icon("tile.svg"), icon("glyph.svg"))
        {
            app["art"] = json!({ "tile": tile, "glyph": glyph });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawn_icons_and_new_apps_come_from_the_repo() {
        let repo = std::env::temp_dir().join(format!("innos-demo-listings-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "desktop.json",
            r#"{ "linux": [{ "flatpak": "com.acme.Editor", "art": true }, { "flatpak": "com.acme.Player", "art": true }],
                "downloads": [{ "id": "com.acme.Notes", "name": "Notes", "tagline": "Write", "category": "Work", "developer": "Acme", "art": true }] }"#,
        );
        for id in ["com.acme.Editor", "com.acme.Notes"] {
            write(&format!("icons/{id}/tile.svg"), "tile");
            write(&format!("icons/{id}/glyph.svg"), "glyph");
        }
        write("downloads/com.acme.Notes/release.json", r#"{ "version": "2.1", "files": { "x86_64": {} } }"#);
        write("downloads/com.acme.Notes/icon.png", "icon");

        let mut apps = vec![json!({ "id": "com.acme.Editor", "name": "Editor" }), json!({ "id": "com.acme.Player", "name": "Player" })];
        add_listings(&repo, &mut apps);
        std::fs::remove_dir_all(&repo).unwrap();
        let apps: Vec<api::LinuxApp> = serde_json::from_value(apps.into()).unwrap();
        assert_eq!(apps[0].art.as_ref().unwrap().glyph, "data:image/svg+xml;base64,Z2x5cGg=");
        assert_eq!(apps[1].art, None);
        assert_eq!((apps[2].name.as_str(), apps[2].art.is_some()), ("Notes", true));
        assert_eq!(apps[2].download.as_ref().unwrap().version, "2.1");
        assert_eq!(apps[2].arches, ["x86_64"]);
    }
}
