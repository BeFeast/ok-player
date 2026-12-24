//! The C ABI. The header `include/okp_pairing.h` is generated from this file; a
//! test compares the two.
//!
//! Every call returns an [`OkpPairingStatus`] and writes its results only on
//! `Ok`. Lengths are checked before anything is used up. A panic stays inside.
use std::ffi::c_char;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use crate::{
    CODE_LEN, Exchange, Fingerprint, KE1_LEN, KE2_LEN, KE3_LEN, PairingCode, PairingError,
    PhoneLogin, PlayerPairing, SignedRequest, SigningKey, code,
};

/// Six letters and the terminating nul.
pub const OKP_PAIRING_CODE_SIZE: usize = 7;
pub const OKP_PAIRING_KE1_SIZE: usize = 96;
pub const OKP_PAIRING_KE2_SIZE: usize = 320;
pub const OKP_PAIRING_KE3_SIZE: usize = 64;
pub const OKP_PAIRING_KEY_SIZE: usize = 32;
pub const OKP_PAIRING_FINGERPRINT_SIZE: usize = 32;
/// 43 characters of base64url and the terminating nul.
pub const OKP_PAIRING_MAC_SIZE: usize = 44;

const _: () = {
    assert!(OKP_PAIRING_CODE_SIZE == CODE_LEN + 1);
    assert!(OKP_PAIRING_KE1_SIZE == KE1_LEN);
    assert!(OKP_PAIRING_KE2_SIZE == KE2_LEN);
    assert!(OKP_PAIRING_KE3_SIZE == KE3_LEN);
    assert!(OKP_PAIRING_KEY_SIZE == SigningKey::LEN);
    assert!(OKP_PAIRING_FINGERPRINT_SIZE == Fingerprint::LEN);
};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OkpPairingStatus {
    Ok = 0,
    /// A null pointer, a wrong length, or text or a message that is malformed.
    BadInput = 1,
    /// Wrong code, or the other side saw another certificate, id, request or
    /// reply. Which one is not known.
    Mismatch = 2,
    /// The handle has no exchange this message could belong to.
    OutOfOrder = 3,
    /// For example, the system has no randomness to give.
    Internal = 4,
}

impl From<PairingError> for OkpPairingStatus {
    fn from(error: PairingError) -> Self {
        match error {
            PairingError::BadInput => Self::BadInput,
            PairingError::Mismatch => Self::Mismatch,
            PairingError::OutOfOrder => Self::OutOfOrder,
        }
    }
}

/// Borrowed for one call. `data` may be null when `length` is 0. Text is UTF-8
/// without a terminating nul.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OkpPairingBytes {
    pub data: *const u8,
    pub length: usize,
}

/// What both sides must have seen alike; a difference in any field ends the
/// pairing. The ids have 1 to 64 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OkpPairingExchange {
    pub client_id: OkpPairingBytes,
    pub player_id: OkpPairingBytes,
    /// 32 bytes, of the certificate seen on the connection. See
    /// `okp_pairing_fingerprint`.
    pub fingerprint: OkpPairingBytes,
    /// The body of the request that started the pairing, byte for byte.
    pub request: OkpPairingBytes,
    /// The body of the reply to it, byte for byte.
    pub response: OkpPairingBytes,
}

/// A request to sign. No text field may be empty or hold control characters.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OkpPairingRequest {
    pub player_id: OkpPairingBytes,
    /// 32 bytes, of the certificate on the connection that carries this
    /// request, not of a stored one.
    pub fingerprint: OkpPairingBytes,
    pub session: OkpPairingBytes,
    pub at: u64,
    pub nonce: OkpPairingBytes,
    pub method: OkpPairingBytes,
    /// As it is sent, with its query.
    pub target: OkpPairingBytes,
    pub body: OkpPairingBytes,
}

/// The phone's side for one typed code. Opaque: create with
/// `okp_pairing_phone_start`, release with `okp_pairing_phone_free`. One call at
/// a time.
pub struct OkpPairingPhone {
    login: Option<PhoneLogin>,
}

/// The player's side of one pairing. Opaque: create with
/// `okp_pairing_player_start`, release with `okp_pairing_player_free`. One call
/// at a time.
pub struct OkpPairingPlayer {
    pairing: PlayerPairing,
}

type Outcome = Result<(), PairingError>;

fn guarded(call: impl FnOnce() -> Outcome) -> OkpPairingStatus {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(Ok(())) => OkpPairingStatus::Ok,
        Ok(Err(error)) => error.into(),
        Err(_) => OkpPairingStatus::Internal,
    }
}

impl OkpPairingBytes {
    /// # Safety
    /// `data` must be null or point to `length` readable bytes for `'a`.
    unsafe fn get<'a>(self) -> Result<&'a [u8], PairingError> {
        if self.length == 0 {
            return Ok(&[]);
        }
        if self.data.is_null() || isize::try_from(self.length).is_err() {
            return Err(PairingError::BadInput);
        }
        Ok(unsafe { std::slice::from_raw_parts(self.data, self.length) })
    }

    /// # Safety
    /// As for [`Self::get`].
    unsafe fn text<'a>(self) -> Result<&'a str, PairingError> {
        std::str::from_utf8(unsafe { self.get() }?).map_err(|_| PairingError::BadInput)
    }

    /// # Safety
    /// As for [`Self::get`].
    unsafe fn exactly<'a, const N: usize>(self) -> Result<&'a [u8; N], PairingError> {
        unsafe { self.get() }?
            .try_into()
            .map_err(|_| PairingError::BadInput)
    }
}

impl OkpPairingExchange {
    /// # Safety
    /// Every field must be valid for `'a`.
    unsafe fn get<'a>(&self) -> Result<Exchange<'a>, PairingError> {
        Ok(Exchange {
            client_id: unsafe { self.client_id.text() }?,
            player_id: unsafe { self.player_id.text() }?,
            certificate: Fingerprint::from_bytes(unsafe { self.fingerprint.exactly() }?),
            request: unsafe { self.request.get() }?,
            response: unsafe { self.response.get() }?,
        })
    }
}

/// A caller's buffer that is known to be large enough.
struct Output(*mut u8);

impl Output {
    fn new<T>(buffer: *mut T, capacity: usize, needed: usize) -> Result<Self, PairingError> {
        const { assert!(size_of::<T>() == 1) };
        if buffer.is_null() || capacity < needed {
            return Err(PairingError::BadInput);
        }
        Ok(Self(buffer.cast()))
    }

    /// # Safety
    /// The buffer must be writable for what `new` was told, and `bytes` no longer.
    unsafe fn write(self, bytes: &[u8]) {
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), self.0, bytes.len()) };
    }

    /// # Safety
    /// As for [`Self::write`], with one byte more for the nul.
    unsafe fn write_text(self, text: &str) {
        let end = unsafe { self.0.add(text.len()) };
        unsafe { self.write(text.as_bytes()) };
        unsafe { end.write(0) };
    }
}

/// `F`: SHA-256 of a certificate in DER. In `info` it stands in lower case hex.
///
/// # Safety
/// `certificate` must be valid. `fingerprint`, when non-null, must be writable
/// for `capacity` bytes, at least `OKP_PAIRING_FINGERPRINT_SIZE`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_fingerprint(
    certificate: OkpPairingBytes,
    fingerprint: *mut u8,
    capacity: usize,
) -> OkpPairingStatus {
    guarded(|| {
        let output = Output::new(fingerprint, capacity, OKP_PAIRING_FINGERPRINT_SIZE)?;
        let certificate = unsafe { certificate.get() }?;
        if certificate.is_empty() {
            return Err(PairingError::BadInput);
        }
        unsafe { output.write(Fingerprint::of_certificate(certificate).as_bytes()) };
        Ok(())
    })
}

/// What the code field shows for what a person typed: the letters a code can
/// have, in upper case, at most six, nul-terminated. Everything else is dropped.
/// The code is complete at six letters.
///
/// # Safety
/// `typed` must be valid. `code`, when non-null, must be writable for `capacity`
/// bytes, at least `OKP_PAIRING_CODE_SIZE`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_code_normalize(
    typed: OkpPairingBytes,
    code: *mut c_char,
    capacity: usize,
) -> OkpPairingStatus {
    guarded(|| {
        let output = Output::new(code, capacity, OKP_PAIRING_CODE_SIZE)?;
        let normalized = code::normalize_bytes(unsafe { typed.get() }?);
        unsafe { output.write_text(&normalized) };
        Ok(())
    })
}

/// A new code for the player's screen, nul-terminated.
///
/// # Safety
/// `code`, when non-null, must be writable for `capacity` bytes, at least
/// `OKP_PAIRING_CODE_SIZE`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_code_generate(
    code: *mut c_char,
    capacity: usize,
) -> OkpPairingStatus {
    guarded(|| {
        let output = Output::new(code, capacity, OKP_PAIRING_CODE_SIZE)?;
        unsafe { output.write_text(PairingCode::generate().as_str()) };
        Ok(())
    })
}

/// Phone, step 2: KE1 for a typed code. The code is normalized first and must
/// then have six letters. Every code a person enters needs a new handle. On an
/// error `*phone` is null.
///
/// # Safety
/// `exchange` must be null or valid, `code` valid. `ke1`, when non-null, must be
/// writable for `ke1_capacity` bytes, at least `OKP_PAIRING_KE1_SIZE`. `phone`
/// must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_phone_start(
    exchange: *const OkpPairingExchange,
    code: OkpPairingBytes,
    ke1: *mut u8,
    ke1_capacity: usize,
    phone: *mut *mut OkpPairingPhone,
) -> OkpPairingStatus {
    guarded(|| {
        if phone.is_null() {
            return Err(PairingError::BadInput);
        }
        unsafe { phone.write(ptr::null_mut()) };
        let output = Output::new(ke1, ke1_capacity, OKP_PAIRING_KE1_SIZE)?;
        let exchange = unsafe { exchange.as_ref() }.ok_or(PairingError::BadInput)?;
        let exchange = unsafe { exchange.get() }?;
        let code =
            PairingCode::parse_bytes(unsafe { code.get() }?).ok_or(PairingError::BadInput)?;
        let (login, message) = PhoneLogin::start(&code, &exchange)?;
        unsafe { output.write(&message) };
        let handle = OkpPairingPhone { login: Some(login) };
        unsafe { phone.write(Box::into_raw(Box::new(handle))) };
        Ok(())
    })
}

/// Phone, step 3: check KE2. `Ok` means that the player knows the code and saw
/// the same exchange. Store `key` first, and only then send `ke3`. After any
/// other result send no KE3. A handle checks one KE2; a buffer that is too short
/// does not use it up.
///
/// # Safety
/// `phone` must be null or live, `ke2` valid. `ke3` and `key`, when non-null,
/// must be writable for their capacities, at least `OKP_PAIRING_KE3_SIZE` and
/// `OKP_PAIRING_KEY_SIZE`, and must not overlap. Wipe `key` after use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_phone_finish(
    phone: *mut OkpPairingPhone,
    ke2: OkpPairingBytes,
    ke3: *mut u8,
    ke3_capacity: usize,
    key: *mut u8,
    key_capacity: usize,
) -> OkpPairingStatus {
    guarded(|| {
        let phone = unsafe { phone.as_mut() }.ok_or(PairingError::BadInput)?;
        let ke3 = Output::new(ke3, ke3_capacity, OKP_PAIRING_KE3_SIZE)?;
        let key = Output::new(key, key_capacity, OKP_PAIRING_KEY_SIZE)?;
        let ke2 = unsafe { ke2.get() }?;
        let login = PhoneLogin::take_from(&mut phone.login).ok_or(PairingError::OutOfOrder)?;
        let finished = login.finish(ke2)?;
        unsafe { key.write(finished.key.as_bytes()) };
        unsafe { ke3.write(&finished.ke3) };
        Ok(())
    })
}

/// Wipe and release a phone's handle. Null is allowed.
///
/// # Safety
/// `phone` must be null or a pointer from `okp_pairing_phone_start` that has not
/// been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_phone_free(phone: *mut OkpPairingPhone) {
    if !phone.is_null() {
        guarded(|| {
            drop(unsafe { Box::from_raw(phone) });
            Ok(())
        });
    }
}

/// Player, step 1: `code` is the one on the screen and `pairing_id` (1 to 64
/// bytes) the one in the reply. On an error `*player` is null.
///
/// # Safety
/// `exchange` must be null or valid, `code` and `pairing_id` valid. `player`
/// must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_player_start(
    exchange: *const OkpPairingExchange,
    pairing_id: OkpPairingBytes,
    code: OkpPairingBytes,
    player: *mut *mut OkpPairingPlayer,
) -> OkpPairingStatus {
    guarded(|| {
        if player.is_null() {
            return Err(PairingError::BadInput);
        }
        unsafe { player.write(ptr::null_mut()) };
        let exchange = unsafe { exchange.as_ref() }.ok_or(PairingError::BadInput)?;
        let exchange = unsafe { exchange.get() }?;
        let pairing_id = unsafe { pairing_id.text() }?;
        let code =
            PairingCode::parse_bytes(unsafe { code.get() }?).ok_or(PairingError::BadInput)?;
        let pairing = PlayerPairing::start(&code, pairing_id, &exchange)?;
        unsafe { player.write(Box::into_raw(Box::new(OkpPairingPlayer { pairing }))) };
        Ok(())
    })
}

/// Player, step 2: KE2 for a KE1. Take the attempt away before this call. A KE3
/// for an earlier KE2 is no longer valid.
///
/// # Safety
/// `player` must be null or live, `ke1` valid. `ke2`, when non-null, must be
/// writable for `ke2_capacity` bytes, at least `OKP_PAIRING_KE2_SIZE`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_player_respond(
    player: *mut OkpPairingPlayer,
    ke1: OkpPairingBytes,
    ke2: *mut u8,
    ke2_capacity: usize,
) -> OkpPairingStatus {
    guarded(|| {
        let player = unsafe { player.as_mut() }.ok_or(PairingError::BadInput)?;
        let output = Output::new(ke2, ke2_capacity, OKP_PAIRING_KE2_SIZE)?;
        let message = player.pairing.respond(unsafe { ke1.get() }?)?;
        unsafe { output.write(&message) };
        Ok(())
    })
}

/// Player, step 3: check KE3. `Ok` means that the phone knows the code; only now
/// may it be stored. Any other result uses up the last KE2, except when a buffer
/// is too short.
///
/// # Safety
/// `player` must be null or live, `ke3` valid. `key`, when non-null, must be
/// writable for `key_capacity` bytes, at least `OKP_PAIRING_KEY_SIZE`. Wipe it
/// after use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_player_finish(
    player: *mut OkpPairingPlayer,
    ke3: OkpPairingBytes,
    key: *mut u8,
    key_capacity: usize,
) -> OkpPairingStatus {
    guarded(|| {
        let player = unsafe { player.as_mut() }.ok_or(PairingError::BadInput)?;
        let output = Output::new(key, key_capacity, OKP_PAIRING_KEY_SIZE)?;
        let signing_key = player.pairing.finish(unsafe { ke3.get() }?)?;
        unsafe { output.write(signing_key.as_bytes()) };
        Ok(())
    })
}

/// Wipe and release a player's handle. Null is allowed.
///
/// # Safety
/// `player` must be null or a pointer from `okp_pairing_player_start` that has
/// not been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_player_free(player: *mut OkpPairingPlayer) {
    if !player.is_null() {
        guarded(|| {
            drop(unsafe { Box::from_raw(player) });
            Ok(())
        });
    }
}

/// The `<mac>` of `Authorization: OKPlayer <client_id>.<session>.<at>.<nonce>.<mac>`,
/// nul-terminated. `key` is the 32 bytes a pairing ended with.
///
/// # Safety
/// `key` must be valid, `request` null or valid. `mac`, when non-null, must be
/// writable for `capacity` bytes, at least `OKP_PAIRING_MAC_SIZE`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_pairing_sign(
    key: OkpPairingBytes,
    request: *const OkpPairingRequest,
    mac: *mut c_char,
    capacity: usize,
) -> OkpPairingStatus {
    guarded(|| {
        let output = Output::new(mac, capacity, OKP_PAIRING_MAC_SIZE)?;
        let key = SigningKey::from_bytes(unsafe { key.exactly() }?);
        let request = unsafe { request.as_ref() }.ok_or(PairingError::BadInput)?;
        let signed = SignedRequest {
            player_id: unsafe { request.player_id.text() }?,
            certificate: Fingerprint::from_bytes(unsafe { request.fingerprint.exactly() }?),
            session: unsafe { request.session.text() }?,
            at: request.at,
            nonce: unsafe { request.nonce.text() }?,
            method: unsafe { request.method.text() }?,
            target: unsafe { request.target.text() }?,
            body: unsafe { request.body.get() }?,
        }
        .sign(&key)?;
        unsafe { output.write_text(&signed) };
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_an_error() {
        let status = guarded(|| panic!("no randomness"));
        assert_eq!(status, OkpPairingStatus::Internal);
    }
}
