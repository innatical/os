use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::{Arc, Mutex},
    time::Duration,
};

use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore, SignatureScheme,
    StreamOwned,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, aws_lc_rs},
    pki_types::{CertificateDer, ServerName, UnixTime},
};

pub enum Failure {
    Untrusted(String),
    Other(String),
}

impl From<String> for Failure {
    fn from(text: String) -> Self {
        Failure::Other(text)
    }
}

pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

pub struct Server {
    secure: bool,
    host: String,
    port: u16,
    pub fingerprint: Option<String>,
}

pub fn fingerprint(cert: &[u8]) -> String {
    let hash = ::aws_lc_rs::digest::digest(&::aws_lc_rs::digest::SHA256, cert);
    hash.as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

impl Server {
    pub fn parse(address: &str, fingerprint: Option<String>) -> Result<Self, String> {
        let (secure, rest) = if let Some(rest) = address.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = address.strip_prefix("http://") {
            (false, rest)
        } else {
            return Err("give the full address, like https://adam.innatical.cloud".into());
        };
        let authority = rest.split('/').next().unwrap_or_default();
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if !host.contains(']') || host.ends_with(']') => (
                host.to_owned(),
                port.parse().map_err(|_| format!("{port} isn't a port"))?,
            ),
            _ => (authority.to_owned(), if secure { 443 } else { 80 }),
        };
        if host.is_empty() {
            return Err("the address has no host".into());
        }
        Ok(Self {
            secure,
            host,
            port,
            fingerprint,
        })
    }

    pub fn send(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<Reply, Failure> {
        let tcp = TcpStream::connect((self.host.trim_matches(['[', ']']), self.port))
            .map_err(|e| format!("couldn't reach {}: {e}", self.host))?;
        tcp.set_read_timeout(Some(Duration::from_secs(300))).ok();
        let default_port = if self.secure { 443 } else { 80 };
        let host = if self.port == default_port {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        };
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: innatical-cli\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n"
        );
        let content = body.map(|(_, bytes)| bytes).unwrap_or_default();
        if let Some((kind, bytes)) = body {
            head.push_str(&format!(
                "Content-Type: {kind}\r\nContent-Length: {}\r\n",
                bytes.len()
            ));
        }
        head.push_str("\r\n");
        let raw = if self.secure {
            self.send_tls(tcp, head.as_bytes(), content)?
        } else {
            exchange(tcp, head.as_bytes(), content)?
        };
        parse(&raw).map_err(Failure::Other)
    }

    fn send_tls(&self, tcp: TcpStream, head: &[u8], body: &[u8]) -> Result<Vec<u8>, Failure> {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let seen = Arc::new(Mutex::new(None));
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let public = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .map_err(|e| e.to_string())?;
        let verifier = Arc::new(Verifier {
            public,
            pinned: self.fingerprint.clone(),
            seen: seen.clone(),
            provider: provider.clone(),
        });
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        let name = ServerName::try_from(self.host.trim_matches(['[', ']']).to_owned())
            .map_err(|e| e.to_string())?;
        let connection =
            ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
        let stream = StreamOwned::new(connection, tcp);
        exchange(stream, head, body).map_err(|error| match seen.lock().unwrap().take() {
            Some(fingerprint) if self.fingerprint.is_none() => Failure::Untrusted(fingerprint),
            Some(_) => Failure::Other(
                "the server's certificate changed. If you expected that, run `inn os sdk login` again.".into(),
            ),
            None => Failure::Other(error),
        })
    }
}

fn exchange(mut stream: impl Read + Write, head: &[u8], body: &[u8]) -> Result<Vec<u8>, String> {
    stream.write_all(head).map_err(|e| e.to_string())?;
    stream.write_all(body).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    match stream.read_to_end(&mut raw) {
        Ok(_) => Ok(raw),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => Ok(raw),
        Err(e) => Err(e.to_string()),
    }
}

fn parse(raw: &[u8]) -> Result<Reply, String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("the server's reply was cut off")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or("the server's reply didn't make sense")?;
    let chunked = lines.any(|line| {
        let line = line.to_ascii_lowercase();
        line.starts_with("transfer-encoding:") && line.contains("chunked")
    });
    let mut body = raw[split + 4..].to_vec();
    if chunked {
        body = unchunk(&body)?;
    }
    Ok(Reply { status, body })
}

fn unchunk(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let end = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("a chunk was cut off")?;
        let size = std::str::from_utf8(&data[..end])
            .ok()
            .and_then(|s| usize::from_str_radix(s.split(';').next()?.trim(), 16).ok())
            .ok_or("a chunk size didn't make sense")?;
        data = &data[end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size + 2 {
            return Err("a chunk was cut off".into());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

#[derive(Debug)]
struct Verifier {
    public: Arc<WebPkiServerVerifier>,
    pinned: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let found = fingerprint(end_entity);
        if let Some(pinned) = &self.pinned {
            if *pinned == found {
                return Ok(ServerCertVerified::assertion());
            }
            *self.seen.lock().unwrap() = Some(found);
            return Err(rustls::Error::General("certificate changed".into()));
        }
        self.public
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
            .inspect_err(|_| *self.seen.lock().unwrap() = Some(found))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_plain_and_chunked_replies() {
        let plain = parse(b"HTTP/1.1 201 Created\r\ncontent-length: 2\r\n\r\n{}").unwrap();
        assert_eq!((plain.status, plain.body.as_slice()), (201, &b"{}"[..]));
        let chunked = parse(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").unwrap();
        assert_eq!(chunked.body, b"abcde");
    }

    #[test]
    fn reads_addresses() {
        let server = Server::parse("https://adam.innatical.cloud", None).unwrap();
        assert_eq!(
            (server.host.as_str(), server.port, server.secure),
            ("adam.innatical.cloud", 443, true)
        );
        let server = Server::parse("http://192.168.1.20:8090/", None).unwrap();
        assert_eq!(
            (server.host.as_str(), server.port, server.secure),
            ("192.168.1.20", 8090, false)
        );
        assert!(Server::parse("adam.innatical.cloud", None).is_err());
    }
}
