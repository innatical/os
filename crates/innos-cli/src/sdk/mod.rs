use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::{Deserialize, Serialize};

pub mod http;

const TARGET: &str = "wasm32-wasip2";
const MANIFEST: &str = "innapp.toml";
const WIT: [(&str, &str); 3] = [
    ("app.wit", include_str!("../../../innos-sdk/wit/app.wit")),
    ("host.wit", include_str!("../../../innos-sdk/wit/host.wit")),
    ("ui.wit", include_str!("../../../innos-sdk/wit/ui.wit")),
];

pub const HELP: &str = "inn os sdk: build native apps for innaticalOS

Usage:
  inn os sdk setup               Check Rust and add the WebAssembly target
  inn os sdk new <name>          Create an app in a new folder
  inn os sdk build               Build the app in this folder into dist/<id>.inapp
  inn os sdk login <address>     Connect to your server with a developer token from
                                 Settings > Developer, like https://adam.innatical.cloud
  inn os sdk push                Build the app and install it on your server
  inn os sdk remove <id>         Remove an app from your server, keeping its data
";

type Result<T> = std::result::Result<T, String>;

pub fn run(args: &[String]) -> Result<()> {
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["setup"] => setup(),
        ["new", name] => new(name),
        ["build"] => build(Path::new(".")).map(|bundle| {
            println!("Built {}", bundle.display());
        }),
        ["login", address] => login(address, None),
        ["login", address, "--token", token] => login(address, Some(token)),
        ["push"] => push(),
        ["remove", id] => remove(id),
        [] | ["help" | "--help" | "-h"] => {
            print!("{HELP}");
            Ok(())
        }
        _ => Err(format!("unknown command\n\n{HELP}")),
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

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    address: String,
    token: String,
    fingerprint: Option<String>,
}

fn config_path() -> Result<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or("couldn't find your home folder")?;
    Ok(base.join("innos").join("cli.json"))
}

fn save(saved: &Saved) -> Result<()> {
    let path = config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(saved).map_err(|e| e.to_string())?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path).map_err(|e| e.to_string())?;
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())
}

fn saved() -> Result<Saved> {
    let text = fs::read_to_string(config_path()?).map_err(|_| {
        "you're not connected to a server. Run `inn os sdk login <address>` first.".to_owned()
    })?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn error_of(reply: &http::Reply) -> String {
    let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap_or_default();
    match (reply.status, body["error"].as_str(), body["detail"].as_str()) {
        (401, _, _) => "the server didn't accept the token. Make a new one in Settings > Developer and run `inn os sdk login` again.".into(),
        (307 | 308, _, _) => "the server wants a secure connection. Use its https:// address.".into(),
        (_, Some(_), Some(detail)) => detail.to_owned(),
        (_, Some(code), None) => code.to_owned(),
        (status, None, _) => format!("the server answered {status}"),
    }
}

fn ask(question: &str) -> Result<String> {
    print!("{question}");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    Ok(answer.trim().to_owned())
}

fn login(address: &str, token: Option<&str>) -> Result<()> {
    let address = address.trim_end_matches('/').to_owned();
    let mut server = http::Server::parse(&address, None)?;
    let token = match token {
        Some(token) => token.to_owned(),
        None => rpassword::prompt_password("Developer token: ").map_err(|e| e.to_string())?,
    };
    let token = token.trim().to_owned();
    let reply = loop {
        match server.send("GET", "/api/dev/check", &token, None) {
            Ok(reply) => break reply,
            Err(http::Failure::Untrusted(fingerprint)) => {
                println!(
                    "This server's certificate isn't from a public authority. Its fingerprint is:\n\n  {fingerprint}\n"
                );
                println!(
                    "Check it matches the fingerprint shown by `sudo inn os fingerprint` on the server."
                );
                if !ask("Trust it? [y/N] ")?.eq_ignore_ascii_case("y") {
                    return Err("not connected".into());
                }
                server.fingerprint = Some(fingerprint);
            }
            Err(http::Failure::Other(error)) => return Err(error),
        }
    };
    if reply.status != 204 {
        return Err(error_of(&reply));
    }
    save(&Saved {
        address: address.clone(),
        token,
        fingerprint: server.fingerprint,
    })?;
    println!("Connected to {address}");
    Ok(())
}

fn connect() -> Result<(Saved, http::Server)> {
    let saved = saved()?;
    let server = http::Server::parse(&saved.address, saved.fingerprint.clone())?;
    Ok((saved, server))
}

fn send(method: &str, path: &str, body: Option<(&str, &[u8])>) -> Result<(String, http::Reply)> {
    let (saved, server) = connect()?;
    let reply = server
        .send(method, path, &saved.token, body)
        .map_err(|failure| match failure {
            http::Failure::Untrusted(_) => {
                "the server's certificate isn't trusted. Run `inn os sdk login` again.".to_owned()
            }
            http::Failure::Other(error) => error,
        })?;
    if !(200..300).contains(&reply.status) {
        return Err(error_of(&reply));
    }
    Ok((saved.address, reply))
}

fn push() -> Result<()> {
    connect()?;
    let bundle = build(Path::new("."))?;
    let bytes = fs::read(&bundle).map_err(|e| e.to_string())?;
    let (address, reply) = send(
        "POST",
        "/api/dev/apps",
        Some(("application/octet-stream", &bytes)),
    )?;
    let app: serde_json::Value = serde_json::from_slice(&reply.body).unwrap_or_default();
    println!(
        "Installed {} {} on {address}",
        app["name"].as_str().unwrap_or("the app"),
        app["version"].as_str().unwrap_or("")
    );
    Ok(())
}

fn remove(id: &str) -> Result<()> {
    if !valid_id(id) {
        return Err("that isn't an app id".into());
    }
    let (address, _) = send("DELETE", &format!("/api/dev/apps/{id}"), None)?;
    println!("Removed {id} from {address}. Its data is kept.");
    Ok(())
}
