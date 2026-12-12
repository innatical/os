use std::{
    fs, io,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, SystemTime},
};

use rcgen::{CertificateParams, DistinguishedName, KeyPair};
use rustls::{
    ServerConfig,
    crypto::aws_lc_rs,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

use crate::error::{AppError, Result};

const RENEW_AFTER: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Debug, Default)]
pub struct Current(RwLock<Option<Arc<CertifiedKey>>>);

impl ResolvesServerCert for Current {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.0.read().unwrap().clone()
    }
}

pub struct Tls {
    dir: PathBuf,
    current: Arc<Current>,
}

pub struct Request {
    key: KeyPair,
    pub csr: Vec<u8>,
}

fn covered(address: &str) -> String {
    format!("{address} with local, P-384")
}

impl Tls {
    pub fn ready(&self) -> bool {
        self.current.0.read().unwrap().is_some()
    }

    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("tls"),
            current: Arc::default(),
        }
    }

    pub fn server_config(&self) -> Arc<ServerConfig> {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3 is available")
            .with_no_client_auth()
            .with_cert_resolver(self.current.clone());
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(config)
    }

    fn install(&self, chain_pem: &str, key_pem: &str) -> Result<()> {
        let chain = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::internal)?;
        let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).map_err(AppError::internal)?;
        let provider = aws_lc_rs::default_provider();
        let key = CertifiedKey::from_der(chain, key, &provider).map_err(AppError::internal)?;
        *self.current.0.write().unwrap() = Some(Arc::new(key));
        Ok(())
    }

    pub fn load(&self, address: &str) -> bool {
        let read = |name: &str| fs::read_to_string(self.dir.join(name));
        let (Ok(saved), Ok(chain), Ok(key)) = (read("address"), read("chain.pem"), read("key.pem"))
        else {
            return false;
        };
        saved == covered(address) && self.install(&chain, &key).is_ok()
    }

    pub fn due(&self) -> bool {
        fs::metadata(self.dir.join("chain.pem"))
            .and_then(|m| m.modified())
            .is_ok_and(|at| {
                SystemTime::now()
                    .duration_since(at)
                    .is_ok_and(|age| age >= RENEW_AFTER)
            })
    }

    pub fn request(address: &str) -> Result<Request> {
        let key =
            KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).map_err(AppError::internal)?;
        let names = vec![
            address.to_owned(),
            format!("*.{address}"),
            format!("*.local.{address}"),
        ];
        let mut params = CertificateParams::new(names).map_err(AppError::internal)?;
        params.distinguished_name = DistinguishedName::new();
        let csr = params
            .serialize_request(&key)
            .map_err(AppError::internal)?
            .der()
            .to_vec();
        Ok(Request { key, csr })
    }

    pub fn save(&self, address: &str, request: &Request, chain: &str) -> Result<()> {
        let key = request.key.serialize_pem();
        self.install(chain, &key)?;
        fs::create_dir_all(&self.dir)?;
        for (name, content) in [
            ("address", covered(address).as_str()),
            ("key.pem", &key),
            ("chain.pem", chain),
        ] {
            write_private(&self.dir.join(name), content)?;
        }
        Ok(())
    }

    pub fn forget(&self) -> Result<()> {
        *self.current.0.write().unwrap() = None;
        match fs::remove_dir_all(&self.dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

pub fn write_private(path: &Path, content: &str) -> io::Result<()> {
    let temporary = path.with_extension("new");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    fs::rename(temporary, path)
}
