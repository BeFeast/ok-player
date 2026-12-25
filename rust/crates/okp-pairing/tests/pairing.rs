//! What may and what may not end in a shared key.
use okp_pairing::{
    CODE_ALPHABET, CODE_LEN, Exchange, Fingerprint, KE1_LEN, KE2_LEN, KE3_LEN, PairingCode,
    PairingError, PhoneFinish, PhoneLogin, PlayerPairing, SignedRequest, SigningKey,
    normalize_code,
};
use serde_json::Value;

const CODE: &str = "KTWZBX";

/// One side's view of a pairing.
#[derive(Clone)]
struct Seen {
    client_id: String,
    player_id: String,
    certificate: Fingerprint,
    request: Vec<u8>,
    response: Vec<u8>,
}

impl Seen {
    fn exchange(&self) -> Exchange<'_> {
        Exchange {
            client_id: &self.client_id,
            player_id: &self.player_id,
            certificate: self.certificate,
            request: &self.request,
            response: &self.response,
        }
    }
}

fn seen() -> Seen {
    Seen {
        client_id: "6a3c0a53-5d0f-4c53-a3a3-1f0d8a2f7a01".into(),
        player_id: "5f0c1f6e-3f55-4c1b-9d0e-2a7a4f0b9c11".into(),
        certificate: Fingerprint::of_certificate(b"the player's certificate"),
        request: br#"{"client_id":"6a3c0a53-5d0f-4c53-a3a3-1f0d8a2f7a01","client_name":"Phone"}"#
            .to_vec(),
        response: br#"{"pairing_id":"one","expires_in":60,"player":{"id":"5f0c1f6e-3f55-4c1b-9d0e-2a7a4f0b9c11","name":"Desk"}}"#
            .to_vec(),
    }
}

fn code(text: &str) -> PairingCode {
    PairingCode::parse(text).unwrap()
}

fn player(seen: &Seen) -> PlayerPairing {
    PlayerPairing::start(&code(CODE), "one", &seen.exchange()).unwrap()
}

/// The phone's view of a player that is right about everything else.
fn phone_checks(
    player: &mut PlayerPairing,
    phone: &Seen,
    typed: &str,
) -> Result<PhoneFinish, PairingError> {
    let (login, ke1) = PhoneLogin::start(&code(typed), &phone.exchange()).unwrap();
    login.finish(&player.respond(&ke1).unwrap())
}

#[test]
fn the_right_code_gives_both_sides_the_same_new_key() {
    let mut keys = Vec::new();
    for _ in 0..2 {
        let mut player = player(&seen());
        let (login, ke1) = PhoneLogin::start(&code("ktw zbx"), &seen().exchange()).unwrap();
        let ke2 = player.respond(&ke1).unwrap();
        let phone = login.finish(&ke2).unwrap();
        assert_eq!((ke1.len(), ke2.len(), phone.ke3.len()), (96, 320, 64));
        let key = player.finish(&phone.ke3).unwrap();
        assert_eq!(key.as_bytes(), phone.key.as_bytes());
        keys.push(*key.as_bytes());
    }
    assert_ne!(keys[0], keys[1]);
}

#[test]
fn the_phone_refuses_a_player_with_another_code() {
    for at in 0..CODE_LEN {
        let mut wrong = CODE.as_bytes().to_vec();
        wrong[at] = if wrong[at] == b'B' { b'C' } else { b'B' };
        let typed = String::from_utf8(wrong).unwrap();
        let refused = phone_checks(&mut player(&seen()), &seen(), &typed);
        assert_eq!(refused.unwrap_err(), PairingError::Mismatch, "{typed}");
    }
}

#[test]
fn the_right_code_still_works_after_a_wrong_one() {
    let mut player = player(&seen());
    assert!(phone_checks(&mut player, &seen(), "BBBBBB").is_err());
    let phone = phone_checks(&mut player, &seen(), CODE).unwrap();
    let key = player.finish(&phone.ke3).unwrap();
    assert_eq!(key.as_bytes(), phone.key.as_bytes());
}

fn refused_when_the_phone_saw(change: impl Fn(&mut Seen)) {
    let mut phone = seen();
    change(&mut phone);
    let refused = phone_checks(&mut player(&seen()), &phone, CODE);
    assert_eq!(refused.unwrap_err(), PairingError::Mismatch);
}

fn replaced(body: &[u8], from: &str, to: &str) -> Vec<u8> {
    let body = std::str::from_utf8(body).unwrap();
    assert!(body.contains(from));
    body.replace(from, to).into_bytes()
}

/// A device in the middle passes KE1 and KE2 on, but has its own certificate.
#[test]
fn another_certificate_ends_the_pairing() {
    refused_when_the_phone_saw(|phone| {
        phone.certificate = Fingerprint::of_certificate(b"the certificate in the middle");
    });
}

#[test]
fn another_client_id_ends_the_pairing() {
    // Only the identity: the bodies are the ones the player has.
    refused_when_the_phone_saw(|phone| phone.client_id.replace_range(..1, "7"));
}

#[test]
fn another_player_id_ends_the_pairing() {
    refused_when_the_phone_saw(|phone| phone.player_id.replace_range(..1, "6"));
}

#[test]
fn ids_that_changed_places_end_the_pairing() {
    refused_when_the_phone_saw(|phone| {
        std::mem::swap(&mut phone.client_id, &mut phone.player_id);
    });
}

#[test]
fn another_request_body_ends_the_pairing() {
    refused_when_the_phone_saw(|phone| {
        phone.request = replaced(&phone.request, "Phone", "Phone ");
    });
    // The same JSON in other bytes.
    refused_when_the_phone_saw(|phone| phone.request.push(b' '));
}

#[test]
fn another_reply_body_ends_the_pairing() {
    refused_when_the_phone_saw(|phone| {
        phone.response = replaced(
            &phone.response,
            "\"pairing_id\":\"one\"",
            "\"pairing_id\":\"two\"",
        );
    });
    refused_when_the_phone_saw(|phone| {
        phone.response = replaced(&phone.response, "Desk", "Dusk");
    });
}

#[test]
fn bodies_that_changed_places_end_the_pairing() {
    refused_when_the_phone_saw(|phone| std::mem::swap(&mut phone.request, &mut phone.response));
}

#[test]
fn the_player_takes_a_ke3_only_for_its_last_ke2_and_only_once() {
    let mut one = player(&seen());
    assert_eq!(
        one.finish(&[0; KE3_LEN]).unwrap_err(),
        PairingError::OutOfOrder
    );

    // An answer to an earlier KE2.
    let earlier = phone_checks(&mut one, &seen(), CODE).unwrap();
    let latest = phone_checks(&mut one, &seen(), CODE).unwrap();
    assert_eq!(
        one.finish(&earlier.ke3).unwrap_err(),
        PairingError::Mismatch
    );
    // That attempt is spent, also for the right answer.
    assert_eq!(
        one.finish(&latest.ke3).unwrap_err(),
        PairingError::OutOfOrder
    );

    // An answer to another pairing with the same code and the same ids.
    let mut other = player(&seen());
    let foreign = phone_checks(&mut other, &seen(), CODE).unwrap();
    let _waiting = phone_checks(&mut one, &seen(), CODE).unwrap();
    assert_eq!(
        one.finish(&foreign.ke3).unwrap_err(),
        PairingError::Mismatch
    );

    // One changed bit.
    let mut phone = phone_checks(&mut one, &seen(), CODE).unwrap();
    phone.ke3[KE3_LEN - 1] ^= 1;
    assert_eq!(one.finish(&phone.ke3).unwrap_err(), PairingError::Mismatch);

    // None of this keeps the right phone out, and it gets in once.
    let phone = phone_checks(&mut one, &seen(), CODE).unwrap();
    let key = one.finish(&phone.ke3).unwrap();
    assert_eq!(key.as_bytes(), phone.key.as_bytes());
    assert_eq!(
        one.finish(&phone.ke3).unwrap_err(),
        PairingError::OutOfOrder
    );
    let (_, ke1) = PhoneLogin::start(&code(CODE), &seen().exchange()).unwrap();
    assert_eq!(one.respond(&ke1).unwrap_err(), PairingError::OutOfOrder);
}

#[test]
fn a_refused_ke1_also_ends_the_wait_for_an_earlier_ke3() {
    let mut player = player(&seen());
    let phone = phone_checks(&mut player, &seen(), CODE).unwrap();
    assert_eq!(player.respond(&[]).unwrap_err(), PairingError::BadInput);
    assert_eq!(
        player.finish(&phone.ke3).unwrap_err(),
        PairingError::OutOfOrder
    );
}

/// The first 32 bytes of KE2 depend on nothing but KE1 and the player's keys.
#[test]
fn every_pairing_has_new_server_keys() {
    let (_, ke1) = PhoneLogin::start(&code(CODE), &seen().exchange()).unwrap();
    let mut one = player(&seen());
    let evaluated = |player: &mut PlayerPairing| player.respond(&ke1).unwrap()[..32].to_vec();
    assert_eq!(evaluated(&mut one), evaluated(&mut one));
    assert_ne!(evaluated(&mut one), evaluated(&mut player(&seen())));
}

#[test]
fn messages_of_a_wrong_length_or_content_are_refused() {
    let mut player = player(&seen());
    let (_, ke1) = PhoneLogin::start(&code(CODE), &seen().exchange()).unwrap();
    let longer = |message: &[u8]| [message, &[0]].concat();
    for bad in [
        vec![],
        ke1[..1].to_vec(),
        ke1[..KE1_LEN - 1].to_vec(),
        longer(&ke1),
        // Not a group element, and the one that would give the code away.
        vec![0xff; KE1_LEN],
        vec![0; KE1_LEN],
    ] {
        assert_eq!(player.respond(&bad).unwrap_err(), PairingError::BadInput);
    }

    let ke2 = player.respond(&ke1).unwrap();
    for bad in [
        vec![],
        ke2[..KE2_LEN - 1].to_vec(),
        longer(&ke2),
        vec![0xff; KE2_LEN],
        vec![0; KE2_LEN],
    ] {
        let (login, _) = PhoneLogin::start(&code(CODE), &seen().exchange()).unwrap();
        assert_eq!(login.finish(&bad).unwrap_err(), PairingError::BadInput);
    }

    for length in [0, KE3_LEN - 1, KE3_LEN + 1] {
        player.respond(&ke1).unwrap();
        assert_eq!(
            player.finish(&vec![0; length]).unwrap_err(),
            PairingError::BadInput
        );
    }
}

#[test]
fn a_change_in_any_part_of_ke2_is_noticed() {
    let mut player = player(&seen());
    // Every part is 32 or 64 bytes long.
    for at in (0..KE2_LEN).step_by(16).chain([KE2_LEN - 1]) {
        let (login, ke1) = PhoneLogin::start(&code(CODE), &seen().exchange()).unwrap();
        let mut ke2 = player.respond(&ke1).unwrap();
        ke2[at] ^= 1;
        assert!(login.finish(&ke2).is_err(), "byte {at}");
    }
}

#[test]
fn a_player_that_sends_the_phone_its_own_message_is_refused() {
    let (login, ke1) = PhoneLogin::start(&code(CODE), &seen().exchange()).unwrap();
    let mut ke2 = player(&seen()).respond(&ke1).unwrap();
    ke2[..32].copy_from_slice(&ke1[..32]);
    assert_eq!(login.finish(&ke2).unwrap_err(), PairingError::Mismatch);
}

#[test]
fn ids_have_a_length() {
    for (id, taken) in [
        ("", false),
        (&"i".repeat(64), true),
        (&"i".repeat(65), false),
    ] {
        let mut client = seen();
        client.client_id = id.to_owned();
        let mut server = seen();
        server.player_id = id.to_owned();
        for side in [&client, &server] {
            assert_eq!(
                PhoneLogin::start(&code(CODE), &side.exchange()).is_ok(),
                taken
            );
            assert_eq!(
                PlayerPairing::start(&code(CODE), "one", &side.exchange()).is_ok(),
                taken
            );
        }
        assert_eq!(
            PlayerPairing::start(&code(CODE), id, &seen().exchange()).is_ok(),
            taken
        );
    }
}

#[test]
fn debug_output_shows_no_secret() {
    let mut player = player(&seen());
    let (login, ke1) = PhoneLogin::start(&code(CODE), &seen().exchange()).unwrap();
    assert_eq!(
        format!("{login:?} {:?}", code(CODE)),
        "PhoneLogin(..) PairingCode(..)"
    );
    let phone = login.finish(&player.respond(&ke1).unwrap()).unwrap();
    assert_eq!(
        format!("{player:?} {:?}", phone.key),
        "PlayerPairing(..) SigningKey(..)"
    );
    assert!(format!("{phone:?}").starts_with("PhoneFinish { key: SigningKey(..), ke3: ["));
}

#[test]
fn typed_codes_are_normalized_as_in_the_shared_vectors() {
    let vectors: Value = serde_json::from_str(include_str!("vectors.json")).unwrap();
    assert_eq!(
        vectors["code_alphabet"].as_str().unwrap().as_bytes(),
        CODE_ALPHABET
    );
    let cases = vectors["codes"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let (typed, expected) = (
            case["typed"].as_str().unwrap(),
            case["code"].as_str().unwrap(),
        );
        assert_eq!(*normalize_code(typed), expected, "{typed:?}");
        let parsed = PairingCode::parse(typed);
        assert_eq!(
            parsed.as_ref().map(PairingCode::as_str),
            (expected.len() == CODE_LEN).then_some(expected),
            "{typed:?}"
        );
    }
}

fn request() -> SignedRequest<'static> {
    SignedRequest {
        player_id: "player",
        certificate: Fingerprint::of_certificate(b"one"),
        session: "session",
        at: 7,
        nonce: "nonce-nonce-0001",
        method: "POST",
        target: "/v1/command?x=1",
        body: b"{}",
    }
}

#[test]
fn a_signature_covers_every_part_of_the_request() {
    let key = SigningKey::random();
    let mac = request().sign(&key).unwrap();
    assert!(request().verify(&key, &mac));
    assert!(!request().verify(&SigningKey::random(), &mac));
    let same = request();
    for changed in [
        SignedRequest {
            player_id: "playes",
            ..same
        },
        SignedRequest {
            certificate: Fingerprint::of_certificate(b"two"),
            ..same
        },
        SignedRequest {
            session: "sessiom",
            ..same
        },
        SignedRequest { at: 8, ..same },
        SignedRequest {
            nonce: "nonce-nonce-0002",
            ..same
        },
        SignedRequest {
            method: "GET",
            ..same
        },
        SignedRequest {
            method: "post",
            ..same
        },
        SignedRequest {
            target: "/v1/command?x=2",
            ..same
        },
        SignedRequest {
            body: b"{} ",
            ..same
        },
    ] {
        assert!(!changed.verify(&key, &mac));
    }
}

#[test]
fn a_shortened_or_padded_signature_is_refused() {
    let key = SigningKey::random();
    let mac = request().sign(&key).unwrap();
    assert_eq!(mac.len(), 43);
    for wrong in [
        "",
        &mac[..42],
        &mac[..22],
        &format!("{mac}="),
        &format!("{mac}A"),
        "a.b",
    ] {
        assert!(!request().verify(&key, wrong), "{wrong}");
    }
}

/// Without this, `session` "a\n1" with `at` 2 could read like another request.
#[test]
fn a_field_with_a_line_break_or_nothing_in_it_is_not_signed() {
    let key = SigningKey::random();
    let same = request();
    for bad in ["", "a\nb", "a\rb", "a\0b"] {
        for request in [
            SignedRequest {
                player_id: bad,
                ..same
            },
            SignedRequest {
                session: bad,
                ..same
            },
            SignedRequest { nonce: bad, ..same },
            SignedRequest {
                method: bad,
                ..same
            },
            SignedRequest {
                target: bad,
                ..same
            },
        ] {
            assert_eq!(request.sign(&key).unwrap_err(), PairingError::BadInput);
            assert!(!request.verify(&key, ""));
        }
    }
}
