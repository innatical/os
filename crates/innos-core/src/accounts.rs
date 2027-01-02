use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
};

use aws_lc_rs::rand;
use axum::http::StatusCode;
use password_hash::{PasswordHasher, PasswordVerifier};
use serde::Serialize;
use sha_crypt::ShaCrypt;
use tokio::{io::AsyncWriteExt, process::Command};
use yescrypt::Yescrypt;

use crate::error::{AppError, Result};

const FIRST_UID: u32 = 1000;
const LAST_UID: u32 = 59999;
const SEARCH: [&str; 6] = [
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
];
const SHELLS: [&str; 3] = ["/bin/bash", "/usr/bin/bash", "/bin/sh"];

#[derive(Clone, Debug, Serialize)]
pub struct Account {
    pub name: String,
    pub full_name: String,
    #[serde(skip)]
    pub home: PathBuf,
    #[serde(skip)]
    pub uid: u32,
    #[serde(skip)]
    pub gid: u32,
}

#[derive(Clone)]
pub struct Accounts {
    etc: PathBuf,
    bin: Option<PathBuf>,
}

pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && name.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

pub fn suggest(email: &str) -> String {
    let local = email
        .split('@')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let name: String = local
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .skip_while(|c| !c.is_ascii_lowercase())
        .take(32)
        .collect();
    let name = name.trim_end_matches('-').to_owned();
    if valid_name(&name) {
        name
    } else {
        "owner".into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Yescrypt,
    Sha512,
}

fn hashed(password: &str, method: Method) -> Result<String> {
    let mut salt = [0; 12];
    rand::fill(&mut salt).map_err(AppError::internal)?;
    let hash = match method {
        Method::Yescrypt => Yescrypt::default().hash_password_with_salt(password.as_bytes(), &salt),
        Method::Sha512 => ShaCrypt::SHA512.hash_password_with_salt(password.as_bytes(), &salt),
    };
    Ok(hash.map_err(AppError::internal)?.to_string())
}

fn matches(password: &str, hash: &str) -> bool {
    let password = password.as_bytes();
    if hash.starts_with("$y$") {
        Yescrypt::default().verify_password(password, hash).is_ok()
    } else if hash.starts_with("$6$") {
        ShaCrypt::SHA512.verify_password(password, hash).is_ok()
    } else {
        false
    }
}

/// Macs don't keep people in /etc/passwd.
#[cfg(target_os = "macos")]
fn this_mac() -> Option<Account> {
    let name = std::env::var("USER").ok()?;
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let owner = fs::metadata(&home).ok()?;
    Some(Account {
        full_name: name.clone(),
        name,
        home,
        uid: std::os::unix::fs::MetadataExt::uid(&owner),
        gid: std::os::unix::fs::MetadataExt::gid(&owner),
    })
}

impl Accounts {
    pub fn system() -> Self {
        Self {
            etc: "/etc".into(),
            bin: None,
        }
    }

    pub fn at(etc: PathBuf, bin: PathBuf) -> Self {
        Self {
            etc,
            bin: Some(bin),
        }
    }

    pub fn program(&self, name: &str) -> Option<PathBuf> {
        if let Some(bin) = &self.bin {
            return Some(bin.join(name)).filter(|path| path.is_file());
        }
        let path = std::env::var("PATH").unwrap_or_default();
        path.split(':')
            .chain(SEARCH)
            .map(|dir| Path::new(dir).join(name))
            .find(|path| path.is_file())
    }

    fn login_defs(&self, key: &str) -> Option<String> {
        fs::read_to_string(self.etc.join("login.defs"))
            .ok()?
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with('#'))
            .find_map(|line| {
                let mut parts = line.split_whitespace();
                (parts.next() == Some(key)).then(|| parts.next().map(str::to_owned))?
            })
    }

    fn uids(&self) -> (u32, u32) {
        let read = |key, default| {
            self.login_defs(key)
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        (read("UID_MIN", FIRST_UID), read("UID_MAX", LAST_UID))
    }

    fn method(&self) -> Method {
        match self.login_defs("ENCRYPT_METHOD").as_deref() {
            Some(m) if m.eq_ignore_ascii_case("yescrypt") => Method::Yescrypt,
            _ => Method::Sha512,
        }
    }

    fn passwd(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.etc.join("passwd"))
            .unwrap_or_default()
            .lines()
            .map(|line| line.split(':').map(str::to_owned).collect::<Vec<_>>())
            .filter(|fields| fields.len() == 7)
            .collect()
    }

    pub fn list(&self) -> Vec<Account> {
        let (first, last) = self.uids();
        let mut accounts: Vec<Account> = self
            .passwd()
            .into_iter()
            .filter(|f| {
                let uid = f[2].parse::<u32>().unwrap_or(0);
                let shell = &f[6];
                (first..=last).contains(&uid)
                    && !shell.ends_with("nologin")
                    && !shell.ends_with("false")
                    && Path::new(&f[5]).is_dir()
            })
            .map(|f| Account {
                name: f[0].clone(),
                full_name: f[4].split(',').next().unwrap_or_default().to_owned(),
                home: f[5].clone().into(),
                uid: f[2].parse().unwrap_or(0),
                gid: f[3].parse().unwrap_or(0),
            })
            .collect();
        #[cfg(target_os = "macos")]
        if self.bin.is_none() {
            accounts.extend(this_mac());
        }
        accounts.sort_by(|a, b| a.name.cmp(&b.name));
        accounts
    }

    pub fn find(&self, name: &str) -> Option<Account> {
        self.list().into_iter().find(|account| account.name == name)
    }

    fn taken(&self, name: &str) -> bool {
        self.passwd().iter().any(|f| f[0] == name)
    }

    async fn run(&self, program: &str, args: &[&str], input: Option<String>) -> Result<()> {
        let path = self
            .program(program)
            .ok_or_else(|| AppError::internal(format!("{program} is not installed")))?;
        let mut command = Command::new(path);
        command
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|e| AppError::internal(format!("{program}: {e}")))?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(input.as_bytes()).await?;
        }
        let output = child.wait_with_output().await?;
        if output.status.success() {
            return Ok(());
        }
        Err(AppError::internal(format!(
            "{program}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }

    pub async fn create(
        &self,
        name: &str,
        full_name: &str,
        password: Option<&str>,
    ) -> Result<Account> {
        if !valid_name(name) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
        }
        if self.taken(name) {
            return Err(AppError::Api(StatusCode::CONFLICT, "account_exists"));
        }
        let comment: String = full_name
            .chars()
            .filter(|c| !matches!(c, ':' | ',' | '\n' | '\r'))
            .take(64)
            .collect();
        let shell = SHELLS
            .into_iter()
            .find(|shell| Path::new(shell).is_file())
            .unwrap_or("/bin/sh");
        if self.program("useradd").is_some() {
            let args = [
                "--create-home",
                "--user-group",
                "--shell",
                shell,
                "--comment",
                &comment,
                "--",
                name,
            ];
            self.run("useradd", &args, None).await?;
        } else {
            self.run("adduser", &["-D", "-s", shell, "-g", &comment, name], None)
                .await?;
        }
        if let Some(password) = password {
            let hash = hashed(password, self.method())?;
            self.run("chpasswd", &["-e"], Some(format!("{name}:{hash}\n")))
                .await?;
        }
        self.find(name)
            .ok_or_else(|| AppError::internal(format!("{name} was not created")))
    }

    /// Changes the account's own password, unless it was given a different one from `current`.
    pub async fn change_password(&self, name: &str, current: &str, password: &str) -> Result<()> {
        let shadow = fs::read_to_string(self.etc.join("shadow")).unwrap_or_default();
        let Some(saved) = shadow
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(user, _)| *user == name)
            .and_then(|(_, rest)| rest.split(':').next())
            .map(str::to_owned)
        else {
            return Ok(());
        };
        let (current, password, method) = (current.to_owned(), password.to_owned(), self.method());
        let hash = tokio::task::spawn_blocking(move || {
            matches(&current, &saved).then(|| hashed(&password, method)).transpose()
        })
        .await
        .map_err(AppError::internal)??;
        match hash {
            Some(hash) => self.run("chpasswd", &["-e"], Some(format!("{name}:{hash}\n"))).await,
            None => Ok(()),
        }
    }

    pub fn allow_admin(&self, name: &str, nopass: bool) -> Result<()> {
        if !valid_name(name) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
        }
        let sudo = self.etc.join("sudoers.d");
        if sudo.is_dir() || self.program("sudo").is_some() {
            fs::create_dir_all(&sudo)?;
            let tag = if nopass { "NOPASSWD: " } else { "" };
            let rule = format!("{name} ALL=(ALL:ALL) {tag}ALL\n");
            place(&sudo.join(format!("innos-{name}")), &rule)?;
        }
        let doas = self.etc.join("doas.d");
        if doas.is_dir() {
            let how = if nopass { "nopass" } else { "persist" };
            place(
                &doas.join(format!("innos-{name}.conf")),
                &format!("permit {how} {name}\n"),
            )?;
        }
        Ok(())
    }

    pub async fn rename(&self, old: &str, new: &str) -> Result<()> {
        if !valid_name(old) || !valid_name(new) {
            return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_username"));
        }
        if self.taken(new) {
            return Err(AppError::Api(StatusCode::CONFLICT, "account_exists"));
        }
        let account = self
            .find(old)
            .ok_or_else(|| AppError::internal(format!("{old} doesn't exist")))?;
        let home = account.home.with_file_name(new);
        let home = home.to_string_lossy();
        let args = ["--login", new, "--move-home", "--home", &home, "--", old];
        self.run("usermod", &args, None).await?;
        if self.has_group(old) {
            self.run("groupmod", &["--new-name", new, "--", old], None)
                .await?;
        }
        let sudo = self.etc.join("sudoers.d").join(format!("innos-{old}"));
        if let Ok(rule) = fs::read_to_string(&sudo) {
            let rest = rule.strip_prefix(old).unwrap_or(&rule);
            let path = sudo.with_file_name(format!("innos-{new}"));
            place(&path, &format!("{new}{rest}"))?;
            crate::auth::remove(&sudo)?;
        }
        let doas = self.etc.join("doas.d").join(format!("innos-{old}.conf"));
        if let Ok(rule) = fs::read_to_string(&doas) {
            let how = rule.trim_end().rsplit_once(' ').map_or("", |(how, _)| how);
            let path = doas.with_file_name(format!("innos-{new}.conf"));
            place(&path, &format!("{how} {new}\n"))?;
            crate::auth::remove(&doas)?;
        }
        Ok(())
    }

    fn has_group(&self, name: &str) -> bool {
        fs::read_to_string(self.etc.join("group"))
            .unwrap_or_default()
            .lines()
            .any(|line| line.split(':').next() == Some(name))
    }

    /// Closes or reopens the account for SSH and consoles, keeping its password and files.
    pub async fn set_login(&self, name: &str, open: bool) -> Result<()> {
        if self.find(name).is_none() {
            return Ok(());
        }
        if self.program("usermod").is_none() {
            tracing::warn!(name, "usermod isn't installed, so the account's own sign-in stays as it is");
            return Ok(());
        }
        let expires = if open { "" } else { "1" };
        self.run("usermod", &["--expiredate", expires, "--", name], None)
            .await
    }

    pub fn revoke_admin(&self, name: &str) -> Result<()> {
        if !valid_name(name) {
            return Ok(());
        }
        crate::auth::remove(&self.etc.join("sudoers.d").join(format!("innos-{name}")))?;
        crate::auth::remove(&self.etc.join("doas.d").join(format!("innos-{name}.conf")))?;
        Ok(())
    }
}

fn place(path: &Path, text: &str) -> Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("innos");
    let temp = path.with_file_name(format!(".{name}.tmp"));
    fs::write(&temp, text)?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o440))?;
    fs::rename(&temp, path).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_name("adam"));
        assert!(valid_name("_x-1"));
        assert!(!valid_name("Adam"));
        assert!(!valid_name("1adam"));
        assert!(!valid_name(""));
        assert_eq!(suggest("Ada.Lovelace@example.com"), "ada-lovelace");
        assert_eq!(suggest("42@example.com"), "owner");
    }

    fn scratch() -> PathBuf {
        let mut id = [0u8; 6];
        rand::fill(&mut id).unwrap();
        let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("innos-accounts-{hex}"));
        fs::create_dir_all(dir.join("etc")).unwrap();
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("etc/passwd"), "").unwrap();
        dir
    }

    fn stub(dir: &Path, name: &str, body: &str) {
        let path = dir.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn busybox_systems_use_adduser_and_sha512() {
        let dir = scratch();
        let home = dir.join("home/kim");
        stub(
            &dir,
            "adduser",
            &format!(
                "echo \"adduser $*\" >> {calls}\nmkdir -p {home}\necho \"kim:x:1000:1000::{home}:/bin/sh\" >> {etc}/passwd",
                calls = dir.join("calls").display(),
                home = home.display(),
                etc = dir.join("etc").display(),
            ),
        );
        stub(
            &dir,
            "chpasswd",
            &format!("cat >> {}", dir.join("shadow").display()),
        );
        let accounts = Accounts::at(dir.join("etc"), dir.join("bin"));
        let made = accounts
            .create("kim", "kim", Some("a long enough password"))
            .await
            .unwrap();
        assert_eq!(made.home, home);
        let calls = fs::read_to_string(dir.join("calls")).unwrap();
        assert!(calls.starts_with("adduser -D -s "), "{calls}");
        let line = fs::read_to_string(dir.join("shadow")).unwrap();
        let hash = line.trim().strip_prefix("kim:").unwrap();
        assert!(
            hash.starts_with("$6$") && matches("a long enough password", hash),
            "{hash}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn follows_login_defs_and_grants_admin_where_it_can() {
        let dir = scratch();
        let etc = dir.join("etc");
        fs::write(
            etc.join("login.defs"),
            "# comment\nUID_MIN\t\t500\nUID_MAX 600\nENCRYPT_METHOD YESCRYPT\n",
        )
        .unwrap();
        fs::create_dir_all(dir.join("home/old")).unwrap();
        fs::write(
            etc.join("passwd"),
            format!(
                "old:x:500:500::{}:/bin/sh\nbig:x:1000:1000::/:/bin/sh\n",
                dir.join("home/old").display()
            ),
        )
        .unwrap();
        let accounts = Accounts::at(etc.clone(), dir.join("bin"));
        assert_eq!(accounts.method(), Method::Yescrypt);
        let names: Vec<_> = accounts.list().into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["old"]);

        accounts.allow_admin("old", true).unwrap();
        assert!(!etc.join("sudoers.d").exists(), "no sudo, no sudoers file");
        fs::create_dir_all(etc.join("doas.d")).unwrap();
        fs::create_dir_all(etc.join("sudoers.d")).unwrap();
        accounts.allow_admin("old", true).unwrap();
        assert_eq!(
            fs::read_to_string(etc.join("doas.d/innos-old.conf")).unwrap(),
            "permit nopass old\n"
        );
        assert!(
            fs::read_to_string(etc.join("sudoers.d/innos-old"))
                .unwrap()
                .contains("NOPASSWD")
        );
        accounts.allow_admin("old", false).unwrap();
        assert_eq!(
            fs::read_to_string(etc.join("doas.d/innos-old.conf")).unwrap(),
            "permit persist old\n"
        );
        accounts.revoke_admin("old").unwrap();
        assert!(!etc.join("doas.d/innos-old.conf").exists());
        assert!(!etc.join("sudoers.d/innos-old").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn closes_and_reopens_an_accounts_own_sign_in() {
        let dir = scratch();
        fs::write(dir.join("etc/login.defs"), "UID_MIN 500\n").unwrap();
        fs::write(
            dir.join("etc/passwd"),
            format!("kim:x:500:500::{}:/bin/sh\n", dir.display()),
        )
        .unwrap();
        let accounts = Accounts::at(dir.join("etc"), dir.join("bin"));
        accounts.set_login("kim", false).await.unwrap();
        stub(
            &dir,
            "usermod",
            &format!(r#"echo "$1=[$2] $4" >> {}/calls"#, dir.display()),
        );
        accounts.set_login("kim", false).await.unwrap();
        accounts.set_login("kim", true).await.unwrap();
        accounts.set_login("nobody", false).await.unwrap();
        let calls = fs::read_to_string(dir.join("calls")).unwrap();
        assert_eq!(calls, "--expiredate=[1] kim\n--expiredate=[] kim\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hashes_round_trip() {
        let hash = hashed("a long enough password", Method::Yescrypt).unwrap();
        assert!(hash.starts_with("$y$"));
        let sha = hashed("a long enough password", Method::Sha512).unwrap();
        assert!(sha.starts_with("$6$"), "{sha}");
        assert!(matches("a long enough password", &hash));
        assert!(!matches("wrong", &hash));
        let debian = "$y$j9T$whHUbvQ4m8bg4b5EokZHz/$gUKKrBi0/LoKO2BYCnRRRuX3mekodwEk7I9VPY3uep/";
        assert!(matches("Hello world!", debian));
        assert!(!matches("Hello world", debian));
        assert!(!matches("anything", "!"));
        assert!(!matches("anything", ""));
    }
}
