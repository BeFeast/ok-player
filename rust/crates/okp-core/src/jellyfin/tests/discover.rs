use super::*;

fn movie(number: u32) -> Value {
    json!({"Name":format!("Film {number}"),"Id":format!("{number:032x}"),"Type":"Movie"})
}

fn names(reply: &Value) -> Vec<&str> {
    reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["title"].as_str().unwrap())
        .collect()
}

#[test]
fn home_uses_the_newest_unfinished_point_before_limiting_or_deduplicating_shelves() {
    let mut catalogue = Catalogue::default();
    let viewing = crate::jellyfin::viewing::Viewing::default();
    let title = |id: &str, when: u64| {
        json!({"id":id,"kind":"Movie","title":id,"duration":100.0,"position":30.0,
            "lastPlayed":when,"played":false})
    };
    let old = title("first", 2);
    let mut newer = title("second", 3);
    newer["kind"] = json!("Episode");
    newer["verifiedPath"] = json!("private");
    let mut completed = title("first", 4);
    completed["played"] = json!(true);
    completed["position"] = json!(0.0);
    let mut offer = title("next", 5);
    offer["nextEpisode"] = json!(true);
    let mut ambiguous = title("choice", 6);
    ambiguous["multiple"] = json!(true);
    let mut undated = title("undated", 0);
    undated["lastPlayed"] = Value::Null;
    let resume = json!({"items":[undated,old]});
    let history = json!({"items":[completed,newer,offer,ambiguous]});
    catalogue
        .update(Shelf::Resume, resume.clone(), &viewing)
        .unwrap();
    catalogue
        .update(Shelf::Recent, json!({"items":[old,newer]}), &viewing)
        .unwrap();
    let home = catalogue
        .update(Shelf::History, history.clone(), &viewing)
        .unwrap()["home"]
        .clone();
    assert_eq!(home["continuing"][0]["id"], "second");
    assert!(home["continuing"][0].get("verifiedPath").is_none());
    assert_eq!(home["continuing"][1]["id"], "undated");
    assert_eq!(home["continuing"].as_array().unwrap().len(), 2);
    assert_eq!(home["recent"][0]["id"], "first");
    assert_eq!(home["recent"][0]["played"], true);
    assert_eq!(home["recent"].as_array().unwrap().len(), 1);
    // The same server response arriving last must not undo a completion.
    assert_eq!(
        catalogue.update(Shelf::Resume, resume, &viewing).unwrap()["home"],
        home
    );
    let changed = json!({"items":[title("first",7)]});
    let page = catalogue.update(Shelf::Resume, changed, &viewing).unwrap();
    assert_eq!(page["home"]["continuing"][0]["id"], "first");
    assert_eq!(catalogue.row("first").unwrap()["lastPlayed"], 7);
}

#[test]
fn recently_added_takes_a_place_kept_here_for_a_film_with_several_editions() {
    let mut catalogue = Catalogue::default();
    let viewing = crate::jellyfin::viewing::Viewing::default();
    let title = |id: &str, when: usize| {
        json!({"id":id,"kind":"Movie","title":id,"duration":100.0,"position":30.0,
            "progress":0.3,"lastPlayed":when,"played":false})
    };
    let mut listed = title("choice", 1);
    listed["multiple"] = json!(true);
    let mut kept = title("choice", 2);
    kept["multiple"] = json!(true);
    kept["device"] = json!("Mac");
    kept["edition"] = json!("longer cut");
    kept["position"] = json!(60.0);
    kept["duration"] = json!(120.0);
    kept["progress"] = json!(0.5);
    // So many newer films that this one does not fit into Continue Watching.
    let mut history: Vec<_> = (0..crate::jellyfin::PAGE_SIZE)
        .map(|n| title(&format!("newer {n}"), 10 + n))
        .collect();
    history.push(kept);
    catalogue
        .update(Shelf::Recent, json!({"items":[listed]}), &viewing)
        .unwrap();
    let home = catalogue
        .update(Shelf::History, json!({"items":history}), &viewing)
        .unwrap()["home"]
        .clone();
    let row = &home["recent"][0];
    assert_eq!(row["id"], "choice");
    assert_eq!(row["position"], 60.0);
    assert_eq!(row["progress"], 0.5);
    assert_eq!(row["duration"], 120.0);
    assert_eq!(row["edition"], "longer cut");
    assert!(row.get("device").is_none());
}

#[test]
fn browsing_preserves_playback_across_shelves_and_refresh_replaces_only_one_shelf() {
    let page = |rows: Vec<Value>| {
        (
            200,
            json!({"Items":rows,"TotalRecordCount":38})
                .to_string()
                .into_bytes(),
            "",
        )
    };
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        page(vec![movie(1)]),
        page(vec![movie(2), movie(2)]),
        page(vec![movie(2), movie(3)]),
        page(vec![movie(4)]),
        (200, playback_info("first"), ""),
        (206, vec![7], PROBE),
        (200, playback_info("second"), ""),
        (206, vec![7], PROBE),
        page(vec![movie(5)]),
        page(vec![]),
        page(vec![movie(6)]),
        (204, vec![], ""),
        (200, LOGIN.as_bytes().to_vec(), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let browse = |action: &str| json!({"action":action,"browse":true});
    request(&mut client, browse("resume"));
    request(&mut client, browse("recent"));
    let first = request(&mut client, browse("movies"));
    assert_eq!(names(&first), ["Film 2"]);
    request(
        &mut client,
        json!({"action":"movies","offset":36,"browse":true}),
    );
    let search = json!({"action":"search","query":"Film","browse":true});
    request(&mut client, search.clone());
    let discover = json!({"action":"discover"});
    assert_eq!(
        names(&request(&mut client, discover.clone())),
        ["Film 2", "Film 3"]
    );
    for id in [json!(ID), movie(2)["Id"].clone()] {
        let play = request(&mut client, json!({"action":"play","id":id}));
        assert_eq!(play["canResume"], true);
    }
    request(&mut client, search);
    assert!(client.catalogue.title(&format!("{:032x}", 4)).is_err());
    request(&mut client, browse("movies"));
    assert_eq!(
        names(&request(&mut client, discover.clone())),
        Vec::<&str>::new()
    );
    for i in [2, 3] {
        assert!(client.catalogue.title(&format!("{i:032x}")).is_err());
    }
    for i in [1, 5] {
        assert!(client.catalogue.title(&format!("{i:032x}")).is_ok());
    }
    request(&mut client, json!({"action":"recent"}));
    assert!(client.catalogue.title(ID).is_err());
    assert!(client.catalogue.title(&format!("{:032x}", 6)).is_ok());
    request(&mut client, json!({"action":"logout"}));
    login(&mut client, &address);
    assert!(client.catalogue.title(&format!("{:032x}", 6)).is_err());
    assert_eq!(calls.join().unwrap().len(), 15);
}

/// What is above a title that a search found: nothing but its library.
fn above() -> (u16, Vec<u8>) {
    body(
        &json!([{"Id":Uuid::from_u128(800),"Name":"Cinema","Type":"CollectionFolder"}]).to_string(),
    )
}

#[test]
fn movie_copies_on_home_and_search_keep_scopes_distinct_and_resume_first() {
    let film = |id, key: &str, position: u64| {
        json!({"Id":movie(id)["Id"], "Type":"Movie", "Name":"River", "ProviderIds":{"Tmdb":key},
               "RunTimeTicks":9_000_000_000_u64, "UserData":{"PlaybackPositionTicks":position * 10_000_000}})
    };
    let mut episode = film(6, "42", 0);
    episode["Type"] = "Episode".into();
    let page = |rows: Vec<Value>| body(&json!({"Items":rows}).to_string());
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![film(1, "42", 150), film(2, "42", 400)]),
        page(vec![
            film(3, "42", 0),
            film(4, "70", 0),
            film(5, "70", 0),
            episode.clone(),
        ]),
        page(vec![film(2, "42", 400), episode, film(3, "42", 0)]),
        above(),
        above(),
        above(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(&mut client, json!({"action":"resume","browse":true}));
    let result = request(&mut client, json!({"action":"recent","browse":true}));
    let home = &result["home"];
    assert_eq!(home["continuing"].as_array().unwrap().len(), 1);
    let lead = &home["continuing"][0];
    assert_eq!(lead["id"], movie(1)["Id"]);
    assert_eq!(lead["position"], 150.0);
    assert_eq!(lead["copies"][0]["position"], 400.0);
    assert_eq!(lead["copies"][1]["id"], movie(3)["Id"]);
    assert_eq!(home["recent"].as_array().unwrap().len(), 2);
    assert_eq!(home["recent"][0]["copies"][0]["id"], movie(5)["Id"]);
    assert_eq!(home["recent"][1]["kind"], "Episode");
    let saved = json!({"items":[{"kind":"Movie","id":movie(1)["Id"],"title":"River",
        "duration":900.0,"position":125.0,"lastPlayed":123,"verifiedPath":"private-path"}]});
    let refreshed = client
        .catalogue
        .update(Shelf::History, saved, &client.viewing)
        .unwrap();
    let continuing = &refreshed["home"]["continuing"];
    assert_eq!(continuing.as_array().unwrap().len(), 1);
    assert_eq!(continuing[0]["position"], 125.0);
    assert_eq!(continuing[0]["copies"].as_array().unwrap().len(), 2);
    assert_eq!(continuing[0]["copies"][0]["position"], 400.0);
    assert!(continuing[0].get("verifiedPath").is_none());
    let search = request(
        &mut client,
        json!({"action":"search","query":"River","browse":true}),
    );
    assert_eq!(search["items"].as_array().unwrap().len(), 2);
    assert_eq!(search["items"][0]["id"], movie(2)["Id"]);
    assert_eq!(search["items"][0]["copies"].as_array().unwrap().len(), 1);
    assert_eq!(search["items"][0]["copies"][0]["id"], movie(3)["Id"]);
    assert_eq!(search["items"][1]["kind"], "Episode");
    assert!(search["items"][1].get("movieKey").is_none());
    let calls = calls.join().unwrap();
    assert!(
        calls[1..4]
            .iter()
            .all(|call| call.line.contains("ProviderIds"))
    );
}

#[test]
fn movie_copies_share_one_card_across_pages_but_keep_independent_playback() {
    let row = |id, seconds: u64, when: &str| {
        json!({"Name":"River","Id":movie(id)["Id"],"Type":"Movie","ProductionYear":2026,
               "ProviderIds":{"Imdb":"tt1234567","Tmdb":"42"},"Genres":["Drama"],
               "Container":match id { 1=>"private-path", 2=>"matroska,webm", _=>"MP4" },
               "RunTimeTicks":36_000_000_000_u64, "Path":"private-path",
               "UserData":{"PlaybackPositionTicks":seconds*10_000_000,
                           "IsFavorite":id==1,"LastPlayedDate":when}})
    };
    let first = row(1, 0, "2026-01-01T00:00:00Z");
    let old = row(2, 1800, "2026-01-02T00:00:00Z");
    let new = row(3, 600, "2026-01-03T00:00:00Z");
    let page = |rows: Vec<Value>| body(&json!({"Items":rows,"TotalRecordCount":38}).to_string());
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![first, old.clone()]),
        page(vec![old, new]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    for offset in [0, 36] {
        request(
            &mut client,
            json!({"action":"movies","browse":true,"offset":offset}),
        );
    }
    let all = request(&mut client, json!({"action":"discover"}));
    assert_eq!(names(&all), ["River"]);
    assert_eq!(
        all["scopeCounts"],
        json!({"all":1,"started":1,"unseen":0,"favorites":1})
    );
    assert_eq!(all["genreCounts"], json!({"Drama":1}));
    let card = &all["items"][0];
    assert_eq!(card["id"], movie(3)["Id"]);
    assert_eq!(card["position"], 600.0);
    assert_eq!(card["multiple"], false);
    assert_eq!(card["container"], "mp4");
    let copies = card["copies"].as_array().unwrap();
    assert_eq!(copies.len(), 2);
    assert!(copies.iter().all(|c| c.get("copies").is_none()));
    assert!(copies[0].get("container").is_none());
    assert_eq!(copies[1]["container"], "mkv");
    assert!(
        copies
            .iter()
            .any(|c| c["id"] == movie(2)["Id"] && c["position"] == 1800.0)
    );
    assert!(!all.to_string().contains("private-path"));
    for id in 1..=3 {
        assert_eq!(
            client.catalogue.title(&format!("{id:032x}")).unwrap(),
            "River"
        );
    }
    let favorites = request(
        &mut client,
        json!({"action":"discover","filter":"favorites"}),
    );
    assert_eq!(names(&favorites), ["River"]);
    let tonight = request(&mut client, json!({"action":"discover","minutes":35}));
    assert_eq!(tonight["items"][0]["id"], movie(2)["Id"]);
    let calls = calls.join().unwrap();
    assert!(calls[1].line.contains("ProviderIds"));
}

#[test]
fn movie_copies_reject_title_matches_malformed_ids_and_conflicting_providers() {
    let rows = [
        json!({"Imdb":"tt1234567","Tmdb":"42"}),
        json!({"Imdb":"tt1234567","Tmdb":"43"}),
        json!({"Imdb":"tt7654321","Tmdb":"42"}),
        json!({}),
        json!({}),
        json!({"Tmdb":"9?private=1"}),
        json!({"Tmdb":"9?private=1"}),
        json!({"Tmdb":"50"}),
        json!({"Tmdb":"50"}),
    ]
    .into_iter()
    .enumerate()
    .map(|(n, ids)| {
        json!({"Name":"Same","Id":movie(n as u32+1)["Id"],"Type":"Movie",
               "ProductionYear":2026,"ProviderIds":ids})
    })
    .collect::<Vec<_>>();
    let (address, calls) = serve(vec![
        body(LOGIN),
        body(&json!({"Items":rows,"TotalRecordCount":9}).to_string()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(&mut client, json!({"action":"movies","browse":true}));
    let all = request(&mut client, json!({"action":"discover"}));
    assert_eq!(all["scopeCounts"]["all"], 8);
    assert_eq!(all["items"][7]["copies"][0]["id"], movie(9)["Id"]);
    assert!(!all.to_string().contains("private=1"));
    calls.join().unwrap();
}

#[test]
fn discover_filters_by_remaining_time_and_keeps_genres_and_server_order() {
    let rows = json!({"Items":[
        {"Name":"Z","Id":ID,"Type":"Movie","RunTimeTicks":72_000_000_000_u64,
         "UserData":{"IsFavorite":true,"PlaybackPositionTicks":54_000_000_000_u64},
         "ProductionYear":2024,"Genres":[" Drama ", "Drama","",null],"Path":"private-path"},
        {"Name":"B","Id":movie(2)["Id"],"Type":"Movie","RunTimeTicks":24_000_000_000_u64,
         "ProductionYear":2026,"Genres":["Comedy"]},
        {"Name":"A","Id":movie(3)["Id"],"Type":"Movie","RunTimeTicks":600_000_000,
         "UserData":{"Played":true,"IsFavorite":true},"ProductionYear":2025,"Genres":["Drama"]},
        movie(4)
    ],"TotalRecordCount":4});
    let (address, calls) = serve(vec![body(LOGIN), body(&rows.to_string())]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let page = request(&mut client, json!({"action":"movies","browse":true}));
    assert_eq!(page["items"][0]["filmHint"], "2024 z");
    assert!(page["items"][3]["filmHint"].is_null());
    assert_eq!(page["items"][3]["genres"], json!([]));
    assert_eq!(page["items"][3]["backdrop"], false);
    let mut find = |options: Value| {
        let mut options = options;
        options["action"] = json!("discover");
        request(&mut client, options)
    };
    let tonight = find(json!({"minutes":30,"filter":"started","genre":"Drama"}));
    assert_eq!(tonight["genres"], json!(["Comedy", "Drama"]));
    assert_eq!(tonight["genreCounts"], json!({"Drama":1,"Comedy":0}));
    assert_eq!(
        tonight["scopeCounts"],
        json!({"all":1,"unseen":0,"favorites":1,"started":1})
    );
    let favorites = find(json!({"filter":"favorites","genre":"Comedy"}));
    assert_eq!(favorites["genreCounts"], json!({"Drama":2,"Comedy":0}));
    assert_eq!(favorites["scopeCounts"]["all"], 1);
    assert_eq!(favorites["scopeCounts"]["unseen"], 1);
    assert_eq!(favorites["scopeCounts"]["favorites"], 0);
    assert!(names(&favorites).is_empty());
    let all = find(json!({}));
    assert_eq!(all["years"], json!([2026, 2025, 2024]));
    let by_year = find(json!({"year":2024,"genre":"Drama","filter":"started"}));
    assert_eq!(by_year["years"], all["years"]);
    assert_eq!(names(&by_year), ["Z"]);
    assert_eq!(
        by_year["scopeCounts"],
        json!({"all":1, "unseen":0, "started":1, "favorites":1})
    );
    assert_eq!(by_year["genreCounts"], json!({"Drama":1,"Comedy":0}));
    assert!(names(&find(json!({"year":2025,"filter":"started"}))).is_empty());
    assert_eq!(names(&find(json!({"year":2026}))), ["B"]);
    assert_eq!(all["scopeCounts"]["all"], 4);
    assert_eq!(all["scopeCounts"]["unseen"], 2);
    assert_eq!(all["genreCounts"]["Drama"], 2);
    assert_eq!(names(&tonight), ["Z"]);
    assert!(!tonight.to_string().contains("private-path"));
    assert_eq!(names(&find(json!({"minutes":40}))), ["Z", "B"]);
    assert!(names(&find(json!({"minutes":29}))).is_empty());
    assert_eq!(names(&find(json!({"filter":"unseen"}))), ["B", "Film 4"]);
    assert_eq!(names(&find(json!({"filter":"favorites"}))), ["Z", "A"]);
    assert_eq!(names(&find(json!({"genre":"Comedy"}))), ["B"]);
    assert_eq!(
        names(&find(json!({"sort":"shortest"}))),
        ["A", "Z", "B", "Film 4"]
    );
    assert_eq!(
        names(&find(json!({"sort":"year"}))),
        ["B", "A", "Z", "Film 4"]
    );
    let shuffled = find(json!({"sort":"shuffle","seed":42}));
    assert_eq!(shuffled, find(json!({"sort":"shuffle","seed":42})));
    assert_ne!(shuffled, find(json!({"sort":"shuffle","seed":99})));
    assert_eq!(names(&find(json!({}))), ["Z", "B", "A", "Film 4"]);
    for invalid in [
        json!({"year":-1}),
        json!({"minutes":-1}),
        json!({"sort":"other"}),
        json!({"filter":"none"}),
        json!({"path":"other"}),
    ] {
        assert!(find(invalid)["error"].is_string());
    }
    let calls = calls.join().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].line.contains("Genres"));
}

#[test]
fn backdrop_is_local_to_the_catalogue_and_cannot_expire_the_session() {
    let image = |height| {
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut bytes)
            .encode_image(&image::RgbImage::new(16, height))
            .unwrap();
        bytes
    };
    let row =
        json!({"Items":[{"Name":"Z","Id":ID,"Type":"Movie","BackdropImageTags":["private-tag"]}]});
    let jpeg = image(9);
    let (address, calls) = serve(vec![
        body(LOGIN),
        body(&row.to_string()),
        (200, jpeg.clone()),
        (200, image(1081)),
        (401, vec![]),
        (200, jpeg.clone()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let backdrop = json!({"action":"backdrop","id":ID});
    assert!(request(&mut client, backdrop.clone())["error"].is_string());
    let resume = request(&mut client, json!({"action":"resume","browse":true}));
    assert_eq!(resume["items"][0]["backdrop"], true);
    assert!(!resume.to_string().contains("private-tag"));
    assert_eq!(
        request(&mut client, backdrop.clone())["images"][ID],
        STANDARD.encode(&jpeg)
    );
    assert_eq!(request(&mut client, backdrop.clone()), json!({"images":{}}));
    assert_eq!(request(&mut client, backdrop.clone()), json!({"images":{}}));
    assert_eq!(
        request(&mut client, backdrop)["images"][ID],
        STANDARD.encode(&jpeg)
    );
    let calls = calls.join().unwrap();
    assert!(
        calls[2]
            .line
            .starts_with(&format!("GET /jf/Items/{ID}/Images/Backdrop/0?"))
    );
    for param in ["maxWidth=1920", "maxHeight=1080", "format=Jpg"] {
        assert!(calls[2].line.contains(param));
    }
}

#[test]
fn a_title_without_a_wide_frame_fills_the_window_with_its_cover() {
    let mut cover = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut cover)
        .encode_image(&image::RgbImage::new(720, 1080))
        .unwrap();
    let row = json!({"Items":[{"Name":"Z","Id":ID,"Type":"Movie","ImageTags":{"Primary":"tag"}}]});
    let (address, calls) = serve(vec![
        body(LOGIN),
        body(&row.to_string()),
        (404, vec![]),
        (200, cover.clone()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(&mut client, json!({"action":"resume","browse":true}));
    assert_eq!(
        request(&mut client, json!({"action":"wide","id":ID})),
        json!({"images":{ID:STANDARD.encode(&cover)},"whole":true})
    );
    let calls = calls.join().unwrap();
    assert!(calls[2].line.contains("/Images/Backdrop/0?"));
    assert!(calls[3].line.contains("/Images/Primary?"));
    assert!(calls[3].line.contains("maxHeight=1080"));
}

#[test]
fn browsing_stops_at_the_limit_without_losing_its_final_partial_page() {
    let first = 8172;
    let page = json!({"Items": (first..8193).map(movie).collect::<Vec<_>>(),
        "StartIndex":first, "TotalRecordCount":8193 });
    let (server, calls) = serve(vec![body(LOGIN), body(&page.to_string())]);
    let mut client = Jellyfin::default();
    login(&mut client, &server);
    let result = request(
        &mut client,
        json!({"action":"movies","browse":true,"offset":first}),
    );
    assert_eq!(result["page"]["last"], 8192);
    assert_eq!(result["page"]["total"], 8193);
    assert!(result["page"]["next"].is_null());
    assert_eq!(names(&result).len(), 20);
    assert!(client.catalogue.title(&format!("{:032x}", 8192)).is_err());
    calls.join().unwrap();
}

#[test]
fn tonight_skips_ambiguous_editions_and_holds_only_an_eligible_pick() {
    let rows: Vec<_> = (1..=8)
        .map(|id| {
            let mut row = movie(id);
            row["RunTimeTicks"] = json!(72_000_000_000_u64);
            row["UserData"] = json!({"PlaybackPositionTicks":60_000_000_000_u64});
            if id == 1 {
                row["MediaSourceCount"] = json!(2);
            }
            row
        })
        .collect();
    let page = json!({"Items": rows, "TotalRecordCount":8});
    let (server, calls) = serve(vec![body(LOGIN), body(&page.to_string())]);
    let mut client = Jellyfin::default();
    login(&mut client, &server);
    let movies = request(&mut client, json!({"action":"movies","browse":true}));
    assert_eq!(names(&movies).len(), 8);
    assert_eq!(movies["items"][0]["multiple"], true);
    let picks = request(
        &mut client,
        json!({"action":"discover","sort":"shuffle","minutes":45,
        "keep":movie(3)["Id"],"previous":[movie(2)["Id"], movie(3)["Id"], movie(4)["Id"]]}),
    );
    let titles = names(&picks);
    assert_eq!(titles.len(), 7);
    assert!(!titles.contains(&"Film 1"));
    assert_eq!(titles[0], "Film 3");
    for title in ["Film 2", "Film 4"] {
        assert!(!titles[..3].contains(&title));
    }
    let missing = request(
        &mut client,
        json!({"action":"discover","sort":"shuffle","minutes":10,
        "keep":movie(3)["Id"]}),
    );
    assert!(names(&missing).is_empty());
    calls.join().unwrap();
}

#[test]
fn tonight_returns_every_matching_movie_across_pages_including_previous_picks() {
    let page = |offset: u32, last| {
        let rows: Vec<_> = (offset + 1..=last)
            .map(|id| {
                let mut row = movie(id);
                row["Genres"] = if (4..=36).contains(&id) {
                    json!(["Drama"])
                } else {
                    json!(["Comedy"])
                };
                row["RunTimeTicks"] = json!(90_000_000_000_u64);
                if id == 39 {
                    row["RunTimeTicks"] = json!(90_010_000_000_u64);
                } else if id == 40 {
                    row["UserData"] = json!({"PlaybackPositionTicks":600_000_000});
                }
                row
            })
            .collect();
        body(&json!({"Items":rows,"TotalRecordCount":40,"StartIndex":offset}).to_string())
    };
    let (server, calls) = serve(vec![body(LOGIN), page(0, 36), page(36, 40)]);
    let mut client = Jellyfin::default();
    login(&mut client, &server);
    for offset in [0, 36] {
        request(
            &mut client,
            json!({"action":"movies","browse":true,"offset":offset}),
        );
    }
    let reply = request(
        &mut client,
        json!({"action":"discover","minutes":150,"genre":"Comedy","filter":"unseen",
               "sort":"shuffle","keep":movie(2)["Id"],
               "previous":[movie(1)["Id"],movie(2)["Id"],movie(3)["Id"]]}),
    );
    let mut titles = names(&reply);
    assert_eq!(titles[0], "Film 2");
    titles[1..3].sort_unstable();
    titles[3..].sort_unstable();
    assert_eq!(titles, ["Film 2", "Film 37", "Film 38", "Film 1", "Film 3"]);
    assert_eq!(calls.join().unwrap().len(), 3);
}

#[test]
fn episode_badges_follow_saved_history_in_the_open_search_without_lending_playback_identity() {
    let mut catalogue = Catalogue::default();
    let viewing = crate::jellyfin::viewing::Viewing::default();
    let row = json!({"id":"four","kind":"Episode","title":"Last stop","duration":30.0,
        "played":false,"position":8.0,"progress":0.27,"lastPlayed":1});
    let mut next = row.clone();
    next["id"] = json!("five");
    let page = json!({"items":[row, next]});
    let initial = catalogue
        .update(Shelf::Search, page.clone(), &viewing)
        .unwrap();
    assert_eq!(initial["items"][0]["position"], 8.0);
    let played = json!({"id":"four","kind":"Episode","duration":30.0,"played":true,
        "position":0.0,"progress":0.0,"lastPlayed":2,"verifiedPath":"never expose"});
    let offered = json!({"id":"five","kind":"Episode","duration":30.0,"played":false,
        "position":0.0,"progress":0.0,"lastPlayed":2,"nextEpisode":true});
    let history = json!({"items":[played,offered]});
    let refresh = catalogue
        .update(Shelf::History, history.clone(), &viewing)
        .unwrap();
    let rows = &refresh["searchItems"];
    assert_eq!(rows[0]["played"], true);
    assert_eq!(rows[0]["position"], 0.0);
    assert_eq!(rows[0]["title"], "Last stop");
    assert!(rows[0].get("verifiedPath").is_none());
    assert_eq!(rows[1], next);
    let search = catalogue
        .update(Shelf::Search, page.clone(), &viewing)
        .unwrap();
    assert_eq!(search["items"], *rows);
    for (field, value) in [
        ("multiple", json!(true)),
        ("duration", json!(90)),
        ("lastPlayed", json!(0)),
    ] {
        let mut other = history.clone();
        other["items"][0][field] = value;
        let res = catalogue.update(Shelf::History, other, &viewing).unwrap();
        assert_eq!(res["searchItems"], page["items"]);
    }
    catalogue.forget_history();
    assert_eq!(
        catalogue
            .update(Shelf::Search, page.clone(), &viewing)
            .unwrap(),
        page
    );
}

#[test]
fn movie_copies_normalize_provider_ids_merge_partial_providers_and_keep_remakes_separate() {
    let copy_full = json!({
        "Name": "Dune", "Id": movie(1)["Id"], "Type": "Movie", "ProductionYear": 2021,
        "ProviderIds": {"Imdb": "tt1160419", "Tmdb": "438631"},
        "RunTimeTicks": 93_000_000_000_u64, "Container": "mkv"
    });
    let copy_case_and_blank = json!({
        "Name": "Dune", "Id": movie(2)["Id"], "Type": "Movie", "ProductionYear": 2021,
        "ProviderIds": {"imdb": "", "TMDB": " 00438631 "},
        "RunTimeTicks": 93_000_000_000_u64, "Container": "mp4"
    });
    let copy_imdb_only_missing_year_started = json!({
        "Name": "Dune", "Id": movie(3)["Id"], "Type": "Movie",
        "ProviderIds": {"IMDB": " TT1160419 "},
        "RunTimeTicks": 93_000_000_000_u64,
        "UserData": {"PlaybackPositionTicks": 12_000_000_000_u64, "LastPlayedDate": "2026-02-01T00:00:00Z"}
    });
    let remake_1984 = json!({
        "Name": "Dune", "Id": movie(4)["Id"], "Type": "Movie", "ProductionYear": 1984,
        "ProviderIds": {"Imdb": "tt0087182", "Tmdb": "841"},
        "RunTimeTicks": 82_000_000_000_u64
    });
    let conflict_year_a = json!({
        "Name": "Echo", "Id": movie(5)["Id"], "Type": "Movie", "ProductionYear": 1984,
        "ProviderIds": {"Imdb": "tt5555555", "Tmdb": "555"}
    });
    let conflict_year_b = json!({
        "Name": "Echo", "Id": movie(9)["Id"], "Type": "Movie", "ProductionYear": 2021,
        "ProviderIds": {"Imdb": "tt5555555", "Tmdb": "555"}
    });
    let conflict_a = json!({
        "Name": "Split", "Id": movie(6)["Id"], "Type": "Movie", "ProductionYear": 2025,
        "ProviderIds": {"Imdb": "tt1111111", "Tmdb": "99"}
    });
    let conflict_b = json!({
        "Name": "Split", "Id": movie(7)["Id"], "Type": "Movie", "ProductionYear": 2025,
        "ProviderIds": {"Imdb": "tt2222222", "Tmdb": "99"}
    });
    let ambiguous_partial = json!({
        "Name": "Split", "Id": movie(8)["Id"], "Type": "Movie", "ProductionYear": 2025,
        "ProviderIds": {"Tmdb": "99"}
    });
    let page = |rows: Vec<Value>, offset: u32, total: u32| {
        body(&json!({"Items": rows, "StartIndex": offset, "TotalRecordCount": total}).to_string())
    };
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(
            vec![
                copy_full.clone(),
                copy_case_and_blank,
                remake_1984,
                conflict_year_a,
                conflict_year_b,
            ],
            0,
            41,
        ),
        page(
            vec![
                copy_full,
                copy_imdb_only_missing_year_started,
                conflict_a,
                conflict_b,
                ambiguous_partial,
            ],
            36,
            41,
        ),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    for offset in [0, 36] {
        request(
            &mut client,
            json!({"action":"movies","browse":true,"offset":offset}),
        );
    }
    let all = request(&mut client, json!({"action":"discover"}));
    assert_eq!(all["scopeCounts"]["all"], 7);
    let items = all["items"].as_array().unwrap();
    // All three 2021 Dune copies collapse into one card led by the started copy,
    // with ProductionYear backfilled from the sibling copy.
    let dune_2021 = items
        .iter()
        .find(|item| item["id"] == movie(3)["Id"])
        .expect("started Dune copy should lead the grouped card");
    assert_eq!(dune_2021["year"], 2021);
    let copies = dune_2021["copies"].as_array().unwrap();
    assert_eq!(copies.len(), 2);
    assert!(copies.iter().any(|c| c["id"] == movie(1)["Id"]));
    assert!(copies.iter().any(|c| c["id"] == movie(2)["Id"]));
    // Distinct 1984 remake and conflicting-year pair stay separate cards.
    assert!(items.iter().any(|item| item["id"] == movie(4)["Id"]));
    assert!(
        items
            .iter()
            .any(|item| item["id"] == movie(5)["Id"] && item.get("copies").is_none())
    );
    assert!(
        items
            .iter()
            .any(|item| item["id"] == movie(9)["Id"] && item.get("copies").is_none())
    );
    // Ambiguous partial row does not merge conflicting Split groups.
    assert!(
        items
            .iter()
            .any(|item| item["id"] == movie(6)["Id"] && item.get("copies").is_none())
    );
    assert!(
        items
            .iter()
            .any(|item| item["id"] == movie(7)["Id"] && item.get("copies").is_none())
    );
    assert!(
        items
            .iter()
            .any(|item| item["id"] == movie(8)["Id"] && item.get("copies").is_none())
    );
    for id in 1..=9 {
        assert!(client.catalogue.title(&format!("{id:032x}")).is_ok());
    }
    calls.join().unwrap();
}

#[test]
fn lookup_groups_duplicate_movie_copies_and_keeps_all_playback_ids_authorized() {
    let full = json!({
        "Name": "Arrival", "Id": movie(1)["Id"], "Type": "Movie", "ProductionYear": 2016,
        "ProviderIds": {"Imdb": "tt2543164", "Tmdb": "329865"},
        "RunTimeTicks": 69_000_000_000_u64
    });
    let partial = json!({
        "Name": "Arrival", "Id": movie(2)["Id"], "Type": "Movie", "ProductionYear": 2016,
        "ProviderIds": {"tmdb": "329865"},
        "RunTimeTicks": 69_000_000_000_u64,
        "UserData": {"PlaybackPositionTicks": 6_000_000_000_u64}
    });
    let distinct = json!({
        "Name": "The Arrival", "Id": movie(3)["Id"], "Type": "Movie", "ProductionYear": 1996,
        "ProviderIds": {"Imdb": "tt0115571", "Tmdb": "10424"}
    });
    let (address, calls) = serve(vec![
        body(LOGIN),
        body(&json!({"Items":[full, partial, distinct]}).to_string()),
        above(),
        above(),
        above(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let lookup = request(&mut client, json!({"action":"lookup","query":"Arrival"}));
    let items = lookup["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], movie(2)["Id"]);
    assert_eq!(items[0]["copies"].as_array().unwrap().len(), 1);
    assert_eq!(items[0]["copies"][0]["id"], movie(1)["Id"]);
    assert_eq!(items[1]["id"], movie(3)["Id"]);
    assert!(items[1].get("copies").is_none());
    for id in 1..=3 {
        assert!(client.catalogue.title(&format!("{id:032x}")).is_ok());
    }
    calls.join().unwrap();
}

#[test]
fn movie_listing_identifies_the_edition_of_a_cached_position() {
    let cut = json!({"Id":"cut","Protocol":"File"});
    let other = json!({"Id":"other","Protocol":"File"});
    let rows: Vec<_> = [
        (json!([cut]), 1, None),
        (json!([cut, other]), 2, None),
        (json!([cut]), 2, None),
        (json!([cut, other]), 2, Some("other")),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (sources, count, tag))| {
        let mut row = movie(index as u32 + 1);
        row["MediaSources"] = sources;
        row["MediaSourceCount"] = json!(count);
        row["UserData"] = json!({"PlaybackPositionTicks":190_000_000,"MediaSourceId":tag});
        row
    })
    .collect();
    let page = json!({"Items":rows,"TotalRecordCount":4});
    let (server, calls) = serve(vec![body(LOGIN), body(&page.to_string())]);
    let mut client = Jellyfin::default();
    login(&mut client, &server);
    let result = request(&mut client, json!({"action":"movies","browse":true}));
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    for (item, edition) in items.iter().zip([Some("cut"), None, None, Some("other")]) {
        assert_eq!(item["positionEdition"], json!(edition), "{item}");
    }
    calls.join().unwrap();
}
