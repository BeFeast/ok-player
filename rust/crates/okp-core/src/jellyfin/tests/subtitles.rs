use super::*;
use std::sync::mpsc;

const VERSION: &str = "edition-2";
const SRT: &str = "\u{feff}1\r\n00:00:01,100 --> 00:00:03,500\r\n<i>Привет</i>\r\n \t\r\n2\r\n00:00:04,000 --> 00:00:06,000\r\nשלום\r\n";

const ASS: &str = "[Script Info]\r\nTitle: x\r\n[Events]\r\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Hi\r\n";

fn replies() -> Vec<(u16, Vec<u8>, &'static str)> {
    let info = json!({"MediaSources":[
        {"Id":ID,"Container":"mkv","Protocol":"File","SupportsDirectPlay":true,
         "MediaStreams":[
            {"Type":"Subtitle","IsExternal":true,"Codec":"srt","Index":9,"Language":"eng"}
         ]},
        {"Id":VERSION,"Container":"mp4","Protocol":"File","SupportsDirectPlay":true,
         "MediaStreams":[
            {"Type":"Subtitle","IsExternal":true,"IsTextSubtitleStream":true,
             "Codec":"subrip","Index":0,"Language":"heb","DeliveryMethod":null,
             "Path":"private-path","DeliveryUrl":"https://different.example.org/private-token"},
            {"Type":"Subtitle","IsExternal":true,"Codec":"SRT","Index":1,"Language":"RUS",
             "IsForced":true,"IsHearingImpaired":false},
            {"Type":"Subtitle","IsExternal":true,"Codec":"srt","Index":7,"Language":"private-token",
             "IsForced":null,"IsHearingImpaired":true},
            {"Type":"Subtitle","IsExternal":false,"Codec":"srt","Index":2},
            {"Type":"Subtitle","IsExternal":true,"Codec":"pgssub","Index":3},
            {"Type":"Subtitle","IsExternal":true,"Codec":"srt","Index":4},
            {"Type":"Subtitle","IsExternal":false,"Codec":"srt","Index":4},
            {"Type":"Subtitle","IsExternal":true,"Codec":"srt","Index":5,"IsTextSubtitleStream":false},
            {"Type":"Audio","IsExternal":true,"Codec":"srt","Index":6},
            {"Type":"Subtitle","IsExternal":true,"Codec":"srt","Index":-1},
            {"Type":"Subtitle","IsExternal":true,"Codec":"srt","Index":2147483648_u64},
            {"Type":"Subtitle","IsExternal":true,"Codec":"srt"}
         ]}
    ]});
    vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, info.to_string().into_bytes(), ""),
        (206, vec![7], PROBE),
    ]
}

/// What an open film says of itself beside its tracks.
fn listed(tracks: &Value) -> Value {
    let edition = crate::jellyfin::viewing::digest(&format!("edition\0{VERSION}"));
    json!({"tracks":tracks,"item":ID,"edition":edition})
}

fn open(address: &str) -> (Jellyfin, String, DirectStream) {
    let mut client = signed_in(address);
    let reply = request(
        &mut client,
        json!({"action":"play","id":ID,"version":VERSION}),
    );
    let uri = reply["stream"].as_str().unwrap().to_owned();
    assert!(subtitles(&uri, None).is_none());
    assert!(subtitles(&uri, Some(0)).is_none());
    let reader = DirectStream::open(&uri).unwrap();
    (client, uri, reader)
}

/// The same words on the page of the film and in the menu of the player.
#[test]
fn the_page_names_the_subtitles_as_the_player_does() {
    let row = |index: i32, external: bool, more: Value| {
        let mut row = json!({"Type":"Subtitle","Index":index,"IsExternal":external,
            "Codec":"subrip","Language":"eng"});
        row.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        row
    };
    let mut info: Value = serde_json::from_slice(&playback_info(VERSION)).unwrap();
    info["MediaSources"][0]["MediaStreams"] = json!([
        row(
            0,
            true,
            json!({"Path":"/films/Secret (2020)/Secret (2020).en.srt"})
        ),
        row(1, true, json!({"IsHearingImpaired":true})),
        row(2, true, json!({"IsForced":true})),
        // Titles that are not for the viewer, and one that is.
        row(
            3,
            true,
            json!({"Path":"/films/Secret.srt","Title":"Secret"})
        ),
        row(4, true, json!({"Title":"/films/other.srt"})),
        row(5, true, json!({"Title":"Commentary"})),
        row(6, false, json!({"Codec":"PGSSUB"})),
        row(7, false, json!({"Codec":"ass","Title":"English SDH"})),
    ]);
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, info.to_string().into_bytes(), ""),
        super::focus::page(json!([super::focus::film()])),
    ]);
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"details","id":ID}));
    let rows = reply["versions"][0]["subtitles"].as_array().unwrap();
    let labels: Vec<_> = rows
        .iter()
        .map(|it| it["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        [
            "English · #0",
            "English · SDH",
            "English · Forced",
            "English · #3",
            "English · #4",
            "English · Commentary",
            "English · PGS",
            "English · SDH · ASS",
        ]
    );
    let streams = &info["MediaSources"][0]["MediaStreams"];
    let listed = crate::jellyfin::subtitles::tracks(streams);
    let names: Vec<_> = listed.iter().map(|track| track.name.as_str()).collect();
    assert_eq!(names, labels[..6]);
    calls.join().unwrap();
}

/// The player counts the tracks inside the film, and the page has the numbers of the server.
#[test]
fn the_menu_has_the_words_of_the_page_for_the_tracks_inside() {
    let row = |index: i32, external: bool, language: &str, more: Value| {
        let mut row = json!({"Type":"Subtitle","Index":index,"IsExternal":external,
            "IsTextSubtitleStream":true,"Codec":"subrip","Language":language});
        row.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        row
    };
    let mut info: Value = serde_json::from_slice(&playback_info(VERSION)).unwrap();
    info["MediaSources"][0]["MediaStreams"] = json!([
        row(0, true, "eng", json!({"IsHearingImpaired":true})),
        {"Type":"Video","Index":1,"Codec":"h264"},
        // Not in the order of the file.
        row(5, false, "ger", json!({"Codec":"PGSSUB","IsDefault":true})),
        row(3, false, "eng", json!({"IsHearingImpaired":true})),
        row(4, false, "eng", json!({"Title":"Full"})),
    ]);
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, info.to_string().into_bytes(), ""),
        (206, vec![7], PROBE),
    ]);
    let (_client, uri, reader) = open(&address);
    let labels = |tracks: &[(i64, Option<&str>)]| {
        let mut labels: Vec<_> = inside_subtitle_labels(&uri, tracks).into_iter().collect();
        labels.sort();
        labels
    };
    let named = [
        (1, "English · SDH".to_owned()),
        (2, "English".to_owned()),
        (3, "Deutsch · PGS".to_owned()),
    ];
    assert_eq!(
        labels(&[(1, Some("eng")), (2, Some("en")), (3, Some("deu"))]),
        named
    );
    assert_eq!(labels(&[(3, None), (1, None), (2, None)]), named);
    // Another number of tracks, or another language at one place: the file is not as the server says.
    assert_eq!(labels(&[(1, Some("eng")), (2, Some("eng"))]), []);
    assert_eq!(
        labels(&[(1, Some("eng")), (2, Some("ger")), (3, Some("eng"))]),
        []
    );
    assert!(inside_subtitle_labels("/films/film.mkv", &[(1, Some("eng"))]).is_empty());
    drop(reader);
    assert_eq!(labels(&[(1, None), (2, None), (3, None)]), []);
    calls.join().unwrap();
}

#[test]
fn empty_track_lists_are_distinct_from_invalid_or_closed_sources() {
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info("."), ""),
        (200, playback_info(".."), ""),
        (200, playback_info(VERSION), ""),
        (206, vec![7], PROBE),
    ]);
    let mut client = signed_in(&address);
    let play = json!({"action":"play","id":ID});
    for _ in 0..2 {
        assert!(request(&mut client, play.clone())["error"].is_string());
    }
    let reply = request(&mut client, play);
    let uri = reply["stream"].as_str().unwrap();
    let reader = DirectStream::open(uri).unwrap();
    assert_eq!(subtitles(uri, None).unwrap(), listed(&json!([])));
    assert!(subtitles(uri, Some(0)).is_none());
    drop(reader);
    assert!(subtitles(uri, None).is_none());
    calls.join().unwrap();
}

#[test]
fn lists_only_the_selected_editions_sidecars_and_fetches_by_stream_index() {
    let mut responses = replies();
    responses.extend([
        (200, SRT.as_bytes().to_vec(), ""),
        (200, SRT.as_bytes().to_vec(), ""),
        (204, vec![], ""),
    ]);
    let (address, calls) = serve_with_headers(responses);
    let (mut client, uri, _reader) = open(&address);
    let expected = listed(&json!([
        {"index":0,"language":"heb","name":"עברית"},
        {"index":1,"language":"rus","name":"Русский · Forced","forced":true},
        {"index":7,"language":"und","name":"Track 7 · SDH","hearingImpaired":true}
    ]));
    assert_eq!(subtitles(&uri, None).unwrap(), expected);
    for i in [-1, 2, 3, 4, 5, 6, 9, i32::MAX] {
        assert!(subtitles(&uri, Some(i)).is_none());
    }
    for i in [0, 7] {
        assert_eq!(subtitles(&uri, Some(i)).unwrap(), json!({"srt": SRT}));
    }
    assert_eq!(request(&mut client, json!({"action":"logout"})), json!({}));
    assert!(subtitles(&uri, None).is_none());
    assert!(subtitles(&uri, Some(1)).is_none());
    let calls = calls.join().unwrap();
    for (call, index) in calls[4..6].iter().zip([0, 7]) {
        assert_eq!(
            call.line.split_whitespace().nth(1).unwrap(),
            format!("/jf/Videos/{ID}/{VERSION}/Subtitles/{index}/0/Stream.srt")
        );
        assert!(call.line.starts_with("GET "));
        assert_eq!(call.auth, calls[3].auth);
        assert!(call.auth.contains("private-token"));
        assert!(call.range.is_empty());
    }
    assert!(calls[6].line.starts_with("POST /jf/Sessions/Logout "));
}

#[test]
fn webvtt_comes_as_srt_and_ass_as_written_only_for_an_engine_that_draws_it() {
    let info = json!({"MediaSources":[{"Id":VERSION,"Container":"mkv","Protocol":"File",
    "SupportsDirectPlay":true,"MediaStreams":[
        {"Type":"Subtitle","IsExternal":true,"Codec":"webvtt","Index":0,"Language":"eng"},
        {"Type":"Subtitle","IsExternal":true,"Codec":"ass","Index":1,"Language":"jpn"},
        {"Type":"Subtitle","IsExternal":true,"Codec":"PGSSUB","Index":2,"Language":"fre"}
    ]}]});
    let text = |text: &str| (200, text.as_bytes().to_vec(), "");
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, info.to_string().into_bytes(), ""),
        (206, vec![7], PROBE),
        text(SRT),
        text(SRT),
        text(ASS),
        text("<html>no</html>"),
        text(SRT),
        text("<html>no</html>"),
        text(SRT),
    ]);
    let (_client, uri, _reader) = open(&address);
    let tracks = json!([{"index":0,"language":"eng","name":"English"},
        {"index":1,"language":"jpn","name":"日本語"}]);
    assert_eq!(subtitles(&uri, None).unwrap(), listed(&tracks));
    use crate::jellyfin::subtitles::subtitle_as_written as as_written;
    assert_eq!(as_written(&uri, None).unwrap(), listed(&tracks));
    assert_eq!(as_written(&uri, Some(0)).unwrap(), json!({"srt": SRT}));
    assert_eq!(subtitles(&uri, Some(1)).unwrap(), json!({"srt": SRT}));
    assert_eq!(as_written(&uri, Some(1)).unwrap(), json!({"ass": ASS}));
    // An answer that is no script: the text is better than nothing.
    assert_eq!(as_written(&uri, Some(1)).unwrap(), json!({"srt": SRT}));
    // The reader was stopped meanwhile, for a private session: nothing more is asked for.
    let stopped = crate::jellyfin::subtitles::subtitle_as_written_while(&uri, Some(1), &|| false);
    assert_eq!(stopped, None);
    // So the last answer of the server is still there.
    assert_eq!(as_written(&uri, Some(0)).unwrap(), json!({"srt": SRT}));
    let formats: Vec<_> = calls.join().unwrap()[4..]
        .iter()
        .map(|call| {
            call.line
                .split_whitespace()
                .nth(1)
                .unwrap()
                .rsplit('/')
                .take(3)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    assert_eq!(
        formats,
        [
            "Stream.srt 0 0",
            "Stream.srt 0 1",
            "Stream.ass 0 1",
            "Stream.ass 0 1",
            "Stream.srt 0 1",
            "Stream.ass 0 1",
            "Stream.srt 0 0"
        ]
    );
}

/// The player is told whose choice its first subtitle is, for a film opened
/// from its page and for one that waited as the next.
#[test]
fn the_choice_on_the_page_reaches_its_own_film_also_as_the_next_one() {
    let streams = json!([
        {"Type":"Subtitle","IsExternal":true,"Codec":"srt","Index":0,"Language":"rus"},
        {"Type":"Video","Codec":"h264","Index":1},
        {"Type":"Subtitle","IsExternal":false,"Codec":"subrip","Index":2,"Language":"eng"},
        {"Type":"Subtitle","IsExternal":false,"Codec":"subrip","Index":3,"Language":"heb"},
    ]);
    let info = json!({"MediaSources":[{"Id":VERSION,"Container":"mkv","Protocol":"File",
        "SupportsDirectPlay":true,"MediaStreams":streams}]});
    let info = || (200, info.to_string().into_bytes(), "");
    for (index, sidecar) in [
        (None, false),
        (Some(-1), false),
        (Some(3), false),
        (Some(0), true),
    ] {
        for next in [false, true] {
            let mut responses = vec![
                (200, LOGIN.as_bytes().to_vec(), ""),
                (200, item_page(), ""),
                info(),
                focus::page(json!([focus::film()])),
            ];
            responses.push(info());
            if sidecar {
                responses.push((200, SRT.as_bytes().to_vec(), ""));
            }
            responses.push((206, vec![7], PROBE));
            let (address, calls) = serve_with_headers(responses);
            let mut client = signed_in(&address);
            let details = request(&mut client, json!({"action":"details","id":ID}));
            let revision = &details["versions"][0]["revision"];
            let selection = json!({"revision":revision,"subtitle":index});
            let mut ask = json!({"action":"play","id":ID,"version":VERSION,"selection":selection});
            if next {
                ask["action"] = "enqueue".into();
                let queued = request(&mut client, ask);
                assert!(queued["error"].is_null(), "{queued}");
                ask = json!({"action":"playqueued","id":ID});
            }
            let reply = request(&mut client, ask);
            let uri = reply["stream"]
                .as_str()
                .unwrap_or_else(|| panic!("{reply}"));
            let reader = DirectStream::open(uri).unwrap();
            let listed = subtitles(uri, None).unwrap();
            let chosen = &listed["chosen"];
            match index {
                None => assert!(chosen.is_null()),
                Some(-1) => assert_eq!(*chosen, json!({"off":{}})),
                Some(3) => assert_eq!(*chosen, json!({"track":{"id":2}})),
                _ => {
                    assert_eq!(chosen["file"]["index"], 0);
                    assert_eq!(chosen["file"]["language"], "rus");
                    let path = chosen["file"]["path"].as_str().unwrap();
                    use crate::jellyfin::page_subtitle_language;
                    assert_eq!(page_subtitle_language(path), Some("rus"));
                    assert_eq!(page_subtitle_language("/films/Film.rus.srt"), None);
                    assert_eq!(std::fs::read(path).unwrap(), SRT.as_bytes());
                    assert_eq!(listed["tracks"], json!([]), "the player has it already");
                }
            }
            drop(reader);
            calls.join().unwrap();
        }
    }
}

#[test]
fn styled_page_subtitle_keeps_layout_and_falls_back_to_subrip() {
    for (codec, fallback) in [("ass", false), ("ssa", true)] {
        let info = json!({"MediaSources":[{"Id":VERSION,"Container":"mkv","Protocol":"File",
        "SupportsDirectPlay":true,"MediaStreams":[
            {"Type":"Video","Codec":"h264","Index":1},
            {"Type":"Subtitle","IsExternal":true,"Codec":codec,"Index":0,"Language":"rus"}
        ]}]});
        let info = || (200, info.to_string().into_bytes(), "");
        let mut replies = vec![
            (200, LOGIN.as_bytes().to_vec(), ""),
            (200, item_page(), ""),
            info(),
            focus::page(json!([focus::film()])),
            info(),
        ];
        if fallback {
            replies.push((200, b"bad script".to_vec(), ""));
        }
        let text = if fallback { SRT } else { ASS };
        replies.push((200, text.as_bytes().to_vec(), ""));
        replies.push((206, vec![7], PROBE));
        let (address, calls) = serve_with_headers(replies);
        let mut client = signed_in(&address);
        let details = request(&mut client, json!({"action":"details","id":ID}));
        let revision = &details["versions"][0]["revision"];
        let reply = request(
            &mut client,
            json!({"action":"play","id":ID,"version":VERSION,
            "selection":{"revision":revision,"subtitle":0}}),
        );
        let uri = reply["stream"].as_str().expect("film");
        let _reader = DirectStream::open(uri).unwrap();
        let listed = subtitles(uri, None).unwrap();
        let path = listed["chosen"]["file"]["path"]
            .as_str()
            .expect("page file");
        assert_eq!(page_subtitle_language(path), Some("rus"));
        assert!(path.ends_with(if fallback { ".srt" } else { ".ass" }));
        assert_eq!(std::fs::read(path).unwrap(), text.as_bytes());
        let calls = calls.join().unwrap();
        assert!(calls[5].line.contains("Stream.ass"));
        if fallback {
            assert!(calls[6].line.contains("Stream.srt"));
        }
    }
}

#[test]
fn rejects_invalid_and_partial_srt_and_stops_listing_after_revocation() {
    let mut responses = replies();
    let mut large = SRT.as_bytes().to_vec();
    large.resize(2 * 1024 * 1024 + 1, b' ');
    let invalid = [
        (200, vec![0xff], ""),
        (200, format!("{SRT}\0").into_bytes(), ""),
        (200, format!("<html>\n\n{SRT}").into_bytes(), ""),
        (200, b"1\n00:00:04,000 --> 00:00:03,000\nOops".to_vec(), ""),
        (200, large, ""),
        (206, SRT.as_bytes().to_vec(), ""),
        (307, vec![], ""),
        (401, b"private-token".to_vec(), ""),
    ];
    let count = invalid.len();
    responses.extend(invalid);
    let (address, calls) = serve_with_headers(responses);
    let (_client, uri, _reader) = open(&address);
    for _ in 0..count {
        assert!(subtitles(&uri, Some(1)).is_none());
    }
    assert!(subtitles(&uri, None).is_none());
    assert!(subtitles(&uri, Some(0)).is_none());
    assert_eq!(calls.join().unwrap().len(), 4 + count);
}

/// Between two good cues: one without text, one that ends before it begins, one with an empty
/// line inside, and rubbish.
const DAMAGED: &str = "1\n00:00:01,000 --> 00:00:02,000\nПервая\n\n2\n00:00:02,100 --> 00:00:02,200\n\n3\n00:00:02,500 --> 00:00:02,300\nНазад\n\n4\n00:00:03,000 --> 00:00:04,000\n- Да.\n\n- Нет.\n\nreklama\n\n5\n00:00:05,000 --> 00:00:06,000\nПоследняя\n";

#[test]
fn a_damaged_cue_costs_itself_and_not_the_file_nor_the_film() {
    use crate::jellyfin::subtitles::valid_srt;
    assert!(valid_srt(DAMAGED));
    assert!(valid_srt(&DAMAGED.replace('\n', "\r")));
    assert!(valid_srt(&format!("\u{feff}\n{DAMAGED}")));
    for refused in [
        "",
        "1\n00:00:01,000 --> 00:00:02,000\n",
        "1\n00:00:04,000 --> 00:00:03,000\nOops",
        "<html><body>1</body></html>",
        "Sorry\n\n1\n00:00:01,000 --> 00:00:02,000\nText",
        "{\"error\":\"00:00:01,000 --> 00:00:02,000\"}",
    ] {
        assert!(!valid_srt(refused), "{refused:?}");
    }

    let mut responses = replies();
    responses.push((200, DAMAGED.as_bytes().to_vec(), ""));
    let (address, calls) = serve_with_headers(responses);
    let (_client, uri, _reader) = open(&address);
    let shown = DAMAGED.replace("3\n00:00:02,500 --> 00:00:02,300\nНазад\n\n", "");
    assert_eq!(subtitles(&uri, Some(1)).unwrap(), json!({"srt": shown}));
    calls.join().unwrap();

    // Chosen on the page: a damaged file plays, and one that cannot be read leaves the film alone.
    let info = json!({"MediaSources":[{"Id":VERSION,"Container":"mkv","Protocol":"File",
        "SupportsDirectPlay":true,"MediaStreams":[
            {"Type":"Subtitle","IsExternal":true,"Codec":"srt","Index":0,"Language":"rus"}]}]});
    let info = || (200, info.to_string().into_bytes(), "");
    // An account that is signed out is another matter.
    for (answer, readable) in [
        ((401, vec![], ""), None),
        ((200, DAMAGED.as_bytes().to_vec(), ""), Some(true)),
        ((200, b"<html>Error</html>".to_vec(), ""), Some(false)),
        ((404, vec![], ""), Some(false)),
    ] {
        let mut responses = vec![
            (200, LOGIN.as_bytes().to_vec(), ""),
            (200, item_page(), ""),
            info(),
            focus::page(json!([focus::film()])),
            info(),
            answer,
        ];
        responses.extend(readable.map(|_| (206, vec![7], PROBE)));
        let (address, calls) = serve_with_headers(responses);
        let mut client = signed_in(&address);
        let details = request(&mut client, json!({"action":"details","id":ID}));
        let selection = json!({"revision":details["versions"][0]["revision"],"subtitle":0});
        let ask = json!({"action":"play","id":ID,"version":VERSION,"selection":selection});
        let reply = request(&mut client, ask);
        let Some(readable) = readable else {
            assert_eq!(reply["expired"], true, "{reply}");
            calls.join().unwrap();
            continue;
        };
        let uri = reply["stream"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}"));
        let _reader = DirectStream::open(uri).unwrap();
        let listed = subtitles(uri, None).unwrap();
        let missing = json!({"missing":{"index":0,"language":"rus"}});
        assert_eq!(listed["chosen"] == missing, !readable, "{listed}");
        assert_eq!(
            listed["tracks"].as_array().unwrap().len(),
            usize::from(!readable)
        );
        calls.join().unwrap();
    }
}

#[test]
fn discards_in_flight_text_after_reader_or_client_is_dropped() {
    for close_reader in [true, false] {
        let mut responses = replies();
        responses.push((200, SRT.as_bytes().to_vec(), ""));
        let (pending, started) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let (address, calls) = serve_with_hook(responses, move |req| {
            if req.line.contains("/Subtitles/") {
                pending.send(()).unwrap();
                paused.recv_timeout(Duration::from_secs(5)).unwrap();
            }
        });
        let (client, uri, reader) = open(&address);
        thread::scope(|scope| {
            let fetch = scope.spawn(|| subtitles(&uri, Some(1)));
            started.recv_timeout(Duration::from_secs(5)).unwrap();
            if close_reader {
                drop(reader);
            } else {
                drop(client);
            }
            assert!(subtitles(&uri, None).is_none());
            resume.send(()).unwrap();
            assert!(fetch.join().unwrap().is_none());
        });
        calls.join().unwrap();
    }
}

#[test]
fn a_late_subtitle_response_cannot_follow_a_reopened_playlist_row() {
    use crate::jellyfin::subtitles::{SubtitleLease, subtitle_source};

    for status in [200, 403] {
        let mut responses = replies();
        responses.push((status, SRT.as_bytes().to_vec(), ""));
        let (pending, started) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let (address, calls) = serve_with_hook(responses, move |req| {
            if req.line.contains("/Subtitles/") {
                pending.send(()).unwrap();
                paused.recv_timeout(Duration::from_secs(5)).unwrap();
            }
        });
        let (_client, uri, reader) = open(&address);
        thread::scope(|scope| {
            let fetch = scope.spawn(|| subtitles(&uri, Some(1)));
            started.recv_timeout(Duration::from_secs(5)).unwrap();
            let (server, item) = subtitle_source(&uri).unwrap();
            drop(reader);
            let next = SubtitleLease::register(
                &uri,
                Arc::downgrade(&server),
                item,
                VERSION,
                None,
                Default::default(),
                None,
            );
            resume.send(()).unwrap();
            assert!(fetch.join().unwrap().is_none());
            assert_eq!(subtitles(&uri, None), Some(listed(&json!([]))));
            drop(next);
            assert!(subtitles(&uri, None).is_none());
        });
        calls.join().unwrap();
    }
}

const ADTS: &str = "Content-Type: audio/aac\r\n";

fn audio_replies() -> Vec<(u16, Vec<u8>, &'static str)> {
    vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info(VERSION), ""),
        (206, vec![7], PROBE),
    ]
}

#[test]
fn audio_requests_are_edition_bound_authenticated_and_require_download_permission() {
    use crate::jellyfin::subtitles::open_audio;
    let mut entries = audio_replies();
    entries.extend([
        (403, vec![], ""),
        (206, vec![7], "Content-Range: bytes 0-0/42\r\n"),
        (206, vec![7], PROBE),
        (200, vec![42], ADTS),
    ]);
    let (address, calls) = serve_with_headers(entries);
    let (_client, uri, reader) = open(&address);
    assert!(has_subtitle_audio(&uri));
    assert!(matches!(open_audio(&uri, 0),Err(reason) if reason.contains("permission")));
    assert!(matches!(open_audio(&uri, 0),Err(reason) if reason.contains("changed")));
    let mut audio = open_audio(&uri, 12_000_000).unwrap();
    let mut byte = [0];
    audio.read_exact(&mut byte).unwrap();
    assert_eq!(byte, [42]);
    drop(reader);
    assert!(!has_subtitle_audio(&uri));
    assert!(open_audio(&uri, 0).is_err());
    let calls = calls.join().unwrap();
    for request in &calls[4..7] {
        assert_eq!(request.range, "bytes=0-0");
        assert!(
            request
                .line
                .starts_with(&format!("GET /jf/Items/{ID}/Download "))
        );
    }
    let audio = &calls[7];
    assert_eq!(audio.auth, calls[3].auth);
    assert!(audio.auth.contains("private-token"));
    assert!(!audio.line.contains("private-token"));
    assert!(audio.range.is_empty());
    assert!(
        audio
            .line
            .starts_with(&format!("GET /jf/Audio/{ID}/stream.aac?"))
    );
    for query in [
        "mediaSourceId=edition-2",
        "static=false",
        "audioCodec=aac",
        "audioSampleRate=24000",
        "maxAudioChannels=1",
        "allowAudioStreamCopy=false",
        "startTimeTicks=12000000",
    ] {
        assert!(audio.line.contains(query));
    }
}

#[test]
fn audio_extractions_have_independent_play_sessions_even_on_retry() {
    use crate::jellyfin::subtitles::open_audio;
    let starts = [10_000_000_u64, 70_000_000, 70_000_000];
    let mut entries = audio_replies();
    for _ in starts {
        entries.extend([(206, vec![7], PROBE), (200, vec![42], ADTS)]);
    }
    let (address, calls) = serve_with_headers(entries);
    let (_client, uri, _reader) = open(&address);
    for start in starts {
        open_audio(&uri, start)
            .unwrap()
            .read_exact(&mut [0])
            .unwrap();
    }
    let calls = calls.join().unwrap();
    let mut sessions = std::collections::HashSet::new();
    for (request, start) in calls[5..].iter().step_by(2).zip(starts) {
        let target = request.line.split_whitespace().nth(1).unwrap();
        let query = target.split_once('?').unwrap().1;
        let expected_start = format!("startTimeTicks={start}");
        assert!(query.split('&').any(|q| q == expected_start));
        let ids: Vec<_> = query
            .split('&')
            .filter_map(|q| q.strip_prefix("playSessionId="))
            .collect();
        assert_eq!(ids.len(), 1);
        let id = Uuid::parse_str(ids[0]).unwrap();
        assert_eq!(id.get_version_num(), 4);
        assert!(
            sessions.insert(id),
            "extractions must never reuse a server transcode"
        );
    }
    assert_eq!(sessions.len(), starts.len());
}

#[test]
fn audio_refuses_other_cuts_redirects_partial_and_non_audio_responses() {
    use crate::jellyfin::subtitles::open_audio;
    let (address, calls) = serve_with_headers(replies());
    let (_client, uri, _reader) = open(&address);
    assert!(!has_subtitle_audio(&uri));
    assert!(open_audio(&uri, 0).is_err());
    calls.join().unwrap();

    let mut entries = audio_replies();
    for reply in [
        (307, vec![], ADTS),
        (206, vec![0], ADTS),
        (200, vec![0], "Content-Type: video/mp4\r\n"),
    ] {
        entries.extend([(206, vec![7], PROBE), reply]);
    }
    let (address, calls) = serve_with_headers(entries);
    let (client, uri, _reader) = open(&address);
    for _ in 0..3 {
        assert!(open_audio(&uri, 0).is_err());
    }
    drop(client);
    assert!(!has_subtitle_audio(&uri));
    assert!(open_audio(&uri, 0).is_err());
    calls.join().unwrap();
}

#[test]
#[ignore = "requires FFmpeg with lavfi and AAC"]
fn real_ffmpeg_subtitle_audio_is_private_bounded_audio_only_and_ephemeral() {
    use std::process::Command;
    let ffmpeg = crate::clip_export::discover_ffmpeg(&Default::default()).unwrap();
    let adts = Command::new(&ffmpeg)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=8:sample_rate=24000",
            "-ac",
            "1",
            "-c:a",
            "aac",
            "-b:a",
            "64000",
            "-f",
            "adts",
            "-",
        ])
        .output()
        .unwrap();
    assert!(adts.status.success());
    let mut entries = audio_replies();
    entries.extend([(206, vec![7], PROBE), (200, adts.stdout, ADTS)]);
    let (address, calls) = serve_with_headers(entries);
    let (_client, uri, _reader) = open(&address);
    let output = subtitle_audio(&uri, 15.0, 17.0).unwrap();
    calls.join().unwrap();
    let path = output.to_path_buf();
    assert_eq!(path.extension().unwrap(), "m4a");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    let decoded = Command::new(ffmpeg)
        .args(["-v", "error", "-xerror", "-i"])
        .arg(&path)
        .args(["-map", "0:a:0", "-f", "s16le", "-"])
        .output()
        .unwrap();
    assert!(decoded.status.success());
    let seconds = decoded.stdout.len() as f64 / (2.0 * 24_000.0);
    assert!((1.9..=2.0).contains(&seconds), "audio duration {seconds}");
    drop(output);
    assert!(!path.exists());
}
