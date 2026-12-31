use std::{fs, io, path::Path, sync::Arc};

use aws_lc_rs::{digest, hmac, rand};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose,
};
use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, aws_lc_rs as provider},
    server::WebPkiClientVerifier,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject};
use serde::{Deserialize, Serialize};

use crate::tls::write_private;
use innos::error::{AppError, Result};

pub const JOIN_NAME: &str = "cluster.innos";
const TOKEN_PREFIX: &str = "INNOS1";

pub fn node_name(id: u64) -> String {
    format!("{id}.node.innos")
}

pub fn fingerprint(der: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, der))
}

pub fn random_id() -> Result<u64> {
    let mut bytes = [0; 8];
    rand::fill(&mut bytes).map_err(AppError::internal)?;
    Ok(u64::from_le_bytes(bytes).max(1))
}

pub fn random_secret() -> Result<String> {
    let mut bytes = [0; 24];
    rand::fill(&mut bytes).map_err(AppError::internal)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(provider::default_provider())
}

fn ca_params(cluster: &str) -> CertificateParams {
    let mut params = CertificateParams::default();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, format!("innaticalOS cluster {cluster}"));
    params.distinguished_name = name;
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub cluster: String,
    pub node: u64,
    pub ca_pem: String,
    pub ca_key_pem: String,
    pub cert_pem: String,
    pub key_pem: String,
}

#[derive(Clone)]
pub struct Credentials {
    pub cert_pem: String,
    pub key_pem: String,
    pub fingerprint: String,
}

impl Identity {
    pub fn create(node: u64) -> Result<Self> {
        let cluster = uuid::Uuid::new_v4().simple().to_string();
        let ca_key =
            KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).map_err(AppError::internal)?;
        let ca = ca_params(&cluster)
            .self_signed(&ca_key)
            .map_err(AppError::internal)?;
        let mut identity = Self {
            cluster,
            node,
            ca_pem: ca.pem(),
            ca_key_pem: ca_key.serialize_pem(),
            cert_pem: String::new(),
            key_pem: String::new(),
        };
        let own = identity.issue(node)?;
        identity.cert_pem = own.cert_pem;
        identity.key_pem = own.key_pem;
        Ok(identity)
    }

    pub fn issue(&self, node: u64) -> Result<Credentials> {
        let ca_key = KeyPair::from_pem(&self.ca_key_pem).map_err(AppError::internal)?;
        let issuer = Issuer::new(ca_params(&self.cluster), ca_key);
        let key =
            KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).map_err(AppError::internal)?;
        let mut params = CertificateParams::new(vec![node_name(node), JOIN_NAME.to_owned()])
            .map_err(AppError::internal)?;
        params.distinguished_name = DistinguishedName::new();
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let cert = params
            .signed_by(&key, &issuer)
            .map_err(AppError::internal)?;
        Ok(Credentials {
            fingerprint: fingerprint(cert.der()),
            cert_pem: cert.pem(),
            key_pem: key.serialize_pem(),
        })
    }

    pub fn ca_der(&self) -> Result<CertificateDer<'static>> {
        CertificateDer::from_pem_slice(self.ca_pem.as_bytes()).map_err(AppError::internal)
    }

    pub fn ca_fingerprint(&self) -> Result<String> {
        Ok(fingerprint(&self.ca_der()?))
    }

    pub fn own_fingerprint(&self) -> Result<String> {
        let cert =
            CertificateDer::from_pem_slice(self.cert_pem.as_bytes()).map_err(AppError::internal)?;
        Ok(fingerprint(&cert))
    }

    fn chain(&self) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
        let cert =
            CertificateDer::from_pem_slice(self.cert_pem.as_bytes()).map_err(AppError::internal)?;
        let key =
            PrivateKeyDer::from_pem_slice(self.key_pem.as_bytes()).map_err(AppError::internal)?;
        Ok((vec![cert, self.ca_der()?], key))
    }

    fn roots(&self) -> Result<Arc<RootCertStore>> {
        let mut roots = RootCertStore::empty();
        roots.add(self.ca_der()?).map_err(AppError::internal)?;
        Ok(Arc::new(roots))
    }

    pub fn server_config(&self) -> Result<Arc<ServerConfig>> {
        let clients = WebPkiClientVerifier::builder_with_provider(self.roots()?, provider())
            .allow_unauthenticated()
            .build()
            .map_err(AppError::internal)?;
        let (chain, key) = self.chain()?;
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(AppError::internal)?
            .with_client_cert_verifier(clients)
            .with_single_cert(chain, key)
            .map_err(AppError::internal)?;
        config.enable_secret_extraction = true;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }

    pub fn client_config(&self) -> Result<Arc<ClientConfig>> {
        let (chain, key) = self.chain()?;
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(AppError::internal)?
            .with_root_certificates(self.roots()?)
            .with_client_auth_cert(chain, key)
            .map_err(AppError::internal)?;
        config.enable_secret_extraction = true;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }

    pub fn load(dir: &Path) -> Result<Option<Self>> {
        match fs::read(dir.join("identity.json")) {
            Ok(data) => Ok(Some(
                serde_json::from_slice(&data).map_err(AppError::internal)?,
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let json = serde_json::to_string(self).map_err(AppError::internal)?;
        Ok(write_private(&dir.join("identity.json"), &json)?)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Token {
    pub ca: String,
    pub secret: String,
    pub addresses: Vec<String>,
}

impl Token {
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("token serializes");
        format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(json))
    }

    pub fn decode(text: &str) -> Option<Self> {
        let body = text.trim().strip_prefix(TOKEN_PREFIX)?;
        let json = URL_SAFE_NO_PAD.decode(body).ok()?;
        let token: Self = serde_json::from_slice(&json).ok()?;
        (!token.secret.is_empty() && !token.addresses.is_empty()).then_some(token)
    }
}

pub const MIN_BOOTSTRAP_SECRET: usize = 32;

pub fn proof(secret: &str, step: &str, ca: &str, node: u64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    URL_SAFE_NO_PAD.encode(hmac::sign(&key, format!("innos-join\n{step}\n{ca}\n{node}").as_bytes()))
}

pub fn proven(secret: &str, step: &str, ca: &str, node: u64, given: &str) -> bool {
    let Ok(given) = URL_SAFE_NO_PAD.decode(given) else {
        return false;
    };
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    hmac::verify(&key, format!("innos-join\n{step}\n{ca}\n{node}").as_bytes(), &given).is_ok()
}

#[derive(Debug)]
pub struct Pinned {
    ca: Option<String>,
    seen: std::sync::Mutex<Option<String>>,
    provider: Arc<CryptoProvider>,
}

impl Pinned {
    pub fn client_config(ca: &str) -> Result<Arc<ClientConfig>> {
        Self::config(Arc::new(Self {
            ca: Some(ca.to_owned()),
            seen: std::sync::Mutex::default(),
            provider: provider(),
        }))
    }

    // Trusts whichever cluster answers; the caller must prove it with the join secret.
    pub fn first_seen() -> Result<(Arc<ClientConfig>, Arc<Self>)> {
        let verifier = Arc::new(Self {
            ca: None,
            seen: std::sync::Mutex::default(),
            provider: provider(),
        });
        Ok((Self::config(verifier.clone())?, verifier))
    }

    pub fn seen(&self) -> Option<String> {
        self.seen.lock().unwrap().clone()
    }

    fn config(verifier: Arc<Self>) -> Result<Arc<ClientConfig>> {
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(AppError::internal)?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }

    fn issued_by(
        &self,
        ca: &CertificateDer<'_>,
        end_entity: &CertificateDer<'_>,
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let mut roots = RootCertStore::empty();
        roots.add(ca.clone().into_owned()).map_err(|_| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)
        })?;
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), self.provider.clone())
            .build()
            .map_err(|e| rustls::Error::General(e.to_string()))?
            .verify_server_cert(end_entity, &[], server_name, ocsp_response, now)
    }
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let unknown = rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
        let Some(pinned) = &self.ca else {
            for ca in intermediates {
                if let Ok(verified) = self.issued_by(ca, end_entity, server_name, ocsp_response, now) {
                    *self.seen.lock().unwrap() = Some(fingerprint(ca));
                    return Ok(verified);
                }
            }
            return Err(unknown);
        };
        let ca = intermediates
            .iter()
            .find(|cert| fingerprint(cert) == *pinned)
            .ok_or(unknown)?;
        self.issued_by(ca, end_entity, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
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
    fn join_proofs_are_bound_to_the_secret_cluster_step_and_server() {
        let made = proof("secret", "join", "ca", 7);
        assert!(proven("secret", "join", "ca", 7, &made));
        assert!(!proven("other", "join", "ca", 7, &made));
        assert!(!proven("secret", "joined", "ca", 7, &made));
        assert!(!proven("secret", "join", "elsewhere", 7, &made));
        assert!(!proven("secret", "join", "ca", 8, &made));
        assert!(!proven("secret", "join", "ca", 7, "not base64!"));
    }

    #[test]
    fn tokens_survive_a_round_trip_and_reject_junk() {
        let token = Token {
            ca: "abc".into(),
            secret: "s3cret".into(),
            addresses: vec!["10.0.0.2:8091".into()],
        };
        assert_eq!(
            Token::decode(&format!("  {}\n", token.encode())),
            Some(token)
        );
        assert_eq!(Token::decode("INNOS1not-base64!"), None);
        assert_eq!(Token::decode("hello"), None);
        let empty = Token {
            ca: "abc".into(),
            secret: "s".into(),
            addresses: vec![],
        };
        assert_eq!(Token::decode(&empty.encode()), None);
    }

    #[test]
    fn issued_certificates_chain_to_the_cluster() {
        let identity = Identity::create(7).unwrap();
        let other = identity.issue(9).unwrap();
        assert_ne!(other.fingerprint, identity.own_fingerprint().unwrap());
        identity.server_config().unwrap();
        identity.client_config().unwrap();
        Pinned::client_config(&identity.ca_fingerprint().unwrap()).unwrap();
    }
}
