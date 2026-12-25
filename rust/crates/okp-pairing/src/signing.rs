//! The key a pairing ends with, and what a phone signs with it.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::PairingError;

const KEY_INFO: &[u8] = b"okplayer-2 signing key";

/// `K`. The same on both sides, never on the network. Wiped when dropped.
pub struct SigningKey([u8; Self::LEN]);

impl SigningKey {
    pub const LEN: usize = 32;

    pub(crate) fn derive(session_key: &[u8]) -> Self {
        let mut key = Self([0; Self::LEN]);
        Hkdf::<Sha256>::new(None, session_key)
            .expand(KEY_INFO, &mut key.0)
            .expect("HKDF-SHA-256 gives 32 bytes");
        key
    }

    /// A key nobody has. The player checks the signature of a phone it does not
    /// know with one, so that this takes the same time as for a phone it knows.
    pub fn random() -> Self {
        let mut key = Self([0; Self::LEN]);
        OsRng.fill_bytes(&mut key.0);
        key
    }

    pub fn from_bytes(bytes: &[u8; Self::LEN]) -> Self {
        Self(*bytes)
    }

    /// For the store of paired devices only.
    pub fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }
}

impl Drop for SigningKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl ZeroizeOnDrop for SigningKey {}

impl std::fmt::Debug for SigningKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SigningKey(..)")
    }
}

/// `F`: SHA-256 of the player's certificate in DER. Not a secret. It displays as
/// lower case hex, the form it has in `info`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fingerprint([u8; Self::LEN]);

impl Fingerprint {
    pub const LEN: usize = 32;

    pub fn of_certificate(der: &[u8]) -> Self {
        Self(Sha256::digest(der).into())
    }

    pub fn from_bytes(bytes: &[u8; Self::LEN]) -> Self {
        Self(*bytes)
    }

    pub fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }
}

impl std::fmt::Display for Fingerprint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0
            .iter()
            .try_for_each(|byte| write!(formatter, "{byte:02x}"))
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Fingerprint(Sha256::digest(bytes).into()).to_string()
}

/// A request as the phone signs it and as the player checks it.
#[derive(Clone, Copy)]
pub struct SignedRequest<'a> {
    pub player_id: &'a str,
    /// Of the certificate on the connection that carries this request.
    pub certificate: Fingerprint,
    pub session: &'a str,
    pub at: u64,
    pub nonce: &'a str,
    pub method: &'a str,
    /// As it is sent, with its query.
    pub target: &'a str,
    pub body: &'a [u8],
}

impl SignedRequest<'_> {
    /// The last part of the `Authorization` header: base64url without padding.
    pub fn sign(&self, key: &SigningKey) -> Result<String, PairingError> {
        let mac = self.mac(key)?.finalize().into_bytes();
        Ok(URL_SAFE_NO_PAD.encode(mac))
    }

    /// Takes the same time wherever a wrong signature differs.
    pub fn verify(&self, key: &SigningKey, mac: &str) -> bool {
        let Ok(expected) = self.mac(key) else {
            return false;
        };
        URL_SAFE_NO_PAD
            .decode(mac)
            .is_ok_and(|mac| expected.verify_slice(&mac).is_ok())
    }

    fn mac(&self, key: &SigningKey) -> Result<Hmac<Sha256>, PairingError> {
        let text = self.text()?;
        let mac = Hmac::<Sha256>::new_from_slice(&key.0).expect("HMAC takes a key of any length");
        Ok(mac.chain_update(text))
    }

    /// One field to a line. A field that could hold a line break could pass for
    /// two, so none may.
    pub(crate) fn text(&self) -> Result<String, PairingError> {
        let fields = [
            self.player_id,
            self.session,
            self.nonce,
            self.method,
            self.target,
        ];
        if fields
            .iter()
            .any(|field| field.is_empty() || field.contains(char::is_control))
        {
            return Err(PairingError::BadInput);
        }
        Ok(format!(
            "okplayer-2\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.player_id,
            self.certificate,
            self.session,
            self.at,
            self.nonce,
            self.method,
            self.target,
            sha256_hex(self.body),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn vectors() -> Value {
        serde_json::from_str(include_str!("../tests/vectors.json")).unwrap()
    }

    fn bytes<const N: usize>(value: &Value) -> [u8; N] {
        let text = value.as_str().unwrap();
        assert_eq!(text.len(), N * 2);
        std::array::from_fn(|at| u8::from_str_radix(&text[at * 2..at * 2 + 2], 16).unwrap())
    }

    #[test]
    fn the_key_comes_from_the_session_key_as_in_the_shared_vectors() {
        let vectors = vectors();
        let cases = vectors["signing_keys"].as_array().unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let key = SigningKey::derive(&bytes::<64>(&case["session_key"]));
            assert_eq!(key.as_bytes(), &bytes::<32>(&case["key"]));
        }
    }

    #[test]
    fn requests_are_signed_as_in_the_shared_vectors() {
        let vectors = vectors();
        let cases = vectors["requests"].as_array().unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let text = |name: &str| case[name].as_str().unwrap();
            let certificate = Fingerprint::of_certificate(text("certificate_utf8").as_bytes());
            assert_eq!(certificate.to_string(), text("fingerprint"));
            let request = SignedRequest {
                player_id: text("player_id"),
                certificate,
                session: text("session"),
                at: case["at"].as_u64().unwrap(),
                nonce: text("nonce"),
                method: text("method"),
                target: text("target"),
                body: text("body_utf8").as_bytes(),
            };
            let key = SigningKey::from_bytes(&bytes(&case["key"]));
            assert_eq!(request.text().unwrap(), text("text"));
            assert_eq!(request.sign(&key).unwrap(), text("mac"));
            assert!(request.verify(&key, text("mac")));
        }
    }

    #[test]
    fn a_dropped_key_leaves_nothing_in_its_memory() {
        let mut slot = std::mem::MaybeUninit::<SigningKey>::uninit();
        slot.write(SigningKey([0x5a; SigningKey::LEN]));
        let memory = slot.as_ptr().cast::<[u8; SigningKey::LEN]>();
        assert_eq!(unsafe { memory.read_volatile() }, [0x5a; SigningKey::LEN]);
        unsafe { slot.assume_init_drop() };
        assert_eq!(unsafe { memory.read_volatile() }, [0; SigningKey::LEN]);
    }
}
