use super::*;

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
fn picked_videos_keep_their_order_and_leave_out_what_has_no_single_file() {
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
    assert!(request(&mut client, ask(vec![]))["error"].is_string());
    assert_eq!(calls.join().unwrap().len(), 2);
}

#[test]
fn held_queue_retries_unchecked_tail_on_next_policy() {
    let dir = tempfile::tempdir().unwrap();
    let other = Uuid::from_u128(43).simple().to_string();
    let mut rows: Value = serde_json::from_slice(&item_page()).unwrap();
    let mut copy = rows["Items"][0].clone();
    copy["Id"] = json!(other);
    rows["Items"].as_array_mut().unwrap().push(copy);
    let views = || body(r#"{"Items":[]}"#);
    let (address, calls) = serve(vec![
        (200, account()),
        body(&rows.to_string()),
        (403, vec![]),
        views(),
        (429, vec![]),
        (503, vec![]),
        views(),
        body(&rows["Items"][1].to_string()),
        body(&rows["Items"][0].to_string()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = policy(&dir, false);
    request(&mut client, settings.clone());
    request(&mut client, json!({"action":"resume"}));
    for id in [ID, &other] {
        let queued = request(
            &mut client,
            json!({"action":"enqueue","id":id,"version":"cut","selection":{"revision":"pin"}}),
        );
        assert_eq!(queued["queued"][0]["id"], id, "{queued}");
    }
    settings["libraries"] = true.into();
    assert_eq!(
        request(&mut client, settings.clone())["error"],
        Failure::AccountClosed.message()
    );
    let first = request(&mut client, settings.clone());
    assert_eq!(first["queueWaiting"], 2, "{first}");
    assert_eq!(first["queued"], json!([]));
    assert_eq!(first["queueRetryAfter"], 30);
    let second = request(&mut client, json!({"action":"retryqueue"}));
    assert_eq!(second["queueWaiting"], 2, "{second}");
    assert_eq!(second["queueRetryAfter"], 60);
    assert_eq!(second["queued"], json!([]));
    assert!(client.queue.next(&other).is_err());
    let retry = request(&mut client, settings);
    assert_eq!(retry["queued"][0]["id"], other, "{retry}");
    assert_eq!(retry["queued"][1]["id"], ID);
    calls.join().unwrap();
}

#[test]
fn scheduled_queue_retry_does_not_close_the_client_on_403() {
    let dir = tempfile::tempdir().unwrap();
    let (address, calls) = serve(vec![
        (200, account()),
        (200, item_page()),
        (200, playback_info("cut")),
        (403, vec![]),
        body(r#"{"Items":[]}"#),
        (429, vec![]),
        (403, vec![]),
        (200, item_page()),
        body(&json!({"Id":ID,"Name":"A Night at Sea","Type":"Movie"}).to_string()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = policy(&dir, false);
    request(&mut client, settings.clone());
    request(&mut client, json!({"action":"resume"}));
    request(&mut client, json!({"action":"enqueue","id":ID}));
    settings["libraries"] = true.into();
    request(&mut client, settings.clone());
    let held = request(&mut client, settings);
    assert_eq!(held["queueWaiting"], 1);
    let retry = request(&mut client, json!({"action":"retryqueue"}));
    assert_eq!(retry["queueWaiting"], 1, "{retry}");
    assert_eq!(
        request(&mut client, json!({"action":"resume"}))["items"][0]["id"],
        ID
    );
    assert_eq!(
        request(&mut client, json!({"action":"retryqueue"}))["queued"][0]["id"],
        ID
    );
    calls.join().unwrap();
}

#[test]
fn retry_appends_the_waiting_suffix_without_changing_the_ready_choice_at_eof() {
    check_three_queued_titles(false);
}

#[test]
fn persistent_500_for_one_queued_title_only_holds_that_title() {
    check_three_queued_titles(true);
}

fn check_three_queued_titles(isolated: bool) {
    let dir = tempfile::tempdir().unwrap();
    let ids = [
        ID.to_owned(),
        Uuid::from_u128(52).simple().to_string(),
        Uuid::from_u128(53).simple().to_string(),
    ];
    let rows = ids
        .iter()
        .map(|id| json!({"Id":id,"Name":"Sea","Type":"Movie"}))
        .collect::<Vec<_>>();
    let (address, calls) = serve(vec![
        (200, account()),
        body(&json!({"Items":rows}).to_string()),
        (403, vec![]),
        body(r#"{"Items":[]}"#),
        if isolated {
            (500, vec![])
        } else {
            body(&rows[0].to_string())
        },
        if isolated {
            body(&rows[1].to_string())
        } else {
            (429, vec![])
        },
        if isolated {
            body(&rows[2].to_string())
        } else {
            body(&rows[1].to_string())
        },
        if isolated {
            (500, vec![])
        } else {
            body(&rows[2].to_string())
        },
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = policy(&dir, false);
    request(&mut client, settings.clone());
    request(&mut client, json!({"action":"resume"}));
    for id in ids.iter().rev() {
        request(
            &mut client,
            json!({"action":"enqueue","id":id,"version":"cut","selection":{"revision":"pin"}}),
        );
    }
    settings["libraries"] = true.into();
    request(&mut client, settings.clone());
    let first = request(&mut client, settings);
    if isolated {
        for reply in [first, request(&mut client, json!({"action":"retryqueue"}))] {
            assert_eq!(reply["queueWaiting"], 1, "{reply}");
            assert_eq!(reply["queued"][0]["id"], ids[1]);
            assert_eq!(reply["queued"][1]["id"], ids[2]);
            assert!(client.queue.next(&ids[0]).is_err());
        }
        calls.join().unwrap();
        return;
    }
    assert_eq!(first["queueWaiting"], 2, "{first}");
    let choice = first["queued"][0]["id"].as_str().unwrap();
    let restored = request(&mut client, json!({"action":"retryqueue"}));
    assert_eq!(restored["queueWaiting"], 0, "{restored}");
    assert_eq!(client.queue.next(choice).unwrap().id, ids[0]);
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(restored["queued"][i]["id"], *id);
    }
    calls.join().unwrap();
}
