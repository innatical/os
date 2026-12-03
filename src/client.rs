use std::{
    env,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    process::{self, Child, Command, ExitStatus, Output, Stdio},
    sync::Arc,
    thread::sleep,
    time::Duration,
};

use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature},
};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use serde::Deserialize;

use crate::front;

pub const USAGE: &str = "usage: innos connect <server>
       innos install [--archive <innos-linux-*.tar.gz>] <server>

<server> is anything ssh accepts, like user@host or a Host from ~/.ssh/config.";

const INSTALLER: &str = include_str!("../install.sh");
const LATEST: &str = "RELEASES=https://github.com/innatical/os/releases/latest/download";
const INNOS: &str = "/usr/local/bin/innos";
const PORT: u16 = 8090;

type Result<T, E = String> = std::result::Result<T, E>;

pub fn run(command: &str, mut args: impl Iterator<Item = String>) -> Result<()> {
    let mut archive = None;
    let mut server = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--archive" if command == "install" => {
                archive = Some(PathBuf::from(args.next().ok_or(USAGE)?));
            }
            _ if arg.starts_with('-') || server.is_some() => return Err(USAGE.into()),
            _ => server = Some(arg),
        }
    }
    let server = server.ok_or(USAGE)?;
    let archive =
        archive.map(|path| fs::read(&path).map_err(|e| format!("{}: {e}", path.display())));
    let archive = archive.transpose()?;

    let mut ssh = Ssh::open(server)?;
    let sudo = Sudo::find(&ssh)?;
    if command == "install" {
        install(&ssh, &sudo, archive.as_deref())?;
    }
    connect(&mut ssh, &sudo)
}

struct Ssh {
    server: String,
    socket: PathBuf,
    master: Child,
}

impl Ssh {
    fn open(server: String) -> Result<Self> {
        let socket = env::temp_dir().join(format!("innos-{}.sock", process::id()));
        let mut master = Command::new("ssh")
            .args(["-M", "-N", "-o", "ControlPersist=no", "-S"])
            .arg(&socket)
            .arg("--")
            .arg(&server)
            .spawn()
            .map_err(|e| format!("couldn't run ssh: {e}"))?;
        loop {
            if let Ok(Some(_)) = master.try_wait() {
                return Err("couldn't connect over ssh".into());
            }
            let check = Command::new("ssh")
                .args(["-O", "check", "-S"])
                .arg(&socket)
                .arg("--")
                .arg(&server)
                .stderr(Stdio::null())
                .status();
            if check.is_ok_and(|status| status.success()) {
                return Ok(Self {
                    server,
                    socket,
                    master,
                });
            }
            sleep(Duration::from_millis(200));
        }
    }

    fn ssh(&self) -> Command {
        let mut command = Command::new("ssh");
        command
            .args(["-o", "ControlMaster=no", "-S"])
            .arg(&self.socket)
            .arg("--")
            .arg(&self.server);
        command
    }

    fn feed(&self, mut command: Command, input: &[u8], capture: bool) -> Result<Output> {
        if capture {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        let mut child = command
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("couldn't run ssh: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        stdin
            .write_all(input)
            .map_err(|e| format!("couldn't send to the server: {e}"))?;
        drop(stdin);
        child.wait_with_output().map_err(|e| e.to_string())
    }

    fn run(&self, script: &str, input: &[u8]) -> Result<Output> {
        let mut command = self.ssh();
        command.arg(script);
        self.feed(command, input, true)
    }

    fn stream(&self, script: &str, input: &[u8]) -> Result<ExitStatus> {
        let mut command = self.ssh();
        command.arg(script);
        Ok(self.feed(command, input, false)?.status)
    }

    fn forward(&self, local: u16, remote: SocketAddr) -> Result<()> {
        let output = Command::new("ssh")
            .args(["-O", "forward", "-S"])
            .arg(&self.socket)
            .arg("-L")
            .arg(format!(
                "127.0.0.1:{local}:[{}]:{}",
                remote.ip(),
                remote.port()
            ))
            .arg("--")
            .arg(&self.server)
            .output()
            .map_err(|e| e.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "couldn't open a tunnel on port {local}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }

    fn alive(&mut self) -> Result<()> {
        match self.master.try_wait() {
            Ok(None) => Ok(()),
            _ => Err("the ssh connection closed".into()),
        }
    }

    fn wait(&mut self) {
        let _ = self.master.wait();
    }
}

impl Drop for Ssh {
    fn drop(&mut self) {
        let _ = Command::new("ssh")
            .args(["-O", "exit", "-S"])
            .arg(&self.socket)
            .arg("--")
            .arg(&self.server)
            .stderr(Stdio::null())
            .status();
        let _ = self.master.wait();
        let _ = fs::remove_file(&self.socket);
    }
}

enum Sudo {
    Root,
    Passwordless,
    Password(String),
}

impl Sudo {
    fn find(ssh: &Ssh) -> Result<Self> {
        let id = ssh.run("id -u", b"")?;
        if String::from_utf8_lossy(&id.stdout).trim() == "0" {
            return Ok(Self::Root);
        }
        if ssh.run("sudo -n true", b"")?.status.success() {
            return Ok(Self::Passwordless);
        }
        for _ in 0..3 {
            let password = ask(&format!("sudo password on {}: ", ssh.server))?;
            let sudo = Self::Password(password);
            let (script, input) = sudo.wrap("true");
            if ssh.run(&script, &input)?.status.success() {
                return Ok(sudo);
            }
            eprintln!("That password didn't work.");
        }
        Err("sudo didn't accept the password".into())
    }

    fn wrap(&self, script: &str) -> (String, Vec<u8>) {
        match self {
            Self::Root => (script.into(), Vec::new()),
            Self::Passwordless => (format!("sudo -n {script}"), Vec::new()),
            Self::Password(password) => (
                format!("sudo -S -k -p '' {script}"),
                format!("{password}\n").into_bytes(),
            ),
        }
    }
}

fn ask(prompt: &str) -> Result<String> {
    let tty = || File::open("/dev/tty").map_err(|e| format!("can't ask for a password: {e}"));
    let stty = |arg: &str| -> Result<()> {
        Command::new("stty")
            .arg(arg)
            .stdin(tty()?)
            .status()
            .map_err(|e| e.to_string())
            .map(drop)
    };
    eprint!("{prompt}");
    stty("-echo")?;
    let mut line = String::new();
    let read = BufReader::new(tty()?).read_line(&mut line);
    stty("echo")?;
    eprintln!();
    read.map_err(|e| e.to_string())?;
    Ok(line.trim_end_matches(['\r', '\n']).into())
}

fn installer(pinned: bool) -> String {
    let release = format!(
        "RELEASES=https://github.com/innatical/os/releases/download/v{}",
        env!("CARGO_PKG_VERSION")
    );
    if pinned {
        INSTALLER.replacen(LATEST, &release, 1)
    } else {
        INSTALLER.into()
    }
}

fn install(ssh: &Ssh, sudo: &Sudo, archive: Option<&[u8]>) -> Result<()> {
    let made = ssh.run("mktemp -d", b"")?;
    let dir = String::from_utf8_lossy(&made.stdout).trim().to_owned();
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._-".contains(c);
    if !made.status.success() || !dir.starts_with('/') || !dir.chars().all(safe) {
        return Err("couldn't make a temporary folder on the server".into());
    }
    let upload = |name: &str, data: &[u8]| -> Result<()> {
        if ssh
            .run(&format!("cat > {dir}/{name}"), data)?
            .status
            .success()
        {
            Ok(())
        } else {
            Err(format!("couldn't upload {name}"))
        }
    };
    let result = (|| {
        upload("install.sh", installer(archive.is_none()).as_bytes())?;
        let mut script = format!("sh {dir}/install.sh --connect");
        if let Some(archive) = archive {
            upload("innos.tar.gz", archive)?;
            script.push_str(&format!(" {dir}/innos.tar.gz"));
        }
        let (script, input) = sudo.wrap(&script);
        if ssh.stream(&script, &input)?.success() {
            Ok(())
        } else {
            Err("innatical OS didn't install".into())
        }
    })();
    let _ = ssh.run(&format!("rm -rf {dir}"), b"");
    result
}

#[derive(Deserialize)]
struct Info {
    mode: Mode,
    dial: SocketAddr,
    setup_code: Option<String>,
    fingerprint: String,
    address: Option<String>,
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Setup,
    Local,
    Cloud,
}

fn read_info(ssh: &Ssh, sudo: &Sudo) -> Result<Info> {
    for _ in 0..10 {
        let (script, input) = sudo.wrap(&format!("{INNOS} connect-info"));
        let output = ssh.run(&script, &input)?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            return Err(
                if output.status.code() == Some(127) || error.contains("not found") {
                    format!(
                        "innatical OS isn't installed there. Run: innos install {}",
                        ssh.server
                    )
                } else if error.contains("usage:") {
                    format!(
                        "innatical OS there is too old. Run: innos install {}",
                        ssh.server
                    )
                } else {
                    format!("couldn't read the server's state: {}", error.trim())
                },
            );
        }
        let info: Info = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
        if info.mode != Mode::Setup || info.setup_code.is_some() {
            return Ok(info);
        }
        sleep(Duration::from_secs(1));
    }
    Err("innatical OS hasn't started. Check: sudo journalctl -u innos".into())
}

fn free_port() -> Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT))
        .or_else(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))
        .map_err(|e| format!("couldn't find a free port: {e}"))?;
    Ok(listener.local_addr().map_err(|e| e.to_string())?.port())
}

fn connect(ssh: &mut Ssh, sudo: &Sudo) -> Result<()> {
    let info = read_info(ssh, sudo)?;
    if info.mode == Mode::Cloud {
        let address = info
            .address
            .unwrap_or_else(|| "your innatical Cloud address".into());
        println!("This server is linked to innatical Cloud. Open https://{address}");
        return Ok(());
    }
    let port = free_port()?;
    ssh.forward(port, info.dial)?;
    if !reachable(port) {
        return Err("the tunnel opened but can't reach innatical OS. Check that the server's sshd allows AllowTcpForwarding.".into());
    }

    if info.mode == Mode::Setup {
        let code = info.setup_code.unwrap_or_default();
        open(&format!("http://localhost:{port}/#code={code}"));
        println!("Setting up at http://localhost:{port}");
        println!("Keep this running until you're done, then press Ctrl-C.");
        loop {
            sleep(Duration::from_secs(1));
            ssh.alive()?;
            match status(port) {
                Ok(Status::Setup) | Err(_) => {}
                Ok(Status::Local) => break,
                Ok(Status::Cloud(address)) => {
                    println!("Linked to innatical Cloud. Your server is at {address}");
                    println!("You can press Ctrl-C once your browser has taken you there.");
                    ssh.wait();
                    return Ok(());
                }
            }
        }
    }

    let info = read_info(ssh, sudo)?;
    check_certificate(port, &info.fingerprint)?;
    println!("The server's certificate checks out: {}", info.fingerprint);
    println!(
        "Your browser will warn you because the server made it itself. It's safe to continue."
    );
    let mut url = format!("https://localhost:{port}/");
    if let Some(code) = info.setup_code {
        url.push_str(&format!("#code={code}"));
    }
    open(&url);
    println!("Open {}", url.split('#').next().unwrap_or(&url));
    println!("Keep this running while you use it, then press Ctrl-C.");
    ssh.wait();
    Ok(())
}

fn reachable(port: u16) -> bool {
    for _ in 0..5 {
        if status(port).is_ok() {
            return true;
        }
        sleep(Duration::from_millis(500));
    }
    false
}

fn open(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = Command::new(opener)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[derive(Debug, PartialEq, Eq)]
enum Status {
    Setup,
    Local,
    Cloud(String),
}

fn status(port: u16) -> Result<Status> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    write!(
        stream,
        "GET /api/status HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| e.to_string())?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).map_err(|e| e.to_string())?;
    parse_status(&String::from_utf8_lossy(&reply))
}

fn parse_status(reply: &str) -> Result<Status> {
    let (head, body) = reply.split_once("\r\n\r\n").ok_or("no reply")?;
    let mut lines = head.lines();
    let code = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .ok_or("no status")?;
    if code.starts_with('3') {
        let location = lines
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("location"))
            .map(|(_, value)| value.trim().to_owned())
            .ok_or("no location")?;
        return Ok(if location.starts_with("https://localhost:") {
            Status::Local
        } else {
            Status::Cloud(location)
        });
    }
    #[derive(Deserialize)]
    struct Reply {
        mode: Mode,
    }
    let reply: Reply = serde_json::from_str(body).map_err(|e| e.to_string())?;
    Ok(match reply.mode {
        Mode::Setup => Status::Setup,
        Mode::Local => Status::Local,
        Mode::Cloud => Status::Cloud(String::new()),
    })
}

#[derive(Debug)]
struct Pinned {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if front::fingerprint(end_entity) == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the certificate doesn't match the server's".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn check_certificate(port: u16, fingerprint: &str) -> Result<()> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier = Pinned {
        fingerprint: fingerprint.into(),
        provider: provider.clone(),
    };
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let name = ServerName::try_from("localhost").map_err(|e| e.to_string())?;
    let mut tls = ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    while tls.is_handshaking() {
        tls.complete_io(&mut stream)
            .map_err(|e| format!("couldn't check the server's certificate: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_mode_from_status() {
        let setup = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{\"mode\":\"setup\",\"setup_required\":true}";
        assert_eq!(parse_status(setup), Ok(Status::Setup));
        let local = "HTTP/1.1 307 Temporary Redirect\r\nlocation: https://localhost:8090/\r\n\r\n";
        assert_eq!(parse_status(local), Ok(Status::Local));
        let cloud =
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://adam.innatical.cloud/\r\n\r\n";
        assert_eq!(
            parse_status(cloud),
            Ok(Status::Cloud("https://adam.innatical.cloud/".into()))
        );
    }

    #[test]
    fn pins_the_installer_to_this_release() {
        assert!(INSTALLER.contains(LATEST));
        let pinned = installer(true);
        assert!(!pinned.contains(LATEST));
        assert!(pinned.contains(&format!("/download/v{}", env!("CARGO_PKG_VERSION"))));
    }
}
