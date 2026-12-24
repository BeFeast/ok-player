//! The player's own certificate and the two channels of its port: TLS for
//! version 2, plain for version 1. A phone learns the certificate's fingerprint
//! while it pairs and talks to nobody else afterwards, so the certificate signs
//! itself, and its names and dates mean nothing.
use super::profile::save;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use okp_pairing::Fingerprint;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::server::NoServerSessionStorage;
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, ErrorKind, IoSlice, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const FILE: &str = "identity.json";
/// The first byte of every TLS connection, and of no HTTP request.
const HANDSHAKE: u8 = 0x16;
/// A slow or silent client gives its place back after this long, handshake and
/// request together.
const READ_DEADLINE: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(8);

/// Made once per profile. Whoever has the key is this player to every phone.
pub(super) struct Identity {
    /// Of the certificate that every TLS connection shows.
    pub(super) fingerprint: Fingerprint,
    config: Arc<ServerConfig>,
}

/// Both in base64url without padding: the certificate in DER, the key in PKCS#8.
#[derive(Serialize, Deserialize)]
struct Stored {
    cert: String,
    key: String,
}

impl Identity {
    /// The caller holds the lock of the profile, so two players never make two.
    pub(super) fn open(directory: &Path) -> io::Result<Self> {
        let path = directory.join(FILE);
        match fs::read(&path) {
            Ok(bytes) => {
                let stored = serde_json::from_slice(&bytes).ok();
                if let Some(identity) = stored.as_ref().and_then(Self::load) {
                    return Ok(identity);
                }
                // Keep what cannot be used. Phones then pair again.
                fs::rename(&path, directory.join("identity.unreadable.json"))?;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            // It may be there and fine. A new one would look to every phone like
            // another device that poses as this player.
            Err(error) => return Err(error),
        }
        let stored = Stored::create().map_err(io::Error::other)?;
        let identity = Self::load(&stored).ok_or(ErrorKind::InvalidData)?;
        save(&path, &stored)?;
        Ok(identity)
    }

    /// `None` also when the key belongs to another certificate.
    fn load(stored: &Stored) -> Option<Self> {
        let cert = URL_SAFE_NO_PAD.decode(&stored.cert).ok()?;
        let key = URL_SAFE_NO_PAD.decode(&stored.key).ok()?;
        let fingerprint = Fingerprint::of_certificate(&cert);
        let mut config = ServerConfig::builder_with_provider(Arc::new(provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .ok()?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(cert)],
                PrivatePkcs8KeyDer::from(key).into(),
            )
            .ok()?;
        // A phone that resumes a session does not see the certificate again.
        config.send_tls13_tickets = 0;
        config.session_storage = Arc::new(NoServerSessionStorage {});
        // Early data could be sent twice.
        config.max_early_data_size = 0;
        Some(Self {
            fingerprint,
            config: Arc::new(config),
        })
    }
}

/// The only one that every platform of the player already builds.
#[expect(deprecated, reason = "it has no post-quantum key exchange")]
pub(super) fn provider() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}

impl Stored {
    fn create() -> Result<Self, rcgen::Error> {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let mut params = rcgen::CertificateParams::new(["okplayer.local".to_owned()])?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "OK Player");
        let cert = params.self_signed(&key)?;
        Ok(Self {
            cert: URL_SAFE_NO_PAD.encode(cert.der()),
            key: URL_SAFE_NO_PAD.encode(key.serialize_der()),
        })
    }
}

/// A connection whose request has to be there by `until`. Every single read and
/// write is held to it, or a client could make a handshake last for ever.
pub(super) struct Timed {
    stream: TcpStream,
    /// `None` once the request is there: the reply has a limit for each write.
    until: Option<Instant>,
}

impl Timed {
    fn left(&self) -> io::Result<Duration> {
        let Some(until) = self.until else {
            return Ok(WRITE_TIMEOUT);
        };
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(left)
    }

    /// The first byte, which stays where it is.
    fn first(&self) -> io::Result<Option<u8>> {
        let mut first = [0];
        loop {
            self.stream.set_read_timeout(Some(self.left()?))?;
            match self.stream.peek(&mut first) {
                Ok(count) => return Ok((count > 0).then_some(first[0])),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Read for Timed {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.left()?))?;
        self.stream.read(buffer)
    }
}

impl Write for Timed {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.left()?))?;
        self.stream.write(bytes)
    }

    /// The parts of a handshake leave together. One by one, each would wait until
    /// the phone has confirmed the one before.
    fn write_vectored(&mut self, parts: &[IoSlice<'_>]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.left()?))?;
        self.stream.write_vectored(parts)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

pub(super) enum Channel {
    Plain(Timed),
    Tls(Box<StreamOwned<ServerConnection, Timed>>),
}

impl Channel {
    /// `None` when the client says nothing or goes away. The handshake is the first
    /// thing a player says on its own, so `mute` can forbid it.
    pub(super) fn accept(
        stream: TcpStream,
        identity: &Identity,
        mute: impl FnOnce() -> bool,
    ) -> Option<Self> {
        let timed = Timed {
            stream,
            until: Some(Instant::now() + READ_DEADLINE),
        };
        if timed.first().ok()?? != HANDSHAKE {
            return Some(Self::Plain(timed));
        }
        if mute() {
            return None;
        }
        let connection = ServerConnection::new(Arc::clone(&identity.config)).ok()?;
        // The handshake itself happens with the first read.
        Some(Self::Tls(Box::new(StreamOwned::new(connection, timed))))
    }

    pub(super) fn secure(&self) -> bool {
        matches!(self, Self::Tls(_))
    }

    /// The only reply, and the end of the connection.
    pub(super) fn reply(mut self, message: &[u8]) {
        self.timed().until = None;
        if self.send(message).is_err() {
            return;
        }
        // Closing with unread input resets the connection and can destroy the
        // reply on its way. Take what is left, within bounds.
        let stream = &mut self.timed().stream;
        let _ = stream.shutdown(Shutdown::Write);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
        let end = Instant::now() + Duration::from_secs(1);
        let mut sink = [0; 8192];
        while Instant::now() < end && matches!(stream.read(&mut sink), Ok(count) if count > 0) {}
    }

    fn send(&mut self, message: &[u8]) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.write_all(message),
            Self::Tls(stream) => {
                stream.write_all(message)?;
                // Without it the phone cannot tell a whole reply from a cut one.
                stream.conn.send_close_notify();
                stream.flush()
            }
        }
    }

    fn timed(&mut self) -> &mut Timed {
        match self {
            Self::Plain(timed) => timed,
            Self::Tls(stream) => &mut stream.sock,
        }
    }
}

impl Read for Channel {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(timed) => timed.read(buffer),
            Self::Tls(stream) => stream.read(buffer),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// The player's end, whose time for the request ends at `until`, and the phone's.
    fn pair(until: Instant) -> (Timed, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let phone = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let until = Some(until);
        (Timed { stream, until }, phone)
    }

    #[test]
    fn the_parts_of_a_handshake_leave_in_one_write() {
        let (mut player, _phone) = pair(Instant::now() + READ_DEADLINE);
        let parts = [IoSlice::new(b"one"), IoSlice::new(b"two")];
        assert_eq!(player.write_vectored(&parts).unwrap(), 6);
    }

    #[test]
    fn a_reply_may_come_after_the_time_for_the_request() {
        let (player, mut phone) = pair(Instant::now());
        phone.shutdown(Shutdown::Write).unwrap();
        Channel::Plain(player).reply(b"late");
        let mut heard = String::new();
        phone.read_to_string(&mut heard).unwrap();
        assert_eq!(heard, "late");
    }
}
