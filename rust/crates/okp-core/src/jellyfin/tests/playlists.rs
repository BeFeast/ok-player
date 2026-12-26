use super::*;

type Reply = (u16, Vec<u8>, &'static str);
const PROBE: &str = "Content-Range: bytes 0-0/8\r\nETag: \"song\"\r\n";

fn item(n: u32) -> String {
    format!("{n:032x}")
}

fn page(rows: Vec<Value>, total: usize) -> Reply {
    (
        200,
        json!({"Items":rows,"TotalRecordCount":total})
            .to_string()
            .into_bytes(),
        "",
    )
}

fn song(n: u32, name: &str, kind: &str, number: u32) -> Value {
    // Playlist entries keep the ParentId of the album they come from.
    json!({"Id":item(n),"Name":name,"Type":kind,"ParentId":item(50),"IndexNumber":number,
    "Artists":["The Signals"],"RunTimeTicks":1_800_000_000u64})
}

fn info() -> Reply {
    let source = json!({
        "Id":ID,"Container":"flac","Protocol":"File","SupportsDirectPlay":true,
        "MediaStreams":[{"Type":"Audio","Codec":"flac","Index":0}],
        "Path":"/private/music.flac","DirectStreamUrl":"https://untrusted.invalid/music"
    });
    (
        200,
        json!({"MediaSources":[source]}).to_string().into_bytes(),
        "",
    )
}

fn configure(client: &mut Jellyfin, private: bool) {
    request(
        client,
        json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[],"private_session":private}),
    );
}

fn children(client: &mut Jellyfin, root: u32, parent: u32, offset: u32) -> Value {
    request(
        client,
        json!({"action":"children","root":item(root),"parent":item(parent),"offset":offset}),
    )
}

fn play(client: &mut Jellyfin, root: u32, parent: u32, id: u32) -> Value {
    request(
        client,
        json!({"action":"playmusic","root":item(root),"parent":item(parent),"id":item(id)}),
    )
}

fn stream(reply: &Value) -> String {
    assert_eq!(reply["canResume"], false, "{reply}");
    let stream = reply["stream"].as_str().unwrap();
    assert!(is_direct_play(stream) && stream.ends_with("/Music.flac"));
    for secret in ["private", "untrusted", ID] {
        assert!(!reply.to_string().contains(secret));
    }
    stream.to_owned()
}

fn titles(reply: &Value) -> Vec<&str> {
    reply["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["title"].as_str().unwrap())
        .collect()
}

#[test]
fn playlist_songs_play_in_server_order_without_granting_video_or_other_ids() {
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        page(
            vec![
                json!({"Id":item(1),"Name":"Playlists","Type":"CollectionFolder","CollectionType":"playlists"}),
            ],
            1,
        ),
        page(
            vec![
                json!({"Id":item(2),"Name":"Road Trip","Type":"Playlist","IsFolder":true,"ParentId":item(1)}),
            ],
            1,
        ),
        page(
            vec![
                song(3, "Second Song", "Audio", 2),
                json!({"Id":item(4),"Name":"Clip","Type":"Video","ParentId":item(60)}),
            ],
            4,
        ),
        page(
            vec![
                song(5, "First Song", "Audio", 1),
                song(6, "Chapter One", "AudioBook", 1),
            ],
            4,
        ),
        info(),
        (206, vec![b'f'], PROBE),
        info(),
        (206, vec![b'f'], PROBE),
        (401, NOT_PERMITTED.to_vec(), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    assert_eq!(titles(&children(&mut client, 1, 1, 0)), ["Road Trip"]);
    let first = children(&mut client, 1, 2, 0);
    assert_eq!(first["nextOffset"], 2);
    // The whole list is not known yet, so no song can start.
    assert!(play(&mut client, 1, 2, 3)["error"].is_string());
    let rest = children(&mut client, 1, 2, 2);
    assert!(rest["nextOffset"].is_null());
    // Playlist order, not album track numbers.
    assert_eq!(titles(&first), ["Second Song", "Clip"]);
    assert_eq!(titles(&rest), ["First Song", "Chapter One"]);
    assert_eq!(first["entries"][0]["artists"], json!(["The Signals"]));
    assert_eq!(first["entries"][0]["duration"], 180.0);
    assert!(first["entries"][0]["video"].is_null());
    assert!(first["entries"][1]["video"].is_object());

    // Audio grants never authorize the video command, and the video row,
    // the folder itself and unlisted IDs never authorize the audio handoff.
    assert!(request(&mut client, json!({"action":"play","id":item(3)}))["error"].is_string());
    for (root, parent, id) in [(1, 2, 4), (1, 2, 2), (1, 2, 7), (1, 1, 3), (9, 2, 3)] {
        assert!(play(&mut client, root, parent, id)["error"].is_string());
    }
    let later = stream(&play(&mut client, 1, 2, 5));
    let book = stream(&play(&mut client, 1, 2, 6));
    assert_eq!(direct_play_title(&later).as_deref(), Some("First Song"));
    assert_eq!(direct_play_title(&book).as_deref(), Some("Chapter One"));
    assert_eq!(initial_tracks(&later), [("vid", "no".to_owned())]);
    assert!(!has_trickplay_source(&later));

    // Losing access to the playlist retires both its grants and its handoffs.
    assert_eq!(children(&mut client, 1, 2, 0)["accessDenied"], true);
    assert!(DirectStream::open(&later).is_none());
    assert!(play(&mut client, 1, 2, 5)["error"].is_string());

    let calls = calls.join().unwrap();
    assert_eq!(calls.len(), 10);
    for listing in &calls[3..5] {
        assert!(listing.line.contains(&format!("parentId={}", item(2))));
        assert!(!listing.line.contains("sortBy") && !listing.line.contains("includeItemTypes"));
    }
    for (n, id) in [(5, 5), (7, 6)] {
        assert!(
            calls[n]
                .line
                .starts_with(&format!("GET /jf/Items/{}/PlaybackInfo", item(id)))
        );
        assert!(
            calls[n + 1]
                .line
                .starts_with(&format!("GET /jf/Audio/{}/stream?", item(id)))
        );
        assert!(calls[n + 1].line.contains("static=true"));
    }
}

#[test]
fn private_session_plays_loose_folder_songs_without_user_data_and_sign_out_revokes_them() {
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        page(
            vec![
                json!({"Id":item(1),"Name":"Shared","Type":"CollectionFolder","CollectionType":"folders"}),
            ],
            1,
        ),
        page(
            vec![
                song(3, "Demo", "Audio", 4),
                json!({"Id":item(8),"Name":"Sketches","Type":"Folder","IsFolder":true,"ParentId":item(1)}),
            ],
            2,
        ),
        info(),
        (206, vec![b'f'], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, true);
    let listing = children(&mut client, 1, 1, 0);
    assert_eq!(titles(&listing), ["Demo", "Sketches"]);
    assert!(listing["entries"][0]["progress"].is_null());
    let reply = play(&mut client, 1, 1, 3);
    let uri = stream(&reply);
    for field in ["progress", "position", "lastPlayed", "history"] {
        assert!(reply[field].is_null(), "{reply}");
    }
    // A folder is browsable, but it is not a song.
    assert!(play(&mut client, 1, 1, 8)["error"].is_string());

    request(&mut client, json!({"action":"disconnect"}));
    assert!(DirectStream::open(&uri).is_none());
    assert_eq!(play(&mut client, 1, 1, 3)["expired"], true);

    let calls = calls.join().unwrap();
    assert_eq!(calls.len(), 5);
    assert!(calls[2].line.contains("enableUserData=false"));
    // Private playback reads the original and never reports progress.
    assert!(calls[1..].iter().all(|c| c.line.starts_with("GET ")));
    assert!(!calls.iter().any(|c| c.line.contains("/Sessions/")));
}

#[test]
fn playlist_queue_can_be_saved_in_the_listeners_order() {
    let dir = tempfile::tempdir().unwrap();
    let listed = |n: u32, name: &str| {
        let mut row = song(n, name, "Audio", 1);
        row["MediaSources"] = json!([{
            "Id":ID,"Container":"flac","Protocol":"File","SupportsDirectPlay":true,
            "MediaStreams":[{"Type":"Audio","Codec":"flac","Index":0}]
        }]);
        row
    };
    let (address, calls) = serve_with_headers(vec![
        (
            200,
            serde_json::to_vec(&json!({
                "User":{"Id":item(91),"Name":"Viewer"},"ServerId":item(92),
                "AccessToken":"private-token"
            }))
            .unwrap(),
            "",
        ),
        page(
            vec![
                json!({"Id":item(1),"Name":"Playlists","Type":"CollectionFolder","CollectionType":"playlists"}),
            ],
            1,
        ),
        page(
            vec![
                json!({"Id":item(2),"Name":"Road Trip","Type":"Playlist","IsFolder":true,"ParentId":item(1)}),
            ],
            1,
        ),
        page(
            vec![song(3, "Opener", "Audio", 7), song(5, "Closer", "Audio", 1)],
            2,
        ),
        page(vec![listed(5, "Closer"), listed(3, "Opener")], 2),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[],"viewing":{"directory":dir.path()}}),
    );
    children(&mut client, 1, 1, 0);
    assert_eq!(
        titles(&children(&mut client, 1, 2, 0)),
        ["Opener", "Closer"]
    );
    let capture = |client: &mut Jellyfin, tracks: Vec<String>| {
        request(
            client,
            json!({"action":"captureplaylist","streams":[],
            "album":{"root":item(1),"parent":item(2),"tracks":tracks}}),
        )
    };
    assert!(capture(&mut client, vec![item(4)])["error"].is_string());
    let saved = capture(&mut client, vec![item(5), item(3)]);
    let entries = saved["playlistEntries"].as_array().unwrap();
    assert_eq!(entries[0]["label"], "Closer");
    assert_eq!(entries[1]["label"], "Opener");
    assert_eq!(calls.join().unwrap().len(), 5);
}
