use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Condvar, Mutex};

fn account() -> Vec<u8> {
    serde_json::to_vec(&json!({"User":{"Id":Uuid::from_u128(1),"Name":"Viewer"},
        "ServerId":Uuid::from_u128(801),"AccessToken":"private-token"}))
    .unwrap()
}

fn policy(dir: &tempfile::TempDir, private: bool) -> Value {
    json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":private})
}

fn page(edition: &str) -> Vec<u8> {
    let info: Value = serde_json::from_slice(&playback_info(edition)).unwrap();
    serde_json::to_vec(
        &json!({"Items":[{"Id":ID,"Name":"A Night at Sea","Type":"Movie",
        "MediaSources":info["MediaSources"]}]}),
    )
    .unwrap()
}

#[test]
fn saves_consumed_handoff_and_queued_edition_as_pins_and_reopens_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let (address, calls) = serve_with_headers(vec![
        (200, account(), ""),
        (200, item_page(), ""),
        (200, playback_info("original"), ""),
        (206, vec![7], PROBE),
        (200, playback_info("second"), ""),
        (200, page("original"), ""),
        (200, playback_info("original"), ""),
        (206, vec![9], PROBE),
        (200, playback_info("changed"), ""),
        (200, page("changed"), ""),
        (200, page("changed"), ""),
        (200, page("changed"), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    assert_eq!(profile.as_str().unwrap().len(), 64);
    request(&mut client, json!({"action":"resume"}));
    let stream = request(&mut client, json!({"action":"play","id":ID}))["stream"].clone();
    assert!(!is_saved_playlist_stream(stream.as_str().unwrap()));
    assert!(DirectStream::open(stream.as_str().unwrap()).is_some());
    request(&mut client, json!({"action":"enqueue","id":ID}));
    let result = request(
        &mut client,
        json!({"action":"captureplaylist","streams":[stream]}),
    );
    let entries = &result["playlistEntries"];
    assert_eq!(entries[0]["source"]["edition"], "original");
    assert_eq!(entries[1]["source"]["edition"], "second");
    assert_eq!(entries[0]["source"]["profile"], profile);
    for private in [
        "okpjellyfin:",
        "private-token",
        "secret-path",
        address.as_str(),
    ] {
        assert!(!result.to_string().contains(private));
    }
    let source = entries[0]["source"].clone();
    let mut wrong = source.clone();
    wrong["profile"] = "f".repeat(64).into();
    assert!(
        request(
            &mut client,
            json!({"action":"prepareplaylist","sources":[wrong]})
        )["error"]
            .is_string()
    );
    let prepare = json!({"action":"prepareplaylist","sources":[source,source]});
    let reply = request(&mut client, prepare.clone());
    let first = reply["playlistStreams"][0].as_str().unwrap();
    let second = reply["playlistStreams"][1].as_str().unwrap();
    assert_ne!(first, second);
    assert!(is_saved_playlist_stream(first));
    assert!(!is_saved_playlist_stream("okpjellyfin://fake/Jellyfin.mkv"));
    assert_eq!(direct_play_title(first).as_deref(), Some("A Night at Sea"));
    assert_eq!(
        request(
            &mut client,
            json!({"action":"activateplaylist","batch":reply["playlistBatch"]})
        ),
        json!({})
    );
    let mut reader = DirectStream::open(first).unwrap();
    assert!(DirectStream::open(first).is_none());
    // A local file may be the selected row. Each missing edition must
    // refuse the substitute independently, without replacing the live batch.
    let staged = request(&mut client, prepare);
    let streams = staged["playlistStreams"].as_array().unwrap();
    assert_eq!(streams.len(), 2);
    assert_ne!(streams[0], streams[1]);
    for stream in streams {
        let location = stream.as_str().unwrap();
        assert!(is_saved_playlist_stream(location));
        assert_eq!(direct_play_title(location), None);
        assert!(DirectStream::open(location).is_none());
    }
    assert!(is_saved_playlist_stream(first));
    assert_eq!(
        request(
            &mut client,
            json!({"action":"captureplaylist","streams":[second]})
        )["playlistEntries"][0]["source"],
        source
    );
    assert!(request(&mut client, policy(&dir, true))["playlistProfile"].is_null());
    assert!(!is_saved_playlist_stream(second));
    assert!(reader.read_chunk(1).is_err());
    assert!(
        request(
            &mut client,
            json!({"action":"captureplaylist","streams":[]})
        )["error"]
            .is_string()
    );
    let log = calls.join().unwrap();
    assert!(log[5].line.contains("fields=MediaSources"));
    assert!(log[6].line.contains("PlaybackInfo"));
    assert!(log[8].line.contains("PlaybackInfo"));
    assert!(log[9..].iter().all(|call| call.line.contains("ids=")));
    assert!(
        log[1..]
            .iter()
            .all(|request| request.line.starts_with("GET "))
    );
}

#[test]
fn narrow_1667_missing_row_retries_only_the_visible_pinned_edition() {
    let dir = tempfile::tempdir().unwrap();
    let missing = Uuid::from_u128(42);
    let restored = |edition: &str, hidden: bool| {
        let mut row: Value = serde_json::from_slice(&page(edition)).unwrap();
        row["Items"][0]["Id"] = json!(missing);
        if hidden {
            row["Items"][0]["Tags"] = json!(["Adult"]);
        }
        serde_json::to_vec(&row).unwrap()
    };
    let empty = br#"{"Items":[]}"#.to_vec();
    let (address, calls) = serve_with_headers(vec![
        (200, account(), ""),
        (200, empty.clone(), ""), // UserViews
        (200, page("original"), ""),
        (200, playback_info("original"), ""),
        (206, vec![1], PROBE),
        (200, empty, ""),
        (200, restored("cut", true), ""),
        (200, restored("different", false), ""),
        (200, restored("cut", false), ""),
        (200, playback_info("different"), ""),
        (200, restored("cut", false), ""),
        (200, playback_info("cut"), ""),
        (206, vec![2], PROBE),
        (200, restored("cut", true), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    let profile = request(&mut client, settings)["playlistProfile"].clone();
    let absent = json!({"kind":"jellyfin","profile":profile,"item":missing,"edition":"cut"});
    let item = Uuid::parse_str(ID).unwrap();
    let present = json!({"kind":"jellyfin","profile":profile,"item":item,"edition":"original"});
    let batch = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[absent,present,absent]}),
    );
    let streams = batch["playlistStreams"].as_array().unwrap();
    assert_eq!(streams.len(), 3);
    assert_ne!(streams[0], streams[2]);
    let retry = streams[0].as_str().unwrap();
    assert!(is_saved_playlist_stream(retry));
    assert!(is_unavailable_playlist_stream(retry));
    assert!(!is_unavailable_playlist_stream(
        "okpjellyfin://fake/Unavailable"
    ));
    assert!(!is_unavailable_playlist_stream(
        streams[1].as_str().unwrap()
    ));
    assert_eq!(direct_play_title(retry), None);
    for value in [
        address.as_str(),
        "private-token",
        "secret-path",
        "cut",
        "original",
        &missing.simple().to_string(),
        ID,
    ] {
        assert!(!batch.to_string().contains(value));
    }
    assert_eq!(
        request(
            &mut client,
            json!({"action":"activateplaylist","batch":batch["playlistBatch"]})
        ),
        json!({})
    );
    assert!(DirectStream::open(streams[1].as_str().unwrap()).is_some());
    let capture = request(
        &mut client,
        json!({"action":"captureplaylist","streams":streams}),
    );
    assert_eq!(
        capture["playlistEntries"],
        json!([
            {"label":"Jellyfin title","source":absent},
            {"label":"A Night at Sea","source":present},
            {"label":"Jellyfin title","source":absent},
        ])
    );
    for reason in [
        "absent",
        "hidden",
        "edition changed",
        "PlaybackInfo changed",
    ] {
        assert!(DirectStream::open(retry).is_none(), "{reason}");
        if reason == "edition changed" {
            assert!(saved_open_failure(retry).is_none());
        }
        assert!(is_unavailable_playlist_stream(retry));
        assert_eq!(direct_play_title(retry), None);
    }
    let mut reader = DirectStream::open(retry).unwrap();
    assert!(!is_unavailable_playlist_stream(retry));
    assert_eq!(direct_play_title(retry).as_deref(), Some("A Night at Sea"));
    let capture = request(
        &mut client,
        json!({"action":"captureplaylist","streams":[retry]}),
    );
    assert_eq!(capture["playlistEntries"][0]["source"], absent);
    assert!(is_unavailable_playlist_stream(streams[2].as_str().unwrap()));
    assert!(DirectStream::open(retry).is_none());
    assert!(is_unavailable_playlist_stream(retry));
    assert_eq!(direct_play_title(retry), None);
    request(&mut client, policy(&dir, true));
    assert!(!is_saved_playlist_stream(retry));
    assert!(!is_unavailable_playlist_stream(retry));
    assert!(DirectStream::open(retry).is_none());
    assert!(reader.read_chunk(1).is_err());
    let log = calls.join().unwrap();
    for index in [5, 6, 7, 8, 10, 13] {
        assert!(
            log[index]
                .line
                .contains(&format!("ids={}", missing.simple()))
        );
    }
    assert!(log[12].line.contains("mediaSourceId=cut"));
}

#[test]
fn an_edition_removed_after_play_turns_into_a_retry_row_instead_of_a_dead_end() {
    let dir = tempfile::tempdir().unwrap();
    let hidden = {
        let mut row: Value = serde_json::from_slice(&page("original")).unwrap();
        row["Items"][0]["Tags"] = json!(["Adult"]);
        serde_json::to_vec(&row).unwrap()
    };
    let (address, calls) = serve_with_headers(vec![
        (200, account(), ""),
        (200, br#"{"Items":[]}"#.to_vec(), ""), // UserViews
        (200, page("original"), ""),            // Play: the edition is still there
        (200, playback_info("remastered"), ""), // automatic advance: only it is gone
        (200, hidden, ""),                      // Retry while hidden: fail closed
        (200, page("original"), ""),            // Retry once it is back
        (200, playback_info("original"), ""),
        (206, vec![3], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    let profile = request(&mut client, settings)["playlistProfile"].clone();
    let pin = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"original"});
    let batch = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[pin]}),
    );
    let stream = batch["playlistStreams"][0].as_str().unwrap();
    assert!(!is_unavailable_playlist_stream(stream));
    assert_eq!(direct_play_title(stream).as_deref(), Some("A Night at Sea"));
    assert_eq!(
        request(
            &mut client,
            json!({"action":"activateplaylist","batch":batch["playlistBatch"]})
        ),
        json!({})
    );
    // The decoder reaches the row after the server replaced its edition.
    assert!(DirectStream::open(stream).is_none());
    assert!(is_saved_playlist_stream(stream));
    assert!(is_unavailable_playlist_stream(stream));
    assert_eq!(direct_play_title(stream), None);
    // Retry rechecks membership: a hidden row still grants nothing.
    assert!(DirectStream::open(stream).is_none());
    assert!(is_unavailable_playlist_stream(stream));
    // Retry plays only the original edition once it is visible again.
    let _reader = DirectStream::open(stream).unwrap();
    assert!(!is_unavailable_playlist_stream(stream));
    assert_eq!(direct_play_title(stream).as_deref(), Some("A Night at Sea"));
    let log = calls.join().unwrap();
    assert!(log[3].line.contains("PlaybackInfo"));
    for index in [4, 5] {
        assert!(log[index].line.contains(&format!("ids={ID}")));
    }
    assert!(log[6].line.contains("PlaybackInfo"));
    assert!(log[7].line.contains("mediaSourceId=original"));
}

#[test]
fn a_queue_with_unavailable_rows_is_saved_whole_and_plays_again_later() {
    use crate::playlist_library::{PlaylistContent, PlaylistEntry, PlaylistLibrary};
    let dir = tempfile::tempdir().unwrap();
    let (address, calls) = serve_with_headers(vec![
        (200, account(), ""),
        (200, page("original"), ""),
        (200, playback_info("remastered"), ""), // the edition is gone after Play
        (200, page("original"), ""),            // the saved copy is played later
        (200, playback_info("original"), ""),
        (206, vec![3], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    let waiting = Uuid::from_u128(42);
    let item = Uuid::parse_str(ID).unwrap();
    let withdrawn = json!({"kind":"jellyfin","profile":profile,"item":item,"edition":"original"});
    let unauthorized = json!({"kind":"jellyfin","profile":profile,"item":waiting,"edition":"cut"});
    let batch = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[withdrawn]}),
    );
    request(
        &mut client,
        json!({"action":"activateplaylist","batch":batch["playlistBatch"]}),
    );
    let stream = batch["playlistStreams"][0].as_str().unwrap();
    assert!(DirectStream::open(stream).is_none());
    // A row of the last start that nobody authorized yet.
    let resumed = resume_placeholder(profile.as_str().unwrap(), waiting, "cut");
    let capture = request(
        &mut client,
        json!({"action":"captureplaylist","streams":[resumed, stream, resumed]}),
    );
    let entries: Vec<PlaylistEntry> =
        serde_json::from_value(capture["playlistEntries"].clone()).unwrap();
    let library = PlaylistLibrary::new(&dir.path().join("library")).unwrap();
    library.save_snapshot("Evening", &entries).unwrap();
    let saved = library.list().unwrap();
    let PlaylistContent::Snapshot { entries } = &saved[0].content else {
        panic!("not a copy");
    };
    let sources: Vec<_> = entries.iter().map(|entry| &entry.source).collect();
    assert_eq!(
        json!(sources),
        json!([unauthorized, withdrawn, unauthorized])
    );
    // The title may no longer be visible to the account, so it is not kept.
    assert!(entries.iter().all(|entry| entry.label == "Jellyfin title"));
    let file = std::fs::read_to_string(dir.path().join("library/playlists.json")).unwrap();
    for private in [
        "okpjellyfin:",
        "private-token",
        "secret-path",
        address.as_str(),
    ] {
        assert!(!file.contains(private));
    }
    let later = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":sources}),
    );
    let streams = later["playlistStreams"].as_array().unwrap();
    assert_eq!(streams.len(), 3);
    assert!(is_unavailable_playlist_stream(streams[0].as_str().unwrap()));
    let back = streams[1].as_str().unwrap();
    assert_eq!(direct_play_title(back).as_deref(), Some("A Night at Sea"));
    assert!(DirectStream::open(back).is_some());
    assert_eq!(calls.join().unwrap().len(), 6);
}

#[test]
fn a_row_of_another_profile_refuses_the_save_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let (address, calls) = serve(vec![(200, account())]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    let item = Uuid::from_u128(42);
    let own = resume_placeholder(profile.as_str().unwrap(), item, "cut");
    let foreign = resume_placeholder(&"f".repeat(64), item, "cut");
    let refused = request(
        &mut client,
        json!({"action":"captureplaylist","streams":[own, foreign]}),
    );
    assert_eq!(refused["otherProfile"], true);
    assert!(refused["playlistEntries"].is_null());
    let reason = refused["error"].as_str().unwrap();
    assert!(reason.contains("another Jellyfin account"));
    // Without that row the same queue can be saved.
    let kept = request(
        &mut client,
        json!({"action":"captureplaylist","streams":[own]}),
    );
    assert_eq!(kept["playlistEntries"][0]["source"]["profile"], profile);
    // A row nobody knows is not blamed on another account.
    let unknown = request(
        &mut client,
        json!({"action":"captureplaylist","streams":["okpjellyfin://fake/Unavailable"]}),
    );
    assert!(unknown["error"].is_string() && unknown["otherProfile"].is_null());
    assert_eq!(calls.join().unwrap().len(), 1);
}

#[test]
fn malformed_or_failed_lookup_never_issues_retry_tickets() {
    let dir = tempfile::tempdir().unwrap();
    let (address, calls) = serve(vec![
        (200, account()),
        body(r#"{"Items":null}"#),
        (200, item_page()),
        body(
            &json!({"Items":[{"Id":ID,"Type":"Movie","Name":"Test","MediaSources":[{}]}]})
                .to_string(),
        ),
        body(
            &json!({"Items":[{"Id":ID,"Type":"Movie","Name":"Test","MediaSources":[{"Id":"other"}]}]})
                .to_string(),
        ),
        (503, vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    let source = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"cut"});
    for _ in 0..5 {
        let reply = request(
            &mut client,
            json!({"action":"prepareplaylist","sources":[source]}),
        );
        assert!(reply["error"].is_string() && reply["playlistStreams"].is_null());
    }
    assert_eq!(calls.join().unwrap().len(), 6);
}

#[test]
fn a_missing_album_track_still_aborts_capture() {
    let dir = tempfile::tempdir().unwrap();
    let (address, calls) = serve(vec![(200, account()), body(r#"{"Items":[]}"#)]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(&mut client, policy(&dir, false));
    let root = Uuid::from_u128(4);
    let album = Uuid::from_u128(5);
    client
        .catalogue
        .update(
            Shelf::Music(root, album, crate::jellyfin::libraries::Reader::Viewer, 0),
            json!({"items":[{"id":ID, "title":"Previously available"}]}),
            &client.viewing,
        )
        .unwrap();
    let reply = request(
        &mut client,
        json!({"action":"captureplaylist","streams":[],
        "album":{"root":root,"parent":album,"tracks":[ID]}}),
    );
    assert!(reply["error"].is_string() && reply["playlistEntries"].is_null());
    let log = calls.join().unwrap();
    assert!(log[1].line.contains(&format!("ids={ID}")));
}

#[test]
fn narrow_1667_a_hidden_row_and_forged_album_never_issue_grants() {
    let dir = tempfile::tempdir().unwrap();
    let mut hidden: Value = serde_json::from_slice(&page("cut")).unwrap();
    hidden["Items"][0]["Tags"] = json!(["Adult"]);
    let (address, calls) = serve(vec![
        (200, account()),
        body(r#"{"Items":[]}"#),
        body(&hidden.to_string()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    let profile = request(&mut client, settings)["playlistProfile"].clone();
    let source = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"cut"});
    assert!(
        request(
            &mut client,
            json!({"action":"captureplaylist","streams":[],
        "album":{"root":ID,"parent":ID,"tracks":[ID]}})
        )["error"]
            .is_string()
    );
    let rejected = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[source]}),
    );
    assert_eq!(rejected["error"], Failure::NotListed.message());
    assert!(rejected["playlistStreams"].is_null());
    assert_eq!(calls.join().unwrap().len(), 3);
}

#[test]
fn saved_playlist_identity_tracks_the_account_and_effective_visibility_not_root_order() {
    let dir = tempfile::tempdir().unwrap();
    let (address, calls) = serve(vec![
        (200, account()),
        body(r#"{"Items":[]}"#),
        body(r#"{"Items":[]}"#),
        body(r#"{"Items":[]}"#),
        (
            200,
            serde_json::to_vec(&json!({"User":{"Id":Uuid::from_u128(2),"Name":"Viewer"},
            "ServerId":Uuid::from_u128(801),"AccessToken":"another-token"}))
            .unwrap(),
        ),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let unrestricted = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    let regular = request(&mut client, settings.clone())["playlistProfile"].clone();
    assert_ne!(regular, unrestricted);
    settings["private_libraries"] = json!([ID, Uuid::from_u128(13)]);
    let restricted = request(&mut client, settings.clone())["playlistProfile"].clone();
    assert_ne!(regular, restricted);
    settings["private_libraries"] = json!([Uuid::from_u128(13), ID]);
    assert_eq!(
        request(&mut client, settings)["playlistProfile"],
        restricted
    );
    assert_eq!(
        request(&mut client, policy(&dir, false))["playlistProfile"],
        unrestricted
    );
    request(&mut client, json!({"action":"disconnect"}));
    login(&mut client, &address);
    assert_ne!(
        request(&mut client, policy(&dir, false))["playlistProfile"],
        unrestricted
    );
    assert_eq!(calls.join().unwrap().len(), 5);
}

#[test]
fn playlist_thumbnail_requires_the_active_video_occurrence_and_live_reader() {
    let dir = tempfile::tempdir().unwrap();
    let mut rows: Value = serde_json::from_slice(&page("original")).unwrap();
    rows["Items"][0]["ImageTags"] = json!({"Primary":"cover","Thumb":"wide"});
    let mut jpg = Vec::new();
    let pixels = image::RgbImage::from_pixel(16, 9, image::Rgb([42, 0, 0]));
    image::codecs::jpeg::JpegEncoder::new(&mut jpg)
        .encode_image(&pixels)
        .unwrap();
    let (address, calls) = serve_with_headers(vec![
        (200, account(), ""),
        (200, serde_json::to_vec(&rows).unwrap(), ""),
        (200, playback_info("original"), ""),
        (206, vec![7], PROBE),
        (200, jpg.clone(), ""),
        (200, playback_info("original"), ""),
        (206, vec![7], PROBE),
        (200, playback_info("original"), ""),
        (206, vec![7], PROBE),
        (200, playback_info("original"), ""),
        (206, vec![7], PROBE),
        (200, br#"{"Items":[]}"#.to_vec(), ""),
        (200, serde_json::to_vec(&rows).unwrap(), ""),
        (200, playback_info("original"), ""),
        (206, vec![7], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = policy(&dir, false);
    settings["viewing"]["cache_directory"] = json!(dir.path().join("cache"));
    let profile = request(&mut client, settings)["playlistProfile"].clone();
    let source = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"original"});
    let prepare = json!({"action":"prepareplaylist","sources":[source,source]});
    let batch = request(&mut client, prepare.clone());
    let first = batch["playlistStreams"][0].as_str().unwrap();
    let second = batch["playlistStreams"][1].as_str().unwrap();
    let image = |client: &mut Jellyfin, stream: &str| {
        request(
            client,
            json!({"action":"playlistthumbnail","stream":stream}),
        )["images"]["current"]
            .clone()
    };
    // The decoder may have opened a staged row before the shell commits it.
    let reader = DirectStream::open(first).unwrap();
    assert!(image(&mut client, first).is_null());
    request(
        &mut client,
        json!({"action":"activateplaylist","batch":batch["playlistBatch"]}),
    );
    assert!(image(&mut client, second).is_null());
    assert!(image(&mut client, "okpjellyfin://fake/Jellyfin.mkv").is_null());
    let expected = STANDARD.encode(&jpg);
    assert_eq!(image(&mut client, first), expected);

    // During a reopen either decoder can close first. The remaining one
    // still owns this occurrence, even when the image is served from cache.
    let newer = DirectStream::open(first).unwrap();
    drop(reader);
    let older_closed = image(&mut client, first) == expected;
    drop(newer);
    assert!(image(&mut client, first).is_null());
    let older = DirectStream::open(first).unwrap();
    let newer = DirectStream::open(first).unwrap();
    drop(newer);
    let newer_closed = image(&mut client, first) == expected;
    drop(older);
    assert!(image(&mut client, first).is_null());
    assert_eq!((older_closed, newer_closed), (true, true));

    // An unavailable row gains a fresh artwork grant only on a successful
    // retry of the exact original. Reuse the account's validated image.
    let replacement = request(&mut client, prepare);
    let retry = replacement["playlistStreams"][0].as_str().unwrap();
    request(
        &mut client,
        json!({"action":"activateplaylist","batch":replacement["playlistBatch"]}),
    );
    assert!(image(&mut client, retry).is_null());
    let _reader = DirectStream::open(retry).unwrap();
    assert_eq!(image(&mut client, retry), STANDARD.encode(&jpg));
    request(&mut client, policy(&dir, true));
    assert!(image(&mut client, retry).is_null());
    let log = calls.join().unwrap();
    assert!(log[4].line.contains("/Images/Thumb"));
}

#[test]
fn a_saved_row_goes_on_when_a_library_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let library = format!("{:032x}", 8);
    let views = json!({"Items":[{"Id":library,"Name":"Attic","Type":"CollectionFolder",
        "CollectionType":"movies"}],"TotalRecordCount":1});
    let (address, calls) = serve_with_headers(vec![
        (200, account(), ""),
        (200, serde_json::to_vec(&views).unwrap(), ""),
        (200, page("original"), ""),
        (401, NOT_PERMITTED.to_vec(), ""),
        (200, playback_info("original"), ""),
        (206, vec![1], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = policy(&dir, false);
    settings["libraries"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"].clone();
    let source = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"original"});
    let batch = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[source]}),
    );
    let stream = batch["playlistStreams"][0].as_str().unwrap();
    request(
        &mut client,
        json!({"action":"activateplaylist","batch":batch["playlistBatch"]}),
    );
    let refused = request(
        &mut client,
        json!({"action":"children","root":library,"parent":library}),
    );
    assert_eq!(refused["accessDenied"], true);
    assert!(DirectStream::open(stream).is_some());
    assert_eq!(calls.join().unwrap().len(), 6);
}

#[test]
fn closed_hours_do_not_make_a_saved_row_skippable() {
    let dir = tempfile::tempdir().unwrap();
    let (address, calls) = serve_with_headers(vec![
        (200, account(), ""),
        (200, page("cut"), ""),
        (403, vec![], ""),
        (200, playback_info("cut"), ""),
        (403, vec![], ""),
        (200, playback_info("cut"), ""),
        (206, vec![1], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    let pin = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"cut"});
    let batch = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[pin]}),
    );
    let stream = batch["playlistStreams"][0].as_str().unwrap();
    assert!(DirectStream::open(stream).is_none());
    assert!(!is_unavailable_playlist_stream(stream));
    assert_eq!(
        saved_open_failure(stream).unwrap().message,
        Failure::AccountClosed.message()
    );
    // The schedule can also close between PlaybackInfo and the first range.
    assert!(DirectStream::open(stream).is_none());
    assert!(!is_unavailable_playlist_stream(stream));
    assert_eq!(
        saved_open_failure(stream).unwrap().message,
        Failure::AccountClosed.message()
    );
    assert!(DirectStream::open(stream).is_some());
    assert!(saved_open_failure(stream).is_none());
    assert!(calls.join().unwrap()[2].line.contains("PlaybackInfo"));
}

#[test]
fn closed_hours_return_the_queue_with_the_next_good_policy() {
    let dir = tempfile::tempdir().unwrap();
    let (address, calls) = serve(vec![
        (200, account()),
        (200, item_page()),
        (200, playback_info("cut")),
        (403, vec![]),
        body(r#"{"Items":[]}"#),
        body(&json!({"Id":ID,"Name":"A Night at Sea","Type":"Movie"}).to_string()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(&mut client, policy(&dir, false));
    request(&mut client, json!({"action":"resume"}));
    let queued = request(&mut client, json!({"action":"enqueue","id":ID}))["queued"].clone();
    assert_eq!(queued[0]["id"], ID);
    let mut settings = policy(&dir, false);
    settings["libraries"] = true.into();
    assert_eq!(
        request(&mut client, settings.clone())["error"],
        Failure::AccountClosed.message()
    );
    let refused = request(&mut client, json!({"action":"play","lookup":true,"id":ID}));
    assert_eq!(refused["error"], Failure::AccountClosed.message());
    assert!(!refused.to_string().contains("Night at Sea"));
    assert_eq!(request(&mut client, settings)["queued"], queued);
    calls.join().unwrap();
}

#[test]
fn closed_library_in_a_mixed_saved_list_only_hides_its_row() {
    let dir = tempfile::tempdir().unwrap();
    let root = Uuid::from_u128(42);
    let other = Uuid::from_u128(43);
    let mut rows: Value = serde_json::from_slice(&page("cut")).unwrap();
    let mut copy = rows["Items"][0].clone();
    copy["Id"] = json!(other);
    rows["Items"].as_array_mut().unwrap().push(copy);
    let views = json!({"Items":[{"Id":root,"Type":"CollectionFolder","Name":"Films"}]});
    let (address, calls) = serve(vec![
        (200, account()),
        body(&views.to_string()),
        body(&rows.to_string()),
        (404, vec![]),
        body(&views["Items"].to_string()),
        body(&json!({"Id":Uuid::from_u128(1),"Policy":{"EnableAllFolders":true}}).to_string()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["private_libraries"] = json!([Uuid::from_u128(5)]);
    let profile = request(&mut client, settings)["playlistProfile"].clone();
    let pin = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"cut"});
    let mut next = pin.clone();
    next["item"] = json!(other);
    let batch = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[pin,next]}),
    );
    let streams = batch["playlistStreams"].as_array().expect("mixed list");
    let closed = streams[0].as_str().unwrap();
    assert!(is_unavailable_playlist_stream(closed));
    assert_eq!(direct_play_title(closed), None);
    assert_eq!(
        direct_play_title(streams[1].as_str().unwrap()).as_deref(),
        Some("A Night at Sea")
    );
    calls.join().unwrap();
}

#[test]
fn guard_1667_private_queue_cannot_cross_the_policy_boundary() {
    held_after_failure(true, 200);
}

#[test]
fn review_1667_a_bad_held_row_does_not_close_the_library() {
    held_after_failure(false, 503);
}

#[test]
fn review_1667_a_later_outage_replaces_the_hours_message() {
    held_after_failure(false, 0);
}

fn held_after_failure(private: bool, status: u16) {
    let dir = tempfile::tempdir().unwrap();
    let mut replies = vec![
        (200, account()),
        (200, item_page()),
        (200, playback_info("cut")),
        (403, vec![]),
    ];
    if status == 0 {
        replies.push((503, vec![]));
    } else {
        replies.push(body(r#"{"Items":[]}"#));
        if private {
            replies.push(body(
                &json!({"Id":ID,"Name":"A Night at Sea","Type":"Movie"}).to_string(),
            ));
        } else {
            replies.push((status, vec![]));
        }
    }
    let (address, _) = serve(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(&mut client, policy(&dir, private));
    request(&mut client, json!({"action":"recent","browse":true}));
    let queued = request(&mut client, json!({"action":"enqueue","id":ID}));
    assert_eq!(queued["queued"][0]["id"], ID, "{queued}");
    let mut settings = policy(&dir, private);
    settings["libraries"] = true.into();
    assert_eq!(
        request(&mut client, settings.clone())["error"],
        Failure::AccountClosed.message()
    );
    settings["private_session"] = false.into();
    let reply = request(&mut client, settings);
    if status == 0 {
        let reply = request(&mut client, json!({"action":"resume"}));
        assert_eq!(reply["error"], Failure::Unavailable.message());
    } else {
        assert!(reply["error"].is_null(), "{reply}");
        assert!(client.queue.entries().is_empty());
        assert!(!reply["queued"].to_string().contains(ID));
    }
}

#[test]
fn review_1667_saved_list_with_no_hidden_libraries_still_checks_access() {
    let dir = tempfile::tempdir().unwrap();
    let (address, calls) = serve(vec![
        (200, account()),
        (200, page("cut")),
        body(&json!({"Id":Uuid::from_u128(1),"Policy":{"EnableAllFolders":false}}).to_string()),
        (404, vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    let pin = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"cut"});
    let batch = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[pin]}),
    );
    let stream = batch["playlistStreams"][0].as_str().unwrap();
    assert_eq!(direct_play_title(stream), None);
    assert!(is_unavailable_playlist_stream(stream));
    assert!(
        calls.join().unwrap()[3]
            .line
            .contains(&format!("/Items/{ID} "))
    );
}

#[test]
fn review_1667_chosen_missing_title_reports_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let (address, _) = serve(vec![
        (200, account()),
        body(r#"{"Items":[]}"#),
        body(r#"{"Items":[]}"#),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    let pin = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"cut"});
    let batch = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[pin]}),
    );
    let stream = batch["playlistStreams"][0].as_str().unwrap();
    assert!(DirectStream::open(stream).is_none());
    assert!(is_unavailable_playlist_stream(stream));
    assert_eq!(unavailable_reason(stream), "Jellyfin item unavailable");
    assert_eq!(
        saved_open_failure(stream).unwrap().message,
        Failure::NotListed.message()
    );
}

#[test]
fn review_1667_failed_streams_other_than_hours_are_skippable() {
    // The words of the row (#1822). 200 is an answer that is no answer. 401 can be a closed library.
    for (status, away) in [
        (401, false),
        (404, false),
        (200, false),
        (429, true),
        (500, true),
        (503, true),
        (504, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (address, _) = serve(vec![(200, account()), (200, page("cut")), (status, vec![])]);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
        let pin = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"cut"});
        let batch = request(
            &mut client,
            json!({"action":"prepareplaylist","sources":[pin]}),
        );
        let stream = batch["playlistStreams"][0].as_str().unwrap();
        assert!(DirectStream::open(stream).is_none());
        assert!(is_unavailable_playlist_stream(stream), "{status}");
        let reason = if away {
            "Jellyfin server unavailable"
        } else {
            "Jellyfin item unavailable"
        };
        assert_eq!(unavailable_reason(stream), reason, "{status}");
        assert_eq!(server_unavailable(stream).is_some(), away, "{status}");
        // Only a title that was refused lets the queue go on.
        assert_eq!(
            saved_open_failure(stream).is_some(),
            status == 404,
            "{status}"
        );
    }
}

#[test]
fn narrow_1667_saved_answers_last_until_the_account_policy_changes() {
    let dir = tempfile::tempdir().unwrap();
    let folders = |root: u128| {
        body(
            &json!({"Id":Uuid::from_u128(1),"Policy":{"EnableAllFolders":false,
            "EnabledFolders":[Uuid::from_u128(root)]}})
            .to_string(),
        )
    };
    let (address, calls) = serve(vec![
        (200, account()),
        (200, page("cut")),
        folders(2),
        body(&json!({"Id":ID,"Name":"A Night at Sea","Type":"Movie"}).to_string()),
        (200, page("cut")),
        folders(2),
        (200, page("cut")),
        folders(3),
        (404, vec![]),
        (200, page("cut")),
        folders(3),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    let pin = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"cut"});
    for closed in [false, false, true, true] {
        let batch = request(
            &mut client,
            json!({"action":"prepareplaylist","sources":[pin,pin]}),
        );
        for stream in batch["playlistStreams"].as_array().unwrap() {
            assert_eq!(
                is_unavailable_playlist_stream(stream.as_str().unwrap()),
                closed
            );
        }
    }
    let calls = calls.join().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|r| r.line.contains("/Users/Me "))
            .count(),
        4
    );
    assert_eq!(
        calls
            .iter()
            .filter(|r| r.line.contains(&format!("/Items/{ID} ")))
            .count(),
        2
    );
}

#[test]
fn narrow_1667_account_failure_keeps_both_saved_rows() {
    saved_probe_failure(502);
}

#[test]
fn narrow_1667_one_bad_item_keeps_both_saved_rows() {
    saved_probe_failure(503);
}

fn saved_probe_failure(status: u16) {
    let dir = tempfile::tempdir().unwrap();
    let other = Uuid::from_u128(42);
    let mut rows: Value = serde_json::from_slice(&page("cut")).unwrap();
    let mut copy = rows["Items"][0].clone();
    copy["Id"] = json!(other);
    rows["Items"].as_array_mut().unwrap().push(copy);
    let mut replies = vec![(200, account()), body(&rows.to_string())];
    if status == 502 {
        replies.push((502, br#"{"Policy":null}"#.to_vec()));
    } else {
        replies.push(body(
            &json!({"Id":Uuid::from_u128(1),"Policy":{"EnableAllFolders":false}}).to_string(),
        ));
        replies.push((503, vec![]));
        replies.push(body(&rows["Items"][1].to_string()));
    }
    let (address, calls) = serve(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    let pin = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"cut"});
    let mut next = pin.clone();
    next["item"] = json!(other);
    let reply = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[pin,next]}),
    );
    let streams = reply["playlistStreams"].as_array().expect("both rows");
    assert_eq!(streams.len(), 2);
    for stream in streams {
        assert!(direct_play_title(stream.as_str().unwrap()).is_some());
    }
    let calls = calls.join().unwrap();
    assert!(calls[2].line.contains("/Users/Me "));
    if status == 503 {
        assert_eq!(calls.len(), 5);
    }
}

#[test]
fn narrow_1667_account_reason_fits_the_linux_toast() {
    assert!(Failure::AccountClosed.message().chars().count() <= 72);
}

#[test]
fn picked_videos_keep_their_order_and_name_only_visible_version_choices() {
    let dir = tempfile::tempdir().unwrap();
    let id = |n: u128| Uuid::from_u128(n);
    let source = |edition: &str| {
        let info: Value = serde_json::from_slice(&playback_info(edition)).unwrap();
        info["MediaSources"][0].clone()
    };
    let rows = json!({"Items":[
        {"Id":id(11),"Name":"First","Type":"Video","MediaSources":[source("one")]},
        {"Id":id(12),"Name":"Two cuts","Type":"Movie","MediaSources":[source("a"),source("b")]},
        {"Id":id(13),"Name":"Third","Type":"Video","MediaSources":[source("three")]},
        {"Id":id(14),"Name":"Song","Type":"Audio","MediaSources":[source("song")]}]});
    let (address, calls) = serve(vec![(200, account()), body(&rows.to_string())]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"].clone();
    let ask = |videos: Vec<Uuid>| json!({"action":"captureplaylist","streams":[],"videos":videos});
    // 15 is not in the answer: the server no longer lists it.
    let reply = request(
        &mut client,
        ask(vec![id(13), id(12), id(15), id(14), id(11)]),
    );
    let entry = |label: &str, item: Uuid, edition: &str| {
        json!({"label":label,"source":
            {"kind":"jellyfin","profile":profile,"item":item,"edition":edition}})
    };
    assert_eq!(
        reply["playlistEntries"],
        json!([
            entry("Third", id(13), "three"),
            entry("First", id(11), "one")
        ]),
        "{reply}"
    );
    assert_eq!(
        reply["playlistVersionChoices"],
        json!([{"item":id(12),"label":"Two cuts"}]),
        "{reply}"
    );
    assert!(request(&mut client, ask(vec![]))["error"].is_string());
    assert_eq!(calls.join().unwrap().len(), 2);
}

#[derive(Clone)]
enum AncestryFault {
    Status(u16),
    Body(u16, Vec<u8>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FolderListMode {
    Normal,
    Status(u16),
    Delay(Duration),
    Hang,
}

type FolderNode = (Uuid, &'static str, String, Vec<String>);
type ServerHook = Box<dyn FnOnce() + Send>;

struct SavedFolderWorld {
    folders: Mutex<HashMap<Uuid, FolderNode>>,
    videos: Mutex<Vec<Value>>,
    faults: Mutex<HashMap<Uuid, AncestryFault>>,
    all_ancestors: Mutex<Option<AncestryFault>>,
    folder_list_mode: Mutex<FolderListMode>,
    folder_list_signal: Condvar,
    playback_fault: Mutex<Option<u16>>,
    before_users_me: Mutex<Option<ServerHook>>,
    ancestors_log: Mutex<Vec<Uuid>>,
    folder_list_requests: AtomicUsize,
    image_requests: AtomicUsize,
    stop: AtomicBool,
}

struct SavedFolderServer {
    url: String,
    world: Arc<SavedFolderWorld>,
}

impl Drop for SavedFolderServer {
    fn drop(&mut self) {
        self.world.stop.store(true, Ordering::SeqCst);
        self.world.folder_list_signal.notify_all();
    }
}

impl SavedFolderServer {
    const LIBRARY: Uuid = Uuid::from_u128(0xa1);
    const PRIVATE_LIBRARY: Uuid = Uuid::from_u128(0xa2);
    const MUSIC_LIBRARY: Uuid = Uuid::from_u128(0xa3);
    const TRIPS: Uuid = Uuid::from_u128(0x10);
    const BEACH: Uuid = Uuid::from_u128(0x11);
    const DEEP: Uuid = Uuid::from_u128(0x12);
    const LETTER_X: Uuid = Uuid::from_u128(0x15);
    const CLOUDY: Uuid = Uuid::from_u128(0x16);

    fn start() -> Self {
        let folders = HashMap::from([
            (
                Self::TRIPS,
                (Self::LIBRARY, "Folder", "Trips".to_owned(), Vec::new()),
            ),
            (
                Self::BEACH,
                (Self::TRIPS, "Folder", "Beach".to_owned(), Vec::new()),
            ),
            (
                Self::DEEP,
                (Self::BEACH, "Folder", "Deep".to_owned(), Vec::new()),
            ),
            (
                Self::LETTER_X,
                (Self::LIBRARY, "Folder", "X".to_owned(), Vec::new()),
            ),
            (
                Self::CLOUDY,
                (Self::LIBRARY, "Folder", "Cloudy".to_owned(), Vec::new()),
            ),
        ]);
        let world = Arc::new(SavedFolderWorld {
            folders: Mutex::new(folders),
            videos: Mutex::new(Vec::new()),
            faults: Mutex::new(HashMap::new()),
            all_ancestors: Mutex::new(None),
            folder_list_mode: Mutex::new(FolderListMode::Normal),
            folder_list_signal: Condvar::new(),
            playback_fault: Mutex::new(None),
            before_users_me: Mutex::new(None),
            ancestors_log: Mutex::new(Vec::new()),
            folder_list_requests: AtomicUsize::new(0),
            image_requests: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::clone(&world);
        thread::spawn(move || {
            while !served.stop.load(Ordering::SeqCst) {
                let Ok((stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                let world = Arc::clone(&served);
                thread::spawn(move || world.answer(stream));
            }
        });
        Self { url, world }
    }

    fn add_video(&self, id: Uuid, parent: Uuid, title: &str, tag_prefix: &str) {
        let info: Value = serde_json::from_slice(&playback_info("cut")).unwrap();
        self.world.videos.lock().unwrap().push(json!({
            "Id": id.simple().to_string(),
            "ParentId": parent.simple().to_string(),
            "Name": title,
            "Type": "Movie",
            "ImageTags": {
                "Primary": format!("{tag_prefix}-primary"),
                "Thumb": format!("{tag_prefix}-thumb")
            },
            "MediaSources": info["MediaSources"],
        }));
    }

    fn add_song(&self, id: Uuid, album: Uuid, title: &str) {
        let sources = json!([{
            "Id": "cut",
            "Protocol": "File",
            "SupportsDirectPlay": true,
            "Container": "flac",
            "MediaStreams": [{"Type": "Audio", "Index": 0, "IsExternal": false}],
        }]);
        self.world.videos.lock().unwrap().push(json!({
            "Id": id.simple().to_string(),
            "ParentId": album.simple().to_string(),
            "Name": title,
            "Type": "Audio",
            "MediaSources": sources,
        }));
    }

    fn add_folder(&self, id: Uuid, parent: Uuid, name: &str) {
        self.world
            .folders
            .lock()
            .unwrap()
            .insert(id, (parent, "Folder", name.to_owned(), Vec::new()));
    }

    fn add_labelled_video(&self, id: Uuid, parent: Uuid, title: &str, tag: &str) {
        let info: Value = serde_json::from_slice(&playback_info("cut")).unwrap();
        self.world.videos.lock().unwrap().push(json!({
            "Id": id.simple().to_string(),
            "ParentId": parent.simple().to_string(),
            "Name": title,
            "Type": "Movie",
            "Tags": [tag],
            "MediaSources": info["MediaSources"],
        }));
    }

    fn add_episode(&self, id: Uuid, parent: Uuid, season: Uuid, title: &str) {
        let info: Value = serde_json::from_slice(&playback_info("cut")).unwrap();
        self.world.videos.lock().unwrap().push(json!({
            "Id": id.simple().to_string(),
            "ParentId": parent.simple().to_string(),
            "SeasonId": season.simple().to_string(),
            "Name": title,
            "Type": "Episode",
            "MediaSources": info["MediaSources"],
        }));
    }

    fn add_season(&self, id: Uuid, parent: Uuid, name: &str) {
        self.world
            .folders
            .lock()
            .unwrap()
            .insert(id, (parent, "Season", name.to_owned(), Vec::new()));
    }

    fn add_album(&self, id: Uuid, parent: Uuid, name: &str) {
        self.world
            .folders
            .lock()
            .unwrap()
            .insert(id, (parent, "MusicAlbum", name.to_owned(), Vec::new()));
    }

    fn add_artist(&self, id: Uuid, parent: Uuid, name: &str) {
        self.world
            .folders
            .lock()
            .unwrap()
            .insert(id, (parent, "MusicArtist", name.to_owned(), Vec::new()));
    }

    fn mark_folder(&self, id: Uuid, adult: bool) {
        let mut folders = self.world.folders.lock().unwrap();
        let entry = folders.get_mut(&id).expect("known folder");
        entry.3 = if adult {
            vec!["Adult".to_owned()]
        } else {
            Vec::new()
        };
    }

    fn rename_folder(&self, id: Uuid, name: &str) {
        let mut folders = self.world.folders.lock().unwrap();
        folders.get_mut(&id).expect("known folder").2 = name.to_owned();
    }

    fn set_fault(&self, item: Uuid, fault: Option<AncestryFault>) {
        let mut faults = self.world.faults.lock().unwrap();
        match fault {
            Some(fault) => {
                faults.insert(item, fault);
            }
            None => {
                faults.remove(&item);
            }
        }
    }

    fn set_folder_list_mode(&self, mode: FolderListMode) {
        *self.world.folder_list_mode.lock().unwrap() = mode;
        self.world.folder_list_signal.notify_all();
    }

    fn set_folder_list_fault(&self, status: Option<u16>) {
        self.set_folder_list_mode(status.map_or(FolderListMode::Normal, FolderListMode::Status));
    }

    fn set_playback_fault(&self, status: Option<u16>) {
        *self.world.playback_fault.lock().unwrap() = status;
    }

    fn set_before_users_me(&self, hook: impl FnOnce() + Send + 'static) {
        *self.world.before_users_me.lock().unwrap() = Some(Box::new(hook));
    }

    fn take_ancestors_log(&self) -> Vec<Uuid> {
        std::mem::take(&mut self.world.ancestors_log.lock().unwrap())
    }
}

impl SavedFolderWorld {
    fn answer(&self, mut stream: TcpStream) {
        let req = read_request(&stream);
        let path = req
            .line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .replace("%2C", ",");
        let (status, body, headers) = self.reply(&path);
        let _ = write!(
            stream,
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
            body.len()
        )
        .and_then(|()| stream.write_all(&body));
    }

    fn reply(&self, path: &str) -> (u16, Vec<u8>, &'static str) {
        let query = |name: &str| {
            path.split(['?', '&'])
                .filter_map(|part| part.strip_prefix(name)?.strip_prefix('='))
                .next()
                .map(str::to_owned)
        };
        let library_row = |id: Uuid, name: &str, collection: &str| {
            json!({
                "Id": id.simple().to_string(),
                "Name": name,
                "Type": "CollectionFolder",
                "CollectionType": collection,
            })
        };
        let root_of = |id: Uuid| match id {
            SavedFolderServer::LIBRARY => Some(library_row(id, "Films", "movies")),
            SavedFolderServer::PRIVATE_LIBRARY => Some(library_row(id, "Vault", "movies")),
            SavedFolderServer::MUSIC_LIBRARY => Some(library_row(id, "Records", "music")),
            _ => None,
        };
        if path == "/Users/AuthenticateByName" {
            return (200, account(), "");
        }
        if path == "/Users/Me" {
            let hook = self.before_users_me.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
            let me = json!({"Id": Uuid::from_u128(1), "Policy": {"EnableAllFolders": true}});
            return (200, me.to_string().into_bytes(), "");
        }
        if path.starts_with("/UserViews") {
            let views = json!({
                "Items": [
                    library_row(SavedFolderServer::LIBRARY, "Films", "movies"),
                    library_row(SavedFolderServer::PRIVATE_LIBRARY, "Vault", "movies"),
                    library_row(SavedFolderServer::MUSIC_LIBRARY, "Records", "music"),
                ],
                "TotalRecordCount": 3,
            });
            return (200, views.to_string().into_bytes(), "");
        }
        if let Some(included) = query("includeItemTypes") {
            self.folder_list_requests.fetch_add(1, Ordering::SeqCst);
            let mode = *self.folder_list_mode.lock().unwrap();
            match mode {
                FolderListMode::Normal => {}
                FolderListMode::Status(status) => return (status, Vec::new(), ""),
                FolderListMode::Delay(delay) => {
                    let deadline = Instant::now() + delay;
                    let mut guard = self.folder_list_mode.lock().unwrap();
                    while !self.stop.load(Ordering::SeqCst) {
                        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                            break;
                        };
                        if rem.is_zero() {
                            break;
                        }
                        let (next, _) = self.folder_list_signal.wait_timeout(guard, rem).unwrap();
                        guard = next;
                    }
                }
                FolderListMode::Hang => {
                    let mut guard = self.folder_list_mode.lock().unwrap();
                    while *guard == FolderListMode::Hang && !self.stop.load(Ordering::SeqCst) {
                        guard = self.folder_list_signal.wait(guard).unwrap();
                    }
                    if self.stop.load(Ordering::SeqCst) {
                        return (503, Vec::new(), "");
                    }
                }
            }
            let wanted_types: HashSet<&str> = included.split(',').collect();
            let mut list: Vec<(Uuid, FolderNode)> = self
                .folders
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, (_, kind, _, _))| wanted_types.contains(*kind))
                .map(|(&id, node)| (id, node.clone()))
                .collect();
            list.sort_unstable_by_key(|(id, _)| *id);
            let total = list.len();
            let start = query("startIndex")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let limit = query("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(total);
            let rows: Vec<Value> = list
                .into_iter()
                .skip(start)
                .take(limit)
                .map(|(id, (parent, kind, name, tags))| {
                    json!({
                        "Id": id.simple().to_string(),
                        "ParentId": parent.simple().to_string(),
                        "Name": name,
                        "Type": kind,
                        "IsFolder": true,
                        "Tags": tags,
                    })
                })
                .collect();
            let reply = json!({"Items": rows, "TotalRecordCount": total});
            return (200, reply.to_string().into_bytes(), "");
        }
        if let Some((_, raw_item)) = path
            .strip_suffix("/Ancestors")
            .and_then(|prefix| prefix.rsplit_once('/'))
        {
            let item = Uuid::parse_str(raw_item).unwrap();
            self.ancestors_log.lock().unwrap().push(item);
            let fault = self
                .faults
                .lock()
                .unwrap()
                .get(&item)
                .cloned()
                .or_else(|| self.all_ancestors.lock().unwrap().clone());
            if let Some(fault) = fault {
                return match fault {
                    AncestryFault::Status(code) => (code, Vec::new(), ""),
                    AncestryFault::Body(code, bytes) => (code, bytes, ""),
                };
            }
            let videos = self.videos.lock().unwrap().clone();
            let folders = self.folders.lock().unwrap().clone();
            let Some(video) = videos
                .iter()
                .find(|row| row["Id"].as_str() == Some(raw_item))
            else {
                return (404, Vec::new(), "");
            };
            let mut chain = Vec::new();
            let mut current = video["ParentId"]
                .as_str()
                .and_then(|raw| Uuid::parse_str(raw).ok());
            let mut matched_root = None;
            while let Some(folder_id) = current {
                if let Some(lib) = root_of(folder_id) {
                    matched_root = Some(lib);
                    break;
                }
                let Some((parent, kind, name, tags)) = folders.get(&folder_id) else {
                    break;
                };
                chain.push(json!({
                    "Id": folder_id.simple().to_string(),
                    "ParentId": parent.simple().to_string(),
                    "Name": name,
                    "Type": kind,
                    "IsFolder": true,
                    "Tags": tags,
                }));
                current = Some(*parent);
            }
            chain.push(
                matched_root
                    .unwrap_or_else(|| library_row(SavedFolderServer::LIBRARY, "Films", "movies")),
            );
            return (200, Value::Array(chain).to_string().into_bytes(), "");
        }
        if let Some((_, raw_item)) = path
            .strip_suffix("/PlaybackInfo")
            .and_then(|prefix| prefix.rsplit_once('/'))
        {
            if let Some(status) = *self.playback_fault.lock().unwrap() {
                return (status, Vec::new(), "");
            }
            if let Some(song) = self
                .videos
                .lock()
                .unwrap()
                .iter()
                .find(|row| row["Id"].as_str() == Some(raw_item) && row["Type"] == "Audio")
                .cloned()
            {
                let info = json!({"MediaSources": song["MediaSources"]});
                return (200, info.to_string().into_bytes(), "");
            }
            return (200, playback_info("cut"), "");
        }
        if path.starts_with("/Videos/") || path.starts_with("/Audio/") {
            return (206, vec![7], PROBE);
        }
        if path.contains("/Images/") {
            self.image_requests.fetch_add(1, Ordering::SeqCst);
            let mut jpg = Vec::new();
            let pixels = image::RgbImage::from_pixel(16, 9, image::Rgb([12, 34, 56]));
            image::codecs::jpeg::JpegEncoder::new(&mut jpg)
                .encode_image(&pixels)
                .unwrap();
            return (200, jpg, "Content-Type: image/jpeg\r\n");
        }
        if let Some(ids) = query("ids") {
            let wanted: HashSet<&str> = ids.split(',').collect();
            let rows: Vec<Value> = self
                .videos
                .lock()
                .unwrap()
                .iter()
                .filter(|row| row["Id"].as_str().is_some_and(|id| wanted.contains(id)))
                .cloned()
                .collect();
            let reply = json!({"Items": rows, "TotalRecordCount": rows.len()});
            return (200, reply.to_string().into_bytes(), "");
        }
        (404, Vec::new(), "")
    }
}

fn wait_for_saved_folders(client: &mut Jellyfin) -> Value {
    let deadline = Instant::now() + SERVER_WAIT;
    loop {
        let reply = request(client, json!({"action": "folders"}));
        assert!(reply["error"].is_null(), "{reply}");
        if reply["folders"] != "loading" {
            return reply;
        }
        assert!(Instant::now() < deadline, "folder list did not settle");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn saved_playlist_and_queue_hide_videos_whose_parent_folder_was_hidden_since() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let secret = Uuid::from_u128(0x701);
    let open = Uuid::from_u128(0x702);
    let letter = Uuid::from_u128(0x703);
    server.add_video(secret, SavedFolderServer::DEEP, "Private Cove", "secret");
    server.add_video(open, SavedFolderServer::TRIPS, "Harbour Morning", "open");
    server.add_video(letter, SavedFolderServer::LETTER_X, "Xenos", "letter");

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();

    let pin = |item: Uuid| {
        json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        })
    };

    // Before the folder is marked adult, all three videos open in the same session.
    let initial = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(secret), pin(open), pin(letter)]}),
    );
    let initial_streams = initial["playlistStreams"].as_array().unwrap();
    assert_eq!(
        direct_play_title(initial_streams[0].as_str().unwrap()).as_deref(),
        Some("Private Cove")
    );

    // An ancestor folder two levels above `secret` is labelled adult on the server afterwards.
    server.mark_folder(SavedFolderServer::BEACH, true);
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 1);
    assert_eq!(
        direct_play_title(initial_streams[0].as_str().unwrap()),
        None
    );

    let prepared = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(secret), pin(open), pin(letter)]}),
    );
    let streams = prepared["playlistStreams"].as_array().expect("three rows");
    assert_eq!(streams.len(), 3);
    let hidden_stream = streams[0].as_str().unwrap();
    let open_stream = streams[1].as_str().unwrap();
    let letter_stream = streams[2].as_str().unwrap();

    assert!(is_unavailable_playlist_stream(hidden_stream));
    assert_eq!(direct_play_title(hidden_stream), None);
    assert_eq!(unavailable_title(hidden_stream), None);
    assert_eq!(
        unavailable_reason(hidden_stream),
        "Jellyfin item unavailable"
    );
    assert!(server_unavailable(hidden_stream).is_none());
    for leaked in [
        "Private Cove",
        "secret-primary",
        "secret-thumb",
        &secret.simple().to_string(),
        "cut",
        server.url.as_str(),
    ] {
        assert!(
            !prepared.to_string().contains(leaked),
            "prepared playlist leaked {leaked}"
        );
    }

    assert_eq!(
        request(
            &mut client,
            json!({"action": "activateplaylist", "batch": prepared["playlistBatch"]})
        ),
        json!({})
    );
    let thumb = request(
        &mut client,
        json!({"action": "playlistthumbnail", "stream": hidden_stream}),
    );
    assert_eq!(thumb["images"], json!({}));
    assert_eq!(server.world.image_requests.load(Ordering::SeqCst), 0);
    assert!(DirectStream::open(hidden_stream).is_none());
    assert_eq!(unavailable_title(hidden_stream), None);

    // Other rows, including a folder named just "X" (#1741), stay in place and play.
    assert!(!is_unavailable_playlist_stream(open_stream));
    assert_eq!(
        direct_play_title(open_stream).as_deref(),
        Some("Harbour Morning")
    );
    assert!(DirectStream::open(open_stream).is_some());
    assert!(!is_unavailable_playlist_stream(letter_stream));
    assert_eq!(direct_play_title(letter_stream).as_deref(), Some("Xenos"));
    assert!(DirectStream::open(letter_stream).is_some());

    // The saved queue of the last exit (`authorize_resume_pins`) enforces the same parent-folder check.
    let refs = [secret, open].map(|item| crate::queue_resume::JellyfinRef {
        profile: profile.clone(),
        item,
        edition: "cut".to_owned(),
    });
    let queue_streams = client.authorize_resume_pins(&refs).expect("restored queue");
    assert_eq!(queue_streams.len(), 2);
    assert!(is_unavailable_playlist_stream(&queue_streams[0]));
    assert_eq!(direct_play_title(&queue_streams[0]), None);
    assert_eq!(
        unavailable_reason(&queue_streams[0]),
        "Jellyfin item unavailable"
    );
    assert!(DirectStream::open(&queue_streams[0]).is_none());
    assert!(!is_unavailable_playlist_stream(&queue_streams[1]));
    assert_eq!(
        direct_play_title(&queue_streams[1]).as_deref(),
        Some("Harbour Morning")
    );
    assert!(DirectStream::open(&queue_streams[1]).is_some());

    // A folder hidden by an adult name ("XXX") also refuses retry, and unmarking restores it via reopen.
    server.mark_folder(SavedFolderServer::BEACH, false);
    server.rename_folder(SavedFolderServer::BEACH, "XXX");
    assert!(DirectStream::open(hidden_stream).is_none());
    assert_eq!(direct_play_title(hidden_stream), None);

    server.rename_folder(SavedFolderServer::BEACH, "Beach");
    assert!(DirectStream::open(hidden_stream).is_some());
    assert_eq!(
        direct_play_title(hidden_stream).as_deref(),
        Some("Private Cove")
    );

    // Hiding the folder again revokes the restored row on the next reopen and wipes its title.
    server.mark_folder(SavedFolderServer::BEACH, true);
    assert!(DirectStream::open(hidden_stream).is_none());
    assert!(is_unavailable_playlist_stream(hidden_stream));
    assert_eq!(direct_play_title(hidden_stream), None);
    assert_eq!(unavailable_title(hidden_stream), None);
}

#[test]
fn saved_row_whose_folders_cannot_be_checked_stays_in_place_and_indicates_unverified() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let unchecked_item = Uuid::from_u128(0x801);
    let hidden_item = Uuid::from_u128(0x802);
    let open_item = Uuid::from_u128(0x803);
    server.add_video(
        unchecked_item,
        SavedFolderServer::CLOUDY,
        "Cloudy Pier",
        "cloudy",
    );
    server.add_video(
        hidden_item,
        SavedFolderServer::DEEP,
        "Private Cove",
        "secret",
    );
    server.add_video(
        open_item,
        SavedFolderServer::TRIPS,
        "Harbour Morning",
        "open",
    );
    server.mark_folder(SavedFolderServer::BEACH, true);

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    let pin = |item: Uuid| {
        json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        })
    };

    for fault in [
        AncestryFault::Status(500),
        AncestryFault::Body(200, b"{}".to_vec()),
    ] {
        server.set_fault(unchecked_item, Some(fault));
        let prepared = request(
            &mut client,
            json!({
                "action": "prepareplaylist",
                "sources": [pin(unchecked_item), pin(hidden_item), pin(open_item)]
            }),
        );
        let streams = prepared["playlistStreams"]
            .as_array()
            .expect("playlist stays");
        assert_eq!(streams.len(), 3);
        let unchecked = streams[0].as_str().unwrap();
        let hidden = streams[1].as_str().unwrap();
        let open = streams[2].as_str().unwrap();

        // Unverified row stays in place, leaks nothing, and states it could not be checked.
        assert!(is_unavailable_playlist_stream(unchecked));
        assert_eq!(direct_play_title(unchecked), None);
        assert_eq!(unavailable_title(unchecked), None);
        assert!(
            !prepared.to_string().contains("Cloudy Pier")
                && !prepared.to_string().contains("cloudy-primary")
                && !prepared
                    .to_string()
                    .contains(&unchecked_item.simple().to_string())
        );
        assert_ne!(unavailable_reason(unchecked), unavailable_reason(hidden));
        assert_eq!(unavailable_reason(unchecked), "Jellyfin check unavailable");
        assert!(server_unavailable(unchecked).is_some());
        assert!(saved_open_failure(unchecked).is_none());

        // Hidden row reads as unavailable item, without the unverified diagnostic.
        assert!(is_unavailable_playlist_stream(hidden));
        assert_eq!(unavailable_reason(hidden), "Jellyfin item unavailable");
        assert!(server_unavailable(hidden).is_none());

        // Verified open row remains untouched and plays.
        assert!(!is_unavailable_playlist_stream(open));
        assert_eq!(direct_play_title(open).as_deref(), Some("Harbour Morning"));
        assert_eq!(
            request(
                &mut client,
                json!({"action": "activateplaylist", "batch": prepared["playlistBatch"]})
            ),
            json!({})
        );
        assert!(DirectStream::open(open).is_some());
        assert_eq!(
            request(
                &mut client,
                json!({"action": "playlistthumbnail", "stream": unchecked})
            )["images"],
            json!({})
        );

        // Retry while still uncheckable keeps the unverified state; once verified hidden or open, it updates.
        assert!(DirectStream::open(unchecked).is_none());
        assert_eq!(unavailable_reason(unchecked), "Jellyfin check unavailable");
        assert!(server_unavailable(unchecked).is_some());
    }

    // Creating a playlist or folder queue with an uncheckable row does not fail the whole list.
    server.set_fault(unchecked_item, Some(AncestryFault::Status(500)));
    let captured = request(
        &mut client,
        json!({
            "action": "captureplaylist",
            "streams": [],
            "videos": [unchecked_item, hidden_item, open_item]
        }),
    );
    let entries = captured["playlistEntries"]
        .as_array()
        .expect("capture succeeds");
    assert_eq!(entries.len(), 2, "{captured}");
    assert_eq!(entries[0]["label"], "Jellyfin title");
    assert!(!captured.to_string().contains("Cloudy Pier"));
    assert_eq!(entries[1]["label"], "Harbour Morning");

    let folder_play = request(
        &mut client,
        json!({
            "action": "play",
            "id": open_item.simple().to_string(),
            "lookup": true,
            "folder": [unchecked_item, hidden_item, open_item]
        }),
    );
    let folder_streams = folder_play["playlistStreams"]
        .as_array()
        .expect("folder queue succeeds");
    assert_eq!(folder_streams.len(), 2, "{folder_play}");
    assert_eq!(folder_play["playlistIndex"], 1);
    let folder_unchecked = folder_streams[0].as_str().unwrap();
    assert!(is_unavailable_playlist_stream(folder_unchecked));
    assert_eq!(
        unavailable_reason(folder_unchecked),
        "Jellyfin check unavailable"
    );
    assert!(!folder_play.to_string().contains("Cloudy Pier"));
    assert_eq!(
        direct_play_title(folder_streams[1].as_str().unwrap()).as_deref(),
        Some("Harbour Morning")
    );

    // Once ancestry answers and reveals a hidden folder, retry switches to the hidden state without leaking.
    let prepared = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(unchecked_item)]}),
    );
    request(
        &mut client,
        json!({"action": "activateplaylist", "batch": prepared["playlistBatch"]}),
    );
    let retry_row = prepared["playlistStreams"][0].as_str().unwrap();
    assert_eq!(unavailable_reason(retry_row), "Jellyfin check unavailable");
    server.set_fault(unchecked_item, None);
    server.mark_folder(SavedFolderServer::CLOUDY, true);
    assert!(DirectStream::open(retry_row).is_none());
    assert_eq!(unavailable_reason(retry_row), "Jellyfin item unavailable");
    assert!(server_unavailable(retry_row).is_none());

    // And once the folder is visible, retry opens it.
    server.mark_folder(SavedFolderServer::CLOUDY, false);
    assert!(DirectStream::open(retry_row).is_some());
    assert_eq!(direct_play_title(retry_row).as_deref(), Some("Cloudy Pier"));
}

#[test]
fn saved_playlist_folder_checks_deduplicate_parents_and_bound_requests_and_outages() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    server.set_folder_list_fault(Some(500));
    let mut pins = Vec::new();
    let mut shared_items = Vec::new();
    for idx in 0..40u128 {
        let item = Uuid::from_u128(0x2000 + idx);
        server.add_video(
            item,
            SavedFolderServer::TRIPS,
            &format!("Shared {idx}"),
            "shared",
        );
        shared_items.push(item);
    }
    let mut distinct_items = Vec::new();
    for idx in 0..80u128 {
        let folder = Uuid::from_u128(0x3000 + idx);
        let item = Uuid::from_u128(0x4000 + idx);
        server.add_folder(folder, SavedFolderServer::LIBRARY, &format!("Folder {idx}"));
        server.add_video(item, folder, &format!("Distinct {idx}"), "distinct");
        distinct_items.push(item);
    }

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    for item in shared_items.iter().chain(&distinct_items) {
        pins.push(json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        }));
    }

    server.take_ancestors_log();
    let prepared = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": &pins}),
    );
    let streams = prepared["playlistStreams"]
        .as_array()
        .expect("bounded batch");
    assert_eq!(streams.len(), 120);
    let log = server.take_ancestors_log();
    let shared_probes = log.iter().filter(|id| shared_items.contains(id)).count();
    assert_eq!(shared_probes, 1, "one ancestry probe for the shared folder");
    assert_eq!(log.len(), 72, "ancestry probes bounded to 72");
    // All 40 shared-folder rows were proved by that single probe.
    for stream in &streams[..40] {
        assert!(!is_unavailable_playlist_stream(stream.as_str().unwrap()));
    }
    // Rows beyond the probe budget stay in place as unverified without leaking titles.
    let unverified: Vec<_> = streams[40..]
        .iter()
        .map(|s| s.as_str().unwrap())
        .filter(|s| is_unavailable_playlist_stream(s))
        .collect();
    assert_eq!(unverified.len(), 9);
    for stream in unverified {
        assert_eq!(direct_play_title(stream), None);
        assert_eq!(unavailable_reason(stream), "Jellyfin check unavailable");
        assert!(server_unavailable(stream).is_some());
    }

    // The second pass reuses cached folder answers and checks only the remaining 9 folders.
    let second = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": &pins}),
    );
    let second_streams = second["playlistStreams"]
        .as_array()
        .expect("cached progress");
    assert_eq!(server.take_ancestors_log().len(), 9);
    assert!(
        second_streams
            .iter()
            .all(|s| !is_unavailable_playlist_stream(s.as_str().unwrap()))
    );

    // An ancestry outage (429 / 503) stops remaining probes immediately instead of asking all folders.
    *server.world.all_ancestors.lock().unwrap() = Some(AncestryFault::Status(429));
    let (mut fresh_client, fresh_profile) = probe_client(&server, &dir);
    let fresh_pins: Vec<_> = distinct_items[..40]
        .iter()
        .map(|&item| {
            json!({
                "kind": "jellyfin",
                "profile": fresh_profile,
                "item": item,
                "edition": "cut"
            })
        })
        .collect();
    server.take_ancestors_log();
    let throttled = request(
        &mut fresh_client,
        json!({"action": "prepareplaylist", "sources": fresh_pins}),
    );
    let throttled_streams = throttled["playlistStreams"]
        .as_array()
        .expect("throttled batch stays in place");
    let throttled_probes = server.take_ancestors_log().len();
    assert!(
        (1..=4).contains(&throttled_probes),
        "outage must stop remaining workers, got {throttled_probes}"
    );
    assert_eq!(throttled_streams.len(), 40);
    for stream in throttled_streams {
        let location = stream.as_str().unwrap();
        assert!(is_unavailable_playlist_stream(location));
        assert_eq!(direct_play_title(location), None);
        assert_eq!(unavailable_reason(location), "Jellyfin check unavailable");
    }
}

fn probe_client(server: &SavedFolderServer, dir: &tempfile::TempDir) -> (Jellyfin, String) {
    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    (client, profile)
}

#[test]
fn probe1859_a_title_answered_404_does_not_hide_its_neighbours() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let (gone, fine) = (Uuid::from_u128(0x901), Uuid::from_u128(0x902));
    server.add_video(gone, SavedFolderServer::TRIPS, "Gone", "g");
    server.add_video(fine, SavedFolderServer::TRIPS, "Fine", "f");
    server.set_fault(gone, Some(AncestryFault::Status(404)));
    let (mut client, profile) = probe_client(&server, &dir);
    let pin = |item: Uuid| json!({"kind":"jellyfin","profile":profile,"item":item,"edition":"cut"});
    let reply = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":[pin(gone),pin(fine)]}),
    );
    assert_eq!(
        direct_play_title(reply["playlistStreams"][1].as_str().unwrap()).as_deref(),
        Some("Fine")
    );
}

fn many(server: &SavedFolderServer, n: u128) -> Vec<Uuid> {
    (0..n)
        .map(|i| {
            let (folder, item) = (Uuid::from_u128(0x5000 + i), Uuid::from_u128(0x6000 + i));
            server.add_folder(folder, SavedFolderServer::LIBRARY, &format!("Film {i}"));
            server.add_video(item, folder, &format!("Film {i}"), "m");
            item
        })
        .collect()
}

#[test]
fn probe1859_a_playlist_of_100_films_in_their_own_folders_can_be_made() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let videos = many(&server, 100);
    let (mut client, _) = probe_client(&server, &dir);
    let reply = request(
        &mut client,
        json!({"action":"captureplaylist","streams":[],"videos":videos}),
    );
    assert_eq!(
        reply["playlistEntries"].as_array().map(Vec::len),
        Some(100),
        "{reply}"
    );
}

#[test]
fn probe1859_a_queue_of_100_films_in_their_own_folders_keeps_its_names() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let videos = many(&server, 100);
    let (mut client, profile) = probe_client(&server, &dir);
    let refs: Vec<_> = videos
        .iter()
        .map(|&item| crate::queue_resume::JellyfinRef {
            profile: profile.clone(),
            item,
            edition: "cut".to_owned(),
        })
        .collect();
    let mut named = Vec::new();
    for _ in 0..3 {
        let rows = client.authorize_resume_pins(&refs).unwrap();
        named.push(
            rows.iter()
                .filter(|r| direct_play_title(r).is_some())
                .count(),
        );
    }
    assert_eq!(named, [100, 100, 100]);
}

#[test]
fn hidden_folders_ready_hides_saved_rows_with_zero_ancestors_requests() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let secret = Uuid::from_u128(0x7101);
    let open = Uuid::from_u128(0x7102);
    server.add_video(secret, SavedFolderServer::DEEP, "Private Cove", "secret");
    server.add_video(open, SavedFolderServer::TRIPS, "Harbour Morning", "open");
    server.mark_folder(SavedFolderServer::BEACH, true);

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 1);

    let pin = |item: Uuid| {
        json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        })
    };
    server.take_ancestors_log();
    let prepared = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(secret), pin(open)]}),
    );
    assert!(
        server.take_ancestors_log().is_empty(),
        "ready HiddenFolders must not request /Ancestors"
    );
    let streams = prepared["playlistStreams"].as_array().unwrap();
    assert!(is_unavailable_playlist_stream(streams[0].as_str().unwrap()));
    assert_eq!(
        unavailable_reason(streams[0].as_str().unwrap()),
        "Jellyfin item unavailable"
    );
    assert!(!prepared.to_string().contains("Private Cove"));
    assert_eq!(
        direct_play_title(streams[1].as_str().unwrap()).as_deref(),
        Some("Harbour Morning")
    );

    // Expiring the 10-minute freshness window causes saved checks to trigger `folders().start()`.
    server.mark_folder(SavedFolderServer::TRIPS, true);
    let Session::Ready(active) = &client.session else {
        panic!("expected ready session");
    };
    active.visibility().unwrap().folders().ask_now();
    let before = server.world.folder_list_requests.load(Ordering::SeqCst);
    request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(open)]}),
    );
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 2);
    assert!(server.world.folder_list_requests.load(Ordering::SeqCst) > before);

    let refreshed = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(open)]}),
    );
    assert!(server.take_ancestors_log().is_empty());
    assert!(is_unavailable_playlist_stream(
        refreshed["playlistStreams"][0].as_str().unwrap()
    ));
}

#[test]
fn hidden_folders_failure_falls_back_to_ancestors_checks() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    server.set_folder_list_fault(Some(500));
    let secret = Uuid::from_u128(0x7201);
    let broken_sibling = Uuid::from_u128(0x7202);
    let fine_sibling = Uuid::from_u128(0x7203);
    server.add_video(secret, SavedFolderServer::DEEP, "Private Cove", "secret");
    server.add_video(
        broken_sibling,
        SavedFolderServer::CLOUDY,
        "Cloudy First",
        "c1",
    );
    server.add_video(
        fine_sibling,
        SavedFolderServer::CLOUDY,
        "Cloudy Second",
        "c2",
    );
    server.mark_folder(SavedFolderServer::BEACH, true);
    server.set_fault(broken_sibling, Some(AncestryFault::Status(500)));

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    let folder_state = wait_for_saved_folders(&mut client);
    assert_eq!(folder_state["folders"], "later");
    assert_eq!(folder_state["hiddenSet"], 0);

    let pin = |item: Uuid| {
        json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        })
    };
    server.take_ancestors_log();
    let prepared = request(
        &mut client,
        json!({
            "action": "prepareplaylist",
            "sources": [pin(secret), pin(broken_sibling), pin(fine_sibling)]
        }),
    );
    let log = server.take_ancestors_log();
    assert_eq!(log, vec![secret, broken_sibling, fine_sibling]);
    let streams = prepared["playlistStreams"].as_array().unwrap();
    assert!(is_unavailable_playlist_stream(streams[0].as_str().unwrap()));
    assert_eq!(
        unavailable_reason(streams[0].as_str().unwrap()),
        "Jellyfin item unavailable"
    );
    assert_eq!(
        direct_play_title(streams[2].as_str().unwrap()).as_deref(),
        Some("Cloudy Second")
    );
}

#[test]
fn restricted_policy_verifies_150_films_across_cached_passes() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let videos = many(&server, 150);
    let private_film = Uuid::from_u128(0x7399);
    server.add_video(
        private_film,
        SavedFolderServer::PRIVATE_LIBRARY,
        "Vault Secret",
        "vault",
    );

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    settings["private_libraries"] = json!([SavedFolderServer::PRIVATE_LIBRARY]);
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 1);

    let refs: Vec<_> = videos
        .iter()
        .map(|&item| crate::queue_resume::JellyfinRef {
            profile: profile.clone(),
            item,
            edition: "cut".to_owned(),
        })
        .collect();
    let mut progress = Vec::new();
    for _ in 0..4 {
        server.take_ancestors_log();
        let rows = client.authorize_resume_pins(&refs).unwrap();
        let named = rows
            .iter()
            .filter(|r| direct_play_title(r).is_some())
            .count();
        let probes = server.take_ancestors_log().len();
        progress.push((named, probes));
    }
    assert_eq!(progress, [(72, 72), (144, 72), (150, 6), (150, 0)]);

    let pin = |item: Uuid| {
        json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        })
    };
    let check_private = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(private_film), pin(videos[0])]}),
    );
    let streams = check_private["playlistStreams"].as_array().unwrap();
    assert!(is_unavailable_playlist_stream(streams[0].as_str().unwrap()));
    assert_eq!(
        unavailable_reason(streams[0].as_str().unwrap()),
        "Jellyfin item unavailable"
    );
    assert!(!check_private.to_string().contains("Vault Secret"));
    assert_eq!(
        direct_play_title(streams[1].as_str().unwrap()).as_deref(),
        Some("Film 0")
    );
}

#[test]
fn saved_song_in_a_hidden_music_album_is_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let tagged_album = Uuid::from_u128(0x7401);
    let named_album = Uuid::from_u128(0x7402);
    let open_album = Uuid::from_u128(0x7403);
    server.add_album(
        tagged_album,
        SavedFolderServer::MUSIC_LIBRARY,
        "Quiet Night",
    );
    server.mark_folder(tagged_album, true);
    server.add_album(named_album, SavedFolderServer::MUSIC_LIBRARY, "XXX");
    server.add_album(open_album, SavedFolderServer::MUSIC_LIBRARY, "Clear Water");

    let tagged_song = Uuid::from_u128(0x7411);
    let named_song = Uuid::from_u128(0x7412);
    let open_song = Uuid::from_u128(0x7413);
    server.add_song(tagged_song, tagged_album, "Secret Track");
    server.add_song(named_song, named_album, "Explicit Album Track");
    server.add_song(open_song, open_album, "Morning Tide");

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 1);

    let pin = |item: Uuid| {
        json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        })
    };
    let prepared = request(
        &mut client,
        json!({
            "action": "prepareplaylist",
            "sources": [pin(tagged_song), pin(named_song), pin(open_song)]
        }),
    );
    let streams = prepared["playlistStreams"].as_array().unwrap();
    assert_eq!(streams.len(), 3);
    for (idx, leaked_title, leaked_id) in [
        (0, "Secret Track", tagged_song),
        (1, "Explicit Album Track", named_song),
    ] {
        let hidden = streams[idx].as_str().unwrap();
        assert!(is_unavailable_playlist_stream(hidden));
        assert_eq!(direct_play_title(hidden), None);
        assert_eq!(unavailable_reason(hidden), "Jellyfin item unavailable");
        assert!(!prepared.to_string().contains(leaked_title));
        assert!(
            !prepared
                .to_string()
                .contains(&leaked_id.simple().to_string())
        );
    }
    let visible = streams[2].as_str().unwrap();
    assert!(!is_unavailable_playlist_stream(visible));
    assert_eq!(direct_play_title(visible).as_deref(), Some("Morning Tide"));
    assert_eq!(
        request(
            &mut client,
            json!({"action": "activateplaylist", "batch": prepared["playlistBatch"]})
        ),
        json!({})
    );
    assert!(DirectStream::open(streams[0].as_str().unwrap()).is_none());
    assert!(DirectStream::open(streams[1].as_str().unwrap()).is_none());
    assert!(DirectStream::open(visible).is_some());
}

#[test]
fn startup_folder_check_finishing_after_300ms_titles_all_100_films_with_one_folder_request() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let videos = many(&server, 100);
    server.set_folder_list_mode(FolderListMode::Delay(Duration::from_millis(300)));

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();

    let refs: Vec<_> = videos
        .iter()
        .map(|&item| crate::queue_resume::JellyfinRef {
            profile: profile.clone(),
            item,
            edition: "cut".to_owned(),
        })
        .collect();
    let rows = client.authorize_resume_pins(&refs).unwrap();
    let named = rows
        .iter()
        .filter(|r| direct_play_title(r).is_some())
        .count();
    assert_eq!(named, 100);
    assert_eq!(server.world.folder_list_requests.load(Ordering::SeqCst), 1);
    assert!(server.take_ancestors_log().is_empty());
}

#[test]
fn startup_folder_check_that_never_arrives_finishes_within_5s_and_opens_films_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let videos = many(&server, 100);
    server.set_folder_list_mode(FolderListMode::Hang);

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();

    let deadline = Instant::now() + SERVER_WAIT;
    while server.world.folder_list_requests.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "folder list was never requested");
        thread::sleep(Duration::from_millis(1));
    }

    let refs: Vec<_> = videos
        .iter()
        .map(|&item| crate::queue_resume::JellyfinRef {
            profile: profile.clone(),
            item,
            edition: "cut".to_owned(),
        })
        .collect();
    let began = Instant::now();
    let rows = client
        .authorize_resume_pins(&refs)
        .expect("queue restores within turn");
    let elapsed = began.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "turn must finish within 5s, took {elapsed:?}"
    );
    assert_eq!(server.world.folder_list_requests.load(Ordering::SeqCst), 1);
    assert_eq!(rows.len(), 100);
    let named = rows
        .iter()
        .filter(|r| direct_play_title(r).is_some())
        .count();
    assert_eq!(named, 72);
    assert!(DirectStream::open(&rows[0]).is_some());
    assert!(DirectStream::open(&rows[99]).is_some());
    assert_eq!(direct_play_title(&rows[99]).as_deref(), Some("Film 99"));
}

#[test]
fn late_first_folder_list_refreshes_unchecked_saved_queue_titles() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let videos = many(&server, 100);
    server.mark_folder(Uuid::from_u128(0x5000 + 99), true);
    server.set_folder_list_mode(FolderListMode::Hang);

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();

    let deadline = Instant::now() + SERVER_WAIT;
    while server.world.folder_list_requests.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "folder list was never requested");
        thread::sleep(Duration::from_millis(1));
    }

    let refs: Vec<_> = videos
        .iter()
        .map(|&item| crate::queue_resume::JellyfinRef {
            profile: profile.clone(),
            item,
            edition: "cut".to_owned(),
        })
        .collect();
    let rows = client.authorize_resume_pins(&refs).unwrap();
    assert_eq!(direct_play_title(&rows[98]), None);
    assert_eq!(direct_play_title(&rows[99]), None);
    assert_eq!(unavailable_reason(&rows[98]), "Jellyfin check unavailable");

    server.set_folder_list_mode(FolderListMode::Normal);
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 1);

    let deadline = Instant::now() + SERVER_WAIT;
    while direct_play_title(&rows[98]).is_none() && Instant::now() < deadline {
        assert_eq!(direct_play_title(&rows[99]), None);
        assert_eq!(unavailable_title(&rows[99]), None);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(direct_play_title(&rows[98]).as_deref(), Some("Film 98"));
    assert_eq!(direct_play_title(&rows[99]), None);
    assert_eq!(unavailable_title(&rows[99]), None);
    assert_eq!(unavailable_reason(&rows[99]), "Jellyfin item unavailable");
    assert!(DirectStream::open(&rows[99]).is_none());
}

#[test]
fn folder_check_recovers_saved_songs_and_keeps_pending_reason() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let song = Uuid::from_u128(0x7503);
    server.add_song(song, SavedFolderServer::MUSIC_LIBRARY, "Locomotion");
    server.set_folder_list_mode(FolderListMode::Hang);
    server.set_fault(song, Some(AncestryFault::Status(500)));

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    let deadline = Instant::now() + SERVER_WAIT;
    while server.world.folder_list_requests.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "folder list was never requested");
        thread::sleep(Duration::from_millis(1));
    }
    let refs =
        ["audio:original", "audio:file:cut"].map(|edition| crate::queue_resume::JellyfinRef {
            profile: profile.clone(),
            item: song,
            edition: edition.to_owned(),
        });
    let rows = client.authorize_resume_pins(&refs).unwrap();
    for row in &rows {
        assert_eq!(direct_play_title(row), None);
        assert_eq!(unavailable_reason(row), "Jellyfin check unavailable");
    }

    server.set_fault(song, None);
    server.set_folder_list_mode(FolderListMode::Normal);
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 1);
    let deadline = Instant::now() + SERVER_WAIT;
    for row in &rows {
        while direct_play_title(row).is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(direct_play_title(row).as_deref(), Some("Locomotion"));
        assert_eq!(resume_pin(row).unwrap().2, "audio:file:cut");
    }
}

#[test]
fn expired_sign_in_keeps_saved_queue_ownership_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let item = Uuid::from_u128(0x7605);
    server.add_video(item, SavedFolderServer::TRIPS, "Harbour Morning", "open");
    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let original = request(&mut client, policy(&dir, false));
    let profile = original["playlistProfile"].as_str().unwrap();
    let pin = crate::queue_resume::JellyfinRef {
        profile: profile.to_owned(),
        item,
        edition: "cut".to_owned(),
    };
    save_viewers(dir.path(), [profile].into_iter()).unwrap();

    // The shell retires the expired sign-in through the same queue as Sign Out.
    request(&mut client, json!({"action":"logout","explicit":false}));
    drop(client);
    assert!(dir.path().join("queue-resume-viewers.json").is_file());

    viewers::simulate_restart(profile);
    learn_viewers(dir.path());
    let mut restarted = Jellyfin::default();
    login(&mut restarted, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    let current = request(&mut restarted, settings);
    assert_ne!(current["playlistProfile"].as_str().unwrap(), profile);
    wait_for_saved_folders(&mut restarted);
    let rows = restarted.authorize_resume_pins(&[pin]).unwrap();
    assert_eq!(
        direct_play_title(&rows[0]).as_deref(),
        Some("Harbour Morning")
    );
}

#[test]
fn private_queue_checkpoint_preserves_only_authenticated_viewer_ownership() {
    use crate::media_lanes::MediaLane;
    use crate::playlist::{Playlist, PlaylistItem};
    use crate::queue_handoff::{FrontQueue, ShellQueueResume};
    use crate::queue_resume::{self, JellyfinRef};

    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let original = request(&mut client, policy(&dir, false));
    let profile = original["playlistProfile"].as_str().unwrap();
    let mine = JellyfinRef {
        profile: profile.to_owned(),
        item: Uuid::from_u128(0x1971),
        edition: "cut".into(),
    };
    let unknown = JellyfinRef {
        profile: "7".repeat(64),
        item: Uuid::from_u128(0x1972),
        edition: "cut".into(),
    };
    let path = dir.path().join("local.mkv");
    std::fs::write(&path, b"local video").unwrap();
    let local = PlaylistItem::Local(path);
    let list = Playlist::from_items(
        vec![
            local.clone(),
            PlaylistItem::Url(mine.unavailable_row()),
            PlaylistItem::Url(unknown.unavailable_row()),
        ],
        Some(&local),
        false,
    );
    let mut handoff = ShellQueueResume::default();
    handoff.launch(Some(dir.path()), true, false, true);
    let front = FrontQueue {
        playlist: Some(&list),
        lane: MediaLane::Video,
        source: Some(&local),
        position: Some(42.0),
        private_session: false,
        resume_enabled: true,
    };
    assert!(!dir.path().join("queue-resume-viewers.json").exists());
    assert!(handoff.hold_local(&front));
    handoff.set_private(true);
    let private = FrontQueue {
        private_session: true,
        ..front
    };
    handoff.quit(&private, SERVER_WAIT).unwrap().join().unwrap();

    viewers::simulate_restart(profile);
    learn_viewers(dir.path());
    let slot = queue_resume::latest(dir.path()).unwrap();
    let queue = queue_resume::waiting(dir.path(), slot)
        .unwrap()
        .unwrap()
        .read()
        .unwrap()
        .unwrap();
    assert_eq!(queue.position, 42.0);
    assert_eq!(queue.current_source(&[]), Some(local));
    assert_eq!(queue.jellyfin_refs(), [mine.clone(), unknown]);

    let mut changed = policy(&dir, false);
    changed["show_adult"] = false.into();
    let current = request(&mut client, changed);
    let current = current["playlistProfile"].as_str().unwrap();
    assert_ne!(current, profile);
    let mut restored = Playlist::default();
    let rows = queue.unavailable_jellyfin_rows();
    assert!(queue.restore_rows(&mut restored, rows));
    let fresh = ShellQueueResume::default();
    assert!(
        fresh
            .jellyfin_rows(&restored, Some(&"8".repeat(64)))
            .is_empty()
    );
    let asked = fresh.jellyfin_rows(&restored, Some(current)).request();
    let expected = JellyfinRef {
        profile: current.to_owned(),
        ..mine.clone()
    };
    assert_eq!(asked["sources"], json!([expected.to_playlist_source()]));

    // A legacy checkpoint with no ownership file still works for the exact
    // profile. Other scopes cannot claim its rows by guessing the viewer.
    forget_viewers(dir.path()).unwrap();
    viewers::simulate_restart(profile);
    learn_viewers(dir.path());
    assert!(fresh.jellyfin_rows(&restored, Some(current)).is_empty());
    assert_eq!(
        fresh.jellyfin_rows(&restored, Some(profile)).request()["sources"],
        json!([mine.to_playlist_source()])
    );
}

#[test]
fn jellyfin_logout_removes_saved_viewers_from_the_viewing_folder() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let configured = request(&mut client, policy(&dir, false));
    assert_eq!(configured["viewing"], true);
    let viewers = dir.path().join("queue-resume-viewers.json");
    std::fs::write(&viewers, "{}").unwrap();
    request(&mut client, policy(&dir, true));
    request(&mut client, json!({"action":"logout","explicit":true}));
    assert!(!viewers.exists());
}

#[test]
fn capture_keeps_exact_unavailable_songs_and_omits_unpinned_originals() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let profile = request(&mut client, policy(&dir, false))["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    let sources = ["audio:file:exact-cut", "audio:original", "film-cut"]
        .into_iter()
        .enumerate()
        .map(|(index, edition)| crate::queue_resume::JellyfinRef {
            profile: profile.clone(),
            item: Uuid::from_u128(0x7600 + index as u128),
            edition: edition.to_owned(),
        })
        .collect::<Vec<_>>();
    let streams = client.authorize_resume_pins(&sources).unwrap();
    let reply = request(
        &mut client,
        json!({"action":"captureplaylist","streams":streams}),
    );
    assert_eq!(reply["playlistOmitted"], json!([1]), "{reply}");
    assert_eq!(
        reply["playlistEntries"],
        json!([
            {"label":"Jellyfin title","source":{"kind":"jellyfin","profile":profile,
                "item":sources[0].item,"edition":"exact-cut"}},
            {"label":"Jellyfin title","source":{"kind":"jellyfin","profile":profile,
                "item":sources[2].item,"edition":"film-cut"}}
        ]),
        "{reply}"
    );
}

#[test]
fn recapture_and_unavailable_title_never_leak_titles_hidden_after_prepare() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let secret = Uuid::from_u128(0x7501);
    let open = Uuid::from_u128(0x7502);
    server.add_video(secret, SavedFolderServer::DEEP, "Private Cove", "secret");
    server.add_video(open, SavedFolderServer::TRIPS, "Harbour Morning", "open");

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 1);

    let pin = |item: Uuid| {
        json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        })
    };
    let prepared = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(secret), pin(open)]}),
    );
    request(
        &mut client,
        json!({"action": "activateplaylist", "batch": prepared["playlistBatch"]}),
    );
    let streams = prepared["playlistStreams"].as_array().unwrap();
    let secret_stream = streams[0].as_str().unwrap();
    let open_stream = streams[1].as_str().unwrap();
    assert_eq!(
        direct_play_title(secret_stream).as_deref(),
        Some("Private Cove")
    );

    // Once `HiddenFolders` refreshes and hides `BEACH`, re-capturing the active Ready stream must not leak its title.
    server.mark_folder(SavedFolderServer::BEACH, true);
    let Session::Ready(active) = &client.session else {
        panic!("expected ready session");
    };
    active.visibility().unwrap().folders().ask_now();
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 2);
    assert_eq!(direct_play_title(secret_stream), None);

    let captured = request(
        &mut client,
        json!({"action": "captureplaylist", "streams": [secret_stream, open_stream]}),
    );
    assert_eq!(captured["playlistEntries"][0]["label"], "Jellyfin title");
    assert!(!captured.to_string().contains("Private Cove"));
    assert_eq!(captured["playlistEntries"][1]["label"], "Harbour Morning");

    // Also test `unavailable_title()` when a visible row first fails transiently (503) and is hidden afterwards.
    server.mark_folder(SavedFolderServer::BEACH, false);
    let Session::Ready(active) = &client.session else {
        panic!("expected ready session");
    };
    active.visibility().unwrap().folders().ask_now();
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 3);

    let second = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(secret)]}),
    );
    request(
        &mut client,
        json!({"action": "activateplaylist", "batch": second["playlistBatch"]}),
    );
    let transient = second["playlistStreams"][0].as_str().unwrap();
    server.set_playback_fault(Some(503));
    assert!(DirectStream::open(transient).is_none());
    server.set_playback_fault(None);
    assert_eq!(
        unavailable_title(transient).as_deref(),
        Some("Private Cove")
    );

    server.mark_folder(SavedFolderServer::BEACH, true);
    let Session::Ready(active) = &client.session else {
        panic!("expected ready session");
    };
    active.visibility().unwrap().folders().ask_now();
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 4);
    assert_eq!(unavailable_title(transient), None);
}

#[test]
fn stale_verified_generation_and_fresh_retry_enforce_hidden_seasons_and_folders() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let hidden_season = Uuid::from_u128(0x7601);
    let episode = Uuid::from_u128(0x7602);
    let secret = Uuid::from_u128(0x7603);
    let open = Uuid::from_u128(0x7604);
    server.add_season(hidden_season, SavedFolderServer::LIBRARY, "Season 2");
    server.mark_folder(hidden_season, true);
    // Episode's filesystem ParentId is the open TRIPS folder, while its SeasonId is hidden.
    server.add_episode(
        episode,
        SavedFolderServer::TRIPS,
        hidden_season,
        "Hidden Finale",
    );
    server.add_video(secret, SavedFolderServer::DEEP, "Private Cove", "secret");
    server.add_video(open, SavedFolderServer::TRIPS, "Harbour Morning", "open");

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["check_folders"] = true.into();
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 1);

    let pin = |item: Uuid| {
        json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        })
    };

    // Part A: Explicit Retry (`CheckMode::Fresh`) must not bypass `hides_row` on a hidden SeasonId.
    let ep_batch = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(episode)]}),
    );
    request(
        &mut client,
        json!({"action": "activateplaylist", "batch": ep_batch["playlistBatch"]}),
    );
    let ep_stream = ep_batch["playlistStreams"][0].as_str().unwrap();
    assert!(is_unavailable_playlist_stream(ep_stream));
    assert!(DirectStream::open(ep_stream).is_none());
    assert_eq!(direct_play_title(ep_stream), None);
    assert!(!ep_batch.to_string().contains("Hidden Finale"));

    // Part B: Background refresh hiding `BEACH` strictly between `checked_rows()` and `Batch::of()`
    // must still revoke `secret` instead of stamping the newer set onto the ticket.
    let Session::Ready(active) = &client.session else {
        panic!("expected ready session");
    };
    let active_server = Arc::clone(active);
    let world = Arc::clone(&server.world);
    server.set_before_users_me(move || {
        world
            .folders
            .lock()
            .unwrap()
            .get_mut(&SavedFolderServer::BEACH)
            .unwrap()
            .3 = vec!["Adult".to_owned()];
        let folders = Arc::clone(active_server.visibility().unwrap().folders());
        folders.ask_now();
        folders.start(&active_server);
        let deadline = Instant::now() + SERVER_WAIT;
        while folders.set() < 2 {
            assert!(Instant::now() < deadline, "refresh did not advance set");
            thread::sleep(Duration::from_millis(1));
        }
    });

    let raced = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(secret), pin(open)]}),
    );
    let raced_streams = raced["playlistStreams"].as_array().unwrap();
    let raced_secret = raced_streams[0].as_str().unwrap();
    let raced_open = raced_streams[1].as_str().unwrap();
    assert!(is_unavailable_playlist_stream(raced_secret));
    assert_eq!(direct_play_title(raced_secret), None);
    assert_eq!(
        unavailable_reason(raced_secret),
        "Jellyfin item unavailable"
    );
    assert!(!raced.to_string().contains("Private Cove"));
    request(
        &mut client,
        json!({"action": "activateplaylist", "batch": raced["playlistBatch"]}),
    );
    assert!(DirectStream::open(raced_secret).is_none());
    assert_eq!(
        direct_play_title(raced_open).as_deref(),
        Some("Harbour Morning")
    );
}

#[test]
fn structurally_invalid_ancestors_replies_do_not_poison_folder_cache_or_hide_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    server.set_folder_list_fault(Some(500));

    let empty_arr = Uuid::from_u128(0x7701);
    let dup_id = Uuid::from_u128(0x7702);
    let no_root = Uuid::from_u128(0x7703);
    let valid_sibling = Uuid::from_u128(0x7704);
    let solo_cloudy = Uuid::from_u128(0x7705);
    for (id, title) in [
        (empty_arr, "Empty Array"),
        (dup_id, "Duplicate Uuid"),
        (no_root, "Missing Root"),
        (valid_sibling, "Valid Sibling"),
    ] {
        server.add_video(id, SavedFolderServer::TRIPS, title, "t");
    }
    server.add_video(solo_cloudy, SavedFolderServer::CLOUDY, "Solo Cloudy", "c");

    server.set_fault(empty_arr, Some(AncestryFault::Body(200, b"[]".to_vec())));
    server.set_fault(
        dup_id,
        Some(AncestryFault::Body(
            200,
            json!([
                {"Id": SavedFolderServer::TRIPS.simple().to_string(), "Name": "Trips", "Type": "Folder"},
                {"Id": SavedFolderServer::TRIPS.simple().to_string(), "Name": "Films", "Type": "CollectionFolder"}
            ])
            .to_string()
            .into_bytes(),
        )),
    );
    server.set_fault(
        no_root,
        Some(AncestryFault::Body(
            200,
            json!([
                {"Id": SavedFolderServer::TRIPS.simple().to_string(), "Name": "Trips", "Type": "Folder"}
            ])
            .to_string()
            .into_bytes(),
        )),
    );
    server.set_fault(solo_cloudy, Some(AncestryFault::Body(200, b"[]".to_vec())));

    let (mut client, profile) = probe_client(&server, &dir);
    let pin = |item: Uuid| {
        json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        })
    };
    let prepared = request(
        &mut client,
        json!({
            "action": "prepareplaylist",
            "sources": [
                pin(empty_arr),
                pin(dup_id),
                pin(no_root),
                pin(valid_sibling),
                pin(solo_cloudy)
            ]
        }),
    );
    let streams = prepared["playlistStreams"].as_array().unwrap();
    assert_eq!(
        direct_play_title(streams[3].as_str().unwrap()).as_deref(),
        Some("Valid Sibling")
    );
    // `CLOUDY` had only `200 []`: it stays unverified and uncached rather than cached as hidden.
    let cloudy_stream = streams[4].as_str().unwrap();
    assert!(is_unavailable_playlist_stream(cloudy_stream));
    assert_eq!(
        unavailable_reason(cloudy_stream),
        "Jellyfin check unavailable"
    );

    server.set_fault(solo_cloudy, None);
    let recovered = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(solo_cloudy)]}),
    );
    assert_eq!(
        direct_play_title(recovered["playlistStreams"][0].as_str().unwrap()).as_deref(),
        Some("Solo Cloudy")
    );
}

#[test]
fn forbidden_parent_library_row_hides_only_itself_while_own_adult_row_still_rejects() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let private_sub = Uuid::from_u128(0x7801);
    let top_private = Uuid::from_u128(0x7802);
    let deep_private = Uuid::from_u128(0x7803);
    let open_film = Uuid::from_u128(0x7804);
    let own_adult = Uuid::from_u128(0x7805);
    server.add_folder(private_sub, SavedFolderServer::PRIVATE_LIBRARY, "Drawer");
    server.add_video(
        top_private,
        SavedFolderServer::PRIVATE_LIBRARY,
        "Top Vault Film",
        "tv",
    );
    server.add_video(deep_private, private_sub, "Deep Vault Film", "dv");
    server.add_video(
        open_film,
        SavedFolderServer::TRIPS,
        "Harbour Morning",
        "open",
    );
    server.add_labelled_video(own_adult, SavedFolderServer::TRIPS, "Explicit Row", "Adult");

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    let mut settings = policy(&dir, false);
    settings["show_adult"] = false.into();
    settings["libraries"] = true.into();
    settings["private_libraries"] = json!([SavedFolderServer::PRIVATE_LIBRARY]);
    let profile = request(&mut client, settings)["playlistProfile"]
        .as_str()
        .unwrap()
        .to_owned();
    let pin = |item: Uuid| {
        json!({
            "kind": "jellyfin",
            "profile": profile,
            "item": item,
            "edition": "cut"
        })
    };

    let mixed = request(
        &mut client,
        json!({
            "action": "prepareplaylist",
            "sources": [pin(top_private), pin(deep_private), pin(open_film)]
        }),
    );
    let streams = mixed["playlistStreams"]
        .as_array()
        .expect("mixed playlist opens");
    assert_eq!(streams.len(), 3);
    for stream in &streams[..2] {
        let hidden = stream.as_str().unwrap();
        assert!(is_unavailable_playlist_stream(hidden));
        assert_eq!(unavailable_reason(hidden), "Jellyfin item unavailable");
    }
    assert!(!mixed.to_string().contains("Top Vault Film"));
    assert!(!mixed.to_string().contains("Deep Vault Film"));
    assert_eq!(
        direct_play_title(streams[2].as_str().unwrap()).as_deref(),
        Some("Harbour Morning")
    );

    let captured = request(
        &mut client,
        json!({
            "action": "captureplaylist",
            "streams": [],
            "videos": [top_private, deep_private, open_film]
        }),
    );
    let entries = captured["playlistEntries"]
        .as_array()
        .expect("capture succeeds");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["label"], "Harbour Morning");

    // Own-row adult tag still rejects a forged playlist outright under `Refused::Fails`.
    let forged = request(
        &mut client,
        json!({"action": "prepareplaylist", "sources": [pin(own_adult), pin(open_film)]}),
    );
    assert_eq!(forged["error"], Failure::NotListed.message());
    assert!(forged["playlistStreams"].is_null());
}

#[test]
fn saved_song_with_album_artist_library_ancestors_opens_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let server = SavedFolderServer::start();
    let artist = Uuid::from_u128(0x7501);
    let album = Uuid::from_u128(0x7502);
    let song = Uuid::from_u128(0x7503);
    server.add_artist(artist, SavedFolderServer::MUSIC_LIBRARY, "John Coltrane");
    server.add_album(album, artist, "Blue Train");
    server.add_song(song, album, "Locomotion");

    let (_, raw_chain, _) = server
        .world
        .reply(&format!("/Items/{}/Ancestors", song.simple()));
    let chain: Value = serde_json::from_slice(&raw_chain).unwrap();
    let kinds: Vec<&str> = chain
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["Type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["MusicAlbum", "MusicArtist", "CollectionFolder"]);
    server.take_ancestors_log();

    let mut client = Jellyfin::default();
    login(&mut client, &server.url);
    for private_libraries in [json!([]), json!([SavedFolderServer::PRIVATE_LIBRARY])] {
        let mut settings = policy(&dir, false);
        settings["show_adult"] = false.into();
        settings["libraries"] = true.into();
        settings["check_folders"] = true.into();
        settings["private_libraries"] = private_libraries.clone();
        let profile = request(&mut client, settings)["playlistProfile"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(wait_for_saved_folders(&mut client)["hiddenSet"], 1);
        server.take_ancestors_log();

        let prepared = request(
            &mut client,
            json!({
                "action": "prepareplaylist",
                "sources": [{
                    "kind": "jellyfin",
                    "profile": profile,
                    "item": song,
                    "edition": "cut"
                }]
            }),
        );
        assert_eq!(
            server.take_ancestors_log(),
            vec![song],
            "{private_libraries}"
        );
        let stream = prepared["playlistStreams"][0].as_str().unwrap();
        assert!(!is_unavailable_playlist_stream(stream));
        assert_eq!(direct_play_title(stream).as_deref(), Some("Locomotion"));
        assert_eq!(
            request(
                &mut client,
                json!({"action": "activateplaylist", "batch": prepared["playlistBatch"]})
            ),
            json!({})
        );
        let reader = DirectStream::open(stream).expect("saved song opens");
        drop(reader);
        assert!(DirectStream::open(stream).is_some());
    }
}
