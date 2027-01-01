//! A player without a picture. It speaks version 2 as designed until
//! [`Settings`] make it misbehave, and reports everything a phone does to it.
mod library;
mod pairing;
mod settings;

pub use settings::{Manner, Settings};

use crate::http::{self, Message, Timed};
use crate::tls::{self, Certificate, HANDSHAKE, Identity};
use library::{Playback, YouTube};
use okp_pairing::Fingerprint;
use pairing::{Active, Lock, Sender};
use rustls::HandshakeKind;
use rustls::StreamOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// For the handshake and the request together, as in the real player.
const REQUEST_LIMIT: Duration = Duration::from_secs(8);
/// How long a silent player keeps a phone waiting.
const SILENCE: Duration = Duration::from_secs(120);

pub struct Options {
    pub bind: IpAddr,
    /// 0 picks a free one.
    pub port: u16,
    pub name: String,
    pub platform: String,
    pub id: Option<String>,
    /// Keeps the certificate, the id and the paired phones between runs.
    pub keep: Option<PathBuf>,
    pub settings: Settings,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            bind: Ipv4Addr::LOCALHOST.into(),
            port: 0,
            name: "Desk".into(),
            platform: "linux".into(),
            id: None,
            keep: None,
            settings: Settings::default(),
        }
    }
}

type Emit = Arc<dyn Fn(Value) + Send + Sync>;

struct World {
    settings: Settings,
    id: String,
    name: String,
    platform: String,
    port: u16,
    keep: Option<PathBuf>,
    own: Arc<Identity>,
    another: Arc<Identity>,
    phones: Vec<Paired>,
    pairing: Option<Active>,
    lock: Lock,
    /// One run of the server, what was signed for it lately, and its clock.
    session: String,
    seen: HashMap<String, u64>,
    started: Instant,
    playback: Playback,
    /// The number of the last connection.
    connections: u64,
    emit: Emit,
}

#[derive(Clone, Serialize, Deserialize)]
struct Paired {
    client_id: String,
    name: String,
    /// 1 or 2, the only version its signature is taken for.
    protocol: u8,
    key: String,
}

#[derive(Serialize, Deserialize)]
struct Kept {
    id: String,
    #[serde(flatten)]
    certificate: Certificate,
    phones: Vec<Paired>,
}

struct Reply {
    status: u16,
    kind: &'static str,
    body: Vec<u8>,
}

impl Reply {
    fn json(status: u16, body: &Value) -> Self {
        Self {
            status,
            kind: "application/json",
            body: body.to_string().into_bytes(),
        }
    }
}

struct Refusal {
    status: u16,
    error: Map<String, Value>,
}

impl Refusal {
    fn new(status: u16, code: &str, message: &str) -> Self {
        let mut error = Map::new();
        error.insert("code".into(), code.into());
        error.insert("message".into(), message.into());
        Self { status, error }
    }

    fn bad_request() -> Self {
        Self::new(
            400,
            "bad_request",
            "The player did not understand this request.",
        )
    }

    fn add(&mut self, field: &str, value: impl Into<Value>) {
        self.error.insert(field.into(), value.into());
    }
}

impl From<Refusal> for Reply {
    fn from(refusal: Refusal) -> Self {
        Self::json(refusal.status, &json!({"error":refusal.error}))
    }
}

impl Message {
    fn json(&self) -> Result<Value, Refusal> {
        let body: Option<Value> = serde_json::from_slice(&self.body).ok();
        body.filter(Value::is_object)
            .ok_or_else(Refusal::bad_request)
    }
}

/// What a connection came to, for the report at its end.
#[derive(Default)]
struct Report {
    tls: bool,
    handshake: Option<bool>,
    fingerprint: Option<String>,
    server_name: Option<String>,
    resumed: bool,
    /// Of the request, never of the handshake.
    bytes: usize,
}

#[derive(Clone)]
pub struct Player {
    world: Arc<Mutex<World>>,
    address: SocketAddr,
}

impl Player {
    /// Every report goes to `emit`, first of all `listening`.
    pub fn start(
        options: Options,
        emit: impl Fn(Value) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let kept = match options.keep.as_ref().map(std::fs::read) {
            Some(Ok(bytes)) => Some(serde_json::from_slice::<Kept>(&bytes)?),
            Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => None,
        };
        let kept = kept.unwrap_or_else(|| Kept {
            id: Uuid::new_v4().to_string(),
            certificate: Certificate::create(),
            phones: Vec::new(),
        });
        let identity = |certificate| {
            let identity = Identity::load(certificate).ok_or(io::ErrorKind::InvalidData)?;
            io::Result::Ok(Arc::new(identity))
        };
        let listener = TcpListener::bind((options.bind, options.port))?;
        let address = listener.local_addr()?;
        let playback = Playback::of(&options.platform);
        let world = World {
            settings: options.settings,
            id: options.id.unwrap_or(kept.id),
            name: options.name,
            platform: options.platform,
            port: address.port(),
            keep: options.keep,
            own: identity(kept.certificate)?,
            another: identity(Certificate::create())?,
            phones: kept.phones,
            pairing: None,
            lock: Lock::default(),
            session: Uuid::new_v4().simple().to_string(),
            seen: HashMap::new(),
            started: Instant::now(),
            playback,
            connections: 0,
            emit: Arc::new(emit),
        };
        world.save();
        (world.emit)(json!({
            "event": "listening", "host": address.ip().to_string(), "port": address.port(),
            "id": world.id(), "name": world.name(), "fingerprint": world.own.fingerprint.to_string(),
        }));
        let player = Self {
            world: Arc::new(Mutex::new(world)),
            address,
        };
        let served = player.clone();
        std::thread::spawn(move || {
            for (number, stream) in (1_u64..).zip(listener.incoming()) {
                let Ok(stream) = stream else { continue };
                served.world().connections = number;
                let player = served.clone();
                std::thread::spawn(move || player.connection(number, stream));
            }
        });
        Ok(player)
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One JSON object from a test, see [`crate::player`]'s commands in the help of
    /// the program. The answer is also a report.
    pub fn control(&self, line: &str) {
        let mut world = self.world();
        let report = match world.control(line) {
            Ok(report) => report,
            Err(message) => json!({"event":"error","message":message}),
        };
        (world.emit)(report);
    }

    fn connection(&self, number: u64, stream: TcpStream) {
        let mut report = Report::default();
        self.talk(number, stream, &mut report);
        let mut event = json!({
            "event": "connection", "number": number, "tls": report.tls, "bytes": report.bytes,
        });
        if report.tls {
            event["handshake"] = report.handshake.unwrap_or(false).into();
            event["fingerprint"] = report.fingerprint.into();
            event["server_name"] = report.server_name.into();
            event["resumed"] = report.resumed.into();
        }
        (self.world().emit)(event);
    }

    fn talk(&self, number: u64, stream: TcpStream, report: &mut Report) -> Option<()> {
        let mut socket = Timed::new(stream, REQUEST_LIMIT);
        report.tls = socket.first()? == HANDSHAKE;
        let (settings, identity) = {
            let world = self.world();
            (world.settings.clone(), world.identity())
        };
        let manner = if report.tls {
            settings.tls
        } else {
            settings.plain
        };
        let arrived = match manner {
            Manner::Ok if report.tls && settings.version < 2 => {
                // It waits for the end of a request that never comes.
                socket.drain()
            }
            Manner::Ok => return self.request(number, socket, &settings, &identity, report),
            Manner::Busy => {
                let busy = Refusal::new(
                    503,
                    "busy",
                    "The player has too many connections. Try again in a moment.",
                );
                socket.write_all(&Reply::from(busy).bytes()).ok()?;
                socket.close()
            }
            Manner::Silent => {
                socket.until = Instant::now() + SILENCE;
                socket.drain()
            }
            Manner::Garbage => {
                socket
                    .write_all(b"\x16\x03\x03\x00\x05no no\r\n\r\n")
                    .ok()?;
                socket.close()
            }
            Manner::Closed => {
                let mut some = [0; 4096];
                let count = io::Read::read(&mut socket, &mut some).ok()?;
                count + socket.close()
            }
        };
        if !report.tls {
            report.bytes = arrived;
        }
        Some(())
    }

    fn request(
        &self,
        number: u64,
        mut socket: Timed,
        settings: &Settings,
        identity: &Identity,
        report: &mut Report,
    ) -> Option<()> {
        let host = socket.stream.local_addr().ok()?.ip();
        if !report.tls {
            let request = http::read_request(&mut socket, &mut report.bytes);
            let reply = match &request {
                Ok(request) => self.answer(number, request, None, host, settings)?,
                Err(error) => unreadable(error)?.bytes(),
            };
            socket.until = Instant::now() + REQUEST_LIMIT;
            socket.write_all(&reply).ok()?;
            socket.close();
            return Some(());
        }
        report.fingerprint = Some(identity.fingerprint.to_string());
        report.handshake = Some(false);
        let mut connection = identity.server(settings.tickets);
        while connection.is_handshaking() {
            let done = connection.complete_io(&mut socket);
            report.server_name = connection.server_name().map(Into::into);
            done.ok()?;
        }
        report.handshake = Some(true);
        report.resumed = connection.handshake_kind() == Some(HandshakeKind::Resumed);
        let mut stream = StreamOwned::new(connection, socket);
        let request = http::read_request(&mut stream, &mut report.bytes);
        let seen = Some(identity.fingerprint);
        let reply = match &request {
            Ok(request) => self.answer(number, request, seen, host, settings)?,
            Err(error) => unreadable(error)?.bytes(),
        };
        stream.sock.until = Instant::now() + REQUEST_LIMIT;
        stream.write_all(&reply).ok()?;
        stream.conn.send_close_notify();
        stream.flush().ok()?;
        stream.sock.close();
        Some(())
    }

    /// The reply, or `None` when the phone gets none.
    fn answer(
        &self,
        number: u64,
        request: &Message,
        seen: Option<Fingerprint>,
        host: IpAddr,
        settings: &Settings,
    ) -> Option<Vec<u8>> {
        let mut event = json!({
            "event": "request", "connection": number, "tls": seen.is_some(),
            "method": request.method(), "target": request.target(),
        });
        let reply = if let Some(relay) = &settings.relay {
            let (status, reply) = match passed_on(relay, &request.raw, seen.is_some()) {
                Ok(reply) => (reply.status(), Some(reply.raw)),
                Err(_) => (None, None),
            };
            event["relayed"] = true.into();
            event["status"] = status.into();
            reply
        } else {
            let mut world = self.world();
            let sender = world.sender(request, seen);
            event["signature"] = match &sender {
                Sender::Unknown(what) | Sender::Phone(_, what) => (*what).into(),
                Sender::Stale => "stale".into(),
            };
            let reply = world
                .route(request, seen, host, sender)
                .unwrap_or_else(Reply::from);
            event["status"] = reply.status.into();
            Some(reply.bytes())
        };
        let lost = settings.lose_reply_to.as_deref() == Some(request.path());
        if lost {
            event["lost"] = true.into();
        }
        let mut world = self.world();
        if settings.change_certificate_after.as_deref() == Some(request.path()) {
            world.settings.change_certificate_after = None;
            world.settings.another_certificate = true;
        }
        // Before the reply, so that a test finds the report when its phone is done.
        (world.emit)(event);
        reply.filter(|_| !lost)
    }
}

/// The refusal of a request that could not be read, or `None` when nobody waits
/// for one.
fn unreadable(error: &io::Error) -> Option<Reply> {
    let refusal = match error.kind() {
        io::ErrorKind::InvalidData => Refusal::bad_request(),
        io::ErrorKind::FileTooLarge => Refusal::new(413, "too_large", "This request is too large."),
        io::ErrorKind::Unsupported => Refusal::new(
            411,
            "length_required",
            "This request has to say how long its body is.",
        ),
        _ => return None,
    };
    Some(refusal.into())
}

/// Hands a request to the real player in a connection of its own.
fn passed_on(relay: &str, request: &[u8], secure: bool) -> io::Result<Message> {
    let address = relay
        .to_socket_addrs()?
        .next()
        .ok_or(io::ErrorKind::AddrNotAvailable)?;
    let stream = TcpStream::connect_timeout(&address, REQUEST_LIMIT)?;
    let mut socket = Timed::new(stream, REQUEST_LIMIT);
    if !secure {
        socket.write_all(request)?;
        return http::read_reply(&mut socket);
    }
    let (mut stream, _) =
        tls::connect(socket, None).map_err(|_| io::ErrorKind::ConnectionAborted)?;
    stream.write_all(request)?;
    stream.flush()?;
    http::read_reply(&mut stream)
}

impl Reply {
    fn bytes(&self) -> Vec<u8> {
        http::reply(self.status, self.kind, &self.body)
    }
}

impl World {
    fn id(&self) -> String {
        self.settings.id.clone().unwrap_or_else(|| self.id.clone())
    }

    fn name(&self) -> String {
        let name = &self.settings.name;
        name.clone().unwrap_or_else(|| self.name.clone())
    }

    fn identity(&self) -> Arc<Identity> {
        Arc::clone(if self.settings.another_certificate {
            &self.another
        } else {
            &self.own
        })
    }

    fn now(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    fn save(&self) {
        let Some(path) = &self.keep else { return };
        let kept = Kept {
            id: self.id.clone(),
            certificate: self.own.stored.clone(),
            phones: self.phones.clone(),
        };
        if let Err(error) = crate::save(path, &kept) {
            (self.emit)(json!({"event":"error","message":format!("not saved: {error}")}));
        }
    }

    fn control(&mut self, line: &str) -> Result<Value, String> {
        let command: Map<String, Value> =
            serde_json::from_str(line).map_err(|error| error.to_string())?;
        let mut command = command.into_iter();
        let (Some((name, value)), None) = (command.next(), command.next()) else {
            return Err("one command to a line".into());
        };
        let text = |field: &str| {
            let text = value[field].as_str();
            text.map(str::to_owned).ok_or(format!("{field} is missing"))
        };
        match name.as_str() {
            "set" => {
                self.settings
                    .change(value.as_object().ok_or("set needs an object")?)?;
            }
            "reset" => self.settings = Settings::default(),
            // A phone that paired with this player before version 2.
            "add_token" => {
                let key = crate::signed::key(&text("token")?);
                self.add(Paired::new(text("client_id")?, "Phone".into(), 1, key));
            }
            "forget_phones" => {
                self.phones.clear();
                self.save();
            }
            "close_prompt" => self.end_pairing(),
            _ => return Err(format!("no command {name}")),
        }
        Ok(json!({
            "event": "done", "command": name, "settings": self.settings,
            "connections": self.connections,
            "fingerprint": self.identity().fingerprint.to_string(),
        }))
    }

    fn state(&mut self) -> Value {
        if self.platform == "tvos" {
            self.playback.state_of_television()
        } else {
            self.playback.state()
        }
    }

    fn info(&self, paired: bool, seen: Option<Fingerprint>, host: IpAddr) -> Value {
        let mut capabilities = vec!["browse", "search", "play", "transport"];
        if self.platform == "tvos" {
            capabilities.extend(["tracks", "skip_intro", "episodes"]);
        } else {
            capabilities.extend(["volume", "fullscreen"]);
        }
        let mut info = json!({
            "protocol": 1, "id": self.id(), "name": self.name(), "platform": self.platform,
            "version": "0.0.0-check", "auth": ["code"], "fingerprint": null, "paired": paired,
            "session": {"id":self.session,"now":self.now()}, "capabilities": capabilities,
        });
        if let Some(seen) = seen {
            info["protocol"] = 2.into();
            info["auth"] = json!(["opaque"]);
            let fingerprint = self.settings.fingerprint.clone();
            info["fingerprint"] = fingerprint.unwrap_or_else(|| seen.to_string()).into();
        } else {
            match &self.settings.secure {
                Value::Null if self.settings.version >= 2 => info["secure"] = json!([2]),
                Value::Null | Value::Bool(false) => {}
                forged => info["secure"] = forged.clone(),
            }
        }
        if paired {
            info["addresses"] = json!([{"host":host.to_string(),"port":self.port,"kind":"lan"}]);
        }
        info
    }

    fn route(
        &mut self,
        request: &Message,
        seen: Option<Fingerprint>,
        host: IpAddr,
        sender: Sender,
    ) -> Result<Reply, Refusal> {
        if request.header("origin").is_some() {
            return Err(Refusal::new(
                403,
                "origin",
                "Web pages cannot control this player.",
            ));
        }
        if !request.header("host").is_some_and(host_allowed) {
            return Err(Refusal::new(
                403,
                "host",
                "Use the address of the player itself.",
            ));
        }
        let post = request.method() == "POST";
        let kind = request.header("content-type").unwrap_or_default();
        let kind = kind.split(';').next().unwrap_or_default().trim();
        if post && kind != "application/json" {
            return Err(Refusal::new(
                415,
                "content_type",
                "The player accepts only JSON.",
            ));
        }
        if let Some(refusal) = self.settings.refuse.get(request.path()) {
            let mut error = refusal.clone();
            let status = error.remove("status").and_then(|status| status.as_u64());
            let status = status.and_then(|status| status.try_into().ok());
            return Err(Refusal {
                status: status.unwrap_or(400),
                error,
            });
        }
        let phone = match sender {
            Sender::Phone(phone, _) => Some(phone),
            Sender::Unknown(_) => None,
            Sender::Stale => {
                let text = "This request is out of date. Try again.";
                return Err(Refusal::new(401, "stale", text));
            }
        };
        let unknown = || Refusal::new(404, "not_found", "This player does not know that request.");
        let ok = |value: Value| Ok(Reply::json(200, &value));
        let path = request.path();
        let get = matches!(
            path,
            "/v1/info" | "/v1/state" | "/v1/browse" | "/v1/search" | "/v1/artwork"
        );
        let secure = seen.is_some() && self.settings.version >= 2;
        let known =
            get || matches!(
                path,
                "/v1/pair" | "/v1/pair/confirm" | "/v1/pair/cancel" | "/v1/unpair"
            ) || matches!(path, "/v1/command" | "/v1/play")
                || secure
                    && matches!(
                        path,
                        "/v2/pair" | "/v2/pair/login" | "/v2/pair/finish" | "/v2/pair/cancel"
                    );
        // Before pairing a stranger learns only about the open paths.
        let open = path == "/v1/info" || path.starts_with("/v1/pair") || path.starts_with("/v2/");
        if known && (open || phone.is_some()) && post == get {
            let text = "The player did not understand this request.";
            return Err(Refusal::new(405, "method", text));
        }
        match (request.method(), path, seen) {
            ("GET", "/v1/info", _) => return ok(self.info(phone.is_some(), seen, host)),
            ("POST", "/v1/pair" | "/v1/pair/confirm" | "/v1/pair/cancel", _)
                if self.settings.version >= 2 =>
            {
                let text = "Update OK Player Remote on this phone, then pair again.";
                return Err(Refusal::new(403, "update_needed", text));
            }
            ("POST", "/v1/pair", _) => return self.pair_old(&request.json()?),
            ("POST", "/v1/pair/confirm", _) => {
                let token = self.confirm_old(&request.json()?)?;
                return ok(json!({"token":token,"player":self.info(true, seen, host)}));
            }
            ("POST", "/v2/pair", Some(seen)) => return self.pair(request, seen),
            ("POST", "/v2/pair/login", Some(_)) => return self.login(&request.json()?),
            ("POST", "/v2/pair/finish", Some(_)) => {
                self.finish(&request.json()?)?;
                return ok(json!({"player":self.info(true, seen, host)}));
            }
            ("POST", "/v2/pair/cancel", Some(_)) | ("POST", "/v1/pair/cancel", _) => {
                return self.cancel(&request.json()?);
            }
            (_, path, _) if path.starts_with("/v2/") => return Err(unknown()),
            _ => {}
        }
        let phone = phone
            .ok_or_else(|| Refusal::new(401, "unpaired", "Pair this phone with the player."))?;
        let opening = Duration::from_secs_f64(self.settings.opening);
        let youtube = match self.settings.youtube.as_str() {
            "none" => YouTube::None,
            "signed_out" => YouTube::SignedOut,
            _ => YouTube::SignedIn,
        };
        let query = |name: &str| request.query(name);
        let cursor = query("cursor");
        let cursor = cursor.as_deref();
        match (request.method(), path) {
            ("GET", "/v1/state") => ok(self.state()),
            ("POST", "/v1/command") => {
                self.playback.command(&request.json()?, opening)?;
                ok(self.state())
            }
            ("POST", "/v1/play") => {
                self.playback.play(&request.json()?, opening)?;
                Ok(Reply::json(202, &self.state()))
            }
            ("GET", "/v1/browse") => {
                ok(library::browse(query("node").as_deref(), cursor, youtube)?)
            }
            ("GET", "/v1/search") => {
                let text = query("q").ok_or_else(Refusal::bad_request)?;
                ok(library::search(
                    query("source").as_deref(),
                    &text,
                    cursor,
                    youtube,
                )?)
            }
            ("GET", "/v1/artwork") => Ok(Reply {
                status: 200,
                kind: "image/jpeg",
                body: library::picture(query("id").as_deref())?,
            }),
            ("POST", "/v1/unpair") => {
                self.phones.retain(|known| known.client_id != phone);
                self.save();
                ok(json!({}))
            }
            _ => Err(unknown()),
        }
    }
}

fn host_allowed(host: &str) -> bool {
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    name == "localhost" || name.ends_with(".local") || name.parse::<IpAddr>().is_ok()
}
