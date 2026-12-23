//! Six digits on the player's screen, one phone at a time.
use sha2::{Digest, Sha256};
use std::time::Duration;

pub(super) const LIFETIME: Duration = Duration::from_secs(60);
const ATTEMPTS: u32 = 5;
const MAX_UNCONFIRMED: u32 = 3;
/// Doubles with every lock in a row, or a patient device could guess for weeks.
const LOCKOUT: Duration = Duration::from_secs(60);
const MAX_LOCKOUT: Duration = Duration::from_secs(60 * 60);

pub(super) struct Active {
    pub(super) id: String,
    pub(super) client_id: String,
    pub(super) client_name: String,
    pub(super) code: String,
    attempts_left: u32,
    expires: Duration,
}

/// All times come from the caller's clock, measured from any fixed start.
#[derive(Default)]
pub(super) struct Pairing {
    active: Option<Active>,
    unconfirmed: u32,
    /// Locks since a phone last paired.
    locks: u32,
    locked_until: Option<Duration>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum StartError {
    Busy,
    Locked {
        /// Whole seconds until a phone may ask again.
        retry_after: u64,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ConfirmError {
    /// `gone` when this was the last attempt.
    WrongCode {
        attempts_left: u32,
    },
    Expired,
}

impl Pairing {
    /// Returns the id of a prompt this one replaces.
    pub(super) fn start(
        &mut self,
        client_id: &str,
        client_name: &str,
        now: Duration,
    ) -> Result<(&Active, Option<String>), StartError> {
        self.expire(now);
        self.unlocked(now)?;
        self.locked_until = None;
        let mut replaced = None;
        if let Some(active) = &self.active {
            if active.client_id != client_id {
                return Err(StartError::Busy);
            }
            // The same phone asks again: a new code, but it still counts, or
            // asking again would give any number of guesses.
            replaced = Some(active.id.clone());
            self.unconfirmed(now);
            self.unlocked(now)?;
        }
        let active = self.active.insert(Active {
            id: uuid::Uuid::new_v4().to_string(),
            client_id: client_id.to_owned(),
            client_name: client_name.to_owned(),
            code: random_code(),
            attempts_left: ATTEMPTS,
            expires: now + LIFETIME,
        });
        Ok((active, replaced))
    }

    pub(super) fn confirm(
        &mut self,
        id: &str,
        code: &str,
        now: Duration,
    ) -> Result<Active, ConfirmError> {
        self.expire(now);
        let active = self
            .active
            .as_mut()
            .filter(|active| active.id == id)
            .ok_or(ConfirmError::Expired)?;
        if same_secret(active.code.as_bytes(), code.trim().as_bytes()) {
            self.unconfirmed = 0;
            self.locks = 0;
            return self.active.take().ok_or(ConfirmError::Expired);
        }
        active.attempts_left -= 1;
        let attempts_left = active.attempts_left;
        if attempts_left == 0 {
            self.unconfirmed(now);
        }
        Err(ConfirmError::WrongCode { attempts_left })
    }

    /// The user closed the prompt on the player, or gave up on the phone.
    pub(super) fn cancel(&mut self, id: &str, now: Duration) -> bool {
        let matches = self.active.as_ref().is_some_and(|active| active.id == id);
        if matches {
            self.unconfirmed(now);
        }
        matches
    }

    pub(super) fn clear(&mut self) -> Option<String> {
        self.active.take().map(|active| active.id)
    }

    fn unlocked(&self, now: Duration) -> Result<(), StartError> {
        match self.locked_until {
            Some(until) if now < until => Err(StartError::Locked {
                retry_after: (until - now).as_millis().div_ceil(1000) as u64,
            }),
            _ => Ok(()),
        }
    }

    fn expire(&mut self, now: Duration) {
        if let Some(expires) = self.active.as_ref().map(|active| active.expires)
            && now >= expires
        {
            self.unconfirmed(expires);
        }
    }

    fn unconfirmed(&mut self, ended: Duration) {
        self.active = None;
        self.unconfirmed += 1;
        if self.unconfirmed >= MAX_UNCONFIRMED {
            self.unconfirmed = 0;
            let lockout = LOCKOUT.saturating_mul(1 << self.locks.min(6));
            self.locks += 1;
            self.locked_until = Some(ended + lockout.min(MAX_LOCKOUT));
        }
    }
}

/// Compares digests, so neither length nor position of a difference shows.
pub(super) fn same_secret(left: &[u8], right: &[u8]) -> bool {
    let left = Sha256::digest(left);
    let right = Sha256::digest(right);
    left.iter()
        .zip(right.iter())
        .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

pub(super) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // Without system randomness nothing here may continue with weaker secrets.
    getrandom::fill(&mut bytes).expect("the system random source is available");
    bytes
}

fn random_code() -> String {
    const CODES: u32 = 1_000_000;
    loop {
        let value = u32::from_le_bytes(random_bytes());
        // Drop the uneven tail, so that every code is equally likely.
        if value < u32::MAX - u32::MAX % CODES {
            return format!("{:06}", value % CODES);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn start(
        pairing: &mut Pairing,
        client: &str,
        now: u64,
    ) -> Result<(String, String), StartError> {
        pairing
            .start(client, "Phone", at(now))
            .map(|(active, _)| (active.id.clone(), active.code.clone()))
    }

    #[test]
    fn codes_have_six_digits_and_differ() {
        let codes: std::collections::HashSet<_> = (0..64).map(|_| random_code()).collect();
        assert!(codes.len() > 32);
        assert!(
            codes
                .iter()
                .all(|code| code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()))
        );
    }

    #[test]
    fn a_code_works_once_and_only_until_it_expires() {
        let mut pairing = Pairing::default();
        let (id, code) = start(&mut pairing, "a", 0).unwrap();
        assert_eq!(start(&mut pairing, "b", 59), Err(StartError::Busy));
        assert_eq!(pairing.confirm(&id, &code, at(59)).unwrap().client_id, "a");
        assert!(matches!(
            pairing.confirm(&id, &code, at(59)),
            Err(ConfirmError::Expired)
        ));
        let (id, code) = start(&mut pairing, "a", 100).unwrap();
        assert!(matches!(
            pairing.confirm(&id, &code, at(160)),
            Err(ConfirmError::Expired)
        ));
    }

    #[test]
    fn three_unconfirmed_pairings_lock_for_a_minute_after_the_last_one_ended() {
        let mut pairing = Pairing::default();
        // One expires, one is cancelled, one is replaced by the same phone.
        start(&mut pairing, "a", 0).unwrap();
        let (id, _) = start(&mut pairing, "b", 60).unwrap();
        assert!(pairing.cancel(&id, at(61)));
        start(&mut pairing, "a", 62).unwrap();
        assert_eq!(
            start(&mut pairing, "a", 70),
            Err(StartError::Locked { retry_after: 60 })
        );
        assert_eq!(
            start(&mut pairing, "b", 129),
            Err(StartError::Locked { retry_after: 1 })
        );
        start(&mut pairing, "b", 130).unwrap();
    }

    #[test]
    fn every_lock_in_a_row_is_longer_until_a_phone_pairs() {
        let mut pairing = Pairing::default();
        let mut now = 0;
        let mut lock = |pairing: &mut Pairing| {
            for _ in 0..3 {
                let (id, _) = start(pairing, "a", now).unwrap();
                assert!(pairing.cancel(&id, at(now)));
            }
            let Err(StartError::Locked { retry_after }) = start(pairing, "a", now) else {
                panic!("three unconfirmed pairings lock");
            };
            now += retry_after;
            (retry_after, now)
        };
        for expected in [60, 120, 240, 480, 960, 1920, 3600, 3600] {
            assert_eq!(lock(&mut pairing).0, expected);
        }
        let (_, open) = lock(&mut pairing);
        let (id, code) = start(&mut pairing, "a", open).unwrap();
        pairing.confirm(&id, &code, at(open)).unwrap();
        assert_eq!(lock(&mut pairing).0, 60);
    }

    #[test]
    fn a_confirmed_pairing_forgives_the_ones_before() {
        let mut pairing = Pairing::default();
        start(&mut pairing, "a", 0).unwrap();
        start(&mut pairing, "a", 60).unwrap();
        let (id, code) = start(&mut pairing, "a", 120).unwrap();
        pairing.confirm(&id, &code, at(121)).unwrap();
        start(&mut pairing, "a", 122).unwrap();
        start(&mut pairing, "a", 182).unwrap();
        assert!(start(&mut pairing, "a", 242).is_ok());
    }
}
