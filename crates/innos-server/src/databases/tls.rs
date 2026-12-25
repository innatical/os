use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose,
};

use innos::error::{AppError, Result};

pub const CA_CERT: &str = "INNOS_SERVICES_CA";
pub const CA_KEY: &str = "INNOS_SERVICES_CA_KEY";
pub const CERT: &str = "TLS_CERT";
pub const KEY: &str = "TLS_KEY";
pub const ISSUER: &str = "TLS_ISSUER";
pub const CA_PATH: &str = "/etc/innos/ca.crt";
pub const CA_ENV: &str = "INNOS_CA";
pub const DIR: &str = "/run/innos-tls";

fn ca_params() -> CertificateParams {
    let mut params = CertificateParams::default();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, "innos services");
    params.distinguished_name = name;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params
}

pub fn new_ca() -> Result<(String, String)> {
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(AppError::internal)?;
    let cert = ca_params().self_signed(&key).map_err(AppError::internal)?;
    Ok((cert.pem(), key.serialize_pem()))
}

pub fn issue(service: &str, others: &[String], ca_key: &str) -> Result<(String, String)> {
    let issuer = Issuer::new(
        ca_params(),
        KeyPair::from_pem(ca_key).map_err(AppError::internal)?,
    );
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(AppError::internal)?;
    let reads = super::read_name(service);
    let names = [service.to_owned(), super::address(service), super::address(&reads), reads];
    let names: Vec<String> = names.into_iter().chain(others.iter().cloned()).collect();
    let mut params = CertificateParams::new(names).map_err(AppError::internal)?;
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, super::address(service));
    params.distinguished_name = name;
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let cert = params.signed_by(&key, &issuer).map_err(AppError::internal)?;
    Ok((cert.pem(), key.serialize_pem()))
}

pub fn issued_id(ca_cert: &str) -> String {
    format!("{}{}", issuer_id(ca_cert), super::READS)
}

pub fn issuer_id(ca_cert: &str) -> String {
    crate::visits::sha256(ca_cert)
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::client::danger::ServerCertVerifier;
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject};

    #[test]
    fn issues_certificates_clients_can_verify_by_service_name() {
        let (ca, ca_key) = new_ca().unwrap();
        let (cert, key) = issue("main", &["db.shop.innos".into()], &ca_key).unwrap();
        assert!(key.contains("PRIVATE KEY"));
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(ca.as_bytes()).unwrap())
            .unwrap();
        let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            roots.into(),
            rustls::crypto::aws_lc_rs::default_provider().into(),
        )
        .build()
        .unwrap();
        let leaf = CertificateDer::from_pem_slice(cert.as_bytes()).unwrap();
        for name in ["main", "main.innos", "main-read", "main-read.innos", "db.shop.innos"] {
            verifier
                .verify_server_cert(
                    &leaf,
                    &[],
                    &ServerName::try_from(name).unwrap(),
                    &[],
                    UnixTime::now(),
                )
                .unwrap();
        }
        assert!(
            verifier
                .verify_server_cert(
                    &leaf,
                    &[],
                    &ServerName::try_from("other.innos").unwrap(),
                    &[],
                    UnixTime::now(),
                )
                .is_err()
        );
        assert_eq!(issuer_id(&ca), issuer_id(&ca));
        assert_ne!(issuer_id(&ca), issuer_id(&new_ca().unwrap().0));
    }
}
