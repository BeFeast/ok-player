//! Six letters on the player's screen, one phone at a time. How often and how
//! long a phone may try is decided here, what it has to prove in `okp-pairing`.
use okp_pairing::{KE2_LEN, PairingError, PlayerPairing, SigningKey};
use sha2::{Digest, Sha256};
use std::time::Duration;

pub(super) const LIFETIME: Duration = Duration::from_secs(60);
const ATTEMPTS: u32 = 5;
const MAX_UNCONFIRMED: u32 = 3;
/// Doubles with every lock in a row, or a patient device could guess for weeks.
const LOCKOUT: Duration = Duration::from_secs(60);
const MAX_LOCKOUT: Duration = Duration::from_secs(60 * 60);

/// A pairing the player is ready to begin.
pub(super) struct Offer {
    pub(super) id: String,
    pub(super) client_id: String,
    pub(super) client_name: String,
    pub(super) player: PlayerPairing,
}

struct Active {
    offer: Offer,
    attempts_left: u32,
    expires: Duration,
}

/// The phone that proved that it knows the code.
pub(super) struct Paired {
    pub(super) client_id: String,
    pub(super) client_name: String,
    pub(super) key: SigningKey,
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
pub(super) enum StepError {
    /// Not a message of the protocol. The pairing is gone when no attempt is left.
    Malformed {
        attempts_left: u32,
    },
    /// The same for a message that does not fit the code or the last reply.
    WrongCode {
        attempts_left: u32,
    },
    Expired,
}

impl Pairing {
    /// Whether this phone may begin a pairing now.
    pub(super) fn free(&mut self, client_id: &str, now: Duration) -> Result<(), StartError> {
        self.expire(now);
        self.unlocked(now)?;
        match &self.active {
            Some(active) if active.offer.client_id != client_id => Err(StartError::Busy),
            _ => Ok(()),
        }
    }

    /// Also returns the id of a prompt that is over now, whether or not a new one
    /// follows it.
    pub(super) fn start(
        &mut self,
        offer: Offer,
        now: Duration,
    ) -> (Option<String>, Result<(), StartError>) {
        if let Err(error) = self.free(&offer.client_id, now) {
            return (None, Err(error));
        }
        self.locked_until = None;
        let mut over = None;
        if let Some(active) = &self.active {
            // The same phone asks again: a new code, but it still counts, or
            // asking again would give any number of guesses.
            over = Some(active.offer.id.clone());
            self.unconfirmed(now);
            if let Err(error) = self.unlocked(now) {
                return (over, Err(error));
            }
        }
        self.active = Some(Active {
            offer,
            attempts_left: ATTEMPTS,
            expires: now + LIFETIME,
        });
        (over, Ok(()))
    }

    /// KE2 for this KE1, and how many attempts are left.
    pub(super) fn login(
        &mut self,
        id: &str,
        ke1: &[u8],
        now: Duration,
    ) -> Result<([u8; KE2_LEN], u32), StepError> {
        let active = self.active(id, now)?;
        // Before the reply, which already tells the phone whether its code is
        // right: one that then says nothing has made its guess all the same.
        let Some(attempts_left) = active.attempts_left.checked_sub(1) else {
            self.unconfirmed(now);
            return Err(StepError::Expired);
        };
        active.attempts_left = attempts_left;
        let reply = active.offer.player.respond(ke1);
        if reply.is_err() && attempts_left == 0 {
            self.unconfirmed(now);
        }
        reply
            .map(|ke2| (ke2, attempts_left))
            .map_err(|_| StepError::Malformed { attempts_left })
    }

    /// Takes the KE3 that answers the last KE2.
    pub(super) fn finish(
        &mut self,
        id: &str,
        ke3: &[u8],
        now: Duration,
    ) -> Result<Paired, StepError> {
        let active = self.active(id, now)?;
        let attempts_left = active.attempts_left;
        match active.offer.player.finish(ke3) {
            Ok(key) => {
                self.unconfirmed = 0;
                self.locks = 0;
                let offer = self.active.take().ok_or(StepError::Expired)?.offer;
                Ok(Paired {
                    client_id: offer.client_id,
                    client_name: offer.client_name,
                    key,
                })
            }
            Err(error) => {
                // The last KE2 is spent, and there will be no other.
                if attempts_left == 0 {
                    self.unconfirmed(now);
                }
                Err(match error {
                    PairingError::BadInput => StepError::Malformed { attempts_left },
                    _ => StepError::WrongCode { attempts_left },
                })
            }
        }
    }

    fn active(&mut self, id: &str, now: Duration) -> Result<&mut Active, StepError> {
        self.expire(now);
        self.active
            .as_mut()
            .filter(|active| active.offer.id == id)
            .ok_or(StepError::Expired)
    }

    /// The user closed the prompt on the player, or gave up on the phone.
    pub(super) fn cancel(&mut self, id: &str, now: Duration) -> bool {
        let matches = self
            .active
            .as_ref()
            .is_some_and(|active| active.offer.id == id);
        if matches {
            self.unconfirmed(now);
        }
        matches
    }

    pub(super) fn clear(&mut self) -> Option<String> {
        self.active.take().map(|active| active.offer.id)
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

#[cfg(test)]
mod tests {
    use super::*;
    use okp_pairing::{Exchange, Fingerprint, PairingCode, PhoneLogin};

    const fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn exchange(client: &str) -> Exchange<'_> {
        Exchange {
            client_id: client,
            player_id: "player",
            certificate: Fingerprint::of_certificate(b"certificate"),
            request: b"request",
            response: b"response",
        }
    }

    fn start(
        pairing: &mut Pairing,
        client: &str,
        now: u64,
    ) -> Result<(String, PairingCode), StartError> {
        let id = uuid::Uuid::new_v4().to_string();
        let code = PairingCode::generate();
        let offer = Offer {
            id: id.clone(),
            client_id: client.to_owned(),
            client_name: "Phone".to_owned(),
            player: PlayerPairing::start(&code, &id, &exchange(client)).unwrap(),
        };
        pairing.start(offer, at(now)).1.map(|()| (id, code))
    }

    /// Both steps of a phone whose user typed this code.
    fn pair(
        pairing: &mut Pairing,
        client: &str,
        (id, code): &(String, PairingCode),
        now: u64,
    ) -> Result<Paired, StepError> {
        let (login, ke1) = PhoneLogin::start(code, &exchange(client)).unwrap();
        let (ke2, _) = pairing.login(id, &ke1, at(now))?;
        let phone = login.finish(&ke2).unwrap();
        let paired = pairing.finish(id, &phone.ke3, at(now))?;
        assert_eq!(paired.key.as_bytes(), phone.key.as_bytes());
        Ok(paired)
    }

    #[test]
    fn a_code_works_once_and_only_until_it_expires() {
        let mut pairing = Pairing::default();
        let first = start(&mut pairing, "a", 0).unwrap();
        assert_eq!(start(&mut pairing, "b", 59).err(), Some(StartError::Busy));
        assert_eq!(pair(&mut pairing, "a", &first, 59).unwrap().client_id, "a");
        let again = pair(&mut pairing, "a", &first, 59);
        assert_eq!(again.err(), Some(StepError::Expired));
        let second = start(&mut pairing, "a", 100).unwrap();
        let late = pair(&mut pairing, "a", &second, 160);
        assert_eq!(late.err(), Some(StepError::Expired));
    }

    #[test]
    fn five_logins_use_the_code_up_without_a_single_last_message() {
        let mut pairing = Pairing::default();
        let (id, code) = start(&mut pairing, "a", 0).unwrap();
        for left in (0..5).rev() {
            let (_, ke1) = PhoneLogin::start(&code, &exchange("a")).unwrap();
            assert_eq!(pairing.login(&id, &ke1, at(1)).unwrap().1, left);
            // Nobody else begins while the last reply can still be answered.
            assert_eq!(start(&mut pairing, "b", 1).err(), Some(StartError::Busy));
        }
        let sixth = pair(&mut pairing, "a", &(id, code), 1);
        assert_eq!(sixth.err(), Some(StepError::Expired));
        // It is over, and it counts.
        start(&mut pairing, "b", 1).unwrap();
        assert_eq!(pairing.unconfirmed, 1);
    }

    #[test]
    fn the_fifth_login_can_still_be_finished_but_only_once() {
        for right in [true, false] {
            let mut pairing = Pairing::default();
            let (id, code) = start(&mut pairing, "a", 0).unwrap();
            for _ in 0..4 {
                let left = pairing.attempts_left();
                assert_eq!(
                    pairing.login(&id, b"no KE1", at(1)).err(),
                    Some(StepError::Malformed {
                        attempts_left: left - 1
                    })
                );
            }
            if right {
                assert!(pair(&mut pairing, "a", &(id, code), 1).is_ok());
            } else {
                let (_, ke1) = PhoneLogin::start(&code, &exchange("a")).unwrap();
                assert_eq!(pairing.login(&id, &ke1, at(1)).unwrap().1, 0);
                assert_eq!(
                    pairing.finish(&id, &[1; 64], at(1)).err(),
                    Some(StepError::WrongCode { attempts_left: 0 })
                );
            }
            assert!(pairing.active.is_none());
        }
        // Five that are not even messages end it as well.
        let mut pairing = Pairing::default();
        let (id, _) = start(&mut pairing, "a", 0).unwrap();
        for _ in 0..5 {
            assert!(pairing.login(&id, b"", at(1)).is_err());
        }
        assert!(pairing.active.is_none());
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
            start(&mut pairing, "a", 70).err(),
            Some(StartError::Locked { retry_after: 60 })
        );
        assert_eq!(
            start(&mut pairing, "b", 129).err(),
            Some(StartError::Locked { retry_after: 1 })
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
        let code = start(&mut pairing, "a", open).unwrap();
        pair(&mut pairing, "a", &code, open).unwrap();
        assert_eq!(lock(&mut pairing).0, 60);
    }

    #[test]
    fn a_confirmed_pairing_forgives_the_ones_before() {
        let mut pairing = Pairing::default();
        start(&mut pairing, "a", 0).unwrap();
        start(&mut pairing, "a", 60).unwrap();
        let code = start(&mut pairing, "a", 120).unwrap();
        pair(&mut pairing, "a", &code, 121).unwrap();
        start(&mut pairing, "a", 122).unwrap();
        start(&mut pairing, "a", 182).unwrap();
        assert!(start(&mut pairing, "a", 242).is_ok());
    }

    impl Pairing {
        fn attempts_left(&self) -> u32 {
            self.active
                .as_ref()
                .map_or(0, |active| active.attempts_left)
        }
    }
}
