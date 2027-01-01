//! Version 2 as a phone sees it. The phone here is written from
//! `docs/remote-protocol.md` and shares no code with the server.
use super::*;
use crate::sha256sums::sha256_hex;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use okp_pairing::{Exchange, Fingerprint, PairingCode, PhoneFinish, PhoneLogin, SigningKey};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, HandshakeKind, SignatureScheme,
    StreamOwned, SupportedProtocolVersion,
};
use std::io::ErrorKind;
use std::path::Path;

/// `K` of the phone, as a pairing would leave it on both sides.
const KEY: [u8; 32] = *b"0123456789abcdef0123456789abcdef";
const INFO: &str = "GET /v1/info HTTP/1.1\r\nHost: okplayer.local\r\n\r\n";

/// Accepts any certificate and keeps its fingerprint, as a phone does while it
/// pairs. The signature of the handshake is still checked.
#[derive(Debug)]
struct Seen {
    fingerprint: Mutex<String>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Seen {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        *self.fingerprint.lock().unwrap() = sha256_hex(certificate);
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, known)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, known)
    }
    /// Nothing but what the document promises: a phone's system may refuse the rest.
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

type Tls = StreamOwned<ClientConnection, TcpStream>;

fn client(version: &'static SupportedProtocolVersion) -> (Arc<ClientConfig>, Arc<Seen>) {
    let provider = Arc::new(tls::provider());
    let seen = Arc::new(Seen {
        fingerprint: Mutex::default(),
        provider: Arc::clone(&provider),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[version])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::clone(&seen) as Arc<dyn ServerCertVerifier>)
        .with_no_client_auth();
    (Arc::new(config), seen)
}

fn connection(config: &Arc<ClientConfig>) -> ClientConnection {
    let name = ServerName::try_from("okplayer.local").unwrap();
    ClientConnection::new(Arc::clone(config), name).unwrap()
}

fn handshake(config: &Arc<ClientConfig>, mut stream: TcpStream) -> std::io::Result<Tls> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut connection = connection(config);
    while connection.is_handshaking() {
        connection.complete_io(&mut stream)?;
    }
    Ok(StreamOwned::new(connection, stream))
}

/// A finished handshake and nothing after it.
pub(in crate::remote) fn dial(stream: TcpStream) -> std::io::Result<Tls> {
    handshake(&client(&rustls::version::TLS13).0, stream)
}

fn connect(port: u16) -> TcpStream {
    TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap()
}

/// The reply and the fingerprint seen on this connection. A reply that does not
/// end as TLS ends a stream is an error.
fn exchange_tls(port: u16, request: &str) -> std::io::Result<(Answer, String)> {
    let (config, seen) = client(&rustls::version::TLS13);
    talk(handshake(&config, connect(port))?, &seen, request)
}

fn talk(mut stream: Tls, seen: &Seen, request: &str) -> std::io::Result<(Answer, String)> {
    let _ = stream.write_all(request.as_bytes());
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes)?;
    let fingerprint = seen.fingerprint.lock().unwrap().clone();
    Ok((parse(&bytes).expect("a reply"), fingerprint))
}

/// What a phone signs, and with what.
#[derive(Clone)]
pub(super) struct Signed<'a> {
    version: u32,
    pub(super) client: &'a str,
    key: &'a [u8],
    player: String,
    certificate: String,
    session: String,
    at: u64,
    nonce: &'a str,
    method: &'a str,
    target: &'a str,
    pub(super) body: &'a str,
}

impl Signed<'_> {
    fn header(&self) -> String {
        let mut lines = vec![format!("okplayer-{}", self.version), self.player.clone()];
        lines.extend((self.version == 2).then(|| self.certificate.clone()));
        lines.extend([
            self.session.clone(),
            self.at.to_string(),
            self.nonce.to_owned(),
            self.method.to_owned(),
            self.target.to_owned(),
            sha256_hex(self.body.as_bytes()),
        ]);
        let mac = Hmac::<sha2::Sha256>::new_from_slice(self.key)
            .unwrap()
            .chain_update(lines.join("\n"));
        format!(
            "Authorization: OKPlayer {}.{}.{}.{}.{}\r\n",
            self.client,
            self.session,
            self.at,
            self.nonce,
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        )
    }
}

fn request(method: &str, target: &str, header: &str, body: &str) -> String {
    let kind = if method == "POST" {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        )
    } else {
        String::new()
    };
    format!("{method} {target} HTTP/1.1\r\nHost: okplayer.local\r\n{header}{kind}\r\n{body}")
}

impl Player {
    /// Everything a phone signs from, taken the way a phone takes it.
    pub(super) fn signed<'a>(
        &self,
        nonce: &'a str,
        method: &'a str,
        target: &'a str,
    ) -> Signed<'a> {
        let (info, certificate) = exchange_tls(self.server.port(), INFO).unwrap();
        let info = info.json();
        Signed {
            version: 2,
            client: CLIENT,
            key: &KEY,
            player: info["id"].as_str().unwrap().to_owned(),
            certificate,
            session: info["session"]["id"].as_str().unwrap().to_owned(),
            at: info["session"]["now"].as_u64().unwrap(),
            nonce,
            method,
            target,
            body: "",
        }
    }

    pub(super) fn send_signed(&self, secure: bool, signed: &Signed<'_>) -> Answer {
        let text = request(signed.method, signed.target, &signed.header(), signed.body);
        self.raw(secure, &text)
    }

    /// Over TLS a busy server ends the handshake, so a request waits for its place here
    /// as `send` does without TLS.
    fn raw(&self, secure: bool, text: &str) -> Answer {
        if !secure {
            return self.send(text);
        }
        let (config, seen) = client(&rustls::version::TLS13);
        let end = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            match handshake(&config, connect(self.server.port())) {
                Ok(stream) => break stream,
                Err(error) => assert!(Instant::now() < end, "no place: {error}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        talk(stream, &seen, text).unwrap().0
    }

    pub(super) fn know(&self, client: &str) {
        let key = SigningKey::from_bytes(&KEY);
        self.profile.add_secure(client, "Phone", &key).unwrap();
    }

    /// A phone of version 2 controls this player.
    fn takes_the_phone(&self, nonce: &str) -> bool {
        let answer = self.send_signed(true, &self.signed(nonce, "GET", "/v1/state"));
        answer.status == 200
    }
}

/// The same player with the same files, as after a restart.
fn restart(directory: &Path) -> (RemoteServer, Arc<RemoteProfile>) {
    let profile = Arc::new(RemoteProfile::open(directory).unwrap());
    let server = RemoteServer::start(
        Arc::new(Shell::default()),
        Arc::clone(&profile),
        RemoteOptions {
            address: Ipv4Addr::LOCALHOST,
            port: 0,
            ..RemoteOptions::default()
        },
    )
    .unwrap();
    (server, profile)
}

fn fingerprint(directory: &Path) -> String {
    let (server, _) = restart(directory);
    exchange_tls(server.port(), INFO).unwrap().1
}

#[test]
fn one_port_speaks_both_versions_and_info_says_which() {
    let player = Player::start();
    let open = player.raw(false, INFO).json();
    assert_eq!(
        (&open["protocol"], &open["auth"], &open["fingerprint"]),
        (&json!(1), &json!(["code"]), &Value::Null)
    );
    assert_eq!(open["secure"], json!([2]));

    let (answer, seen) = exchange_tls(player.server.port(), INFO).unwrap();
    let secure = answer.json();
    assert_eq!(
        (&secure["protocol"], &secure["auth"]),
        (&json!(2), &json!(["opaque"]))
    );
    assert_eq!(secure["fingerprint"], json!(seen));
    assert_eq!(seen.len(), 64);
    assert!(secure.get("secure").is_none());
    assert_eq!(
        (&secure["id"], &secure["session"], &secure["paired"]),
        (&open["id"], &open["session"], &json!(false))
    );
}

#[test]
fn tls_keeps_every_check_in_front_of_the_routes() {
    let player = Player::start();
    player.know(CLIENT);
    let auth = player.signed("nonce-nonce-0001", "GET", "/v1/state");
    let auth = auth.header();
    for (text, status, code) in [
        (
            format!("GET /v1/state HTTP/1.1\r\nHost: localhost\r\nOrigin: null\r\n{auth}\r\n"),
            403,
            "origin",
        ),
        (
            format!("GET /v1/state HTTP/1.1\r\nHost: player.example.com\r\n{auth}\r\n"),
            403,
            "host",
        ),
        (
            "POST /v1/command HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}".into(),
            415,
            "content_type",
        ),
        (
            format!(
                "GET /v1/state HTTP/1.1\r\nHost: localhost\r\nX: {}\r\n\r\n",
                "a".repeat(70_000)
            ),
            413,
            "too_large",
        ),
        ("nonsense\r\n\r\n".into(), 400, "bad_request"),
    ] {
        let answer = player.raw(true, &text);
        assert_eq!((answer.status, answer.code()), (status, code.to_owned()));
    }
}

#[test]
fn each_channel_has_only_the_routes_of_its_version() {
    let player = Player::start();
    let ask = json!({"client_id":CLIENT,"client_name":"Phone"}).to_string();
    for (method, body) in [("GET", ""), ("POST", ask.as_str())] {
        for route in ["/v2/pair", "/v2/pair/login", "/v2/state"] {
            let answer = player.raw(false, &request(method, route, "", body));
            assert_eq!((answer.status, answer.code()), (404, "not_found".into()));
        }
    }
    for route in ["/v1/pair", "/v1/pair/confirm", "/v1/pair/cancel"] {
        for secure in [true, false] {
            let answer = player.raw(secure, &request("POST", route, "", &ask));
            assert_eq!(
                (answer.status, answer.code()),
                (403, "update_needed".into()),
                "{route} {secure}"
            );
        }
    }
    let answer = player.raw(true, &request("POST", "/v2/other", "", &ask));
    assert_eq!((answer.status, answer.code()), (404, "not_found".into()));
    assert!(player.shell.prompts.lock().unwrap().is_empty());
}

#[test]
fn only_tls_1_3_opens_and_no_session_is_ever_resumed() {
    let player = Player::start();
    let port = player.server.port();
    let (old, _) = client(&rustls::version::TLS12);
    assert!(handshake(&old, connect(port)).is_err());

    let (config, seen) = client(&rustls::version::TLS13);
    for _ in 0..3 {
        seen.fingerprint.lock().unwrap().clear();
        let mut stream = handshake(&config, connect(port)).unwrap();
        assert_eq!(stream.conn.handshake_kind(), Some(HandshakeKind::Full));
        assert!(
            !seen.fingerprint.lock().unwrap().is_empty(),
            "the certificate is shown on every connection"
        );
        stream.write_all(INFO.as_bytes()).unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        assert_eq!(parse(&reply).unwrap().status, 200);
        assert_eq!(stream.conn.tls13_tickets_received(), 0);
    }
}

#[test]
fn a_version_2_signature_controls_the_player_once_and_only_over_tls() {
    let player = Player::start();
    player.at(500);
    player.know(CLIENT);
    let refusal = |answer: &Answer| (answer.status, answer.code());
    let (stale, unpaired) = ((401, "stale".to_owned()), (401, "unpaired".to_owned()));

    let info = player.signed("nonce-nonce-0001", "GET", "/v1/info");
    let info = player.send_signed(true, &info).json();
    assert_eq!(info["paired"], true);
    let port = player.server.port();
    assert_eq!(
        info["addresses"],
        json!([{"host":"192.168.7.9","port":port,"kind":"lan"},
               {"host":"100.64.0.10","port":port,"kind":"overlay"}])
    );
    assert!(player.raw(true, INFO).json().get("addresses").is_none());

    let body = r#"{"id":"a","action":"volume","value":5}"#;
    let command = Signed {
        body,
        ..player.signed("nonce-nonce-0002", "POST", "/v1/command")
    };
    // Heard by someone in between: over HTTP it is worth nothing.
    assert_eq!(refusal(&player.send_signed(false, &command)), unpaired);
    assert_eq!(player.send_signed(true, &command).status, 200);
    assert_eq!(
        *player.shell.commands.lock().unwrap(),
        [Command::Volume(5.0)]
    );
    assert_eq!(refusal(&player.send_signed(true, &command)), stale);

    let state = player.signed("nonce-nonce-0003", "GET", "/v1/state");
    let changed = |change: fn(&mut Signed<'_>)| {
        let mut signed = state.clone();
        change(&mut signed);
        refusal(&player.send_signed(true, &signed))
    };
    assert_eq!(changed(|signed| signed.at = 469), stale);
    assert_eq!(changed(|signed| signed.at = 531), stale);
    assert_eq!(changed(|signed| signed.session = "another".into()), stale);
    // Not "paired": false, or the phone would throw a good pairing away.
    let late_info = |signed: &mut Signed<'_>| (signed.target, signed.at) = ("/v1/info", 469);
    assert_eq!(changed(late_info), stale);
    let info_after_a_restart = |signed: &mut Signed<'_>| {
        signed.target = "/v1/info";
        signed.session = "another".into();
    };
    assert_eq!(changed(info_after_a_restart), stale);
    // The certificate of a device in between, which passed the request on.
    let foreign = |signed: &mut Signed<'_>| signed.certificate = sha256_hex(b"another");
    assert_eq!(changed(foreign), unpaired);
    assert_eq!(changed(|signed| signed.player = OTHER.into()), unpaired);
    assert_eq!(changed(|signed| signed.version = 1), unpaired);
    let text = request("GET", "/v1/browse", &state.header(), "");
    assert_eq!(refusal(&player.raw(true, &text)), unpaired);
    // None of these used it up.
    assert_eq!(player.send_signed(true, &state).status, 200);

    let unpair = Signed {
        body: "{}",
        ..player.signed("nonce-nonce-0004", "POST", "/v1/unpair")
    };
    assert_eq!(player.send_signed(true, &unpair).status, 200);
    assert!(!player.takes_the_phone("nonce-nonce-0005"));
}

#[test]
fn a_stranger_and_a_paired_phone_are_refused_in_the_same_words() {
    let player = Player::start();
    player.at(500);
    let token = "a-token-of-version-1";
    let digest = <sha2::Sha256 as sha2::Digest>::digest(token);
    player.profile.add(CLIENT, "Old phone", token).unwrap();
    player.know(OTHER);
    let nobody = "6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c03";
    for (method, target, body) in [
        ("GET", "/v1/state", ""),
        ("GET", "/v1/info", ""),
        ("GET", "/v1/nothing", ""),
        ("POST", "/v1/command", r#"{"id":"a","action":"pause"}"#),
        ("POST", "/v1/unpair", "{}"),
    ] {
        for secure in [true, false] {
            let signed = |client: &'static str, key: &[u8], version: u32| {
                let signed = Signed {
                    client,
                    key,
                    version,
                    body,
                    ..player.signed("nonce-nonce-0001", method, target)
                };
                player.send_signed(secure, &signed)
            };
            let unsigned = player.raw(secure, &request(method, target, "", body));
            if target == "/v1/info" {
                assert_eq!(unsigned.json()["paired"], false);
            } else {
                assert_eq!((unsigned.status, unsigned.code()), (401, "unpaired".into()));
            }
            let mut refused = vec![
                // Nobody knows this one, whatever key it tries.
                signed(nobody, &KEY, 2),
                signed(nobody, b"", 2),
                signed(nobody, &[0; 32], 2),
                signed(nobody, b"", 1),
                signed(nobody, &[0; 32], 1),
                // Paired, with a wrong signature.
                signed(OTHER, &[1; 32], 2),
                signed(CLIENT, &[1; 32], 1),
                signed(CLIENT, token.as_bytes(), 1),
            ];
            // Paired, with the right key on the wrong channel or in the wrong words.
            if secure {
                refused.push(signed(CLIENT, &digest, 1));
                refused.push(signed(CLIENT, &digest, 2));
                refused.push(signed(OTHER, &KEY, 1));
            } else {
                refused.push(signed(OTHER, &KEY, 2));
                refused.push(signed(OTHER, &KEY, 1));
                refused.push(signed(CLIENT, &digest, 2));
            }
            for answer in refused {
                assert_eq!(answer, unsigned, "{method} {target} {secure}");
            }
        }
    }
    assert!(player.shell.commands.lock().unwrap().is_empty());
    assert_eq!(player.profile.phones().len(), 2);
}

#[test]
fn a_long_reply_arrives_whole_and_says_where_it_ends() {
    let player = Player::start();
    player.know(CLIENT);
    let directory = tempfile::tempdir().unwrap();
    let cover = directory.path().join("cover.png");
    // Noise, which no format makes small.
    let mut seed = 1_u32;
    image::RgbImage::from_fn(640, 480, |_, _| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        image::Rgb([(seed >> 24) as u8, (seed >> 16) as u8, (seed >> 8) as u8])
    })
    .save(&cover)
    .unwrap();
    *player.shell.state.lock().unwrap() = HostState {
        status: PlaybackStatus::Playing,
        title: Some("Film".into()),
        artwork: Some(cover),
        ..HostState::default()
    };
    let state = player.signed("nonce-nonce-0001", "GET", "/v1/state");
    let link = player.send_signed(true, &state).json()["item"]["artwork"].clone();
    let picture = player.signed("nonce-nonce-0002", "GET", link.as_str().unwrap());
    let picture = player.send_signed(true, &picture);
    assert!(picture.body.len() > 100_000, "{}", picture.body.len());
    let length = format!("Content-Length: {}\r\n", picture.body.len());
    assert!(picture.head.contains(&length));
    image::load_from_memory_with_format(&picture.body, image::ImageFormat::Jpeg).unwrap();
}

#[test]
fn a_handshake_alone_takes_one_of_the_few_places_of_a_stranger() {
    let player = Player::start();
    let port = player.server.port();
    let mut held: Vec<_> = (0..4).map(|_| dial(connect(port)).unwrap()).collect();
    let refused = exchange(port, INFO.as_bytes()).unwrap();
    assert_eq!(refused.code(), "busy");
    assert!(dial(connect(port)).is_err());
    held.pop();
    let end = Instant::now() + Duration::from_secs(5);
    while exchange_tls(port, INFO).is_err() {
        assert!(Instant::now() < end, "the place was not given back");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn handshake_and_request_together_have_eight_seconds() {
    let player = Player::start();
    let mut stream = connect(player.server.port());
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let start = Instant::now();
    let mut phone = connection(&client(&rustls::version::TLS13).0);
    let mut hello = Vec::new();
    phone.write_tls(&mut hello).unwrap();
    // The handshake takes almost five seconds, and then the request never ends.
    for part in hello.chunks(hello.len().div_ceil(6)) {
        stream.write_all(part).unwrap();
        std::thread::sleep(Duration::from_millis(800));
    }
    while phone.is_handshaking() {
        phone.complete_io(&mut stream).unwrap();
    }
    stream
        .set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    phone.writer().write_all(b"GET /").unwrap();
    while start.elapsed() < Duration::from_secs(20) {
        phone.writer().write_all(b"a").unwrap();
        if phone.write_tls(&mut stream).is_err() {
            break;
        }
        match stream.read(&mut [0; 64]) {
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Ok(1..) => {}
            Ok(0) | Err(_) => break,
        }
    }
    // Eight more seconds after the handshake would end later than at twelve.
    let taken = start.elapsed().as_secs_f64();
    assert!((7.5..12.0).contains(&taken), "{taken}");
}

#[test]
fn a_private_session_does_not_even_shake_hands() {
    let player = Player::start();
    let mut stream = connect(player.server.port());
    // The connection is there before the session starts.
    std::thread::sleep(Duration::from_millis(100));
    player.shell.private.store(true, Ordering::Release);
    connection(&client(&rustls::version::TLS13).0)
        .write_tls(&mut stream)
        .unwrap();
    let mut heard = Vec::new();
    let _ = stream.read_to_end(&mut heard);
    assert!(heard.is_empty());
}

#[test]
fn bytes_that_only_look_like_tls_harm_nobody() {
    let player = Player::start();
    for start in [
        &b"\x16"[..],
        b"\x16\x03\x01\xff\xff",
        b"\x16GET / HTTP/1.1\r\n\r\n",
    ] {
        let mut stream = connect(player.server.port());
        stream.write_all(start).unwrap();
        let _ = stream.shutdown(Shutdown::Write);
        let mut heard = Vec::new();
        let _ = stream.read_to_end(&mut heard);
        assert!(parse(&heard).is_none(), "no HTTP comes back");
    }
    assert_eq!(player.raw(true, INFO).status, 200);
}

// ---- Pairing ---------------------------------------------------------------

/// What the phone keeps of the first step.
#[derive(Clone)]
pub(super) struct Asked {
    client: String,
    request: String,
    reply: Vec<u8>,
    certificate: String,
}

impl Asked {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.reply).unwrap()
    }

    fn id(&self) -> String {
        self.json()["pairing_id"].as_str().unwrap().to_owned()
    }

    fn login(&self, code: &str) -> (PhoneLogin, String) {
        let player = self.json()["player"]["id"].as_str().unwrap().to_owned();
        let certificate = before::unhex(&self.certificate).unwrap();
        let exchange = Exchange {
            client_id: &self.client,
            player_id: &player,
            certificate: Fingerprint::from_bytes(&certificate.try_into().unwrap()),
            request: self.request.as_bytes(),
            response: &self.reply,
        };
        let code = PairingCode::parse(code).unwrap();
        let (login, ke1) = PhoneLogin::start(&code, &exchange).unwrap();
        (login, URL_SAFE_NO_PAD.encode(ke1))
    }
}

fn finish(login: PhoneLogin, answer: &Answer) -> Option<PhoneFinish> {
    let ke2 = answer.json()["ke2"].as_str().unwrap().to_owned();
    login.finish(&URL_SAFE_NO_PAD.decode(ke2).unwrap()).ok()
}

impl Player {
    fn tell(&self, route: &str, body: &Value) -> Answer {
        self.raw(true, &request("POST", route, "", &body.to_string()))
    }

    pub(in crate::remote) fn ask(&self, client: &str) -> Answer {
        let body = json!({"client_id":client,"client_name":" My\u{202e}\n phone "}).to_string();
        let text = request("POST", "/v2/pair", "", &body);
        let (answer, certificate) = exchange_tls(self.server.port(), &text).unwrap();
        if answer.status == 202 {
            *self.asked.lock().unwrap() = Some(Asked {
                client: client.to_owned(),
                request: body,
                reply: answer.body.clone(),
                certificate,
            });
        }
        answer
    }

    fn asked(&self) -> Asked {
        self.asked.lock().unwrap().clone().unwrap()
    }

    fn login(&self, asked: &Asked, ke1: &str) -> Answer {
        self.tell(
            "/v2/pair/login",
            &json!({"pairing_id":asked.id(),"ke1":ke1}),
        )
    }

    fn finish(&self, asked: &Asked, ke3: &[u8]) -> Answer {
        let ke3 = URL_SAFE_NO_PAD.encode(ke3);
        self.tell(
            "/v2/pair/finish",
            &json!({"pairing_id":asked.id(),"ke3":ke3}),
        )
    }

    /// The user types this code. The answer to the login when it goes no further.
    pub(in crate::remote) fn confirm(&self, code: &str) -> Answer {
        let asked = self.asked();
        let (login, ke1) = asked.login(code);
        let answer = self.login(&asked, &ke1);
        if answer.status != 200 {
            return answer;
        }
        match finish(login, &answer) {
            Some(phone) => self.finish(&asked, &phone.ke3),
            None => answer,
        }
    }

    fn wrong_code(&self) -> String {
        let code = self.prompt().code;
        let first = if code.starts_with('B') { 'C' } else { 'B' };
        format!("{first}{}", &code[1..])
    }
}

#[test]
fn asking_until_it_locks_leaves_no_code_on_the_screen() {
    let player = Player::start();
    let mut shown = Vec::new();
    for _ in 0..3 {
        assert_eq!(player.ask(CLIENT).status, 202);
        shown.push(player.prompt().pairing_id);
    }
    let fourth = player.ask(CLIENT);
    assert_eq!(
        (fourth.status, fourth.code()),
        (429, "pairing_locked".into())
    );
    assert_eq!(player.hidden(), shown);
}

#[test]
fn a_pairing_the_disk_refuses_leaves_the_phone_as_it_was() {
    let player = Player::start();
    player.know(CLIENT);
    assert_eq!(player.ask(CLIENT).status, 202);
    let prompt = player.prompt();
    // Nobody can put a file in the place of a directory.
    let list = player.directory.path().join("phones.json");
    std::fs::remove_file(&list).unwrap();
    std::fs::create_dir(&list).unwrap();
    let refused = player.confirm(&prompt.code);
    assert_eq!(
        (refused.status, refused.code()),
        (503, "unavailable".into())
    );
    assert_eq!(player.hidden(), [prompt.pairing_id]);
    assert!(player.takes_the_phone("nonce-nonce-0001"), "the older key");

    std::fs::remove_dir(&list).unwrap();
    assert_eq!(player.ask(CLIENT).status, 202);
    assert_eq!(player.confirm(&player.prompt().code).status, 200);
    assert!(!player.takes_the_phone("nonce-nonce-0002"));
}

#[test]
fn six_letters_pair_a_phone_and_its_older_token_stops_working() {
    let player = Player::start();
    let token = player.pair(CLIENT);
    let other = player.pair(OTHER);
    assert_eq!(player.get("/v1/state", &token).status, 200);

    let answer = player.ask(CLIENT);
    let asked = player.asked();
    assert_eq!(
        (answer.status, &answer.json()["expires_in"]),
        (202, &json!(60))
    );
    assert_eq!(
        answer.json()["player"],
        json!({"id":player.profile.player_id(),"name":"Desk"})
    );
    let prompt = player.prompt();
    assert_eq!(prompt.pairing_id, asked.id());
    assert_eq!(prompt.client_name, "My phone");
    assert_eq!(prompt.code.len(), 6);
    let letters = "BCDFGHJKLMNPQRSTVWXZ";
    assert!(prompt.code.chars().all(|letter| letters.contains(letter)));
    let text = String::from_utf8(answer.body).unwrap();
    assert!(!text.contains(&prompt.code));
    assert!(!format!("{prompt:?}").contains(&prompt.code));
    // Until the last step nothing has changed for the phone.
    assert_eq!(player.get("/v1/state", &token).status, 200);

    let (login, ke1) = asked.login(&prompt.code.to_lowercase());
    let answer = player.login(&asked, &ke1);
    assert_eq!(
        (answer.status, &answer.json()["attempts_left"]),
        (200, &json!(4))
    );
    let phone = finish(login, &answer).expect("the player knows the code");
    assert_eq!(player.get("/v1/state", &token).status, 200);
    let answer = player.finish(&asked, &phone.ke3);
    assert_eq!(answer.status, 200);
    let info = answer.json()["player"].clone();
    assert_eq!(
        (&info["paired"], &info["protocol"], &info["fingerprint"]),
        (&json!(true), &json!(2), &json!(asked.certificate))
    );
    assert!(info["addresses"].is_array());
    assert_eq!(player.hidden(), [prompt.pairing_id]);

    // The key was never sent, and it is the one that counts now.
    let hex: String = phone
        .key
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sent = String::from_utf8(answer.body).unwrap();
    assert!(!sent.contains(&hex) && !sent.contains(&URL_SAFE_NO_PAD.encode(phone.key.as_bytes())));
    let state = Signed {
        key: phone.key.as_bytes(),
        ..player.signed("nonce-nonce-0001", "GET", "/v1/state")
    };
    assert_eq!(player.send_signed(true, &state).status, 200);
    assert_eq!(player.get("/v1/state", &token).code(), "unpaired");
    assert_eq!(player.get("/v1/state", &other).status, 200);
    let list = std::fs::read_to_string(player.directory.path().join("phones.json")).unwrap();
    assert!(list.contains(&format!("\"okplayer-2:{hex}\"")));
    assert_eq!(player.profile.phones().len(), 2);
    // The last message works once, and a removed phone is out at once.
    assert_eq!(player.finish(&asked, &phone.ke3).code(), "pairing_expired");
    assert!(player.profile.remove(CLIENT).unwrap());
    let late = Signed {
        nonce: "nonce-nonce-0002",
        ..state
    };
    assert_eq!(player.send_signed(true, &late).code(), "unpaired");
}

#[test]
fn five_guesses_are_all_even_when_the_phone_never_answers() {
    let player = Player::start();
    player.ask(CLIENT);
    let asked = player.asked();
    let code = player.prompt().code;
    for left in (0..5).rev() {
        // It could tell from each reply whether its code was right.
        let (_, ke1) = asked.login(&player.wrong_code());
        let answer = player.login(&asked, &ke1);
        assert_eq!(
            (answer.status, &answer.json()["attempts_left"]),
            (200, &json!(left))
        );
    }
    assert!(
        player.hidden().is_empty(),
        "the fifth can still be finished"
    );
    let answer = player.confirm(&code);
    assert_eq!(
        (answer.status, answer.code()),
        (410, "pairing_expired".into())
    );
    assert_eq!(player.hidden(), [asked.id()]);
    assert!(player.profile.phones().is_empty());
}

#[test]
fn a_wrong_code_can_be_corrected_up_to_the_fifth() {
    let player = Player::start();
    player.ask(CLIENT);
    for left in (1..5).rev() {
        let answer = player.confirm(&player.wrong_code());
        assert_eq!(answer.json()["attempts_left"], left);
    }
    assert_eq!(player.confirm(&player.prompt().code).status, 200);
    assert_eq!(player.profile.phones().len(), 1);
}

#[test]
fn the_last_message_fits_only_the_last_reply_of_its_own_pairing() {
    let player = Player::start();
    let refusal = |answer: &Answer| (answer.status, answer.code());
    let wrong = (403, "wrong_code".to_owned());
    player.ask(CLIENT);
    let first = player.asked();
    let code = player.prompt().code;
    let step = |asked: &Asked, code: &str| {
        let (login, ke1) = asked.login(code);
        finish(login, &player.login(asked, &ke1)).unwrap().ke3
    };
    // Before any login, and for a reply that another one has followed.
    assert_eq!(refusal(&player.finish(&first, &[1; 64])), wrong);
    let old = step(&first, &code);
    let new = step(&first, &code);
    assert_eq!(refusal(&player.finish(&first, &old)), wrong);
    // That one was spent on it.
    assert_eq!(refusal(&player.finish(&first, &new)), wrong);
    // A login that is refused takes the wait for the last message with it.
    let new = step(&first, &code);
    assert_eq!(player.login(&first, "AAAA").status, 400);
    assert_eq!(refusal(&player.finish(&first, &new)), wrong);

    // From one pairing to the next, of the same phone and at another player.
    let new = step(&first, &code);
    player.ask(CLIENT);
    let second = player.asked();
    step(&second, &player.prompt().code);
    assert_eq!(refusal(&player.finish(&second, &new)), wrong);
    assert_eq!(
        refusal(&player.finish(&first, &new)),
        (410, "pairing_expired".into())
    );
    assert!(player.profile.phones().is_empty());
}

#[test]
fn a_broken_message_costs_what_a_good_one_does() {
    let player = Player::start();
    player.ask(CLIENT);
    let asked = player.asked();
    let id = asked.id();
    let (_, ke1) = asked.login(&player.prompt().code);
    let long = format!("{ke1}AAAA");
    let bodies = [
        json!({"pairing_id":id,"ke1":ke1[..100]}),
        json!({"pairing_id":id,"ke1":long}),
        json!({"pairing_id":id,"ke1":"not base64!"}),
        json!({"pairing_id":id}),
        json!({"pairing_id":id,"ke1":""}),
    ];
    // One for no pairing of this player costs nothing.
    let other = json!({"pairing_id":"another","ke1":ke1});
    assert_eq!(
        player.tell("/v2/pair/login", &other).code(),
        "pairing_expired"
    );
    for (left, body) in (0..5).rev().zip(bodies) {
        let answer = player.tell("/v2/pair/login", &body);
        assert_eq!((answer.status, answer.code()), (400, "bad_request".into()));
        assert_eq!(answer.json()["error"]["attempts_left"], left);
    }
    // Nothing is left to finish, so the code goes away.
    assert!(player.hidden().contains(&id));
    assert_eq!(
        player.confirm(&player.prompt().code).code(),
        "pairing_expired"
    );

    // A broken last message spends the reply it belongs to.
    player.ask(CLIENT);
    let asked = player.asked();
    let (login, ke1) = asked.login(&player.prompt().code);
    let phone = finish(login, &player.login(&asked, &ke1)).unwrap();
    assert_eq!(
        player.finish(&asked, &phone.ke3[..63]).code(),
        "bad_request"
    );
    assert_eq!(player.finish(&asked, &phone.ke3).code(), "wrong_code");
    assert_eq!(player.confirm(&player.prompt().code).status, 200);
}

#[test]
fn a_device_in_between_cannot_let_a_phone_finish() {
    let player = Player::start();
    player.ask(CLIENT);
    let honest = player.asked();
    let code = player.prompt().code;
    let changed = |change: fn(&mut Asked)| {
        let mut asked = honest.clone();
        change(&mut asked);
        asked
    };
    let reworded = |asked: &mut Asked, from: &str, to: &str| {
        let text = String::from_utf8(asked.reply.clone()).unwrap();
        assert!(text.contains(from));
        asked.reply = text.replace(from, to).into_bytes();
    };
    let mut name = honest.clone();
    reworded(&mut name, "Desk", "Disk");
    let mut space = honest.clone();
    reworded(&mut space, "\"expires_in\":60", "\"expires_in\": 60");
    for asked in [
        // It shows its own certificate and passes everything on.
        changed(|asked| asked.certificate = sha256_hex(b"another")),
        changed(|asked| asked.request = asked.request.replace("phone", "Phone")),
        name,
        space,
    ] {
        let (login, ke1) = asked.login(&code);
        // The player is asked about the pairing it knows.
        let answer = player.login(&honest, &ke1);
        assert_eq!(answer.status, 200);
        assert!(finish(login, &answer).is_none());
    }
    // The honest one still fits, so the code was right all along.
    assert_eq!(player.confirm(&code).status, 200);
}

#[test]
fn pairing_expires_runs_out_and_locks() {
    let player = Player::start();
    // Expired.
    player.ask(CLIENT);
    let busy = player.ask(OTHER);
    assert_eq!((busy.status, busy.code()), (409, "pairing_busy".into()));
    player.at(60);
    assert_eq!(
        player.confirm(&player.prompt().code).code(),
        "pairing_expired"
    );
    // Used up.
    assert_eq!(player.ask(OTHER).status, 202);
    for _ in 0..5 {
        player.confirm(&player.wrong_code());
    }
    assert_eq!(
        player.confirm(&player.prompt().code).code(),
        "pairing_expired"
    );
    // Cancelled on the player: the third that nobody finished.
    assert_eq!(player.ask(CLIENT).status, 202);
    player.server.cancel_pairing(&player.asked().id());
    let locked = player.ask(CLIENT);
    assert_eq!(
        (locked.status, locked.code()),
        (429, "pairing_locked".into())
    );
    assert_eq!(locked.json()["error"]["retry_after"], 60);
    assert_eq!(player.shell.prompts.lock().unwrap().len(), 3);
    player.at(120);
    player.ask(CLIENT);
    assert_eq!(player.confirm(&player.prompt().code).status, 200);
}

#[test]
fn a_phone_can_take_back_its_request() {
    let player = Player::start();
    let first = player.ask(CLIENT).json();
    let cancel = json!({"pairing_id":first["pairing_id"]});
    let cancelled = player.tell("/v2/pair/cancel", &cancel);
    assert_eq!((cancelled.status, cancelled.json()), (200, json!({})));
    assert_eq!(player.hidden().len(), 1);
    assert_eq!(
        player.confirm(&player.prompt().code).code(),
        "pairing_expired"
    );
    // Another phone does not wait, and repeating the request changes nothing.
    assert_eq!(player.ask(OTHER).status, 202);
    assert_eq!(player.tell("/v2/pair/cancel", &cancel).status, 200);
    let other = json!({"pairing_id":player.asked().id()});
    player.tell("/v2/pair/cancel", &other);
    // Two cancelled ones count: the third locks.
    player.ask(CLIENT);
    player.at(60);
    assert_eq!(player.ask(CLIENT).code(), "pairing_locked");
}

#[test]
fn asking_to_pair_tells_nobody_which_phones_are_known() {
    let player = Player::start();
    player.know(CLIENT);
    let mut answers = Vec::new();
    for client in [CLIENT, OTHER] {
        let mut reply = player.ask(client).json();
        let id = json!({"pairing_id":reply["pairing_id"].take()});
        player.tell("/v2/pair/cancel", &id);
        answers.push(reply);
    }
    assert_eq!(answers[0], answers[1]);
    // The request alone takes nothing away from the phone that is paired.
    assert!(player.takes_the_phone("nonce-nonce-0001"));
}

#[test]
fn a_shell_that_panics_costs_one_connection_and_no_place() {
    let player = Player::start();
    player.shell.broken.store(true, Ordering::Release);
    let body = json!({"client_id":CLIENT}).to_string();
    let text = request("POST", "/v2/pair", "", &body);
    assert!(exchange_tls(player.server.port(), &text).is_err());
    player.shell.broken.store(false, Ordering::Release);
    assert_eq!(player.ask(OTHER).status, 202);
    assert_eq!(player.confirm(&player.prompt().code).status, 200);
}

// ---- Files -----------------------------------------------------------------

#[test]
fn the_certificate_is_made_once_before_any_port_opens() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("identity.json");
    let profile = RemoteProfile::open(root.path()).unwrap();
    let first = std::fs::read(&file).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    // A second player with the same settings touches nothing.
    assert!(matches!(
        RemoteProfile::open(root.path()),
        Err(ProfileError::InUse)
    ));
    let id = profile.player_id();
    drop(profile);
    let seen = fingerprint(root.path());
    assert_eq!(seen, fingerprint(root.path()));
    assert_eq!(std::fs::read(&file).unwrap(), first);
    let cert: Value = serde_json::from_slice(&first).unwrap();
    let cert = URL_SAFE_NO_PAD.decode(cert["cert"].as_str().unwrap());
    assert_eq!(sha256_hex(&cert.unwrap()), seen);

    // The list is lost: another player to every phone, with the same certificate.
    std::fs::remove_file(root.path().join("phones.json")).unwrap();
    let profile = RemoteProfile::open(root.path()).unwrap();
    assert_ne!(profile.player_id(), id);
}

#[test]
fn a_certificate_that_cannot_be_used_is_kept_aside_and_replaced() {
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let file = root.path().join("identity.json");
    let read = |path: &Path| -> Value {
        serde_json::from_slice(&std::fs::read(path.join("identity.json")).unwrap()).unwrap()
    };
    let old = fingerprint(root.path());
    fingerprint(other.path());
    let (mine, foreign) = (read(root.path()), read(other.path()));
    RemoteProfile::open(root.path())
        .unwrap()
        .add_secure(CLIENT, "Phone", &SigningKey::from_bytes(&KEY))
        .unwrap();
    for broken in [
        String::new(),
        mine.to_string()[..200].to_owned(),
        json!({"cert":"","key":""}).to_string(),
        json!({"cert":mine["cert"]}).to_string(),
        // The key of another certificate.
        json!({"cert":mine["cert"],"key":foreign["key"]}).to_string(),
    ] {
        std::fs::write(&file, &broken).unwrap();
        assert_ne!(fingerprint(root.path()), old, "{broken}");
        let aside = root.path().join("identity.unreadable.json");
        assert_eq!(std::fs::read_to_string(aside).unwrap(), broken);
        // The phones stay in the list, and the new certificate stays too.
        assert_eq!(fingerprint(root.path()), fingerprint(root.path()));
    }
    let profile = RemoteProfile::open(root.path()).unwrap();
    assert_eq!(profile.phones().len(), 1);
}

#[test]
fn a_certificate_that_cannot_be_read_now_is_not_replaced() {
    let root = tempfile::tempdir().unwrap();
    // Reading it fails, whoever runs this test.
    let file = root.path().join("identity.json");
    std::fs::create_dir(&file).unwrap();
    assert!(matches!(
        RemoteProfile::open(root.path()),
        Err(ProfileError::Io(_))
    ));
    assert!(file.is_dir());
}

/// The list of phones as the players before version 2 read, check and write it,
/// copied from them.
mod before {
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize)]
    pub struct PairedPhone {
        pub id: String,
        pub name: String,
        pub created: u64,
        pub last_seen: u64,
    }

    #[derive(Serialize, Deserialize)]
    pub struct StoredPhone {
        #[serde(flatten)]
        pub phone: PairedPhone,
        pub token_sha256: String,
    }

    #[derive(Serialize, Deserialize)]
    pub struct Document {
        pub version: u32,
        pub id: String,
        pub phones: Vec<StoredPhone>,
    }

    pub fn unhex(text: &str) -> Option<Vec<u8>> {
        let digits: Option<Vec<_>> = text.chars().map(|digit| digit.to_digit(16)).collect();
        let digits = digits.filter(|digits| digits.len() == 64)?;
        Some(
            digits
                .chunks(2)
                .map(|pair| (pair[0] * 16 + pair[1]) as u8)
                .collect(),
        )
    }
}

#[test]
fn a_phone_paired_by_today_s_player_goes_on_without_a_change() {
    let root = tempfile::tempdir().unwrap();
    // As long as a real one.
    let token = &"practice-".repeat(5)[..43];
    let id = "0b7e2f64-7c1f-4f0e-9a53-8f4f7f3c2a10";
    let file = root.path().join("phones.json");
    let list = before::Document {
        version: 1,
        id: id.into(),
        phones: vec![before::StoredPhone {
            phone: before::PairedPhone {
                id: CLIENT.into(),
                name: "Phone".into(),
                created: 1_766_000_000,
                last_seen: 1_766_000_000,
            },
            token_sha256: sha256_hex(token.as_bytes()),
        }],
    };
    std::fs::write(&file, serde_json::to_vec_pretty(&list).unwrap()).unwrap();

    let (server, profile) = restart(root.path());
    assert_eq!(profile.player_id(), id);
    let ask = |method: &str, target: &str, body: &str| {
        let info = exchange(server.port(), INFO.as_bytes()).unwrap().json();
        let header = phone_authorization(&info, CLIENT, token, method, target, body.as_bytes());
        let header = format!("Authorization: {header}\r\n");
        let text = request(method, target, &header, body);
        exchange(server.port(), text.as_bytes()).unwrap()
    };
    let info = ask("GET", "/v1/info", "").json();
    assert_eq!(
        (&info["id"], &info["protocol"], &info["paired"]),
        (&json!(id), &json!(1), &json!(true))
    );
    assert_eq!(ask("GET", "/v1/state", "").status, 200);
    let pause = r#"{"id":"a","action":"pause"}"#;
    assert_eq!(ask("POST", "/v1/command", pause).status, 200);
    // The list has the fields it had, so today's player still reads it.
    let kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let mut expected = serde_json::to_value(&list).unwrap();
    expected["phones"][0]["last_seen"] = kept["phones"][0]["last_seen"].clone();
    assert_eq!(kept, expected);
    assert_eq!(ask("POST", "/v1/unpair", "{}").status, 200);
    assert_eq!(ask("GET", "/v1/state", "").status, 401);
}

#[test]
fn going_back_to_today_s_player_and_forward_again_costs_no_pairing() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("phones.json");
    let old = fingerprint(root.path());
    let profile = RemoteProfile::open(root.path()).unwrap();
    profile.add(OTHER, "Old phone", "token").unwrap();
    let key = SigningKey::from_bytes(&KEY);
    profile.add_secure(CLIENT, "Phone", &key).unwrap();
    drop(profile);

    // Today's player reads the list, sees the old phone and writes it back.
    let mut list: before::Document =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(list.version, 1);
    assert!(before::unhex(&list.phones[0].token_sha256).is_some());
    // The new phone's key is no key to it, so it lets nobody in with it.
    assert!(before::unhex(&list.phones[1].token_sha256).is_none());
    list.phones[0].phone.last_seen += 3600;
    std::fs::write(&file, serde_json::to_vec_pretty(&list).unwrap()).unwrap();

    let mut player = Player::start();
    let (server, profile) = restart(root.path());
    (player.server, player.profile) = (server, profile);
    let state = player.signed("nonce-nonce-0001", "GET", "/v1/state");
    assert_eq!(state.certificate, old);
    assert_eq!(player.send_signed(true, &state).status, 200);
}
