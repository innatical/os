use std::{io, net::SocketAddr, sync::Arc, time::Duration};

use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig, SignatureScheme,
    client::{
        AlwaysResolvesClientRawPublicKeys, Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{
        CryptoProvider, WebPkiSupportedAlgorithms, aws_lc_rs, verify_tls13_signature_with_raw_key,
    },
    pki_types::{
        CertificateDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime,
    },
    server::{
        AlwaysResolvesServerRawPublicKeys,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    sign::CertifiedKey,
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

use crate::{Identity, PublicKey, is_local};

const MOST_ADDRESSES: usize = 8;
/// Both sides have to speak the same version.
const PROTOCOL: &[u8] = b"innos-nearby/1";
const MOST_MESSAGE: usize = 1 << 20;
/// How long to wait for the other side to connect, or to answer.
pub const PATIENCE: Duration = Duration::from_secs(10);

fn failed(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        kx_groups: vec![aws_lc_rs::kx_group::X25519MLKEM768],
        ..aws_lc_rs::default_provider()
    })
}

fn certified(identity: &Identity, provider: &CryptoProvider) -> io::Result<Arc<CertifiedKey>> {
    let secret = PrivatePkcs8KeyDer::from(identity.pkcs8().to_vec());
    let secret = provider
        .key_provider
        .load_private_key(secret.into())
        .map_err(failed)?;
    let public = CertificateDer::from(identity.key().spki());
    Ok(Arc::new(CertifiedKey::new(vec![public], secret)))
}

/// Checks that the other side holds its key, and that it's the expected one if there's just one.
#[derive(Debug)]
struct Holder {
    expected: Option<PublicKey>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl Holder {
    fn new(expected: Option<PublicKey>, provider: &CryptoProvider) -> Arc<Self> {
        Arc::new(Self {
            expected,
            algorithms: provider.signature_verification_algorithms,
        })
    }

    fn known(&self, presented: &CertificateDer<'_>) -> Result<(), Error> {
        let key = PublicKey::from_spki(presented)
            .ok_or_else(|| Error::General("that isn't a key this understands".into()))?;
        match self.expected {
            Some(expected) if expected != key => {
                Err(Error::General("that's someone else's key".into()))
            }
            _ => Ok(()),
        }
    }

    fn signed(
        &self,
        message: &[u8],
        key: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let key = SubjectPublicKeyInfoDer::from(key.as_ref());
        verify_tls13_signature_with_raw_key(message, &key, signature, &self.algorithms)
    }
}

fn no_old_tls() -> Result<HandshakeSignatureValid, Error> {
    Err(Error::General("TLS 1.2 isn't spoken here".into()))
}

impl ServerCertVerifier for Holder {
    fn verify_server_cert(
        &self,
        presented: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.known(presented)
            .map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_old_tls()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        key: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signed(message, key, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

impl ClientCertVerifier for Holder {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        presented: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.known(presented)
            .map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_old_tls()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        key: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signed(message, key, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

/// Where a computer lets phones in.
#[derive(Clone)]
pub struct Door(TlsAcceptor);

impl Door {
    pub fn new(identity: &Identity) -> io::Result<Self> {
        let provider = provider();
        let mut config = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(failed)?
            .with_client_cert_verifier(Holder::new(None, &provider))
            .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(certified(
                identity, &provider,
            )?)));
        config.alpn_protocols = vec![PROTOCOL.to_vec()];
        config.send_tls13_tickets = 0;
        Ok(Self(TlsAcceptor::from(Arc::new(config))))
    }

    /// Anyone with a key gets in, so check whose [`Link::key`] it is before doing what they ask.
    pub async fn accept(&self, stream: TcpStream) -> io::Result<Link> {
        stream.set_nodelay(true)?;
        let stream = timeout(PATIENCE, self.0.accept(stream)).await??;
        Link::new(stream.into())
    }
}

/// Reaches the computer with this key at the first of the addresses that it answers on. Addresses outside of
/// the local network aren't tried, since anyone can make a code.
pub async fn connect(
    addresses: &[SocketAddr],
    computer: PublicKey,
    phone: &Identity,
) -> io::Result<Link> {
    let provider = provider();
    let mut config = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(failed)?
        .dangerous()
        .with_custom_certificate_verifier(Holder::new(Some(computer), &provider))
        .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(certified(
            phone, &provider,
        )?)));
    config.alpn_protocols = vec![PROTOCOL.to_vec()];
    config.enable_sni = false;
    config.resumption = Resumption::disabled();
    let connector = TlsConnector::from(Arc::new(config));

    let mut tries = tokio::task::JoinSet::new();
    let local = addresses.iter().copied().filter(|a| is_local(a.ip()));
    for address in local.take(MOST_ADDRESSES) {
        let connector = connector.clone();
        tries.spawn(timeout(PATIENCE, async move {
            let stream = TcpStream::connect(address).await?;
            stream.set_nodelay(true)?;
            let name = ServerName::try_from("innos").map_err(failed)?;
            Link::new(connector.connect(name, stream).await?.into())
        }));
    }
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    while let Some(tried) = tries.join_next().await {
        match tried.map_err(failed)? {
            Ok(Ok(link)) => return Ok(link),
            Ok(Err(error)) => last = error,
            Err(late) => last = late.into(),
        }
    }
    Err(last)
}

/// An open connection, where messages are JSON after their length.
pub struct Link {
    stream: TlsStream<TcpStream>,
    key: PublicKey,
}

impl Link {
    fn new(stream: TlsStream<TcpStream>) -> io::Result<Self> {
        let (_, session) = stream.get_ref();
        if session.alpn_protocol() != Some(PROTOCOL) {
            return Err(failed("the other side speaks another version"));
        }
        let key = session
            .peer_certificates()
            .and_then(|keys| PublicKey::from_spki(keys.first()?))
            .ok_or_else(|| failed("the other side showed no key"))?;
        Ok(Self { stream, key })
    }

    /// Whose connection this is.
    pub fn key(&self) -> PublicKey {
        self.key
    }

    pub async fn say(&mut self, message: &impl Serialize) -> io::Result<()> {
        let message = serde_json::to_vec(message)?;
        if message.len() > MOST_MESSAGE {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut framed = (message.len() as u32).to_be_bytes().to_vec();
        framed.extend_from_slice(&message);
        timeout(PATIENCE, async {
            self.stream.write_all(&framed).await?;
            self.stream.flush().await
        })
        .await?
    }

    /// Nothing once the other side hangs up. Giving up on it halfway can lose part of a message.
    pub async fn hear<T: DeserializeOwned>(&mut self) -> io::Result<Option<T>> {
        let size = match self.stream.read_u32().await {
            Ok(size) => size as usize,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        };
        if size > MOST_MESSAGE {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut message = vec![0; size];
        timeout(PATIENCE, self.stream.read_exact(&mut message)).await??;
        Ok(Some(serde_json::from_slice(&message)?))
    }

    /// Finishes when the other side hangs up or says anything.
    pub async fn stirred(&mut self) {
        let _ = self.stream.read(&mut [0]).await;
    }

    /// Bytes outside of any message, like a file's.
    pub async fn give(&mut self, bytes: &[u8]) -> io::Result<()> {
        timeout(PATIENCE, self.stream.write_all(bytes)).await?
    }

    pub async fn given(&mut self) -> io::Result<()> {
        timeout(PATIENCE, self.stream.flush()).await?
    }

    /// At least one byte into `buffer`, which the other side has to have sent with [`Link::give`].
    pub async fn take(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match timeout(PATIENCE, self.stream.read(buffer)).await?? {
            0 => Err(io::ErrorKind::UnexpectedEof.into()),
            n => Ok(n),
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;
    use crate::{Ask, Told};

    async fn computer() -> (
        Identity,
        SocketAddr,
        tokio::task::JoinHandle<io::Result<Link>>,
    ) {
        let identity = Identity::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let door = Door::new(&identity).unwrap();
        let accepted = tokio::spawn(async move { door.accept(listener.accept().await?.0).await });
        (identity, at, accepted)
    }

    #[tokio::test]
    async fn both_sides_learn_whose_key_it_is() {
        let (computer, at, accepted) = computer().await;
        let phone = Identity::new().unwrap();
        let nobody = "127.0.0.1:1".parse().unwrap();
        let mut ours = connect(&[nobody, at], computer.key(), &phone)
            .await
            .unwrap();
        ours.say(&Ask::Lock).await.unwrap();
        let mut theirs = accepted.await.unwrap().unwrap();
        assert_eq!((ours.key(), theirs.key()), (computer.key(), phone.key()));
        assert_eq!(theirs.hear().await.unwrap(), Some(Ask::Lock));
        theirs.say(&Told::Done).await.unwrap();
        assert_eq!(ours.hear().await.unwrap(), Some(Told::Done));
        theirs.give(b"the bytes").await.unwrap();
        theirs.given().await.unwrap();
        let mut bytes = [0; 64];
        let n = ours.take(&mut bytes).await.unwrap();
        assert_eq!(&bytes[..n], b"the bytes");
        drop(theirs);
        assert!(!matches!(ours.hear::<Told>().await, Ok(Some(_))));
    }

    #[tokio::test]
    async fn another_computer_at_the_address_is_refused() {
        let (_, at, accepted) = computer().await;
        let phone = Identity::new().unwrap();
        let expected = Identity::new().unwrap().key();
        assert!(connect(&[at], expected, &phone).await.is_err());
        assert!(accepted.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn a_phone_without_a_key_is_refused() {
        let (computer, at, accepted) = computer().await;
        let provider = provider();
        let mut config = ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Holder::new(Some(computer.key()), &provider))
            .with_no_client_auth();
        config.alpn_protocols = vec![PROTOCOL.to_vec()];
        let stream = TcpStream::connect(at).await.unwrap();
        let _ = TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from("innos").unwrap(), stream)
            .await;
        assert!(accepted.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn a_huge_message_is_refused() {
        let (computer, at, accepted) = computer().await;
        let phone = Identity::new().unwrap();
        let mut ours = connect(&[at], computer.key(), &phone).await.unwrap();
        ours.give(&u32::MAX.to_be_bytes()).await.unwrap();
        ours.given().await.unwrap();
        let mut theirs = accepted.await.unwrap().unwrap();
        assert!(theirs.hear::<Ask>().await.is_err());
        assert!(ours.say(&"a".repeat(MOST_MESSAGE)).await.is_err());
    }
}
