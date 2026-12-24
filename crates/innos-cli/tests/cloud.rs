use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread,
};

use aws_lc_rs::digest;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};

#[derive(Default)]
struct World {
    nonce: String,
    visits: u32,
    /// The visit the server takes for things that need a recent sign-in.
    recent: u32,
    signed_in: bool,
}

struct Ask {
    line: String,
    head: String,
    body: String,
}

impl Ask {
    fn header(&self, name: &str) -> &str {
        let found = self.head.lines().find_map(|line| {
            let (key, value) = line.split_once(": ")?;
            key.eq_ignore_ascii_case(name).then_some(value.trim())
        });
        found.unwrap_or_default()
    }
}

/// Plays innatical's API and a server behind innaticalCloud, checking what a real server's gate checks.
fn answer(ask: &Ask, world: &mut World, base: &str) -> (u16, String, Value) {
    let plain = |status: u16, body: Value| (status, String::new(), body);
    let (method, path) = ask.line.split_once(' ').unwrap();
    let path = path.split(' ').next().unwrap();
    if path == "/cloud/servers/s1/visit" {
        assert_eq!(ask.header("authorization"), "Bearer access");
        assert_eq!(ask.header("cookie"), "");
        world.nonce = serde_json::from_str::<Value>(&ask.body).unwrap()["nonce"]
            .as_str()
            .unwrap()
            .to_owned();
        return plain(
            200,
            json!({ "url": format!("{base}/_innos/callback?token=t") }),
        );
    }
    if let Some(query) = path.strip_prefix("/_innos/callback?") {
        assert_eq!(query, "token=t");
        let login = ask
            .header("cookie")
            .strip_prefix("__Host-innos_login=")
            .unwrap();
        let (secret, back) = login.split_once('.').unwrap();
        assert_eq!(back, "/");
        assert_eq!(
            URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, secret.as_bytes())),
            world.nonce
        );
        world.visits += 1;
        world.signed_in = true;
        let cookie = format!(
            "Set-Cookie: __Host-innos_visit=v{}; Path=/; Secure; HttpOnly\r\nLocation: /\r\n",
            world.visits
        );
        return (303, cookie, Value::Null);
    }
    let visit = format!("__Host-innos_visit=v{}", world.visits);
    if !world.signed_in || ask.header("cookie") != visit {
        return plain(401, json!({ "error": "unauthenticated" }));
    }
    assert_eq!(ask.header("authorization"), "");
    assert_eq!(ask.header("origin"), base);
    match (method, path) {
        ("GET", "/api/people") => plain(
            200,
            json!({ "cloud": true, "people": [
            { "id": "p1", "name": "Sam", "role": "standard", "account": "sam" },
        ] }),
        ),
        ("GET", "/api/roles") => plain(
            200,
            json!({ "roles": [], "permissions": [], "people": {} }),
        ),
        ("PUT", "/api/people/p1") if world.visits < world.recent => {
            plain(403, json!({ "error": "reauthentication_required" }))
        }
        ("PUT", "/api/people/p1") => (204, String::new(), Value::Null),
        other => panic!("nobody answers {other:?}"),
    }
}

struct Bed {
    folder: PathBuf,
    world: Arc<Mutex<World>>,
}

impl Bed {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("innos-cli-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("innos")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let world = Arc::new(Mutex::new(World::default()));
        let launcher = folder.join("launcher");
        let account = json!({ "url": base, "token": "access", "email": "sam@example.com" });
        fs::write(&launcher, format!(
            "#!/bin/sh\n[ \"$1\" = whoami ] && echo sam@example.com && exit\n[ \"$1\" = token ] && echo '{account}'\n"
        ))
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        let servers = json!({ "current": base, "servers": [
            { "name": "acme", "address": base, "access": { "kind": "cloud", "id": "s1" } },
        ] });
        fs::write(folder.join("innos/servers.json"), servers.to_string()).unwrap();
        let shared = world.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (world, base) = (shared.clone(), base.clone());
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    while reader.read_line(&mut line).is_ok_and(|read| read > 0) {
                        let mut head = String::new();
                        while reader.read_line(&mut head).unwrap() > 2 {}
                        let mut ask = Ask {
                            line: std::mem::take(&mut line),
                            head,
                            body: String::new(),
                        };
                        let length = ask.header("content-length").parse().unwrap_or(0);
                        let mut body = vec![0; length];
                        reader.read_exact(&mut body).unwrap();
                        ask.body = String::from_utf8(body).unwrap();
                        let (status, headers, body) =
                            answer(&ask, &mut world.lock().unwrap(), &base);
                        let body = if body.is_null() {
                            String::new()
                        } else {
                            body.to_string()
                        };
                        let length = if status == 204 {
                            String::new()
                        } else {
                            format!("Content-Length: {}\r\n", body.len())
                        };
                        write!(
                            &stream,
                            "HTTP/1.1 {status} OK\r\n{headers}{length}\r\n{body}"
                        )
                        .unwrap();
                    }
                });
            }
        });
        Self { folder, world }
    }

    fn inn(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_inn"))
            .arg("os")
            .args(args)
            .env("XDG_CONFIG_HOME", &self.folder)
            .env("INNATICAL_CLI", self.folder.join("launcher"))
            .env("INNATICAL_KEYCHAIN", "off")
            .env_remove("INNOS_SERVER")
            .env_remove("INNOS_TOKEN")
            .output()
            .unwrap()
    }
}

impl Drop for Bed {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn good(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn opens_a_cloud_server_and_keeps_the_visit() {
    let bed = Bed::new("visit");
    let first = bed.inn(&["people"]);
    assert!(good(&first).contains("Sam"));
    let warned =
        |output: &Output| String::from_utf8_lossy(&output.stderr).contains("saved unencrypted");
    assert!(warned(&first));
    let second = bed.inn(&["people"]);
    good(&second);
    assert!(!warned(&second));
    assert_eq!(bed.world.lock().unwrap().visits, 1);

    bed.world.lock().unwrap().signed_in = false;
    good(&bed.inn(&["people"]));
    assert_eq!(bed.world.lock().unwrap().visits, 2);
}

#[test]
fn confirms_changes_with_a_newer_visit() {
    let bed = Bed::new("confirm");
    good(&bed.inn(&["people"]));
    bed.world.lock().unwrap().recent = 2;
    good(&bed.inn(&["people", "role", "sam", "admin"]));
    assert_eq!(bed.world.lock().unwrap().visits, 2);

    bed.world.lock().unwrap().recent = 9;
    let refused = bed.inn(&["people", "role", "sam", "admin"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("inn login"));
}
