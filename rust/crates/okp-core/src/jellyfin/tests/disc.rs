//! Replies follow the server's own model: a disc keeps `SupportsDirectPlay`
//! when the client sends no device profile, and only `VideoType` tells it from
//! a file.
use super::*;

const MESSAGE: &str = "OK Player cannot play disc images from Jellyfin yet.";
const FILE: &str = "0d6f2c1b9a3e4f5887c6b5a493827160";

/// A Blu-ray image in which the server's probe found a transport stream.
fn image() -> Value {
    json!({"Protocol":"File","Id":ID,"Path":"/private/films/Night.iso","Type":"Default",
        "Container":"ts","Size":45_000_000_000_u64,"Name":"Night/Bluray","IsRemote":false,
        "ETag":"5b1c","RunTimeTicks":72_000_000_000_u64,"SupportsTranscoding":true,
        "SupportsDirectStream":false,"SupportsDirectPlay":true,"IsInfiniteStream":false,
        "RequiresOpening":false,"RequiresClosing":false,"VideoType":"Iso","IsoType":"BluRay",
        "MediaStreams":[{"Type":"Video","Index":0,"Codec":"vc1","Height":1080}]})
}

fn file() -> Value {
    let mut source = image();
    source["Id"] = FILE.into();
    source["Path"] = "/private/films/Night.mkv".into();
    source["Container"] = "mkv".into();
    source["VideoType"] = "VideoFile".into();
    source["SupportsDirectStream"] = true.into();
    source.as_object_mut().unwrap().remove("IsoType");
    source
}

fn info(sources: &[Value]) -> (u16, Vec<u8>, &'static str) {
    let reply = json!({"MediaSources":sources,"PlaySessionId":"f00d"});
    (200, reply.to_string().into_bytes(), "")
}

fn client(
    replies: Vec<(u16, Vec<u8>, &'static str)>,
) -> (Jellyfin, thread::JoinHandle<Vec<Request>>) {
    let mut all = vec![(200, LOGIN.as_bytes().to_vec(), ""), (200, item_page(), "")];
    all.extend(replies);
    let (address, calls) = serve_with_headers(all);
    (signed_in(&address), calls)
}

fn play() -> Value {
    json!({"action":"play","id":ID})
}

#[test]
fn a_disc_is_refused_in_one_sentence_before_any_media_is_read() {
    let with = |changes: Value| {
        let mut source = image();
        for (key, value) in changes.as_object().unwrap() {
            source[key] = value.clone();
        }
        source
    };
    let discs = [
        image(),
        with(json!({"Container":"iso"})),
        with(json!({"IsoType":null})),
        with(json!({"VideoType":"BluRay","IsoType":null,"Path":"/private/films/Night"})),
        with(json!({"VideoType":"Dvd","IsoType":null,"Container":"mpeg"})),
        with(json!({"VideoType":"Dvd","IsoType":null,"Container":null})),
        with(json!({"VideoType":null})),
        with(json!({"VideoType":null,"IsoType":null,"Container":"iso"})),
        // The answer for a client profile that needs a transcode.
        with(json!({"SupportsDirectPlay":false,"TranscodingUrl":"/videos/private/master.m3u8"})),
    ];
    let (mut client, calls) = client(
        discs
            .iter()
            .map(|disc| info(std::slice::from_ref(disc)))
            .collect(),
    );
    for disc in &discs {
        assert_eq!(
            request(&mut client, play()),
            json!({"error":MESSAGE,"expired":false}),
            "{disc}"
        );
    }
    // Only the descriptions were requested, never a byte of the film.
    let calls = calls.join().unwrap();
    assert!(calls[2..].iter().all(|c| c.line.contains("/PlaybackInfo")));
}

#[test]
fn play_next_and_an_explicit_choice_of_a_disc_say_the_same() {
    let (mut client, calls) = client(vec![info(&[image()]), info(&[file(), image()])]);
    let queued = request(&mut client, json!({"action":"enqueue","id":ID}));
    assert_eq!(queued["error"], MESSAGE);
    let chosen = request(&mut client, json!({"action":"play","id":ID,"version":ID}));
    assert_eq!(chosen["error"], MESSAGE);
    calls.join().unwrap();
}

#[test]
fn a_file_beside_the_disc_plays_instead() {
    let both = || info(&[image(), file()]);
    let (mut client, calls) = client(vec![
        both(),
        (206, vec![7], PROBE),
        both(),
        both(),
        (206, vec![7], PROBE),
    ]);
    let played = request(&mut client, play());
    assert!(is_direct_play(played["stream"].as_str().unwrap()));
    // The server's position does not say which edition it belongs to.
    assert_eq!(played["canResume"], false);
    let queued = request(&mut client, json!({"action":"enqueue","id":ID}));
    assert_eq!(queued["queued"].as_array().unwrap().len(), 1);
    let next = request(&mut client, json!({"action":"playqueued","id":ID}));
    assert!(is_direct_play(next["stream"].as_str().unwrap()));
    let calls = calls.join().unwrap();
    for index in [3, 6] {
        let line = &calls[index].line;
        assert!(line.contains(&format!("mediaSourceId={FILE}")), "{line}");
    }
}

#[test]
fn several_files_beside_a_disc_are_offered_without_the_disc() {
    let mut other = file();
    other["Id"] = "directors-cut".into();
    let (mut client, calls) = client(vec![info(&[file(), other, image()])]);
    let reply = request(&mut client, play());
    let ids: Vec<_> = reply["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|version| version["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [FILE, "directors-cut"]);
    calls.join().unwrap();
}

#[test]
fn a_file_plays_when_the_server_leaves_the_disc_fields_out() {
    let without = |fields: &[&str]| {
        let mut source = file();
        for field in fields {
            source.as_object_mut().unwrap().remove(*field);
        }
        source
    };
    let mut nulls = file();
    nulls["VideoType"] = Value::Null;
    nulls["IsoType"] = Value::Null;
    let mut stream = without(&["VideoType"]);
    stream["Container"] = "ts".into();
    // A leftover from a disc that a file replaced.
    let mut stale = file();
    stale["IsoType"] = "BluRay".into();
    let files = [file(), without(&["VideoType"]), nulls, stream, stale];
    let (mut client, calls) = client(
        files
            .iter()
            .flat_map(|file| [info(std::slice::from_ref(file)), (206, vec![7], PROBE)])
            .collect(),
    );
    for file in &files {
        let reply = request(&mut client, play());
        assert!(reply["stream"].is_string(), "{file}: {reply}");
    }
    calls.join().unwrap();
}

#[test]
fn a_saved_disc_is_refused_alone_and_skipped_among_files() {
    let account = json!({"User":{"Id":Uuid::from_u128(1),"Name":"Viewer"},
        "ServerId":Uuid::from_u128(801),"AccessToken":"private-token"});
    let mut folder = image();
    folder["VideoType"] = "BluRay".into();
    folder["Container"] = Value::Null;
    let page = |sources: Value| {
        body(
            &json!({"Items":[{"Id":ID,"Name":"A Night at Sea","Type":"Movie",
                "MediaSources":sources}]})
            .to_string(),
        )
    };
    let (address, calls) = serve(vec![
        body(&account.to_string()),
        page(json!([image()])),
        page(json!([folder, file()])),
        body(&json!({"Id":Uuid::from_u128(1),"Policy":{"EnableAllFolders":true}}).to_string()),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let policy = json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":false});
    let profile = request(&mut client, policy)["playlistProfile"].clone();
    let pin =
        |edition: &str| json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":edition});
    let mut prepare = |sources: Value| {
        request(
            &mut client,
            json!({"action":"prepareplaylist","sources":sources}),
        )
    };
    assert_eq!(prepare(json!([pin(ID)]))["error"], MESSAGE);
    let mixed = prepare(json!([pin(ID), pin(FILE)]));
    let skipped: Vec<_> = mixed["playlistStreams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stream| is_unavailable_playlist_stream(stream.as_str().unwrap()))
        .collect();
    assert_eq!(skipped, [true, false]);
    calls.join().unwrap();
}
