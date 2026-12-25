//! The player's certificate, and a client that knows a player only by it.
use crate::http::Timed;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use okp_pairing::Fingerprint;
use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::NoServerSessionStorage;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, ServerConfig,
    ServerConnection, SignatureScheme, StreamOwned,
};
use serde::{Deserialize, Serialize};
use std::io;
use std::sync::{Arc, Mutex};

/// The first byte of every TLS connection, and of no HTTP request.
pub(crate) const HANDSHAKE: u8 = 0x16;
const SERVER_NAME: &str = "okplayer.local";

#[expect(deprecated, reason = "it has no post-quantum key exchange")]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// base64url without padding: the certificate in DER, the key in PKCS#8. The
/// real player keeps the same two fields in its `identity.json`.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Certificate {
    cert: String,
    key: String,
}

impl Certificate {
    pub(crate) fn create() -> Self {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
            .expect("a P-256 key can be made");
        let mut params = rcgen::CertificateParams::new([SERVER_NAME.to_owned()])
            .expect("the name is a valid one");
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "OK Player");
        let cert = params
            .self_signed(&key)
            .expect("the certificate signs itself");
        Self {
            cert: URL_SAFE_NO_PAD.encode(cert.der()),
            key: URL_SAFE_NO_PAD.encode(key.serialize_der()),
        }
    }
}

pub(crate) struct Identity {
    pub(crate) stored: Certificate,
    pub(crate) fingerprint: Fingerprint,
    config: Arc<ServerConfig>,
    /// Offers resumption, which the real player never does.
    resuming: Arc<ServerConfig>,
}

impl Identity {
    /// `None` when the two do not belong together.
    pub(crate) fn load(stored: Certificate) -> Option<Self> {
        let cert = URL_SAFE_NO_PAD.decode(&stored.cert).ok()?;
        let key = URL_SAFE_NO_PAD.decode(&stored.key).ok()?;
        let fingerprint = Fingerprint::of_certificate(&cert);
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .ok()?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(cert)],
                PrivatePkcs8KeyDer::from(key).into(),
            )
            .ok()?;
        let resuming = Arc::new(config.clone());
        config.send_tls13_tickets = 0;
        config.session_storage = Arc::new(NoServerSessionStorage {});
        config.max_early_data_size = 0;
        Some(Self {
            stored,
            fingerprint,
            config: Arc::new(config),
            resuming,
        })
    }

    pub(crate) fn server(&self, tickets: bool) -> ServerConnection {
        let config = if tickets {
            &self.resuming
        } else {
            &self.config
        };
        ServerConnection::new(Arc::clone(config)).expect("the configuration is complete")
    }
}

/// Notes the certificate of the connection and, if one is expected, refuses any
/// other before a byte of the request is sent.
#[derive(Debug)]
struct Pinned {
    expected: Option<Fingerprint>,
    seen: Mutex<Option<Fingerprint>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let seen = Fingerprint::of_certificate(certificate);
        *self.seen.lock().expect("nothing panics with it") = Some(seen);
        if self.expected.is_some_and(|expected| expected != seen) {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("only TLS 1.3".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            certificate,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub(crate) enum ConnectError {
    /// The player showed another certificate than the expected one.
    Certificate(Fingerprint),
    Handshake(io::Error),
}

pub(crate) type Client = StreamOwned<ClientConnection, Timed>;

/// Finishes the handshake and says which certificate it showed.
pub(crate) fn connect(
    mut socket: Timed,
    expected: Option<Fingerprint>,
) -> Result<(Client, Fingerprint), ConnectError> {
    let provider = provider();
    let verifier = Arc::new(Pinned {
        expected,
        seen: Mutex::new(None),
        provider: Arc::clone(&provider),
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("the provider has TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::clone(&verifier) as Arc<dyn ServerCertVerifier>)
        .with_no_client_auth();
    // A resumed session would not show the certificate again.
    config.resumption = Resumption::disabled();
    let name = ServerName::try_from(SERVER_NAME).expect("the name is a valid one");
    let mut connection =
        ClientConnection::new(Arc::new(config), name).expect("the configuration is complete");
    let mut failure = None;
    while failure.is_none() && connection.is_handshaking() {
        failure = connection.complete_io(&mut socket).err();
    }
    let seen = *verifier.seen.lock().expect("nothing panics with it");
    match (seen, failure) {
        (Some(seen), _) if expected.is_some_and(|expected| expected != seen) => {
            Err(ConnectError::Certificate(seen))
        }
        (Some(seen), None) => Ok((StreamOwned::new(connection, socket), seen)),
        (_, Some(error)) => Err(ConnectError::Handshake(error)),
        (None, None) => Err(ConnectError::Handshake(io::ErrorKind::InvalidData.into())),
    }
}
