use super::*;

const ACTOR: &str = "00000000000000000000000000000040";
const EDITION: &str = "00000000000000000000000000000041";

pub(super) fn page(items: Value) -> (u16, Vec<u8>, &'static str) {
    let total = items.as_array().unwrap().len();
    let body = json!({"TotalRecordCount":total,"Items":items});
    (200, body.to_string().into_bytes(), "")
}

pub(super) fn film() -> Value {
    json!({
        "Id":ID, "Type":"Movie", "Name":"A Night at Sea", "Path":"private-path",
        "RunTimeTicks":100_000_000, "People":[
            {"Type":"Director","Id":EDITION,"Name":"Other"},
            {"Type":"Actor","Name":" "},
            {"Type":"Actor","Name":"Guest","Role":"","Id":"bad-id"},
            {"Type":"Actor","Name":"Ada","Role":"Pilot","Id":ACTOR,
                "PrimaryImageTag":"private-tag"}
        ],
        "Chapters":[
            {"Name":"Approach","StartPositionTicks":52_500_000},
            {"Name":"Departure","StartPositionTicks":0,"ImageTag":"private-tag"},
            {"Name":"Duplicate","StartPositionTicks":0},
            {"Name":"Negative","StartPositionTicks":-100},
            {"Name":"Beyond end","StartPositionTicks":100_000_000},
            {"StartPositionTicks":1_000_000}
        ]
    })
}

fn start(
    replies: Vec<(u16, Vec<u8>, &'static str)>,
) -> (
    Jellyfin,
    String,
    DirectStream,
    thread::JoinHandle<Vec<Request>>,
) {
    let mut responses = vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info(EDITION), ""),
        (206, vec![7], PROBE),
    ];
    responses.extend(replies);
    let (address, calls) = serve_with_headers(responses);
    let mut client = signed_in(&address);
    let play = request(&mut client, json!({"action":"play","id":ID}));
    let uri = play["stream"].as_str().unwrap().to_owned();
    assert!(focus(&uri, None).is_none());
    let stream = DirectStream::open(&uri).unwrap();
    (client, uri, stream, calls)
}

#[test]
fn focus_uses_the_displayed_cast_index_without_reopening_or_rescanning() {
    let other = json!({"Id":EDITION,"Type":"Movie","Name":"Sky","ProductionYear":2018,
                       "Path":"private-path"});
    let (mut client, uri, _reader, calls) = start(vec![
        page(json!([{"Id":EDITION,"Type":"Movie","Name":"Wrong"}, film()])),
        page(json!([film(),other,other,
            {"Id":ACTOR,"Type":"Movie","Name":"Hidden","Tags":["Adult"]},
            {"Id":ACTOR,"Type":"Episode","Name":"Title"},
            {"Id":"bad-id","Type":"Movie","Name":"Bad"}
        ])),
        (204, vec![], ""),
    ]);
    let mut expected = json!({
        "title":"A Night at Sea",
        "cast":[{"name":"Guest","role":null},{"name":"Ada","role":"Pilot"}],
        "chapters":[{"name":"Departure","startSeconds":0.0},{"name":"Approach","startSeconds":5.25}],
        "otherMovies":[]
    });
    assert_eq!(focus(&uri, None).unwrap(), expected);
    assert_eq!(focus(&uri, Some(0)).unwrap(), expected);
    assert!(focus(&uri, Some(2)).is_none());
    expected["otherMovies"] = json!([{"title":"Sky","year":2018}]);
    assert_eq!(focus(&uri, Some(1)).unwrap(), expected);
    assert_eq!(focus(&uri, Some(1)).unwrap(), expected);
    assert_eq!(focus(&uri, None).unwrap()["otherMovies"], json!([]));
    assert_eq!(request(&mut client, json!({"action":"logout"})), json!({}));
    assert!(focus(&uri, Some(1)).is_none());
    let calls = calls.join().unwrap();
    assert!(
        calls[4]
            .line
            .starts_with(&format!("GET /jf/Items?ids={ID}&fields=People"))
    );
    assert!(calls[4].line.contains("Chapters"));
    assert!(
        calls[5]
            .line
            .starts_with(&format!("GET /jf/Items?personIds={ACTOR}&"))
    );
    for query in [
        "personTypes=Actor",
        "includeItemTypes=Movie",
        "CustomRating",
    ] {
        assert!(calls[5].line.contains(query));
    }
    for call in &calls[4..6] {
        assert!(call.range.is_empty());
        assert!(call.auth.contains("private-token"));
        assert!(!call.line.contains("private-token"));
    }
    assert!(calls[6].line.starts_with("POST /jf/Sessions/Logout "));
}

#[test]
fn alternate_cut_skips_parent_chapters_and_the_reader_owns_the_cache() {
    let info = json!({"MediaSources":[
        {"Id":ID,"Protocol":"File","SupportsDirectPlay":true,"Container":"mkv"},
        {"Id":EDITION,"Protocol":"File","SupportsDirectPlay":true,"Container":"mp4"}
    ]});
    let mut row = film();
    row["People"] = json!(
        (1..=12)
            .map(|n| json!({"Name":format!("Actor {n}"),"Type":"Actor"}))
            .collect::<Vec<_>>()
    );
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, info.to_string().into_bytes(), ""),
        (206, vec![7], PROBE),
        page(json!([row])),
    ]);
    let mut client = signed_in(&address);
    let play = request(
        &mut client,
        json!({"action":"play","id":ID,"version":EDITION}),
    );
    let uri = play["stream"].as_str().unwrap();
    let reader = DirectStream::open(uri).unwrap();
    let details = focus(uri, None).unwrap();
    assert_eq!(details["chapters"], json!([]));
    assert_eq!(details["cast"].as_array().unwrap().len(), 10);
    assert_eq!(details["cast"][9]["name"], "Actor 10");
    assert!(focus(uri, Some(10)).is_none());
    drop(reader);
    assert!(focus(uri, None).is_none());
    calls.join().unwrap();
}

#[test]
fn policy_changes_revoke_cached_matches_and_private_library_membership() {
    let matches = page(json!([
        {"Id":EDITION,"Name":"Outside","Type":"Movie"},
        {"Id":ACTOR,"Name":"Explicit","Type":"Movie","CustomRating":"XXX"}
    ]));
    let metadata = page(json!([film()]));
    let (mut client, uri, _reader, calls) = start(vec![
        metadata.clone(),
        matches.clone(),
        page(json!([{"Id":ACTOR,"Name":"Cinema","Type":"CollectionFolder"}])),
        metadata.clone(),
        (
            200,
            json!([{"Id":ACTOR,"Name":"Cinema","Type":"CollectionFolder"}])
                .to_string()
                .into_bytes(),
            "",
        ),
        matches,
        (500, vec![], ""),
        metadata,
    ]);
    let scope =
        |show| json!({"action":"visibility","show_adult":show,"private_libraries":[EDITION]});
    assert_eq!(request(&mut client, scope(true)), json!({}));
    assert_eq!(
        focus(&uri, Some(1)).unwrap()["otherMovies"],
        json!([{"title":"Outside","year":null},{"title":"Explicit","year":null}])
    );
    assert_eq!(request(&mut client, scope(false)), json!({}));
    assert_eq!(focus(&uri, None).unwrap()["otherMovies"], json!([]));
    assert_eq!(focus(&uri, Some(1)).unwrap()["otherMovies"], json!([]));
    assert!(request(&mut client, scope(false))["error"].is_string());
    assert!(focus(&uri, None).is_none());
    calls.join().unwrap();
}

#[test]
fn a_revoked_actor_query_cannot_return_cached_cast() {
    let (_client, uri, _reader, calls) = start(vec![
        page(json!([film()])),
        (401, b"private-token".to_vec(), ""),
    ]);
    assert!(focus(&uri, None).is_some());
    assert!(focus(&uri, Some(1)).is_none());
    assert!(focus(&uri, None).is_none());
    calls.join().unwrap();
}

#[test]
fn portraits_require_the_existing_cast_and_current_policy() {
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&image::RgbImage::new(16, 24))
        .unwrap();
    let metadata = page(json!([film()]));
    let (mut client, uri, reader, calls) = start(vec![
        metadata.clone(),
        (200, jpeg.clone(), "Content-Type: image/jpeg\r\n"),
        metadata,
        (404, vec![], ""),
    ]);
    assert!(focus_portrait(&uri, 1).is_none());
    assert!(focus(&uri, None).is_some());
    assert!(focus_portrait(&uri, 0).is_none());
    assert!(focus_portrait(&uri, 2).is_none());
    assert_eq!(focus_portrait(&uri, 1).unwrap(), STANDARD.encode(&jpeg));
    assert_eq!(focus_portrait(&uri, 1).unwrap(), STANDARD.encode(&jpeg));
    assert_eq!(
        request(
            &mut client,
            json!({"action":"visibility","show_adult":true,"private_libraries":[]})
        ),
        json!({})
    );
    assert!(focus_portrait(&uri, 1).is_none());
    assert!(focus(&uri, None).is_some());
    assert!(focus_portrait(&uri, 1).is_none());
    assert!(focus(&uri, None).is_some());
    drop(reader);
    assert!(focus_portrait(&uri, 1).is_none());
    let calls = calls.join().unwrap();
    for i in [5, 7] {
        assert!(
            calls[i]
                .line
                .starts_with(&format!("GET /jf/Items/{ACTOR}/Images/Primary?format=Jpg"))
        );
        assert!(calls[i].auth.contains("private-token"));
        assert!(!calls[i].line.contains("private-token"));
    }
}

#[test]
fn episode_cast_and_home_video_chapters_are_available_without_a_movie_credit() {
    for kind in ["Episode", "Video", "MusicVideo"] {
        let mut row = film();
        row["Type"] = json!(kind);
        if kind != "Episode" {
            row["People"] = json!([]);
        }
        let (_client, uri, _reader, calls) = start(vec![page(json!([row]))]);
        let result = focus(&uri, None).expect("playable library title");
        assert_eq!(result["chapters"][1]["name"], "Approach");
        assert_eq!(
            result["cast"].as_array().unwrap().is_empty(),
            kind != "Episode"
        );
        calls.join().unwrap();
    }
}

#[test]
fn movie_page_is_read_only_scoped_and_revalidates_track_choices() {
    let mut movie = film();
    movie["CommunityRating"] = json!(8.2);
    movie["CriticRating"] = json!(101);
    movie["ProviderIds"] = json!({"Imdb":"tt1234567","Tmdb":"42?token=bad"});
    let mut info: Value = serde_json::from_slice(&playback_info(EDITION)).unwrap();
    info["MediaSources"][0]["MediaStreams"] = json!([
        {"Type":"Audio","Index":3,"Language":"spa","Codec":"aac","Channels":2},
        {"Type":"Audio","Index":1,"Language":"eng"},
        {"Type":"Subtitle","Index":4,"IsForced":true},
        {"Type":"Subtitle","Index":5,"IsExternal":true,"Codec":"srt"}
    ]);
    let mut changed = info.clone();
    changed["MediaSources"][0]["MediaStreams"][0]["Language"] = json!("fra");
    let playback = |v: &Value| (200, v.to_string().into_bytes(), "");
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        playback(&info),
        page(json!([movie])),
        playback(&changed),
        playback(&info),
        (206, vec![7], PROBE),
        (204, vec![], ""),
    ]);
    let mut client = signed_in(&address);
    assert!(request(&mut client, json!({"action":"details","id":EDITION}))["error"].is_string());
    let reply = request(&mut client, json!({"action":"details","id":ID}));
    let page = &reply["details"];
    assert_eq!(page["director"], "Other", "{reply}");
    assert_eq!(page["community"], 8.2);
    assert!(page["critic"].is_null());
    assert_eq!(page["links"].as_array().unwrap().len(), 1);
    assert_eq!(page["cast"][1]["role"], "Pilot");
    assert_eq!(page["chapters"][1]["startSeconds"], 5.25);
    assert!(!reply.to_string().contains("private"));
    let v = &reply["versions"][0];
    assert_eq!(v["audio"][0]["index"], 1);
    assert!(
        v["subtitles"][0]["label"]
            .as_str()
            .unwrap()
            .contains("Forced")
    );
    assert_eq!(v["subtitles"][1]["label"], "Track 5");
    let play = json!({"action":"play","id":ID,"version":EDITION,"selection":{
        "revision":v["revision"],"audio":3,"subtitle":-1
    }});
    assert!(request(&mut client, play.clone())["error"].is_string());
    let opened = request(&mut client, play);
    assert_eq!(opened["canResume"], true);
    let uri = opened["stream"].as_str().unwrap();
    assert_eq!(
        initial_tracks(uri),
        vec![("aid", "2".to_owned()), ("sid", "no".to_owned())]
    );
    request(&mut client, json!({"action":"logout"}));
    assert!(initial_tracks(uri).is_empty());
    assert_eq!(calls.join().unwrap().len(), 8);
}

#[test]
fn a_film_page_offers_only_real_trailers_and_the_studios() {
    let mut movie = film();
    movie["Studios"] = json!([{"Name":"North"},{"Name":" "},{"Name":"South"}]);
    movie["RemoteTrailers"] = json!([
        {"Url":"https://www.youtube.com/watch?v=aqz-KE-bpKQ&list=private","Name":"First"},
        {"Url":"https://youtu.be/aqz-KE-bpKQ"},
        {"Url":"https://media.example.org/private.mp4"},
        {"Url":"javascript:alert(1)"},
        {"Name":"No address"}
    ]);
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info(EDITION), ""),
        page(json!([movie])),
    ]);
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"details","id":ID}));
    assert_eq!(
        reply["details"]["trailers"],
        json!([{"video":"aqz-KE-bpKQ","name":"First",
            "url":"https://www.youtube.com/watch?v=aqz-KE-bpKQ"}]),
        "{reply}"
    );
    assert_eq!(reply["details"]["studios"], json!(["North", "South"]));
    drop(client);
    calls.join().unwrap();
}

#[test]
fn similar_films_can_be_opened_and_lead_back_to_the_first_one() {
    const OTHER: &str = "00000000000000000000000000000051";
    const COPY: &str = "00000000000000000000000000000052";
    const THIRD: &str = "00000000000000000000000000000053";
    let named = |id: &str, name: &str, imdb: &str| json!({"Id":id,"Type":"Movie","Name":name,"ProviderIds":{"Imdb":imdb}});
    let mut hidden = named(ACTOR, "Hidden", "tt0000009");
    hidden["Tags"] = json!(["Adult"]);
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        page(json!([
            {"Id":ID,"Type":"Movie","Name":"A Night at Sea"},
            named(OTHER, "Sky", "tt0000001"), named(COPY, "Sky", "tt0000001"), hidden,
            {"Id":EDITION,"Type":"Episode","Name":"Pilot"}
        ])),
        page(json!([named(THIRD, "Ground", "tt0000002")])),
        page(json!([])),
    ]);
    let mut client = signed_in(&address);
    let mut similar = |id: &str| request(&mut client, json!({"action":"similar","id":id}));
    let titles = |reply: &Value| -> Vec<String> {
        reply["items"]
            .as_array()
            .unwrap_or_else(|| panic!("{reply}"))
            .iter()
            .map(|row| row["title"].as_str().unwrap().to_owned())
            .collect()
    };
    // Nothing that was not offered may be asked about.
    assert!(similar(OTHER)["error"].is_string());
    assert_eq!(titles(&similar(ID)), ["Sky"]);
    assert_eq!(titles(&similar(OTHER)), ["Ground"]);
    assert!(similar(ACTOR)["error"].is_string());
    // Back to the first film: its page is still authorized.
    assert_eq!(similar(ID)["items"], json!([]));
    drop(client);
    let calls = calls.join().unwrap();
    assert!(calls[2].line.contains(&format!("/Items/{ID}/Similar?")));
}

#[cfg(feature = "faces")]
#[test]
fn an_open_film_names_the_displayed_cast_member_and_says_why_it_cannot() {
    use super::super::{Session, focus as films, people_on_screen, scout::Scenes};
    let (client, uri, reader, calls) = start(vec![page(json!([film()]))]);
    let Session::Ready(server) = &client.session else {
        panic!("signed out");
    };
    assert!(focus(&uri, None).is_some());
    let state = |seconds| people_on_screen(&uri, seconds).unwrap();
    assert_eq!(state(30.), json!({"visible":[],"state":"preparing"}));
    let wanted = films::wanted(server).unwrap();
    films::offline(&wanted);
    assert_eq!(state(30.)["state"], "offline");
    let scenes: Scenes = serde_json::from_value(json!({
        "schema":1, "interval":10.0, "people":[EDITION, ACTOR], "frames":[[3,[0,1]]]
    }))
    .unwrap();
    films::prepared(&wanted, Some(Arc::new(scenes)));
    // Ada is second in the displayed cast. The other person is not in it.
    assert_eq!(state(30.), json!({"visible":[1],"state":"ready"}));
    assert_eq!(state(29.9), json!({"visible":[],"state":"ready"}));
    assert!(films::wanted(server).is_none());
    drop(reader);
    assert!(people_on_screen(&uri, 30.).is_none());
    calls.join().unwrap();
}

/// #2067: a picture is asked for by the place of the chapter in the list of the server, which is
/// not the place on the page when the server lists them out of order or one is left out.
#[test]
fn a_film_page_shows_the_picture_the_server_keeps_of_each_chapter() {
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&image::RgbImage::new(32, 18))
        .unwrap();
    let mut movie = film();
    movie["Chapters"] = json!([
        {"Name":"Later","StartPositionTicks":50_000_000,"ImageTag":"b"},
        {"StartPositionTicks":1_000_000,"ImageTag":"unnamed"},
        {"Name":"Opening","StartPositionTicks":0,"ImageTag":"a"},
        {"Name":"Bare","StartPositionTicks":20_000_000}
    ]);
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info(EDITION), ""),
        page(json!([movie])),
        (200, jpeg.clone(), "Content-Type: image/jpeg\r\n"),
        (200, jpeg.clone(), "Content-Type: image/jpeg\r\n"),
    ]);
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"details","id":ID}));
    let details = &reply["details"];
    let names: Vec<_> = details["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| chapter["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Opening", "Bare", "Later"]);
    assert_eq!(details["chapterPictures"], true);
    let key = details["key"].as_str().unwrap();
    assert_eq!(chapter_picture(key, 0).unwrap(), jpeg);
    assert!(chapter_picture(key, 1).is_none(), "the server has none");
    assert_eq!(chapter_picture(key, 2).unwrap(), jpeg);
    assert!(chapter_picture(key, 3).is_none());
    drop(client);
    assert!(chapter_picture(key, 0).is_none(), "nobody is signed in");
    let calls = calls.join().unwrap();
    for (call, place) in [(4, 2), (5, 0)] {
        let wanted = format!("GET /jf/Items/{ID}/Images/Chapter/{place}?");
        assert!(
            calls[call].line.starts_with(&wanted),
            "{}",
            calls[call].line
        );
    }
}
