use super::*;

mod ahead;
mod cancellation;
mod films;
mod missed;
mod policy;
mod posters;

fn account(user: u128) -> Vec<u8> {
    serde_json::to_vec(&json!({"User":{"Id":Uuid::from_u128(user),"Name":"Viewer"},
        "ServerId":Uuid::from_u128(801),"AccessToken":"private-token"}))
    .unwrap()
}

fn scope(dir: &tempfile::TempDir, private: bool) -> Value {
    json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":private})
}

fn movie() -> Value {
    json!({"Id":ID,"Name":"A Night at Sea","Type":"Movie","RunTimeTicks":72_000_000_000u64,
        "UserData": progress(3120)})
}

fn progress(position: u64) -> Value {
    json!({"ItemId":ID,"LastPlayedDate":"2026-01-01T00:00:00.1234567Z","PlaybackPositionTicks":position*10_000_000,
        "PlayCount":1,"Played":false,"IsFavorite":true})
}

fn original(editions: &[&str]) -> Vec<u8> {
    let sources = editions
        .iter()
        .map(|id| {
            json!({"Id":id, "Protocol":"File", "SupportsDirectPlay":true,
        "Container":"mkv", "RunTimeTicks":72_000_000_000u64, "Size":2_097_155})
        })
        .collect::<Vec<_>>();
    serde_json::to_vec(&json!({"MediaSources":sources})).unwrap()
}

fn page() -> Vec<u8> {
    serde_json::to_vec(&json!({"Items":[movie()]})).unwrap()
}

fn observe(stream: &Value, position: f64, stop: bool) -> Value {
    json!({"action":"observe","stream":stream,"position":position,"duration":7200.0,
        "playing":!stop,"stopped":stop,"finished":false})
}

#[test]
fn server_history_requires_an_actual_date_and_respects_account_and_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let mut undated = movie();
    undated["Id"] = Uuid::new_v4().to_string().into();
    undated["UserData"]["LastPlayedDate"] = Value::Null;
    let mut hidden = movie();
    hidden["Id"] = Uuid::new_v4().to_string().into();
    hidden["Tags"] = json!(["Adult"]);
    let rows = json!({"Items":[movie(),undated,hidden]});
    let (url, calls) = serve(vec![
        (200, account(1)),
        body(r#"{"Items":[]}"#),
        body(&rows.to_string()),
        body(VISIBLE_ANCESTRY),
        (204, vec![]),
        (200, account(2)),
        (200, page()),
    ]);
    let mut client = Jellyfin::default();
    let mut visible = scope(&dir, false);
    visible["show_adult"] = false.into();
    login(&mut client, &url);
    assert_eq!(request(&mut client, visible)["sync"], false);
    let first = request(&mut client, json!({"action":"history"}));
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    let row = &first["items"][0];
    assert_eq!(row["lastPlayed"], 1767225600u64);
    assert_eq!(row["position"], 3120.0);
    assert!(row.get("device").is_none());
    assert_eq!(row["remoteID"].as_str().unwrap().len(), 64);
    assert_eq!(
        request(&mut client, json!({"action":"consent","enabled":true}))["sync"],
        true
    );
    request(&mut client, json!({"action":"logout"}));
    assert_eq!(
        request(&mut client, json!({"action":"history"}))["expired"],
        true
    );
    login(&mut client, &url);
    assert_eq!(request(&mut client, scope(&dir, false))["sync"], false);
    let second = request(&mut client, json!({"action":"history"}));
    assert_ne!(second["items"][0]["remoteID"], row["remoteID"]);
    assert!(calls.join().unwrap()[2].line.contains("sortBy=DatePlayed"));
}

#[test]
fn private_session_hides_user_data_starts_at_zero_and_never_creates_a_profile_document() {
    let dir = tempfile::tempdir().unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, page(), ""),
        (200, original(&["edit"]), ""),
        (206, vec![0], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, true));
    assert!(request(&mut client, json!({"action":"history"}))["error"].is_string());
    assert_eq!(
        request(&mut client, json!({"action":"resume"}))["items"],
        json!([])
    );
    let reply = request(
        &mut client,
        json!({"action":"search","query":"sea","browse":true}),
    );
    let item = &reply["items"][0];
    assert_eq!(item["position"], 0.0);
    assert_eq!(item["progress"], 0.0);
    for field in ["lastPlayed", "favorite", "played"] {
        assert!(item.get(field).is_none());
    }
    let play = request(&mut client, json!({"action":"play","id":ID}));
    assert_eq!(play["canResume"], false);
    assert!(request(&mut client, observe(&play["stream"], 28.0, false))["error"].is_string());
    assert!(request(&mut client, json!({"action":"consent","enabled":true}))["error"].is_string());
    assert!(dir.path().read_dir().unwrap().next().is_none());
    assert!(
        calls.join().unwrap()[1]
            .line
            .contains("enableUserData=false")
    );
}

/// #1629: the content policy stays the one of the private session, with what it has opened.
#[test]
fn places_are_kept_again_after_a_private_session_without_a_new_policy() {
    let dir = tempfile::tempdir().unwrap();
    let mut unstarted = movie();
    unstarted["UserData"] = json!({});
    let page = || serde_json::to_vec(&json!({"Items":[unstarted]})).unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, page(), ""),
        (200, original(&["edit"]), ""),
        (206, vec![0], PROBE),
        (200, page(), ""),
        (200, original(&["edit"]), ""),
        (206, vec![0], PROBE),
        (200, page(), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let keep = json!({"action":"keepviewing","viewing":{"directory":dir.path()}});
    assert!(
        request(&mut client, keep.clone())["error"].is_string(),
        "no policy yet"
    );
    request(&mut client, scope(&dir, true));
    let search = json!({"action":"search","query":"sea","browse":true});
    request(&mut client, search);
    let private = request(&mut client, json!({"action":"play","id":ID}));

    let reply = request(&mut client, keep);
    assert_eq!(
        (&reply["viewing"], &reply["writable"]),
        (&json!(true), &json!(true))
    );
    // The film of the session is still none that a place is kept of.
    assert!(request(&mut client, observe(&private["stream"], 28.0, true))["error"].is_string());
    let place = |client: &mut Jellyfin| {
        let listed = request(client, json!({"action":"history"}));
        listed["home"]["continuing"][0]["position"].clone()
    };
    assert_eq!(place(&mut client), Value::Null);

    let public = request(&mut client, json!({"action":"play","id":ID}));
    request(&mut client, observe(&public["stream"], 400.0, false));
    let kept = request(&mut client, observe(&public["stream"], 410.0, true));
    assert!(kept["error"].is_null(), "{kept}");
    assert_eq!(place(&mut client), 410.0);
    calls.join().unwrap();
}

#[test]
fn home_promotes_a_local_direct_play_without_reporting_and_restores_server_order_on_clear() {
    let dir = tempfile::tempdir().unwrap();
    let mut other = movie();
    other["Id"] = Uuid::from_u128(78).to_string().into();
    other["Name"] = json!("Earlier");
    let mut unstarted = movie();
    unstarted["UserData"] = json!({});
    let rows = |items: Value| serde_json::to_vec(&json!({"Items":items})).unwrap();
    let history = rows(json!([other, unstarted]));
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows(json!([other])), ""),
        (200, rows(json!([unstarted])), ""),
        (200, original(&["cut"]), ""),
        (206, vec![0], PROBE),
        (200, history, ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    assert_eq!(request(&mut client, scope(&dir, false))["sync"], false);
    request(&mut client, json!({"action":"resume","browse":true}));
    request(&mut client, json!({"action":"recent","browse":true}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    request(&mut client, observe(&play["stream"], 400.0, false));
    request(&mut client, observe(&play["stream"], 410.0, true));
    let updated = request(&mut client, json!({"action":"history"}));
    let home = &updated["home"];
    assert_eq!(home["continuing"][0]["id"], ID);
    assert_eq!(home["continuing"][0]["position"], 410.0);
    assert_eq!(home["continuing"][1]["id"], other["Id"]);
    assert_eq!(home["recent"], json!([]));
    let cleared = request(&mut client, json!({"action":"clearviewing"}));
    assert_eq!(cleared["home"]["continuing"][0]["id"], other["Id"]);
    assert_eq!(cleared["home"]["recent"][0]["id"], ID);
    assert!(
        calls
            .join()
            .unwrap()
            .iter()
            .all(|c| !c.line.contains("Playing/"))
    );
}

#[test]
fn home_honours_native_dismissals_over_local_and_stale_server_progress_with_sync_off() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut config = scope(&dir, false);
    config["viewing"]["data_directory"] = json!(data.path());
    let mut short = movie();
    short["Id"] = Uuid::from_u128(2).to_string().into();
    short["UserData"]["LastPlayedDate"] = json!("2026-01-03T00:00:00Z");
    short["UserData"]["PlaybackPositionTicks"] = json!(396_000_000);
    let mut removed = movie();
    removed["Id"] = Uuid::from_u128(3).to_string().into();
    removed["UserData"]["LastPlayedDate"] = json!("2026-01-02T00:00:00Z");
    let mut older = movie();
    older["Id"] = Uuid::from_u128(4).to_string().into();
    let rows = json!({"Items":[movie(), short, removed, older]})
        .to_string()
        .into_bytes();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows.clone(), ""),
        (200, original(&["cut"]), ""),
        (206, vec![0], PROBE),
        (200, rows.clone(), ""),
        (204, vec![], ""),
        (200, account(1), ""),
        (200, rows.clone(), ""),
        (200, rows.clone(), ""),
        (200, rows.clone(), ""),
        (200, page(), ""),
        (200, rows, ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    assert_eq!(request(&mut client, config.clone())["sync"], false);
    let resume = json!({"action":"resume","browse":true});
    let history = json!({"action":"history"});
    request(&mut client, resume.clone());
    let play = request(&mut client, json!({"action":"play","id":ID}));
    request(&mut client, observe(&play["stream"], 3200.0, false));
    request(&mut client, observe(&play["stream"], 3210.0, true));
    let first = request(&mut client, history.clone());
    assert_eq!(first["items"][0]["device"], "Mac");
    assert_eq!(first["items"][0]["id"], ID);
    assert_eq!(first["items"][2]["id"], removed["Id"]);
    let mut native = crate::history::History::default();
    let save = |native: &crate::history::History| {
        std::fs::write(
            data.path().join("history.json"),
            serde_json::to_vec(native).unwrap(),
        )
        .unwrap();
    };
    let edit = |native: &mut crate::history::History, index: usize, hidden: bool| {
        let item = &first["items"][index];
        assert!(native.remote_dismissals.set_hidden(
            item["remoteID"].as_str().unwrap(),
            item["lastPlayed"].as_i64().unwrap(),
            index == 2,
            hidden,
        ));
    };
    edit(&mut native, 0, true);
    edit(&mut native, 2, true);
    save(&native);
    request(&mut client, json!({"action":"logout"}));
    login(&mut client, &url);
    assert_eq!(request(&mut client, config)["sync"], false);
    for action in [
        resume,
        json!({"action":"recent","browse":true}),
        history.clone(),
    ] {
        let reply = request(&mut client, action);
        let home = &reply["home"];
        assert_eq!(home["continuing"][0]["id"], short["Id"]);
        assert_eq!(home["continuing"][0]["position"], 39.6);
        assert_eq!(home["continuing"][1]["id"], older["Id"]);
        assert_eq!(home["continuing"].as_array().unwrap().len(), 2);
        assert_eq!(home["recent"], json!([]));
        assert!(!home.to_string().contains("remoteID"));
    }
    let search = request(
        &mut client,
        json!({"action":"search","query":"sea","browse":true}),
    );
    assert_eq!(search["items"][0]["id"], ID);
    edit(&mut native, 0, false);
    save(&native);
    let restored = request(&mut client, history);
    assert_eq!(restored["home"]["continuing"][0]["id"], ID);
    assert_eq!(restored["home"]["continuing"][0]["position"], 3210.0);
    assert!(
        calls
            .join()
            .unwrap()
            .iter()
            .all(|c| !c.line.contains("Playing/"))
    );
}

#[test]
fn home_hides_undated_episodes_by_series_until_a_newer_viewing_and_only_for_this_account() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = scope(&dir, false);
    config["viewing"]["data_directory"] = json!(dir.path());
    let mut episode = movie();
    episode["Type"] = json!("Episode");
    episode["SeriesId"] = json!(Uuid::from_u128(57));
    let rows = |item: &Value| json!({"Items":[item]}).to_string().into_bytes();
    let original = rows(&episode);
    episode["Id"] = json!(Uuid::from_u128(60));
    episode["UserData"]["LastPlayedDate"] = Value::Null;
    let undated = rows(&episode);
    episode["UserData"]["LastPlayedDate"] = json!("2026-01-01T00:00:01Z");
    let (url, calls) = serve(vec![
        (200, account(1)),
        (200, original.clone()),
        (200, undated.clone()),
        (200, undated),
        (200, rows(&episode)),
        (204, vec![]),
        (200, account(2)),
        (200, original),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, config.clone());
    let history = json!({"action":"history"});
    let first = request(&mut client, history.clone());
    let mut native = crate::history::History::default();
    let row = &first["items"][0];
    assert!(native.remote_dismissals.set_hidden(
        row["seriesID"].as_str().unwrap(),
        row["lastPlayed"].as_i64().unwrap(),
        false,
        true,
    ));
    std::fs::write(
        dir.path().join("history.json"),
        serde_json::to_vec(&native).unwrap(),
    )
    .unwrap();
    for action in ["resume", "recent"] {
        let reply = request(&mut client, json!({"action":action,"browse":true}));
        assert_eq!(reply["home"], json!({"continuing":[],"recent":[]}));
        assert!(reply["items"][0].get("seriesID").is_none());
        assert!(reply["items"][0].get("remoteID").is_none());
    }
    let newer = request(&mut client, history.clone());
    assert_eq!(newer["home"]["continuing"][0]["id"], episode["Id"]);
    request(&mut client, json!({"action":"logout"}));
    login(&mut client, &url);
    request(&mut client, config);
    let other = request(&mut client, history);
    assert_eq!(other["home"]["continuing"][0]["id"], ID);
    calls.join().unwrap();
}

#[test]
fn local_preview_survives_login_only_for_the_same_edit_without_storing_transport_or_titles() {
    let dir = tempfile::tempdir().unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, page(), ""),
        (200, original(&["edit"]), ""),
        (206, vec![0], PROBE),
        (204, vec![], ""),
        (200, account(1), ""),
        (200, page(), ""),
        (200, original(&["edit"]), ""),
        (206, vec![0], PROBE),
        (200, original(&["replaced"]), ""),
        (206, vec![0], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    let stream = &play["stream"];
    assert_eq!(play["resumeAt"], 3120.0);
    assert_eq!(
        request(&mut client, observe(stream, 170.0, false))["saved"],
        true
    );
    assert_eq!(
        request(&mut client, observe(stream, 180.0, true)),
        json!({"saved":true})
    );
    request(&mut client, json!({"action":"logout"}));
    let content = std::fs::read_to_string(
        dir.path()
            .read_dir()
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path(),
    )
    .unwrap();
    for secret in [
        "A Night at Sea",
        "okpjellyfin",
        "private-token",
        "Viewer",
        &url,
    ] {
        assert!(!content.contains(secret));
    }
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    let next = request(&mut client, json!({"action":"history"}));
    assert_eq!(next["items"][0]["position"], 3120.0);
    assert_eq!(next["items"][0]["previewFrom"], 180.0);
    assert_eq!(next["items"][0]["device"], "Mac");
    let again = request(&mut client, json!({"action":"play","id":ID}));
    assert_eq!(again["resumeAt"], 3120.0);
    let replaced = request(&mut client, json!({"action":"play","id":ID}));
    assert_eq!(replaced["resumeAt"], 0.0);
    assert!(request(&mut client, observe(stream, 500.0, true))["error"].is_string());
    assert!(
        !calls
            .join()
            .unwrap()
            .iter()
            .any(|c| c.line.contains("Playing/"))
    );
}

#[test]
fn finished_movie_updates_the_loaded_grid_without_replacing_the_page_or_reporting() {
    let dir = tempfile::tempdir().unwrap();
    let mut film = movie();
    film["ProductionYear"] = 2025.into();
    film["Genres"] = json!(["Drama"]);
    let grid = json!({"Items":[film],"TotalRecordCount":1});
    let (url, calls) = serve_with_headers(vec![
        (200, account(7), ""),
        (200, grid.to_string().into_bytes(), ""),
        (200, original(&["cut"]), ""),
        (206, vec![0], PROBE),
        (200, page(), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"movies","browse":true}));
    let filter = json!({"action":"discover","genre":"Drama","year":2025});
    assert_eq!(
        request(&mut client, filter.clone())["scopeCounts"]["started"],
        1
    );
    let play = request(&mut client, json!({"action":"play","id":ID}));
    request(&mut client, observe(&play["stream"], 7190.0, false));
    let mut stop = observe(&play["stream"], 7200.0, true);
    stop["finished"] = true.into();
    assert_eq!(request(&mut client, stop)["saved"], true);
    request(&mut client, json!({"action":"history"}));
    let grid = request(&mut client, filter.clone());
    let shown = &grid["items"][0];
    assert_eq!(shown["id"], ID);
    assert_eq!(shown["year"], 2025);
    assert_eq!(shown["played"], true);
    assert_eq!(shown["position"], 0.0);
    assert!(shown.get("remoteID").is_none());
    assert_eq!(grid["scopeCounts"]["started"], 0);
    request(&mut client, json!({"action":"clearviewing"}));
    let original = request(&mut client, filter);
    assert_eq!(original["items"][0]["played"], false);
    assert_eq!(original["items"][0]["position"], 3120.0);
    assert_eq!(calls.join().unwrap().len(), 5);
}

#[test]
fn a_tv_update_after_loading_mac_history_is_protected_at_play_and_stop() {
    let dir = tempfile::tempdir().unwrap();
    let mut earlier = movie();
    earlier["UserData"] = progress(900);
    let history = serde_json::to_vec(&json!({"Items":[earlier]})).unwrap();
    let edit = (200, original(&["edit"]), "");
    let mut tv = progress(3120);
    // Newer than the Mac checkpoint created by the test, independent of the
    // machine's local timezone or subsecond clock resolution.
    tv["LastPlayedDate"] = "2099-01-01T00:00:00Z".into();
    let stamp = (200, serde_json::to_vec(&tv).unwrap(), "");
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, history.clone(), ""),
        edit.clone(),
        (206, vec![0], PROBE),
        (200, history, ""),
        edit.clone(),
        (206, vec![0], PROBE),
        stamp.clone(),
        // The second reader continues normally. Only this reader should
        // consume the final PlaybackInfo, unchanged stamp and POST response.
        edit.clone(),
        (206, vec![0], PROBE),
        stamp.clone(),
        edit,
        stamp,
        (204, vec![], ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    let open = json!({"action":"play","id":ID});
    let initial = request(&mut client, open.clone());
    request(&mut client, observe(&initial["stream"], 950.0, false));
    request(&mut client, observe(&initial["stream"], 960.0, true));
    let page = request(&mut client, json!({"action":"history"}));
    assert_eq!(page["items"][0]["device"], "Mac");
    assert_eq!(page["items"][0]["position"], 960.0);
    request(&mut client, json!({"action":"consent","enabled":true}));
    let preview = request(&mut client, open.clone());
    let normal = request(&mut client, open);
    request(&mut client, observe(&preview["stream"], 170.0, false));
    let stop = request(&mut client, observe(&preview["stream"], 180.0, true));
    request(&mut client, observe(&normal["stream"], 3170.0, false));
    let continued = request(&mut client, observe(&normal["stream"], 3180.0, true));
    let log = calls.join().unwrap();
    let posts: Vec<_> = log.iter().filter(|r| r.line.contains("Playing/")).collect();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].body["PositionTicks"], 31_800_000_000u64);
    assert_eq!(preview["resumeAt"], 3120.0);
    assert_eq!(stop, json!({"saved":true}));
    assert_eq!(continued["reported"], true);
}

#[test]
fn a_replaced_single_original_cannot_report_against_an_earlier_editions_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, page(), ""),
        (200, original(&["old"]), ""),
        (206, vec![0], PROBE),
        (200, page(), ""),
        (200, original(&["replaced"]), ""),
        (206, vec![0], PROBE),
        (200, serde_json::to_vec(&progress(3120)).unwrap(), ""),
        (200, page(), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    let open = json!({"action":"play","id":ID});
    let old = request(&mut client, open.clone());
    request(&mut client, observe(&old["stream"], 3190.0, false));
    request(&mut client, observe(&old["stream"], 3200.0, true));
    let page = request(&mut client, json!({"action":"history"}));
    assert_eq!(page["items"][0]["device"], "Mac");
    request(&mut client, json!({"action":"consent","enabled":true}));
    let changed = request(&mut client, open);
    assert_eq!(changed["resumeAt"], 0.0);
    request(&mut client, observe(&changed["stream"], 170.0, false));
    let stop = request(&mut client, observe(&changed["stream"], 180.0, true));
    let after = request(&mut client, json!({"action":"history"}));
    assert_eq!(stop, json!({"saved":true}));
    assert_eq!(after["items"][0]["position"], 180.0);
    let log = calls.join().unwrap();
    assert!(log[7].line.contains("UserData"));
    assert!(log[8].line.contains("sortBy=DatePlayed"));
    assert!(!log.iter().any(|r| r.line.contains("Playing/")));
}

#[test]
fn sync_requires_consent_a_verified_original_and_unchanged_server_progress() {
    for outcome in ["send", "preview", "revoked", "other edit", "newer progress"] {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = (200, serde_json::to_vec(&progress(3120)).unwrap(), "");
        let info = (200, original(&["edit"]), "");
        let mut replies = vec![
            (200, account(1), ""),
            (200, page(), ""),
            info.clone(),
            (206, vec![0], PROBE),
            snapshot.clone(),
        ];
        match outcome {
            "send" => replies.extend([info, snapshot, (204, vec![], "")]),
            "other edit" => replies.push((200, original(&["new"]), "")),
            "newer progress" => replies.extend([
                info,
                (200, serde_json::to_vec(&progress(4900)).unwrap(), ""),
            ]),
            _ => {}
        }
        let (url, calls) = serve_with_headers(replies);
        let mut client = Jellyfin::default();
        login(&mut client, &url);
        request(&mut client, scope(&dir, false));
        request(&mut client, json!({"action":"history"}));
        request(&mut client, json!({"action":"consent","enabled":true}));
        let play = request(&mut client, json!({"action":"play","id":ID}));
        let stream = &play["stream"];
        let position = if outcome == "preview" { 178.0 } else { 3320.0 };
        assert_eq!(
            request(&mut client, observe(stream, position, false))["saved"],
            true
        );
        if outcome == "revoked" {
            request(&mut client, json!({"action":"consent","enabled":false}));
        }
        let result = request(&mut client, observe(stream, position + 1.0, true));
        assert_eq!(result["saved"], true, "{outcome}: {result}");
        assert_eq!(result["reported"] == true, outcome == "send");
        assert!(request(&mut client, observe(stream, position + 2.0, true))["error"].is_string());
        let log = calls.join().unwrap();
        if outcome == "send" {
            let last = log.last().unwrap();
            assert!(last.line.starts_with("POST /jf/Sessions/Playing/Stopped "));
            assert_eq!(last.body["ItemId"], ID);
            assert_eq!(last.body["MediaSourceId"], "edit");
            assert_eq!(last.body["PositionTicks"], 33_210_000_000u64);
        } else {
            assert!(!log.iter().any(|req| req.line.contains("Playing/")));
        }
    }
}

#[test]
fn queued_pins_outlive_search_but_a_changed_edit_cannot_autoplay() {
    for changed in [true, false] {
        let mut responses = vec![
            (200, LOGIN.as_bytes().to_vec(), ""),
            (200, page(), ""),
            (200, original(&["cut"]), ""),
            (200, br#"{"Items":[]}"#.to_vec(), ""),
            (200, original(&[if changed { "other" } else { "cut" }]), ""),
        ];
        if !changed {
            responses.push((206, vec![0], PROBE));
        }
        let (url, calls) = serve_with_headers(responses);
        let mut client = Jellyfin::default();
        login(&mut client, &url);
        request(&mut client, json!({"action":"lookup","query":"sea"}));
        let queued = request(&mut client, json!({"action":"enqueue","id":ID}));
        assert_eq!(queued["queued"][0]["id"], ID);
        assert!(queued.get("stream").is_none());
        request(&mut client, json!({"action":"lookup","query":"missing"}));
        assert!(client.catalogue.title(ID).is_err());
        let play = request(&mut client, json!({"action":"playqueued","id":ID}));
        if changed {
            assert!(play["error"].is_string());
            assert!(client.queue.next(ID).is_ok());
        } else {
            assert!(play["stream"].is_string());
            assert_eq!(play["queued"], json!([]));
            assert!(client.queue.next(ID).is_err());
        }
        let log = calls.join().unwrap();
        assert!(log[2].line.contains("PlaybackInfo"));
        assert!(log[3].line.contains("searchTerm=missing"));
        assert!(log[4].line.contains("PlaybackInfo"));
    }
}

#[test]
fn next_episode_is_an_explicit_choice_after_local_eof_without_remote_writes() {
    let dir = tempfile::tempdir().unwrap();
    let series = Uuid::from_u128(700);
    let next = Uuid::from_u128(903);
    let episode = |id: &str, number| {
        json!({
            "Id":id,"Name":format!("Episode {number}"),"Type":"Episode","SeriesId":series,
            "ParentIndexNumber":1,"IndexNumber":number,"RunTimeTicks":72_000_000_000u64,
        })
    };
    let current = episode(ID, 4);
    let mut watched = current.clone();
    watched["UserData"] = progress(3120);
    let row = serde_json::to_vec(&json!({"Items":[watched]})).unwrap();
    let episodes =
        serde_json::to_vec(&json!({"Items":[current,episode(&next.to_string(),5)]})).unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(9), ""),
        (200, row.clone(), ""),
        (200, original(&["cut"]), ""),
        (206, vec![0], PROBE),
        (200, row, ""),
        (200, episodes, ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"history"}));
    let following = json!({"action":"following","id":ID});
    assert!(request(&mut client, following.clone())["error"].is_string());
    let play = request(&mut client, json!({"action":"play","id":ID}));
    request(&mut client, observe(&play["stream"], 7190.0, false));
    let mut stop = observe(&play["stream"], 7200.0, true);
    stop["finished"] = true.into();
    assert_eq!(request(&mut client, stop)["saved"], true);
    let offer = request(&mut client, following);
    assert_eq!(offer["items"][0]["id"], next.to_string());
    assert_eq!(offer["items"][0]["nextEpisode"], true);
    assert_eq!(offer["items"][0]["episode"], 5);
    assert!(offer.get("stream").is_none());
    let log = calls.join().unwrap();
    assert!(log[5].line.contains(&format!("startItemId={ID}")));
    assert!(log[5].line.contains("limit=2"));
}

#[test]
fn home_links_only_the_confirmed_previous_address_and_keeps_newer_local_progress() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = scope(&dir, false);
    config["viewing"]["data_directory"] = json!(dir.path());
    let user = Uuid::from_u128(1);
    let server = Uuid::from_u128(801);
    let prior = "http://127.0.0.1:8096";
    let current = "https://movies.example.test";
    let key =
        |base: &str| crate::sha256sums::sha256_hex(format!("{base}\0{server}\0{user}").as_bytes());
    let old = key(prior);
    let new = key(current);
    let id = Uuid::parse_str(ID).unwrap();
    let other = Uuid::from_u128(78);
    let third = Uuid::from_u128(79);
    let mark = |item: Uuid, when: u64, position: f64| {
        json!({"item":item,"when":when,"position":position,"duration":7200.0,
               "finished":false,"preview":null,"revision":"cut"})
    };
    let path = |k: &str| dir.path().join(format!("jellyfin-viewing-v1-{k}.json"));
    let before = json!({"identity":old,"sync":true,"marks":[mark(id,1800000000,1272.0),
        mark(other,1799999998,170.0),mark(third,1799999997,190.0)]})
    .to_string();
    std::fs::write(path(&old), &before).unwrap();
    std::fs::write(
        path(&new),
        json!({"identity":new,"sync":false,
        "marks":[mark(other,1800000001,1955.0)]})
        .to_string(),
    )
    .unwrap();
    let mut native = crate::history::History::default();
    let old_dismissal = crate::sha256sums::sha256_hex(format!("{old}:{id}").as_bytes());
    assert!(
        native
            .remote_dismissals
            .set_hidden(&old_dismissal, 1800000000, false, true)
    );
    std::fs::write(
        dir.path().join("history.json"),
        serde_json::to_vec(&native).unwrap(),
    )
    .unwrap();
    let mut second = movie();
    second["Id"] = json!(other);
    second["UserData"] = json!({});
    let mut last = movie();
    last["Id"] = json!(third);
    last["UserData"] = json!({});
    let rows = json!({"Items":[movie(),second,last]})
        .to_string()
        .into_bytes();
    let (url, calls) = serve(vec![
        (200, account(1)),
        (200, page()),
        (200, page()),
        (200, rows.clone()),
        (200, rows),
        (200, page()),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let activate = |client: &mut Jellyfin, origin: &str, user| {
        client
            .viewing
            .authenticate(origin, &serde_json::from_slice(&account(user)).unwrap());
        request(client, config.clone())
    };
    let resume = json!({"action":"resume","browse":true});
    let history = json!({"action":"history"});
    assert_eq!(activate(&mut client, current, 1)["sync"], false);
    assert_eq!(
        request(&mut client, resume.clone())["home"]["continuing"][0]["id"],
        ID
    );
    let import = dir.path().join(format!("jellyfin-import-v1-{new}.json"));
    std::fs::write(&import, json!({"previous_origin":prior}).to_string()).unwrap();
    assert_eq!(activate(&mut client, current, 2)["sync"], false);
    assert!(import.exists());
    request(&mut client, scope(&dir, true));
    assert!(import.exists());
    assert_eq!(activate(&mut client, current, 1)["sync"], false);
    assert_eq!(
        request(&mut client, resume.clone())["home"]["continuing"],
        json!([])
    );
    let first = request(&mut client, history.clone());
    assert_eq!(first["home"]["continuing"][0]["position"], 1955.0);
    assert_eq!(first["home"]["continuing"][1]["position"], 190.0);
    assert_eq!(first["home"]["continuing"].as_array().unwrap().len(), 2);
    assert_eq!(first["items"][1]["remoteID"], old_dismissal);
    assert_eq!(std::fs::read_to_string(path(&old)).unwrap(), before);
    assert!(!import.exists());
    activate(&mut client, current, 1);
    assert_eq!(request(&mut client, history)["home"], first["home"]);
    request(&mut client, json!({"action":"clearviewing"}));
    activate(&mut client, current, 1);
    assert_eq!(
        request(&mut client, resume)["home"]["continuing"],
        json!([])
    );
    assert!(
        serde_json::from_slice::<Value>(&std::fs::read(path(&new)).unwrap()).unwrap()["marks"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(calls.join().unwrap().len(), 6);
}

#[test]
fn home_removes_and_restores_a_resume_only_title_without_a_server_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = scope(&dir, false);
    config["viewing"]["data_directory"] = json!(dir.path());
    let (url, calls) = serve(vec![(200, account(1)), (200, page())]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, config);
    let initial = request(&mut client, json!({"action":"resume","browse":true}));
    let top = &initial["home"]["continuing"][0];
    let key = top["dismissalKey"].as_str().unwrap();
    assert_eq!(top["dismissalDate"], 1767225600);
    let mut native = crate::history::History::default();
    for hide in [true, false] {
        assert!(
            native
                .remote_dismissals
                .set_hidden(key, 1767225600, false, hide)
        );
        std::fs::write(
            dir.path().join("history.json"),
            serde_json::to_vec(&native).unwrap(),
        )
        .unwrap();
        let home = request(&mut client, json!({"action":"home"}));
        assert_eq!(
            home["home"]["continuing"].as_array().unwrap().is_empty(),
            hide
        );
    }
    assert_eq!(calls.join().unwrap().len(), 2);
}

#[test]
fn home_saves_an_early_pause_before_the_periodic_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let mut unplayed = movie();
    unplayed["UserData"] = json!({});
    let rows = json!({"Items":[unplayed]}).to_string().into_bytes();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows.clone(), ""),
        (200, original(&["cut"]), ""),
        (206, vec![0], PROBE),
        (200, br#"{"Items":[]}"#.to_vec(), ""),
        (200, rows, ""),
        all_folders(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"recent","browse":true}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    request(&mut client, observe(&play["stream"], 0.0, false));
    let mut pause = observe(&play["stream"], 4.0, false);
    pause["playing"] = false.into();
    assert_eq!(request(&mut client, pause.clone())["saved"], true);
    assert!(request(&mut client, pause)["saved"].is_null());
    let latest = request(&mut client, json!({"action":"history"}));
    assert_eq!(latest["home"]["continuing"][0]["position"], 4.0);
    assert!(calls.join().unwrap()[5].line.contains("ids="));
}

/// Two editions, of which the server knows one place for both.
fn two_editions(user_data: Value) -> Vec<u8> {
    let mut film = movie();
    film["MediaSourceCount"] = 2.into();
    film["UserData"] = user_data;
    json!({"Items":[film]}).to_string().into_bytes()
}

fn never_reported(calls: thread::JoinHandle<Vec<Request>>) -> Vec<Request> {
    let calls = calls.join().unwrap();
    assert!(calls.iter().all(|call| !call.line.contains("Playing/")));
    calls
}

#[test]
fn a_film_with_several_editions_goes_on_in_the_one_that_was_played_here() {
    let dir = tempfile::tempdir().unwrap();
    let rows = two_editions(json!({}));
    let editions = original(&["cut-a", "cut-b"]);
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows.clone(), ""),
        (200, editions.clone(), ""),
        (206, vec![0], PROBE),
        (200, rows, ""),
        (200, editions.clone(), ""),
        (206, vec![0], PROBE),
        (200, editions, ""),
        (200, original(&["cut-a", "cut-c"]), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"recent","browse":true}));
    let play = request(
        &mut client,
        json!({"action":"play","id":ID,"version":"cut-b"}),
    );
    assert!(play.get("version").is_none());
    request(&mut client, observe(&play["stream"], 400.0, false));
    request(&mut client, observe(&play["stream"], 410.0, true));

    let home = request(&mut client, json!({"action":"history"}))["home"].clone();
    let row = &home["continuing"][0];
    assert_eq!(row["id"], ID);
    assert_eq!(row["position"], 410.0);
    assert_eq!(row["duration"], 7200.0);
    assert!(row["edition"].is_string());
    assert!(row.get("device").is_none() && row.get("remoteID").is_none());
    assert_eq!(home["recent"], json!([]));

    let go_on = json!({"action":"play","id":ID,"edition":row["edition"]});
    let again = request(&mut client, go_on.clone());
    assert_eq!(again["version"], "cut-b");
    assert_eq!(again["resumeAt"], 410.0);
    // Whoever does not name the edition still chooses one.
    let ask = request(&mut client, json!({"action":"play","id":ID}));
    assert_eq!(ask["versions"].as_array().unwrap().len(), 2);
    // The file was replaced. No other edition stands in for it.
    let gone = request(&mut client, go_on);
    assert!(gone.get("stream").is_none());
    assert_eq!(gone["versions"][1]["id"], "cut-c");
    let calls = never_reported(calls);
    assert!(calls[6].line.contains("mediaSourceId=cut-b"));
}

#[test]
fn a_place_only_the_server_knows_is_listed_without_an_edition() {
    let dir = tempfile::tempdir().unwrap();
    let mut undated = progress(600);
    undated["LastPlayedDate"] = Value::Null;
    let mut later = progress(3000);
    later["LastPlayedDate"] = json!("2099-01-01T00:00:00Z");
    let later = two_editions(later);
    let editions = original(&["cut-a", "cut-b"]);
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, two_editions(undated), ""),
        (200, editions.clone(), ""),
        (206, vec![0], PROBE),
        (200, later.clone(), ""),
        (200, later, ""),
        (200, editions.clone(), ""),
        (206, vec![0], PROBE),
        (200, editions, ""),
        (206, vec![0], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    let resume = json!({"action":"resume","browse":true});
    let shared = |reply: &Value, position: f64| {
        let rows = reply["home"]["continuing"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["position"], position);
        assert_eq!(rows[0]["multiple"], true);
        assert!(rows[0].get("edition").is_none());
    };
    shared(&request(&mut client, resume.clone()), 600.0);
    let version = |id: &str| json!({"action":"play","id":ID,"version":id});
    let play = request(&mut client, version("cut-b"));
    assert_eq!(play["resumeAt"], 0.0);
    assert_eq!(play["canResume"], false);
    request(&mut client, observe(&play["stream"], 400.0, false));
    request(&mut client, observe(&play["stream"], 410.0, true));

    // Watched elsewhere since: the newer mark may belong to either edition.
    request(&mut client, resume);
    shared(&request(&mut client, json!({"action":"history"})), 3000.0);
    assert_eq!(request(&mut client, version("cut-a"))["resumeAt"], 0.0);
    assert_eq!(request(&mut client, version("cut-b"))["resumeAt"], 410.0);
    never_reported(calls);
}

#[test]
fn a_film_with_several_editions_seen_to_the_end_here_has_no_place_on_home() {
    let dir = tempfile::tempdir().unwrap();
    let rows = two_editions(progress(600));
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows.clone(), ""),
        (200, rows.clone(), ""),
        (200, original(&["cut-a", "cut-b"]), ""),
        (206, vec![0], PROBE),
        (200, rows, ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"resume","browse":true}));
    request(&mut client, json!({"action":"recent","browse":true}));
    let play = request(
        &mut client,
        json!({"action":"play","id":ID,"version":"cut-a"}),
    );
    request(&mut client, observe(&play["stream"], 7100.0, false));
    let mut end = observe(&play["stream"], 7200.0, true);
    end["finished"] = true.into();
    request(&mut client, end);
    let home = request(&mut client, json!({"action":"history"}))["home"].clone();
    assert_eq!(home["continuing"], json!([]));
    assert_eq!(home["recent"][0]["id"], ID);
    assert_eq!(home["recent"][0]["played"], true);
    assert_eq!(home["recent"][0]["position"], 0.0);
    assert_eq!(home["recent"][0]["progress"], 0.0);
    assert!(home["recent"][0].get("edition").is_none());
    never_reported(calls);
}

fn all_folders() -> (u16, Vec<u8>, &'static str) {
    (
        200,
        json!({"Id":Uuid::from_u128(1),"Policy":{"EnableAllFolders":true}})
            .to_string()
            .into_bytes(),
        "",
    )
}

/// The one stream of a saved row, prepared and activated.
fn saved_film(client: &mut Jellyfin, profile: &Value) -> Value {
    let source = json!({"kind":"jellyfin","profile":profile,"item":ID,"edition":"edit"});
    let batch = request(
        client,
        json!({"action":"prepareplaylist","sources":[source]}),
    );
    request(
        client,
        json!({"action":"activateplaylist","batch":batch["playlistBatch"]}),
    );
    batch["playlistStreams"][0].clone()
}

#[test]
fn a_film_of_a_saved_row_keeps_its_place_once_it_plays() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let info: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = info["MediaSources"].clone();
    let rows = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows, ""),
        (503, vec![], ""),
        (429, vec![], ""),
        (200, original(&["edit"]), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let profile = request(&mut client, scope(&dir, false))["playlistProfile"].clone();
    let stream = saved_film(&mut client, &profile);

    // Buffering at first, shown paused, or stopped at once: nobody watched it yet. That is
    // no mistake, nothing is asked, and the shell may go on.
    let mut still = observe(&stream, 600.0, false);
    still["playing"] = false.into();
    assert_eq!(
        request(&mut client, still.clone()),
        json!({"watching":true})
    );
    assert_eq!(
        request(&mut client, observe(&stream, 600.0, true)),
        json!({"watching":false})
    );

    // The server is away for the first sample. The shell may go on.
    assert_eq!(
        request(&mut client, observe(&stream, 600.0, false))["watching"],
        true
    );
    // The viewer pauses before the server is back. The film was watched, so it is asked again.
    let busy = request(&mut client, still.clone());
    assert!(busy["error"].is_string(), "{busy}");
    assert_eq!(busy["watching"], true);
    assert_eq!(request(&mut client, still)["saved"], true);
    assert_eq!(
        request(&mut client, observe(&stream, 3000.0, true))["saved"],
        true
    );
    let kept: String = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap())
        .collect();
    assert!(kept.contains("3000"), "{kept}");

    let calls = calls.join().unwrap();
    assert_eq!(calls.len(), 5);
    assert!(
        calls[2..]
            .iter()
            .all(|call| call.line.contains("PlaybackInfo"))
    );
    assert!(
        calls
            .iter()
            .all(|call| !call.line.starts_with("POST /Sessions"))
    );
}

/// The hours of the account end while a saved film is paused. It plays all the same, because the
/// server gives the bytes to anybody.
#[test]
fn outside_the_hours_of_the_account_the_server_is_not_asked_every_second() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let info: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = info["MediaSources"].clone();
    let rows = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows, ""),
        (403, vec![], ""),
        (403, vec![], ""),
        (200, original(&["edit"]), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let profile = request(&mut client, scope(&dir, false))["playlistProfile"].clone();
    let stream = saved_film(&mut client, &profile);
    let rests = |client: &mut Jellyfin| {
        let (_, at) = client.out_of_hours.as_mut().unwrap();
        *at -= ASK_FOR_HOURS;
    };
    for asks_again in [false, true] {
        if asks_again {
            rests(&mut client);
        }
        for second in 0..5 {
            let at = 600.0 + f64::from(second);
            let reply = request(&mut client, observe(&stream, at, false));
            assert_eq!(reply["error"], Failure::AccountClosed.message(), "{reply}");
            assert_eq!(reply["watching"], true, "{reply}");
        }
    }
    // The end of the film does not wait, and the account is let in again.
    let stopped = request(&mut client, observe(&stream, 3000.0, true));
    assert_eq!(stopped["saved"], true, "{stopped}");
    assert_eq!(calls.join().unwrap().len(), 5);
}

#[test]
fn a_first_sample_that_does_not_play_costs_no_place() {
    for away in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut row = movie();
        let info: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
        row["MediaSources"] = info["MediaSources"].clone();
        let rows = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
        let mut answers = vec![(200, account(1), ""), (200, rows, "")];
        if away {
            answers.extend([(503, vec![], ""), (503, vec![], "")]);
        }
        answers.push((200, original(&["edit"]), ""));
        let (url, calls) = serve_with_headers(answers);
        let mut client = Jellyfin::default();
        login(&mut client, &url);
        let profile = request(&mut client, scope(&dir, false))["playlistProfile"].clone();
        let stream = saved_film(&mut client, &profile);
        if away {
            let missed = request(&mut client, observe(&stream, 600.0, false));
            assert_eq!(missed["watching"], true, "{missed}");
        }
        let mut buffers = observe(&stream, 601.0, false);
        buffers["playing"] = false.into();
        let buffers = request(&mut client, buffers);
        assert_eq!(buffers["watching"], true, "{buffers}");
        assert_eq!(buffers["error"].is_string(), away, "{buffers}");
        let plays = request(&mut client, observe(&stream, 602.0, false));
        assert_eq!(plays["saved"], true, "{plays}");
        calls.join().unwrap();
    }
}

#[test]
fn a_film_that_played_while_the_server_was_away_keeps_the_place_it_stopped_at() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let info: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = info["MediaSources"].clone();
    let rows = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows, ""),
        (503, vec![], ""),
        (200, original(&["edit"]), ""),
        (503, vec![], ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let profile = request(&mut client, scope(&dir, false))["playlistProfile"].clone();
    let stream = saved_film(&mut client, &profile);
    let away = request(&mut client, observe(&stream, 600.0, false));
    assert_eq!(away["watching"], true);
    let stopped = request(&mut client, observe(&stream, 1500.0, true));
    assert_eq!(stopped["saved"], true, "{stopped}");

    // Cleared while the server is away again: that film is not followed any more either.
    let away = request(&mut client, observe(&stream, 1600.0, false));
    assert_eq!(away["watching"], true);
    request(&mut client, json!({"action":"clearviewing"}));
    let later = request(&mut client, observe(&stream, 1700.0, false));
    assert!(later["error"].is_string(), "{later}");
    assert!(later["watching"].is_null());
    calls.join().unwrap();
}

#[test]
fn a_film_that_played_while_the_server_was_away_overwrites_nothing_there() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let info: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = info["MediaSources"].clone();
    let rows = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let there = serde_json::to_vec(&progress(3120)).unwrap(); // perhaps from a TV meanwhile
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows, ""),
        (503, vec![], ""),
        (200, original(&["edit"]), ""),
        (200, there, ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let profile = request(&mut client, scope(&dir, false))["playlistProfile"].clone();
    let consent = request(&mut client, json!({"action":"consent","enabled":true}));
    assert_eq!(consent["sync"], true);
    let stream = saved_film(&mut client, &profile);
    let away = request(&mut client, observe(&stream, 3100.0, false));
    assert_eq!(away["watching"], true);
    let stopped = request(&mut client, observe(&stream, 3110.0, true));
    assert_eq!(stopped["saved"], true, "{stopped}");
    assert!(stopped["reported"].is_null(), "{stopped}");
    assert_eq!(calls.join().unwrap().len(), 5);
}

#[test]
fn one_failed_request_does_not_end_the_sharing_of_a_film() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let info: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = info["MediaSources"].clone();
    let rows = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let there = serde_json::to_vec(&progress(3120)).unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows, ""),
        (503, vec![], ""),
        (200, original(&["edit"]), ""),
        (200, there.clone(), ""),
        (200, original(&["edit"]), ""),
        (200, there, ""),
        (204, vec![], ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let profile = request(&mut client, scope(&dir, false))["playlistProfile"].clone();
    request(&mut client, json!({"action":"consent","enabled":true}));
    let stream = saved_film(&mut client, &profile);
    let away = request(&mut client, observe(&stream, 3100.0, false));
    assert_eq!(away["watching"], true);
    // It buffers just then, or the viewer pauses.
    let mut still = observe(&stream, 3101.0, false);
    still["playing"] = false.into();
    let still = request(&mut client, still);
    assert_eq!(still["saved"], true, "{still}");
    request(&mut client, observe(&stream, 3102.0, false));
    let stopped = request(&mut client, observe(&stream, 3110.0, true));
    assert_eq!(stopped["reported"], true, "{stopped}");
    calls.join().unwrap();
}

#[test]
fn a_film_that_was_open_when_the_places_were_cleared_is_not_followed_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = movie();
    let info: Value = serde_json::from_slice(&original(&["edit"])).unwrap();
    row["MediaSources"] = info["MediaSources"].clone();
    let rows = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let (url, calls) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, rows, ""),
        (200, original(&["edit"]), ""),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let profile = request(&mut client, scope(&dir, false))["playlistProfile"].clone();
    let stream = saved_film(&mut client, &profile);
    request(&mut client, observe(&stream, 600.0, false));
    request(&mut client, json!({"action":"clearviewing"}));
    let later = request(&mut client, observe(&stream, 700.0, false));
    assert!(later["error"].is_string());
    assert!(later["saved"].is_null());
    // The core refuses it by itself. It did not ask a server that is gone by now.
    assert!(later["watching"].is_null());
    let mut paused = observe(&stream, 700.0, false);
    paused["playing"] = false.into();
    let paused = request(&mut client, paused);
    assert!(paused["error"].is_string(), "{paused}");
    assert!(paused["watching"].is_null());
    assert_eq!(paused["unknown"], true, "no failure of the history");
    calls.join().unwrap();
}

#[test]
fn a_song_of_a_saved_row_has_no_place_and_says_so_quietly() {
    let dir = tempfile::tempdir().unwrap();
    let row = json!({"Id":ID,"Name":"A Song","Type":"Audio","MediaSources":[
        {"Id":"edit","Protocol":"File","SupportsDirectPlay":true,"Container":"mp3"}]});
    let rows = serde_json::to_vec(&json!({"Items":[row]})).unwrap();
    let (url, calls) =
        serve_with_headers(vec![(200, account(1), ""), (200, rows, ""), all_folders()]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let profile = request(&mut client, scope(&dir, false))["playlistProfile"].clone();
    let stream = saved_film(&mut client, &profile);
    assert_eq!(
        request(&mut client, observe(&stream, 60.0, false)),
        json!({})
    );
    calls.join().unwrap();
}

#[test]
fn closed_local_history_does_not_trust_a_name_from_ids() {
    local_history(false, 404);
}

#[test]
fn review_1667_all_folders_needs_only_the_batched_answer() {
    local_history(true, 200);
}

#[test]
fn narrow_1667_an_unreachable_title_stays_in_history() {
    local_history(false, 503);
}

#[test]
fn narrow_1667_account_outage_keeps_history() {
    local_history(false, 502);
}

fn local_history(all: bool, status: u16) {
    let dir = tempfile::tempdir().unwrap();
    let mut replies = vec![
        (200, account(1), ""),
        (200, item_page(), ""),
        (200, original(&["cut"]), ""),
        (206, vec![0], PROBE),
        (200, br#"{"Items":[]}"#.to_vec(), ""),
        (200, page(), ""),
        (
            200,
            serde_json::to_vec(&json!({"Id":Uuid::from_u128(1),"Policy":{"EnableAllFolders":all}}))
                .unwrap(),
            "",
        ),
    ];
    if status == 502 {
        *replies.last_mut().unwrap() = (502, vec![], "");
    } else if !all {
        replies.push((status, vec![], ""));
    }
    let mut count = 0;
    let (url, calls) = serve_with_hook(replies, move |request| {
        count += 1;
        if count == 7 {
            assert!(request.line.contains("/Users/Me "), "{}", request.line);
        }
    });
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"recent","browse":true}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    assert_eq!(
        request(&mut client, observe(&play["stream"], 1200.0, false))["saved"],
        true
    );
    let reply = request(&mut client, json!({"action":"history"}));
    if status != 404 {
        assert_eq!(reply["items"][0]["id"], ID, "{reply}");
    } else {
        assert_eq!(reply["items"], json!([]), "{reply}");
        assert!(!reply.to_string().contains("Night at Sea"));
    }
    let calls = calls.join().unwrap();
    assert!(calls[6].line.contains("/Users/Me "));
    if !all && status != 502 {
        assert!(calls[7].line.contains(&format!("/Items/{ID} ")));
    }
}

#[test]
fn a_rate_limit_stops_checks_and_preserves_completed_answers() {
    let policy =
        body(&json!({"Id":Uuid::from_u128(1),"Policy":{"EnableAllFolders":false}}).to_string());
    let (url, calls) = serve(vec![
        (200, account(1)),
        policy.clone(),
        body(&json!({"Id":Uuid::from_u128(1)}).to_string()),
        (404, vec![]),
        (429, vec![]),
        policy,
        (503, vec![]),
        (404, vec![]),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let Session::Ready(server) = &client.session else {
        panic!("expected a session")
    };
    let visibility = server.visibility().unwrap();
    let missing = || {
        visibility
            .confirm_titles(server, (1..=4).map(Uuid::from_u128))
            .unwrap()
    };
    assert_eq!(
        missing(),
        std::collections::HashSet::from([Uuid::from_u128(2)])
    );
    assert_eq!(
        missing(),
        std::collections::HashSet::from([Uuid::from_u128(2), Uuid::from_u128(4)])
    );
    let calls = calls.join().unwrap();
    assert!(calls[5].line.contains("/Users/Me "));
    assert!(calls[6].line.contains(&format!("/Items/{:032x} ", 3)));
}

#[test]
fn continue_watching_cannot_play_a_history_title_in_a_hidden_folder() {
    let dir = tempfile::tempdir().unwrap();
    let mut film = movie();
    let folder = Uuid::from_u128(99);
    let library = Uuid::from_u128(100);
    film["ParentId"] = json!(folder);
    film["ImageTags"] = json!({"Primary":"hidden-cover"});
    let (url, calls) = serve_routed(move |path| {
        if path.starts_with("/UserViews") || path.starts_with("/UserItems/Resume?") {
            body(r#"{"Items":[]}"#)
        } else if path.contains("sortBy=DatePlayed") {
            body(&json!({"Items":[film]}).to_string())
        } else if path.ends_with("/Ancestors") {
            body(
                &json!([
                    {"Id":folder,"Name":"Trips","Type":"Folder","Tags":["Adult"]},
                    {"Id":library,"Name":"Films","Type":"CollectionFolder"}
                ])
                .to_string(),
            )
        } else {
            (404, Vec::new())
        }
    });
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let mut policy = scope(&dir, false);
    policy["show_adult"] = false.into();
    request(&mut client, policy);
    request(&mut client, json!({"action":"resume","browse":true}));
    let reply = request(&mut client, json!({"action":"history"}));
    assert_eq!(reply["items"], json!([]));
    assert_eq!(reply["home"]["continuing"], json!([]));
    for action in ["play", "artwork"] {
        assert!(request(&mut client, json!({"action":action,"id":ID}))["error"].is_string());
    }
    request(&mut client, json!({"action":"logout"}));
    assert!(
        calls
            .join()
            .unwrap()
            .iter()
            .all(|path| !path.ends_with("/PlaybackInfo"))
    );
}

#[test]
fn next_up_does_not_offer_an_episode_from_a_hidden_season() {
    assert_hidden_episode_offer(false);
}

#[test]
fn following_does_not_offer_an_episode_from_a_hidden_season() {
    assert_hidden_episode_offer(true);
}

fn assert_hidden_episode_offer(following: bool) {
    let dir = tempfile::tempdir().unwrap();
    let next = Uuid::from_u128(901).simple().to_string();
    let series = Uuid::from_u128(900).simple().to_string();
    let season = Uuid::from_u128(800).simple().to_string();
    let hidden_season = Uuid::from_u128(801).simple().to_string();
    let library = json!({"Id":Uuid::from_u128(99),"Name":"Series","Type":"CollectionFolder"});
    let mut anchor = movie();
    anchor["Type"] = json!("Episode");
    anchor["SeriesId"] = json!(series);
    anchor["ParentId"] = json!(season);
    anchor["UserData"]["Played"] = json!(!following);
    let successor = json!({"Id":next,"Type":"Episode","Name":"Hidden successor","SeriesId":series,
        "ParentId":hidden_season,"ImageTags":{"Primary":"hidden-cover"}});
    let successor_id = next.clone();
    let (address, calls) = serve_routed_with_headers(move |path| {
        let answer = if path.starts_with("/UserViews") {
            json!({"Items":[library]})
        } else if path.starts_with("/Shows/NextUp?") {
            json!({"Items":[successor]})
        } else if path.starts_with("/Shows/") && path.contains("/Episodes?") {
            json!({"Items":[anchor,successor]})
        } else if path == format!("/Items/{ID}/Ancestors") {
            json!([{"Id":season,"Name":"Season 1","Type":"Season"},library])
        } else if path == format!("/Items/{successor_id}/Ancestors") {
            json!([{"Id":hidden_season,"Name":"Season 2","Type":"Season","Tags":["Adult"]},library])
        } else if path.starts_with("/Videos/") {
            return (206, vec![0], PROBE);
        } else if path == format!("/Items/{ID}/PlaybackInfo") {
            return (200, original(&["cut"]), "");
        } else if path.starts_with("/Items?") {
            json!({"Items":[anchor]})
        } else {
            return (404, Vec::new(), "");
        };
        (200, serde_json::to_vec(&answer).unwrap(), "")
    });
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = scope(&dir, false);
    settings["show_adult"] = false.into();
    request(&mut client, settings);
    let history = request(&mut client, json!({"action":"history"}));
    assert_eq!(history["items"][0]["id"], ID);
    if following {
        let play = request(&mut client, json!({"action":"play","id":ID}));
        request(&mut client, observe(&play["stream"], 7190.0, false));
        let mut stop = observe(&play["stream"], 7200.0, true);
        stop["finished"] = true.into();
        assert_eq!(request(&mut client, stop)["saved"], true);
        let offer = request(&mut client, json!({"action":"following","id":ID}));
        assert_eq!(offer["items"], json!([]));
    } else {
        assert_eq!(history["items"].as_array().unwrap().len(), 1);
    }
    for action in ["play", "artwork"] {
        assert!(request(&mut client, json!({"action":action,"id":next}))["error"].is_string());
    }
    request(&mut client, json!({"action":"logout"}));
    assert!(
        calls
            .join()
            .unwrap()
            .iter()
            .any(|path| path == &format!("/Items/{next}/Ancestors"))
    );
}

#[test]
fn a_local_viewing_place_cannot_return_a_hidden_title_to_continue_watching() {
    let dir = tempfile::tempdir().unwrap();
    let mut film = movie();
    let folder = Uuid::from_u128(99);
    film["ParentId"] = json!(folder);
    let (address, calls) = serve_routed_with_headers(move |path| {
        let answer = if path.starts_with("/UserViews") || path.contains("sortBy=DatePlayed") {
            json!({"Items":[]})
        } else if path.ends_with("/Ancestors") {
            json!([{"Id":folder,"Name":"Adult","Type":"Folder"},
                {"Id":Uuid::from_u128(100),"Name":"Films","Type":"CollectionFolder"}])
        } else if path.starts_with("/Items?") {
            json!({"Items":[film]})
        } else if path.starts_with("/Videos/") {
            return (206, vec![0], PROBE);
        } else if path == format!("/Items/{ID}/PlaybackInfo") {
            return (200, original(&["cut"]), "");
        } else if path == "/Users/Me" {
            json!({"Id":Uuid::from_u128(21),"Policy":{"EnableAllFolders":true}})
        } else {
            return (404, Vec::new(), "");
        };
        (200, serde_json::to_vec(&answer).unwrap(), "")
    });
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    let mut settings = scope(&dir, false);
    request(&mut client, settings.clone());
    request(&mut client, json!({"action":"recent","browse":true}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    request(&mut client, observe(&play["stream"], 4000.0, false));
    assert_eq!(
        request(&mut client, observe(&play["stream"], 4000.0, true))["saved"],
        true
    );

    settings["show_adult"] = false.into();
    request(&mut client, settings);
    let reply = request(&mut client, json!({"action":"history"}));
    assert_eq!(reply["items"], json!([]));
    assert_eq!(reply["home"]["continuing"], json!([]));
    assert!(request(&mut client, json!({"action":"play","id":ID}))["error"].is_string());
    request(&mut client, json!({"action":"logout"}));
    let calls = calls.join().unwrap();
    assert!(
        calls
            .iter()
            .any(|path| path.starts_with(&format!("/Items?ids={ID}&")))
    );
    assert!(calls.iter().any(|path| path.ends_with("/Ancestors")));
    assert_eq!(
        calls
            .iter()
            .filter(|path| path.ends_with("/PlaybackInfo"))
            .count(),
        1
    );
}
