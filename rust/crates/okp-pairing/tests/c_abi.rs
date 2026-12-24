//! The C ABI as Swift calls it, with buffers that are missing or too short.
use okp_pairing::*;
use std::ffi::{CStr, c_char};
use std::ptr;

const NOTHING: OkpPairingBytes = OkpPairingBytes {
    data: ptr::null(),
    length: 0,
};

fn bytes(bytes: &[u8]) -> OkpPairingBytes {
    OkpPairingBytes {
        data: bytes.as_ptr(),
        length: bytes.len(),
    }
}

const FINGERPRINT: [u8; 32] = [7; 32];

fn exchange() -> OkpPairingExchange {
    OkpPairingExchange {
        client_id: bytes(b"phone"),
        player_id: bytes(b"player"),
        fingerprint: bytes(&FINGERPRINT),
        request: bytes(b"{}"),
        response: bytes(b"{\"pairing_id\":\"one\"}"),
    }
}

struct Phone(*mut OkpPairingPhone);

impl Drop for Phone {
    fn drop(&mut self) {
        unsafe { okp_pairing_phone_free(self.0) };
    }
}

struct Player(*mut OkpPairingPlayer);

impl Drop for Player {
    fn drop(&mut self) {
        unsafe { okp_pairing_player_free(self.0) };
    }
}

fn phone(typed: &[u8]) -> (Phone, [u8; OKP_PAIRING_KE1_SIZE]) {
    let mut ke1 = [0; OKP_PAIRING_KE1_SIZE];
    let mut phone = ptr::null_mut();
    let status = unsafe {
        okp_pairing_phone_start(
            &exchange(),
            bytes(typed),
            ke1.as_mut_ptr(),
            ke1.len(),
            &mut phone,
        )
    };
    assert_eq!(status, OkpPairingStatus::Ok);
    assert!(!phone.is_null());
    (Phone(phone), ke1)
}

fn player(code: &[u8]) -> Player {
    let mut player = ptr::null_mut();
    let status =
        unsafe { okp_pairing_player_start(&exchange(), bytes(b"one"), bytes(code), &mut player) };
    assert_eq!(status, OkpPairingStatus::Ok);
    assert!(!player.is_null());
    Player(player)
}

fn respond(player: &Player, ke1: &[u8]) -> [u8; OKP_PAIRING_KE2_SIZE] {
    let mut ke2 = [0; OKP_PAIRING_KE2_SIZE];
    let status =
        unsafe { okp_pairing_player_respond(player.0, bytes(ke1), ke2.as_mut_ptr(), ke2.len()) };
    assert_eq!(status, OkpPairingStatus::Ok);
    ke2
}

fn check(phone: &Phone, ke2: &[u8]) -> (OkpPairingStatus, [u8; 64], [u8; 32]) {
    let (mut ke3, mut key) = ([0; 64], [0; 32]);
    let status = unsafe {
        okp_pairing_phone_finish(
            phone.0,
            bytes(ke2),
            ke3.as_mut_ptr(),
            ke3.len(),
            key.as_mut_ptr(),
            key.len(),
        )
    };
    (status, ke3, key)
}

#[test]
fn a_phone_and_a_player_pair_through_the_c_abi() {
    let mut code = [1 as c_char; OKP_PAIRING_CODE_SIZE];
    let status = unsafe { okp_pairing_code_generate(code.as_mut_ptr(), code.len()) };
    assert_eq!(status, OkpPairingStatus::Ok);
    let code = unsafe { CStr::from_ptr(code.as_ptr()) }.to_bytes().to_vec();
    assert_eq!(code.len(), CODE_LEN);

    let player = player(&code);
    let (phone, ke1) = phone(&code.to_ascii_lowercase());
    let ke2 = respond(&player, &ke1);

    // Buffers that are too short are refused before the exchange is used up.
    let (mut ke3, mut key) = ([0_u8; 64], [0_u8; 32]);
    for (ke3_length, key_length) in [(0, 32), (63, 32), (64, 0), (64, 31)] {
        let status = unsafe {
            okp_pairing_phone_finish(
                phone.0,
                bytes(&ke2),
                ke3.as_mut_ptr(),
                ke3_length,
                key.as_mut_ptr(),
                key_length,
            )
        };
        assert_eq!(status, OkpPairingStatus::BadInput);
    }
    assert_eq!((ke3, key), ([0; 64], [0; 32]));

    let (status, ke3, phone_key) = check(&phone, &ke2);
    assert_eq!(status, OkpPairingStatus::Ok);
    assert_eq!(check(&phone, &ke2).0, OkpPairingStatus::OutOfOrder);

    let finish = |length: usize, key: &mut [u8; 32]| unsafe {
        okp_pairing_player_finish(player.0, bytes(&ke3), key.as_mut_ptr(), length)
    };
    assert_eq!(finish(31, &mut key), OkpPairingStatus::BadInput);
    assert_eq!(finish(32, &mut key), OkpPairingStatus::Ok);
    assert_eq!(key, phone_key);
    assert_ne!(key, [0; 32]);
    assert_eq!(finish(32, &mut key), OkpPairingStatus::OutOfOrder);
}

/// As in the product: the phone calls this interface and the player the Rust one.
/// Between two callers of the same interface a mixed up argument would not show.
#[test]
fn a_phone_here_pairs_with_a_player_in_rust() {
    let exchange = Exchange {
        client_id: "phone",
        player_id: "player",
        certificate: Fingerprint::from_bytes(&FINGERPRINT),
        request: b"{}",
        response: b"{\"pairing_id\":\"one\"}",
    };
    let code = PairingCode::parse("KTWZBX").unwrap();
    let mut player = PlayerPairing::start(&code, "one", &exchange).unwrap();
    let (phone, ke1) = phone(b"KTWZBX");
    let ke2 = player.respond(&ke1).unwrap();
    let (status, ke3, key) = check(&phone, &ke2);
    assert_eq!(status, OkpPairingStatus::Ok);
    assert_eq!(player.finish(&ke3).unwrap().as_bytes(), &key);
}

#[test]
fn a_wrong_code_gives_no_ke3_and_no_key() {
    let player = player(b"KTWZBX");
    let (phone, ke1) = phone(b"KTWZBB");
    let ke2 = respond(&player, &ke1);
    assert_eq!(
        check(&phone, &ke2),
        (OkpPairingStatus::Mismatch, [0; 64], [0; 32])
    );
    assert_eq!(check(&phone, &ke2).0, OkpPairingStatus::OutOfOrder);
}

#[test]
fn missing_and_malformed_arguments_start_nothing() {
    let missing = OkpPairingBytes {
        data: ptr::null(),
        length: 5,
    };
    let endless = OkpPairingBytes {
        data: b"x".as_ptr(),
        length: usize::MAX,
    };
    let good = exchange();
    let mut bad: Vec<_> = [NOTHING, missing, endless, bytes(b"\xff\xfe")]
        .into_iter()
        .flat_map(|field| {
            [
                OkpPairingExchange {
                    client_id: field,
                    ..good
                },
                OkpPairingExchange {
                    player_id: field,
                    ..good
                },
                OkpPairingExchange {
                    fingerprint: field,
                    ..good
                },
            ]
        })
        .collect();
    bad.push(OkpPairingExchange {
        fingerprint: bytes(&[0; 31]),
        ..good
    });
    bad.push(OkpPairingExchange {
        fingerprint: bytes(&[0; 33]),
        ..good
    });
    bad.push(OkpPairingExchange {
        request: missing,
        ..good
    });
    bad.push(OkpPairingExchange {
        response: missing,
        ..good
    });
    let code = bytes(b"KTWZBX");

    let phone_start = |exchange: *const _, code, ke1: *mut u8, capacity| {
        let mut phone = ptr::dangling_mut::<OkpPairingPhone>();
        let status = unsafe { okp_pairing_phone_start(exchange, code, ke1, capacity, &mut phone) };
        assert!(phone.is_null());
        status
    };
    let player_start = |exchange: *const _, pairing_id, code| {
        let mut player = ptr::dangling_mut::<OkpPairingPlayer>();
        let status = unsafe { okp_pairing_player_start(exchange, pairing_id, code, &mut player) };
        assert!(player.is_null());
        status
    };
    let mut ke1 = [0; OKP_PAIRING_KE1_SIZE];
    let refused = OkpPairingStatus::BadInput;
    for exchange in &bad {
        assert_eq!(phone_start(exchange, code, ke1.as_mut_ptr(), 96), refused);
        assert_eq!(player_start(exchange, bytes(b"one"), code), refused);
    }
    assert_eq!(
        phone_start(ptr::null(), code, ke1.as_mut_ptr(), 96),
        refused
    );
    assert_eq!(player_start(ptr::null(), bytes(b"one"), code), refused);
    for code in [NOTHING, missing, bytes(b"KTWZB"), bytes(b"123456")] {
        assert_eq!(phone_start(&good, code, ke1.as_mut_ptr(), 96), refused);
        assert_eq!(player_start(&good, bytes(b"one"), code), refused);
    }
    assert_eq!(phone_start(&good, code, ptr::null_mut(), 96), refused);
    assert_eq!(phone_start(&good, code, ke1.as_mut_ptr(), 95), refused);
    assert_eq!(player_start(&good, NOTHING, code), refused);
    assert_eq!(ke1, [0; 96]);

    let status = unsafe {
        okp_pairing_phone_start(&good, code, ke1.as_mut_ptr(), ke1.len(), ptr::null_mut())
    };
    assert_eq!(status, refused);
    let status = unsafe { okp_pairing_player_start(&good, bytes(b"one"), code, ptr::null_mut()) };
    assert_eq!(status, refused);
}

#[test]
fn a_null_handle_and_malformed_messages_are_errors() {
    let (mut ke2, mut ke3, mut key) = ([0; 320], [0; 64], [0; 32]);
    unsafe {
        okp_pairing_phone_free(ptr::null_mut());
        okp_pairing_player_free(ptr::null_mut());
        assert_eq!(
            okp_pairing_phone_finish(
                ptr::null_mut(),
                NOTHING,
                ke3.as_mut_ptr(),
                64,
                key.as_mut_ptr(),
                32
            ),
            OkpPairingStatus::BadInput
        );
        assert_eq!(
            okp_pairing_player_respond(ptr::null_mut(), NOTHING, ke2.as_mut_ptr(), 320),
            OkpPairingStatus::BadInput
        );
        assert_eq!(
            okp_pairing_player_finish(ptr::null_mut(), NOTHING, key.as_mut_ptr(), 32),
            OkpPairingStatus::BadInput
        );
    }

    let player = player(b"KTWZBX");
    let (_phone, ke1) = phone(b"KTWZBX");
    for (message, capacity) in [(NOTHING, 320), (bytes(&ke1[..95]), 320), (bytes(&ke1), 319)] {
        let status =
            unsafe { okp_pairing_player_respond(player.0, message, ke2.as_mut_ptr(), capacity) };
        assert_eq!(status, OkpPairingStatus::BadInput);
    }
    let status = unsafe { okp_pairing_player_respond(player.0, bytes(&ke1), ptr::null_mut(), 320) };
    assert_eq!(status, OkpPairingStatus::BadInput);
    assert_eq!(ke2, [0; 320]);

    for length in [0, 1, 319] {
        let (phone, ke1) = phone(b"KTWZBX");
        let ke2 = respond(&player, &ke1);
        assert_eq!(check(&phone, &ke2[..length]).0, OkpPairingStatus::BadInput);
    }
    respond(&player, &ke1);
    let status =
        unsafe { okp_pairing_player_finish(player.0, NOTHING, key.as_mut_ptr(), key.len()) };
    assert_eq!(status, OkpPairingStatus::BadInput);
}

#[test]
fn text_results_are_terminated_and_never_cut() {
    let normalize = |typed: &[u8], capacity: usize| {
        let mut code = [1 as c_char; OKP_PAIRING_CODE_SIZE];
        let status =
            unsafe { okp_pairing_code_normalize(bytes(typed), code.as_mut_ptr(), capacity) };
        (status == OkpPairingStatus::Ok).then(|| {
            let text = unsafe { CStr::from_ptr(code.as_ptr()) };
            text.to_str().unwrap().to_owned()
        })
    };
    assert_eq!(normalize(b"k-t 1w", 7).as_deref(), Some("KTW"));
    assert_eq!(normalize(b"ktwzbxq", 7).as_deref(), Some("KTWZBX"));
    // Not even UTF-8.
    assert_eq!(normalize(b"\xffk\xc3", 7).as_deref(), Some("K"));
    assert_eq!(normalize(b"", 7).as_deref(), Some(""));
    assert_eq!(normalize(b"ktw", 6), None);
    assert_eq!(normalize(b"ktw", 0), None);
    let status = unsafe { okp_pairing_code_normalize(NOTHING, ptr::null_mut(), 7) };
    assert_eq!(status, OkpPairingStatus::BadInput);
    let status = unsafe { okp_pairing_code_generate(ptr::null_mut(), 7) };
    assert_eq!(status, OkpPairingStatus::BadInput);
    let mut short = [1 as c_char; 6];
    let status = unsafe { okp_pairing_code_generate(short.as_mut_ptr(), short.len()) };
    assert_eq!((status, short), (OkpPairingStatus::BadInput, [1; 6]));
}

#[test]
fn a_request_is_signed_the_same_through_the_c_abi() {
    let certificate = b"certificate one";
    let mut fingerprint = [0; OKP_PAIRING_FINGERPRINT_SIZE];
    let mut take = |certificate, capacity| unsafe {
        okp_pairing_fingerprint(certificate, fingerprint.as_mut_ptr(), capacity)
    };
    assert_eq!(take(NOTHING, 32), OkpPairingStatus::BadInput);
    assert_eq!(take(bytes(certificate), 31), OkpPairingStatus::BadInput);
    assert_eq!(take(bytes(certificate), 32), OkpPairingStatus::Ok);
    let same = Fingerprint::of_certificate(certificate);
    assert_eq!(&fingerprint, same.as_bytes());

    let key = [3; OKP_PAIRING_KEY_SIZE];
    let request = OkpPairingRequest {
        player_id: bytes(b"player"),
        fingerprint: bytes(&fingerprint),
        session: bytes(b"session"),
        at: 7,
        nonce: bytes(b"nonce-nonce-0001"),
        method: bytes(b"GET"),
        target: bytes(b"/v1/info"),
        body: NOTHING,
    };
    let sign = |key: &[u8], request: *const OkpPairingRequest, capacity: usize| {
        let mut mac = [1 as c_char; OKP_PAIRING_MAC_SIZE];
        let status = unsafe { okp_pairing_sign(bytes(key), request, mac.as_mut_ptr(), capacity) };
        (status == OkpPairingStatus::Ok).then(|| {
            let text = unsafe { CStr::from_ptr(mac.as_ptr()) };
            text.to_str().unwrap().to_owned()
        })
    };
    let expected = SignedRequest {
        player_id: "player",
        certificate: same,
        session: "session",
        at: 7,
        nonce: "nonce-nonce-0001",
        method: "GET",
        target: "/v1/info",
        body: b"",
    };
    let mac = sign(&key, &request, 44).unwrap();
    assert!(expected.verify(&SigningKey::from_bytes(&key), &mac));

    assert_eq!(sign(&key, &request, 43), None);
    assert_eq!(sign(&key[..31], &request, 44), None);
    assert_eq!(sign(&[], &request, 44), None);
    assert_eq!(sign(&key, ptr::null(), 44), None);
    for bad in [
        OkpPairingRequest {
            player_id: NOTHING,
            ..request
        },
        OkpPairingRequest {
            fingerprint: NOTHING,
            ..request
        },
        OkpPairingRequest {
            session: bytes(b"a\nb"),
            ..request
        },
        OkpPairingRequest {
            nonce: NOTHING,
            ..request
        },
        OkpPairingRequest {
            method: bytes(b"\xff"),
            ..request
        },
        OkpPairingRequest {
            target: NOTHING,
            ..request
        },
    ] {
        assert_eq!(sign(&key, &bad, 44), None);
    }
}

/// Swift and Kotlin build against the file in the repository. After a change of
/// the C ABI, `OKP_WRITE_HEADER=1 cargo test -p okp-pairing --test c_abi` writes it.
#[test]
fn the_header_in_the_repository_is_the_generated_one() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let config = cbindgen::Config::from_file(root.join("cbindgen.toml")).unwrap();
    let mut generated = Vec::new();
    cbindgen::Builder::new()
        .with_config(config)
        .with_src(root.join("src/ffi.rs"))
        .generate()
        .unwrap()
        .write(&mut generated);
    let path = root.join("include/okp_pairing.h");
    if std::env::var_os("OKP_WRITE_HEADER").is_some() {
        std::fs::write(&path, &generated).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    // A checkout on Windows may have other line ends.
    assert!(
        committed.replace("\r\n", "\n") == String::from_utf8(generated).unwrap(),
        "include/okp_pairing.h is out of date"
    );
}
