//! Pairing of a phone with a player, version 2, and the signature on every
//! request after it. Both sides use this crate: the player's core, and the
//! phone app through the C ABI in `include/okp_pairing.h`.
//!
//! The six letters on the player's screen are the password of an OPAQUE
//! exchange (RFC 9807: ristretto255, SHA-512, 3DH). It also covers the
//! certificate each side sees on the TLS connection, both ids and the exact
//! bytes of the first request and reply, so a device in the middle, or one that
//! only poses as the player, cannot finish it and learns nothing about the code
//! beyond the one guess it made.
//!
//! No network, files, clock, threads or logs in here. What the caller must do:
//!
//! - **Player:** take an attempt away before [`PlayerPairing::respond`] is
//!   called, not after a failure. The reply already tells the phone whether its
//!   code was right. Without an attempt left, refuse a further login but keep
//!   the pairing for the `ke3` of the last reply: that code may be the right one.
//!   Drop it when that `ke3` fails too, or when the time runs out.
//! - **Phone:** store the key of [`PhoneFinish`] before `ke3` is sent, and give
//!   up after five codes whatever the player says.
//! - **Both:** pass the certificate seen on *this* connection, never a stored one.
//!
//! Without system randomness everything that needs it panics rather than go on
//! with weaker secrets. The C ABI turns that into an error.

mod code;
mod exchange;
mod ffi;
#[cfg(test)]
mod rfc9807;
mod signing;

pub use code::{CODE_ALPHABET, CODE_LEN, PairingCode, normalize_code};
pub use exchange::{
    Exchange, KE1_LEN, KE2_LEN, KE3_LEN, MAX_ID_LEN, PhoneFinish, PhoneLogin, PlayerPairing,
};
pub use ffi::*;
pub use signing::{Fingerprint, SignedRequest, SigningKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingError {
    /// A message or an argument with the wrong length, encoding or characters.
    BadInput,
    /// The other side does not know the code, or it saw another certificate, id,
    /// request or reply. Which one is not known.
    Mismatch,
    /// There is no exchange this message could belong to.
    OutOfOrder,
}

impl std::fmt::Display for PairingError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::BadInput => "the pairing message or argument is malformed",
            Self::Mismatch => "the two sides of the pairing do not agree",
            Self::OutOfOrder => "the pairing message came out of order",
        })
    }
}

impl std::error::Error for PairingError {}
