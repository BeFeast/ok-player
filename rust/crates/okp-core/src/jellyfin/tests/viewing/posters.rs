use super::*;

fn config(dir: &tempfile::TempDir, private: bool) -> Value {
    let mut config = scope(dir, private);
    config["viewing"]["cache_directory"] = json!(dir.path().join("cache"));
    config
}

fn poster(red: u8) -> (u16, Vec<u8>) {
    let mut jpg = Vec::new();
    let pixels = image::RgbImage::from_pixel(4, 6, image::Rgb([red, 0, 0]));
    image::codecs::jpeg::JpegEncoder::new(&mut jpg)
        .encode_image(&pixels)
        .unwrap();
    (200, jpg)
}

fn movies(tag: &str) -> (u16, Vec<u8>) {
    let mut item = movie();
    item["ImageTags"] = json!({"Primary":tag});
    body(&json!({"Items":[item],"TotalRecordCount":1}).to_string())
}

fn browse(client: &mut Jellyfin) -> Value {
    request(client, json!({"action":"movies","browse":true}))["items"][0].clone()
}

fn batch(client: &mut Jellyfin) -> Value {
    request(client, json!({"action":"artworks","ids":[ID]}))["images"][ID].clone()
}

#[test]
fn posters_survive_relaunch_only_with_a_fresh_grant_and_matching_version() {
    let dir = tempfile::tempdir().unwrap();
    let cache = config(&dir, false);
    let (url, calls) = serve(vec![
        (200, account(1)),
        movies("version-one"),
        poster(10),
        (200, account(1)),
        movies("version-one"),
        movies("version-two"),
        poster(20),
        (200, account(2)),
        movies("version-two"),
        poster(30),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, cache.clone());
    let first = browse(&mut client);
    assert!(first["artworkTag"].is_string());
    assert!(!first.to_string().contains("version-one"));
    assert_eq!(batch(&mut client), STANDARD.encode(poster(10).1));
    drop(client);

    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, cache.clone());
    assert_eq!(batch(&mut client), Value::Null);
    assert_eq!(browse(&mut client)["artworkTag"], first["artworkTag"]);
    let single = request(&mut client, json!({"action":"artwork","id":ID}));
    assert_eq!(single["image"], STANDARD.encode(poster(10).1));
    assert_ne!(browse(&mut client)["artworkTag"], first["artworkTag"]);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(20).1));
    assert_eq!(batch(&mut client), STANDARD.encode(poster(20).1));
    request(&mut client, cache.clone());
    assert!(request(&mut client, json!({"action":"artwork","id":ID}))["error"].is_string());
    assert_eq!(batch(&mut client), Value::Null);
    drop(client);

    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, cache);
    browse(&mut client);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(30).1));
    assert_eq!(
        calls
            .join()
            .unwrap()
            .iter()
            .filter(|r| r.line.contains("/Images/Primary"))
            .count(),
        3
    );
}

#[test]
fn private_and_unversioned_requests_neither_consume_nor_replace_a_saved_poster() {
    let dir = tempfile::tempdir().unwrap();
    let (url, calls) = serve(vec![
        (200, account(1)),
        movies("first"),
        poster(10),
        movies("first"),
        poster(20),
        movies(""),
        poster(30),
        poster(40),
        movies("first"),
        poster(50),
        movies("first"),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let normal = config(&dir, false);
    request(&mut client, normal.clone());
    browse(&mut client);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(10).1));
    request(&mut client, config(&dir, true));
    browse(&mut client);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(20).1));
    request(&mut client, normal.clone());
    assert!(browse(&mut client)["artworkTag"].is_null());
    assert_eq!(batch(&mut client), STANDARD.encode(poster(30).1));
    assert_eq!(batch(&mut client), STANDARD.encode(poster(40).1));
    request(&mut client, scope(&dir, false));
    browse(&mut client);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(50).1));
    request(&mut client, normal);
    browse(&mut client);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(10).1));
    calls.join().unwrap();
}

#[test]
fn home_and_movies_reuse_advertised_thumb_or_backdrop_without_a_primary() {
    let dir = tempfile::tempdir().unwrap();
    let page = |tags: Value| {
        let mut item = movie();
        item["ImageTags"] = tags;
        item["BackdropImageTags"] = json!(["same-tag"]);
        body(&json!({"Items":[item],"TotalRecordCount":1}).to_string())
    };
    let (url, calls) = serve(vec![
        (200, account(1)),
        page(json!({"Thumb":"same-tag"})),
        poster(10),
        page(json!({"Thumb":"same-tag"})),
        page(json!({})),
        poster(20),
        page(json!({"Thumb":"same-tag","Primary":"same-tag"})),
        poster(30),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, config(&dir, false));
    let home = request(&mut client, json!({"action":"recent","browse":true}));
    let movie = &home["items"][0];
    assert_eq!(movie["artwork"], true);
    assert!(!movie.to_string().contains("same-tag"));
    assert_eq!(batch(&mut client), STANDARD.encode(poster(10).1));
    assert_eq!(browse(&mut client)["artworkTag"], movie["artworkTag"]);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(10).1));
    let wide = browse(&mut client);
    assert_ne!(wide["artworkTag"], movie["artworkTag"]);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(20).1));
    let primary = browse(&mut client);
    assert_ne!(primary["artworkTag"], wide["artworkTag"]);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(30).1));
    let calls = calls.join().unwrap();
    for (index, kind) in [(2, "Thumb"), (5, "Backdrop/0"), (7, "Primary")] {
        assert!(
            calls[index]
                .line
                .starts_with(&format!("GET /jf/Items/{ID}/Images/{kind}?"))
        );
    }
}

#[test]
fn a_newer_movies_page_supersedes_the_artwork_tag_on_an_older_home_row() {
    let dir = tempfile::tempdir().unwrap();
    let (url, calls) = serve(vec![
        (200, account(1)),
        movies("home"),
        poster(10),
        movies("changed"),
        poster(20),
        movies(""),
        poster(30),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, config(&dir, false));
    request(&mut client, json!({"action":"recent","browse":true}));
    assert_eq!(batch(&mut client), STANDARD.encode(poster(10).1));
    browse(&mut client);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(20).1));
    browse(&mut client);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(30).1));
    calls.join().unwrap();
}

#[test]
fn video_thumbnail_prefers_wide_images_and_keeps_the_primary_cover_separate() {
    let dir = tempfile::tempdir().unwrap();
    let page = |thumb: &str, backdrop: &str| {
        let mut item = movie();
        item["ImageTags"] = json!({"Primary":"cover","Thumb":thumb});
        item["BackdropImageTags"] = json!([backdrop]);
        body(&json!({"Items":[item],"TotalRecordCount":1}).to_string())
    };
    let (url, calls) = serve(vec![
        (200, account(1)),
        page("one", "wide"),
        poster(10),
        poster(20),
        page("two", "wide"),
        (404, vec![]),
        poster(30),
        page("", ""),
        page("two", "wide"),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, config(&dir, false));
    let thumb = |client: &mut Jellyfin| {
        request(client, json!({"action":"videothumbnail","id":ID}))["images"][ID].clone()
    };
    assert_eq!(thumb(&mut client), Value::Null);
    browse(&mut client);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(10).1));
    assert_eq!(thumb(&mut client), STANDARD.encode(poster(20).1));
    assert_eq!(thumb(&mut client), STANDARD.encode(poster(20).1));
    assert_eq!(batch(&mut client), STANDARD.encode(poster(10).1));
    browse(&mut client);
    assert_eq!(thumb(&mut client), STANDARD.encode(poster(30).1));
    browse(&mut client);
    assert_eq!(thumb(&mut client), STANDARD.encode(poster(10).1));
    request(&mut client, config(&dir, true));
    browse(&mut client);
    assert_eq!(thumb(&mut client), Value::Null);
    let calls = calls.join().unwrap();
    for (index, kind) in [
        (2, "Primary"),
        (3, "Thumb"),
        (5, "Thumb"),
        (6, "Backdrop/0"),
    ] {
        assert!(
            calls[index]
                .line
                .starts_with(&format!("GET /jf/Items/{ID}/Images/{kind}?"))
        );
    }
}

#[test]
fn video_thumbnail_reuses_the_only_image_and_never_probes_missing_art() {
    let dir = tempfile::tempdir().unwrap();
    let page = |tags: Value| {
        let mut item = movie();
        item["ImageTags"] = tags;
        body(&json!({"Items":[item],"TotalRecordCount":1}).to_string())
    };
    let (url, calls) = serve(vec![
        (200, account(1)),
        page(json!({"Thumb":"only"})),
        poster(12),
        page(json!({})),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, config(&dir, false));
    browse(&mut client);
    assert_eq!(batch(&mut client), STANDARD.encode(poster(12).1));
    let thumb = json!({"action":"videothumbnail","id":ID});
    assert_eq!(
        request(&mut client, thumb.clone())["images"][ID],
        STANDARD.encode(poster(12).1)
    );
    browse(&mut client);
    assert_eq!(request(&mut client, thumb)["images"][ID], Value::Null);
    assert_eq!(calls.join().unwrap().len(), 4);
}

/// The switch of the viewer reaches the workers of a client, whichever sign-in started them.
#[cfg(feature = "faces")]
#[test]
fn the_scene_switch_holds_for_the_workers_of_a_later_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Jellyfin::default();
    let permission = client.scene_permission();
    let page = |count: usize| {
        let films: Vec<_> = (1..=count as u128)
            .map(|n| json!({"Id":Uuid::from_u128(n),"Type":"Movie","Name":"Sky"}))
            .collect();
        (200, json!({"Items":films}).to_string().into_bytes(), "")
    };
    let library = |n: u128| {
        json!({"Id":Uuid::from_u128(n),"Name":"Cinema","Type":"CollectionFolder",
            "CollectionType":"movies"})
    };
    let views = json!({"Items":[library(801), library(802)]});
    let (switch, (asked, films)) = (permission.clone(), std::sync::mpsc::channel());
    let (url, calls) = serve_with_hook(
        // A full page, so that the walk goes on to the next one.
        vec![
            (200, account(1), ""),
            (200, views.to_string().into_bytes(), ""),
            page(36),
            page(0),
        ],
        move |request| {
            // Whether a title may be shown is not asked any more either.
            if request.line.contains("/Ancestors") {
                asked.send(false).unwrap();
            }
            if request.line.contains("Trickplay") {
                asked.send(switch.is_given()).unwrap();
                switch.allow(false);
            }
        },
    );
    login(&mut client, &url);
    // With a private library each title of a page has to be checked.
    let mut config = config(&dir, false);
    config["show_adult"] = json!(false);
    config["private_libraries"] = json!([Uuid::from_u128(802)]);
    assert!(request(&mut client, config)["error"].is_null());
    let scout = json!({"action":"scout","library":true});
    request(&mut client, scout.clone());
    let wait = Duration::from_secs(30);
    assert!(films.recv_timeout(wait).unwrap());
    let Session::Ready(server) = &client.session else {
        panic!("signed out");
    };
    let end = Instant::now() + wait;
    while Arc::strong_count(server) > 1 {
        assert!(Instant::now() < end, "the walk goes on");
        thread::sleep(Duration::from_millis(2));
    }
    permission.allow(true);
    request(&mut client, scout);
    assert!(films.recv_timeout(wait).unwrap(), "asked while it was off");
    drop(client);
    calls.join().unwrap();
}

#[test]
fn an_episode_brings_the_cover_of_its_series_only_while_it_is_listed() {
    let dir = tempfile::tempdir().unwrap();
    let series = Uuid::from_u128(57);
    let cover = series.simple().to_string();
    let page = |item: Value| body(&json!({"Items":[item],"TotalRecordCount":1}).to_string());
    let mut episode = movie();
    episode["Type"] = json!("Episode");
    episode["ImageTags"] = json!({"Primary":"still"});
    episode["SeriesId"] = json!(series);
    episode["SeriesPrimaryImageTag"] = json!("cover");
    let mut bare = episode.clone();
    bare["SeriesPrimaryImageTag"] = Value::Null;
    let (url, calls) = serve(vec![
        (200, account(1)),
        page(episode),
        poster(10),
        poster(20),
        page(bare),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, config(&dir, false));
    let recent = |client: &mut Jellyfin| {
        request(client, json!({"action":"recent","browse":true}))["items"][0].clone()
    };
    let image = |client: &mut Jellyfin, id: &str| {
        request(client, json!({"action":"artworks","ids":[id]}))["images"][id].clone()
    };
    assert_eq!(image(&mut client, &cover), Value::Null, "nothing is listed");
    assert_eq!(recent(&mut client)["seriesPoster"]["id"], cover.as_str());
    assert_eq!(image(&mut client, &cover), STANDARD.encode(poster(10).1));
    assert_eq!(image(&mut client, &cover), STANDARD.encode(poster(10).1));
    // The episode keeps its own still.
    assert_eq!(image(&mut client, ID), STANDARD.encode(poster(20).1));
    // The server has no cover of the series any more.
    assert!(recent(&mut client).get("seriesPoster").is_none());
    assert_eq!(image(&mut client, &cover), Value::Null);
    let calls = calls.join().unwrap();
    for (index, id) in [(2, cover.as_str()), (3, ID)] {
        let path = format!("GET /jf/Items/{id}/Images/Primary?");
        assert!(
            calls[index].line.starts_with(&path),
            "{}",
            calls[index].line
        );
    }
}

#[test]
fn a_video_without_a_picture_gives_its_bytes_once_and_keeps_the_frame() {
    let dir = tempfile::tempdir().unwrap();
    let bare = || body(&json!({"Items":[movie()],"TotalRecordCount":1}).to_string());
    let range = "Content-Range: bytes 0-0/4\r\n";
    let whole = "Content-Range: bytes 0-3/4\r\n";
    let plain = |(status, body): (u16, Vec<u8>)| (status, body, "");
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        plain(bare()),
        (200, original(&["edit"]), ""),
        (206, b"f".to_vec(), range),
        (206, b"film".to_vec(), whole),
        plain(movies("a cover")),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, config(&dir, false));
    let still = json!({"action":"still","id":ID});
    let error = request(&mut client, still.clone());
    assert!(error["error"].is_string(), "nothing lists it yet");
    assert_eq!(browse(&mut client)["artwork"], false);

    let reply = request(&mut client, still.clone());
    let stream = reply["stream"].as_str().expect("an address").to_owned();
    assert!(!stream.contains(ID), "it names nothing of the server");
    let mut bytes = DirectStream::open(&stream).expect("it opens");
    assert_eq!(bytes.read_chunk(9).unwrap(), b"film");
    assert!(DirectStream::open(&stream).is_none(), "but only once");

    let keep = |image: &str| json!({"action":"keepstill","id":ID,"image":image});
    let error = request(&mut client, keep(&STANDARD.encode(b"no picture")));
    assert!(error["error"].is_string());
    let frame = STANDARD.encode(poster(10).1);
    assert_eq!(
        request(&mut client, keep(&frame))["images"][ID],
        frame.as_str()
    );
    // From the cache: the server is not asked again.
    assert_eq!(
        request(&mut client, still.clone())["images"][ID],
        frame.as_str()
    );
    browse(&mut client);
    let error = request(&mut client, still);
    assert!(error["error"].is_string(), "the server has a cover now");
    calls.join().unwrap();
}
