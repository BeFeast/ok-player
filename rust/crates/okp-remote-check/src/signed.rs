//! The signature of version 1. The one of version 2 is in `okp-pairing`.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

pub(crate) fn key(token: &str) -> [u8; 32] {
    Sha256::digest(token).into()
}

pub(crate) fn text(
    player: &str,
    session: &str,
    at: u64,
    nonce: &str,
    method: &str,
    target: &str,
    body: &[u8],
) -> String {
    let body: String = Sha256::digest(body)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("okplayer-1\n{player}\n{session}\n{at}\n{nonce}\n{method}\n{target}\n{body}")
}

fn mac(key: &[u8; 32], text: &str) -> Hmac<Sha256> {
    let mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.chain_update(text)
}

pub(crate) fn verify(key: &[u8; 32], text: &str, signature: &str) -> bool {
    let signature = URL_SAFE_NO_PAD.decode(signature);
    signature.is_ok_and(|signature| mac(key, text).verify_slice(&signature).is_ok())
}

pub(crate) fn sign(key: &[u8; 32], text: &str) -> String {
    URL_SAFE_NO_PAD.encode(mac(key, text).finalize().into_bytes())
}
