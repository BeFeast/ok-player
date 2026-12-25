//! Pairing of both versions, and which phone signed a request.
use super::{Paired, Refusal, Reply, World};
use crate::http::Message;
use crate::signed;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use okp_pairing::{Exchange, Fingerprint, PairingCode, PlayerPairing, SignedRequest, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAX_UNFINISHED: u32 = 3;
const LOCK: Duration = Duration::from_secs(60);
/// Seconds a signature may be off, either way.
const WINDOW: u64 = 30;

pub(super) struct Active {
    id: String,
    /// The id a phone was told instead.
    told: Option<String>,
    client_id: String,
    client_name: String,
    attempts: u32,
    expires: Instant,
    secret: Secret,
}

enum Secret {
    Digits(String),
    Opaque(Box<PlayerPairing>),
}

#[derive(Default)]
pub(super) struct Lock {
    unfinished: u32,
    locks: u32,
    until: Option<Instant>,
}

/// Who sent a request.
pub(super) enum Sender {
    /// Nobody the player knows. Says what the header looked like.
    Unknown(&'static str),
    Phone(String, &'static str),
    /// A known phone, but not its time, session or nonce.
    Stale,
}

impl World {
    pub(super) fn sender(&mut self, request: &Message, seen: Option<Fingerprint>) -> Sender {
        let Some(header) = request.header("authorization") else {
            return Sender::Unknown("none");
        };
        if header.to_ascii_lowercase().starts_with("bearer") {
            return Sender::Unknown("bearer");
        }
        let parts: Vec<_> = header
            .strip_prefix("OKPlayer ")
            .map(|rest| rest.split('.').collect())
            .unwrap_or_default();
        let [client, session, at, nonce, mac] = parts[..] else {
            return Sender::Unknown("malformed");
        };
        let (Ok(at), 16..=64) = (at.parse::<u64>(), nonce.len()) else {
            return Sender::Unknown("malformed");
        };
        let id = self.id();
        let signed = |phone: &Paired| match seen {
            Some(certificate) => SignedRequest {
                player_id: &id,
                certificate,
                session,
                at,
                nonce,
                method: request.method(),
                target: request.target(),
                body: &request.body,
            }
            .verify(&SigningKey::from_bytes(&phone.key()), mac),
            None => {
                let text = signed::text(
                    &id,
                    session,
                    at,
                    nonce,
                    request.method(),
                    request.target(),
                    &request.body,
                );
                signed::verify(&phone.key(), &text, mac)
            }
        };
        let protocol = if seen.is_some() { 2 } else { 1 };
        let known = self
            .phones
            .iter()
            .any(|phone| phone.client_id == client && phone.protocol == protocol && signed(phone));
        if !known {
            return Sender::Unknown("refused");
        }
        let now = self.now();
        self.seen.retain(|_, at| at.saturating_add(WINDOW) >= now);
        let used = format!("{client}.{nonce}");
        if session != self.session || at.abs_diff(now) > WINDOW || self.seen.contains_key(&used) {
            return Sender::Stale;
        }
        self.seen.insert(used, at);
        let version = if protocol == 2 {
            "version 2"
        } else {
            "version 1"
        };
        Sender::Phone(client.to_owned(), version)
    }

    pub(super) fn end_expired_pairing(&mut self) {
        if self
            .pairing
            .as_ref()
            .is_some_and(|active| Instant::now() >= active.expires)
        {
            self.end_pairing();
        }
    }

    /// Nobody finished it.
    pub(super) fn end_pairing(&mut self) {
        if self.pairing.take().is_none() {
            return;
        }
        (self.emit)(json!({"event":"screen","code":null}));
        self.lock.unfinished += 1;
        if self.lock.unfinished >= MAX_UNFINISHED {
            let length = (LOCK * (1 << self.lock.locks.min(6))).min(LOCK * 60);
            self.lock = Lock {
                unfinished: 0,
                locks: self.lock.locks + 1,
                until: Some(Instant::now() + length),
            };
        }
    }

    fn unlocked(&self) -> Result<(), Refusal> {
        let left = self.lock.until.map_or(Duration::ZERO, |until| {
            until.saturating_duration_since(Instant::now())
        });
        if left.is_zero() {
            return Ok(());
        }
        let mut refusal = Refusal::new(
            429,
            "pairing_locked",
            "Too many attempts to pair. Try again later.",
        );
        refusal.add("retry_after", left.as_secs() + 1);
        Err(refusal)
    }

    fn free(&mut self, client_id: &str) -> Result<(), Refusal> {
        self.end_expired_pairing();
        self.unlocked()?;
        match &self.pairing {
            Some(active) if active.client_id != client_id => Err(Refusal::new(
                409,
                "pairing_busy",
                "Another phone is pairing with this player. Try again in a minute.",
            )),
            // The same phone asks again. It counts as one more.
            Some(_) => {
                self.end_pairing();
                self.unlocked()
            }
            None => Ok(()),
        }
    }

    fn show(&mut self, mut active: Active, code: &str) {
        active
            .client_name
            .truncate(active.client_name.floor_char_boundary(64));
        (self.emit)(json!({
            "event": "screen", "code": code, "pairing_id": active.id,
            "client_id": active.client_id, "client_name": active.client_name,
        }));
        self.pairing = Some(active);
    }

    pub(super) fn pair(&mut self, request: &Message, seen: Fingerprint) -> Result<Reply, Refusal> {
        let body = request.json()?;
        let client_id = text(&body, "client_id")?;
        let client_id = Uuid::parse_str(client_id)
            .map_err(|_| Refusal::bad_request())?
            .to_string();
        self.free(&client_id)?;
        let code = self.settings.code.as_deref().and_then(PairingCode::parse);
        let code = code.unwrap_or_else(PairingCode::generate);
        let mut expected = code.clone();
        while !self.settings.knows_code && expected.as_str() == code.as_str() {
            expected = PairingCode::generate();
        }
        let id = Uuid::new_v4().to_string();
        let player_id = self.id();
        let reply = |id: &str, player: &str, name: &str| {
            let seconds = self.settings.pairing_seconds;
            json!({"pairing_id":id,"expires_in":seconds,"player":{"id":player,"name":name}})
                .to_string()
                .into_bytes()
        };
        let name = self.name();
        let honest = reply(&id, &player_id, &name);
        let lie = |field: &str| self.settings.pair_reply.get(field).cloned();
        let told = lie("pairing_id");
        let sent = reply(
            told.as_ref().unwrap_or(&id),
            &lie("player_id").unwrap_or_else(|| player_id.clone()),
            &lie("name").unwrap_or(name),
        );
        let exchange = Exchange {
            client_id: &client_id,
            player_id: &player_id,
            certificate: seen,
            request: &request.body,
            response: &honest,
        };
        let player =
            PlayerPairing::start(&expected, &id, &exchange).map_err(|_| Refusal::bad_request())?;
        let active = Active {
            id,
            told,
            client_id,
            client_name: body["client_name"].as_str().unwrap_or("Phone").to_owned(),
            attempts: self.settings.attempts,
            expires: Instant::now() + Duration::from_secs(self.settings.pairing_seconds),
            secret: Secret::Opaque(Box::new(player)),
        };
        self.show(active, code.as_str());
        Ok(Reply {
            status: 202,
            kind: "application/json",
            body: sent,
        })
    }

    fn active(&mut self, body: &Value) -> Result<&mut Active, Refusal> {
        self.end_expired_pairing();
        let id = body["pairing_id"].as_str();
        let id = id.ok_or_else(Refusal::bad_request)?;
        self.pairing
            .as_mut()
            .filter(|active| active.id == id || active.told.as_deref() == Some(id))
            .ok_or_else(expired)
    }

    fn left(&self, left: u32) -> u32 {
        self.settings.attempts_left.unwrap_or(left)
    }

    pub(super) fn login(&mut self, body: &Value) -> Result<Reply, Refusal> {
        let ke1 = message(body, "ke1");
        let active = self.active(body)?;
        let Some(left) = active.attempts.checked_sub(1) else {
            self.end_pairing();
            return Err(expired());
        };
        active.attempts = left;
        let Secret::Opaque(player) = &mut active.secret else {
            return Err(expired());
        };
        let ke2 = player.respond(&ke1);
        let told = self.left(left);
        match ke2 {
            Ok(ke2) => Ok(Reply::json(
                200,
                &json!({"ke2":URL_SAFE_NO_PAD.encode(ke2),"attempts_left":told}),
            )),
            Err(_) => {
                if left == 0 {
                    self.end_pairing();
                }
                let mut refusal = Refusal::bad_request();
                refusal.add("attempts_left", told);
                Err(refusal)
            }
        }
    }

    /// The client id of the new phone.
    pub(super) fn finish(&mut self, body: &Value) -> Result<String, Refusal> {
        let ke3 = message(body, "ke3");
        let active = self.active(body)?;
        let left = active.attempts;
        let Secret::Opaque(player) = &mut active.secret else {
            return Err(expired());
        };
        match player.finish(&ke3) {
            Ok(key) => Ok(self.paired(2, *key.as_bytes())),
            Err(error) => {
                if left == 0 {
                    self.end_pairing();
                }
                let mut refusal = if error == okp_pairing::PairingError::BadInput {
                    Refusal::bad_request()
                } else {
                    wrong_code()
                };
                refusal.add("attempts_left", self.left(left));
                Err(refusal)
            }
        }
    }

    pub(super) fn cancel(&mut self, body: &Value) -> Result<Reply, Refusal> {
        match self.active(body) {
            Ok(_) => self.end_pairing(),
            Err(refusal) if refusal.status == 400 => return Err(refusal),
            // Already gone, as the phone wants it.
            Err(_) => {}
        }
        Ok(Reply::json(200, &json!({})))
    }

    pub(super) fn pair_old(&mut self, body: &Value) -> Result<Reply, Refusal> {
        let client_id = text(body, "client_id")?.to_owned();
        self.free(&client_id)?;
        let code = self
            .settings
            .code
            .clone()
            .filter(|code| code.len() == 6 && code.bytes().all(|digit| digit.is_ascii_digit()));
        let random = u128::from_le_bytes(*Uuid::new_v4().as_bytes()) % 1_000_000;
        let code = code.unwrap_or_else(|| format!("{random:06}"));
        let id = Uuid::new_v4().to_string();
        let seconds = self.settings.pairing_seconds;
        let reply = Reply::json(202, &json!({"pairing_id":id,"expires_in":seconds}));
        let active = Active {
            id,
            told: None,
            client_id,
            client_name: body["client_name"].as_str().unwrap_or("Phone").to_owned(),
            attempts: self.settings.attempts,
            expires: Instant::now() + Duration::from_secs(seconds),
            secret: Secret::Digits(code.clone()),
        };
        self.show(active, &code);
        Ok(reply)
    }

    /// The token of the new phone.
    pub(super) fn confirm_old(&mut self, body: &Value) -> Result<String, Refusal> {
        let typed = body["code"].as_str().unwrap_or_default().to_owned();
        let active = self.active(body)?;
        if !matches!(&active.secret, Secret::Digits(code) if *code == typed) {
            active.attempts = active.attempts.saturating_sub(1);
            let left = active.attempts;
            if left == 0 {
                self.end_pairing();
            }
            let mut refusal = wrong_code();
            refusal.add("attempts_left", self.left(left));
            return Err(refusal);
        }
        let token = URL_SAFE_NO_PAD.encode(SigningKey::random().as_bytes());
        self.paired(1, signed::key(&token));
        Ok(token)
    }

    fn paired(&mut self, protocol: u8, key: [u8; 32]) -> String {
        let active = self.pairing.take().expect("a pairing has just ended well");
        self.lock = Lock::default();
        (self.emit)(json!({"event":"screen","code":null}));
        self.add(Paired::new(
            active.client_id.clone(),
            active.client_name,
            protocol,
            key,
        ));
        active.client_id
    }

    pub(super) fn add(&mut self, phone: Paired) {
        (self.emit)(json!({
            "event": "paired", "client_id": phone.client_id, "version": phone.protocol,
        }));
        self.phones
            .retain(|known| known.client_id != phone.client_id);
        self.phones.push(phone);
        self.save();
    }
}

pub(super) fn text<'a>(body: &'a Value, field: &str) -> Result<&'a str, Refusal> {
    let text = body[field].as_str().filter(|text| !text.is_empty());
    text.ok_or_else(Refusal::bad_request)
}

fn message(body: &Value, field: &str) -> Vec<u8> {
    let text = body[field].as_str().unwrap_or_default();
    URL_SAFE_NO_PAD.decode(text).unwrap_or_default()
}

fn expired() -> Refusal {
    Refusal::new(
        410,
        "pairing_expired",
        "This code is no longer valid. Start pairing again.",
    )
}

fn wrong_code() -> Refusal {
    Refusal::new(403, "wrong_code", "That is not the code on the player.")
}

impl Paired {
    pub(super) fn new(client_id: String, name: String, protocol: u8, key: [u8; 32]) -> Self {
        let key = URL_SAFE_NO_PAD.encode(key);
        Self {
            client_id,
            name,
            protocol,
            key,
        }
    }

    fn key(&self) -> [u8; 32] {
        let key = URL_SAFE_NO_PAD.decode(&self.key).ok();
        // A damaged file fits nobody.
        key.and_then(|key| key.try_into().ok())
            .unwrap_or_else(|| Sha256::digest(Uuid::new_v4()).into())
    }
}
