//! The test phone, by its rules and against them. The same steps check a real
//! player: checks 13 to 21 of the design.
mod common;

use common::{Player, Program};
use okp_remote_check::phone::{Ask, Channel, Failure, Signature};
use serde_json::{Value, json};

fn status_and_code(answer: &okp_remote_check::phone::Answer) -> (u16, &str) {
    (answer.status, answer.code())
}

#[test]
fn a_test_in_any_language_can_drive_the_phone() {
    let mut player = Player::start(json!({}));
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("phone.json");
    let port = player.port.to_string();
    let arguments = ["phone", "--port", &port, "--keep", file.to_str().unwrap()];
    let mut phone = Program::start(&arguments);
    let asked = phone.run(json!({"do":"pair","name":"Phone"}));
    assert_eq!(
        (&asked["ok"], &asked["status"]),
        (&json!(true), &json!(202))
    );
    assert_eq!(asked["fingerprint"], *player.fingerprint);
    let shown = player.event(|event| event["code"].is_string());
    assert_eq!(shown["client_name"], "Phone");
    let wrong = phone.run(json!({"do":"code","code":"BBBBBB"}));
    assert_eq!(
        (&wrong["ok"], &wrong["error"]),
        (&json!(false), &json!("wrong_code"))
    );
    let code = shown["code"].as_str().unwrap().to_lowercase();
    assert_eq!(phone.run(json!({"do":"code","code":code}))["status"], 200);
    drop(phone);

    // It starts again and is still paired.
    let mut phone = Program::start(&arguments);
    let status = phone.run(json!({"do":"status"}));
    assert_eq!(
        (&status["version"], &status["pending"]),
        (&json!(2), &json!(false))
    );
    let state = phone.run(json!({"do":"request","target":"/v1/state"}));
    assert_eq!(state["body"]["status"], "idle");
    let picture = phone.run(json!({"do":"request","target":"/v1/artwork?id=film.0"}));
    assert!(picture["bytes"].as_u64().unwrap() > 100);
    let body = json!({"id":"a","action":"volume","value":30});
    let request = json!({"do":"request","target":"/v1/command","body":body});
    assert_eq!(phone.run(request)["body"]["volume"], 30);
    let broken = phone.run(json!({"do":"request","taget":"/v1/state"}));
    assert_eq!(broken["error"], "bad_command");
    player.set(json!({"another_certificate":true}));
    let other = phone.run(json!({"do":"request","target":"/v1/state"}));
    assert_eq!(other["error"], "certificate");
    assert_ne!(other["fingerprint"], *player.fingerprint);
}

#[test]
fn the_driver_never_shows_a_token() {
    let mut player = Player::start(json!({"version":1,"code":"123456"}));
    let mut phone = Program::start(&["phone", "--port", &player.port.to_string()]);
    let id = phone.run(json!({"do":"status"}))["client_id"].clone();
    let mut post = |target: &str, body: Value| {
        phone.run(json!({"do":"request","target":target,"body":body,"channel":"plain"}))
    };
    let ask = json!({"client_id":id,"client_name":"Phone","method":"code"});
    let asked = post("/v1/pair", ask);
    let confirm = json!({"pairing_id":asked["body"]["pairing_id"],"code":"123456"});
    let paired = post("/v1/pair/confirm", confirm);
    assert_eq!(
        (&paired["status"], &paired["body"]["token"]),
        (&json!(200), &Value::Null)
    );
    assert_eq!(phone.run(json!({"do":"status"}))["version"], 1);
    let state = phone.run(json!({"do":"request","target":"/v1/state"}));
    assert_eq!(state["status"], 200);
    let request = player.event(|event| event["target"] == "/v1/state");
    assert_eq!(
        (&request["tls"], &request["signature"]),
        (&json!(false), &json!("version 1"))
    );
}

/// Checks 13 and 14.
#[test]
fn five_logins_without_the_last_step_use_the_pairing_up() {
    let mut player = Player::start(json!({"code":"KTWZBX"}));
    let mut phone = player.phone();
    phone.insist = true;
    phone.pair("Phone").unwrap();
    for left in (0..5).rev() {
        assert_eq!(phone.login("KTWZBX").unwrap().json["attempts_left"], left);
    }
    let Err(Failure::Refused(answer)) = phone.login("KTWZBX") else {
        panic!("a sixth attempt was accepted");
    };
    assert_eq!(status_and_code(&answer), (410, "pairing_expired"));
    assert!(!player.paths().contains(&"/v2/pair/finish".into()));
}

#[test]
fn the_fifth_code_can_still_be_the_right_one() {
    let mut player = Player::start(json!({"code":"KTWZBX"}));
    let mut phone = player.phone();
    phone.pair("Phone").unwrap();
    for _ in 0..4 {
        assert!(phone.login("BBBBBB").is_err());
    }
    phone.login("KTWZBX").unwrap();
    phone.finish().unwrap();
    assert_eq!(
        player.event(|event| event["event"] == "paired")["version"],
        2
    );
}

/// Check 15.
#[test]
fn a_ke3_fits_one_pairing_and_only_once() {
    let player = Player::start(json!({"code":"KTWZBX"}));
    let mut phone = player.phone();
    let first = phone.pair("Phone").unwrap();
    phone.login("KTWZBX").unwrap();
    let old = phone.ke3().unwrap();
    phone.cancel().unwrap();
    let second = phone.pair("Phone").unwrap();
    phone.login("KTWZBX").unwrap();
    let id = |asked: &okp_remote_check::phone::Answer| {
        asked.json["pairing_id"].as_str().unwrap().to_owned()
    };
    let refused = phone.send_ke3(&id(&second), &old, None).unwrap();
    assert_eq!(status_and_code(&refused), (403, "wrong_code"));
    let gone = phone.send_ke3(&id(&first), &old, None).unwrap();
    assert_eq!(status_and_code(&gone), (410, "pairing_expired"));
    // That KE3 spent the login. The next one works.
    phone.login("KTWZBX").unwrap();
    let ke3 = phone.ke3().unwrap();
    phone.finish().unwrap();
    let again = phone.send_ke3(&id(&second), &ke3, None).unwrap();
    assert_eq!(status_and_code(&again), (410, "pairing_expired"));
    let broken = phone.pair("Phone").unwrap();
    phone.login("KTWZBX").unwrap();
    let short = phone.send_ke3(&id(&broken), "AAAA", None).unwrap();
    assert_eq!(status_and_code(&short), (400, "bad_request"));
}

/// Checks 16, 17 and 18, and the bare secret.
#[test]
fn every_wrong_signature_gets_the_same_reply() {
    let mut player = Player::start(json!({}));
    let mut phone = player.paired();
    let tls = Some(Channel::Tls);
    let plain = Some(Channel::Plain);
    let ask = || Ask::get("/v1/state");
    let foreign = Some(okp_pairing::Fingerprint::from_bytes(&[7; 32]));
    let wrong = [
        (
            "version 1 inside TLS",
            Ask {
                channel: tls,
                signature: Some(Signature::Version1),
                ..ask()
            },
        ),
        (
            "version 1 in the clear, with the key of version 2",
            Ask {
                channel: plain,
                signature: Some(Signature::Version1),
                ..ask()
            },
        ),
        (
            "version 2 in the clear",
            Ask {
                channel: plain,
                signature: Some(Signature::Version2),
                ..ask()
            },
        ),
        (
            "a foreign certificate",
            Ask {
                fingerprint: foreign,
                ..ask()
            },
        ),
        (
            "an unknown phone",
            Ask {
                client_id: Some("nobody"),
                ..ask()
            },
        ),
        (
            "a wrong key",
            Ask {
                wrong_key: true,
                ..ask()
            },
        ),
        (
            "the bare secret",
            Ask {
                signature: Some(Signature::Bearer),
                ..ask()
            },
        ),
        (
            "nothing",
            Ask {
                signature: Some(Signature::None),
                ..ask()
            },
        ),
    ];
    let mut replies = Vec::new();
    for (what, ask) in &wrong {
        let answer = phone.ask(ask).unwrap();
        assert_eq!(status_and_code(&answer), (401, "unpaired"), "{what}");
        replies.push(answer.body);
    }
    replies.dedup();
    assert_eq!(replies.len(), 1);
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);
}

#[test]
fn a_signature_works_once_and_in_its_time() {
    let mut player = Player::start(json!({}));
    let mut phone = player.paired();
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);
    let again = phone
        .ask(&Ask {
            repeat: true,
            ..Ask::get("/v1/state")
        })
        .unwrap();
    assert_eq!(status_and_code(&again), (401, "stale"));
    for (ahead, status) in [(3600, 401), (20, 200)] {
        let answer = phone
            .ask(&Ask {
                ahead,
                ..Ask::get("/v1/state")
            })
            .unwrap();
        assert_eq!(answer.status, status, "{ahead}");
    }
}

/// Check 20.
#[test]
fn a_new_pairing_ends_the_older_one_of_the_same_phone() {
    let mut player = Player::start(json!({}));
    let mut phone = player.phone();
    let id = phone.client_id().to_owned();
    let added = json!({"add_token":{"client_id":id,"token":"secret"}});
    assert_eq!(player.control(added)["event"], "done");
    let mut old = player.phone();
    old.set_client_id(&id);
    old.use_token("secret").unwrap();
    assert_eq!(old.get("/v1/state").unwrap().status, 200);
    phone.use_token("secret").unwrap();
    player.pair(&mut phone);
    assert_eq!(old.get("/v1/state").unwrap().code(), "unpaired");
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);
}

/// Check 21 needs connections that say nothing.
#[test]
fn held_connections_stay_open_until_they_are_released() {
    let player = Player::start(json!({}));
    let mut phone = player.phone();
    phone.hold(2, Channel::Tls, false).unwrap();
    phone.hold(1, Channel::Tls, true).unwrap();
    phone.hold(1, Channel::Plain, false).unwrap();
    assert_eq!(player.phone().get("/v1/info").unwrap().status, 200);
    assert_eq!(phone.release(), 4);
    assert_eq!(phone.release(), 0);
}

/// The key has to be safe before the player learns that the pairing holds.
#[test]
fn a_phone_that_cannot_keep_the_key_does_not_finish() {
    let folder = tempfile::tempdir().unwrap();
    let place = folder.path().join("phone");
    std::fs::create_dir(&place).unwrap();
    let mut player = Player::start(json!({"code":"KTWZBX"}));
    let file = place.join("phone.json");
    let mut phone = okp_remote_check::phone::Phone::open(player.address(), file).unwrap();
    phone.pair("Phone").unwrap();
    phone.login("KTWZBX").unwrap();
    std::fs::remove_dir_all(&place).unwrap();
    assert!(matches!(phone.finish(), Err(Failure::NotSaved(_))));
    assert_eq!(
        player.paths(),
        ["/v2/pair", "/v2/pair/login", "/v2/pair/cancel"]
    );
    assert!(!phone.is_pending());
}

#[test]
fn a_pairing_the_player_never_confirmed_leaves_the_older_one() {
    let mut player = Player::start(json!({"code":"KTWZBX"}));
    let mut phone = player.paired();
    // The last step meets a player that is out of order.
    phone.pair("Phone").unwrap();
    phone.login("KTWZBX").unwrap();
    let refusal = json!({"status":503,"code":"unavailable","message":"No."});
    player.set(json!({"refuse":{"/v2/pair/finish":refusal}}));
    assert!(matches!(phone.finish(), Err(Failure::Refused(_))));
    assert!(!phone.is_pending());
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);
}
