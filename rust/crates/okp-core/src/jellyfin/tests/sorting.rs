//! Library and Music album orders are server-side `/Items` parameters. These
//! tests read the query the mock server received, not the client source.
use super::*;
use std::collections::HashMap;

fn hex(n: u128) -> String {
    format!("{n:032x}")
}

fn row(parent: u128, n: u128, name: &str, kind: &str) -> Value {
    json!({"Id":hex(n),"Name":name,"Type":kind,"ParentId":hex(parent)})
}

fn root(n: u128, name: &str, collection: &str) -> Value {
    json!({"Id":hex(n),"Name":name,"Type":"CollectionFolder","CollectionType":collection})
}

fn page(rows: Vec<Value>, start: usize, total: usize) -> (u16, Vec<u8>) {
    body(&json!({"Items":rows,"StartIndex":start,"TotalRecordCount":total}).to_string())
}

fn configure(client: &mut Jellyfin, private: bool) -> Value {
    request(
        client,
        json!({"action":"visibility","libraries":true,"private_session":private,
            "show_adult":false,"private_libraries":[]}),
    )
}

fn children(client: &mut Jellyfin, root: u128, parent: u128, offset: u32, sort: &str) -> Value {
    let mut payload = json!({"action":"children","root":hex(root),"parent":hex(parent),
        "offset":offset});
    if !sort.is_empty() {
        payload["sort"] = sort.into();
    }
    request(client, payload)
}

fn music(client: &mut Jellyfin, root: u128, parent: u128, offset: u32, sort: &str) -> Value {
    let mut payload = json!({"action":"children","music":true,"root":hex(root),
        "parent":hex(parent),"offset":offset});
    if !sort.is_empty() {
        payload["sort"] = sort.into();
    }
    request(client, payload)
}

/// Decode the query string of a recorded request line.
fn query(line: &str) -> HashMap<String, String> {
    let target = line.split(' ').nth(1).unwrap_or_default();
    let (_, raw) = target.split_once('?').unwrap_or_default();
    let decode = |text: &str| {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'%' if i + 2 < bytes.len() => {
                    let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                    out.push(u8::from_str_radix(hex, 16).unwrap());
                    i += 3;
                }
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                byte => {
                    out.push(byte);
                    i += 1;
                }
            }
        }
        String::from_utf8(out).unwrap()
    };
    raw.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect()
}

fn order(line: &str) -> (String, String) {
    let params = query(line);
    (
        params.get("sortBy").cloned().unwrap_or_default(),
        params.get("sortOrder").cloned().unwrap_or_default(),
    )
}

fn titles(reply: &Value) -> Vec<String> {
    reply["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"))
        .iter()
        .map(|e| e["title"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn every_music_album_order_sends_its_exact_server_sort() {
    let modes = [
        (
            "",
            "AlbumArtist,ProductionYear,SortName",
            "Ascending,Ascending,Ascending",
        ),
        (
            "album_artist_year",
            "AlbumArtist,ProductionYear,SortName",
            "Ascending,Ascending,Ascending",
        ),
        (
            "album_artist_newest",
            "AlbumArtist,ProductionYear,SortName",
            "Ascending,Descending,Ascending",
        ),
        (
            "album_artist_title",
            "AlbumArtist,SortName",
            "Ascending,Ascending",
        ),
        ("title", "SortName", "Ascending"),
        ("year", "ProductionYear,SortName", "Descending,Ascending"),
        ("date_added", "DateCreated,SortName", "Descending,Ascending"),
    ];
    let mut replies = vec![body(LOGIN), page(vec![root(1, "Records", "music")], 0, 1)];
    for _ in modes {
        replies.push(page(vec![row(1, 5, "Dawn", "MusicAlbum")], 0, 1));
    }
    let (url, calls) = serve(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    configure(&mut client, false);
    for (mode, _, _) in modes {
        let reply = music(&mut client, 1, 1, 0, mode);
        assert_eq!(titles(&reply), ["Dawn"], "{mode}");
        assert_eq!(reply["sortable"], true, "{mode}");
    }
    assert!(music(&mut client, 1, 1, 0, "shuffle")["error"].is_string());
    let calls = calls.join().unwrap();
    assert_eq!(calls.len(), 2 + modes.len());
    for ((mode, by, direction), call) in modes.iter().zip(&calls[2..]) {
        assert_eq!(
            order(&call.line),
            (by.to_string(), direction.to_string()),
            "{mode}"
        );
        let params = query(&call.line);
        assert_eq!(params["includeItemTypes"], "MusicAlbum");
        assert_eq!(params["startIndex"], "0");
    }
}

#[test]
fn directory_orders_are_server_side_and_never_reorder_a_season_or_playlist() {
    let (url, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Shows", "tvshows")], 0, 1),
        page(vec![row(1, 5, "Alpha", "Series")], 0, 1),
        page(vec![row(1, 5, "Alpha", "Series")], 0, 1),
        page(vec![row(1, 5, "Alpha", "Series")], 0, 1),
        page(vec![row(1, 5, "Alpha", "Series")], 0, 1),
        page(
            vec![
                row(5, 7, "Season 2", "Season"),
                row(5, 6, "Season 1", "Season"),
            ],
            0,
            2,
        ),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    configure(&mut client, false);
    for mode in ["", "title", "date_added", "year"] {
        let reply = children(&mut client, 1, 1, 0, mode);
        assert_eq!(titles(&reply), ["Alpha"], "{mode}");
        assert_eq!(reply["sortable"], true);
    }
    // Album-artist modes belong to a Music library and never reach the server.
    for mode in [
        "album_artist_year",
        "album_artist_newest",
        "album_artist_title",
    ] {
        assert!(children(&mut client, 1, 1, 0, mode)["error"].is_string());
    }
    let seasons = children(&mut client, 1, 5, 0, "title");
    assert_eq!(titles(&seasons), ["Season 2", "Season 1"]);
    assert_eq!(seasons["sortable"], false);
    let calls = calls.join().unwrap();
    assert_eq!(calls.len(), 7);
    assert_eq!(order(&calls[2].line), (String::new(), String::new()));
    assert_eq!(
        order(&calls[3].line),
        ("SortName".into(), "Ascending".into())
    );
    assert_eq!(
        order(&calls[4].line),
        ("DateCreated,SortName".into(), "Descending,Ascending".into())
    );
    assert_eq!(
        order(&calls[5].line),
        (
            "ProductionYear,SortName".into(),
            "Descending,Ascending".into()
        )
    );
    assert_eq!(order(&calls[6].line), (String::new(), String::new()));
}

#[test]
fn albums_across_two_pages_keep_the_global_server_order() {
    // The server's order is deliberately not alphabetical by title.
    let albums = (0..40u128)
        .map(|n| row(1, 100 + n, &format!("Album {:02}", 39 - n), "MusicAlbum"))
        .collect::<Vec<_>>();
    let (url, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Records", "music")], 0, 1),
        page(albums[..36].to_vec(), 0, 40),
        page(albums[36..].to_vec(), 36, 40),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    configure(&mut client, false);
    let first = music(&mut client, 1, 1, 0, "album_artist_newest");
    assert_eq!(first["nextOffset"], 36);
    let second = music(&mut client, 1, 1, 36, "album_artist_newest");
    assert!(second["nextOffset"].is_null());
    let mut seen = titles(&first);
    seen.extend(titles(&second));
    let expected = (0..40)
        .map(|n| format!("Album {:02}", 39 - n))
        .collect::<Vec<_>>();
    assert_eq!(seen, expected);
    let calls = calls.join().unwrap();
    assert_eq!(calls.len(), 4);
    for call in &calls[2..] {
        assert_eq!(
            order(&call.line),
            (
                "AlbumArtist,ProductionYear,SortName".into(),
                "Ascending,Descending,Ascending".into()
            )
        );
        assert_eq!(query(&call.line)["limit"], "36");
    }
    assert_eq!(query(&calls[3].line)["startIndex"], "36");
}

#[test]
fn switching_order_mid_load_refuses_the_replaced_cursor() {
    let first = (0..36u128)
        .map(|n| row(1, 100 + n, &format!("T{n:02}"), "MusicAlbum"))
        .collect::<Vec<_>>();
    let newer = (0..36u128)
        .map(|n| row(1, 200 + n, &format!("Y{n:02}"), "MusicAlbum"))
        .collect::<Vec<_>>();
    let (url, calls) = serve(vec![
        body(LOGIN),
        page(vec![root(1, "Records", "music")], 0, 1),
        page(first, 0, 40),
        page(newer, 0, 40),
        page(vec![row(1, 300, "Y36", "MusicAlbum")], 36, 37),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    configure(&mut client, false);
    assert_eq!(music(&mut client, 1, 1, 0, "title")["nextOffset"], 36);
    // The listener picks another order before the second title page.
    assert_eq!(music(&mut client, 1, 1, 0, "year")["nextOffset"], 36);
    // The stale title page cannot extend the year list, even at the same offset.
    assert!(music(&mut client, 1, 1, 36, "title")["error"].is_string());
    assert!(music(&mut client, 1, 1, 36, "")["error"].is_string());
    let tail = music(&mut client, 1, 1, 36, "year");
    assert_eq!(titles(&tail), ["Y36"]);
    assert!(tail["nextOffset"].is_null());
    let calls = calls.join().unwrap();
    assert_eq!(calls.len(), 5);
    assert_eq!(order(&calls[2].line).0, "SortName");
    for call in &calls[3..] {
        assert_eq!(order(&call.line).0, "ProductionYear,SortName");
    }
    assert_eq!(query(&calls[4].line)["startIndex"], "36");
}

#[test]
fn album_tracks_keep_disc_and_track_order_under_every_album_order() {
    let song = |n: u128, disc: u32, number: u32, name: &str| {
        let mut song = row(5, n, name, "Audio");
        song["ParentIndexNumber"] = disc.into();
        song["IndexNumber"] = number.into();
        song["AlbumId"] = hex(5).into();
        song
    };
    let tracks = || {
        page(
            vec![
                song(13, 2, 1, "Coda"),
                song(12, 1, 2, "Aria"),
                song(11, 1, 1, "Bolero"),
            ],
            0,
            3,
        )
    };
    let modes = ["album_artist_newest", "title", "year", "date_added"];
    let mut replies = vec![body(LOGIN), page(vec![root(1, "Records", "music")], 0, 1)];
    for _ in modes {
        replies.push(page(vec![row(1, 5, "Double", "MusicAlbum")], 0, 1));
        replies.push(tracks());
    }
    let (url, calls) = serve(replies);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    configure(&mut client, false);
    for mode in modes {
        assert_eq!(titles(&music(&mut client, 1, 1, 0, mode)), ["Double"]);
        // Even a shell that forwards the grid order gets Disc -> Track.
        let album = music(&mut client, 1, 5, 0, mode);
        assert_eq!(titles(&album), ["Bolero", "Aria", "Coda"], "{mode}");
        assert_eq!(album["sortable"], false);
    }
    let calls = calls.join().unwrap();
    for (n, mode) in modes.iter().enumerate() {
        let call = &calls[3 + 2 * n];
        assert_eq!(
            order(&call.line),
            (
                "ParentIndexNumber,IndexNumber,SortName".into(),
                "Ascending".into()
            ),
            "{mode}"
        );
        assert_eq!(query(&call.line)["includeItemTypes"], "Audio");
    }
}

#[test]
fn preference_profile_is_per_account_and_absent_in_a_private_session() {
    let login_as = |user: u128| {
        body(
            &json!({"User":{"Name":"Viewer","Id":Uuid::from_u128(user)},
                "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"})
            .to_string(),
        )
    };
    let roots = || page(vec![root(1, "Records", "music")], 0, 1);
    let (first_url, first_calls) = serve(vec![login_as(31), roots(), roots(), roots()]);
    let (second_url, second_calls) = serve(vec![login_as(32), roots()]);
    let mut client = Jellyfin::default();
    login(&mut client, &first_url);
    let regular = configure(&mut client, false)["preferenceProfile"].clone();
    assert!(regular.as_str().is_some_and(|key| key.len() == 64));
    assert!(
        !regular
            .to_string()
            .contains(&Uuid::from_u128(31).simple().to_string())
    );
    assert!(configure(&mut client, true)["preferenceProfile"].is_null());
    assert_eq!(configure(&mut client, false)["preferenceProfile"], regular);
    let mut other = Jellyfin::default();
    login(&mut other, &second_url);
    let second = configure(&mut other, false)["preferenceProfile"].clone();
    assert!(second.is_string());
    assert_ne!(regular, second);
    first_calls.join().unwrap();
    second_calls.join().unwrap();
}
