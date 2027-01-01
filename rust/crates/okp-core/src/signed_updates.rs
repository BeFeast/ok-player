//! The authenticated release protocol shared by the macOS ZIP and Linux AppImage.
use crate::sha256sums::{hash_reader, sha256_hex as digest};
use sequoia_openpgp as pgp;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

pub const AUTHORITY: &str = "77D0FCDEB0D594E13E50F43A9337815EB0F78C63";
pub use crate::signed_update_state::{CHECK_INTERVAL, Channel, FOCUS_THROTTLE, ORIGIN};
use crate::signed_update_state::{
    MAC_FEED_PATH, MAC_ZIP_NAME, canonical_decimal, is_hex, mac_build,
};
const CERT: &[u8] = include_bytes!("../../../packaging/linux/ok-player-archive-keyring.asc");
const MAX_METADATA: u64 = 64 * 1024;
const MAX_PACKAGE: u64 = 512 * 1024 * 1024;

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Mac,
}

impl Platform {
    fn prefix(self) -> &'static str {
        match self {
            Self::Linux => "ok-player/linux",
            Self::Mac => MAC_FEED_PATH,
        }
    }

    fn platform(self) -> &'static str {
        match self {
            Self::Linux => "linux-appimage",
            Self::Mac => "macos-arm64",
        }
    }

    pub fn build(self, value: &str) -> Result<(u64, u64)> {
        let build = match self {
            Self::Linux => canonical_decimal(value).map(|n| (n, 0)),
            Self::Mac => mac_build(value),
        };
        build
            .filter(|(first, _)| *first != 0)
            .ok_or_else(|| "Invalid build number.".into())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Build {
    Linux(u64),
    Mac(String),
}

impl fmt::Display for Build {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Linux(number) => write!(formatter, "{number}"),
            Self::Mac(number) => formatter.write_str(number),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub source: String,
    pub build: Build,
    pub version: String,
    pub filename: String,
    pub sha256: String,
    pub size: u64,
}

// A separate wire struct keeps unknown-field rejection on the signed object.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub source: String,
    pub build: Build,
    pub version: String,
    pub filename: String,
    pub sha256: String,
    pub size: u64,
    pub schema: u32,
    pub channel: Channel,
    pub platform: String,
    pub fingerprint: String,
    pub key: String,
    pub provenance_sha256: String,
}

impl Release {
    fn validate(&self, platform: Platform, channel: Channel, fingerprint: &str) -> Result<()> {
        let build = self.build.to_string();
        platform.build(&build)?;
        let (filename, valid_version) = match (&self.build, platform) {
            (Build::Linux(_), Platform::Linux) => (
                format!("OK-Player-{}-x86_64.AppImage", self.version),
                self.version == format!("0.11.0-beta.0.{build}"),
            ),
            (Build::Mac(_), Platform::Mac) => (
                MAC_ZIP_NAME.into(),
                self.version.split('.').count() == 3
                    && self
                        .version
                        .split('.')
                        .all(|n| n.parse::<u64>().is_ok_and(|digit| digit.to_string() == n)),
            ),
            _ => return Err("Update has an incompatible build number.".into()),
        };
        if self.schema != 1
            || self.channel != channel
            || self.platform != platform.platform()
            || self.fingerprint != fingerprint
            || !valid_version
            || self.filename != filename
            || self.key != format!("{}/builds/{build}/{filename}", platform.prefix())
            || !is_hex(&self.source, 40)
            || !is_hex(&self.sha256, 64)
            || !is_hex(&self.provenance_sha256, 64)
            || !(1024..=MAX_PACKAGE).contains(&self.size)
        {
            return Err("Update manifest contains an invalid release identity.".into());
        }
        Ok(())
    }

    fn provenance(&self) -> Provenance {
        Provenance {
            source: self.source.clone(),
            build: self.build.clone(),
            version: self.version.clone(),
            filename: self.filename.clone(),
            sha256: self.sha256.clone(),
            size: self.size,
        }
    }
}

struct Verify(pgp::Cert);

impl pgp::parse::stream::VerificationHelper for Verify {
    fn get_certs(&mut self, _: &[pgp::KeyHandle]) -> pgp::Result<Vec<pgp::Cert>> {
        Ok(vec![self.0.clone()])
    }

    fn check(&mut self, structure: pgp::parse::stream::MessageStructure) -> pgp::Result<()> {
        use pgp::parse::stream::{GoodChecksum, MessageLayer};
        let mut layers = structure.into_iter();
        if let Some(MessageLayer::SignatureGroup { results }) = layers.next()
            && let [Ok(GoodChecksum { sig, .. })] = results.as_slice()
            && sig.typ() == pgp::types::SignatureType::Binary
            && layers.next().is_none()
        {
            return Ok(());
        }
        Err(
            pgp::Error::BadSignature("Expected one binary signature from the release key".into())
                .into(),
        )
    }
}

pub struct Feed {
    agent: ureq::Agent,
    origin: String,
    cert: pgp::Cert,
}

impl Feed {
    pub fn production() -> Result<Self> {
        let feed = Self::new(ORIGIN.into(), CERT)?;
        if feed.fingerprint() != AUTHORITY {
            return Err("The bundled release key has an unexpected fingerprint.".into());
        }
        Ok(feed)
    }

    fn new(origin: String, cert: &[u8]) -> Result<Self> {
        use pgp::parse::Parse;
        let cert = pgp::Cert::from_bytes(cert).map_err(|e| format!("Invalid release key: {e}"))?;
        // No connection reuse: an HTTP/1.0 server or proxy that answers with a
        // Content-Length but without `Connection: close` still closes the socket,
        // and ureq would put that socket back in its pool. The next request of the
        // same check then fails with "Peer disconnected" (#1279). A check makes a
        // handful of requests, so a fresh connection per request costs nothing.
        let agent = ureq::Agent::config_builder()
            .max_redirects(0)
            .max_idle_connections(0)
            .max_idle_connections_per_host(0)
            .timeout_resolve(Some(Duration::from_secs(15)))
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_send_request(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .build()
            .into();
        Ok(Self {
            agent,
            origin,
            cert,
        })
    }

    /// Acceptance runs use a disposable loopback feed and trust anchor.
    pub fn fixture(port: u16, key: &[u8]) -> Result<Self> {
        Self::new(format!("http://127.0.0.1:{port}"), key)
    }

    fn fingerprint(&self) -> String {
        self.cert.fingerprint().to_hex()
    }

    fn verify(&self, data: impl Read + Send + Sync, signature: &[u8]) -> Result<()> {
        use pgp::parse::{Parse, stream::DetachedVerifierBuilder};
        let policy = pgp::policy::StandardPolicy::new();
        DetachedVerifierBuilder::from_bytes(signature)
            .and_then(|builder| builder.with_policy(&policy, None, Verify(self.cert.clone())))
            .and_then(|mut verifier| verifier.verify_reader(data))
            .map_err(|e| format!("Update signature could not be verified: {e}"))
    }

    fn fetch(&self, key: &str, limit: u64, mut output: impl Write) -> Result<u64> {
        let body_seconds = if limit <= MAX_METADATA { 30 } else { 30 * 60 };
        let mut response = self
            .agent
            .get(format!("{}/{key}", self.origin))
            .header("Cache-Control", "no-cache")
            .header("User-Agent", "OK Player Updater/1")
            .config()
            .timeout_recv_body(Some(Duration::from_secs(body_seconds)))
            .build()
            .call()
            .map_err(|e| format!("Could not fetch update data: {e}"))?;
        if response.status() != 200 {
            return Err(format!(
                "Update server returned HTTP {}.",
                response.status()
            ));
        }
        let size = io::copy(
            &mut response.body_mut().as_reader().take(limit + 1),
            &mut output,
        )
        .map_err(|e| format!("Could not read update data: {e}"))?;
        if size > limit {
            return Err("Update data exceeds its expected size.".into());
        }
        Ok(size)
    }

    fn metadata(&self, key: &str) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        self.fetch(key, MAX_METADATA, &mut data)?;
        Ok(data)
    }

    pub fn check(
        &self,
        platform: Platform,
        channel: Channel,
        running: &str,
        source: &str,
    ) -> Result<Option<Release>> {
        let running = platform.build(running)?;
        let prefix = format!("{}/{}", platform.prefix(), channel.name());
        let data = self.metadata(&format!("{prefix}/latest.json"))?;
        let signature = self.metadata(&format!("{prefix}/manifests/{}.sig", digest(&data)))?;
        self.verify(data.as_slice(), &signature)?;
        let release: Release =
            serde_json::from_slice(&data).map_err(|e| format!("Invalid update manifest: {e}"))?;
        release.validate(platform, channel, &self.fingerprint())?;
        let available = platform.build(&release.build.to_string())?;
        if available == running && release.source != source {
            return Err(SAME_NUMBER.into());
        }
        Ok((available > running).then_some(release))
    }

    /// Download into a caller-owned private staging directory. The returned file
    /// has passed provenance, length, SHA-256, and detached-signature checks.
    pub fn stage(&self, release: &Release, directory: &Path) -> Result<std::path::PathBuf> {
        let (prefix, _) = release.key.rsplit_once('/').ok_or("Invalid update path.")?;
        let provenance = self.metadata(&format!("{prefix}/provenance.json"))?;
        if digest(&provenance) != release.provenance_sha256
            || serde_json::from_slice::<Provenance>(&provenance).ok() != Some(release.provenance())
        {
            return Err("Update provenance does not match the signed manifest.".into());
        }
        let signature = self.metadata(&format!("{}.sig", release.key))?;
        let path = directory.join(&release.filename);
        let mut file = File::create_new(&path).map_err(|e| e.to_string())?;
        if self.fetch(&release.key, release.size, &mut file)? != release.size {
            return Err("Update download has the wrong size.".into());
        }
        file.sync_all().map_err(|e| e.to_string())?;
        if !matches_payload(release, &path)? {
            return Err("Update download has the wrong SHA-256.".into());
        }
        self.verify(File::open(&path).map_err(|e| e.to_string())?, &signature)?;
        Ok(path)
    }
}

/// The channel is at the number of the running build, with other source code. Nothing of it may
/// be installed over this build. The check itself worked, so a shell can say so calmly.
pub const SAME_NUMBER: &str = "The release has this build number but a different source revision.";
pub const ALREADY_CURRENT: &str = "This build is already current.";
pub const CHANNEL_CHANGED: &str = "The channel changed. Check for updates again.";
pub const SUPERSEDED: &str = "A newer build replaced this update. Check for updates again.";
pub const WITHDRAWN: &str = "This update was withdrawn. OK Player stays on this version.";

/// Whether an install was refused because the channel no longer has what was offered. After any
/// other failure the same offer can be tried again.
#[must_use]
pub fn ends_offer(problem: &str) -> bool {
    [
        SAME_NUMBER,
        ALREADY_CURRENT,
        CHANNEL_CHANGED,
        SUPERSEDED,
        WITHDRAWN,
    ]
    .contains(&problem)
}

pub fn matches_payload(release: &Release, path: &Path) -> Result<bool> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let (hash, bytes) =
        hash_reader(&mut file.take(release.size + 1)).map_err(|error| error.to_string())?;
    Ok(bytes == release.size && hash == release.sha256)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Reads one request head; `false` when the peer closed the connection first.
    fn read_request(reader: &mut BufReader<TcpStream>) -> bool {
        let mut line = String::new();
        let mut saw_any = false;
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return false,
                Ok(_) if line == "\r\n" && saw_any => return true,
                Ok(_) => saw_any = true,
            }
        }
    }

    /// An HTTP/1.0 server that answers with a Content-Length and no
    /// `Connection: close`, then drops any further request on the same socket
    /// unanswered. This turns the timing race from #1279 (a server closing the
    /// socket right after the response) into a deterministic failure for any
    /// client that reuses the connection.
    fn http10_server() -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let reused = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&reused);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let counter = Arc::clone(&counter);
                std::thread::spawn(move || {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    let mut writer = stream.try_clone().unwrap();
                    let mut reader = BufReader::new(stream);
                    if !read_request(&mut reader) {
                        return;
                    }
                    writer
                        .write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok")
                        .unwrap();
                    writer.flush().unwrap();
                    if read_request(&mut reader) {
                        // A second request on a connection the server considers
                        // finished: close it without an answer.
                        counter.fetch_add(1, Ordering::SeqCst);
                    }
                });
            }
        });
        (port, reused)
    }

    #[test]
    fn feed_does_not_reuse_connections_after_http10_responses() {
        let (port, reused) = http10_server();
        let feed = Feed::new(format!("http://127.0.0.1:{port}"), CERT).unwrap();
        for key in [
            "linux/beta/latest.json",
            "linux/beta/manifests/x.sig",
            "provenance.json",
        ] {
            assert_eq!(feed.metadata(key).as_deref(), Ok(&b"ok"[..]), "{key}");
        }
        assert_eq!(reused.load(Ordering::SeqCst), 0);
    }
}
