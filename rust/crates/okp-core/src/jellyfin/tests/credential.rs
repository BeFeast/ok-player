use super::*;

const ACCOUNT: &str = r#"{"ServerId":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","User":{"Id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","Name":"Ada"},"AccessToken":"private-token","SessionInfo":{"Path":"private-path"}}"#;
const PUBLIC: &str = r#"{"Id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
const ME: &str = r#"{"Id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","Name":"New Name"}"#;

fn scope(client: &mut Jellyfin, private: bool) -> Value {
    request(
        client,
        json!({"action":"visibility","show_adult":true,"private_libraries":[],"private_session":private}),
    )
}

fn export(client: &mut Jellyfin) -> Value {
    request(client, json!({"action":"credential"}))
}

fn saved(client: &mut Jellyfin, url: &str) -> Value {
    assert!(export(client)["credential"].is_null());
    assert!(scope(client, false)["error"].is_null());
    let saved = export(client);
    assert_eq!(saved["server"], url.trim_end_matches('/'));
    let bytes = STANDARD
        .decode(saved["credential"].as_str().unwrap())
        .unwrap();
    let record = String::from_utf8(bytes).unwrap();
    assert!(!record.contains("private-path"));
    assert!(!record.contains("a secret"));
    assert!(!record.contains("private-secret"));
    assert!(!record.contains("Ada"));
    assert!(record.contains("private-token"));
    json!({"action":"restore","server":saved["server"],"credential":saved["credential"]})
}

#[test]
fn restore_validates_identity_and_reapplies_visibility_for_both_login_methods() {
    for quick in [false, true] {
        let mut replies = Vec::new();
        if quick {
            replies.extend([body(CODE), body(r#"{"Authenticated":true}"#)]);
        }
        replies.extend([
            body(ACCOUNT),
            body(PUBLIC),
            body(ME),
            body(r#"{"Items":[]}"#),
            body(r#"{"Items":[]}"#),
            (204, vec![]),
        ]);
        if quick {
            replies.insert(3, body(ME));
        }
        let (url, calls) = serve(replies);
        let mut first = Jellyfin::default();
        let reply = if quick {
            request(&mut first, json!({"action":"connect","server":url}));
            request(&mut first, json!({"action":"poll"}))
        } else {
            login(&mut first, &url)
        };
        assert_eq!(reply, json!({"user":"Ada"}));
        let restore = saved(&mut first, &url);
        assert_eq!(
            request(&mut first, json!({"action":"disconnect"})),
            json!({})
        );
        drop(first);

        let mut next = Jellyfin::default();
        assert_eq!(
            request(&mut next, restore.clone()),
            json!({"user":"New Name"})
        );
        assert!(request(&mut next, json!({"action":"resume"}))["error"].is_string());
        assert!(export(&mut next)["credential"].is_null());
        let policy = request(
            &mut next,
            json!({"action":"visibility","show_adult":false,"private_libraries":[]}),
        );
        assert!(policy["error"].is_null());
        assert_eq!(export(&mut next)["credential"], restore["credential"]);
        assert!(request(&mut next, restore)["error"].is_string());
        assert_eq!(
            request(&mut next, json!({"action":"resume"}))["items"],
            json!([])
        );
        assert_eq!(request(&mut next, json!({"action":"logout"})), json!({}));
        assert!(export(&mut next)["credential"].is_null());

        let calls = calls.join().unwrap();
        let login = if quick { 2 } else { 0 };
        let verified = login + usize::from(quick);
        let public = &calls[verified + 1];
        assert!(public.line.starts_with("GET /jf/System/Info/Public "));
        assert!(!public.auth.contains("Token="));
        let me = &calls[verified + 2];
        assert!(me.line.starts_with("GET /jf/Users/Me "));
        assert_eq!(
            me.auth,
            format!("{}, Token=\"private-token\"", calls[login].auth)
        );
        assert!(calls[verified + 3].line.starts_with("GET /jf/UserViews?"));
        assert!(
            calls
                .last()
                .unwrap()
                .line
                .starts_with("POST /jf/Sessions/Logout ")
        );
        assert_eq!(calls.last().unwrap().auth, me.auth);
    }
}

#[test]
fn wrong_origin_or_public_identity_never_gets_the_saved_token() {
    let (url, calls) = serve(vec![
        body(ACCOUNT),
        body(r#"{"Id":"cccccccccccccccccccccccccccccccc"}"#),
    ]);
    let mut first = Jellyfin::default();
    login(&mut first, &url);
    let restore = saved(&mut first, &url);
    let mut next = Jellyfin::default();
    for target in [
        format!("{url}wrong"),
        "https://example.org:443/jf".into(),
        "http://localhost:8096/jf".into(),
    ] {
        let mut bad = restore.clone();
        bad["server"] = target.into();
        let reply = request(&mut next, bad);
        assert_eq!(reply["serverChanged"], true);
        assert!(reply["error"].is_string());
        assert!(reply["user"].is_null());
    }
    let result = request(&mut next, restore);
    assert!(result["error"].is_string());
    assert_eq!(result["serverChanged"], true);
    assert!(result["user"].is_null());
    let calls = calls.join().unwrap();
    assert!(calls[1].line.starts_with("GET /jf/System/Info/Public "));
    assert!(!calls[1].auth.contains("Token="));
}

#[test]
fn expired_credentials_are_distinct_from_transient_failures() {
    for (status, expired) in [
        (401, true),
        (403, false),
        (503, false),
        (307, false),
        (200, true),
    ] {
        let (url, calls) = serve(vec![
            body(ACCOUNT),
            body(PUBLIC),
            (
                status,
                br#"{"Id":"cccccccccccccccccccccccccccccccc","Name":"Other"}"#.to_vec(),
            ),
        ]);
        let mut first = Jellyfin::default();
        login(&mut first, &url);
        let restore = saved(&mut first, &url);
        let mut next = Jellyfin::default();
        let reply = request(&mut next, restore.clone());
        assert!(reply["error"].is_string());
        assert_eq!(reply["expired"], expired);
        assert!(reply["user"].is_null());
        assert!(!reply.to_string().contains("private-token"));
        assert!(
            !reply
                .to_string()
                .contains(restore["credential"].as_str().unwrap())
        );
        assert!(export(&mut next)["credential"].is_null());
        assert!(
            calls.join().unwrap()[2]
                .line
                .starts_with("GET /jf/Users/Me ")
        );
    }
}

#[test]
fn private_or_unidentified_accounts_never_export_credentials() {
    let (url, calls) = serve(vec![body(ACCOUNT), body(LOGIN)]);
    for private in [true, false] {
        let mut client = Jellyfin::default();
        let reply = login(&mut client, &url);
        assert_eq!(reply, json!({"user":"Ada"}));
        scope(&mut client, private);
        let reply = export(&mut client);
        assert!(reply["credential"].is_null());
        assert!(reply["error"].is_string());
        assert!(!reply.to_string().contains("private-token"));
    }
    calls.join().unwrap();
}

#[test]
fn restore_reuses_sync_consent_only_for_the_original_profile_after_a_retry() {
    let (url, calls) = serve(vec![
        body(ACCOUNT),
        (401, vec![]),
        (403, vec![]),
        body("{}"),
        body(PUBLIC),
        body(ME),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let config = |dir: &tempfile::TempDir| {
        json!({
            "action":"visibility", "show_adult":true, "private_libraries":[],
            "viewing":{"directory":dir.path()}
        })
    };
    let mut first = Jellyfin::default();
    login(&mut first, &url);
    let restore = saved(&mut first, &url);
    assert_eq!(request(&mut first, config(&dir))["sync"], false);
    assert_eq!(
        request(&mut first, json!({"action":"consent","enabled":true}))["sync"],
        true
    );
    drop(first);

    let mut next = Jellyfin::default();
    // The public probe cannot prove revocation because it sent no token.
    for _ in 0..3 {
        assert_eq!(request(&mut next, restore.clone())["expired"], false);
    }
    assert_eq!(request(&mut next, restore.clone())["user"], "New Name");
    let other = tempfile::tempdir().unwrap();
    assert_eq!(request(&mut next, config(&other))["sync"], false);
    assert_eq!(request(&mut next, config(&dir))["sync"], true);
    for file in dir.path().read_dir().unwrap() {
        let contents = std::fs::read_to_string(file.unwrap().path()).unwrap();
        for secret in [
            "private-token",
            &url,
            restore["credential"].as_str().unwrap(),
        ] {
            assert!(!contents.contains(secret));
        }
    }
    let calls = calls.join().unwrap();
    assert!(!calls[1].auth.contains("Token="));
    assert!(calls[2..5].iter().all(|call| !call.auth.contains("Token=")));
}

#[test]
fn malformed_records_and_non_tls_lan_origins_are_rejected_before_network_access() {
    let mut client = Jellyfin::default();
    let network = std::net::Ipv4Addr::new(192, 168, 0, 1);
    let address = format!("http://{network}:8096");
    let url = address.as_str();
    let login: Value = serde_json::from_str(ACCOUNT).unwrap();
    let server = Server::for_pairing(url, true).unwrap();
    assert!(super::super::credential::Credential::from_login(&server, &login).is_none());
    let invalid = json!({
        "version":1, "server":url, "server_id":login["ServerId"], "user_id":login["User"]["Id"],
        "device_id":Uuid::new_v4(), "token":"private-token"
    });
    for credential in [
        STANDARD.encode(invalid.to_string()),
        "malformed".into(),
        "A".repeat(17 * 1024),
    ] {
        let reply = request(
            &mut client,
            json!({"action":"restore","server":url,"credential":credential}),
        );
        assert_eq!(reply["expired"], true);
        assert!(!reply.to_string().contains("private-token"));
    }
}
