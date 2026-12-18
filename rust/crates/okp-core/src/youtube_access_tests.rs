use super::*;

fn cookie(domain: &str, name: &str, value: &str) -> WebCookie {
    WebCookie {
        name: name.to_owned(),
        value: value.to_owned(),
        domain: domain.to_owned(),
        path: "/".to_owned(),
        secure: true,
        http_only: false,
        expires: Some(1_900_000_000),
    }
}

fn token(content: &str, session: Option<&str>) -> PoToken {
    PoToken {
        video_id: "yAOEZbQL2H0".to_owned(),
        visitor_data: Some("CgtWaXNpdG9yMTIz%3D%3D".to_owned()),
        content_token: content.to_owned(),
        session_token: session.map(str::to_owned),
    }
}

#[test]
fn youtube_video_id_reads_every_youtube_url_shape() {
    for (url, id) in [
        ("https://youtu.be/yAOEZbQL2H0", Some("yAOEZbQL2H0")),
        ("https://youtu.be/yAOEZbQL2H0?t=42", Some("yAOEZbQL2H0")),
        (
            "https://www.youtube.com/watch?v=yAOEZbQL2H0",
            Some("yAOEZbQL2H0"),
        ),
        (
            "https://www.youtube.com/watch?feature=share&v=yAOEZbQL2H0#t=3",
            Some("yAOEZbQL2H0"),
        ),
        (
            "https://m.youtube.com/shorts/yAOEZbQL2H0",
            Some("yAOEZbQL2H0"),
        ),
        (
            "https://www.youtube.com/embed/yAOEZbQL2H0",
            Some("yAOEZbQL2H0"),
        ),
        (
            "https://www.youtube.com/live/yAOEZbQL2H0?si=x",
            Some("yAOEZbQL2H0"),
        ),
        ("https://www.youtube.com/feed/library", None),
        ("https://www.youtube.com/watch?v=short", None),
        ("https://example.com/watch?v=yAOEZbQL2H0", None),
    ] {
        assert_eq!(youtube_video_id(url).as_deref(), id, "{url}");
    }
}

#[test]
fn video_titles_reject_share_links_and_queue_query_fragments() {
    for label in [
        "fixture0001?si=private",
        "fixture0001#private",
        "watch?list=private&v=fixture0001",
        "See YouTu.Be/fixture0001",
        "youtube.com/shorts/fixture0001",
        "//example.org/stream",
        "clip TOKEN=private",
        "Untitled media",
        "videoplayback",
    ] {
        assert!(!is_video_title(label), "{label}");
    }
    assert!(is_video_title("Can it work? 1 + 1 = 2"));
}

#[test]
fn po_token_cache_keeps_a_token_until_its_lifetime_ends_and_caps_it() {
    let now = Instant::now();
    let mut cache = PoTokenCache::default();
    cache.insert(token("abc", None), Duration::from_secs(60), now);
    assert_eq!(
        cache.get("yAOEZbQL2H0", now + Duration::from_secs(59)),
        Some(token("abc", None))
    );
    assert_eq!(
        cache.get("yAOEZbQL2H0", now + Duration::from_secs(60)),
        None
    );
    assert!(cache.is_empty(), "an expired token is dropped, not kept");

    // A lifetime past the cap is cut to it.
    cache.insert(token("abc", None), Duration::from_secs(48 * 3600), now);
    assert!(
        cache
            .get(
                "yAOEZbQL2H0",
                now + MAX_PO_TOKEN_LIFETIME - Duration::from_secs(1)
            )
            .is_some()
    );
    assert!(
        cache
            .get("yAOEZbQL2H0", now + MAX_PO_TOKEN_LIFETIME)
            .is_none()
    );

    // A zero lifetime keeps nothing, and remove forgets a refused token.
    cache.insert(token("abc", None), Duration::ZERO, now);
    assert!(cache.get("yAOEZbQL2H0", now).is_none());
    cache.insert(token("abc", None), Duration::from_secs(60), now);
    cache.remove("yAOEZbQL2H0");
    assert!(cache.get("yAOEZbQL2H0", now).is_none());
}

#[test]
fn a_po_token_that_could_inject_extractor_args_is_refused() {
    assert!(token("Mn0Abc-_=", Some("Zz9")).validated().is_some());
    assert!(token("abc;player_client=all", None).validated().is_none());
    assert!(token("abc,web.gvs+x", None).validated().is_none());
    assert!(token("", None).validated().is_none());
    assert!(
        token("abc%3Bx", None).validated().is_none(),
        "no percent escapes in a token"
    );
    assert!(
        token("a=b", None).validated().is_none(),
        "= only as trailing padding"
    );
    let mut bad_visitor = token("abc", None);
    bad_visitor.visitor_data = Some("x;cookies=y".to_owned());
    assert!(bad_visitor.validated().is_none());
    let mut bad_video = token("abc", None);
    bad_video.video_id = "../etc".to_owned();
    assert!(bad_video.validated().is_none());
}

#[test]
fn po_token_args_pass_the_mweb_token_and_its_visitor_data() {
    let args = po_token_args(&token("CONTENT", Some("SESSION")), false);
    assert_eq!(
        args,
        [
            "--extractor-args",
            "youtube:player_client=mweb;po_token=mweb.gvs+CONTENT,mweb.player+CONTENT;\
             player_skip=webpage,configs;visitor_data=CgtWaXNpdG9yMTIz%3D%3D",
        ]
    );
    let session = po_token_args(&token("CONTENT", Some("SESSION")), true);
    assert!(session[1].contains("mweb.gvs+SESSION,mweb.player+CONTENT"));
}

#[test]
fn the_cookies_file_holds_only_account_cookies_in_netscape_format() {
    let mut http_only = cookie(".youtube.com", "SAPISID", "s1");
    http_only.http_only = true;
    let mut host_only = cookie("accounts.google.com", "LSID", "l1");
    host_only.secure = false;
    host_only.expires = None;
    let cookies = vec![
        http_only,
        host_only,
        cookie(".example.com", "tracker", "x"),
        cookie(".notyoutube.com", "SID", "spoof"),
        cookie(".youtube.com", "BAD", "tab\there"),
    ];
    assert_eq!(
        netscape_cookie_text(&cookies),
        "# Netscape HTTP Cookie File\n\
         #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\ts1\n\
         accounts.google.com\tFALSE\t/\tFALSE\t0\tLSID\tl1\n"
    );
    let parsed = parse_netscape_cookie_text(&netscape_cookie_text(&cookies));
    assert_eq!(
        parsed,
        cookies[..2].to_vec(),
        "the file reads back as written"
    );
}

#[cfg(unix)]
#[test]
fn the_cookies_file_is_private_and_deleted_when_dropped() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let file =
        CookieFile::write(dir.path(), &[cookie(".youtube.com", "SID", "v")]).expect("cookie file");
    let path = file.path().to_path_buf();
    let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(
        file.read_back().expect("read back"),
        vec![cookie(".youtube.com", "SID", "v")]
    );
    drop(file);
    assert!(!path.exists(), "the cookies file outlives its resolve");
}

#[test]
fn rotated_cookies_are_the_changed_and_new_account_cookies() {
    let before = vec![
        cookie(".youtube.com", "SID", "same"),
        cookie(".youtube.com", "__Secure-1PSIDTS", "old"),
    ];
    let after = vec![
        cookie(".youtube.com", "SID", "same"),
        cookie(".youtube.com", "__Secure-1PSIDTS", "new"),
        cookie(".google.com", "NID", "added"),
        cookie(".example.com", "x", "ignored"),
    ];
    assert_eq!(
        rotated_cookies(&before, &after),
        vec![
            cookie(".youtube.com", "__Secure-1PSIDTS", "new"),
            cookie(".google.com", "NID", "added"),
        ]
    );
}

#[test]
fn the_bot_wall_card_says_what_was_tried_and_offers_sign_in_only_when_it_can() {
    let tried = [
        AccessStep::Default,
        AccessStep::AlternativeClients,
        AccessStep::PoToken,
    ];
    let offered = bot_wall_diagnostic(&tried, SignInOffer::Offered);
    assert_eq!(offered.kind, PlaybackFailureKind::SignInRequired);
    assert_eq!(
        offered.message,
        "YouTube asked OK Player to confirm it is not a bot. OK Player tried the current yt-dlp, \
         then alternative YouTube player clients, then a YouTube web token from the player's own \
         web view. Sign in to YouTube in OK Player once to play this video."
    );
    for offer in [
        SignInOffer::Unavailable,
        SignInOffer::PrivateSession,
        SignInOffer::AlreadySignedIn,
    ] {
        let diagnostic = bot_wall_diagnostic(&tried, offer);
        assert_eq!(
            diagnostic.kind,
            PlaybackFailureKind::Application,
            "{offer:?}"
        );
        assert!(
            !diagnostic.message.contains("Sign in to YouTube"),
            "{offer:?}"
        );
    }
    assert!(
        bot_wall_diagnostic(&tried, SignInOffer::PrivateSession)
            .message
            .contains("private session")
    );

    let linux_settings = bot_wall_diagnostic(&tried, SignInOffer::ConfigureSettings);
    assert_eq!(linux_settings.kind, PlaybackFailureKind::SignInRequired);
    assert!(
        linux_settings
            .message
            .contains("Settings → Integration → Online video"),
        "{linux_settings:?}"
    );
}

#[test]
fn browser_spec_validation_rejects_option_injection_and_control_chars() {
    for valid in [
        "firefox",
        "firefox:default-release",
        "chrome",
        "chromium+gnomekeyring",
        "brave:/home/user/.config/BraveSoftware",
    ] {
        assert!(is_safe_browser_spec(valid), "expected valid: {valid}");
    }
    for invalid in [
        "",
        "   ",
        "--exec",
        "-firefox",
        "firefox\n--exec",
        ":profile",
    ] {
        assert!(
            !is_safe_browser_spec(invalid),
            "expected invalid: {invalid:?}"
        );
    }
}

#[test]
fn session_po_token_validates_and_binds_to_video_id() {
    let valid = SessionPoToken {
        content_token: "Mn0Abc-_=".to_owned(),
        visitor_data: Some("CgtWaXNpdG9y%3D%3D".to_owned()),
    }
    .validated()
    .expect("valid session PO token");
    let bound = valid.for_video("yAOEZbQL2H0").expect("binds to video id");
    assert_eq!(bound.video_id, "yAOEZbQL2H0");
    assert_eq!(bound.content_token, "Mn0Abc-_=");
    assert_eq!(bound.visitor_data.as_deref(), Some("CgtWaXNpdG9y%3D%3D"));
    assert!(valid.for_video("bad").is_none());

    assert!(
        SessionPoToken {
            content_token: "abc;player_client=all".to_owned(),
            visitor_data: None,
        }
        .validated()
        .is_none()
    );
}

#[cfg(unix)]
mod fake_yt_dlp {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fake `yt-dlp` that logs each run's arguments and answers like YouTube
    /// behind its bot wall: only the remedies the test enables get a stream.
    const SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls.log"
ok() {
  printf '{"title":"Recovered","duration":5,"url":"http://127.0.0.1:9/v.mp4"}\n'
  exit 0
}
wall() {
  printf "ERROR: [youtube] yAOEZbQL2H0: Sign in to confirm you\342\200\231re not a bot. Use --cookies-from-browser or --cookies for the authentication.\n" >&2
  exit 1
}
if [ -f "$dir/timeout-first" ]; then
  case "$*" in
    *"player_client=tv,android_vr,"*) ;;
    *) sleep 3 ;;
  esac
fi
cookies=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--cookies" ]; then cookies="$arg"; fi
  prev="$arg"
done
if [ -n "$cookies" ]; then
  cp "$cookies" "$dir/seen-cookies.txt"
  ls -l "$cookies" | cut -c1-10 > "$dir/seen-mode"
  grep -v '__Secure-1PSIDTS' "$cookies" > "$cookies.next"
  printf '.youtube.com\tTRUE\t/\tTRUE\t1999999999\t__Secure-1PSIDTS\trotated\n' >> "$cookies.next"
  cat "$cookies.next" > "$cookies"
  rm -f "$cookies.next"
  if grep -q 'SAPISID' "$dir/seen-cookies.txt"; then ok; fi
  wall
fi
case "$*" in
  *"--cookies-from-browser firefox"*) ok ;;
  *agegate*) printf "ERROR: [youtube] agegate0001: Sign in to confirm your age.\n" >&2; exit 1 ;;
  *private*) printf 'ERROR: [youtube] x: Private video\n' >&2; exit 1 ;;
  *"mweb.gvs+GOOD"*) ok ;;
  *"player_client=tv,android_vr,"*) if [ -f "$dir/alternative-works" ]; then ok; fi; wall ;;
  *"--js-runtimes"*) if [ -f "$dir/js-works" ]; then ok; fi; wall ;;
esac
if [ -f "$dir/default-refused-stream" ]; then
  printf '{"title":"Refused","duration":5,"url":"http://127.0.0.1:9/refused.mp4"}\n'
  exit 0
fi
wall
"#;

    struct Fake {
        root: tempfile::TempDir,
        executable: PathBuf,
    }

    impl Fake {
        fn new() -> Self {
            let root = tempfile::tempdir().expect("tempdir");
            let executable = root.path().join("yt-dlp");
            fs::write(&executable, SCRIPT).expect("write fake");
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).expect("chmod");
            Self { root, executable }
        }

        fn enable(&self, flag: &str) {
            fs::write(self.root.path().join(flag), "").expect("flag");
        }

        fn calls(&self) -> Vec<String> {
            fs::read_to_string(self.root.path().join("calls.log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        fn file(&self, name: &str) -> String {
            fs::read_to_string(self.root.path().join(name)).unwrap_or_default()
        }

        fn cookie_dir(&self) -> PathBuf {
            self.root.path().join("cookies")
        }

        fn resolve_with_timeout(
            &self,
            url: &str,
            start: AccessStep,
            material: AccessMaterial,
            timeout: Duration,
        ) -> RecoveryOutcome {
            resolve_with_recovery(
                &self.executable,
                url,
                "best",
                timeout,
                &Arc::new(ResolveControl::new()),
                start,
                &AccessMaterial {
                    cookie_dir: self.cookie_dir(),
                    ..material
                },
                |_| {},
            )
        }

        fn resolve(
            &self,
            url: &str,
            start: AccessStep,
            material: AccessMaterial,
        ) -> RecoveryOutcome {
            self.resolve_with_timeout(url, start, material, Duration::from_secs(10))
        }
    }

    const URL: &str = "https://youtu.be/yAOEZbQL2H0";

    #[test]
    fn the_bot_wall_is_retried_with_alternative_clients_first() {
        let fake = Fake::new();
        fake.enable("alternative-works");
        let outcome = fake.resolve(URL, AccessStep::Default, AccessMaterial::default());
        assert_eq!(
            outcome
                .result
                .expect("alternative clients play it")
                .title
                .as_deref(),
            Some("Recovered")
        );
        assert_eq!(
            outcome.tried,
            [AccessStep::Default, AccessStep::AlternativeClients]
        );
        let calls = fake.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(
            !calls[0].contains("--extractor-args"),
            "the first run is yt-dlp's own"
        );
        assert!(calls[1].contains(&format!(
            "youtube:player_client={ALTERNATIVE_PLAYER_CLIENTS}"
        )));
    }

    #[test]
    fn a_timed_out_default_step_falls_back_to_alternative_clients() {
        let fake = Fake::new();
        fake.enable("timeout-first");
        fake.enable("alternative-works");
        let outcome = fake.resolve_with_timeout(
            URL,
            AccessStep::Default,
            AccessMaterial::default(),
            Duration::from_millis(300),
        );
        assert_eq!(
            outcome
                .result
                .expect("fallback after timeout plays it")
                .title
                .as_deref(),
            Some("Recovered")
        );
        assert_eq!(
            outcome.tried,
            [AccessStep::Default, AccessStep::AlternativeClients]
        );
        assert_eq!(fake.calls().len(), 2);
    }

    #[test]
    fn without_web_view_material_the_chain_ends_at_the_bot_wall_with_what_it_tried() {
        let fake = Fake::new();
        let outcome = fake.resolve(URL, AccessStep::Default, AccessMaterial::default());
        let Err(UrlResolveError::BotWall { tried, .. }) = &outcome.result else {
            panic!("expected the bot wall, got {:?}", outcome.result);
        };
        assert_eq!(
            tried,
            &[AccessStep::Default, AccessStep::AlternativeClients]
        );
        assert_eq!(fake.calls().len(), 2);
    }

    #[test]
    fn another_failure_on_the_first_run_is_reported_as_is_without_retries() {
        let fake = Fake::new();
        let outcome = fake.resolve(
            "https://www.youtube.com/watch?v=privateABCD",
            AccessStep::Default,
            AccessMaterial::default(),
        );
        assert!(matches!(
            outcome.result,
            Err(UrlResolveError::NotPlayableMedia { .. })
        ));
        assert_eq!(fake.calls().len(), 1);
    }

    #[test]
    fn a_page_off_youtube_gets_no_youtube_retries() {
        let fake = Fake::new();
        let outcome = fake.resolve(
            "https://example.com/page",
            AccessStep::Default,
            AccessMaterial::default(),
        );
        assert!(outcome.result.is_err());
        assert_eq!(outcome.tried, [AccessStep::Default]);
        assert_eq!(fake.calls().len(), 1);
    }

    #[test]
    fn the_po_token_step_passes_the_token_and_falls_back_to_the_session_bound_one() {
        let fake = Fake::new();
        let outcome = fake.resolve(
            URL,
            AccessStep::PoToken,
            AccessMaterial {
                po_token: Some(token("REFUSED", Some("GOOD"))),
                ..AccessMaterial::default()
            },
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(outcome.tried, [AccessStep::PoToken]);
        let calls = fake.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].contains("mweb.gvs+REFUSED"));
        assert!(calls[0].contains("visitor_data=CgtWaXNpdG9yMTIz%3D%3D"));
        assert!(calls[1].contains("mweb.gvs+GOOD"));
    }

    #[test]
    fn the_signed_in_step_hands_yt_dlp_a_private_cookies_file_and_deletes_it() {
        let fake = Fake::new();
        let cookies = vec![
            cookie(".youtube.com", "SAPISID", "account"),
            cookie(".youtube.com", "__Secure-1PSIDTS", "before"),
            cookie(".example.com", "tracker", "never"),
        ];
        let outcome = fake.resolve(
            URL,
            AccessStep::SignedIn,
            AccessMaterial {
                cookies: Some(cookies),
                ..AccessMaterial::default()
            },
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(outcome.tried, [AccessStep::SignedIn]);
        assert_eq!(fake.file("seen-mode").trim(), "-rw-------");
        let seen = fake.file("seen-cookies.txt");
        assert!(seen.contains("\tSAPISID\taccount"), "{seen}");
        assert!(!seen.contains("example.com"), "{seen}");
        let left: Vec<_> = fs::read_dir(fake.cookie_dir())
            .expect("cookie dir")
            .collect();
        assert!(left.is_empty(), "the cookies file is deleted: {left:?}");
        assert_eq!(
            outcome.rotated_cookies,
            vec![WebCookie {
                expires: Some(1_999_999_999),
                ..cookie(".youtube.com", "__Secure-1PSIDTS", "rotated")
            }]
        );
    }

    #[test]
    fn the_js_runtime_is_its_own_step_after_the_plain_default() {
        let fake = Fake::new();
        fake.enable("js-works");
        let outcome = fake.resolve(
            URL,
            AccessStep::Default,
            AccessMaterial {
                js_runtime: js_runtime_args(Path::new("/opt/okp/deno")),
                ..AccessMaterial::default()
            },
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(outcome.tried, [AccessStep::Default, AccessStep::JsRuntime]);
        let calls = fake.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(
            !calls[0].contains("--js-runtimes"),
            "the first run is plain"
        );
        assert!(calls[1].contains("--js-runtimes deno:/opt/okp/deno"));
    }

    #[test]
    fn later_steps_keep_the_js_runtime() {
        let fake = Fake::new();
        let outcome = fake.resolve(
            URL,
            AccessStep::Default,
            AccessMaterial {
                js_runtime: js_runtime_args(Path::new("/opt/okp/deno")),
                ..AccessMaterial::default()
            },
        );
        assert_eq!(
            outcome.tried,
            [
                AccessStep::Default,
                AccessStep::JsRuntime,
                AccessStep::AlternativeClients
            ]
        );
        let calls = fake.calls();
        assert!(calls[2].contains("--js-runtimes deno:/opt/okp/deno"));
        assert!(calls[2].contains("player_client=tv,android_vr,"));
        assert!(calls[2].contains("tv_embedded"));
        assert!(calls[2].contains("android_sdkless"));
        assert!(
            !calls[2].contains("player_client=default,"),
            "AlternativeClients must not re-run default after Default and JsRuntime already tried it"
        );
    }

    #[test]
    fn a_refused_guest_track_hands_off_before_the_other_http_deadline() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        let video = TcpListener::bind("127.0.0.1:0").unwrap();
        let audio = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut stream = url_resolver::parse_yt_dlp_json(
            &format!(
                r#"{{"url":"http://{}/video"}}"#,
                video.local_addr().unwrap()
            ),
            "https://youtu.be/fixture0001",
        )
        .unwrap();
        stream.audio_url = Some(format!("http://{}/audio", audio.local_addr().unwrap()));
        let (send, result) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = send.send(check_guest_stream(&stream));
        });
        let (mut socket, _) = audio.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut input = BufReader::new(&mut socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(input.read_line(&mut headers).unwrap(), 0);
        }
        socket
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        drop(socket);
        // Video never answers: a refused audio track still hands off quickly.
        let check = result.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(check, StreamCheck::Refused(403));
        drop(video);
        worker.join().unwrap();
    }

    fn refuse_marked(stream: &ResolvedUrlStream) -> StreamCheck {
        if stream.media_url.ends_with("refused.mp4") {
            StreamCheck::Refused(403)
        } else {
            StreamCheck::Served
        }
    }

    #[test]
    fn a_resolved_stream_youtube_refuses_moves_the_chain_on() {
        let fake = Fake::new();
        fake.enable("default-refused-stream");
        fake.enable("js-works");
        let outcome = fake.resolve(
            URL,
            AccessStep::Default,
            AccessMaterial {
                js_runtime: js_runtime_args(Path::new("/opt/okp/deno")),
                stream_check: Some(refuse_marked),
                ..AccessMaterial::default()
            },
        );
        let stream = outcome.result.expect("the next step plays it");
        assert_eq!(stream.media_url, "http://127.0.0.1:9/v.mp4");
        assert_eq!(outcome.tried, [AccessStep::Default, AccessStep::JsRuntime]);

        // Refused on every step: it ends as the bot wall, so the shell steps follow.
        let refused = Fake::new();
        refused.enable("default-refused-stream");
        let outcome = refused.resolve(
            URL,
            AccessStep::Default,
            AccessMaterial {
                stream_check: Some(refuse_marked),
                ..AccessMaterial::default()
            },
        );
        assert!(matches!(
            outcome.result,
            Err(UrlResolveError::BotWall { .. })
        ));
    }

    #[test]
    fn steps_without_material_are_skipped() {
        let fake = Fake::new();
        let outcome = fake.resolve(URL, AccessStep::PoToken, AccessMaterial::default());
        assert!(outcome.tried.is_empty());
        assert!(fake.calls().is_empty());
        assert!(outcome.result.is_err());
    }

    #[test]
    fn external_browser_cookies_recover_from_bot_wall() {
        let fake = Fake::new();
        let outcome = fake.resolve(
            URL,
            AccessStep::Default,
            AccessMaterial {
                external_cookies: Some(ExternalCookies::Browser("firefox".to_owned())),
                ..AccessMaterial::default()
            },
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(
            outcome.tried,
            [
                AccessStep::Default,
                AccessStep::AlternativeClients,
                AccessStep::SignedIn,
            ]
        );
        let calls = fake.calls();
        assert!(
            calls
                .last()
                .unwrap()
                .contains("--cookies-from-browser firefox"),
            "{calls:?}"
        );
    }

    #[test]
    fn external_cookies_file_filters_non_youtube_domains_and_never_leaks_path() {
        let fake = Fake::new();
        let secret_dir = fake.root.path().join("alice-secret-profile");
        fs::create_dir_all(&secret_dir).unwrap();
        let user_file = secret_dir.join("my-cookies.txt");
        let original_text = "# Netscape HTTP Cookie File\n\
            .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tsupersecret\n\
            .example.com\tTRUE\t/\tTRUE\t1900000000\tSESSION\tother-site-secret\n";
        fs::write(&user_file, original_text).unwrap();

        let outcome = fake.resolve(
            URL,
            AccessStep::Default,
            AccessMaterial {
                external_cookies: Some(ExternalCookies::File(user_file.clone())),
                ..AccessMaterial::default()
            },
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        let seen = fake.file("seen-cookies.txt");
        assert!(seen.contains("\tSAPISID\tsupersecret"), "{seen}");
        assert!(
            !seen.contains("example.com"),
            "non-YouTube cookies must never be handed to yt-dlp: {seen}"
        );
        assert_eq!(
            fs::read_to_string(&user_file).unwrap(),
            original_text,
            "user's cookies file must never be mutated in place"
        );
        let left: Vec<_> = fs::read_dir(fake.cookie_dir()).unwrap().collect();
        assert!(left.is_empty(), "temporary cookie file must be deleted");

        // Missing file reports a clean error without leaking the user's path.
        let missing = secret_dir.join("does-not-exist.txt");
        let missing_outcome = fake.resolve(
            URL,
            AccessStep::SignedIn,
            AccessMaterial {
                external_cookies: Some(ExternalCookies::File(missing)),
                ..AccessMaterial::default()
            },
        );
        let Err(UrlResolveError::Failed { detail }) = missing_outcome.result else {
            panic!("expected Failed error, got {:?}", missing_outcome.result);
        };
        assert!(!detail.contains("alice-secret-profile"), "{detail}");
        assert!(!detail.contains("does-not-exist.txt"), "{detail}");
    }

    #[test]
    fn sign_in_required_recovers_directly_with_configured_cookies() {
        let fake = Fake::new();
        let outcome = fake.resolve(
            "https://www.youtube.com/watch?v=agegate0001",
            AccessStep::Default,
            AccessMaterial {
                external_cookies: Some(ExternalCookies::Browser("firefox".to_owned())),
                ..AccessMaterial::default()
            },
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(
            outcome.tried,
            [AccessStep::Default, AccessStep::SignedIn],
            "SignInRequired jumps straight to SignedIn without wasting anonymous steps"
        );
    }
}

#[test]
fn an_engine_refusal_resolves_again_from_the_next_step_the_shell_needs_nothing_for() {
    assert_eq!(
        AccessStep::after_engine_refusal(None),
        AccessStep::JsRuntime
    );
    assert_eq!(
        AccessStep::after_engine_refusal(Some(AccessStep::Default)),
        AccessStep::JsRuntime
    );
    for step in [
        AccessStep::JsRuntime,
        AccessStep::AlternativeClients,
        AccessStep::PoToken,
        AccessStep::SignedIn,
    ] {
        assert_eq!(
            AccessStep::after_engine_refusal(Some(step)),
            AccessStep::AlternativeClients
        );
    }
}
