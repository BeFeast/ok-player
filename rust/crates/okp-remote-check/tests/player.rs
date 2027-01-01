//! What a phone app can rely on when it is checked against the test player.
mod common;

use common::Player;
use okp_remote_check::phone::{Ask, Channel, Failure, Phone, Signature};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

#[test]
fn a_phone_pairs_browses_plays_and_unpairs() {
    let mut player = Player::start(json!({"opening":0.0}));
    let mut phone = player.phone();
    player.pair(&mut phone);
    assert_eq!(phone.fingerprint().unwrap().to_string(), player.fingerprint);

    let info = phone.get("/v1/info").unwrap().json;
    assert_eq!(info["protocol"], 2);
    assert_eq!(info["fingerprint"], *player.fingerprint);
    assert_eq!(info["paired"], true);
    assert_eq!(info["addresses"][0]["port"], player.port);

    let roles = |page: &Value| -> Vec<String> {
        let items = page["items"].as_array().unwrap().iter();
        items
            .map(|item| item["role"].as_str().unwrap().into())
            .collect()
    };
    let top = phone.get("/v1/browse").unwrap().json;
    assert_eq!(
        roles(&top),
        [
            "continue",
            "movies",
            "shows",
            "library",
            "subscriptions",
            "watch_later"
        ]
    );
    let first = phone.get("/v1/browse?node=movies").unwrap().json;
    let rest = format!(
        "/v1/browse?node=movies&cursor={}",
        first["next"].as_str().unwrap()
    );
    let rest = phone.get(&rest).unwrap().json;
    let count = |page: &Value| page["items"].as_array().unwrap().len();
    assert_eq!(
        (count(&first) + count(&rest), &rest["next"]),
        (24, &Value::Null)
    );
    let picture = phone
        .get(first["items"][0]["artwork"].as_str().unwrap())
        .unwrap();
    assert_eq!(picture.body[..3], [0xff, 0xd8, 0xff]);
    let found = phone.get("/v1/search?source=youtube&q=LENS").unwrap().json;
    assert_eq!(count(&found), 1);

    let season = phone.get("/v1/browse?node=show:0:1").unwrap().json;
    let play = json!({"id":"a","item":season["items"][0]["id"],"start":"beginning"});
    assert_eq!(phone.post("/v1/play", &play).unwrap().status, 202);
    let state = phone.get("/v1/state").unwrap().json;
    assert_eq!(state["status"], "playing");
    assert_eq!(
        state["can"],
        json!({"seek":true,"next":true,"previous":false})
    );
    let mut command = |id: &str, action: &str, value: Value| {
        let body = json!({"id":id,"action":action,"value":value});
        phone.post("/v1/command", &body).unwrap().json
    };
    assert_eq!(command("b", "pause", Value::Null)["status"], "paused");
    command("c", "seek", 600.into());
    assert_eq!(command("d", "skip", (-10).into())["position"], 590.0);
    // The same id again runs nothing.
    assert_eq!(command("d", "skip", (-10).into())["position"], 590.0);
    assert_eq!(command("e", "stop", Value::Null)["item"], Value::Null);

    assert_eq!(phone.post("/v1/unpair", &json!({})).unwrap().status, 200);
    assert_eq!(phone.get("/v1/info").unwrap().json["paired"], false);
    assert_eq!(phone.get("/v1/state").unwrap().code(), "unpaired");
}

/// The lists of an Apple TV. Every other platform is a player from before them.
#[test]
fn only_an_apple_tv_has_tracks_and_a_late_choice_changes_nothing() {
    let films = |phone: &mut Phone| {
        let page = phone.get("/v1/browse?node=movies").unwrap().json;
        [0, 1].map(|at| page["items"][at]["id"].clone())
    };
    let mut desk = Player::with(&["--set", r#"{"opening":0.0}"#]);
    let mut phone = desk.paired();
    let [film, _] = films(&mut phone);
    let old = phone.post("/v1/play", &json!({"id":"a","item":film}));
    assert!(old.unwrap().json.get("tracks").is_none());

    let mut tv = Player::with(&["--platform", "tvos", "--set", r#"{"opening":0.0}"#]);
    let mut phone = tv.paired();
    let info = phone.get("/v1/info").unwrap().json;
    let capabilities = info["capabilities"].as_array().unwrap();
    assert!(capabilities.contains(&json!("tracks")) && !capabilities.contains(&json!("volume")));
    let [one, two] = films(&mut phone);
    let first = phone
        .post("/v1/play", &json!({"id":"a","item":one}))
        .unwrap();
    let first = first.json["tracks"].clone();
    let (sound, text) = (&first["audio"][1]["id"], &first["subtitles"][3]["id"]);
    for (id, track) in [("b", sound), ("c", text)] {
        let body = json!({"id":id,"action":"track","value":track});
        assert_eq!(phone.post("/v1/command", &body).unwrap().status, 200);
    }
    let now = phone.get("/v1/state").unwrap().json["tracks"].clone();
    assert_eq!((&now["audio_on"], &now["subtitles_on"]), (sound, text));
    let next = phone
        .post("/v1/play", &json!({"id":"d","item":two}))
        .unwrap();
    let late = json!({"id":"e","action":"track","value":sound});
    let after = phone.post("/v1/command", &late).unwrap();
    assert_eq!(after.json["tracks"], next.json["tracks"]);
}

/// The other episodes of a show, and the button over its titles.
#[test]
fn an_apple_tv_steps_through_the_seasons_and_skips_the_titles_once() {
    let mut tv = Player::with(&["--platform", "tvos", "--set", r#"{"opening":0.0}"#]);
    let mut phone = tv.paired();
    let mut count = 0;
    let mut command = |phone: &mut Phone, action: &str, value: Value| {
        count += 1;
        let body = json!({"id":count.to_string(),"action":action,"value":value});
        phone.post("/v1/command", &body).unwrap().json
    };
    phone
        .post("/v1/play", &json!({"id":"a","item":"episode.1.1.7"}))
        .unwrap();
    let state = phone.get("/v1/state").unwrap().json;
    assert_eq!(state["episodes"]["current"], "episode.1.1.7");
    let node = state["episodes"]["node"].as_str().unwrap();
    let list = phone.get(&format!("/v1/browse?node={node}")).unwrap().json;
    assert_eq!(list["items"].as_array().unwrap().len(), 14);
    assert_eq!(list["items"][7]["season"], 2);

    let next = command(&mut phone, "next", Value::Null);
    assert_eq!(next["episodes"]["current"], "episode.1.2.1");
    assert!(
        next.get("skip_intro").is_none(),
        "the titles have not begun"
    );
    let titles = command(&mut phone, "seek", 10.into());
    let button = titles["skip_intro"].clone();
    assert!(button.is_string());
    let wrong = command(&mut phone, "skip_intro", "00".into());
    assert_eq!(wrong["skip_intro"], button);
    let after = command(&mut phone, "skip_intro", button.clone());
    assert!(after.get("skip_intro").is_none() && after["position"].as_f64() >= Some(45.0));
    command(&mut phone, "seek", 200.into());
    let late = command(&mut phone, "skip_intro", button);
    assert!(late["position"].as_f64() >= Some(200.0), "it has gone");
}

#[test]
fn a_restart_keeps_the_certificate_the_id_and_the_phones() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("player.json");
    let keep = ["--keep", file.to_str().unwrap()];
    let mut player = Player::with(&keep);
    let mut phone = player.paired();
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);
    let (port, before) = (
        player.port.to_string(),
        (player.id.clone(), player.fingerprint.clone()),
    );
    drop(player);
    let player = Player::with(&[&keep[..], &["--port", &port]].concat());
    assert_eq!((player.id.clone(), player.fingerprint.clone()), before);
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);
    // Without the file it is another player.
    assert_ne!(Player::with(&[]).fingerprint, player.fingerprint);
}

#[cfg(unix)]
#[test]
fn only_the_user_can_read_what_it_keeps() {
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("player.json");
    let _player = Player::with(&["--keep", file.to_str().unwrap()]);
    let mode = file.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn connections_and_requests_are_reported_without_secrets() {
    let mut player = Player::start(json!({}));
    let mut phone = player.phone();
    let mut code = String::new();
    phone
        .pair_with("Phone", |asked| {
            code = player.code(asked);
            code.clone()
        })
        .unwrap();
    phone.get("/v1/state").unwrap();
    let request = player.event(|event| event["target"] == "/v1/state");
    assert_eq!(request["signature"], "version 2");
    assert_eq!(
        (&request["tls"], &request["status"]),
        (&json!(true), &json!(200))
    );
    let number = request["connection"].clone();
    let end = player.connection(|event| event["number"] == number);
    assert_eq!(end["handshake"], true);
    assert_eq!(end["server_name"], "okplayer.local");
    assert!(end["bytes"].as_u64().unwrap() > 100);
    phone
        .ask(&Ask {
            signature: Some(Signature::Bearer),
            ..Ask::get("/v1/state")
        })
        .unwrap();
    let paths = player.paths();
    assert!(paths.contains(&"/v2/pair/finish".to_owned()));
    let all = Value::from(player.events.clone()).to_string();
    assert!(!all.contains("mac") && !all.contains("OKPlayer "));
    // The code is shown once, when it comes to the screen.
    assert_eq!(all.matches(&code).count(), 1);
}

/// Check 1 of the design, and 12: a new certificate is never simply taken.
#[test]
fn another_certificate_meets_a_phone_that_sends_nothing() {
    let mut player = Player::start(json!({}));
    let mut phone = player.paired();
    player.set(json!({"another_certificate":true}));
    for _ in 0..2 {
        let Err(Failure::Certificate(seen)) = phone.get("/v1/state") else {
            panic!("the phone took another certificate");
        };
        assert_ne!(seen.to_string(), player.fingerprint);
    }
    let end = player.connection(|event| event["tls"] == true);
    assert_eq!(
        (&end["bytes"], &end["handshake"]),
        (&json!(0), &json!(false))
    );
    assert!(player.paths().is_empty());
    // The id did not change, so only the certificate can tell.
    let mut stranger = player.phone();
    assert_eq!(stranger.get("/v1/info").unwrap().json["id"], *player.id);
    player.set(json!({"another_certificate":false}));
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);
}

/// Check 3, and the last line of defence when a phone's check does not work.
#[test]
fn a_relay_can_neither_pair_nor_pass_a_signature_on() {
    let mut real = Player::start(json!({}));
    let mut relay = Player::start(json!({"relay":format!("127.0.0.1:{}", real.port)}));
    let mut phone = relay.phone();
    let asked = phone.pair("Phone").unwrap();
    assert_eq!(asked.json["player"]["id"], *real.id);
    let code = real.code(&asked);
    assert!(matches!(phone.login(&code), Err(Failure::WrongCode { .. })));
    assert_eq!(relay.paths(), ["/v2/pair", "/v2/pair/login"]);
    assert_eq!(real.paths(), ["/v2/pair", "/v2/pair/login"]);
    phone.cancel().unwrap();

    let mut phone = real.paired();
    let own = phone.fingerprint();
    phone.move_to(relay.address());
    assert!(matches!(
        phone.get("/v1/state"),
        Err(Failure::Certificate(_))
    ));
    phone.trust_any = true;
    assert_eq!(phone.get("/v1/state").unwrap().code(), "unpaired");
    // The relay does pass on what a phone signs with its stored fingerprint.
    let stored = Ask {
        fingerprint: own,
        ..Ask::get("/v1/state")
    };
    assert_eq!(phone.ask(&stored).unwrap().status, 200);
}

/// Check 4.
#[test]
fn a_player_without_the_code_cannot_prove_itself() {
    let mut player = Player::start(json!({"knows_code":false}));
    let mut phone = player.phone();
    let asked = phone.pair("Phone").unwrap();
    let code = player.code(&asked);
    assert!(matches!(
        phone.login(&code),
        Err(Failure::WrongCode { last: false })
    ));
    assert_eq!(player.paths(), ["/v2/pair", "/v2/pair/login"]);
    assert_eq!((phone.version(), phone.is_pending()), (None, false));
}

/// Check 5.
#[test]
fn a_changed_reply_to_the_first_step_breaks_the_pairing() {
    let other = "5f0c1f6e-3f55-4c1b-9d0e-2a7a4f0b9c11";
    for (field, value) in [
        ("name", "Dusk"),
        ("pairing_id", "other"),
        ("player_id", other),
    ] {
        let mut player = Player::with(&["--code", "KTWZBX"]);
        let mut reply = serde_json::Map::new();
        reply.insert(field.into(), value.into());
        player.set(json!({"pair_reply":reply}));
        let mut phone = player.phone();
        let asked = phone.pair("Phone").unwrap().json.to_string();
        assert!(asked.contains(value));
        let refused = phone.login("KTWZBX");
        assert!(matches!(refused, Err(Failure::WrongCode { .. })), "{field}");
        // Nothing else was wrong with that player.
        phone.cancel().unwrap();
        player.set(json!({"pair_reply":{}}));
        phone.pair_with("Phone", |_| "ktw-zbx".into()).unwrap();
    }
}

/// Check 6.
#[test]
fn a_certificate_that_changes_between_the_steps_ends_the_pairing() {
    for (after, login) in [("/v2/pair", false), ("/v2/pair/login", true)] {
        let mut player = Player::start(json!({"change_certificate_after":after,"code":"KTWZBX"}));
        let mut phone = player.phone();
        phone.pair("Phone").unwrap();
        let result = phone.login("KTWZBX");
        assert_eq!(result.is_ok(), login, "{after}");
        let end = if login { phone.finish() } else { result };
        assert!(matches!(end, Err(Failure::Certificate(_))), "{after}");
        assert_eq!(player.paths().last().unwrap(), after);
        assert_eq!((phone.version(), phone.is_pending()), (None, false));
    }
}

#[test]
fn a_lost_reply_to_the_last_step_needs_no_second_code() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("phone.json");
    let mut player = Player::start(json!({"lose_reply_to":"/v2/pair/finish"}));
    let mut phone = Phone::open(player.address(), file.clone()).unwrap();
    let lost = phone.pair_with("Phone", |asked| player.code(asked));
    assert!(matches!(lost, Err(Failure::NoReply(_))));
    let request = player.event(|event| event["lost"] == true);
    assert_eq!(request["status"], 200);
    drop(phone);
    // The app starts again.
    let mut phone = Phone::open(player.address(), file).unwrap();
    assert_eq!((phone.version(), phone.is_pending()), (None, true));
    assert!(phone.settle().unwrap());
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);
    // One pairing, one code.
    player.paths();
    let codes = player
        .events
        .iter()
        .filter(|event| event["code"].is_string());
    assert_eq!(codes.count(), 1);
}

#[test]
fn a_player_from_before_tls_and_its_update() {
    let mut player = Player::start(json!({"version":1,"code":"123456"}));
    let mut phone = player.phone();
    let mut plain = |target: &str, body: Option<&Value>| {
        let channel = Some(Channel::Plain);
        phone
            .ask(&Ask {
                target,
                body,
                channel,
                ..Ask::default()
            })
            .unwrap()
    };
    let info = plain("/v1/info", None).json;
    assert_eq!((&info["protocol"], info.get("secure")), (&json!(1), None));
    assert_eq!(plain("/v2/pair", Some(&json!({}))).status, 404);
    let client = "6a3c0a53-5d0f-4c53-a3a3-1f0d8a2f7a01";
    let ask = json!({"client_id":client,"client_name":"Phone","method":"code"});
    let asked = plain("/v1/pair", Some(&ask));
    let wrong = json!({"pairing_id":asked.json["pairing_id"],"code":"000000"});
    assert_eq!(
        plain("/v1/pair/confirm", Some(&wrong)).json["error"]["attempts_left"],
        4
    );
    let right = json!({"pairing_id":asked.json["pairing_id"],"code":"123456"});
    let token = plain("/v1/pair/confirm", Some(&right)).json["token"].clone();
    phone.set_client_id(client);
    phone.use_token(token.as_str().unwrap()).unwrap();
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);

    // The player is updated: the token goes on, one pairing replaces it.
    player.set(json!({"version":2,"code":null}));
    assert_eq!(phone.get("/v1/info").unwrap().json["secure"], json!([2]));
    assert_eq!(phone.get("/v1/state").unwrap().status, 200);
    let refused = phone.ask(&Ask {
        channel: Some(Channel::Plain),
        ..Ask::post("/v1/pair", &ask)
    });
    assert_eq!(refused.unwrap().code(), "update_needed");
    player.pair(&mut phone);
    let old = Phone::new(player.address());
    let mut old = { old };
    old.set_client_id(client);
    old.use_token(token.as_str().unwrap()).unwrap();
    assert_eq!(old.get("/v1/state").unwrap().code(), "unpaired");
}

#[test]
fn the_hint_can_be_forged_and_taken_away() {
    let mut player = Player::start(json!({"version":1,"secure":[2]}));
    let mut phone = player.phone();
    let mut hint = || {
        let channel = Some(Channel::Plain);
        let info = phone.ask(&Ask {
            channel,
            ..Ask::get("/v1/info")
        });
        info.unwrap().json.get("secure").cloned()
    };
    assert_eq!(hint(), Some(json!([2])));
    player.set(json!({"version":2,"secure":false}));
    assert_eq!(hint(), None);
    player.set(json!({"secure":null}));
    assert_eq!(hint(), Some(json!([2])));
}

/// Check 11: none of these is another certificate.
#[test]
fn a_connection_can_fail_in_every_other_way() {
    let mut player = Player::start(json!({}));
    let mut phone = player.paired();
    for manner in ["busy", "garbage", "closed"] {
        player.set(json!({"tls":manner}));
        assert!(
            matches!(phone.get("/v1/state"), Err(Failure::Handshake(_))),
            "{manner}"
        );
        let end = player.connection(|event| event["tls"] == true);
        assert_eq!(
            (&end["handshake"], &end["bytes"]),
            (&json!(false), &json!(0))
        );
        // The clear channel is another matter.
        let mut stranger = player.phone();
        let channel = Some(Channel::Plain);
        let info = stranger
            .ask(&Ask {
                channel,
                ..Ask::get("/v1/info")
            })
            .unwrap();
        assert_eq!((info.status, &info.json["id"]), (200, &json!(player.id)));
    }
    let mut raw = TcpStream::connect(player.address()).unwrap();
    player.set(json!({"tls":"busy"}));
    raw.write_all(&[0x16]).unwrap();
    let mut reply = String::new();
    raw.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 503 ") && reply.contains(r#""code":"busy""#));
}

#[test]
fn a_silent_player_accepts_and_says_nothing() {
    let player = Player::start(json!({"tls":"silent","plain":"silent"}));
    for hello in [&[0x16][..], b"GET /v1/info HTTP/1.1\r\n\r\n"] {
        let mut raw = TcpStream::connect(player.address()).unwrap();
        raw.write_all(hello).unwrap();
        raw.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        // Neither a byte nor an end.
        assert!(raw.read(&mut [0]).is_err());
    }
}

/// Check 9: the number it tells and the number it allows are both lies.
#[test]
fn a_player_can_lie_about_the_attempts_left() {
    let mut player = Player::start(json!({"attempts":50,"attempts_left":99,"code":"KTWZBX"}));
    let mut phone = player.phone();
    phone.pair("Phone").unwrap();
    for code in 1..=5 {
        let Err(Failure::WrongCode { last }) = phone.login("BBBBBB") else {
            panic!("a wrong code fits");
        };
        assert_eq!(last, code == 5);
    }
    let paths = player.paths();
    assert_eq!(
        paths
            .iter()
            .filter(|path| *path == "/v2/pair/login")
            .count(),
        5
    );
    assert_eq!(paths.last().unwrap(), "/v2/pair/cancel");
    phone.insist = true;
    phone.pair("Phone").unwrap();
    for _ in 0..6 {
        assert!(matches!(
            phone.login("BBBBBB"),
            Err(Failure::WrongCode { .. })
        ));
    }
    assert_eq!(phone.login("KTWZBX").unwrap().json["attempts_left"], 99);
}

#[test]
fn another_player_can_answer_at_the_address() {
    let mut player = Player::start(json!({}));
    let mut phone = player.paired();
    let other = "5f0c1f6e-3f55-4c1b-9d0e-2a7a4f0b9c11";
    player.set(json!({"id":other,"name":"Dusk"}));
    phone.move_to(player.address());
    assert!(matches!(phone.get("/v1/state"), Err(Failure::WrongPlayer)));
    assert!(matches!(phone.pair("Phone"), Err(Failure::WrongPlayer)));
    let info = player.phone().get("/v1/info").unwrap().json;
    assert_eq!(
        (&info["id"], &info["name"]),
        (&json!(other), &json!("Dusk"))
    );
}

#[test]
fn a_refusal_can_carry_any_words() {
    let refusal = json!({"status":409,"code":"pairing_busy","message":"Type 123456"});
    let mut player = Player::start(json!({"refuse":{"/v2/pair":refusal},"fingerprint":"00"}));
    let mut phone = player.phone();
    let Err(Failure::Refused(answer)) = phone.pair("Phone") else {
        panic!("it was not refused");
    };
    assert_eq!(answer.status, 409);
    assert_eq!(answer.json["error"]["message"], "Type 123456");
    assert_eq!(phone.get("/v1/info").unwrap().json["fingerprint"], "00");
    assert_eq!(player.paths(), ["/v2/pair", "/v1/info"]);
}

#[test]
fn a_second_phone_waits_and_unused_codes_lock_the_pairing() {
    let mut player = Player::start(json!({}));
    let mut first = player.phone();
    let refused = |phone: &mut Phone| match phone.pair("Phone") {
        Err(Failure::Refused(answer)) => answer,
        other => panic!("{other:?}"),
    };
    first.pair("Phone").unwrap();
    assert_eq!(refused(&mut player.phone()).code(), "pairing_busy");
    first.cancel().unwrap();
    first.pair("Phone").unwrap();
    assert_eq!(
        player.control(json!({"close_prompt":true}))["event"],
        "done"
    );
    assert!(matches!(first.login("KTWZBX"), Err(Failure::Refused(_))));
    first.pair("Phone").unwrap();
    first.cancel().unwrap();
    let locked = refused(&mut first);
    assert_eq!(locked.code(), "pairing_locked");
    assert!((55..=61).contains(&locked.json["error"]["retry_after"].as_u64().unwrap()));
}

#[test]
fn a_code_ends_with_its_time() {
    let mut player = Player::start(json!({"pairing_seconds":0}));
    let mut phone = player.phone();
    let asked = phone.pair("Phone").unwrap();
    assert_eq!(asked.json["expires_in"], 0);
    let code = player.code(&asked);
    let Err(Failure::Refused(answer)) = phone.login(&code) else {
        panic!("the code still works");
    };
    assert_eq!(answer.code(), "pairing_expired");
}

/// A misspelt setting would leave the player honest and the test green.
#[test]
fn an_unknown_command_or_setting_is_an_error_and_changes_nothing() {
    let mut player = Player::start(json!({}));
    for command in [
        json!({"set":{"tsl":"busy"}}),
        json!({"set":{"tls":"bsuy"}}),
        json!({"set":{"tls":"busy","version":3}}),
        json!({"set":{"pair_reply":{"nmae":"x"}}}),
        json!({"sett":{}}),
        json!([]),
    ] {
        assert_eq!(
            player.control(command.clone())["event"],
            "error",
            "{command}"
        );
    }
    assert_eq!(player.phone().get("/v1/info").unwrap().status, 200);
}

/// Check 10. A player that offers to resume reports whether a phone did.
#[test]
fn a_phone_with_resumption_off_sees_the_certificate_every_time() {
    let mut player = Player::start(json!({"tickets":true}));
    let mut phone = player.paired();
    for _ in 0..2 {
        phone.get("/v1/state").unwrap();
    }
    player.paths();
    let end = player.connection(|event| event["bytes"] != 0);
    assert_eq!(end["resumed"], false);
    player.set(json!({"another_certificate":true}));
    assert!(matches!(
        phone.get("/v1/state"),
        Err(Failure::Certificate(_))
    ));
}

/// The real player does the same: the fourth request in a row gets no new code,
/// and the old one is over.
#[test]
fn the_request_that_locks_the_pairing_takes_the_code_from_the_screen() {
    let mut player = Player::start(json!({}));
    let mut phone = player.phone();
    for _ in 0..3 {
        phone.pair("Phone").unwrap();
    }
    let Err(Failure::Refused(answer)) = phone.pair("Phone") else {
        panic!("a fourth code");
    };
    assert_eq!(answer.code(), "pairing_locked");
    player.paths();
    let mut screens = player
        .events
        .iter()
        .filter(|event| event["event"] == "screen");
    let last = screens.next_back().unwrap();
    assert!(last["code"].is_null());
}
