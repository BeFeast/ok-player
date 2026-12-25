//! The OPAQUE exchange. The player registers the code with itself in memory and
//! the phone logs in with what a person typed.
use opaque_ke::ksf::Identity;
use opaque_ke::{
    CipherSuite, ClientLogin, ClientLoginFinishParameters, ClientRegistration,
    ClientRegistrationFinishParameters, CredentialFinalization, CredentialRequest,
    CredentialResponse, Identifiers, Ristretto255, ServerLogin, ServerLoginParameters,
    ServerRegistration, ServerSetup, TripleDh,
};
use rand_core::{CryptoRng, OsRng, RngCore};
use sha2::Sha512;
use zeroize::Zeroize;

use crate::signing::sha256_hex;
use crate::{Fingerprint, PairingCode, PairingError, SigningKey};

pub const KE1_LEN: usize = 96;
pub const KE2_LEN: usize = 320;
pub const KE3_LEN: usize = 64;
/// The longest `client_id`, `player_id` or `pairing_id`, in bytes.
pub const MAX_ID_LEN: usize = 64;

const CONTEXT_LABEL: &str = "okplayer-pair-2";

pub(crate) struct Suite;

impl CipherSuite for Suite {
    type OprfCs = Ristretto255;
    type KeyExchange = TripleDh<Ristretto255, Sha512>;
    /// Stretching the code would only slow a search through stolen
    /// registrations, and this one never leaves the player's memory.
    type Ksf = Identity;
}

/// What both sides must have seen alike. A difference in any field ends the
/// pairing.
#[derive(Clone, Copy)]
pub struct Exchange<'a> {
    pub client_id: &'a str,
    pub player_id: &'a str,
    /// The player's own, or the one the phone saw on the connection.
    pub certificate: Fingerprint,
    /// The body of the request that started the pairing, byte for byte.
    pub request: &'a [u8],
    /// The body of the reply to it, byte for byte.
    pub response: &'a [u8],
}

#[derive(Clone)]
struct Binding {
    client_id: String,
    player_id: String,
    context: String,
}

impl Binding {
    fn new(exchange: &Exchange<'_>) -> Result<Self, PairingError> {
        Ok(Self {
            client_id: id(exchange.client_id)?,
            player_id: id(exchange.player_id)?,
            context: format!(
                "{CONTEXT_LABEL}\n{}\n{}\n{}",
                exchange.certificate,
                sha256_hex(exchange.request),
                sha256_hex(exchange.response),
            ),
        })
    }

    fn identifiers(&self) -> Identifiers<'_> {
        Identifiers {
            client: Some(self.client_id.as_bytes()),
            server: Some(self.player_id.as_bytes()),
        }
    }

    fn server_parameters(&self) -> ServerLoginParameters<'_, '_> {
        ServerLoginParameters {
            context: Some(self.context.as_bytes()),
            identifiers: self.identifiers(),
        }
    }
}

fn id(id: &str) -> Result<String, PairingError> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(PairingError::BadInput);
    }
    Ok(id.to_owned())
}

/// The player's side of one pairing, from the code on the screen to the key.
pub struct PlayerPairing {
    binding: Binding,
    /// Gone once a phone has paired.
    registration: Option<Registration>,
    /// Waits for the KE3 that answers the last KE2, and only for that one.
    login: Option<ServerLogin<Suite>>,
}

struct Registration {
    setup: ServerSetup<Suite>,
    record: ServerRegistration<Suite>,
    pairing_id: String,
}

impl PlayerPairing {
    /// Starts with fresh server keys, so nothing from one pairing is of use in
    /// another. The code itself is not kept.
    pub fn start(
        code: &PairingCode,
        pairing_id: &str,
        exchange: &Exchange<'_>,
    ) -> Result<Self, PairingError> {
        Self::start_with(&mut OsRng, code, pairing_id, exchange)
    }

    fn start_with(
        rng: &mut (impl CryptoRng + RngCore),
        code: &PairingCode,
        pairing_id: &str,
        exchange: &Exchange<'_>,
    ) -> Result<Self, PairingError> {
        let binding = Binding::new(exchange)?;
        let pairing_id = id(pairing_id)?;
        let setup = ServerSetup::<Suite>::new(rng);
        let client = ClientRegistration::<Suite>::start(rng, code.as_bytes())
            .map_err(|_| PairingError::BadInput)?;
        let answer = ServerRegistration::start(&setup, client.message, pairing_id.as_bytes())
            .map_err(|_| PairingError::BadInput)?;
        let mut finished = client
            .state
            .finish(
                rng,
                code.as_bytes(),
                answer.message,
                ClientRegistrationFinishParameters::new(binding.identifiers(), None),
            )
            .map_err(|_| PairingError::BadInput)?;
        finished.export_key[..].zeroize();
        Ok(Self {
            binding,
            registration: Some(Registration {
                setup,
                record: ServerRegistration::finish(finished.message),
                pairing_id,
            }),
            login: None,
        })
    }

    /// Answers KE1 with KE2. **Take the attempt away before this call**: KE2
    /// tells the phone whether its code was right, so a phone that then goes
    /// silent has made its guess. A KE3 for an earlier KE2 stops being valid,
    /// also when this KE1 is refused.
    pub fn respond(&mut self, ke1: &[u8]) -> Result<[u8; KE2_LEN], PairingError> {
        self.respond_with(&mut OsRng, ke1)
    }

    fn respond_with(
        &mut self,
        rng: &mut (impl CryptoRng + RngCore),
        ke1: &[u8],
    ) -> Result<[u8; KE2_LEN], PairingError> {
        self.login = None;
        let registration = self.registration.as_ref().ok_or(PairingError::OutOfOrder)?;
        let request = exactly::<KE1_LEN>(ke1).and_then(|ke1| {
            CredentialRequest::deserialize(ke1).map_err(|_| PairingError::BadInput)
        })?;
        let started = ServerLogin::start(
            rng,
            &registration.setup,
            Some(registration.record.clone()),
            request,
            registration.pairing_id.as_bytes(),
            self.binding.server_parameters(),
        )
        .map_err(|_| PairingError::BadInput)?;
        self.login = Some(started.state);
        Ok(message(&started.message.serialize()))
    }

    /// Checks KE3. Only now has a phone proved that it knows the code. Whatever
    /// the result, this KE2 is spent; after a success the whole pairing is.
    pub fn finish(&mut self, ke3: &[u8]) -> Result<SigningKey, PairingError> {
        // Not `take`: that leaves the bytes of what it moved out in this place.
        let login = self.login.clone().ok_or(PairingError::OutOfOrder)?;
        self.login = None;
        let finalization = exactly::<KE3_LEN>(ke3).and_then(|ke3| {
            CredentialFinalization::deserialize(ke3).map_err(|_| PairingError::BadInput)
        })?;
        let mut finished = login
            .finish(finalization, self.binding.server_parameters())
            .map_err(|_| PairingError::Mismatch)?;
        let key = SigningKey::derive(&finished.session_key);
        finished.session_key[..].zeroize();
        self.registration = None;
        Ok(key)
    }
}

impl std::fmt::Debug for PlayerPairing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PlayerPairing(..)")
    }
}

/// The phone's side for one typed code. The next code needs a new one.
pub struct PhoneLogin {
    binding: Binding,
    code: PairingCode,
    login: ClientLogin<Suite>,
}

/// The player has proved that it knows the code and that nobody is in between.
#[derive(Debug)]
pub struct PhoneFinish {
    /// To be stored **before** `ke3` is sent: if the reply to it is lost, the
    /// player already knows this phone only by this key.
    pub key: SigningKey,
    pub ke3: [u8; KE3_LEN],
}

impl PhoneLogin {
    /// Returns KE1 with it.
    pub fn start(
        code: &PairingCode,
        exchange: &Exchange<'_>,
    ) -> Result<(Self, [u8; KE1_LEN]), PairingError> {
        Self::start_with(&mut OsRng, code, exchange)
    }

    fn start_with(
        rng: &mut (impl CryptoRng + RngCore),
        code: &PairingCode,
        exchange: &Exchange<'_>,
    ) -> Result<(Self, [u8; KE1_LEN]), PairingError> {
        let binding = Binding::new(exchange)?;
        let started = ClientLogin::<Suite>::start(rng, code.as_bytes())
            .map_err(|_| PairingError::BadInput)?;
        let ke1 = message(&started.message.serialize());
        let login = Self {
            binding,
            code: code.clone(),
            login: started.state,
        };
        Ok((login, ke1))
    }

    /// Empties `slot` and wipes its place, which `Option::take` does not do.
    pub(crate) fn take_from(slot: &mut Option<Self>) -> Option<Self> {
        let login = slot.as_ref().map(|login| Self {
            binding: login.binding.clone(),
            code: login.code.clone(),
            login: login.login.clone(),
        });
        *slot = None;
        login
    }

    /// Checks KE2. On an error nothing may be sent to this player but a
    /// cancellation or the KE1 of another code.
    pub fn finish(self, ke2: &[u8]) -> Result<PhoneFinish, PairingError> {
        let response = exactly::<KE2_LEN>(ke2).and_then(|ke2| {
            CredentialResponse::deserialize(ke2).map_err(|_| PairingError::BadInput)
        })?;
        let mut finished = self
            .login
            .finish(
                &mut OsRng,
                self.code.as_bytes(),
                response,
                ClientLoginFinishParameters::new(
                    Some(self.binding.context.as_bytes()),
                    self.binding.identifiers(),
                    None,
                ),
            )
            .map_err(|_| PairingError::Mismatch)?;
        let key = SigningKey::derive(&finished.session_key);
        finished.session_key[..].zeroize();
        finished.export_key[..].zeroize();
        Ok(PhoneFinish {
            key,
            ke3: message(&finished.message.serialize()),
        })
    }
}

impl std::fmt::Debug for PhoneLogin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PhoneLogin(..)")
    }
}

/// opaque-ke ignores bytes after a message, so the length is checked here.
fn exactly<const N: usize>(bytes: &[u8]) -> Result<&[u8; N], PairingError> {
    bytes.try_into().map_err(|_| PairingError::BadInput)
}

fn message<const N: usize>(bytes: &[u8]) -> [u8; N] {
    bytes
        .try_into()
        .expect("the suite fixes the length of every message")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use zeroize::ZeroizeOnDrop;

    /// The same bytes every time, for a comparison with a second implementation.
    struct Repeatable {
        seed: u8,
        block: u64,
    }

    impl RngCore for Repeatable {
        fn next_u32(&mut self) -> u32 {
            let mut bytes = [0; 4];
            self.fill_bytes(&mut bytes);
            u32::from_le_bytes(bytes)
        }
        fn next_u64(&mut self) -> u64 {
            let mut bytes = [0; 8];
            self.fill_bytes(&mut bytes);
            u64::from_le_bytes(bytes)
        }
        fn fill_bytes(&mut self, bytes: &mut [u8]) {
            for chunk in bytes.chunks_mut(32) {
                let block = Sha256::new()
                    .chain_update([self.seed])
                    .chain_update(self.block.to_be_bytes())
                    .finalize();
                self.block += 1;
                chunk.copy_from_slice(&block[..chunk.len()]);
            }
        }
        fn try_fill_bytes(&mut self, bytes: &mut [u8]) -> Result<(), rand_core::Error> {
            self.fill_bytes(bytes);
            Ok(())
        }
    }

    impl CryptoRng for Repeatable {}

    fn repeatable(seed: u8) -> Repeatable {
        Repeatable { seed, block: 0 }
    }

    const CODE: &[u8] = b"KTWZBX";
    const PAIRING_ID: &str = "0b7e2f64-7c1f-4f0e-9a53-8f4f7f3c2a10";
    /// Written out from the protocol: the label, SHA-256 of `certificate`, of
    /// `{"client_id":"phone"}` and of `{"pairing_id":"p"}`, each in hex.
    const CONTEXT: &[u8] = b"okplayer-pair-2\n\
        03d66dd08835c1ca3f128cceacd1f31ac94163096b20f445ae84285bc0832d72\n\
        855dfa8a9afb5ec4cb67fc46ba37723e70c4ea9151b4b60a49dd3f707f6b5c56\n\
        6e4f64b167da54f66252a1de9fa35b116989a0fb4b24719e453b0cd951ea0e0f";

    fn exchange() -> Exchange<'static> {
        Exchange {
            client_id: "phone",
            player_id: "player",
            certificate: Fingerprint::of_certificate(b"certificate"),
            request: br#"{"client_id":"phone"}"#,
            response: br#"{"pairing_id":"p"}"#,
        }
    }

    const IDENTITIES: Identifiers<'static> = Identifiers {
        client: Some(b"phone"),
        server: Some(b"player"),
    };

    /// A player that shares no protocol parameter with the code above.
    struct ReferencePlayer {
        setup: ServerSetup<Suite>,
        record: ServerRegistration<Suite>,
    }

    impl ReferencePlayer {
        fn start(rng: &mut Repeatable) -> Self {
            let setup = ServerSetup::<Suite>::new(rng);
            let client = ClientRegistration::<Suite>::start(rng, CODE).unwrap();
            let answer =
                ServerRegistration::start(&setup, client.message, PAIRING_ID.as_bytes()).unwrap();
            let finished = client
                .state
                .finish(
                    rng,
                    CODE,
                    answer.message,
                    ClientRegistrationFinishParameters::new(IDENTITIES, None),
                )
                .unwrap();
            Self {
                setup,
                record: ServerRegistration::finish(finished.message),
            }
        }

        fn respond(&self, rng: &mut Repeatable, ke1: &[u8]) -> (ServerLogin<Suite>, Vec<u8>) {
            let started = ServerLogin::start(
                rng,
                &self.setup,
                Some(self.record.clone()),
                CredentialRequest::deserialize(ke1).unwrap(),
                PAIRING_ID.as_bytes(),
                ServerLoginParameters {
                    context: Some(CONTEXT),
                    identifiers: IDENTITIES,
                },
            )
            .unwrap();
            (started.state, started.message.serialize().to_vec())
        }
    }

    #[test]
    fn the_player_answers_as_one_written_from_the_protocol() {
        let code = PairingCode::parse_bytes(CODE).unwrap();
        let (_, ke1) = PhoneLogin::start_with(&mut repeatable(1), &code, &exchange()).unwrap();

        let mut rng = repeatable(2);
        let mut player =
            PlayerPairing::start_with(&mut rng, &code, PAIRING_ID, &exchange()).unwrap();
        let ke2 = player.respond_with(&mut rng, &ke1).unwrap();

        let mut rng = repeatable(2);
        let reference = ReferencePlayer::start(&mut rng);
        assert_eq!(ke2[..], reference.respond(&mut rng, &ke1).1[..]);
    }

    #[test]
    fn a_phone_and_a_player_written_from_the_protocol_pair_with_this_one() {
        let code = PairingCode::parse_bytes(CODE).unwrap();

        let started = ClientLogin::<Suite>::start(&mut repeatable(3), CODE).unwrap();
        let mut player = PlayerPairing::start(&code, PAIRING_ID, &exchange()).unwrap();
        let ke2 = player.respond(&started.message.serialize()).unwrap();
        let finished = started
            .state
            .finish(
                &mut repeatable(4),
                CODE,
                CredentialResponse::deserialize(&ke2).unwrap(),
                ClientLoginFinishParameters::new(Some(CONTEXT), IDENTITIES, None),
            )
            .unwrap();
        let key = player.finish(&finished.message.serialize()).unwrap();
        assert_eq!(
            key.as_bytes(),
            SigningKey::derive(&finished.session_key).as_bytes()
        );

        let (login, ke1) = PhoneLogin::start(&code, &exchange()).unwrap();
        let mut rng = repeatable(5);
        let reference = ReferencePlayer::start(&mut rng);
        let (state, ke2) = reference.respond(&mut rng, &ke1);
        let phone = login.finish(&ke2).unwrap();
        let finished = state
            .finish(
                CredentialFinalization::deserialize(&phone.ke3).unwrap(),
                ServerLoginParameters {
                    context: Some(CONTEXT),
                    identifiers: IDENTITIES,
                },
            )
            .unwrap();
        assert_eq!(
            phone.key.as_bytes(),
            SigningKey::derive(&finished.session_key).as_bytes()
        );
    }

    /// Whether the memory of `place` holds `secret`, also where no value is left.
    fn holds<T>(place: &T, secret: &[u8]) -> bool {
        let start = std::ptr::from_ref(place).cast::<u8>();
        let memory: Vec<u8> = (0..size_of::<T>())
            .map(|at| unsafe { start.add(at).read_volatile() })
            .collect();
        memory.windows(secret.len()).any(|bytes| bytes == secret)
    }

    #[test]
    fn a_player_that_checked_a_ke3_keeps_nothing_of_the_login() {
        let code = PairingCode::parse_bytes(CODE).unwrap();
        let mut player = PlayerPairing::start(&code, PAIRING_ID, &exchange()).unwrap();
        let (login, ke1) = PhoneLogin::start(&code, &exchange()).unwrap();
        let ke2 = player.respond(&ke1).unwrap();
        let ke3 = login.finish(&ke2).unwrap().ke3;

        let state = player.login.as_ref().unwrap().serialize();
        let session_key = &state[..64];
        assert!(holds(&player.login, session_key));
        player.finish(&ke3).unwrap();
        assert!(!holds(&player.login, session_key));
    }

    #[test]
    fn a_phone_login_that_was_taken_leaves_nothing_in_its_place() {
        let code = PairingCode::parse_bytes(CODE).unwrap();
        let mut slot = Some(PhoneLogin::start(&code, &exchange()).unwrap().0);
        // The blind comes first; the ephemeral key and its nonce last.
        let state = slot.as_ref().unwrap().login.serialize();
        let blind = &state[..32];
        let ephemeral = &state[state.len() - 64..state.len() - 32];
        for secret in [CODE, blind, ephemeral] {
            assert!(holds(&slot, secret));
        }
        assert!(PhoneLogin::take_from(&mut slot).is_some());
        for secret in [CODE, blind, ephemeral] {
            assert!(!holds(&slot, secret));
        }
        assert!(PhoneLogin::take_from(&mut slot).is_none());
    }

    #[test]
    fn every_part_that_holds_a_secret_is_wiped_when_dropped() {
        fn wiped<T: ZeroizeOnDrop>() {}
        wiped::<PairingCode>();
        wiped::<SigningKey>();
        wiped::<ClientLogin<Suite>>();
        wiped::<ServerLogin<Suite>>();
        wiped::<ServerRegistration<Suite>>();
        // `ServerSetup` has no such mark, but its two secrets do.
        wiped::<opaque_ke::keypair::PrivateKey<Ristretto255>>();
        wiped::<opaque_ke::keypair::OprfSeed<Sha512>>();
    }
}
