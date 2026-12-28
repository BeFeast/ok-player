use super::*;
use std::collections::HashMap;

fn film(n: u32) -> Value {
    json!({"Id":format!("{n:032x}"),"Name":format!("Film {n}"),"Type":"Movie","RunTimeTicks":10_000_000})
}

fn page(rows: Vec<Value>) -> (u16, Vec<u8>) {
    body(&json!({"TotalRecordCount":rows.len(),"Items":rows}).to_string())
}

fn scope(show_adult: bool) -> Value {
    json!({"action":"visibility","show_adult":show_adult,"private_libraries":[Uuid::from_u128(801).to_string()]})
}

fn root(n: u128) -> Value {
    json!({"Id":Uuid::from_u128(n),"Name":"Cinema","Type":"CollectionFolder","CollectionType":"movies"})
}

fn ancestry(rows: Vec<Value>) -> (u16, Vec<u8>) {
    (200, serde_json::to_vec(&rows).unwrap())
}

#[test]
fn explicit_poster_metadata_is_hidden_without_a_private_root() {
    let mut rows = (1..=4).map(film).collect::<Vec<_>>();
    rows[0]["OfficialRating"] = json!("NC-17");
    rows[1]["Genres"] = json!(["Erotica"]);
    rows[2]["CustomRating"] = json!("X");
    rows[3]["Genres"] = json!(["Young Adult"]);
    for row in &mut rows {
        row["ImageTags"] = json!({"Primary":"private"});
    }
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(800)]),
        page(rows),
        ancestry(vec![root(800)]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","show_adult":false,"private_libraries":[]}),
    );
    let reply = request(&mut client, json!({"action":"recent","browse":true}));
    assert_eq!(reply["items"].as_array().unwrap().len(), 1);
    assert_eq!(reply["items"][0]["title"], "Film 4");
    let hidden = (1..=3).map(|n| film(n)["Id"].clone()).collect::<Vec<_>>();
    assert_eq!(
        request(&mut client, json!({"action":"artworks","ids":hidden})),
        json!({"images":{}})
    );
    assert_eq!(calls.join().unwrap().len(), 4);
}

#[test]
fn non_explicit_movie_posters_stay_visible_while_explicit_titles_stay_hidden() {
    let mut rows = (1..=5).map(film).collect::<Vec<_>>();
    for row in &mut rows {
        row["ImageTags"] = json!({"Primary":"p", "Thumb":"t"});
        row["BackdropImageTags"] = json!(["b"]);
    }
    rows[1]["OfficialRating"] = json!("R");
    rows[2]["OfficialRating"] = json!("18+");
    rows[3]["OfficialRating"] = json!("PG");
    rows[3]["CustomRating"] = json!("TV-MA");
    rows[4]["OfficialRating"] = json!("PG-13");
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(800)]),
        page(rows.clone()),
        page(rows),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    for show in [false, true] {
        request(
            &mut client,
            json!({"action":"visibility","show_adult":show,"private_libraries":[]}),
        );
        let reply = request(&mut client, json!({"action":"recent","browse":true}));
        let items = reply["items"].as_array().unwrap();
        assert_eq!(items.len(), 5);
        for item in items {
            assert_eq!(item["artwork"], true);
            assert_eq!(item["backdrop"], true);
            for tag in ["artworkTag", "thumbTag", "backdropTag"] {
                assert!(item[tag].is_string());
            }
        }
    }
    assert_eq!(calls.join().unwrap().len(), 4);
}

#[test]
fn private_roots_and_labels_do_not_reach_any_shelf_artwork_or_playback() {
    let libraries = page(vec![
        json!({"Id":format!("{:032x}",800),"Type":"CollectionFolder","Name":"Cinema","CollectionType":"movies"}),
        json!({"Id":format!("{:032x}",801),"Type":"CollectionFolder","Name":"Neutral name","CollectionType":"movies"}),
        json!({"Id":format!("{:032x}",802),"Type":"CollectionFolder","Name":"Adult","CollectionType":"movies"}),
        json!({"Id":format!("{:032x}",803),"Type":"UserView","Name":"All movies","CollectionType":"movies"}),
    ]);
    let mut entries = (1..=7).map(film).collect::<Vec<_>>();
    entries[0]["OfficialRating"] = json!("18+");
    entries[1]["OfficialRating"] = json!("R");
    entries[1]["Genres"] = json!(["Young Adult", "Drama"]);
    entries[2]["Tags"] = json!(["foo", " aDuLT "]);
    entries[3]["CustomRating"] = json!("xxx");
    entries[4]["Genres"] = json!(["XXX"]);
    entries[5]["OfficialRating"] = json!("Adult");
    entries[6]["Genres"] = json!(["Private only"]);
    entries[6]["ParentId"] = root(800)["Id"].clone();
    let response = page(entries);
    let mut replies = vec![
        body(LOGIN),
        libraries.clone(),
        response.clone(),
        ancestry(vec![root(800)]),
        ancestry(vec![root(800)]),
        ancestry(vec![root(801)]),
    ];
    replies.extend(vec![response.clone(); 4]);
    replies.push(libraries);
    let (address, calls) = serve(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    assert_eq!(request(&mut client, scope(false)), json!({}));
    for action in ["recent", "resume", "search", "movies"] {
        let mut payload = json!({"action":action,"browse":true});
        if action == "search" {
            payload["query"] = json!("film");
        }
        let reply = request(&mut client, payload);
        let items = reply["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["title"], "Film 1");
        assert_eq!(items[1]["title"], "Film 2");
    }
    let picks = request(
        &mut client,
        json!({"action":"discover","minutes":150,"sort":"shuffle"}),
    );
    assert_eq!(picks["items"].as_array().unwrap().len(), 2);
    assert_eq!(picks["genres"], json!(["Drama", "Young Adult"]));
    let hidden = film(7)["Id"].clone();
    for action in ["artwork", "backdrop", "play"] {
        assert!(request(&mut client, json!({"action":action,"id":hidden}))["error"].is_string());
    }
    assert_eq!(
        request(&mut client, json!({"action":"artworks","ids":[hidden]})),
        json!({"images":{}})
    );
    assert_eq!(request(&mut client, scope(true)), json!({}));
    assert_eq!(
        request(&mut client, json!({"action":"movies","browse":true}))["items"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    assert_eq!(request(&mut client, scope(false)), json!({}));
    assert!(request(&mut client, json!({"action":"play","id":hidden}))["error"].is_string());
    assert_eq!(
        request(&mut client, json!({"action":"discover"}))["items"],
        json!([])
    );
    let calls = calls.join().unwrap();
    assert!(calls[2].line.contains("CustomRating"));
    let checked = calls
        .iter()
        .filter(|r| r.line.contains("/Ancestors"))
        .collect::<Vec<_>>();
    assert_eq!(checked.len(), 3);
    for (call, item) in checked.iter().zip([1, 2, 7]) {
        assert!(call.line.contains(&format!("/Items/{item:032x}/Ancestors")));
        assert!(!call.line.contains("userId="));
    }
    assert!(calls.iter().all(|r| !r.line.contains("parentId=")));
}

#[test]
fn failed_visibility_reload_revokes_the_previous_grants() {
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![film(4)]),
        (500, vec![]),
        page(vec![film(4)]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    assert_eq!(request(&mut client, scope(true)), json!({}));
    let payload = json!({"action":"movies","browse":true});
    assert_eq!(
        request(&mut client, payload.clone())["items"][0]["title"],
        "Film 4"
    );
    assert!(request(&mut client, scope(false))["error"].is_string());
    assert_eq!(request(&mut client, payload)["items"], json!([]));
    assert!(
        request(
            &mut client,
            json!({"action":"visibility","show_adult":true,"private_libraries":["bad"]})
        )["error"]
            .is_string()
    );
    calls.join().unwrap();
}

#[test]
fn hidden_first_page_cannot_empty_recent_when_visible_titles_follow() {
    let mut private = film(1);
    private["Tags"] = json!(["XXX"]);
    let first = json!({"TotalRecordCount":37,"Items":vec![private;36]});
    let (address, calls) = serve(vec![
        body(LOGIN),
        body(&first.to_string()),
        page(vec![film(2)]),
        ancestry(vec![root(800)]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    assert_eq!(
        request(&mut client, json!({"action":"recent"}))["items"][0]["title"],
        "Film 2"
    );
    assert!(calls.join().unwrap()[2].line.contains("startIndex=36"));
}

#[test]
fn user_views_are_ordered_redacted_and_never_scanned_on_sign_in() {
    let mut music = root(11);
    music["Name"] = json!("Моя музыка");
    music["CollectionType"] = json!("music");
    music["Path"] = json!("private-path");
    music["UserData"] = json!({"Played":true});
    let virtual_view = json!({"Id":Uuid::from_u128(12),"Name":"All","Type":"UserView"});
    let mut duplicate = root(14);
    duplicate["Tags"] = json!(["XXX"]);
    let views = page(vec![
        music.clone(),
        virtual_view,
        root(801),
        root(13),
        music,
        root(14),
        duplicate,
    ]);
    let (address, calls) = serve(vec![body(LOGIN), views.clone(), views]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    for enabled in [false, true] {
        let mut payload = scope(enabled);
        payload["libraries"] = true.into();
        let reply = request(&mut client, payload);
        let Session::Ready(server) = &client.session else {
            panic!("login lost")
        };
        let policy = server.visibility().unwrap();
        assert_eq!(
            reply["libraries"].as_array().unwrap().len(),
            if enabled { 5 } else { 3 }
        );
        assert_eq!(
            policy.roots()[0],
            json!({
                "Id":format!("{:032x}",11), "Name":"Моя музыка", "Type":"CollectionFolder", "CollectionType":"music"
            })
        );
        assert_eq!(policy.roots()[1]["Name"], "All");
        assert!(policy.physical_root(&policy.roots()[0]));
        assert!(!policy.physical_root(&policy.roots()[1]));
        assert_eq!(policy.restricted(), !enabled);
        assert_eq!(policy.permits_child(&root(801)), enabled);
        if !enabled {
            assert_eq!(policy.roots()[2]["Id"], format!("{:032x}", 13));
            assert!(!policy.permits(&film(2)));
            policy.remember_child(&film(2), Uuid::from_u128(13));
            assert!(!policy.permits(&film(2)));
            let mut direct = film(2);
            direct["ParentId"] = root(13)["Id"].clone();
            policy.remember_child(&direct, Uuid::from_u128(13));
            assert!(policy.permits(&film(2)));
            let mut labelled = film(2);
            labelled["Tags"] = json!(["xxx"]);
            assert!(!policy.permits(&labelled));
        }
    }
    let log = calls.join().unwrap();
    assert!(log[1..].iter().all(|r| r.line.contains("/UserViews?")));
}

#[test]
fn history_and_lookup_share_proofs_until_visibility_changes() {
    let dir = tempfile::tempdir().unwrap();
    let login_data = json!({"User":{"Name":"Viewer","Id":Uuid::from_u128(9)},
        "ServerId":Uuid::from_u128(50),"AccessToken":"private-token"});
    let mut public = film(1);
    public["UserData"] = json!({"LastPlayedDate":"2026-01-01T00:00:00Z"});
    let mut private = film(2);
    private["UserData"] = public["UserData"].clone();
    // A DTO can refer to a physical parent even when its real root differs.
    private["ParentId"] = root(800)["Id"].clone();
    let views = page(vec![root(800), root(801)]);
    let (address, calls) = serve(vec![
        body(&login_data.to_string()),
        views.clone(),
        page(vec![public.clone(), private.clone(), film(3)]),
        ancestry(vec![root(800)]),
        ancestry(vec![root(801)]),
        page(vec![public.clone(), private]),
        views,
        page(vec![public]),
        ancestry(vec![root(801)]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = scope(false);
    settings["viewing"] = json!({"directory":dir.path()});
    request(&mut client, settings.clone());
    let lookup = json!({"action":"lookup","query":"film"});
    for action in [json!({"action":"history"}), lookup.clone()] {
        let reply = request(&mut client, action);
        assert_eq!(reply["items"].as_array().unwrap().len(), 1);
        assert_eq!(reply["items"][0]["title"], "Film 1");
    }
    request(&mut client, settings);
    assert_eq!(request(&mut client, lookup)["items"], json!([]));
    assert!(request(&mut client, json!({"action":"play","id":film(1)["Id"]}))["error"].is_string());
    let log = calls.join().unwrap();
    assert_eq!(
        log.iter().filter(|r| r.line.contains("/Ancestors")).count(),
        3
    );
    assert!(log[5].line.contains("searchTerm=film"));
    assert!(
        log[8]
            .line
            .contains(&format!("/Items/{:032x}/Ancestors", 1))
    );
}

#[test]
fn virtual_ambiguous_cyclic_and_denied_ancestry_cannot_authorize_a_title() {
    let virtual_view = json!({"Id":Uuid::from_u128(12),"Name":"All","Type":"UserView"});
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(800), root(801), virtual_view.clone()]),
        page((1..=4).map(film).collect()),
        ancestry(vec![virtual_view]),
        ancestry(vec![root(800), root(801)]),
        ancestry(vec![film(3), root(800)]),
        (404, vec![]),
        page(vec![film(5)]),
        (401, vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(&mut client, scope(false));
    let recent = json!({"action":"recent","browse":true});
    assert_eq!(request(&mut client, recent.clone())["items"], json!([]));
    let Session::Ready(server) = &client.session else {
        panic!("login lost")
    };
    let policy = server.visibility().unwrap();
    for id in 1..=4 {
        let mut reappeared = film(id);
        reappeared["ParentId"] = root(800)["Id"].clone();
        assert!(!policy.permits_child(&reappeared));
        policy.remember_child(&reappeared, Uuid::from_u128(800));
        assert!(!policy.permits(&reappeared));
    }
    assert_eq!(request(&mut client, recent)["expired"], true);
    assert_eq!(calls.join().unwrap().len(), 9);
}

#[test]
fn parallel_checks_are_bounded_and_cached_per_id() {
    let mut replies = vec![body(LOGIN), page(vec![root(800)])];
    replies.extend(vec![ancestry(vec![root(800)]); 72]);
    let (address, calls) = serve(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(&mut client, scope(false));
    let Session::Ready(server) = &client.session else {
        panic!("login lost")
    };
    let policy = server.visibility().unwrap();
    let mut rows = vec![film(1); 5];
    rows.extend((2..=75).map(film));
    policy.prepare(server, &rows).unwrap();
    assert!(policy.permits(&film(1)));
    assert!(policy.permits(&film(72)));
    assert!(!policy.permits(&film(73)));
    policy.prepare(server, &rows[..72]).unwrap();
    assert_eq!(calls.join().unwrap().len(), 74);
}

#[test]
fn guard_1667_movies_retry_absent_ancestry() {
    reopened("movies");
}

#[test]
fn guard_1667_history_retries_absent_ancestry() {
    reopened("history");
}

#[test]
fn guard_1667_title_retries_absent_ancestry() {
    reopened("play");
}

fn reopened(action: &str) {
    let dir = tempfile::tempdir().unwrap();
    let login_data = json!({"User":{"Name":"Viewer","Id":Uuid::from_u128(9)},
        "ServerId":Uuid::from_u128(50),"AccessToken":"private-token"});
    let mut row = film(1);
    row["UserData"] = json!({"LastPlayedDate":"2026-01-01T00:00:00Z"});
    let replies = [
        body(&login_data.to_string()),
        page(vec![root(800)]),
        page(vec![row.clone()]),
        (404, vec![]),
        page(vec![row.clone()]),
        ancestry(vec![root(800)]),
    ];
    let mut replies: Vec<_> = replies
        .into_iter()
        .map(|(status, body)| (status, body, ""))
        .collect();
    if action == "play" {
        replies.extend([(200, playback_info("cut"), ""), (206, vec![1], PROBE)]);
    }
    let (address, calls) = serve_with_headers(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = scope(false);
    settings["viewing"] = json!({"directory":dir.path()});
    request(&mut client, settings);
    let ask = match action {
        "play" => json!({"action":"play","lookup":true,"id":row["Id"]}),
        "movies" => json!({"action":"movies","browse":true}),
        _ => json!({"action":"history"}),
    };
    let first = request(&mut client, ask.clone());
    let second = request(&mut client, ask);
    if action == "play" {
        assert!(first["error"].is_string(), "{first}");
        assert!(second["stream"].is_string(), "{second}");
    } else {
        assert_eq!(first["items"], json!([]), "{first}");
        assert_eq!(second["items"][0]["title"], "Film 1", "{second}");
    }
    assert_eq!(
        calls
            .join()
            .unwrap()
            .iter()
            .filter(|r| r.line.contains("/Ancestors"))
            .count(),
        2
    );
}

/// Every answer comes in time, and all of them together would take too long.
#[test]
fn a_long_list_is_confirmed_in_parts() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    const TITLES: usize = 80;
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let (asked, over) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
    );
    let (count, end) = (Arc::clone(&asked), Arc::clone(&over));
    let host = std::thread::spawn(move || {
        for stream in listener.incoming() {
            if end.load(Ordering::SeqCst) {
                break;
            }
            let (mut stream, count) = (stream.unwrap(), Arc::clone(&count));
            std::thread::spawn(move || {
                let mut lines = BufReader::new(&stream).lines().map_while(Result::ok);
                let line = lines.next().unwrap_or_default();
                lines.take_while(|line| !line.is_empty()).for_each(drop);
                let path = line.split(' ').nth(1).unwrap_or_default();
                let reply = if path == "/Users/Me" {
                    json!({"Id":Uuid::from_u128(1),"Policy":{"EnableAllFolders":false}})
                } else {
                    count.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(100));
                    json!({"Id":path.trim_start_matches("/Items/")})
                };
                let reply = reply.to_string();
                let size = reply.len();
                // Whoever asked may have given up.
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{reply}"
                );
            });
        }
    });
    let mut server = Server::new(&format!("http://{address}")).unwrap();
    server.patience = Duration::from_secs(1);
    let policy = Visibility::default();
    let confirm = || {
        let before = asked.load(Ordering::SeqCst);
        let titles = (1..=TITLES as u128).map(Uuid::from_u128);
        let missing = policy.confirm_titles(&server, titles).unwrap();
        assert!(missing.is_empty(), "what was not asked in time is shown");
        asked.load(Ordering::SeqCst) - before
    };
    assert!(confirm() < TITLES);
    assert!(
        (0..60).any(|_| confirm() == 0),
        "what was answered is not asked again"
    );
    over.store(true, Ordering::SeqCst);
    drop(TcpStream::connect(address));
    host.join().unwrap();
}

#[test]
fn shelf_ancestry_groups_films_and_episodes_before_probing() {
    let library = root(800);
    let mut shows = root(801);
    shows["Name"] = json!("Shows");
    shows["CollectionType"] = json!("tvshows");
    let mut films = Vec::new();
    let mut episodes = Vec::new();
    let mut folders = HashMap::new();
    let id = |n| Uuid::from_u128(n).simple().to_string();
    for n in 1..=36 {
        let mut movie = film(n as u32);
        let folder = 100 + n;
        movie["ParentId"] = id(folder).into();
        folders.insert(
            id(folder),
            json!({"Id":id(folder),"ParentId":id(700),"Name":"Film folder","Type":"Folder"}),
        );
        films.push(movie);

        let season = 200 + (n - 1) / 3;
        let show = season + 100;
        episodes.push(
            json!({"Id":id(400+n),"ParentId":id(season),"SeriesId":id(show),
            "Name":format!("Episode {n}"),"Type":"Episode"}),
        );
        folders.insert(
            id(season),
            json!({"Id":id(season),"ParentId":id(show),"Name":"Season","Type":"Season"}),
        );
        folders.insert(
            id(show),
            json!({"Id":id(show),"ParentId":id(801),"Name":"Show","Type":"Series"}),
        );
    }
    let titles: HashMap<_, _> = films
        .iter()
        .chain(&episodes)
        .map(|row| (row["Id"].as_str().unwrap().to_owned(), row.clone()))
        .collect();
    let (url, calls) = serve_routed(move |path| {
        if path == "/UserViews?includeExternalContent=false" {
            return page(vec![library.clone(), shows.clone()]);
        }
        if let Some(ids) = path.strip_prefix("/Items?ids=") {
            return page(
                ids.split('&')
                    .next()
                    .unwrap()
                    .replace("%2C", ",")
                    .split(',')
                    .filter_map(|id| folders.get(id).cloned())
                    .collect(),
            );
        }
        if let Some(title) = path
            .strip_prefix("/Items/")
            .and_then(|path| path.strip_suffix("/Ancestors"))
        {
            let mut place = titles[title]["ParentId"].as_str().unwrap();
            let mut chain = Vec::new();
            while let Some(folder) = folders.get(place) {
                chain.push(folder.clone());
                place = folder["ParentId"].as_str().unwrap();
            }
            chain.push(if place == id(700) {
                library.clone()
            } else {
                shows.clone()
            });
            return ancestry(chain);
        }
        if path.starts_with("/UserItems/Resume?") {
            page(episodes.clone())
        } else {
            assert!(
                path.starts_with("/Items?") && path.contains("DateCreated"),
                "{path}"
            );
            page(films.clone())
        }
    });
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(
        &mut client,
        json!({"action":"visibility","show_adult":false,"private_libraries":[]}),
    );
    for action in ["recent", "resume", "recent", "resume"] {
        let reply = request(&mut client, json!({"action":action,"browse":true}));
        assert_eq!(reply["items"].as_array().unwrap().len(), 36);
    }
    request(&mut client, json!({"action":"logout"}));
    let calls = calls.join().unwrap();
    let requests: Vec<_> = calls
        .iter()
        .map(|call| {
            if call.contains("/Ancestors") {
                "proof"
            } else if call.starts_with("/Items?ids=") {
                "parents"
            } else if call.starts_with("/UserItems/Resume?") {
                "resume"
            } else if call.contains("DateCreated") {
                "recent"
            } else {
                "session"
            }
        })
        .collect();
    assert_eq!(
        requests,
        [
            "session", "session", "recent", "parents", "proof", "resume", "parents", "proof",
            "recent", "resume", "session"
        ]
    );
}

#[test]
fn a_failed_ancestry_probe_keeps_the_rest_of_the_shelf() {
    for status in [429, 503] {
        let library = root(800);
        let (address, calls) = serve(vec![
            body(LOGIN),
            page(vec![library.clone()]),
            page(vec![film(1), film(2), film(3)]),
            ancestry(vec![library.clone()]),
            (status, vec![]),
            ancestry(vec![library.clone()]),
            page(vec![film(1), film(2), film(3)]),
            ancestry(vec![library]),
        ]);
        let mut client = Jellyfin::default();
        login(&mut client, &address);
        request(
            &mut client,
            json!({"action":"visibility","show_adult":false,"private_libraries":[]}),
        );
        let recent = json!({"action":"recent"});
        let first = request(&mut client, recent.clone());
        let titles: Vec<_> = first["items"]
            .as_array()
            .expect("part of the shelf is still known")
            .iter()
            .map(|row| row["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["Film 1", "Film 3"]);
        assert_eq!(
            request(&mut client, recent)["items"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let calls = calls.join().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|r| r.line.contains("/Ancestors"))
                .count(),
            4
        );
    }
}

#[test]
fn a_slow_folder_cannot_use_the_whole_turn_or_erase_a_proven_title() {
    let (address, calls) = serve_routed(|path| {
        if path.starts_with("/UserViews") {
            page(vec![root(800)])
        } else if path.starts_with("/Items?") {
            page(vec![film(1), film(2)])
        } else {
            assert!(path.ends_with("/Ancestors"), "{path}");
            if path.contains(&format!("/Items/{:032x}/", 2)) {
                thread::sleep(Duration::from_millis(5500));
            }
            ancestry(vec![root(800)])
        }
    });
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","show_adult":false,"private_libraries":[]}),
    );
    in_turn(Duration::from_secs(10), || {
        let reply = request(&mut client, json!({"action":"recent"}));
        assert_eq!(reply["items"].as_array().unwrap().len(), 1);
        assert_eq!(reply["items"][0]["title"], "Film 1");
        assert!(!turn_is_over());
    });
    request(&mut client, json!({"action":"logout"}));
    assert_eq!(
        calls
            .join()
            .unwrap()
            .iter()
            .filter(|path| path.ends_with("/Ancestors"))
            .count(),
        2
    );
}

#[test]
fn an_expired_ancestry_probe_still_reports_expiration() {
    let library = root(800);
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(vec![library.clone()]),
        page(vec![film(1), film(2)]),
        ancestry(vec![library]),
        (401, vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    request(
        &mut client,
        json!({"action":"visibility","show_adult":false,"private_libraries":[]}),
    );
    assert_eq!(
        request(&mut client, json!({"action":"recent"}))["expired"],
        true
    );
    assert_eq!(calls.join().unwrap().len(), 5);
}
