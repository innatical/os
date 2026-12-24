use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{anyhow, bail};
use innos_ui_client::NativeApp;
use serde::Deserialize;

use crate::server::{self, Connect, Pick, Server};

const TARGET: &str = "wasm32-wasip2";
const MANIFEST: &str = "innapp.toml";
const WIT: [(&str, &str); 3] = [
    ("app.wit", include_str!("../../../innos-sdk/wit/app.wit")),
    ("host.wit", include_str!("../../../innos-sdk/wit/host.wit")),
    ("ui.wit", include_str!("../../../innos-sdk/wit/ui.wit")),
];

type Result<T> = std::result::Result<T, String>;

#[derive(clap::Subcommand)]
pub enum Sdk {
    /// Checks Rust and adds the WebAssembly target
    Setup,
    /// Creates an app in a new folder
    New { name: String },
    /// Builds the app in this folder into dist/<id>.inapp
    Build,
    /// Connects to a server with a developer token from Settings > Developer
    Login {
        address: String,
        /// Reads the token from stdin
        #[arg(long)]
        stdin: bool,
    },
    /// Builds the app and installs it on your server
    Push,
    /// Removes an app from your server, keeping its data
    Remove { id: String },
}

pub async fn run(command: Sdk, pick: &Pick) -> anyhow::Result<()> {
    let text = |error: String| anyhow!("{error}");
    match command {
        Sdk::Setup => setup().map_err(text),
        Sdk::New { name } => new(&name).map_err(text),
        Sdk::Build => {
            let bundle = build(Path::new(".")).map_err(text)?;
            innterm::done(format!("Built {}", bundle.display()));
            Ok(())
        }
        Sdk::Login { address, stdin } => {
            let connect = Connect { address, stdin, token: true, ..Connect::default() };
            server::connect(connect, pick.fingerprint.as_deref()).await
        }
        Sdk::Push => {
            let server = Server::open(pick).await?;
            let bytes = fs::read(build(Path::new(".")).map_err(text)?)?;
            let sending = innterm::Progress::start(format!("Installing it on {}", server.name));
            let app: NativeApp = match server.developer {
                true => server.upload("/dev/apps", bytes).await?,
                false => server.install_native(bytes).await?,
            };
            sending.done(format!("Installed {} {} on {}", app.name, app.version, server.name));
            Ok(())
        }
        Sdk::Remove { id } => {
            if !valid_id(&id) {
                bail!("that isn't an app id");
            }
            let server = Server::open(pick).await?;
            match server.developer {
                true => server.delete::<serde_json::Value>(&format!("/dev/apps/{id}")).await?,
                false => server.remove_native(&id, false).await?,
            };
            innterm::done(format!("Removed {id} from {}. Its data is kept", server.name));
            Ok(())
        }
    }
}

fn output(command: &mut Command) -> Result<String> {
    let output = command
        .output()
        .map_err(|e| format!("couldn't run {:?}: {e}", command.get_program()))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn setup() -> Result<()> {
    let version = output(Command::new("cargo").arg("--version")).map_err(|_| {
        "Rust isn't installed. Install it from https://rustup.rs and run this again.".to_owned()
    })?;
    println!("Found {}", version.trim());
    let installed = output(Command::new("rustup").args(["target", "list", "--installed"]))
        .map_err(|_| "rustup isn't installed. Install Rust from https://rustup.rs.".to_owned())?;
    if installed.lines().any(|line| line.trim() == TARGET) {
        println!("The {TARGET} target is already installed");
    } else {
        println!("Adding the {TARGET} target");
        output(Command::new("rustup").args(["target", "add", TARGET]))?;
    }
    println!("Ready. Run `inn os sdk new my-app` to start an app.");
    Ok(())
}

fn valid_id(id: &str) -> bool {
    (1..=63).contains(&id.len())
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn title(id: &str) -> String {
    id.split('-')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn new(id: &str) -> Result<()> {
    if !valid_id(id) {
        return Err("use lowercase letters, numbers and hyphens for the name, like my-app".into());
    }
    let dir = PathBuf::from(id);
    if dir.exists() {
        return Err(format!("{id} already exists"));
    }
    let fill = |text: &str| {
        text.replace("{{id}}", id)
            .replace("{{name}}", &title(id))
            .replace("{{crate}}", &id.replace('-', "_"))
    };
    let write = |path: &str, text: &str| -> Result<()> {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap_or(&dir)).map_err(|e| e.to_string())?;
        fs::write(&path, fill(text)).map_err(|e| format!("{}: {e}", path.display()))
    };
    write(
        "Cargo.toml",
        include_str!("../../../innos-sdk/template/Cargo.toml"),
    )?;
    write(
        MANIFEST,
        include_str!("../../../innos-sdk/template/innapp.toml"),
    )?;
    fs::write(
        dir.join("icon.png"),
        include_bytes!("../../../innos-sdk/template/icon.png"),
    )
    .map_err(|e| format!("icon.png: {e}"))?;
    write(
        ".gitignore",
        include_str!("../../../innos-sdk/template/gitignore"),
    )?;
    write(
        "src/lib.rs",
        include_str!("../../../innos-sdk/template/lib.rs"),
    )?;
    for (name, text) in WIT {
        write(&format!("wit/{name}"), text)?;
    }
    println!("Created {id}. Next:\n  cd {id}\n  inn os sdk build");
    Ok(())
}

#[derive(Deserialize)]
struct Artifact {
    reason: String,
    #[serde(default)]
    filenames: Vec<PathBuf>,
}

fn build(dir: &Path) -> Result<PathBuf> {
    let text = fs::read_to_string(dir.join(MANIFEST))
        .map_err(|_| format!("there's no {MANIFEST} here. Run this in your app's folder."))?;
    let mut manifest: toml::Table =
        toml::from_str(&text).map_err(|e| format!("{MANIFEST}: {e}"))?;
    let field = |name: &str| {
        manifest
            .get(name)
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let id = field("id").filter(|id| valid_id(id)).ok_or(format!(
        "{MANIFEST} needs an id of lowercase letters, numbers and hyphens"
    ))?;
    for needed in ["name", "version"] {
        field(needed).ok_or(format!("{MANIFEST} needs a {needed}"))?;
    }
    let version = field("version").unwrap_or_default();
    let icon = field("icon");

    let mut cargo = Command::new("cargo");
    cargo
        .args([
            "build",
            "--release",
            "--target",
            TARGET,
            "--message-format=json-render-diagnostics",
        ])
        .current_dir(dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = cargo
        .spawn()
        .map_err(|e| format!("couldn't run cargo: {e}"))?;
    let mut wasm = None;
    if let Some(stdout) = child.stdout.take() {
        for line in io::BufReader::new(stdout)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if let Ok(artifact) = serde_json::from_str::<Artifact>(&line)
                && artifact.reason == "compiler-artifact"
                && let Some(file) = artifact
                    .filenames
                    .into_iter()
                    .find(|f| f.extension().is_some_and(|e| e == "wasm"))
            {
                wasm = Some(file);
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("the build failed".into());
    }
    let wasm = wasm.ok_or(
        "the build didn't make a .wasm file. Is `crate-type = [\"cdylib\"]` set in Cargo.toml?",
    )?;

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    files.insert(
        "app.wasm".into(),
        fs::read(&wasm).map_err(|e| e.to_string())?,
    );
    manifest.insert("component".into(), "app.wasm".into());
    if let Some(icon) = icon {
        let extension = Path::new(&icon)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| ["png", "webp"].contains(e))
            .ok_or("the icon must be a png or webp file")?;
        let name = format!("icon.{extension}");
        files.insert(
            name.clone(),
            fs::read(dir.join(&icon)).map_err(|e| format!("{icon}: {e}"))?,
        );
        manifest.insert("icon".into(), name.into());
    }
    files.insert(MANIFEST.into(), manifest.to_string().into_bytes());

    let out = dir.join("dist");
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let bundle = out.join(format!("{id}-{version}.inapp"));
    let file = fs::File::create(&bundle).map_err(|e| e.to_string())?;
    let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
        file,
        flate2::Compression::best(),
    ));
    for (name, content) in &files {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive
            .append_data(&mut header, name, content.as_slice())
            .map_err(|e| e.to_string())?;
    }
    archive
        .into_inner()
        .and_then(|gz| gz.finish())
        .map_err(|e| e.to_string())?;
    Ok(bundle)
}
