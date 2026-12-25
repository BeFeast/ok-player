//! A phone that keeps the rules of version 2, and can be told to break one at a
//! time. Rust tests call [`Phone`]; [`Driver`] does the same for one JSON object
//! to a line.
mod driver;

pub use driver::Driver;

use crate::http::{self, Message, Timed};
use crate::tls::{self, Client, ConnectError};
use crate::{save, signed};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use okp_pairing::{
    Exchange, Fingerprint, PairingCode, PhoneFinish, PhoneLogin, SignedRequest, SigningKey,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const LIMIT: Duration = Duration::from_secs(20);
/// The phone gives up after so many codes, whatever the player says.
const MAX_CODES: u32 = 5;
/// After this long an unanswered KE3 cannot succeed any more.
const PAIRING_LIFETIME: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Tls,
    Plain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Signature {
    None,
    Version1,
    Version2,
    /// The bare secret, which no player may take.
    Bearer,
}

/// What a player sent back.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub status: u16,
    /// Null when it is not JSON.
    pub json: Value,
    pub body: Vec<u8>,
}

impl Answer {
    /// `code` of an error, or nothing.
    pub fn code(&self) -> &str {
        self.json["error"]["code"].as_str().unwrap_or_default()
    }
}

#[derive(Debug)]
pub enum Failure {
    /// Nobody listens there.
    Unreachable(io::Error),
    /// Another certificate than the one this phone knows. Nothing was sent.
    Certificate(Fingerprint),
    Handshake(io::Error),
    /// The request was sent, but no whole reply came.
    NoReply(io::Error),
    /// A reply that is not one of this protocol.
    BadReply,
    /// Another `id` than the player this phone paired with.
    WrongPlayer,
    /// KE2 does not fit: a wrong code, or not the player with the code. No KE3 was
    /// sent. `last` when the phone gives up.
    WrongCode {
        last: bool,
    },
    /// A refusal of the player during a pairing.
    Refused(Answer),
    /// The step needs an earlier one.
    OutOfOrder(&'static str),
    /// The record could not be kept, so the pairing was cancelled.
    NotSaved(io::Error),
}

impl Failure {
    /// Its name in the output of the driver.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Unreachable(_) => "unreachable",
            Self::Certificate(_) => "certificate",
            Self::Handshake(_) => "handshake",
            Self::NoReply(_) => "no_reply",
            Self::BadReply => "bad_reply",
            Self::WrongPlayer => "wrong_player",
            Self::WrongCode { .. } => "wrong_code",
            Self::Refused(_) => "refused",
            Self::OutOfOrder(_) => "out_of_order",
            Self::NotSaved(_) => "not_saved",
        }
    }
}

/// What a pairing of version 2 leaves on the phone.
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    player_id: String,
    key: String,
    fingerprint: String,
    /// Seconds since 1970, when KE3 was sent.
    at: u64,
}

impl Record {
    fn key(&self) -> SigningKey {
        SigningKey::from_bytes(&bytes(
            &URL_SAFE_NO_PAD.decode(&self.key).unwrap_or_default(),
        ))
    }

    fn fingerprint(&self) -> Fingerprint {
        Fingerprint::from_bytes(&bytes(&unhex(&self.fingerprint).unwrap_or_default()))
    }
}

fn bytes(from: &[u8]) -> [u8; 32] {
    from.try_into().unwrap_or([0; 32])
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<_>> = text.chars().map(|digit| digit.to_digit(16)).collect();
    let digits = digits.filter(|digits| digits.len() % 2 == 0)?;
    Some(
        digits
            .chunks(2)
            .map(|pair| (pair[0] * 16 + pair[1]) as u8)
            .collect(),
    )
}

/// The 64 digits of a fingerprint.
pub fn parse_fingerprint(text: &str) -> Option<Fingerprint> {
    let bytes = <[u8; 32]>::try_from(unhex(text)?).ok()?;
    Some(Fingerprint::from_bytes(&bytes))
}

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    client_id: String,
    record: Option<Record>,
    /// KE3 went out, and the player has not confirmed it yet.
    pending: Option<Record>,
    /// Of version 1.
    token: Option<String>,
}

/// A pairing between step 1 and its end.
struct Offer {
    id: String,
    player_id: String,
    fingerprint: Fingerprint,
    request: Vec<u8>,
    response: Vec<u8>,
    codes: u32,
    proved: Option<PhoneFinish>,
}

/// The player's session, for signatures.
struct Session {
    player_id: String,
    id: String,
    now: u64,
    at: Instant,
}

/// A request. What is `None` is chosen by the rules.
#[derive(Default)]
pub struct Ask<'a> {
    pub target: &'a str,
    /// A POST when there is one.
    pub body: Option<&'a Value>,
    pub channel: Option<Channel>,
    pub signature: Option<Signature>,
    /// Signs with this fingerprint, not with the one of the connection.
    pub fingerprint: Option<Fingerprint>,
    /// Signs as another phone.
    pub client_id: Option<&'a str>,
    /// Signs with a key nobody has.
    pub wrong_key: bool,
    /// Seconds to add to the player's time.
    pub ahead: i64,
    /// Sends the last `Authorization` once more.
    pub repeat: bool,
}

impl<'a> Ask<'a> {
    pub fn get(target: &'a str) -> Self {
        Self {
            target,
            ..Self::default()
        }
    }

    pub fn post(target: &'a str, body: &'a Value) -> Self {
        Self {
            body: Some(body),
            ..Self::get(target)
        }
    }
}

enum Stream {
    Tls(Box<Client>),
    Plain(Timed),
}

pub struct Phone {
    address: SocketAddr,
    kept: Kept,
    file: Option<PathBuf>,
    /// Takes any certificate, like a phone whose check does not work.
    pub trust_any: bool,
    /// Goes on after five codes.
    pub insist: bool,
    offer: Option<Offer>,
    session: Option<Session>,
    last_authorization: String,
    held: Vec<Stream>,
}

impl Phone {
    pub fn new(address: SocketAddr) -> Self {
        let kept = Kept {
            client_id: Uuid::new_v4().to_string(),
            record: None,
            pending: None,
            token: None,
        };
        Self {
            address,
            kept,
            file: None,
            trust_any: false,
            insist: false,
            offer: None,
            session: None,
            last_authorization: String::new(),
            held: Vec::new(),
        }
    }

    /// A phone that remembers its pairing in `file`.
    pub fn open(address: SocketAddr, file: PathBuf) -> io::Result<Self> {
        let mut phone = Self::new(address);
        match std::fs::read(&file) {
            Ok(bytes) => phone.kept = serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => save(&file, &phone.kept)?,
            Err(error) => return Err(error),
        }
        phone.file = Some(file);
        Ok(phone)
    }

    pub fn client_id(&self) -> &str {
        &self.kept.client_id
    }

    pub fn set_client_id(&mut self, id: &str) {
        self.kept.client_id = id.to_owned();
    }

    /// 2 or 1, or `None` for a phone that is not paired.
    pub fn version(&self) -> Option<u8> {
        match (&self.kept.record, &self.kept.token) {
            (Some(_), _) => Some(2),
            (None, Some(_)) => Some(1),
            (None, None) => None,
        }
    }

    pub fn is_pending(&self) -> bool {
        self.kept.pending.is_some()
    }

    /// Of the player it paired with.
    pub fn fingerprint(&self) -> Option<Fingerprint> {
        self.kept.record.as_ref().map(Record::fingerprint)
    }

    /// Goes on at another address.
    pub fn move_to(&mut self, address: SocketAddr) {
        self.address = address;
        self.session = None;
    }

    /// A pairing of version 1 that was made earlier.
    pub fn use_token(&mut self, token: &str) -> io::Result<()> {
        self.kept.token = Some(token.to_owned());
        self.keep()
    }

    pub fn forget(&mut self) -> io::Result<()> {
        (self.kept.record, self.kept.pending, self.kept.token) = (None, None, None);
        self.keep()
    }

    fn keep(&self) -> io::Result<()> {
        self.file
            .as_ref()
            .map_or(Ok(()), |file| save(file, &self.kept))
    }

    // ---- connections

    fn dial(&self) -> Result<Timed, Failure> {
        let stream =
            TcpStream::connect_timeout(&self.address, LIMIT).map_err(Failure::Unreachable)?;
        // Or the request waits until the player has confirmed the end of the handshake.
        let _ = stream.set_nodelay(true);
        Ok(Timed::new(stream, LIMIT))
    }

    fn secure(&self, expected: Option<Fingerprint>) -> Result<(Client, Fingerprint), Failure> {
        let expected = expected.filter(|_| !self.trust_any);
        tls::connect(self.dial()?, expected).map_err(|error| match error {
            ConnectError::Certificate(seen) => Failure::Certificate(seen),
            ConnectError::Handshake(error) => Failure::Handshake(error),
        })
    }

    /// One request without a signature over TLS, and the certificate it met.
    fn send(
        &self,
        target: &str,
        body: Option<&[u8]>,
        expected: Option<Fingerprint>,
    ) -> Result<(Answer, Fingerprint), Failure> {
        let (mut stream, seen) = self.secure(expected)?;
        let answer = exchange(&mut stream, target, body, None)?;
        Ok((answer, seen))
    }

    // ---- pairing

    /// Step 1. The player shows a code.
    pub fn pair(&mut self, name: &str) -> Result<Answer, Failure> {
        self.offer = None;
        let request = json!({"client_id":self.kept.client_id,"client_name":name}).to_string();
        let request = request.into_bytes();
        // Whatever certificate this shows: the code will prove it.
        let (answer, fingerprint) = self.send("/v2/pair", Some(&request), None)?;
        if answer.status != 202 {
            return Err(Failure::Refused(answer));
        }
        let text = |value: &Value| value.as_str().map(str::to_owned).ok_or(Failure::BadReply);
        let offer = Offer {
            id: text(&answer.json["pairing_id"])?,
            player_id: text(&answer.json["player"]["id"])?,
            fingerprint,
            request,
            response: answer.body.clone(),
            codes: 0,
            proved: None,
        };
        let known = self.kept.record.as_ref();
        let wrong = known.is_some_and(|record| record.player_id != offer.player_id);
        self.offer = Some(offer);
        if wrong {
            let _ = self.cancel();
            return Err(Failure::WrongPlayer);
        }
        Ok(answer)
    }

    /// The certificate that a pairing in progress is bound to.
    pub fn pairing_fingerprint(&self) -> Option<Fingerprint> {
        self.offer.as_ref().map(|offer| offer.fingerprint)
    }

    /// Step 2 with one typed code. After it the player has proved itself, and only
    /// [`Self::finish`] is left. Returns the player's reply.
    pub fn login(&mut self, typed: &str) -> Result<Answer, Failure> {
        let code = PairingCode::parse(typed).ok_or(Failure::OutOfOrder("not a whole code"))?;
        let mut offer = self
            .offer
            .take()
            .ok_or(Failure::OutOfOrder("no pairing has begun"))?;
        offer.codes += 1;
        offer.proved = None;
        let client_id = self.kept.client_id.clone();
        let exchange = Exchange {
            client_id: &client_id,
            player_id: &offer.player_id,
            certificate: offer.fingerprint,
            request: &offer.request,
            response: &offer.response,
        };
        let (login, ke1) = PhoneLogin::start(&code, &exchange).map_err(|_| Failure::BadReply)?;
        let body = json!({"pairing_id":offer.id,"ke1":URL_SAFE_NO_PAD.encode(ke1)}).to_string();
        let sent = self.send(
            "/v2/pair/login",
            Some(body.as_bytes()),
            Some(offer.fingerprint),
        );
        let last = offer.codes >= MAX_CODES && !self.insist;
        let answer = match sent {
            Ok((answer, _)) => answer,
            // Another certificate in the middle of a pairing ends it.
            Err(error) => {
                if !matches!(error, Failure::Certificate(_)) {
                    self.offer = Some(offer);
                }
                return Err(error);
            }
        };
        if answer.status != 200 {
            self.offer = Some(offer);
            return Err(Failure::Refused(answer));
        }
        let ke2 = answer.json["ke2"].as_str().unwrap_or_default();
        let proved = login.finish(&URL_SAFE_NO_PAD.decode(ke2).unwrap_or_default());
        let fits = proved.is_ok();
        offer.proved = proved.ok();
        self.offer = Some(offer);
        if fits {
            return Ok(answer);
        }
        if last {
            let _ = self.cancel();
        }
        Err(Failure::WrongCode { last })
    }

    /// The KE3 that [`Self::finish`] would send, for a test that sends it twice or
    /// to the wrong pairing.
    pub fn ke3(&self) -> Option<String> {
        let proved = self.offer.as_ref()?.proved.as_ref()?;
        Some(URL_SAFE_NO_PAD.encode(proved.ke3))
    }

    /// Step 3. The key is kept before KE3 goes out.
    pub fn finish(&mut self) -> Result<Answer, Failure> {
        let offer = self.offer.take();
        let missing = Failure::OutOfOrder("the player has not proved itself");
        let Some((offer, proved)) = offer.and_then(|mut offer| {
            let proved = offer.proved.take()?;
            Some((offer, proved))
        }) else {
            return Err(missing);
        };
        self.kept.pending = Some(Record {
            player_id: offer.player_id.clone(),
            key: URL_SAFE_NO_PAD.encode(proved.key.as_bytes()),
            fingerprint: offer.fingerprint.to_string(),
            at: now(),
        });
        if let Err(error) = self.keep() {
            self.kept.pending = None;
            self.offer = Some(offer);
            let _ = self.cancel();
            return Err(Failure::NotSaved(error));
        }
        let ke3 = URL_SAFE_NO_PAD.encode(proved.ke3);
        let answer = match self.send_ke3(&offer.id, &ke3, Some(offer.fingerprint)) {
            Err(Failure::Certificate(seen)) => {
                // It never left the phone.
                self.kept.pending = None;
                self.keep().map_err(Failure::NotSaved)?;
                return Err(Failure::Certificate(seen));
            }
            done => done?,
        };
        if answer.status != 200 {
            self.kept.pending = None;
            self.keep().map_err(Failure::NotSaved)?;
            self.offer = Some(offer);
            return Err(Failure::Refused(answer));
        }
        self.confirmed()?;
        Ok(answer)
    }

    /// Any KE3 to any pairing. Changes nothing on the phone.
    pub fn send_ke3(
        &self,
        pairing_id: &str,
        ke3: &str,
        expected: Option<Fingerprint>,
    ) -> Result<Answer, Failure> {
        let body = json!({"pairing_id":pairing_id,"ke3":ke3}).to_string();
        let (answer, _) = self.send("/v2/pair/finish", Some(body.as_bytes()), expected)?;
        Ok(answer)
    }

    /// The new record replaces the older one, or the token.
    fn confirmed(&mut self) -> Result<(), Failure> {
        self.kept.record = self.kept.pending.take();
        self.kept.token = None;
        self.session = None;
        self.keep().map_err(Failure::NotSaved)
    }

    /// Pairs from start to end. `code` reads the player's screen.
    pub fn pair_with(
        &mut self,
        name: &str,
        code: impl FnOnce(&Answer) -> String,
    ) -> Result<Answer, Failure> {
        let asked = self.pair(name)?;
        self.login(&code(&asked))?;
        self.finish()
    }

    pub fn cancel(&mut self) -> Result<Answer, Failure> {
        let offer = self
            .offer
            .take()
            .ok_or(Failure::OutOfOrder("no pairing has begun"))?;
        let body = json!({"pairing_id":offer.id}).to_string();
        let (answer, _) = self.send(
            "/v2/pair/cancel",
            Some(body.as_bytes()),
            Some(offer.fingerprint),
        )?;
        Ok(answer)
    }

    /// Asks the player about a KE3 whose reply was lost. True when that pairing
    /// holds. Otherwise the older record stays, and the new one goes once it cannot
    /// hold any more.
    pub fn settle(&mut self) -> Result<bool, Failure> {
        let pending = self.kept.pending.clone();
        let pending = pending.ok_or(Failure::OutOfOrder("nothing is pending"))?;
        let older = self.kept.record.replace(pending.clone());
        self.session = None;
        let answer = self.ask(&Ask {
            channel: Some(Channel::Tls),
            signature: Some(Signature::Version2),
            ..Ask::get("/v1/info")
        });
        self.kept.record = older;
        self.session = None;
        let paired = answer?.json["paired"] == true;
        if paired {
            self.confirmed()?;
        } else if now().saturating_sub(pending.at) >= PAIRING_LIFETIME {
            self.kept.pending = None;
            self.keep().map_err(Failure::NotSaved)?;
        }
        Ok(paired)
    }

    // ---- requests

    /// By the rules: over TLS with the version 2 key, or in the clear with a token.
    /// A phone that is not paired asks over TLS without a signature.
    pub fn ask(&mut self, ask: &Ask<'_>) -> Result<Answer, Failure> {
        let plain = self.version() == Some(1);
        let channel = ask
            .channel
            .unwrap_or(if plain { Channel::Plain } else { Channel::Tls });
        let signature = ask.signature.unwrap_or(match self.version() {
            Some(2) => Signature::Version2,
            Some(_) => Signature::Version1,
            None => Signature::None,
        });
        let answer = self.ask_once(ask, channel, signature)?;
        // The player has started again since the phone last asked.
        if answer.code() != "stale" || ask.repeat || ask.ahead != 0 {
            return Ok(answer);
        }
        self.session = None;
        self.ask_once(ask, channel, signature)
    }

    pub fn get(&mut self, target: &str) -> Result<Answer, Failure> {
        self.ask(&Ask::get(target))
    }

    pub fn post(&mut self, target: &str, body: &Value) -> Result<Answer, Failure> {
        self.ask(&Ask::post(target, body))
    }

    fn ask_once(
        &mut self,
        ask: &Ask<'_>,
        channel: Channel,
        signature: Signature,
    ) -> Result<Answer, Failure> {
        let signs = matches!(signature, Signature::Version1 | Signature::Version2);
        if signs && !ask.repeat && self.session.is_none() {
            self.session = Some(self.ask_session(channel)?);
        }
        let expected = self.fingerprint();
        let body = ask.body.map(Value::to_string).map(String::into_bytes);
        let body = body.as_deref();
        match channel {
            Channel::Tls => {
                let (mut stream, seen) = self.secure(expected)?;
                let header = self.authorization(ask, signature, Some(seen), body)?;
                exchange(&mut stream, ask.target, body, header.as_deref())
            }
            Channel::Plain => {
                let mut stream = self.dial()?;
                let header = self.authorization(ask, signature, None, body)?;
                exchange(&mut stream, ask.target, body, header.as_deref())
            }
        }
    }

    fn ask_session(&self, channel: Channel) -> Result<Session, Failure> {
        let answer = match channel {
            Channel::Tls => self.send("/v1/info", None, self.fingerprint())?.0,
            Channel::Plain => exchange(&mut self.dial()?, "/v1/info", None, None)?,
        };
        if answer.status != 200 {
            return Err(Failure::Refused(answer));
        }
        let text = |value: &Value| value.as_str().map(str::to_owned).ok_or(Failure::BadReply);
        let session = Session {
            player_id: text(&answer.json["id"])?,
            id: text(&answer.json["session"]["id"])?,
            now: answer.json["session"]["now"]
                .as_u64()
                .ok_or(Failure::BadReply)?,
            at: Instant::now(),
        };
        let known = self.kept.record.as_ref();
        if known.is_some_and(|record| record.player_id != session.player_id) {
            return Err(Failure::WrongPlayer);
        }
        Ok(session)
    }

    /// The header, made after the handshake for the certificate of the connection.
    fn authorization(
        &mut self,
        ask: &Ask<'_>,
        signature: Signature,
        seen: Option<Fingerprint>,
        body: Option<&[u8]>,
    ) -> Result<Option<String>, Failure> {
        if ask.repeat {
            return Ok(Some(self.last_authorization.clone()));
        }
        let unpaired = || Failure::OutOfOrder("this phone is not paired");
        let secret = || {
            let record = self.kept.record.as_ref().map(|record| record.key.clone());
            record
                .or_else(|| self.kept.token.clone())
                .ok_or_else(unpaired)
        };
        if signature == Signature::None {
            return Ok(None);
        }
        if signature == Signature::Bearer {
            return Ok(Some(format!("Bearer {}", secret()?)));
        }
        let key = match (&self.kept.record, &self.kept.token) {
            _ if ask.wrong_key => SigningKey::random(),
            (Some(record), _) => record.key(),
            (None, Some(token)) => SigningKey::from_bytes(&signed::key(token)),
            (None, None) => return Err(unpaired()),
        };
        let session = self.session.as_ref().ok_or(Failure::BadReply)?;
        let at = (session.now + session.at.elapsed().as_secs()).saturating_add_signed(ask.ahead);
        let nonce = URL_SAFE_NO_PAD.encode(Uuid::new_v4().as_bytes());
        let method = if body.is_some() { "POST" } else { "GET" };
        let body = body.unwrap_or_default();
        let mac = if signature == Signature::Version1 {
            let id = &session.player_id;
            let text = signed::text(id, &session.id, at, &nonce, method, ask.target, body);
            signed::sign(key.as_bytes(), &text)
        } else {
            let certificate = ask.fingerprint.or(seen).or(self.fingerprint());
            SignedRequest {
                player_id: &session.player_id,
                certificate: certificate.unwrap_or(Fingerprint::from_bytes(&[0; 32])),
                session: &session.id,
                at,
                nonce: &nonce,
                method,
                target: ask.target,
                body,
            }
            .sign(&key)
            .map_err(|_| Failure::BadReply)?
        };
        let phone = ask.client_id.unwrap_or(&self.kept.client_id);
        let header = format!("OKPlayer {phone}.{}.{at}.{nonce}.{mac}", session.id);
        self.last_authorization.clone_from(&header);
        Ok(Some(header))
    }

    /// Opens connections and says nothing on them. With `handshake` a TLS one gets
    /// that far, without it only the first byte.
    pub fn hold(&mut self, count: usize, channel: Channel, handshake: bool) -> Result<(), Failure> {
        for _ in 0..count {
            let stream = match channel {
                Channel::Tls if handshake => Stream::Tls(Box::new(self.secure(None)?.0)),
                _ => {
                    let mut stream = self.dial()?;
                    if channel == Channel::Tls {
                        let first = stream.write_all(&[tls::HANDSHAKE]);
                        first.map_err(Failure::Handshake)?;
                    }
                    Stream::Plain(stream)
                }
            };
            self.held.push(stream);
        }
        Ok(())
    }

    /// Closes them. How many the player had not closed itself.
    pub fn release(&mut self) -> usize {
        let open = |stream: Stream| {
            let socket = match stream {
                Stream::Tls(stream) => stream.sock,
                Stream::Plain(socket) => socket,
            };
            let mut some = [0; 4096];
            let _ = socket.stream.set_nonblocking(true);
            loop {
                match io::Read::read(&mut &socket.stream, &mut some) {
                    Ok(0) => return false,
                    Ok(_) => {}
                    Err(error) => return error.kind() == io::ErrorKind::WouldBlock,
                }
            }
        };
        self.held
            .drain(..)
            .filter_map(|stream| open(stream).then_some(()))
            .count()
    }
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

fn exchange(
    stream: &mut (impl io::Read + Write),
    target: &str,
    body: Option<&[u8]>,
    authorization: Option<&str>,
) -> Result<Answer, Failure> {
    let method = if body.is_some() { "POST" } else { "GET" };
    let mut request = format!("{method} {target} HTTP/1.1\r\nHost: okplayer.local\r\n");
    if let Some(header) = authorization {
        request += &format!("Authorization: {header}\r\n");
    }
    if let Some(body) = body {
        let length = body.len();
        request += &format!("Content-Type: application/json\r\nContent-Length: {length}\r\n");
    }
    let mut request = (request + "\r\n").into_bytes();
    request.extend_from_slice(body.unwrap_or_default());
    // A player that refuses before it has read everything still gets to answer.
    let sent = stream.write_all(&request).and_then(|()| stream.flush());
    let reply: Message = match http::read_reply(stream) {
        Ok(reply) => reply,
        Err(error) => return Err(Failure::NoReply(sent.err().unwrap_or(error))),
    };
    Ok(Answer {
        status: reply.status().ok_or(Failure::BadReply)?,
        json: serde_json::from_slice(&reply.body).unwrap_or(Value::Null),
        body: reply.body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The data every side is tested with, made without `okp-pairing`.
    fn vectors() -> Value {
        serde_json::from_str(include_str!("../../okp-pairing/tests/vectors.json")).unwrap()
    }

    /// What the phone puts into its header is checked with a second HMAC over a
    /// text put together here, after both have passed the shared vectors.
    #[test]
    fn a_header_carries_the_signature_of_the_shared_vectors() {
        let vectors = vectors();
        let requests = vectors["requests"].as_array().unwrap();
        assert!(!requests.is_empty());
        for vector in requests {
            let text = |field: &str| vector[field].as_str().unwrap().to_owned();
            let key = bytes(&unhex(&text("key")).unwrap());
            assert_eq!(signed::sign(&key, &text("text")), text("mac"));

            let mut phone = Phone::new(([127, 0, 0, 1], 1).into());
            phone.kept.record = Some(Record {
                player_id: text("player_id"),
                key: URL_SAFE_NO_PAD.encode(key),
                fingerprint: text("fingerprint"),
                at: 0,
            });
            phone.session = Some(Session {
                player_id: text("player_id"),
                id: text("session"),
                now: vector["at"].as_u64().unwrap(),
                at: Instant::now(),
            });
            let (target, body) = (text("target"), text("body_utf8"));
            let body = (vector["method"] == "POST").then_some(body.as_bytes());
            let seen = parse_fingerprint(&text("fingerprint"));
            let header = phone
                .authorization(&Ask::get(&target), Signature::Version2, seen, body)
                .unwrap()
                .unwrap();
            let parts: Vec<_> = header.split(['.', ' ']).collect();
            let [_, client, session, at, nonce, mac] = parts[..] else {
                panic!("{header}");
            };
            assert_eq!((client, session), (phone.client_id(), &*text("session")));
            let mut lines: Vec<_> = vector["text"].as_str().unwrap().split('\n').collect();
            (lines[4], lines[5]) = (at, nonce);
            assert_eq!(signed::sign(&key, &lines.join("\n")), mac);
        }
    }

    #[test]
    fn a_code_is_read_as_the_shared_vectors_say() {
        for vector in vectors()["codes"].as_array().unwrap() {
            let (typed, code) = (vector["typed"].as_str(), vector["code"].as_str());
            let read = PairingCode::parse(typed.unwrap());
            let whole = code.filter(|code| code.len() == okp_pairing::CODE_LEN);
            assert_eq!(read.as_ref().map(PairingCode::as_str), whole);
        }
    }
}
