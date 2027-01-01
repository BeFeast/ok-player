use super::*;

type Reply = (u16, Vec<u8>, &'static str);
const PROBE: &str = "Content-Range: bytes 0-0/8\r\nETag: \"song\"\r\n";
const READ: &str = "Content-Range: bytes 0-7/8\r\nETag: \"song\"\r\n";

fn item(n: u32) -> String {
    format!("{n:032x}")
}

fn page(rows: Vec<Value>) -> Reply {
    (
        200,
        json!({"Items":rows,"TotalRecordCount":rows.len()})
            .to_string()
            .into_bytes(),
        "",
    )
}

fn catalogue() -> Vec<Reply> {
    vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        page(vec![
            json!({"Id":item(1),"Name":"Studio","Type":"CollectionFolder","CollectionType":"music"}),
        ]),
        page(vec![
            json!({"Id":item(2),"Name":"Dawn","Type":"MusicAlbum","ParentId":item(1),"Genres":["Ambient","Electronic"],"Overview":"Recorded live at dusk."}),
            json!({"Id":item(6),"Name":"Dusk","Type":"MusicAlbum","ParentId":item(1)}),
        ]),
        page(vec![
            json!({"Id":item(3),"Name":"Overture","Type":"Audio","ParentId":item(2),"IndexNumber":1}),
            json!({"Id":item(4),"Name":"Finale","Type":"Audio","ParentId":item(2),"IndexNumber":2}),
        ]),
    ]
}

fn browse(client: &mut Jellyfin, album: u32) -> Value {
    request(
        client,
        json!({"action":"children","root":item(1),"parent":item(album),"music":true}),
    )
}

fn album(address: &str) -> Jellyfin {
    let mut client = Jellyfin::default();
    login(&mut client, address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[]}),
    );
    let albums = browse(&mut client, 1);
    assert_eq!(albums["entries"][0]["title"], "Dawn");
    assert_eq!(
        albums["entries"][0]["genres"],
        json!(["Ambient", "Electronic"])
    );
    assert_eq!(
        albums["entries"][0]["overview"],
        json!("Recorded live at dusk.")
    );
    assert!(albums["entries"][1].get("genres").is_none());
    assert!(albums["entries"][1].get("overview").is_none());
    assert_eq!(browse(&mut client, 2)["entries"][0]["title"], "Overture");
    client
}

fn source() -> Value {
    json!({
        "Id":ID,"Container":"flac","Protocol":"File","SupportsDirectPlay":true,
        "MediaStreams":[{"Type":"Audio","Codec":"flac","Index":0}],
        "Path":"/private/music.flac","DirectStreamUrl":"https://untrusted.invalid/music"
    })
}

fn info(sources: Vec<Value>) -> Reply {
    (
        200,
        json!({"MediaSources":sources}).to_string().into_bytes(),
        "",
    )
}

fn play(root: u32, album: u32, song: u32) -> Value {
    json!({"action":"playmusic","root":item(root),"parent":item(album),"id":item(song)})
}

fn prepare(client: &mut Jellyfin, song: u32) -> String {
    let reply = request(client, play(1, 2, song));
    assert_eq!(reply["canResume"], false, "{reply}");
    let stream = reply["stream"].as_str().unwrap();
    assert!(is_direct_play(stream) && stream.ends_with("/Music.flac"));
    for secret in ["private", "untrusted", ID, &item(song)] {
        assert!(!reply.to_string().contains(secret));
    }
    stream.to_owned()
}

#[test]
fn music_reads_authenticated_originals_while_browsing_another_album() {
    let mut replies = catalogue();
    replies.extend([
        info(vec![source()]),
        (206, vec![b'f'], PROBE),
        page(vec![
            json!({"Id":item(7),"Name":"Moonlight","Type":"Audio","ParentId":item(6)}),
        ]),
        info(vec![source()]),
        (206, vec![b'f'], PROBE),
        (206, b"fLaC1234".to_vec(), READ),
        (206, b"fLaC5678".to_vec(), READ),
        (401, NOT_PERMITTED.to_vec(), ""),
        (401, NOT_PERMITTED.to_vec(), ""),
    ]);
    let (address, calls) = serve_with_headers(replies);
    let mut client = album(&address);
    for invalid in [play(9, 2, 3), play(1, 6, 3), play(1, 2, 7), play(1, 1, 2)] {
        assert!(request(&mut client, invalid)["error"].is_string());
    }
    assert!(request(&mut client, json!({"action":"play","id":item(3)}))["error"].is_string());
    let first = prepare(&mut client, 3);
    assert_eq!(browse(&mut client, 6)["entries"][0]["title"], "Moonlight");
    let next = prepare(&mut client, 4);
    assert_eq!(direct_play_title(&first).as_deref(), Some("Overture"));
    assert_eq!(direct_play_title(&next).as_deref(), Some("Finale"));
    assert!(!has_trickplay_source(&first));
    assert_eq!(initial_tracks(&first), [("vid", "no".to_owned())]);
    let mut audio = DirectStream::open(&first).unwrap();
    assert!(DirectStream::open(&first).is_none());
    assert!(ClipSource::current(&first).is_none() && !has_trickplay_source(&first));
    assert_eq!(audio.read_chunk(4).unwrap(), b"fLaC");
    let mut upcoming = DirectStream::open(&next).unwrap();
    assert_eq!(upcoming.read_chunk(8).unwrap(), b"fLaC5678");
    assert_eq!(audio.read_chunk(4).unwrap(), b"1234");
    assert!(audio.seek_to(5));
    assert_eq!(audio.read_chunk(3).unwrap(), b"234");
    // Only what came from the refused album ends.
    let mut queue = play(1, 6, 7);
    queue["action"] = json!("queuemusic");
    queue["ids"] = json!([item(7)]);
    queue.as_object_mut().unwrap().remove("id");
    let queued = request(&mut client, queue)["streams"][0].clone();
    let queued = queued.as_str().unwrap();
    assert!(!is_withdrawn_song(queued));
    assert_eq!(browse(&mut client, 6)["accessDenied"], true);
    assert!(is_withdrawn_song(queued));
    assert!(audio.seek_to(0));
    assert_eq!(audio.read_chunk(4).unwrap(), b"fLaC");
    assert_eq!(browse(&mut client, 2)["accessDenied"], true);
    assert!(audio.seek_to(0) && audio.read_chunk(1).is_err());
    assert!(upcoming.seek_to(0) && upcoming.read_chunk(1).is_err());
    assert!(request(&mut client, play(1, 2, 3))["error"].is_string());
    let calls = calls.join().unwrap();
    assert!(
        calls[1..]
            .iter()
            .all(|c| c.line.starts_with("GET ") && !c.line.contains("private"))
    );
    for (n, song) in [(5, 3), (8, 4), (9, 3), (10, 4)] {
        let call = &calls[n];
        assert!(
            call.line
                .starts_with(&format!("GET /jf/Audio/{}/stream?", item(song)))
        );
        assert!(
            call.line.contains("static=true") && call.line.contains(&format!("mediaSourceId={ID}"))
        );
        assert!(call.auth.contains("private-token"));
        assert_eq!(call.range, if n < 9 { "bytes=0-0" } else { "bytes=0-7" });
        if n >= 9 {
            assert_eq!(call.validator, "\"song\"");
        }
    }
}

#[test]
fn queued_album_resolves_only_the_chosen_track_and_expires_on_policy_change() {
    let mut replies = catalogue();
    replies.extend([info(vec![source()]), (206, vec![b'f'], PROBE), page(vec![])]);
    let (address, calls) = serve_with_headers(replies);
    let mut client = album(&address);
    let mut queue = play(1, 2, 3);
    queue["action"] = json!("queuemusic");
    queue["ids"] = json!([item(3), item(4), item(7)]);
    queue.as_object_mut().unwrap().remove("id");
    assert!(request(&mut client, queue.clone())["error"].is_string());
    queue["ids"] = json!([item(3), item(4)]);
    let reply = request(&mut client, queue);
    let streams = reply["streams"].as_array().expect("album queue");
    let first = streams[0].as_str().unwrap();
    let next = streams[1].as_str().unwrap();
    assert_eq!(direct_play_title(next).as_deref(), Some("Finale"));
    assert_eq!(initial_tracks(first), [("vid", "no".to_owned())]);
    assert!(DirectStream::open(next).is_some());
    assert_eq!(direct_play_title(next).as_deref(), Some("Finale"));
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[]}),
    );
    assert!(DirectStream::open(first).is_none());
    assert!(direct_play_title(next).is_none());
    let calls = calls.join().unwrap();
    assert_eq!(calls.len(), 7);
    assert!(calls[4].line.contains(&item(4)));
}

#[test]
fn logout_revokes_every_queued_song_and_its_metadata() {
    let mut replies = catalogue();
    replies.push((204, Vec::new(), ""));
    let (address, calls) = serve_with_headers(replies);
    let mut client = album(&address);
    let reply = request(
        &mut client,
        json!({"action":"queuemusic","root":item(1),"parent":item(2),"ids":[item(4),item(3)]}),
    );
    let streams = reply["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 2);
    assert_eq!(
        queued_music_track(streams[0].as_str().unwrap()),
        Some(item(4))
    );
    assert_eq!(
        queued_music_album(streams[1].as_str().unwrap()),
        Some(item(2))
    );
    assert_eq!(request(&mut client, json!({"action":"logout"})), json!({}));
    for url in streams.iter().map(|s| s.as_str().unwrap()) {
        assert!(queued_music_track(url).is_none());
        assert!(direct_play_title(url).is_none());
        assert!(DirectStream::open(url).is_none());
    }
    assert!(calls.join().unwrap()[4].line.contains("/Sessions/Logout"));
}

#[test]
fn dismissing_an_album_retires_only_its_pending_reader() {
    let mut replies = catalogue();
    for _ in 0..2 {
        replies.extend([info(vec![source()]), (206, vec![b'f'], PROBE)]);
    }
    let (address, calls) = serve_with_headers(replies);
    let mut client = album(&address);
    let first = prepare(&mut client, 3);
    let next = prepare(&mut client, 4);
    discard_music_stream(&first);
    assert!(DirectStream::open(&first).is_none());
    assert!(DirectStream::open(&next).is_some());
    calls.join().unwrap();
}

#[test]
fn music_keeps_only_two_pending_grants_and_revokes_them_on_policy_change() {
    let mut replies = catalogue();
    for _ in 0..3 {
        replies.extend([info(vec![source()]), (206, vec![b'f'], PROBE)]);
    }
    replies.push(page(vec![]));
    let (address, calls) = serve_with_headers(replies);
    let mut client = album(&address);
    let stale = prepare(&mut client, 3);
    let first = prepare(&mut client, 3);
    let next = prepare(&mut client, 4);
    assert_ne!(first, stale);
    assert!(DirectStream::open(&stale).is_none());
    assert!(DirectStream::open(&first).is_some());
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[]}),
    );
    assert!(DirectStream::open(&next).is_none());
    calls.join().unwrap();
}

#[test]
fn music_rejects_changed_edition_unsafe_source_redirect_and_non_range_reply() {
    let mut replies = catalogue();
    let mut invalid = source();
    invalid["Id"] = "../private".into();
    let mut remote = source();
    remote["IsRemote"] = true.into();
    let mut external = source();
    external["MediaStreams"][0]["IsExternal"] = true.into();
    replies.extend([
        info(vec![invalid]),
        info(vec![remote]),
        info(vec![external]),
        info(vec![source(), source()]),
        info(vec![source()]),
        (307, vec![], ""),
        info(vec![source()]),
        (200, vec![0], ""),
        info(vec![source()]),
        (206, vec![b'f'], PROBE),
        (
            206,
            b"fLaC1234".to_vec(),
            "Content-Range: bytes 0-7/8\r\nETag: \"changed\"\r\n",
        ),
    ]);
    let (address, calls) = serve_with_headers(replies);
    let mut client = album(&address);
    for _ in 0..6 {
        let reply = request(&mut client, play(1, 2, 3));
        assert!(reply["error"].is_string() && reply["stream"].is_null());
        assert!(!reply.to_string().contains("private"));
    }
    let uri = prepare(&mut client, 3);
    assert!(DirectStream::open(&uri).unwrap().read_chunk(8).is_err());
    calls.join().unwrap();
}

#[test]
fn saved_album_uses_edited_order_and_revalidates_each_audio_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut replies = catalogue();
    replies[0].1 = serde_json::to_vec(&json!({
        "User":{"Id":item(91),"Name":"Viewer"},"ServerId":item(92),"AccessToken":"private-token"
    }))
    .unwrap();
    let rows = || {
        page(vec![
            json!({"Id":item(3),"Name":"Overture","Type":"Audio","MediaSources":[source()]}),
            json!({"Id":item(4),"Name":"Finale","Type":"Audio","MediaSources":[source()]}),
        ])
    };
    let mut other = source();
    other["Id"] = "different".into();
    replies.extend([
        rows(),
        rows(),
        info(vec![source()]),
        (206, vec![b'f'], PROBE),
        (206, b"fLaC5678".to_vec(), READ),
        info(vec![source()]),
        (206, vec![b'f'], PROBE),
        (206, b"fLaC1234".to_vec(), READ),
        info(vec![other]),
    ]);
    let (address, calls) = serve_with_headers(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[],"viewing":{"directory":dir.path()}}),
    );
    browse(&mut client, 1);
    browse(&mut client, 2);
    let capture = request(
        &mut client,
        json!({"action":"captureplaylist","streams":[],
        "album":{"root":item(1),"parent":item(2),"tracks":[item(4),item(3),item(4)]}}),
    );
    let entries = capture["playlistEntries"].as_array().unwrap();
    assert_eq!(entries[0]["label"], "Finale");
    assert_eq!(entries[1]["label"], "Overture");
    assert_eq!(entries[2], entries[0]);
    assert!(!capture.to_string().contains("untrusted"));
    let pins = entries.iter().map(|row| &row["source"]).collect::<Vec<_>>();
    let prepared = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":pins}),
    );
    let first = prepared["playlistStreams"][0].as_str().unwrap();
    let second = prepared["playlistStreams"][1].as_str().unwrap();
    let repeated = prepared["playlistStreams"][2].as_str().unwrap();
    request(
        &mut client,
        json!({"action":"activateplaylist","batch":prepared["playlistBatch"]}),
    );
    assert_eq!(initial_tracks(first), [("vid", "no".into())]);
    let mut audio = DirectStream::open(first).unwrap();
    assert_eq!(audio.read_chunk(4).unwrap(), b"fLaC");
    assert!(ClipSource::current(first).is_none());
    let mut next = DirectStream::open(second).unwrap();
    assert_eq!(next.read_chunk(8).unwrap(), b"fLaC1234");
    // The repeated track's edition disappeared before it came up again.
    // Do not even probe one byte of the newly substituted recording.
    assert!(DirectStream::open(repeated).is_none());
    request(&mut client, json!({"action":"disconnect"}));
    assert!(!is_saved_playlist_stream(first));
    assert!(audio.read_chunk(1).is_err());
    let requests = calls.join().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.line.contains("PlaybackInfo"))
            .count(),
        3
    );
    assert!(
        requests[7]
            .line
            .starts_with(&format!("GET /jf/Audio/{}/stream?", item(4)))
    );
    assert!(
        requests[10]
            .line
            .starts_with(&format!("GET /jf/Audio/{}/stream?", item(3)))
    );
}

#[test]
fn a_song_goes_on_when_another_library_is_refused_and_ends_with_its_own() {
    let library = |n: u32, name: &str| json!({"Id":item(n),"Name":name,"Type":"CollectionFolder","CollectionType":"music"});
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        page(vec![library(1, "Studio"), library(8, "Attic")]),
        page(vec![
            json!({"Id":item(2),"Name":"Dawn","Type":"MusicAlbum","ParentId":item(1)}),
        ]),
        page(vec![
            json!({"Id":item(3),"Name":"Overture","Type":"Audio","ParentId":item(2)}),
        ]),
        info(vec![source()]),
        (206, vec![b'f'], PROBE),
        (401, NOT_PERMITTED.to_vec(), ""),
        (206, b"fLaC1234".to_vec(), READ),
        (401, NOT_PERMITTED.to_vec(), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[]}),
    );
    browse(&mut client, 1);
    browse(&mut client, 2);
    let stream = prepare(&mut client, 3);
    let mut audio = DirectStream::open(&stream).unwrap();
    let other = json!({"action":"children","root":item(8),"parent":item(8),"music":true});
    assert_eq!(request(&mut client, other)["accessDenied"], true);
    assert_eq!(audio.read_chunk(4).unwrap(), b"fLaC");
    assert_eq!(browse(&mut client, 1)["accessDenied"], true);
    assert!(audio.seek_to(0) && audio.read_chunk(1).is_err());
    assert_eq!(calls.join().unwrap().len(), 9);
}

#[test]
fn a_song_that_two_albums_hold_ends_only_with_its_own() {
    let song = |album: u32| {
        page(vec![
            json!({"Id":item(3),"Name":"Overture","Type":"Audio","ParentId":item(album)}),
        ])
    };
    let mut replies = catalogue();
    replies.extend([song(6), (401, NOT_PERMITTED.to_vec(), "")]);
    let (address, calls) = serve_with_headers(replies);
    let mut client = album(&address);
    browse(&mut client, 6);
    let mut queued = |album: u32| {
        let reply = request(
            &mut client,
            json!({"action":"queuemusic","root":item(1),"parent":item(album),"ids":[item(3)]}),
        );
        reply["streams"][0].as_str().unwrap().to_owned()
    };
    let (first, second) = (queued(2), queued(6));
    assert_eq!(queued(2), first, "the same row again");
    assert_eq!(browse(&mut client, 6)["accessDenied"], true);
    assert!(!is_withdrawn_song(&first));
    assert!(is_withdrawn_song(&second));
    calls.join().unwrap();
}

/// The same for a song of an album, at once and when its turn comes in the queue.
#[test]
fn no_song_is_asked_for_before_the_server_says_that_it_is_there() {
    let mut replies = catalogue();
    replies.extend([(404, vec![], ""), (404, vec![], "")]);
    let (address, calls) = serve_with_headers(replies);
    let mut client = album(&address);
    let refused = request(&mut client, play(1, 2, 3));
    assert_eq!(refused["error"], Failure::NotListed.message());
    let queued = request(
        &mut client,
        json!({"action":"queuemusic","root":item(1),"parent":item(2),"ids":[item(4)]}),
    );
    let stream = queued["streams"][0].as_str().unwrap();
    assert!(DirectStream::open(stream).is_none());
    let calls = calls.join().unwrap();
    for (call, song) in calls[calls.len() - 2..].iter().zip([3, 4]) {
        let info = format!("/Items/{}/PlaybackInfo ", item(song));
        assert!(call.line.contains(&info), "{}", call.line);
    }
}

/// #1762: the songs of a client, and a way to look at what a failed read leaves behind.
fn queued(client: &mut Jellyfin) -> [String; 2] {
    let ask =
        json!({"action":"queuemusic","root":item(1),"parent":item(2),"ids":[item(3),item(4)]});
    let reply = request(client, ask);
    [0, 1].map(|n| reply["streams"][n].as_str().unwrap().to_owned())
}

#[test]
fn a_song_tells_a_lost_connection_from_a_refusal() {
    use crate::jellyfin::broke_off;
    for (status, broke) in [
        (503, true),
        (429, true),
        (401, false),
        (403, false),
        (404, false),
    ] {
        let mut replies = catalogue();
        replies.extend([
            info(vec![source()]),
            (206, vec![b'f'], PROBE),
            (status, Vec::new(), ""),
            (206, b"fLaC1234".to_vec(), READ),
        ]);
        let (address, calls) = serve_with_headers(replies);
        let mut client = album(&address);
        let [song, other] = queued(&mut client);
        assert!(is_song(&song));
        let mut reader = DirectStream::open(&song).unwrap();
        assert!(reader.held().is_none(), "nothing was read");
        assert!(reader.read_chunk(4).is_err());
        assert_eq!(broke_off(&song), broke, "{status}");
        assert_eq!(reader.held().is_some(), broke, "{status}");
        assert!(!broke_off(&other));
        if status != 401 {
            assert_eq!(reader.read_chunk(4).unwrap(), b"fLaC");
            assert!(reader.held().is_none(), "this one went well");
        }
        // The account leaves: whatever was before, that is no lost connection.
        drop(client);
        assert!(reader.seek_to(0) && reader.read_chunk(4).is_err());
        assert!(!broke_off(&song) && reader.held().is_none());
        drop(calls);
    }
}

#[test]
fn a_failed_read_waits_only_for_a_player_that_can_answer() {
    use crate::jellyfin::{broke_off, hold_break};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    /// Who ends the wait.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Ends {
        NothingFollows,
        Player,
        Engine,
        PrivateSession,
        SignOut,
        Nobody,
    }
    let at_once = Duration::ZERO..Duration::from_millis(60);
    let asked = Duration::from_millis(150)..Duration::from_millis(600);
    for (ends, takes, broke) in [
        (Ends::NothingFollows, at_once, true),
        (Ends::Player, asked.clone(), true),
        (Ends::Engine, asked.clone(), true),
        (Ends::PrivateSession, asked.clone(), false),
        (Ends::SignOut, asked, false),
        (
            Ends::Nobody,
            Duration::from_millis(900)..Duration::from_millis(1500),
            true,
        ),
    ] {
        let mut replies = catalogue();
        replies.extend([
            info(vec![source()]),
            (206, vec![b'f'], PROBE),
            (503, Vec::new(), ""),
        ]);
        match ends {
            Ends::PrivateSession => replies.push(page(vec![])),
            Ends::SignOut => replies.push((204, Vec::new(), "")),
            _ => {}
        }
        let (address, calls) = serve_with_headers(replies);
        let mut client = album(&address);
        let [song, _] = queued(&mut client);
        let mut reader = DirectStream::open(&song).unwrap();
        if ends != Ends::NothingFollows {
            hold_break(&song, true);
        }
        assert!(reader.read_chunk(4).is_err());
        let held = reader.held().unwrap();
        let cancelled = AtomicBool::new(false);
        let took = std::thread::scope(|scope| {
            let waits = scope.spawn(|| {
                let since = Instant::now();
                held.wait(|| cancelled.load(Ordering::Acquire));
                since.elapsed()
            });
            std::thread::sleep(Duration::from_millis(200));
            match ends {
                Ends::NothingFollows | Ends::Nobody => {}
                Ends::Player => hold_break(&song, false),
                Ends::Engine => cancelled.store(true, Ordering::Release),
                Ends::PrivateSession => {
                    request(
                        &mut client,
                        json!({"action":"visibility","libraries":true,"show_adult":false,
                            "private_libraries":[],"private_session":true}),
                    );
                }
                Ends::SignOut => {
                    request(&mut client, json!({"action":"logout"}));
                }
            }
            waits.join().unwrap()
        });
        assert!(takes.contains(&took), "{ends:?}: {took:?}");
        assert_eq!(broke_off(&song), broke, "{ends:?}");
        // The engine asks again for what failed, and that does not wait once more.
        let held = reader.held().unwrap();
        let since = Instant::now();
        held.wait(|| false);
        assert!(since.elapsed() < Duration::from_millis(60), "{ends:?}");
        drop(calls);
    }
}

#[test]
fn queued_album_reports_closed_hours_and_clears_them_on_retry() {
    let mut replies = catalogue();
    replies.extend([
        (403, vec![], ""),
        info(vec![source()]),
        (206, vec![1], PROBE),
    ]);
    let (address, calls) = serve_with_headers(replies);
    let mut client = album(&address);
    let reply = request(
        &mut client,
        json!({"action":"queuemusic","root":item(1),"parent":item(2),"ids":[item(3)]}),
    );
    let stream = reply["streams"][0].as_str().unwrap();
    assert!(DirectStream::open(stream).is_none());
    assert!(saved_account_closed(stream));
    assert_eq!(
        saved_open_failure(stream).unwrap().message,
        Failure::AccountClosed.message()
    );
    assert!(DirectStream::open(stream).is_some());
    assert!(!saved_account_closed(stream));
    assert!(saved_open_failure(stream).is_none());
    calls.join().unwrap();
}

/// `logout` waits for its turn (#1875). The server is not asked for the next song before that either.
#[test]
fn a_queued_song_asks_for_nothing_after_the_sign_out() {
    let mut replies = catalogue();
    let before = replies.len();
    replies.push((204, vec![], ""));
    let (address, calls) = serve_with_headers(replies);
    let mut client = album(&address);
    let queue = json!({"action":"queuemusic","root":item(1),"parent":item(2),"ids":[item(3)]});
    let reply = request(&mut client, queue);
    let stream = reply["streams"][0].as_str().unwrap();
    assert!(!is_withdrawn_song(stream));
    client.sign_out().now();
    assert!(is_withdrawn_song(stream));
    assert!(DirectStream::open(stream).is_none());
    assert_eq!(direct_play_title(stream).as_deref(), Some("Overture"));
    request(&mut client, json!({"action":"logout"}));
    let calls = calls.join().unwrap();
    assert!(calls[before].line.contains("/Sessions/Logout"));
}

#[test]
fn private_jellyfin_album_rechecks_the_original_before_return() {
    restore_album(0, "missing");
}

#[test]
fn private_jellyfin_album_keeps_a_multi_edition_middle_song() {
    restore_album(0, "Audio");
}

#[test]
fn private_jellyfin_album_keeps_the_playing_edition_after_reordering() {
    restore_album(1, "Audio");
}

#[test]
fn private_jellyfin_album_skips_a_middle_song_that_became_a_movie() {
    restore_album(1, "Movie");
}

#[test]
fn private_jellyfin_album_does_not_substitute_a_different_recording() {
    restore_album(1, "replaced");
}

fn restore_album(active: usize, middle: &str) {
    use crate::playlist::{Playlist, PlaylistItem};
    use crate::queue_handoff::{FrontQueue, ShellQueueResume};
    let dir = tempfile::tempdir().unwrap();
    let mut replies = catalogue();
    replies[0].1 = serde_json::to_vec(&json!({
        "User":{"Id":item(91),"Name":"Viewer"},"ServerId":item(92),"AccessToken":"private-token"
    }))
    .unwrap();
    let tracks = (3..=5).map(
        |n| json!({"Id":item(n),"Name":item(n),"Type":"Audio","ParentId":item(2),"IndexNumber":n}),
    );
    replies[3] = page(tracks.collect());
    let mut mp3 = source();
    mp3["Id"] = "second".into();
    mp3["Container"] = "mp3".into();
    let playing = if middle == "replaced" {
        vec![source(), mp3.clone()]
    } else {
        vec![source()]
    };
    replies.extend([info(playing), (206, vec![1], PROBE)]);
    let mut listed = vec![
        json!({"Id":item(5),"Name":"Last","Type":"Audio","MediaSources":[source()]}),
        json!({"Id":item(3),"Name":"First","Type":"Audio","MediaSources":[source()]}),
    ];
    if middle == "replaced" {
        listed.push(json!({"Id":item(4),"Name":"Middle","Type":"Audio","MediaSources":[mp3]}));
    } else if middle != "missing" {
        listed.push(
            json!({"Id":item(4),"Name":"Middle","Type":middle,"MediaSources":[mp3,source()]}),
        );
    }
    let ancestry = json!([
        {"Id":item(1),"Name":"Studio","Type":"CollectionFolder"},
        {"Id":item(2),"Name":"Dawn","Type":"MusicAlbum"}
    ])
    .to_string()
    .into_bytes();
    let listed_count = listed.len();
    replies.push(page(listed));
    replies.extend((0..listed_count).map(|_| (200, ancestry.clone(), "")));
    replies.push((
        200,
        json!({"Id":item(91),"Name":"Viewer","Policy":{"EnableAllFolders":true}})
            .to_string()
            .into_bytes(),
        "",
    ));
    if middle == "Audio" {
        replies.extend([info(vec![source(), mp3]), (206, vec![1], PROBE)]);
    }
    let (address, calls) = serve_with_headers(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[],"viewing":{"directory":dir.path()}}),
    );
    browse(&mut client, 1);
    browse(&mut client, 2);
    let tracks = request(
        &mut client,
        json!({"action":"queuemusic","root":item(1),"parent":item(2),"ids":[item(3),item(4),item(5)]}),
    );
    let rows = tracks["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| PlaylistItem::Url(s.as_str().unwrap().to_owned()))
        .collect::<Vec<_>>();
    let current = tracks["streams"][active].as_str().unwrap();
    let _reader = DirectStream::open(current).unwrap();
    let list = Playlist::from_items(rows.clone(), Some(&rows[active]), false);
    let mut side = ShellQueueResume::default();
    assert!(side.hold_local(&FrontQueue {
        playlist: Some(&list),
        source: list.current(),
        position: Some(12.0),
        lane: crate::media_lanes::MediaLane::Music,
        private_session: false,
        resume_enabled: false,
    }));
    side.set_private(true);
    side.replaces();
    side.set_private(false);
    let queue = side.take_public_jellyfin().unwrap();
    assert_eq!(queue.lane(), crate::media_lanes::MediaLane::Music);
    assert_eq!(queue.position, 12.0);
    let sources = queue
        .jellyfin_refs()
        .iter()
        .map(|r| r.to_playlist_source())
        .collect::<Vec<_>>();
    let prepared = request(
        &mut client,
        json!({"action":"prepareplaylist","sources":sources}),
    );
    let streams = &prepared["playlistStreams"];
    assert_eq!(queue.index, active);
    assert_eq!(streams.as_array().map(Vec::len), Some(3), "{prepared}");
    request(
        &mut client,
        json!({"action":"activateplaylist","batch":prepared["playlistBatch"]}),
    );
    let stream = |i: usize| streams[i].as_str().unwrap();
    let grants = (0..3).map(|i| stream(i).to_owned()).collect::<Vec<_>>();
    let mut restored = Playlist::default();
    assert!(queue.restore_rows(&mut restored, grants));
    assert_eq!(restored.current_index(), Some(active));
    assert_ne!(stream(active), current);
    assert_eq!(direct_play_title(stream(0)).as_deref(), Some("First"));
    assert_eq!(direct_play_title(stream(2)).as_deref(), Some("Last"));
    if middle == "Audio" {
        assert_eq!(direct_play_title(stream(1)).as_deref(), Some("Middle"));
        assert!(DirectStream::open(stream(1)).is_some());
        let expected = if active == 1 { ID } else { "second" };
        assert!(
            calls
                .join()
                .unwrap()
                .last()
                .unwrap()
                .line
                .contains(&format!("mediaSourceId={expected}"))
        );
    } else {
        assert!(is_unavailable_playlist_stream(stream(1)));
        let next = restored.auto_advance_matching(
            |row| matches!(row, PlaylistItem::Url(url) if !is_unavailable_playlist_stream(url)),
        );
        assert_eq!(next, Some(2));
        calls.join().unwrap();
    }
}

#[test]
fn private_1899_requeueing_the_public_song_keeps_its_grant_separate() {
    let mut replies = catalogue();
    replies[0].1 = serde_json::to_vec(&json!({
        "User":{"Id":item(91),"Name":"Viewer"},"ServerId":item(92),"AccessToken":"private-token"
    }))
    .unwrap();
    let (address, calls) = serve_with_headers(replies);
    let dir = tempfile::tempdir().unwrap();
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[],"viewing":{"directory":dir.path()}}),
    );
    browse(&mut client, 1);
    browse(&mut client, 2);
    let [first, _] = queued(&mut client);
    let pin = resume_pin(&first).unwrap();
    let ask = json!({"action":"queuemusic","root":item(1),"parent":item(2),"ids":[item(3)],"private":true});
    let guest = request(&mut client, ask);
    let song = guest["streams"][0].as_str().unwrap();
    assert_ne!(song, first);
    assert!(resume_pin(song).is_none());
    assert_eq!(resume_pin(&first), Some(pin));
    assert_eq!(queued(&mut client)[0], first);
    calls.join().unwrap();
}
