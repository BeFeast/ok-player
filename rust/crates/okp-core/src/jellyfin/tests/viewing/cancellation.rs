use super::*;
use std::fs;

#[test]
fn cancelling_while_the_server_revalidates_a_stop_prevents_the_post() {
    for cancel_at in ["/PlaybackInfo", "/UserData"] {
        let dir = tempfile::tempdir().unwrap();
        let mut client = Jellyfin::default();
        // The connection acquires its cancellation handle before login.
        let reports = client.report_cancellation();
        let edit = (200, original(&["edit"]), "");
        let stamp = (200, serde_json::to_vec(&progress(3120)).unwrap(), "");
        let mut replies = vec![
            (200, account(1), ""),
            (200, page(), ""),
            edit.clone(),
            (206, vec![0], PROBE),
            stamp.clone(),
            edit,
        ];
        if cancel_at == "/UserData" {
            replies.push(stamp);
        }
        // A real logout occupies the next request slot. An unexpected
        // progress POST cannot go unnoticed as a refused connection.
        replies.push((204, vec![], ""));
        let mut seen = 0;
        let (url, calls) = serve_with_hook(replies, move |request| {
            if request.line.contains(cancel_at) {
                seen += 1;
                if seen == 2 {
                    reports.cancel();
                }
            }
        });
        login(&mut client, &url);
        request(&mut client, scope(&dir, false));
        request(&mut client, json!({"action":"history"}));
        request(&mut client, json!({"action":"consent","enabled":true}));
        let play = request(&mut client, json!({"action":"play","id":ID}));
        request(&mut client, observe(&play["stream"], 3190.0, false));
        let stop = request(&mut client, observe(&play["stream"], 3200.0, true));
        request(&mut client, json!({"action":"logout"}));
        let log = calls.join().unwrap();
        assert_eq!(stop, json!({"saved":true}));
        assert!(log[log.len() - 2].line.contains(cancel_at));
        assert!(log.last().unwrap().line.contains("/Sessions/Logout"));
        assert!(!log.iter().any(|row| row.line.contains("/Sessions/Playing")));
    }
}

#[test]
fn failed_revocation_survives_refresh_and_retries_only_for_its_own_account() {
    let dir = tempfile::tempdir().unwrap();
    let (url, calls) = serve(vec![
        (200, account(1)),
        (204, vec![]),
        (200, account(2)),
        (204, vec![]),
        (200, account(1)),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    let allow = json!({"action":"consent","enabled":true});
    let revoke = json!({"action":"consent","enabled":false});
    assert_eq!(request(&mut client, allow.clone())["sync"], true);
    // Force atomic replacement to fail even on a privileged test runner.
    let path = fs::read_dir(dir.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let old = path.with_extension("saved");
    fs::rename(&path, &old).unwrap();
    fs::create_dir(&path).unwrap();
    for action in [revoke.clone(), allow.clone(), revoke] {
        let reply = request(&mut client, action);
        assert!(reply["error"].is_string());
        assert_eq!(reply["sync"], false);
        assert_eq!(reply["revokePending"], true);
    }
    let refresh = request(&mut client, scope(&dir, false));
    assert_eq!(refresh["sync"], false);
    assert_eq!(refresh["revokePending"], true);
    fs::remove_dir(&path).unwrap();
    fs::rename(&old, &path).unwrap();

    // The same login in another local profile cannot clear this retry.
    let separate = tempfile::tempdir().unwrap();
    let separate_scope = request(&mut client, scope(&separate, false));
    assert_ne!(separate_scope["revokePending"], true);
    assert_eq!(request(&mut client, allow.clone())["sync"], true);

    login(&mut client, &url);
    let other = request(&mut client, scope(&dir, false));
    assert_ne!(other["revokePending"], true);
    assert_eq!(request(&mut client, allow)["sync"], true);
    let saved = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved()["sync"], true);

    login(&mut client, &url);
    let restored = request(&mut client, scope(&dir, false));
    assert_eq!(restored["sync"], false);
    assert_ne!(restored["revokePending"], true);
    assert_eq!(saved()["sync"], false);
    assert_eq!(calls.join().unwrap().len(), 5);
}
