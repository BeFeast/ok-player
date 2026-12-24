//! Requests a phone signs with its token instead of sending it, so that neither
//! a listener nor a device that poses as the player reads the token from them.
//! What such a device can still do is in `docs/remote-protocol.md`.
//!
//! The key is the one a version 2 pairing ended with or, for a phone paired by
//! version 1, the SHA-256 of its token. The player keeps nothing else. The
//! signature names the player, this run of its server, the time on the server's
//! own clock and the whole request, and works once. In version 2 it also names
//! the certificate the phone saw, so that nobody in between can pass it on.
use super::http::{ApiError, Request};
use super::pairing::same_secret;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use okp_pairing::{Fingerprint, SignedRequest, SigningKey};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

const SCHEME: &str = "OKPlayer";
/// How far the time of a request may be from now, either way.
const WINDOW: u64 = 30;

pub(super) struct Signature<'a> {
    pub(super) phone: &'a str,
    session: &'a str,
    at: u64,
    nonce: &'a str,
    mac: &'a str,
}

impl<'a> Signature<'a> {
    /// `OKPlayer <phone>.<session>.<at>.<nonce>.<mac>`
    pub(super) fn parse(header: &'a str) -> Option<Self> {
        let (scheme, rest) = header.split_once(' ')?;
        let parts: Vec<_> = rest.trim().split('.').collect();
        let [phone, session, at, nonce, mac] = parts[..] else {
            return None;
        };
        let plain = |text: &str, longest: usize| {
            (1..=longest).contains(&text.len())
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        };
        (scheme.eq_ignore_ascii_case(SCHEME)
            && plain(phone, 64)
            && plain(session, 64)
            && (16..=64).contains(&nonce.len())
            && plain(nonce, 64)
            && plain(mac, 64))
        .then_some(Self {
            phone,
            session,
            at: at.parse().ok()?,
            nonce,
            mac,
        })
    }

    /// `certificate` is the player's own one. Only a request that came over TLS
    /// has to name it.
    pub(super) fn matches(
        &self,
        key: &[u8; 32],
        player: &str,
        certificate: Fingerprint,
        request: &Request,
    ) -> bool {
        if request.secure {
            self.version_2(player, certificate, request)
                .verify(&SigningKey::from_bytes(key), self.mac)
        } else {
            let expected = URL_SAFE_NO_PAD.encode(self.version_1(key, player, request));
            same_secret(expected.as_bytes(), self.mac.as_bytes())
        }
    }

    fn version_1(&self, key: &[u8; 32], player: &str, request: &Request) -> [u8; 32] {
        let text = format!(
            "okplayer-1\n{player}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.session,
            self.at,
            self.nonce,
            request.method,
            request.target,
            crate::sha256sums::sha256_hex(&request.body),
        );
        hmac(key, text.as_bytes())
    }

    fn version_2<'b>(
        &self,
        player: &'b str,
        certificate: Fingerprint,
        request: &'b Request,
    ) -> SignedRequest<'b>
    where
        'a: 'b,
    {
        SignedRequest {
            player_id: player,
            certificate,
            session: self.session,
            at: self.at,
            nonce: self.nonce,
            method: &request.method,
            target: &request.target,
            body: &request.body,
        }
    }
}

/// One run of the server and what was signed for it lately.
pub(super) struct Session {
    pub(super) id: String,
    seen: Mutex<HashMap<String, u64>>,
}

impl Session {
    pub(super) fn new() -> Self {
        Self {
            id: URL_SAFE_NO_PAD.encode(super::pairing::random_bytes::<16>()),
            seen: Mutex::default(),
        }
    }

    /// Takes a signature that matched. Only a paired phone gets here, so nobody
    /// else can fill the list.
    pub(super) fn accept(
        &self,
        signature: &Signature<'_>,
        clock: impl FnOnce() -> Duration,
    ) -> Result<(), ApiError> {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        // Read before the lock, it could be older than what another request has
        // cleared from the list, and let a repeat through.
        let now = clock().as_secs();
        seen.retain(|_, at| at.saturating_add(WINDOW) >= now);
        let key = format!("{}.{}", signature.phone, signature.nonce);
        if signature.session != self.id
            || signature.at.abs_diff(now) > WINDOW
            || seen.contains_key(&key)
        {
            return Err(ApiError::new(
                401,
                "stale",
                "This request is out of date. Try again.",
            ));
        }
        seen.insert(key, signature.at);
        Ok(())
    }
}

/// The `Authorization` header a version 1 phone sends, given the player's `info` reply.
/// Phones sign in their own code; this is for the tests of the shells.
#[doc(hidden)]
pub fn phone_authorization(
    info: &serde_json::Value,
    phone: &str,
    token: &str,
    method: &str,
    target: &str,
    body: &[u8],
) -> String {
    let session = info["session"]["id"].as_str().unwrap_or_default();
    let at = &info["session"]["now"];
    let nonce = URL_SAFE_NO_PAD.encode(super::pairing::random_bytes::<16>());
    let text = format!(
        "okplayer-1\n{}\n{session}\n{at}\n{nonce}\n{method}\n{target}\n{}",
        info["id"].as_str().unwrap_or_default(),
        crate::sha256sums::sha256_hex(body),
    );
    let mac = URL_SAFE_NO_PAD.encode(hmac(&Sha256::digest(token.as_bytes()), text.as_bytes()));
    format!("{SCHEME} {phone}.{session}.{at}.{nonce}.{mac}")
}

/// HMAC-SHA-256.
pub(super) fn hmac(key: &[u8], text: &[u8]) -> [u8; 32] {
    let mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.chain_update(text).finalize().into_bytes().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_matches_the_published_vectors() {
        let hex = |bytes: [u8; 32]| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        // RFC 4231, cases 2 and 6.
        assert_eq!(
            hex(hmac(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex(hmac(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn a_signature_works_once_in_its_own_session_and_time() {
        let session = Session::new();
        let header = |session: &str, at: u64, nonce: &str| {
            format!("OKPlayer one.{session}.{at}.{nonce}.mac")
        };
        let accept = |header: &str, now: u64| {
            let signature = Signature::parse(header).unwrap();
            let clock = || {
                assert!(session.seen.try_lock().is_err(), "read under the lock");
                Duration::from_secs(now)
            };
            session.accept(&signature, clock).is_ok()
        };
        let first = header(&session.id, 100, "nonce-nonce-0001");
        assert!(accept(&first, 100));
        for now in [100, 101, 130, 131, 200] {
            assert!(!accept(&first, now), "{now}");
        }
        assert!(accept(&header(&session.id, 100, "nonce-nonce-0002"), 130));
        assert!(!accept(&header(&session.id, 100, "nonce-nonce-0003"), 131));
        assert!(!accept(&header(&session.id, 131, "nonce-nonce-0004"), 100));
        assert!(!accept(&header("another", 100, "nonce-nonce-0005"), 100));
        for broken in [
            "OKPlayer one.s.1.short.mac",
            "OKPlayer one.s.1.nonce-nonce-0001",
            "OKPlayer one.s.-1.nonce-nonce-0001.mac",
            "OKPlayer one.s.1.nonce nonce 0001.mac",
            "Bearer one.s.1.nonce-nonce-0001.mac",
        ] {
            assert!(Signature::parse(broken).is_none(), "{broken}");
        }
    }
}
