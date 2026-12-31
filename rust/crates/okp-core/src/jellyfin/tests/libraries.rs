use super::*;

fn page(rows: Vec<Value>) -> (u16, Vec<u8>) {
    body(&json!({"Items":rows,"TotalRecordCount":rows.len()}).to_string())
}

fn node(n: u128, name: &str, kind: &str) -> Value {
    json!({"Id":format!("{n:032x}"),"Name":name,"Type":kind})
}

fn child(parent: u128, n: u128, name: &str, kind: &str) -> Value {
    let mut row = node(n, name, kind);
    row["ParentId"] = format!("{parent:032x}").into();
    row
}

fn root(n: u128, name: &str, collection: &str) -> Value {
    let mut view = node(n, name, "CollectionFolder");
    view["CollectionType"] = collection.into();
    view
}

fn configure(client: &mut Jellyfin, private: bool) -> Value {
    request(
        client,
        json!({"action":"visibility", "libraries":true, "private_session":private,
        "show_adult":false,"private_libraries":[format!("{:032x}",99)]}),
    )
}

fn children(client: &mut Jellyfin, root: u128, parent: u128, offset: u32) -> Value {
    request(
        client,
        json!({"action":"children","root":format!("{root:032x}"),
        "parent":format!("{parent:032x}"),"offset":offset}),
    )
}

fn music(client: &mut Jellyfin, root: u128, parent: u128, offset: u32) -> Value {
    request(
        client,
        json!({"action":"children","music":true,"root":format!("{root:032x}"),
        "parent":format!("{parent:032x}"),"offset":offset}),
    )
}

#[test]
fn authorized_photo_supplies_an_image_but_never_a_video_or_folder_grant() {
    let mut photo = child(1, 2, "Morning", "Photo");
    photo["ImageTags"] = json!({"Primary":"private-version"});
    let mut art = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut art)
        .encode_image(&image::RgbImage::new(9, 16))
        .unwrap();
    let (url, calls) = serve(vec![
        body(
            &json!({"User":{"Name":"Viewer","Id":Uuid::from_u128(21)},
            "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"})
            .to_string(),
        ),
        page(vec![root(1, "Travel", "photos")]),
        page(vec![photo, child(1, 3, "No image", "Photo")]),
        (200, art.clone()),
        page(vec![root(1, "Travel", "photos")]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    configure(&mut client, false);
    let result = children(&mut client, 1, 1, 0);
    let rows = &result["entries"];
    assert_eq!(rows[0]["artwork"], true);
    assert_eq!(rows[0]["folder"], false);
    assert!(rows[0]["video"].is_null());
    assert_eq!(rows[1]["artwork"], false);
    assert!(!result.to_string().contains("private-version"));
    let id = format!("{:032x}", 2);
    for action in ["play", "details", "backdrop"] {
        assert!(request(&mut client, json!({"action":action,"id":id}))["error"].is_string());
    }
    assert!(children(&mut client, 1, 2, 0)["error"].is_string());
    let query = json!({"action":"artworks","ids":[id,format!("{:032x}",3)]});
    let reply = request(&mut client, query);
    assert_eq!(reply["images"], json!({(id.clone()):STANDARD.encode(&art)}));
    configure(&mut client, true);
    assert!(request(&mut client, json!({"action":"artwork","id":id}))["error"].is_string());
    let requests = calls.join().unwrap();
    assert!(requests[3].line.contains("/Images/Primary?"));
}

#[test]
fn directory_artwork_uses_the_issued_image_only_and_never_grants_playback_for_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let mut series = child(1, 2, "Stories", "Series");
    series["ImageTags"] = json!({"Primary":"private-version","Thumb":"ignore"});
    let mut clip = child(1, 3, "Morning", "Video");
    clip["ImageTags"] = json!({"Thumb":"private-version"});
    let mut other = child(1, 4, "Evening", "Video");
    other["BackdropImageTags"] = json!(["private-version"]);
    let mut art = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut art)
        .encode_image(&image::RgbImage::new(16, 9))
        .unwrap();
    let (url, calls) = serve(vec![
        body(
            &json!({"User":{"Name":"Viewer","Id":Uuid::from_u128(21)},
            "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"})
            .to_string(),
        ),
        page(vec![root(1, "Studio", "mixed")]),
        page(vec![series, clip, other, child(1, 5, "Clips", "Folder")]),
        (200, art.clone()),
        (200, art.clone()),
        (200, art.clone()),
        page(vec![child(1, 2, "Stories", "Series")]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[],"viewing":{"directory":dir.path(),"cache_directory":dir.path().join("cache")}}),
    );
    let result = children(&mut client, 1, 1, 0);
    let entries = &result["entries"];
    let series = &entries[0];
    assert_eq!(series["artwork"], true);
    assert_eq!(entries[1]["video"]["artwork"], true);
    assert_eq!(entries[2]["video"]["artwork"], true);
    assert!(!result.to_string().contains("private-version"));
    let id = series["id"].as_str().unwrap();
    for action in ["play", "details", "backdrop"] {
        assert!(request(&mut client, json!({"action":action,"id":id}))["error"].is_string());
    }
    for n in 2..=4 {
        let key = format!("{n:032x}");
        let query = json!({"action":"artworks","ids":[key,format!("{:032x}",5)]});
        for _ in 0..2 {
            let batch = request(&mut client, query.clone());
            assert_eq!(
                batch["images"],
                json!({(key.clone()):STANDARD.encode(&art)})
            );
        }
    }
    let refreshed = children(&mut client, 1, 1, 0);
    assert_eq!(refreshed["entries"][0]["artwork"], false);
    assert!(request(&mut client, json!({"action":"artwork","id":id}))["error"].is_string());
    let requests = calls.join().unwrap();
    for (req, source) in requests[3..6]
        .iter()
        .zip(["Primary", "Thumb", "Backdrop/0"])
    {
        assert!(req.line.contains(&format!("/Images/{source}?")));
        assert!(req.line.contains("maxWidth=380"));
    }
}

#[test]
fn music_grid_pages_are_scoped_to_the_selected_library_and_reuse_versioned_artwork() {
    let dir = tempfile::tempdir().unwrap();
    let mut album = child(40, 5, "Night Shift", "MusicAlbum");
    album["Artists"] = json!(["Guest"]);
    album["AlbumArtists"] = json!([{"Name":"Quartet"}]);
    album["RunTimeTicks"] = 9_500_000_000u64.into();
    album["ProductionYear"] = 1998.into();
    album["ImageTags"] = json!({"Primary":"private-version"});
    album["Path"] = "never-expose".into();
    let mut art = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut art)
        .encode_image(&image::RgbImage::new(12, 12))
        .unwrap();
    let roots = page(vec![
        root(1, "Records", "music"),
        root(2, "Cinema", "movies"),
    ]);
    let (url, calls) =
        serve(vec![
        body(&json!({"User":{"Name":"Viewer","Id":Uuid::from_u128(21)},
                    "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"}).to_string()),
        roots.clone(),
        body(&json!({"Items":[album,child(2,6,"Foreign","MusicAlbum"),child(1,7,"Film","Movie")],
            "StartIndex":0,"TotalRecordCount":4}).to_string()),
        (200, art.clone()),
        body(&json!({"Items":[child(1,8,"Recital","MusicAlbum")],
            "StartIndex":3,"TotalRecordCount":4}).to_string()),
        roots,
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let policy = json!({"action":"visibility","show_adult":false,"private_libraries":[],
        "libraries":true,"viewing":{"directory":dir.path(),"cache_directory":dir.path().join("cache")}});
    request(&mut client, policy.clone());
    assert!(music(&mut client, 2, 2, 0)["error"].is_string());
    let first = music(&mut client, 1, 1, 0);
    assert_eq!(first["nextOffset"], 3);
    assert_eq!(first["entries"].as_array().unwrap().len(), 1);
    let record = &first["entries"][0];
    assert_eq!(record["artists"], json!(["Quartet"]));
    assert_eq!(record["year"], 1998);
    assert_eq!(record["duration"], 950.0);
    assert_eq!(record["artwork"], true);
    assert!(record["artworkTag"].is_string());
    assert!(!first.to_string().contains("private-version"));
    assert!(!first.to_string().contains("never-expose"));
    let id = record["id"].as_str().unwrap();
    assert!(request(&mut client, json!({"action":"details","id":id}))["error"].is_string());
    let query = json!({"action":"artworks","ids":[id,format!("{:032x}",6)]});
    for _ in 0..2 {
        let batch = request(&mut client, query.clone());
        assert_eq!(batch["images"], json!({(id):STANDARD.encode(&art)}));
    }
    assert!(children(&mut client, 1, 1, 3)["error"].is_string());
    assert!(music(&mut client, 1, 1, 2)["error"].is_string());
    let second = music(&mut client, 1, 1, 3);
    assert_eq!(second["entries"][0]["title"], "Recital");
    assert_eq!(second["entries"][0]["artwork"], false);
    assert!(second["nextOffset"].is_null());
    request(&mut client, policy);
    assert_eq!(request(&mut client, query)["images"], json!({}));
    assert!(music(&mut client, 1, 5, 0)["error"].is_string());
    let requests = calls.join().unwrap();
    for fragment in [
        "recursive=true",
        "includeItemTypes=MusicAlbum",
        "sortBy=AlbumArtist%2CProductionYear%2CSortName",
        "enableUserData=false",
    ] {
        assert!(requests[2].line.contains(fragment), "{fragment}");
    }
    assert!(
        requests[3]
            .line
            .contains(&format!("/Items/{id}/Images/Primary"))
    );
    assert!(requests[4].line.contains("startIndex=3"));
    assert_eq!(requests.len(), 6);
}

#[test]
fn music_album_pages_order_discs_and_tracks_and_reject_cross_library_audio() {
    let records = root(1, "Records", "music");
    let other = root(2, "Session", "music");
    let song = |n: u128, disc: u32, number: u32| {
        let mut row = child(5, n, "Song", "Audio");
        row["ParentIndexNumber"] = disc.into();
        row["IndexNumber"] = number.into();
        row["AlbumId"] = format!("{:032x}", 5).into();
        row
    };
    let mut foreign = song(14, 1, 3);
    foreign["AlbumId"] = format!("{:032x}", 6).into();
    let mut nested = song(13, 2, 1);
    nested["ParentId"] = format!("{:032x}", 70).into();
    let (url, calls) = serve(vec![
        body(LOGIN),
        page(vec![records.clone(), other.clone()]),
        page(vec![
            child(1, 5, "Double", "MusicAlbum"),
            child(1, 6, "Other", "MusicAlbum"),
        ]),
        body(
            &json!({"Items":[song(12,1,2),song(11,1,1),foreign,child(5,15,"Movie","Video")],
            "StartIndex":0,"TotalRecordCount":6})
            .to_string(),
        ),
        body(
            &json!({"Items":[nested,song(16,2,2)],"StartIndex":4,"TotalRecordCount":6}).to_string(),
        ),
        body(&json!([records]).to_string()),
        page(vec![child(6, 17, "Another", "Audio")]),
        refusal(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    configure(&mut client, true);
    assert_eq!(
        music(&mut client, 1, 1, 0)["entries"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(music(&mut client, 2, 5, 0)["error"].is_string());
    let first = music(&mut client, 1, 5, 0);
    assert_eq!(first["nextOffset"], 4);
    assert_eq!(first["entries"].as_array().unwrap().len(), 2);
    assert_eq!(first["entries"][0]["number"], 1);
    assert_eq!(first["entries"][1]["number"], 2);
    let play = |n: u128| {
        json!({"action":"playmusic","root":format!("{:032x}",1),
        "parent":format!("{:032x}",5),"id":format!("{n:032x}")})
    };
    assert!(request(&mut client, play(11))["error"].is_string());
    let second = music(&mut client, 1, 5, 4);
    assert_eq!(second["entries"][0]["disc"], 2);
    assert_eq!(second["entries"][0]["number"], 1);
    assert!(second["nextOffset"].is_null());
    assert!(request(&mut client, play(14))["error"].is_string());
    assert!(request(&mut client, play(15))["error"].is_string());
    assert_eq!(
        music(&mut client, 1, 6, 0)["entries"][0]["title"],
        "Another"
    );
    assert!(request(&mut client, play(17))["error"].is_string());
    assert_eq!(music(&mut client, 1, 6, 0)["accessDenied"], true);
    let tracks = |client: &Jellyfin, album: u128| {
        let (root, album) = (Uuid::from_u128(1), Uuid::from_u128(album));
        client.catalogue.music_tracks(root, album).is_ok()
    };
    assert!(tracks(&client, 5) && !tracks(&client, 6));
    let requests = calls.join().unwrap();
    assert_eq!(requests.len(), 8);
    assert!(requests[3].line.contains("includeItemTypes=Audio"));
    assert!(requests[3].line.contains("sortBy=ParentIndexNumber"));
    assert!(requests[4].line.contains("startIndex=4"));
    assert!(requests[5].line.contains("/Ancestors"));
}

#[test]
fn music_virtual_album_does_not_import_another_visible_library() {
    let mut album = child(1, 5, "Variations", "MusicAlbum");
    album["LocationType"] = "Virtual".into();
    album["AlbumArtist"] = "Quartet".into();
    let mut foreign = child(2, 12, "Foreign", "Audio");
    foreign["AlbumId"] = format!("{:032x}", 5).into();
    let (url, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(1, "Records", "music"),
            root(2, "Studio", "music"),
        ]),
        page(vec![album]),
        page(vec![
            child(5, 10, "Here", "Audio"),
            child(2, 11, "Other", "Audio"),
            foreign,
        ]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(
        &mut client,
        json!({"action":"visibility","show_adult":false,"private_libraries":[],"libraries":true}),
    );
    let grid = music(&mut client, 1, 1, 0);
    assert_eq!(grid["entries"][0]["artists"], json!(["Quartet"]));
    let songs = music(&mut client, 1, 5, 0);
    assert_eq!(songs["entries"].as_array().unwrap().len(), 1);
    assert_eq!(songs["entries"][0]["title"], "Here");
    assert_eq!(calls.join().unwrap().len(), 4);
}

#[test]
fn user_views_preserve_server_order_and_scope_each_music_library_without_a_scan() {
    let mut track = child(6, 8, "Overture", "Audio");
    track["RunTimeTicks"] = 1_235_000_000u64.into();
    track["Artists"] = json!(["A", "B"]);
    track["IndexNumber"] = 2.into();
    track["Path"] = "/not-for-the-shell".into();
    let mut video = child(1, 9, "Rehearsal", "Video");
    video["UserData"] = json!({"PlaybackPositionTicks":20_000_000,"Played":true,"IsFavorite":true});
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(4, "Records", "music"),
            root(1, "Cinema", "movies"),
            root(2, "Records", "music"),
            root(4, "Repeated ID", "music"),
            root(3, "XXX", "music"),
            root(99, "Hidden", "music"),
        ]),
        page(vec![child(4, 5, "Studio", "Folder")]),
        page(vec![child(5, 6, "Evening", "MusicAlbum")]),
        page(vec![track]),
        page(vec![child(2, 7, "Concerts", "MusicArtist")]),
        page(vec![video]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let reply = configure(&mut client, true);
    let roots = reply["libraries"].as_array().unwrap();
    assert_eq!(roots.len(), 3);
    assert_eq!(
        roots
            .iter()
            .map(|v| v["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>(),
        [4, 1, 2]
            .iter()
            .map(|n| format!("{n:032x}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(roots[0]["title"], "Records");
    assert_eq!(roots[2]["title"], "Records");
    assert!(children(&mut client, 99, 99, 0)["error"].is_string());
    assert!(children(&mut client, 4, 6, 0)["error"].is_string());
    assert_eq!(children(&mut client, 4, 4, 0)["entries"][0]["folder"], true);
    assert!(children(&mut client, 2, 5, 0)["error"].is_string());
    assert_eq!(
        children(&mut client, 4, 5, 0)["entries"][0]["kind"],
        "MusicAlbum"
    );
    let tracks = children(&mut client, 4, 6, 0);
    let audio = &tracks["entries"][0];
    assert_eq!(audio["title"], "Overture");
    assert_eq!(audio["duration"], 123.5);
    assert_eq!(audio["artists"], json!(["A", "B"]));
    assert_eq!(audio["number"], 2);
    assert!(audio["video"].is_null() && !tracks.to_string().contains("not-for-the-shell"));
    assert!(children(&mut client, 4, 8, 0)["error"].is_string());
    assert!(request(&mut client, json!({"action":"play","id":audio["id"]}))["error"].is_string());
    assert_eq!(
        children(&mut client, 2, 2, 0)["entries"][0]["title"],
        "Concerts"
    );
    let cinema = children(&mut client, 1, 1, 0);
    let film = &cinema["entries"][0]["video"];
    assert_eq!(film["position"], 0.0);
    assert!(film.get("played").is_none() && film.get("favorite").is_none());
    let calls = calls.join().unwrap();
    assert!(calls[1].line.starts_with("GET /jf/UserViews?"));
    for (call, parent) in calls[2..].iter().zip([4, 5, 6, 2, 1]) {
        assert!(call.line.starts_with("GET /jf/Items?"));
        for query in [
            format!("parentId={parent:032x}"),
            "recursive=false".into(),
            "enableUserData=false".into(),
            "limit=36".into(),
        ] {
            assert!(call.line.contains(&query), "{query}");
        }
    }
}

#[test]
fn refresh_renames_views_and_a_new_login_cannot_reuse_a_folder_or_playback_grant() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "A", "music")]),
        page(vec![root(1, "B", "music")]),
        page(vec![
            child(1, 5, "First", "Folder"),
            child(1, 7, "Feature", "Movie"),
        ]),
        (204, vec![]),
        body(LOGIN),
        page(vec![root(2, "Screen", "movies")]),
        page(vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    assert_eq!(configure(&mut client, false)["libraries"][0]["title"], "A");
    assert_eq!(configure(&mut client, false)["libraries"][0]["title"], "B");
    let items = children(&mut client, 1, 1, 0);
    let id = items["entries"][1]["id"].as_str().unwrap();
    assert_eq!(client.catalogue.title(id).unwrap(), "Feature");
    request(&mut client, json!({"action":"logout"}));
    login(&mut client, &address);
    assert_eq!(
        configure(&mut client, false)["libraries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(children(&mut client, 1, 5, 0)["error"].is_string());
    assert!(children(&mut client, 2, 5, 0)["error"].is_string());
    assert!(client.catalogue.title(id).is_err());
    assert_eq!(children(&mut client, 2, 2, 0)["entries"], json!([]));
    calls.join().unwrap();
}

#[test]
fn offsets_count_raw_entries_and_expiry_invalidates_the_whole_chain() {
    let mut rows = (10..46)
        .map(|n| child(1, n, "Folder", "Folder"))
        .collect::<Vec<_>>();
    rows[1]["Tags"] = json!(["Adult"]);
    rows[2] = rows[3].clone();
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Root", "mixed")]),
        body(&json!({"Items":rows,"TotalRecordCount":37,"StartIndex":0}).to_string()),
        body(
            &json!({"Items":[child(1,47,"Last","Folder")],"TotalRecordCount":37,"StartIndex":36})
                .to_string(),
        ),
        (401, vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let first = children(&mut client, 1, 1, 0);
    assert_eq!(first["entries"].as_array().unwrap().len(), 34);
    assert_eq!(first["nextOffset"], 36);
    assert!(children(&mut client, 1, 11, 0)["error"].is_string());
    assert!(children(&mut client, 1, 1, 35)["error"].is_string());
    let last = children(&mut client, 1, 1, 36);
    assert_eq!(last["entries"][0]["title"], "Last");
    assert!(last["nextOffset"].is_null());
    assert_eq!(children(&mut client, 1, 47, 0)["expired"], true);
    assert_eq!(children(&mut client, 1, 1, 0)["expired"], true);
    let calls = calls.join().unwrap();
    assert!(calls[3].line.contains("startIndex=36"));
}

#[test]
fn refusing_a_folder_retires_its_cached_navigation_and_video_actions() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(2, "Screen", "movies"),
            root(3, "Trips", "movies"),
        ]),
        page(vec![
            child(2, 5, "Seasons", "Folder"),
            child(2, 7, "Feature", "Movie"),
            child(99, 8, "Elsewhere", "Folder"),
        ]),
        page(vec![
            child(5, 9, "Pilot", "Movie"),
            child(5, 10, "Extras", "Folder"),
        ]),
        refusal(),
        refusal(),
        page(vec![child(3, 11, "Holiday", "Movie")]),
        page(vec![child(2, 7, "Feature", "Movie")]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let page = children(&mut client, 2, 2, 0);
    assert_eq!(page["entries"].as_array().unwrap().len(), 2);
    let id = page["entries"][1]["video"]["id"].as_str().unwrap();
    assert_eq!(client.catalogue.title(id).unwrap(), "Feature");
    let queued = request(
        &mut client,
        json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
    );
    assert_eq!(queued["queued"][0]["id"], id);
    let inside = children(&mut client, 2, 5, 0);
    let pilot = inside["entries"][0]["video"]["id"].as_str().unwrap();
    assert_eq!(client.catalogue.title(pilot).unwrap(), "Pilot");

    // The folder and what was open only through it. The library around it was not refused.
    let denied = children(&mut client, 2, 5, 0);
    assert_eq!(denied["accessDenied"], true);
    assert_eq!(denied["queued"][0]["id"], id);
    assert!(client.catalogue.title(pilot).is_err());
    assert_eq!(client.catalogue.title(id).unwrap(), "Feature");
    for closed in [5, 10] {
        let reply = children(&mut client, 2, closed, 0);
        assert!(reply["error"].is_string() && reply["accessDenied"].is_null());
    }

    // The library itself: another one goes on, and this one is asked for again.
    let denied = children(&mut client, 2, 2, 0);
    assert_eq!(denied["accessDenied"], true);
    assert_eq!(denied["queued"], json!([]));
    assert!(client.queue.next(id).is_err());
    assert!(request(&mut client, json!({"action":"playqueued","id":id}))["error"].is_string());
    assert!(client.catalogue.title(id).is_err());
    assert_eq!(
        children(&mut client, 3, 3, 0)["entries"][0]["title"],
        "Holiday"
    );
    assert_eq!(
        children(&mut client, 2, 2, 0)["entries"][0]["title"],
        "Feature"
    );
    assert_eq!(calls.join().unwrap().len(), 8);
}

#[test]
fn transient_429_or_503_opens_library_and_preserves_unchecked_tail_in_order() {
    for status in [503, 429] {
        let root = root(2, "Screen", "movies");
        let a = child(2, 3, "A", "Movie");
        let b = child(2, 4, "B", "Movie");
        let c = child(2, 5, "C", "Movie");
        let (address, calls) = serve(vec![
            body(LOGIN),
            page(vec![root.clone()]),
            page(vec![a.clone(), b.clone(), c.clone()]),
            (403, OUT_OF_HOURS.to_vec()),
            // Round 1: library opens; A verified, B hits 429/503, C not queried yet.
            page(vec![root.clone()]),
            body(&a.to_string()),
            (status, Vec::new()),
            // Next request automatically retries [B, C], then serves the children page.
            body(&b.to_string()),
            body(&c.to_string()),
            page(vec![a.clone(), b.clone(), c.clone()]),
        ]);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        let configure = |client: &mut Jellyfin| {
            request(
                client,
                json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[]}),
            )
        };
        assert!(configure(&mut client)["error"].is_null());
        let page = children(&mut client, 2, 2, 0);
        for entry in page["entries"].as_array().unwrap().iter().rev() {
            let id = &entry["video"]["id"];
            let queued = request(
                &mut client,
                json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
            );
            assert_eq!(queued["queued"][0]["id"], *id);
        }
        assert_eq!(
            configure(&mut client)["error"],
            Failure::AccountClosed.message()
        );

        let opened = configure(&mut client);
        assert!(opened["error"].is_null(), "{opened}");
        let live: Vec<_> = opened["queued"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| &row["id"])
            .collect();
        assert_eq!(live, [&a["Id"]]);
        let held_ids: Vec<_> = client
            .held_queue
            .as_ref()
            .unwrap()
            .entries()
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(
            held_ids,
            [&b["Id"], &c["Id"]].map(|id| id.as_str().unwrap())
        );

        // Next request works normally (library is open) and automatically retries [B, C].
        let next_page = children(&mut client, 2, 2, 0);
        assert!(next_page["error"].is_null(), "{next_page}");
        assert!(client.held_queue.is_none());
        let final_ids: Vec<_> = client
            .queue
            .entries()
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(
            final_ids,
            [&a["Id"], &b["Id"], &c["Id"]].map(|id| id.as_str().unwrap())
        );
        assert_eq!(calls.join().unwrap().len(), 10);
    }
}

#[test]
fn http_500_on_one_held_row_keeps_checking_others_and_restores_original_order() {
    let root = root(2, "Screen", "movies");
    let a = child(2, 3, "A", "Movie");
    let b = child(2, 4, "B", "Movie");
    let c = child(2, 5, "C", "Movie");
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root.clone()]),
        page(vec![a.clone(), b.clone(), c.clone()]),
        (403, OUT_OF_HOURS.to_vec()),
        // Round 1: A hits 500 (affects only A), B and C still get checked and open immediately.
        page(vec![root]),
        (500, Vec::new()),
        body(&b.to_string()),
        body(&c.to_string()),
        // Next request retries A and restores it BEFORE B -> [A, B, C].
        body(&a.to_string()),
        page(vec![a.clone(), b.clone(), c.clone()]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let configure = |client: &mut Jellyfin| {
        request(
            client,
            json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[]}),
        )
    };
    assert!(configure(&mut client)["error"].is_null());
    let page = children(&mut client, 2, 2, 0);
    for entry in page["entries"].as_array().unwrap().iter().rev() {
        let id = &entry["video"]["id"];
        request(
            &mut client,
            json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
        );
    }
    assert_eq!(
        configure(&mut client)["error"],
        Failure::AccountClosed.message()
    );

    let opened = configure(&mut client);
    assert!(opened["error"].is_null(), "{opened}");
    let live: Vec<_> = opened["queued"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| &row["id"])
        .collect();
    assert_eq!(live, [&b["Id"], &c["Id"]]);
    let held_ids: Vec<_> = client
        .held_queue
        .as_ref()
        .unwrap()
        .entries()
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(held_ids, [a["Id"].as_str().unwrap()]);

    let next_page = children(&mut client, 2, 2, 0);
    assert!(next_page["error"].is_null(), "{next_page}");
    assert!(client.held_queue.is_none());
    let final_ids: Vec<_> = client
        .queue
        .entries()
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(
        final_ids,
        [&a["Id"], &b["Id"], &c["Id"]].map(|id| id.as_str().unwrap())
    );
    assert_eq!(calls.join().unwrap().len(), 10);
}

#[test]
fn recheck_honors_retry_after_without_closing_library_and_policy_change_resets_it() {
    let root = root(2, "Screen", "movies");
    let a = child(2, 3, "A", "Movie");
    let b = child(2, 4, "B", "Movie");
    let c = child(2, 5, "C", "Movie");
    let (address, calls) = serve_with_hook(
        vec![
            (200, LOGIN.as_bytes().to_vec(), ""),
            (200, page(vec![root.clone()]).1, ""),
            (200, page(vec![a.clone(), b.clone(), c.clone()]).1, ""),
            (403, OUT_OF_HOURS.to_vec(), ""),
            // Round 1: A verified, B returns 429 + Retry-After: 60, library opens with [A].
            (200, page(vec![root.clone()]).1, ""),
            (200, a.to_string().into_bytes(), ""),
            (429, Vec::new(), "Retry-After: 60\r\n"),
            // During Retry-After: browsing works WITHOUT rechecking held rows.
            (200, page(vec![a.clone(), b.clone(), c.clone()]).1, ""),
            // Same-policy visibility also opens WITHOUT rechecking held rows.
            (200, page(vec![root.clone()]).1, ""),
            // Policy change (show_adult: false) resets Retry-After and rechecks [A, B, C].
            (200, page(vec![root]).1, ""),
            (200, a.to_string().into_bytes(), ""),
            (200, b.to_string().into_bytes(), ""),
            (200, c.to_string().into_bytes(), ""),
        ],
        |_| {},
    );
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let configure = |client: &mut Jellyfin, show_adult: bool| {
        request(
            client,
            json!({"action":"visibility","libraries":true,"show_adult":show_adult,"private_libraries":[]}),
        )
    };
    assert!(configure(&mut client, true)["error"].is_null());
    let page = children(&mut client, 2, 2, 0);
    for entry in page["entries"].as_array().unwrap().iter().rev() {
        let id = &entry["video"]["id"];
        request(
            &mut client,
            json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
        );
    }
    assert_eq!(
        configure(&mut client, true)["error"],
        Failure::AccountClosed.message()
    );

    let opened = configure(&mut client, true);
    assert!(opened["error"].is_null(), "{opened}");
    assert_eq!(opened["queued"].as_array().unwrap().len(), 1);
    assert_eq!(opened["queued"][0]["id"], a["Id"]);
    assert_eq!(client.held_queue.as_ref().unwrap().entries().len(), 2);

    // Browsing during Retry-After succeeds and does NOT query held rows.
    let browsed = children(&mut client, 2, 2, 0);
    assert!(browsed["error"].is_null(), "{browsed}");
    assert_eq!(client.held_queue.as_ref().unwrap().entries().len(), 2);

    // Same-policy Visibility keeps [A] live and does NOT query held rows during Retry-After.
    let same = configure(&mut client, true);
    assert!(same["error"].is_null(), "{same}");
    assert_eq!(same["queued"][0]["id"], a["Id"]);
    assert_eq!(client.held_queue.as_ref().unwrap().entries().len(), 2);

    // Policy change resets Retry-After and rechecks all rows in original order.
    let changed = configure(&mut client, false);
    assert!(changed["error"].is_null(), "{changed}");
    assert!(client.held_queue.is_none());
    let ids: Vec<_> = changed["queued"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| &row["id"])
        .collect();
    assert_eq!(ids, [&a["Id"], &b["Id"], &c["Id"]]);
    assert_eq!(calls.join().unwrap().len(), 13);
}

#[test]
fn recheck_stops_at_overall_time_bound_and_keeps_unchecked_rows_in_order() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let root = root(2, "Screen", "movies");
    let a = child(2, 3, "A", "Movie");
    let b = child(2, 4, "B", "Movie");
    let c = child(2, 5, "C", "Movie");
    let a_path = format!("/Items/{}", Uuid::from_u128(3).simple());
    let replies: Vec<(u16, Vec<u8>)> = vec![
        body(LOGIN),
        page(vec![root.clone()]),
        page(vec![a.clone(), b.clone(), c.clone()]),
        (403, OUT_OF_HOURS.to_vec()),
        // Round 1: views succeeds, A stalls past the 60ms turn; B and C are not queried.
        page(vec![root]),
        body(&a.to_string()),
        // Next request retries [A, B, C] and serves the children page.
        body(&a.to_string()),
        body(&b.to_string()),
        body(&c.to_string()),
        page(vec![a.clone(), b.clone(), c.clone()]),
    ];
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}/jf/", listener.local_addr().unwrap());
    let calls = std::thread::spawn(move || {
        let mut lines = Vec::new();
        let mut delayed = false;
        for (status, payload) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let line = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .unwrap_or("")
                .to_owned();
            if line.contains(&a_path) && !delayed {
                delayed = true;
                std::thread::sleep(Duration::from_millis(120));
            }
            lines.push(line);
            let head = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&payload);
        }
        lines
    });

    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let configure = |client: &mut Jellyfin| {
        request(
            client,
            json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[]}),
        )
    };
    assert!(configure(&mut client)["error"].is_null());
    let page = children(&mut client, 2, 2, 0);
    for entry in page["entries"].as_array().unwrap().iter().rev() {
        let id = &entry["video"]["id"];
        request(
            &mut client,
            json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
        );
    }
    assert_eq!(
        configure(&mut client)["error"],
        Failure::AccountClosed.message()
    );

    // Library opens even when recheck hits the overall time bound; all unchecked rows stay held.
    let opened =
        super::super::server::in_turn(Duration::from_millis(60), || configure(&mut client));
    assert!(opened["error"].is_null(), "{opened}");
    assert!(client.queue.entries().is_empty());
    let held_ids: Vec<_> = client
        .held_queue
        .as_ref()
        .unwrap()
        .entries()
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(
        held_ids,
        [&a["Id"], &b["Id"], &c["Id"]].map(|id| id.as_str().unwrap())
    );

    let next_page = children(&mut client, 2, 2, 0);
    assert!(next_page["error"].is_null(), "{next_page}");
    assert!(client.held_queue.is_none());
    let ids: Vec<_> = client
        .queue
        .entries()
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [&a["Id"], &b["Id"], &c["Id"]].map(|id| id.as_str().unwrap())
    );
    assert_eq!(calls.join().unwrap().len(), 10);
}

#[test]
fn single_item_401_or_403_in_recheck_does_not_sign_out_the_account() {
    for status in [401, 403] {
        let root = root(2, "Screen", "movies");
        let a = child(2, 3, "A", "Movie");
        let b = child(2, 4, "B", "Movie");
        let c = child(2, 5, "C", "Movie");
        let user = json!({"Id": Uuid::from_u128(33), "Name": "Ada"}).to_string();
        let (address, calls) = serve(vec![
            body(LOGIN),
            page(vec![root.clone()]),
            page(vec![a.clone(), b.clone(), c.clone()]),
            (403, OUT_OF_HOURS.to_vec()),
            page(vec![root.clone()]),
            body(&a.to_string()),
            (status, Vec::new()),
            body(&user),
            body(&c.to_string()),
            page(vec![root]),
        ]);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        let configure = |client: &mut Jellyfin| {
            request(
                client,
                json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[]}),
            )
        };
        assert!(configure(&mut client)["error"].is_null());
        let page = children(&mut client, 2, 2, 0);
        for entry in page["entries"].as_array().unwrap().iter().rev() {
            let id = &entry["video"]["id"];
            request(
                &mut client,
                json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
            );
        }
        assert_eq!(
            configure(&mut client)["error"],
            Failure::AccountClosed.message()
        );

        let recovered = configure(&mut client);
        assert!(recovered["error"].is_null(), "{recovered}");
        assert_ne!(recovered["expired"], true, "{recovered}");
        assert!(client.held_queue.is_none());
        let ids: Vec<_> = recovered["queued"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| &row["id"])
            .collect();
        assert_eq!(ids, [&a["Id"], &c["Id"]]);

        // Account stays signed in for subsequent actions.
        let follow_up = configure(&mut client);
        assert!(follow_up["error"].is_null(), "{follow_up}");
        assert_ne!(follow_up["expired"], true, "{follow_up}");
        assert_eq!(calls.join().unwrap().len(), 10);
    }
}

#[test]
fn expired_or_account_closed_during_recheck_still_closes_the_library() {
    for (account_status, expected, expect_expired) in [
        (403, Failure::AccountClosed.message(), false),
        (401, Failure::Expired.message(), true),
    ] {
        let root = root(2, "Screen", "movies");
        let a = child(2, 3, "A", "Movie");
        let b = child(2, 4, "B", "Movie");
        let (address, calls) = serve(vec![
            body(LOGIN),
            page(vec![root.clone()]),
            page(vec![a.clone(), b.clone()]),
            (403, OUT_OF_HOURS.to_vec()),
            page(vec![root]),
            body(&a.to_string()),
            (401, Vec::new()),
            (account_status, Vec::new()),
        ]);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        let configure = |client: &mut Jellyfin| {
            request(
                client,
                json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[]}),
            )
        };
        assert!(configure(&mut client)["error"].is_null());
        let page = children(&mut client, 2, 2, 0);
        for entry in page["entries"].as_array().unwrap().iter().rev() {
            let id = &entry["video"]["id"];
            request(
                &mut client,
                json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
            );
        }
        assert_eq!(
            configure(&mut client)["error"],
            Failure::AccountClosed.message()
        );

        let failed = configure(&mut client);
        assert_eq!(failed["error"], expected, "{failed}");
        assert_eq!(failed["expired"] == true, expect_expired, "{failed}");
        // Library is closed: subsequent browse fails with the same closure/expiry.
        let blocked = children(&mut client, 2, 2, 0);
        assert_eq!(blocked["error"], expected, "{blocked}");
        assert_eq!(calls.join().unwrap().len(), 8);
    }
}

#[test]
fn virtual_album_cannot_launder_a_denied_item_through_a_physical_page() {
    let visible = root(1, "Cinema", "movies");
    let hidden = root(99, "Other", "movies");
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            visible.clone(),
            hidden.clone(),
            node(3, "All", "UserView"),
        ]),
        page(vec![child(3, 4, "Collection", "MusicAlbum")]),
        body(&json!([visible]).to_string()),
        page(vec![child(4, 7, "Unlisted", "Movie")]),
        body(&json!([hidden]).to_string()),
        page(vec![
            child(1, 7, "Same title", "Movie"),
            child(1, 8, "Other film", "Movie"),
        ]),
        page(vec![child(1, 7, "Same title", "Movie")]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    assert_eq!(
        children(&mut client, 3, 3, 0)["entries"][0]["kind"],
        "MusicAlbum"
    );
    assert_eq!(children(&mut client, 3, 4, 0)["entries"], json!([]));
    let direct = children(&mut client, 1, 1, 0);
    assert_eq!(direct["entries"].as_array().unwrap().len(), 1);
    assert_eq!(direct["entries"][0]["title"], "Other film");
    let lookup = request(&mut client, json!({"action":"lookup","query":"title"}));
    assert_eq!(lookup["items"], json!([]));
    assert!(client.catalogue.title(&format!("{:032x}", 7)).is_err());
    let log = calls.join().unwrap();
    assert_eq!(
        log.iter().filter(|r| r.line.contains("/Ancestors")).count(),
        2
    );
    assert!(log[7].line.contains("searchTerm=title"));
}

#[test]
fn a_video_deep_inside_an_open_folder_is_found_from_there() {
    let library = root(1, "Published", "homevideos");
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![library.clone()]),
        page(vec![child(1, 2, "Channel", "Folder")]),
        page(vec![child(3, 4, "Symphony - Take 04", "Video")]),
        body(&json!([library]).to_string()),
        refusal(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let find = |client: &mut Jellyfin, parent: u128| {
        request(
            client,
            json!({"action":"find","root":format!("{:032x}", 1),
            "parent":format!("{parent:032x}"),"query":" take "}),
        )
    };
    // The server is not even asked about a folder that nothing has listed.
    assert!(find(&mut client, 2)["error"].is_string());
    children(&mut client, 1, 1, 0);
    let found = find(&mut client, 2);
    assert_eq!(found["items"][0]["title"], "Symphony - Take 04");
    assert!(client.catalogue.title(&format!("{:032x}", 4)).is_ok());
    // What was found goes with its library when the server closes that.
    assert_eq!(children(&mut client, 1, 1, 0)["accessDenied"], true);
    assert!(client.catalogue.title(&format!("{:032x}", 4)).is_err());
    let log = calls.join().unwrap();
    let search = &log[3].line;
    assert!(search.contains(&format!("parentId={:032x}", 2)));
    assert!(search.contains("recursive=true"));
    assert!(search.contains("searchTerm=take"));
}

#[test]
fn a_server_that_ignores_the_text_inside_a_collection_is_not_asked() {
    let films = || page(vec![node(4, "River", "Movie"), node(5, "Sea", "Movie")]);
    for kind in ["BoxSet", "Playlist"] {
        let (address, calls) = serve(vec![
            body(LOGIN),
            page(vec![root(1, "Gathered", "boxsets")]),
            page(vec![child(1, 2, "Water", kind)]),
            films(),
        ]);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        request(
            &mut client,
            json!({"action":"visibility","libraries":true,"show_adult":true,
            "private_libraries":[]}),
        );
        children(&mut client, 1, 1, 0);
        let find = json!({"action":"find","root":format!("{:032x}", 1),
            "parent":format!("{:032x}", 2),"query":"river"});
        assert_eq!(request(&mut client, find)["items"], json!([]), "{kind}");
        let inside = children(&mut client, 1, 2, 0);
        assert_eq!(inside["entries"].as_array().unwrap().len(), 2, "{kind}");
        let log = calls.join().unwrap();
        assert!(!log.iter().any(|call| call.line.contains("searchTerm")));
    }
}

#[test]
fn a_season_is_not_searched_whichever_way_its_show_was_found() {
    let policy = json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[]});
    let find = |parent: u128| {
        json!({"action":"find","root":format!("{:032x}", 1),
        "parent":format!("{parent:032x}"),"query":"river"})
    };
    for by_phone in [false, true] {
        let (address, calls) = serve(vec![
            body(LOGIN),
            page(vec![root(1, "Shows", "tvshows")]),
            page(vec![child(1, 2, "Water", "Series")]),
            // The show itself is searched.
            page(vec![child(3, 5, "River", "Episode")]),
            page(vec![child(2, 3, "Season 1", "Season")]),
            page(vec![
                child(3, 5, "River", "Episode"),
                child(3, 6, "Sea", "Episode"),
            ]),
        ]);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        request(&mut client, policy.clone());
        if by_phone {
            assert!(client.remote_search_shows("water").is_ok());
        } else {
            children(&mut client, 1, 1, 0);
        }
        assert_eq!(request(&mut client, find(2))["items"][0]["title"], "River");
        children(&mut client, 1, 2, 0);
        assert_eq!(request(&mut client, find(3))["items"], json!([]));
        let season = children(&mut client, 1, 3, 0);
        assert_eq!(season["entries"].as_array().unwrap().len(), 2);
        let log = calls.join().unwrap();
        let in_season = format!("parentId={:032x}", 3);
        let searches = log
            .iter()
            .filter(|call| call.line.contains("searchTerm=river"));
        assert_eq!(searches.count(), 1);
        assert!(
            !log.iter()
                .any(|call| call.line.contains(&in_season) && call.line.contains("searchTerm"))
        );
    }
}

#[test]
fn a_view_that_the_server_lists_from_memory_is_not_searched() {
    let view = |n: u128, collection: &str| {
        let mut view = node(n, collection, "UserView");
        view["CollectionType"] = collection.into();
        view
    };
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            view(1, "folders"),
            view(2, "livetv"),
            view(3, "movies"),
        ]),
        page(vec![node(5, "River", "Movie")]),
        page(vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[]}),
    );
    let found = [1, 2, 3].map(|n: u128| {
        let id = format!("{n:032x}");
        let find = json!({"action":"find","root":id,"parent":id,"query":"river"});
        request(&mut client, find)["items"].as_array().map(Vec::len)
    });
    assert_eq!(found, [Some(0), Some(0), Some(1)]);
    children(&mut client, 1, 1, 0);
    assert_eq!(calls.join().unwrap().len(), 4);
}

#[test]
fn a_search_finds_nothing_in_a_folder_that_browsing_hides() {
    let library = root(1, "Published", "homevideos");
    let folders = || {
        page(vec![
            child(1, 2, "Open", "Folder"),
            child(1, 3, "XXX", "Folder"),
        ])
    };
    let videos = || {
        page(vec![
            child(2, 4, "Take one", "Video"),
            child(3, 5, "Take two", "Video"),
            child(9, 6, "Take three", "Video"),
        ])
    };
    let above =
        |n: u128, name: &str| body(&json!([child(1, n, name, "Folder"), library]).to_string());
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![library.clone()]),
        folders(),
        videos(),
        above(2, "Open"),
        above(3, "XXX"),
        (404, Vec::new()),
        videos(),
        (404, Vec::new()), // only what is not known yet is asked for again
        page(vec![library.clone()]),
        folders(),
        videos(),
        videos(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let id = |n: u128| format!("{n:032x}");
    let mut found = |show_adult: bool| {
        request(
            &mut client,
            json!({"action":"visibility","libraries":true,"show_adult":show_adult,
            "private_libraries":[]}),
        );
        let listed = children(&mut client, 1, 1, 0)["entries"]
            .as_array()
            .unwrap()
            .len();
        let find = json!({"action":"find","root":id(1),"parent":id(1),"query":"take"});
        let search = json!({"action":"search","browse":true,"query":"take"});
        let titles = [find, search].map(|asked| {
            let reply = request(&mut client, asked);
            let items = reply["items"].as_array().unwrap().iter();
            items.map(|item| item["title"].clone()).collect::<Vec<_>>()
        });
        if !show_adult {
            assert!(client.catalogue.title(&id(4)).is_ok());
            for hidden in [5, 6] {
                let play = json!({"action":"play","id":id(hidden)});
                assert!(request(&mut client, play)["error"].is_string());
            }
        }
        (listed, titles)
    };
    assert_eq!(
        found(false),
        (1, [vec![json!("Take one")], vec![json!("Take one")]])
    );
    let (listed, titles) = found(true);
    assert_eq!((listed, titles.map(|all| all.len())), (2, [3, 3]));
    let log = calls.join().unwrap();
    assert_eq!(log.len(), 13);
    assert!(!log.iter().any(|call| call.line.contains("/PlaybackInfo")));
}

#[test]
fn missing_parent_needs_proof_and_a_foreign_parent_never_issues_a_grant() {
    let visible = root(1, "Home", "unknown");
    let other = root(2, "New", "trailers");
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![visible.clone(), other]),
        page(vec![
            node(4, "With evidence", "Video"),
            node(5, "Unknown folder", "Folder"),
            child(2, 6, "Different root", "Folder"),
            child(1, 7, " Adult ", "Folder"),
            child(1, 8, "xXx", "MusicAlbum"),
            child(1, 9, "Young Adult", "MusicAlbum"),
        ]),
        body(&json!([visible]).to_string()),
        body("[]"),
        page(vec![child(2, 10, "Preview", "Video")]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let home = children(&mut client, 1, 1, 0);
    let titles = home["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["title"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(titles, ["With evidence", "Young Adult"]);
    for id in [5, 6, 7, 8] {
        assert!(children(&mut client, 1, id, 0)["error"].is_string());
    }
    assert_eq!(
        children(&mut client, 2, 2, 0)["entries"][0]["title"],
        "Preview"
    );
    let log = calls.join().unwrap();
    assert!(
        log[3]
            .line
            .contains(&format!("/Items/{:032x}/Ancestors", 4))
    );
    assert!(
        log[4]
            .line
            .contains(&format!("/Items/{:032x}/Ancestors", 5))
    );
    assert!(log[5].line.contains(&format!("parentId={:032x}", 2)));
}

#[test]
fn virtual_album_in_a_physical_folder_checks_the_album_and_its_tracks() {
    let visible = root(1, "Audio", "music");
    let mut album = child(1, 3, "Songs", "MusicAlbum");
    album["LocationType"] = "Virtual".into();
    album["AlbumArtists"] = json!([{"Name":"Example"}]);
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![visible.clone()]),
        page(vec![album]),
        body(&json!([visible]).to_string()),
        page(vec![child(3, 7, "Hidden track", "Audio")]),
        body(&json!([root(99, "Other", "music")]).to_string()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let first = children(&mut client, 1, 1, 0);
    assert_eq!(first["entries"][0]["artists"], json!(["Example"]));
    assert_eq!(children(&mut client, 1, 3, 0)["entries"], json!([]));
    assert_eq!(calls.join().unwrap().len(), 6);
}

#[test]
fn physical_storage_parents_are_distinct_from_the_user_facing_collection() {
    let a = root(1, "Records", "music");
    let b = root(2, "Live", "music");
    let album = child(40, 5, "Night Shift", "MusicAlbum");
    let other = child(41, 6, "Other library", "MusicAlbum");
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![a.clone(), b.clone()]),
        page(vec![album.clone(), other.clone()]),
        body(&json!([a.clone()]).to_string()),
        body(&json!([b.clone()]).to_string()),
        page(vec![child(5, 7, "Track", "Audio")]),
        page(vec![other.clone()]),
        page(vec![a, b]),
        page(vec![album, child(2, 8, "Foreign", "Folder")]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let first = children(&mut client, 1, 1, 0);
    assert_eq!(first["entries"][0]["title"], "Night Shift");
    assert_eq!(first["entries"].as_array().unwrap().len(), 1);
    assert!(children(&mut client, 1, 6, 0)["error"].is_string());
    assert_eq!(
        children(&mut client, 1, 5, 0)["entries"][0]["title"],
        "Track"
    );
    assert_eq!(
        children(&mut client, 2, 2, 0)["entries"][0]["title"],
        "Other library"
    );
    request(
        &mut client,
        json!({"action":"visibility","show_adult":false,"private_libraries":[],"libraries":true}),
    );
    let public = children(&mut client, 1, 1, 0);
    assert_eq!(public["entries"].as_array().unwrap().len(), 1);
    assert_eq!(public["entries"][0]["title"], "Night Shift");
    let log = calls.join().unwrap();
    assert!(log[5].line.contains(&format!("parentId={:032x}", 5)));
    assert_eq!(
        log.iter().filter(|r| r.line.contains("/Ancestors")).count(),
        2
    );
}

#[test]
fn browsing_folders_cannot_revoke_a_separately_issued_library_root() {
    let movies = root(2, "Cinema", "movies");
    let hidden = root(99, "Hidden", "movies");
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            node(1, "Folders", "UserView"),
            movies.clone(),
            hidden.clone(),
        ]),
        page(vec![movies, hidden]),
        page(vec![
            child(2, 10, "Public", "Movie"),
            child(99, 11, "Private", "Movie"),
        ]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let policy = configure(&mut client, false);
    assert_eq!(policy["libraries"].as_array().unwrap().len(), 2);
    assert_eq!(children(&mut client, 1, 1, 0)["entries"], json!([]));
    // The aggregate does not issue a route through itself to either root.
    assert!(children(&mut client, 1, 2, 0)["error"].is_string());
    assert!(children(&mut client, 99, 99, 0)["error"].is_string());
    let result = children(&mut client, 2, 2, 0);
    assert_eq!(result["entries"][0]["title"], "Public", "{result}");
    assert_eq!(result["entries"].as_array().unwrap().len(), 1);
    let log = calls.join().unwrap();
    assert!(log[3].line.contains(&format!("parentId={:032x}", 2)));
}

#[test]
fn folder_pages_assign_same_movie_key_for_partial_provider_copies_and_split_remakes() {
    let movies = root(2, "Cinema", "movies");
    let mut copy_a = child(2, 10, "Dune", "Movie");
    copy_a["ProductionYear"] = json!(2021);
    copy_a["ProviderIds"] = json!({"Imdb": "tt1160419", "Tmdb": "438631"});
    let mut copy_b = child(2, 11, "Dune", "Movie");
    copy_b["ProductionYear"] = json!(2021);
    copy_b["ProviderIds"] = json!({"tmdb": "00438631"});
    let mut remake = child(2, 12, "Dune", "Movie");
    remake["ProductionYear"] = json!(1984);
    remake["ProviderIds"] = json!({"Imdb": "tt0087182", "Tmdb": "841"});
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![movies]),
        body(&json!({"Items": [copy_a], "StartIndex": 0, "TotalRecordCount": 3}).to_string()),
        body(
            &json!({"Items": [copy_b, remake], "StartIndex": 1, "TotalRecordCount": 3}).to_string(),
        ),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let first = children(&mut client, 2, 2, 0);
    let second = children(&mut client, 2, 2, 1);
    let key_a = first["entries"][0]["video"]["movieKey"].as_str().unwrap();
    let key_b = second["entries"][0]["video"]["movieKey"].as_str().unwrap();
    let key_remake = second["entries"][1]["video"]["movieKey"].as_str().unwrap();
    assert_eq!(key_a, key_b);
    assert_ne!(key_a, key_remake);
    calls.join().unwrap();
}

#[test]
fn tv_plays_granted_camera_video_with_hls_and_stops_only_that_session() {
    let item = format!("{:032x}", 2);
    let (origin, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Clips", "homevideos")]),
        page(vec![child(1, 2, "Clip", "Video")]),
        body(
            &json!({"MediaSources":[
                {"Protocol":"File","SupportsTranscoding":true,"Id":"x&api_key=bad"},
                {"Protocol":"File","SupportsTranscoding":true,"Id":"source",
                 "Container":"mov","MediaStreams":[{"Type":"Video","Codec":"prores"}],
                 "TranscodingUrl":"https://other.example.com/private-token"}
            ]})
            .to_string(),
        ),
        body("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000\nmain.m3u8?api_key=private-token\n"),
        body("#EXTM3U\n#EXTINF:4,\nhls1/main/0.ts?api_key=private-token\n#EXT-X-ENDLIST\n"),
        body("media"),
        (204, vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &origin);
    configure(&mut client, false);
    let play = json!({"action":"tvplay","id":item});
    assert!(request(&mut client, play.clone())["error"].is_string());
    let folder = children(&mut client, 1, 1, 0);
    assert_eq!(folder["entries"][0]["video"]["id"], item);
    let result = request(&mut client, play);
    let url = result["stream"].as_str().expect("missing TV stream");
    let base = format!(
        "http://{}",
        url.parse::<ureq::http::Uri>().unwrap().authority().unwrap()
    );
    let get = |uri: &str| {
        let mut response = ureq::Agent::config_builder()
            .proxy(None)
            .build()
            .new_agent()
            .get(uri)
            .call()
            .unwrap();
        response.body_mut().read_to_string().unwrap()
    };
    let master = get(url);
    let main = get(&format!("{base}{}", master.lines().last().unwrap()));
    for value in [url, &master, &main] {
        assert!(!value.contains("private-token") && !value.contains(&item));
    }
    let segment = main.lines().find(|line| line.ends_with(".ts")).unwrap();
    assert_eq!(get(&format!("{base}{segment}")), "media");
    assert_eq!(request(&mut client, json!({"action":"tvstop"})), json!({}));
    let requests = calls.join().unwrap();
    let start = &requests[4].line;
    assert!(start.starts_with(&format!(
        "GET /jf/Videos/{item}/master.m3u8?MediaSourceId=source&"
    )));
    assert!(start.contains("VideoCodec=h264&AudioCodec=aac"));
    let session = start
        .split("PlaySessionId=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    assert!(Uuid::parse_str(session).is_ok());
    assert!(
        requests[7]
            .line
            .starts_with("DELETE /jf/Videos/ActiveEncodings?deviceId=")
    );
    assert!(
        requests[7]
            .line
            .contains(&format!("&playSessionId={session} "))
    );
    for req in &requests[3..] {
        assert!(req.auth.contains("private-token"));
        assert!(!req.line.contains("api_key") && !req.line.contains("/Sessions/Playing"));
    }
}

#[test]
fn a_tv_gets_a_copy_of_what_it_names_and_an_apple_tv_names_nothing() {
    let item = format!("{:032x}", 2);
    let film = json!({"MediaSources":[{"Protocol":"File","SupportsTranscoding":true,"Id":"source",
        "MediaStreams":[{"Type":"Video","Index":0,"Codec":"h264","Profile":"High","Level":40,
            "Width":1920,"Height":1080,"VideoRangeType":"SDR"}]}]})
    .to_string();
    let decoder = json!({"h264":{"level":42,"width":1920,"height":1088,"bitrate":60_000_000,
        "pixels":125_337_600.0},"hevc":null,"aac":8,"ac3":0,"eac3":0,"hdr10":false,"hlg":false});
    for (extra, copied) in [
        (json!({}), true),
        (json!({"tv":decoder}), true),
        (json!({"tv":decoder,"safe":true}), false),
        (json!({"tv":{}}), false),
    ] {
        let (origin, calls) = serve(vec![
            body(LOGIN),
            page(vec![root(1, "Clips", "homevideos")]),
            page(vec![child(1, 2, "Clip", "Video")]),
            body(&film),
            (204, vec![]),
        ]);
        let mut client = Jellyfin::default();
        login(&mut client, &origin);
        configure(&mut client, false);
        children(&mut client, 1, 1, 0);
        let mut play = json!({"action":"tvplay","id":item,"start":12.5});
        for (key, value) in extra.as_object().unwrap() {
            play[key] = value.clone();
        }
        assert_eq!(request(&mut client, play)["copied"], copied, "{extra}");
        request(&mut client, json!({"action":"tvstop"}));
        calls.join().unwrap();
    }
}

/// A page that lists every album, and a viewer who opens the same library.
#[test]
fn two_readers_of_a_library_keep_their_own_places() {
    let albums = |numbers: std::ops::Range<u128>, total: usize| {
        let first = numbers.start - 10;
        let rows: Vec<_> = numbers
            .map(|n| {
                let mut album = child(1, n, &format!("Album {n}"), "MusicAlbum");
                album["ImageTags"] = json!({"Primary":"cover"});
                album
            })
            .collect();
        let reply = json!({"Items":rows,"TotalRecordCount":total,"StartIndex":first});
        body(&reply.to_string())
    };
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Records", "music")]),
        albums(10..12, 6),
        albums(10..12, 6),
        albums(12..14, 6),
        albums(12..14, 6),
        albums(14..16, 6),
        albums(14..16, 6),
        albums(10..12, 6),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let read = |client: &mut Jellyfin, reader: &str, offset: u32| {
        request(
            client,
            json!({"action":"children","music":true,"root":format!("{:032x}", 1),
            "parent":format!("{:032x}", 1),"offset":offset,"reader":reader}),
        )
    };
    for (offset, next) in [(0, json!(2)), (2, json!(4)), (4, Value::Null)] {
        for reader in ["albums", "viewer"] {
            let page = read(&mut client, reader, offset);
            assert_eq!(page["nextOffset"], next, "{reader} {offset}: {page}");
        }
    }
    // One begins anew, and the covers that the other has listed stay.
    assert_eq!(read(&mut client, "viewer", 0)["nextOffset"], 2);
    assert!(client.catalogue.allows_artwork(&format!("{:032x}", 15)));
    // That place is only for music.
    let stray = json!({"action":"children","root":format!("{:032x}", 1),
        "parent":format!("{:032x}", 1),"reader":"albums"});
    let refused = Failure::InvalidRequest.message();
    assert_eq!(request(&mut client, stray)["error"], refused);
    assert_eq!(calls.join().unwrap().len(), 9);
}

#[test]
fn a_folder_that_two_others_list_stays_open_until_both_are_refused() {
    let show = || child(2, 10, "A Show", "Series");
    let season = || page(vec![child(10, 11, "Season 1", "Season")]);
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(2, "Screen", "tvshows")]),
        page(vec![
            child(2, 5, "Favourites", "BoxSet"),
            child(2, 6, "Classics", "BoxSet"),
        ]),
        page(vec![show()]),
        page(vec![show()]),
        refusal(),
        season(),
        refusal(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[]}),
    );
    children(&mut client, 2, 2, 0);
    for set in [5, 6] {
        let page = children(&mut client, 2, set, 0);
        assert_eq!(page["entries"][0]["title"], "A Show", "{page}");
    }
    assert_eq!(children(&mut client, 2, 5, 0)["accessDenied"], true);
    let page = children(&mut client, 2, 10, 0);
    assert_eq!(page["entries"][0]["title"], "Season 1", "{page}");
    assert_eq!(children(&mut client, 2, 6, 0)["accessDenied"], true);
    for closed in [10, 11] {
        assert!(children(&mut client, 2, closed, 0)["error"].is_string());
    }
    assert_eq!(calls.join().unwrap().len(), 8);
}

/// The page of the queued title has made room for another one by the time a folder is refused.
#[test]
fn a_queued_title_ends_only_with_the_folder_it_came_from() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(2, "Screen", "movies"),
            root(3, "Trips", "movies"),
        ]),
        page(vec![child(3, 7, "Feature", "Movie")]),
        page(vec![child(3, 8, "Holiday", "Movie")]),
        refusal(),
        refusal(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let page = children(&mut client, 3, 3, 0);
    let id = page["entries"][0]["video"]["id"].as_str().unwrap();
    request(
        &mut client,
        json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
    );
    children(&mut client, 3, 3, 0);
    assert!(client.catalogue.title(id).is_err());
    let other = children(&mut client, 2, 2, 0);
    assert_eq!(other["accessDenied"], true);
    assert_eq!(other["queued"][0]["id"], id);
    let own = children(&mut client, 3, 3, 0);
    assert_eq!(own["queued"], json!([]));
    assert!(client.queue.next(id).is_err());
    assert_eq!(calls.join().unwrap().len(), 6);
}

#[test]
fn a_refused_folder_is_closed_in_every_library_that_lists_it() {
    let set = || page(vec![child(9, 5, "Favourites", "BoxSet")]);
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(2, "Collections", "boxsets"),
            root(3, "Lists", "playlists"),
        ]),
        set(),
        set(),
        refusal(),
        set(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[]}),
    );
    for library in [2, 3] {
        let page = children(&mut client, library, library, 0);
        assert_eq!(page["entries"][0]["title"], "Favourites", "{page}");
    }
    assert_eq!(children(&mut client, 2, 5, 0)["accessDenied"], true);
    let same = children(&mut client, 3, 5, 0);
    assert!(same["error"].is_string() && same["accessDenied"].is_null());
    assert!(children(&mut client, 3, 3, 0)["error"].is_null());
    assert_eq!(calls.join().unwrap().len(), 6);
}

#[test]
fn songs_of_an_album_have_no_gap_when_two_read_it() {
    let songs = |n: u128| {
        let mut song = child(10, 20 + n, &format!("Song {n}"), "Audio");
        song["AlbumId"] = format!("{:032x}", 10).into();
        body(&json!({"Items":[song],"TotalRecordCount":3,"StartIndex":n}).to_string())
    };
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Records", "music")]),
        page(vec![child(1, 10, "An Album", "MusicAlbum")]),
        songs(0),
        songs(1),
        songs(0),
        songs(1),
        songs(2),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let other = |client: &mut Jellyfin, offset: u32| {
        request(
            client,
            json!({"action":"children","music":true,"root":format!("{:032x}", 1),
            "parent":format!("{:032x}", 10),"offset":offset,"reader":"albums"}),
        )
    };
    music(&mut client, 1, 1, 0);
    assert_eq!(music(&mut client, 1, 10, 0)["nextOffset"], 1);
    assert_eq!(music(&mut client, 1, 10, 1)["nextOffset"], 2);
    // The Music page begins the album anew, which takes the second page away.
    assert_eq!(other(&mut client, 0)["nextOffset"], 1);
    assert!(music(&mut client, 1, 10, 2)["error"].is_string());
    assert_eq!(other(&mut client, 1)["nextOffset"], 2);
    assert!(music(&mut client, 1, 10, 2)["nextOffset"].is_null());
    let (root, album) = (Uuid::from_u128(1), Uuid::from_u128(10));
    let tracks = client.catalogue.music_tracks(root, album);
    assert_eq!(tracks.unwrap().len(), 3);
    assert_eq!(calls.join().unwrap().len(), 8);
}

#[test]
fn a_tv_stream_ends_only_with_the_folder_it_came_from() {
    let (address, _calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(1, "Clips", "homevideos"),
            root(8, "Attic", "movies"),
        ]),
        page(vec![child(1, 2, "Clip", "Video")]),
        body(
            &json!({"MediaSources":[{"Protocol":"File","SupportsTranscoding":true,"Id":"source",
                "Container":"mov","MediaStreams":[{"Type":"Video","Codec":"prores"}]}]})
            .to_string(),
        ),
        body("#EXTM3U\n"),
        refusal(),
        refusal(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    children(&mut client, 1, 1, 0);
    let play = json!({"action":"tvplay","id":format!("{:032x}", 2)});
    let reply = request(&mut client, play);
    let stream = reply["stream"].as_str().expect("missing stream");
    // Let tv-hls-prime consume its master.m3u8 mock reply before issuing folder requests.
    let _ = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .new_agent()
        .get(stream)
        .call();
    assert_eq!(children(&mut client, 8, 8, 0)["accessDenied"], true);
    assert!(client.tv_stream.is_some());
    assert_eq!(children(&mut client, 1, 1, 0)["accessDenied"], true);
    assert!(client.tv_stream.is_none());
}

/// The queued title was found in another folder too, and its own one is refused.
#[test]
fn a_queued_title_that_outlived_its_folder_is_not_lost_to_another_library() {
    let feature = |parent: u128| child(parent, 7, "Feature", "Movie");
    let set = || child(3, 5, "Trips by train", "Folder");
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(2, "Screen", "movies"),
            root(3, "Trips", "movies"),
        ]),
        page(vec![set()]),
        page(vec![feature(5)]),
        page(vec![set(), feature(3)]),
        refusal(),
        page(vec![set()]),
        refusal(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    children(&mut client, 3, 3, 0);
    let page = children(&mut client, 3, 5, 0);
    let id = page["entries"][0]["video"]["id"].as_str().unwrap();
    request(
        &mut client,
        json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
    );
    children(&mut client, 3, 3, 0);
    assert_eq!(children(&mut client, 3, 5, 0)["queued"][0]["id"], id);
    children(&mut client, 3, 3, 0);
    let other = children(&mut client, 2, 2, 0);
    assert_eq!(other["accessDenied"], true);
    assert_eq!(other["queued"][0]["id"], id);
    assert_eq!(calls.join().unwrap().len(), 8);
}

fn everything(client: &mut Jellyfin) {
    request(
        client,
        json!({"action":"visibility","libraries":true,"show_adult":true,"private_libraries":[]}),
    );
}

/// One of two collections has let the show go, and then the other one is refused.
#[test]
fn a_folder_that_its_parent_let_go_closes_with_the_last_one_that_lists_it() {
    let set = |shows: Vec<Value>| page(shows);
    let show = || child(2, 10, "A Show", "Series");
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(2, "Screen", "tvshows")]),
        page(vec![
            child(2, 5, "Favourites", "BoxSet"),
            child(2, 6, "Classics", "BoxSet"),
        ]),
        set(vec![show()]),
        set(vec![show()]),
        page(vec![child(10, 11, "Pilot", "Episode")]),
        set(vec![]),
        refusal(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    everything(&mut client);
    children(&mut client, 2, 2, 0);
    children(&mut client, 2, 5, 0);
    children(&mut client, 2, 6, 0);
    let page = children(&mut client, 2, 10, 0);
    let id = page["entries"][0]["video"]["id"].as_str().unwrap();
    request(
        &mut client,
        json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
    );
    assert_eq!(children(&mut client, 2, 5, 0)["entries"], json!([]));
    assert!(client.catalogue.title(id).is_ok(), "nobody is refused yet");
    let refused = children(&mut client, 2, 6, 0);
    assert_eq!(refused["queued"], json!([]));
    assert!(client.catalogue.title(id).is_err());
    let mut closed: Vec<_> = refused["closed"].as_array().unwrap().iter().collect();
    closed.sort_by_key(|folder| folder["id"].as_str());
    let library = format!("{:032x}", 2);
    let folder = |n: u128| json!({"root":library,"id":format!("{n:032x}")});
    assert_eq!(closed, [&folder(6), &folder(10)]);
    assert!(children(&mut client, 2, 10, 0)["error"].is_string());
    assert_eq!(calls.join().unwrap().len(), 8);
}

#[test]
fn a_series_removed_from_a_collection_keeps_its_queue_until_its_library_is_refused() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(2, "Screen", "tvshows")]),
        page(vec![
            child(2, 5, "Favourites", "BoxSet"),
            child(2, 6, "Classics", "BoxSet"),
        ]),
        page(vec![child(2, 10, "A Show", "Series")]),
        page(vec![child(10, 11, "Pilot", "Episode")]),
        page(vec![]),
        refusal(),
        refusal(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    everything(&mut client);
    children(&mut client, 2, 2, 0);
    children(&mut client, 2, 5, 0);
    let page = children(&mut client, 2, 10, 0);
    let id = page["entries"][0]["video"]["id"].as_str().unwrap();
    request(
        &mut client,
        json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
    );
    assert_eq!(children(&mut client, 2, 5, 0)["entries"], json!([]));
    let sibling = children(&mut client, 2, 6, 0);
    assert_eq!(sibling["queued"][0]["id"], id);
    assert!(client.catalogue.title(id).is_ok());
    let library = children(&mut client, 2, 2, 0);
    assert_eq!(library["queued"], json!([]));
    assert!(client.catalogue.title(id).is_err());
    assert_eq!(calls.join().unwrap().len(), 8);
}

/// A library that is read again from its start says nothing yet of its later pages.
#[test]
fn a_folder_on_a_page_that_was_not_read_again_stays_open() {
    let one = |offset: u32, total: u32, n: u128| {
        let set = child(2, n, &format!("Set {n}"), "BoxSet");
        body(&json!({"Items":[set],"TotalRecordCount":total,"StartIndex":offset}).to_string())
    };
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(2, "Screen", "movies")]),
        one(0, 2, 5),
        one(1, 2, 6),
        one(0, 2, 5),
        refusal(),
        page(vec![]),
        one(0, 1, 7),
        refusal(),
        page(vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    everything(&mut client);
    for offset in [0, 1, 0] {
        assert!(children(&mut client, 2, 2, offset)["error"].is_null());
    }
    assert_eq!(children(&mut client, 2, 5, 0)["accessDenied"], true);
    assert!(children(&mut client, 2, 6, 0)["error"].is_null());
    // Even after a full reread omits it, refusing a sibling cannot revoke its grant.
    children(&mut client, 2, 2, 0);
    assert_eq!(children(&mut client, 2, 7, 0)["accessDenied"], true);
    assert!(children(&mut client, 2, 6, 0)["error"].is_null());
    assert_eq!(calls.join().unwrap().len(), 10);
}

/// The Music page has read a shorter list than the viewer, who still has the other album open.
#[test]
fn an_album_that_only_the_other_reader_listed_stays_open() {
    let album = |n: u128| child(1, n, &format!("Album {n}"), "MusicAlbum");
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Records", "music")]),
        page(vec![album(10), album(11)]),
        page(vec![album(10)]),
        refusal(),
        page(vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    music(&mut client, 1, 1, 0);
    let page_reads = json!({"action":"children","music":true,"root":format!("{:032x}", 1),
        "parent":format!("{:032x}", 1),"reader":"albums"});
    assert!(request(&mut client, page_reads)["error"].is_null());
    assert_eq!(music(&mut client, 1, 10, 0)["accessDenied"], true);
    assert!(music(&mut client, 1, 11, 0)["error"].is_null());
    assert_eq!(calls.join().unwrap().len(), 6);
}

/// The page of a film keeps the row that led to it, which is not an answer of the server.
#[test]
fn a_film_whose_page_was_opened_ends_with_its_folder() {
    // Whether the server lists the film once more, beside another one.
    for listed_again in [false, true] {
        let feature = || child(5, 7, "Feature", "Movie");
        let again = if listed_again {
            vec![feature()]
        } else {
            vec![]
        };
        let (address, calls) = serve(vec![
            body(LOGIN),
            page(vec![
                root(2, "Screen", "movies"),
                root(3, "Trips", "movies"),
            ]),
            page(vec![child(2, 5, "Favourites", "BoxSet")]),
            page(vec![feature()]),
            page(vec![child(9, 8, "Holiday", "Movie")]),
            page(again),
            refusal(),
            refusal(),
        ]);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        everything(&mut client);
        children(&mut client, 2, 2, 0);
        let page = children(&mut client, 2, 5, 0);
        let id = page["entries"][0]["video"]["id"].as_str().unwrap();
        let similar = json!({"action":"similar","id":id});
        let found = request(&mut client, similar);
        let other = found["items"][0]["id"].as_str().unwrap();
        request(&mut client, json!({"action":"similar","id":other}));
        request(
            &mut client,
            json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
        );
        let elsewhere = children(&mut client, 3, 3, 0);
        assert_eq!(elsewhere["accessDenied"], true);
        assert_eq!(elsewhere["queued"][0]["id"], id, "that was another library");
        let own = children(&mut client, 2, 5, 0);
        assert_eq!(own["accessDenied"], true);
        let stays = usize::from(listed_again);
        assert_eq!(own["queued"].as_array().unwrap().len(), stays, "{own}");
        assert_eq!(client.catalogue.title(id).is_ok(), listed_again);
        assert!(client.catalogue.title(other).is_ok(), "the server lists it");
        assert_eq!(calls.join().unwrap().len(), 8);
    }
}

/// The folder has let the film go by the time another library is refused. Its page is still open.
#[test]
fn a_film_whose_page_was_opened_is_not_lost_to_another_library() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(2, "Screen", "movies"),
            root(3, "Trips", "movies"),
        ]),
        page(vec![child(2, 7, "Feature", "Movie")]),
        page(vec![]),
        page(vec![]),
        refusal(),
        refusal(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    everything(&mut client);
    let page = children(&mut client, 2, 2, 0);
    let id = page["entries"][0]["video"]["id"].as_str().unwrap();
    request(&mut client, json!({"action":"similar","id":id}));
    children(&mut client, 2, 2, 0);
    assert_eq!(children(&mut client, 3, 3, 0)["accessDenied"], true);
    assert!(client.catalogue.title(id).is_ok());
    assert_eq!(children(&mut client, 2, 2, 0)["accessDenied"], true);
    assert!(client.catalogue.title(id).is_err());
    assert_eq!(calls.join().unwrap().len(), 7);
}

/// A server closes one library with the status that also ends a sign-in, and an account outside its
/// hours gets 403 for everything. The account itself tells them apart.
#[test]
fn a_refusal_is_of_the_library_only_when_the_account_is_let_in() {
    enum Then {
        Denied,
        Expired,
        Open,
        Kept(Failure),
    }
    const USER: u128 = 21;
    let login_reply = json!({"User":{"Name":"Ada","Id":Uuid::from_u128(USER)},
        "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"});
    let film = || page(vec![child(3, 7, "Feature", "Movie")]);
    let passing = || (403, vec![]);
    for (answers, then) in [
        (vec![refusal()], Then::Denied),
        // One that is over at the next question was not about the library.
        (vec![passing(), passing()], Then::Denied),
        (vec![passing(), refusal()], Then::Denied),
        (vec![passing(), film()], Then::Open),
        (vec![(401, vec![])], Then::Expired),
        (
            vec![(403, OUT_OF_HOURS.to_vec())],
            Then::Kept(Failure::AccountClosed),
        ),
        (
            vec![(401, THEN_AWAY.to_vec())],
            Then::Kept(Failure::Unavailable),
        ),
        (
            vec![(403, THEN_AWAY.to_vec())],
            Then::Kept(Failure::Unavailable),
        ),
        (
            vec![(401, THEN_ANOTHER.to_vec())],
            Then::Kept(Failure::InvalidReply),
        ),
    ] {
        let expired = matches!(then, Then::Expired);
        let mut replies = vec![
            body(&login_reply.to_string()),
            page(vec![
                root(2, "Screen", "movies"),
                root(3, "Trips", "movies"),
            ]),
            film(),
        ];
        // The second one is asked again by itself, and that needs no question about the account.
        replies.extend(answers);
        if !expired {
            replies.push(film());
        }
        let (address, calls) = serve(replies);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        configure(&mut client, false);
        let listed = children(&mut client, 3, 3, 0);
        let id = listed["entries"][0]["video"]["id"].as_str().unwrap();
        request(
            &mut client,
            json!({"action":"enqueue","id":id,"version":"first","selection":{"revision":"pin"}}),
        );
        let reply = children(&mut client, 3, 3, 0);
        let message = match &then {
            Then::Denied => Some(Failure::Denied.message()),
            Then::Expired => Some(Failure::Expired.message()),
            Then::Open => None,
            Then::Kept(why) => Some(why.message()),
        };
        assert_eq!(reply["error"].as_str(), message, "{reply}");
        let denied = matches!(then, Then::Denied);
        assert_eq!(reply["accessDenied"] == true, denied, "{reply}");
        assert_eq!(reply["expired"] == true, expired, "{reply}");
        let kept = !denied && !expired;
        assert_eq!(client.queue.next(id).is_ok(), kept, "{reply}");
        assert_eq!(client.catalogue.title(id).is_ok(), kept, "{reply}");
        if !expired {
            assert!(
                children(&mut client, 3, 3, 0)["error"].is_null(),
                "it is asked again"
            );
        }
        calls.join().unwrap();
    }
}

/// The first library of shows has answered, and the second one hangs, as during a scan.
#[test]
fn a_library_that_hangs_leaves_what_was_found_in_the_one_before() {
    // The first one has as little time as the second. On a busy host it may need more, so it is
    // tried with more until it was in time. What was found and then dropped never comes.
    let found = [1, 2, 4, 8, 16].into_iter().any(|patience| {
        let found = shows_beside_a_library_that_hangs(std::time::Duration::from_secs(patience));
        assert!(found <= 1);
        found == 1
    });
    assert!(found);
}

fn shows_beside_a_library_that_hangs(patience: std::time::Duration) -> usize {
    let login_reply = json!({"User":{"Name":"Ada","Id":Uuid::from_u128(21)},
        "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"});
    let shows = || page(vec![child(2, 7, "Space", "Series")]);
    let with_kind = |(status, body): (u16, Vec<u8>)| (status, body, "");
    let (release, released) = std::sync::mpsc::channel::<()>();
    let hangs = format!("parentId={:032x}", 3);
    let replies = vec![
        body(&login_reply.to_string()),
        page(vec![
            root(2, "Series", "tvshows"),
            root(3, "More", "tvshows"),
        ]),
        shows(),
        shows(), // too late
    ];
    let (address, calls) = serve_with_hook(
        replies.into_iter().map(with_kind).collect(),
        move |request| {
            if request.line.contains(&hangs) {
                let _ = released.recv();
            }
        },
    );
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    // Without a private library, so that nobody asks where a title is from.
    let policy = json!({"action":"visibility","libraries":true,"show_adult":false,
        "private_libraries":[]});
    assert!(request(&mut client, policy)["error"].is_null());
    let Session::Ready(server) = &mut client.session else {
        panic!("not signed in");
    };
    Arc::get_mut(server).unwrap().patience = patience;
    let found = in_turn(std::time::Duration::from_secs(3600), || {
        let shows = client.remote_search_shows("space").ok().unwrap();
        assert!(turn_is_over(), "nothing else is asked");
        shows
    });
    assert_eq!(found.missing, Some(Failure::Unavailable.message()));
    drop(release);
    if !found.found.is_empty() {
        let _ = calls.join(); // its last answer finds nobody
    }
    found.found.len()
}

#[test]
fn narrow_1667_only_the_requested_library_is_closed() {
    let login_reply = json!({"User":{"Name":"Ada","Id":Uuid::from_u128(1),"Policy":{"EnableAllFolders":false,"EnabledFolders":[Uuid::from_u128(3)]}},"AccessToken":"private-token"});
    let (address, calls) = serve(vec![
        body(&login_reply.to_string()),
        page(vec![
            root(1, "First", "movies"),
            root(2, "Second", "movies"),
            root(3, "Third", "movies"),
        ]),
        refusal(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let reply = children(&mut client, 1, 1, 0);
    let closed = reply["closed"].as_array().unwrap();
    assert_eq!(closed.len(), 1);
    assert!(
        closed
            .iter()
            .any(|folder| folder["root"] == format!("{:032x}", 1))
    );
    calls.join().unwrap();
}

#[test]
fn review_1667_closed_ancestry_is_checked_again_after_reopening() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Films", "movies")]),
        page(vec![node(8, "Film", "Movie")]),
        (404, vec![]),
        page(vec![node(8, "Film", "Movie")]),
        body(&json!([root(1, "Films", "movies")]).to_string()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let browse = json!({"action":"recent","browse":true});
    assert_eq!(request(&mut client, browse.clone())["items"], json!([]));
    assert_eq!(request(&mut client, browse)["items"][0]["title"], "Film");
    calls.join().unwrap();
}

#[test]
fn review_1667_history_does_not_withdraw_a_folder_entry() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Films", "movies")]),
        page(vec![child(1, 2, "Clip", "Movie")]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let page = children(&mut client, 1, 1, 0);
    let id = page["entries"][0]["video"]["id"].as_str().unwrap();
    client.catalogue.withdraw_title(id);
    assert_eq!(client.catalogue.title(id).unwrap(), "Clip");
    calls.join().unwrap();
}

#[test]
fn review_1667_no_tv_source_is_not_a_policy_refusal() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Films", "movies")]),
        page(vec![child(1, 2, "Clip", "Movie")]),
        body(r#"{"MediaSources":[]}"#),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    children(&mut client, 1, 1, 0);
    let reply = request(
        &mut client,
        json!({"action":"tvplay","id":format!("{:032x}",2)}),
    );
    assert_eq!(reply["error"], Failure::NoDirectPlay.message(), "{reply}");
    assert!(reply["policyRefusal"].is_null());
    calls.join().unwrap();
}

#[test]
fn a_folder_says_how_much_of_it_the_viewer_can_open() {
    let folder = |n| {
        let mut row = child(n, 5, "Awards 2026", "Folder");
        row["RecursiveItemCount"] = 17.into();
        row
    };
    let mut labelled = child(5, 9, "Labelled", "Movie");
    labelled["Genres"] = json!(["Adult"]);
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(1, "Films", "movies"),
            root(2, "Clips", "homevideos"),
        ]),
        page(vec![folder(1)]),
        page(vec![folder(2)]),
        page(vec![root(1, "Films", "movies")]),
        page(vec![folder(50)]),
        page(vec![
            // The storage directory of the library is among its own contents.
            child(1, 50, "films", "Folder"),
            folder(50),
            child(5, 6, "Extras", "Folder"),
            child(5, 7, "Opening", "Movie"),
            child(6, 8, "Interview", "Movie"),
            labelled,
            child(50, 10, "Beside the folder", "Movie"),
        ]),
        page(vec![root(1, "Films", "movies")]),
        page(vec![folder(1)]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility", "libraries":true, "show_adult":true, "private_libraries":[]}),
    );
    let films = children(&mut client, 1, 1, 0);
    assert_eq!(films["entries"][0]["itemCount"], 17);
    assert_eq!(films["entries"][0]["videosOnly"], true);
    let clips = children(&mut client, 2, 2, 0);
    assert_eq!(clips["entries"][0]["itemCount"], 17);
    assert_eq!(clips["entries"][0]["videosOnly"], false);
    // Labelled titles are hidden now, and the number is of what the folder will list.
    request(
        &mut client,
        json!({"action":"visibility", "libraries":true, "show_adult":false, "private_libraries":[]}),
    );
    let filtered = children(&mut client, 1, 1, 0);
    assert_eq!(filtered["entries"][0]["itemCount"], 2);
    // A private library needs proof of ancestry for each title: no number.
    configure(&mut client, false);
    let private = children(&mut client, 1, 1, 0);
    assert_eq!(private["entries"][0]["title"], "Awards 2026");
    assert!(private["entries"][0]["itemCount"].is_null());
    let calls = calls.join().unwrap();
    assert!(calls[2].line.contains("RecursiveItemCount"));
}

#[test]
fn gathered_filter_needs_every_page_before_reporting_no_match() {
    for (kind, collection) in [("BoxSet", "boxsets"), ("Playlist", "playlists")] {
        let (address, calls) = serve(vec![
            body(LOGIN),
            page(vec![root(1, "Gathered", collection)]),
            page(vec![child(1, 2, "Water", kind)]),
            body(&json!({"Items":[node(3,"Sea","Movie")],"TotalRecordCount":2}).to_string()),
            body(
                &json!({"Items":[node(4,"River","Movie")],"StartIndex":1,"TotalRecordCount":2})
                    .to_string(),
            ),
        ]);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        everything(&mut client);
        assert_eq!(children(&mut client, 1, 1, 0)["filterLocally"], true);
        let first = children(&mut client, 1, 2, 0);
        assert_eq!(first["filterLocally"], true);
        let next = first["nextOffset"].as_u64().unwrap();
        let last = children(&mut client, 1, 2, next as u32);
        assert_eq!(last["entries"][0]["title"], "River");
        assert!(last["nextOffset"].is_null());
        calls.join().unwrap();
    }
}

#[test]
fn collection_failure_is_local_and_an_album_can_prove_a_set() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(1, "Collections", "boxsets"),
            root(2, "Records", "music"),
        ]),
        page(vec![
            child(1, 3, "Offline", "BoxSet"),
            child(1, 4, "Works", "BoxSet"),
        ]),
        body("{}"),
        page(vec![child(2, 5, "Quartets", "MusicAlbum")]),
        body(&json!([root(2, "Records", "music")]).to_string()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let sets = children(&mut client, 1, 1, 0);
    assert_eq!(sets["entries"].as_array().unwrap().len(), 1);
    assert!(sets["missing"].is_string());
    let calls = calls.join().unwrap();
    let kept = sets["entries"][0]["id"].as_str().unwrap();
    assert!(calls[4].line.contains(&format!("parentId={kept}")));
    assert!(!calls[3].line.contains(kept));
}

#[test]
fn window_playlist_filters_hidden_ancestry() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![
            root(1, "Lists", "playlists"),
            root(2, "Films", "movies"),
        ]),
        page(vec![child(1, 3, "Both", "Playlist")]),
        page(vec![
            child(4, 5, "Secret", "Movie"),
            child(2, 6, "Public", "Movie"),
        ]),
        body(&json!([node(4, "Adult", "Folder"), root(2, "Films", "movies")]).to_string()),
        body(&json!([root(2, "Films", "movies")]).to_string()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[]}),
    );
    children(&mut client, 1, 1, 0);
    let rows = children(&mut client, 1, 3, 0);
    assert_eq!(rows["entries"][0]["title"], "Public", "{rows}");
    assert_eq!(rows["entries"].as_array().unwrap().len(), 1);
    assert!(client.catalogue.title(&format!("{:032x}", 5)).is_err());
    calls.join().unwrap();
}

#[test]
fn a_complete_empty_folder_check_still_checks_member_labels_without_ancestry() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Collections", "boxsets")]),
        page(vec![]),
        page(vec![
            child(1, 2, "Shows", "BoxSet"),
            child(1, 3, "More", "BoxSet"),
        ]),
        page(vec![child(4, 5, "Season", "Season")]),
        page(vec![child(4, 6, "Album", "MusicAlbum")]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[]}),
    );
    let deadline = Instant::now() + SERVER_WAIT;
    while request(&mut client, json!({"action":"folders"}))["folders"] == "loading" {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    let sets = children(&mut client, 1, 1, 0);
    assert_eq!(sets["entries"].as_array().unwrap().len(), 2);
    let calls = calls.join().unwrap();
    assert_eq!(calls.len(), 6);
    assert!(!calls.iter().any(|call| call.line.contains("/Ancestors")));
}

#[test]
fn empty_folder_list_never_exposes_a_set_of_labelled_films() {
    for phone in [false, true] {
        let mut set = child(1, 2, "Private Set", "BoxSet");
        set["ImageTags"] = json!({"Primary":"cover"});
        let mut film = child(4, 3, "Private Film", "Movie");
        film["Tags"] = json!(["Adult"]);
        let (address, calls) = serve(vec![
            body(LOGIN),
            page(vec![
                root(1, "Collections", "boxsets"),
                root(4, "Films", "movies"),
            ]),
            page(vec![]),
            page(vec![set]),
            page(vec![film]),
        ]);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        request(
            &mut client,
            json!({"action":"visibility","libraries":true,"show_adult":false,"private_libraries":[]}),
        );
        let deadline = Instant::now() + SERVER_WAIT;
        while request(&mut client, json!({"action":"folders"}))["folders"] == "loading" {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let root = Uuid::from_u128(1);
        let id = format!("{:032x}", 2);
        if phone {
            let page = client.remote_children(root, root, 0).unwrap();
            assert!(page.rows.is_empty(), "{:?}", page.rows);
            assert!(!client.remote.catalogue.allows_artwork(&id));
        } else {
            let page = children(&mut client, 1, 1, 0);
            assert_eq!(page["entries"], json!([]), "{page}");
            assert!(!client.catalogue.allows_artwork(&id));
        }
        assert_eq!(calls.join().unwrap().len(), 5);
    }
}

#[test]
fn failed_set_members_are_reported_for_retry() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Collections", "boxsets")]),
        page(vec![child(1, 2, "Unverified", "BoxSet")]),
        (429, vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    configure(&mut client, false);
    let reply = children(&mut client, 1, 1, 0);
    assert_eq!(reply["entries"], json!([]));
    assert!(reply["missing"].is_string(), "{reply}");
    calls.join().unwrap();
}
