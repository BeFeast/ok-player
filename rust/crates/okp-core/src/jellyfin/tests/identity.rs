use super::*;
use std::fs;
use std::path::Path;

const RANGE: &str = "Content-Range: bytes 0-5/6\r\nETag: \"v1\"\r\n";

fn scope(dir: &tempfile::TempDir, private: bool) -> Value {
    json!({"action":"visibility","show_adult":true, "private_libraries":[],
        "viewing":{"directory":dir.path()},"private_session":private})
}

fn source() -> Value {
    json!({"Id":"edit","Protocol":"File","SupportsDirectPlay":true,"Container":"mkv",
        "Size":6,"RunTimeTicks":60_000_000_000u64,"ETag":"v1"})
}

fn verify(path: &Path, report: bool) -> Value {
    json!({"action":"verify","confirmed":true,"report":report,"path":path,"id":ID,
        "version":"edit","revision":direct::options::revision(&source(), false)})
}

fn stamp() -> Value {
    json!({"ItemId":ID,"PlaybackPositionTicks":31_200_000_000u64,"Played":false,
        "LastPlayedDate":"2026-01-01T00:00:00Z","PlayCount":1})
}

fn response(data: Value) -> (u16, Vec<u8>, &'static str) {
    (200, serde_json::to_vec(&data).unwrap(), "")
}

fn initial() -> Vec<(u16, Vec<u8>, &'static str)> {
    vec![
        response(json!({"User":{"Id":Uuid::from_u128(401),"Name":"Viewer"},
            "ServerId":Uuid::from_u128(402),"AccessToken":"private-token"})),
        response(json!({"Items":[{"Id":ID,"Type":"Movie","Name":"Test film",
            "RunTimeTicks":60_000_000_000u64,"UserData":stamp()}]})),
        response(json!({"MediaSources":[source()]})),
    ]
}

fn prepare(url: &str, dir: &tempfile::TempDir) -> Jellyfin {
    let mut client = Jellyfin::default();
    login(&mut client, url);
    request(&mut client, scope(dir, false));
    request(&mut client, json!({"action":"history"}));
    client
}

#[test]
fn exact_local_match_reports_only_with_both_permissions_and_never_sends_paths() {
    for (sync, report) in [(false, true), (true, false), (true, true)] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("confidential-filename.mkv");
        fs::write(&path, b"abcdef").unwrap();
        let mut replies = initial();
        let info = response(json!({"MediaSources":[source()]}));
        replies.extend([(206, b"abcdef".to_vec(), RANGE), info.clone()]);
        if sync && report {
            replies.extend([
                response(stamp()),
                info,
                response(stamp()),
                (204, vec![], ""),
            ]);
        }
        let (url, calls) = serve_with_headers(replies);
        let mut client = prepare(&url, &directory);
        if sync {
            request(&mut client, json!({"action":"consent","enabled":true}));
        }
        let progress = request(&mut client, verify(&path, report));
        assert_eq!(progress["total"], 6);
        assert_eq!(progress["checked"], 0);
        let finished = request(
            &mut client,
            json!({"action":"compare","ticket":progress["ticket"]}),
        );
        assert_eq!(finished["identical"], true, "{finished}");
        assert_eq!(finished["resumeAt"], 3120.0);
        assert!(
            finished["stream"]
                .as_str()
                .unwrap()
                .starts_with("okpverified://")
        );
        let mut observe = json!({"action":"observe","stream":finished["stream"],"position":3333,
            "duration":6000, "playing":true, "finished":false, "stopped":false});
        // Its file is looked at before every place, and may be on a drive that is gone.
        let first = client.places().ahead(observe.to_string().as_bytes());
        let first = first.unwrap();
        assert!(first["ask"].is_u64() && first["saved"].is_null(), "{first}");
        assert_eq!(request(&mut client, observe.clone())["saved"], true);
        observe["playing"] = false.into();
        observe["stopped"] = true.into();
        let stop = request(&mut client, observe);
        assert_eq!(stop["reported"] == true, sync && report);
        let log = calls.join().unwrap();
        assert_eq!(log[3].range, "bytes=0-5");
        assert_eq!(
            log.iter()
                .filter(|r| r.line.contains("Playing/Stopped"))
                .count(),
            usize::from(sync && report)
        );
        assert!(log.iter().all(|r| !r.line.contains("confidential-filename")
            && !r.body.to_string().contains("confidential-filename")));
    }
}

#[test]
fn no_proof_for_size_mismatch_changed_bytes_stale_ticket_or_replaced_edition() {
    for outcome in ["size", "cancel", "content", "revision", "private"] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.mkv");
        fs::write(&path, if outcome == "size" { "short" } else { "abcdef" }).unwrap();
        let mut replies = initial();
        if outcome == "content" {
            replies.push((206, b"abcxef".to_vec(), RANGE));
        }
        if outcome == "revision" {
            let mut changed = source();
            changed["ETag"] = "v2".into();
            replies.extend([
                (206, b"abcdef".to_vec(), RANGE),
                response(json!({"MediaSources":[changed]})),
            ]);
        }
        let (url, calls) = serve_with_headers(replies);
        let mut client = prepare(&url, &directory);
        let mut proposal = verify(&path, false);
        proposal["confirmed"] = false.into();
        assert!(request(&mut client, proposal)["error"].is_string());
        let start = request(&mut client, verify(&path, false));
        let result = if outcome == "size" {
            start
        } else {
            assert!(start["ticket"].is_string(), "{start}");
            if outcome == "cancel" {
                request(&mut client, json!({"action":"cancelcompare"}));
            }
            if outcome == "private" {
                request(&mut client, scope(&directory, true));
            }
            let advance = json!({"action":"compare","ticket":start["ticket"]});
            let result = request(&mut client, advance.clone());
            assert!(request(&mut client, advance)["error"].is_string());
            result
        };
        assert!(result["stream"].is_null() && result["resumeAt"].is_null());
        if matches!(outcome, "size" | "content") {
            assert_eq!(result["identical"], false);
        } else {
            assert!(result["error"].is_string(), "{result}");
        }
        assert!(
            !calls
                .join()
                .unwrap()
                .iter()
                .any(|r| r.line.contains("Playing/"))
        );
    }
}

#[test]
fn each_range_is_pinned_to_one_original_and_a_change_aborts_the_comparison() {
    const FIRST: &str = "Content-Range: bytes 0-4194303/4194305\r\nETag: \"A\"\r\n";
    const LAST: &str = "Content-Range: bytes 4194304-4194304/4194305\r\nETag: \"B\"\r\n";
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("test.mkv");
    fs::write(&path, vec![0; 4_194_305]).unwrap();
    let mut edition = source();
    edition["Size"] = 4_194_305.into();
    let mut replies = initial();
    replies[2] = response(json!({"MediaSources":[edition]}));
    replies.extend([(206, vec![0; 4_194_304], FIRST), (206, vec![0], LAST)]);
    let (url, calls) = serve_with_headers(replies);
    let mut client = prepare(&url, &directory);
    let mut proposal = verify(&path, true);
    proposal["revision"] = direct::options::revision(&edition, false).into();
    let start = request(&mut client, proposal);
    let step = json!({"action":"compare","ticket":start["ticket"]});
    let progress = request(&mut client, step.clone());
    assert_eq!(progress["checked"], 4_194_304);
    assert!(progress.get("stream").is_none());
    let rejection = request(&mut client, step);
    assert!(rejection["error"].is_string());
    assert!(rejection.get("stream").is_none());
    let requests = calls.join().unwrap();
    assert_eq!(requests[4].validator, "\"A\"");
    assert_eq!(requests[4].range, "bytes=4194304-4194304");
}

/// The film plays from its verified copy, and the policy changes as the Mac app does it. `allowed`:
/// the new one lists it. `cleared`: the viewer clears the history while the policy is on its way.
fn copy_over_a_policy(allowed: bool, cleared: bool) -> (Value, usize) {
    let directory = tempfile::tempdir().unwrap();
    let films = tempfile::tempdir().unwrap();
    let path = films.path().join("copy.mkv");
    fs::write(&path, b"abcdef").unwrap();
    let mut replies = initial();
    let listed = replies[1].clone();
    let info = replies[2].clone();
    replies.extend([
        (206, b"abcdef".to_vec(), RANGE),
        info.clone(),
        response(stamp()),
        response(json!({"Items":[]})), // the libraries, for the policy
    ]);
    if !cleared {
        replies.push(if allowed {
            listed
        } else {
            response(json!({"Items":[]}))
        });
    }
    if allowed && !cleared {
        replies.extend([info, response(stamp()), (204, vec![], "")]);
    }
    replies.push((204, vec![], "")); // the sign-out
    let folder = directory.path().to_owned();
    let (url, calls) = serve_with_hook(replies, move |call| {
        if cleared && call.line.contains("/UserViews") {
            let event = json!({"event":"cleared","directory":folder,"streams":[],"signed_in":true});
            assert!(film_event(event.to_string().as_bytes()));
        }
    });
    let mut client = prepare(&url, &directory);
    let reports = client.report_cancellation();
    request(&mut client, json!({"action":"consent","enabled":true}));
    let start = request(&mut client, verify(&path, true));
    let compare = json!({"action":"compare","ticket":start["ticket"]});
    let copy = request(&mut client, compare);
    let sample = |position: f64, stopped: bool| {
        json!({"action":"observe","stream":copy["stream"],"position":position,"duration":6000.0,
            "playing":!stopped,"stopped":stopped,"finished":false})
    };
    assert_eq!(request(&mut client, sample(3333.0, false))["saved"], true);
    reports.cancel();
    let mut hidden = scope(&directory, false);
    hidden["show_adult"] = false.into();
    request(&mut client, hidden);
    let stop = request(&mut client, sample(4000.0, true));
    request(&mut client, json!({"action":"logout"}));
    let log = calls.join().unwrap();
    let posts = log.iter().filter(|r| r.line.contains("Playing/Stopped"));
    (stop, posts.count())
}

#[test]
fn a_verified_copy_goes_on_only_under_a_policy_that_allows_its_film() {
    let (stop, posts) = copy_over_a_policy(true, false);
    assert_eq!(stop, json!({"saved":true,"reported":true}));
    assert_eq!(posts, 1);
    for (allowed, cleared) in [(false, false), (true, true)] {
        let (stop, posts) = copy_over_a_policy(allowed, cleared);
        assert_eq!(stop["unknown"], true, "{stop}");
        assert_eq!(posts, 0);
    }
}

#[test]
fn server_failure_falls_back_only_to_the_proven_file_and_its_own_mark() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("verified.mkv");
    fs::write(&path, b"abcdef").unwrap();
    let mut replies = initial();
    let catalogue = replies[1].clone();
    let info = replies[2].clone();
    replies.extend([
        (206, b"abcdef".to_vec(), RANGE),
        info,
        catalogue,
        (503, vec![], ""),
        (503, vec![], ""),
    ]);
    let (url, calls) = serve_with_headers(replies);
    let mut client = prepare(&url, &directory);
    let start = request(&mut client, verify(&path, false));
    let grant = request(
        &mut client,
        json!({"action":"compare","ticket":start["ticket"]}),
    );
    let sample = json!({"action":"observe","stream":grant["stream"],"position":3666.0,
        "duration":6000.0,"playing":true,"stopped":false,"finished":false});
    assert_eq!(request(&mut client, sample)["saved"], true);
    let page = request(&mut client, json!({"action":"history"}));
    assert_eq!(page["items"][0]["verifiedPath"], path.to_str().unwrap());
    let open = json!({"action":"play","id":ID,"allow_copy":true});
    let result = request(&mut client, open.clone());
    assert_eq!(result["verifiedPath"], path.to_str().unwrap());
    assert_eq!(result["resumeAt"], 3666.0);
    fs::write(&path, b"new cut").unwrap();
    let result = request(&mut client, open);
    assert!(result["verifiedPath"].is_null());
    assert!(result["error"].is_string());
    calls.join().unwrap();
}
