use super::*;

#[test]
fn public_probe_rechecks_redirects_and_preserves_refusals() {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    for (path, status) in [("part", 410), ("part", 429), ("manifest.m3u8", 403)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let url = format!("{origin}/video");
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut io = BufReader::new(conn);
            for step in 0..=2 {
                let mut headers = String::new();
                loop {
                    let n = io.read_line(&mut headers).unwrap();
                    assert_ne!(n, 0);
                    if headers.ends_with("\r\n\r\n") {
                        break;
                    }
                }
                let headers = headers.to_ascii_lowercase();
                assert!(headers.contains("range: bytes=0-1023\r\n"));
                assert!(headers.contains("user-agent: okp-test\r\n"));
                assert!(headers.contains("referer: https://www.youtube.com/\r\n"));
                if step == 2 {
                    write!(
                        io.get_mut(),
                        "HTTP/1.1 {status} Refused\r\nContent-Length: 0\r\n\r\n"
                    )
                    .unwrap();
                    return;
                }
                let target = if step == 0 { "next" } else { path };
                write!(
                    io.get_mut(),
                    "HTTP/1.1 302 Found\r\nLocation: {origin}/{target}\r\nContent-Length: 0\r\n\r\n"
                )
                .unwrap();
                if target.ends_with(".m3u8") {
                    // A third request would receive no HTTP status, not a 403.
                    return;
                }
            }
        });
        let result = public_probe_status(url, Some("OKP-Test"), Some("https://www.youtube.com/"));
        server.join().unwrap();
        assert_eq!(result, Some(status));
        assert_eq!(
            check_responses([Some(206), result]),
            StreamCheck::Refused(status)
        );
    }
}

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
    ] {
        assert!(!is_video_title(label), "{label}");
    }
    assert!(is_video_title("Can it work? 1 + 1 = 2"));
}

#[test]
fn public_video_page_keeps_only_the_original_unambiguous_video_id() {
    for page in [
        "https://youtu.be/fixture0001?si=private",
        "https://m.youtube.com/shorts/fixture0001#private",
        "https://www.youtube-nocookie.com/embed/fixture0001",
        "https://music.youtube.com/watch?list=songs&v=fixture0001&token=private",
        "https://www.youtube.com/live/fixture0001",
        "http://YouTube.com/watch?v=fixture0001",
    ] {
        let video = YoutubeVideo::from_page(page, Some("fixture0001"), Some(" \n ")).unwrap();
        assert_eq!(
            video.page_url,
            "https://www.youtube.com/watch?v=fixture0001"
        );
        assert_eq!(video.description, None);
        assert!(YoutubeVideo::from_page(page, Some("fixture0002"), Some("stale")).is_none());
    }

    for page in [
        "https://www.youtube.com.evil.test/watch?v=fixture0001",
        "https://evil.youtube.com/watch?v=fixture0001",
        "https://user:private@youtube.com/watch?v=fixture0001",
        "https://youtube.com:8443/watch?v=fixture0001",
        "https://youtube.com/watch?v=fixture0001&v=fixture0002",
        "https://youtube.com/watch?%76=fixture0002&v=fixture0001",
        "https://youtube.com/watch/redirect?v=fixture0001",
        "https://youtube.com/watch#?v=fixture0001",
        "https://youtube.com/playlist?list=fixture0001",
        "https://youtube.com/watch?v=short",
        "https://youtu.be/fixture0001/extra",
        "https://youtu.be/fixture0001?v=fixture0002",
        "https://youtu.be/fixture0001\\extra",
        "file://youtube.com/watch?v=fixture0001",
        "http://127.0.0.1:8096/stream?v=fixture0001",
        "https://r1.googlevideo.com/videoplayback?sig=private",
    ] {
        assert!(
            YoutubeVideo::from_page(page, None, Some("irrelevant")).is_none(),
            "{page}"
        );
    }
}

#[test]
fn late_descriptions_must_match_and_must_not_erase_available_text() {
    let first =
        |text| YoutubeVideo::from_page("https://youtu.be/fixture0001", None, Some(text)).unwrap();
    let mut video = first("Guest");
    video.update_details(first(" "));
    video.update_details(
        YoutubeVideo::from_page("https://youtu.be/fixture0002", None, Some("Other")).unwrap(),
    );
    assert_eq!(video.description.as_deref(), Some("Guest"));
    video.update_details(first("Full\nhttps://example.test/artist"));
    assert_eq!(
        video.description.as_deref(),
        Some("Full\nhttps://example.test/artist")
    );
    for text in [
        "http://127.0.0.1:9/movie",
        "https://r1.googlevideo.com/videoplayback",
        "https://example.test/?token=secret",
    ] {
        assert!(first(text).description.is_none());
    }
}

#[test]
fn late_details_fill_in_what_the_guest_reply_lacked_without_erasing_it() {
    let page = |id: &str, details: YoutubeVideoDetails| {
        YoutubeVideo::from_page(&format!("https://youtu.be/{id}"), None, Some("Text"))
            .unwrap()
            .with_details(details)
    };
    let mut video = page(
        "fixture0001",
        YoutubeVideoDetails {
            channel: Some("Guest Channel".to_owned()),
            view_count: Some(10),
            tags: vec!["guest".to_owned()],
            ..Default::default()
        },
    );
    video.update_details(page(
        "fixture0002",
        YoutubeVideoDetails {
            channel: Some("Other".to_owned()),
            ..Default::default()
        },
    ));
    assert_eq!(video.details.channel.as_deref(), Some("Guest Channel"));
    video.update_details(page(
        "fixture0001",
        YoutubeVideoDetails {
            published: Some("20261220".to_owned()),
            view_count: Some(12),
            like_count: Some(3),
            ..Default::default()
        },
    ));
    assert_eq!(
        video.details,
        YoutubeVideoDetails {
            channel: Some("Guest Channel".to_owned()),
            channel_url: None,
            published: Some("2026-12-20".to_owned()),
            view_count: Some(12),
            like_count: Some(3),
            categories: Vec::new(),
            tags: vec!["guest".to_owned()],
        }
    );
}

#[test]
fn page_details_are_bounded_single_lines_and_real_dates() {
    let details = YoutubeVideoDetails {
        channel: Some(format!(" Line one\n\tline\u{0}two {}", "x".repeat(400))),
        published: Some("2026-13-01".to_owned()),
        tags: (0..150).map(|n| format!("tag {n}")).collect(),
        categories: vec!["".to_owned(), "file:///Users/private".to_owned()],
        ..Default::default()
    }
    .sanitized();
    let channel = details.channel.unwrap();
    assert!(channel.starts_with("Line one line two x"));
    assert_eq!(channel.chars().count(), 200);
    assert_eq!(details.published, None);
    assert_eq!(details.tags.len(), 100);
    assert!(details.categories.is_empty());
    for (raw, date) in [
        ("20240229", Some("2024-02-29")),
        ("2026-12-20", Some("2026-12-20")),
        ("19991231", None),
        ("20260431", None),
        ("2026122", None),
    ] {
        let parsed = YoutubeVideoDetails {
            published: Some(raw.to_owned()),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(parsed.published.as_deref(), date, "{raw}");
    }
}

#[test]
fn a_channel_link_leads_only_to_a_channel_page() {
    let link = |raw: &str| {
        YoutubeVideoDetails {
            channel_url: Some(raw.to_owned()),
            ..Default::default()
        }
        .sanitized()
        .channel_url
    };
    const ID: &str = "UCaaaaaaaaaaaaaaaaaaaaaa";
    for (raw, page) in [
        (
            ID,
            "https://www.youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa",
        ),
        (
            "http://youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa/",
            "https://www.youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa",
        ),
        (
            "https://www.youtube.com/@some.name",
            "https://www.youtube.com/@some.name",
        ),
        (
            "https://www.youtube.com/user/name",
            "https://www.youtube.com/user/name",
        ),
    ] {
        assert_eq!(link(raw).as_deref(), Some(page), "{raw}");
    }
    for raw in [
        "UCshort",
        "https://www.youtube.com.evil.test/@name",
        "https://user@www.youtube.com/@name",
        "https://www.youtube.com/redirect?q=https://evil.test",
        "https://www.youtube.com/@name?q=1",
        "https://www.youtube.com/channel/..",
        "javascript:alert(1)",
        "",
    ] {
        assert_eq!(link(raw), None, "{raw}");
    }
}

#[test]
fn a_long_description_never_ends_inside_a_link_or_a_time_code() {
    let page = |text: &str| {
        YoutubeVideo::from_page("https://youtu.be/fixture0001", None, Some(text))
            .unwrap()
            .description
            .unwrap()
    };
    let long = format!("{} https://example.org/a-page 1:20", "x".repeat(4980));
    assert_eq!(page(&long), "x".repeat(4980));
    let fits = format!("{} 1:20", "x".repeat(4995));
    assert_eq!(page(&fits), fits);
    assert_eq!(page(&"я".repeat(6000)), "я".repeat(5000));
}

#[test]
fn page_details_reach_the_wire_as_flat_optional_fields() {
    let bare = YoutubeVideo::from_page("https://youtu.be/fixture0001", None, None).unwrap();
    assert_eq!(
        serde_json::to_value(&bare).unwrap(),
        serde_json::json!({ "page_url": "https://www.youtube.com/watch?v=fixture0001" })
    );
    let full = bare.with_details(YoutubeVideoDetails {
        channel: Some("Channel".to_owned()),
        view_count: Some(5),
        tags: vec!["tag".to_owned()],
        ..Default::default()
    });
    let wire = serde_json::to_value(&full).unwrap();
    assert_eq!(wire["channel"], "Channel");
    assert_eq!(wire["view_count"], 5);
    assert_eq!(wire["tags"], serde_json::json!(["tag"]));
    let back: YoutubeVideo = serde_json::from_value(wire).unwrap();
    assert_eq!(back, full);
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
        SignInOffer::LeftOut,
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
        .write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    // Leave the video connection unanswered until the decision is made.
    let decision = result.recv_timeout(Duration::from_secs(1));
    drop(video);
    worker.join().unwrap();
    assert_eq!(decision.unwrap(), StreamCheck::Refused(503));
}

#[test]
fn only_a_refusal_can_decide_the_pair_on_the_first_response() {
    for first in [Some(200), Some(206), Some(503), None] {
        assert_eq!(
            check_responses([first, Some(403)]),
            StreamCheck::Refused(403)
        );
        assert_eq!(check_responses([first, Some(206)]), StreamCheck::Served);
    }
}

#[cfg(unix)]
mod fake_yt_dlp {
    use super::*;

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
    *) sleep 600 ;;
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
  ls -ln "$cookies" | cut -c1-10 > "$dir/seen-mode"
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
  *"player_client=tv_samsung,tv"*)
    if [ -f "$dir/tv-format-miss" ]; then
      printf 'ERROR: [youtube] x: Requested format is not available.\n' >&2; exit 1
    fi
    if [ -f "$dir/tv-720p" ]; then
      printf '{"title":"Reduced","duration":30,"url":"http://127.0.0.1:9/v720.mp4","vcodec":"avc1","acodec":"mp4a","height":720}\n'
      exit 0
    fi
    if [ -f "$dir/tv-360p" ]; then
      printf '{"title":"Degraded 360p","duration":30,"url":"http://127.0.0.1:9/v360.mp4","vcodec":"avc1","acodec":"mp4a","height":360}\n'
      exit 0
    fi
    if [ -f "$dir/tv-272p" ]; then
      printf '{"title":"Degraded 272p","duration":30,"url":"http://127.0.0.1:9/v272.mp4","vcodec":"avc1","acodec":"mp4a","height":272}\n'
      exit 0
    fi
    if [ -f "$dir/tv-live-360p" ]; then
      printf '{"title":"Live 360p","is_live":true,"url":"http://127.0.0.1:9/live.m3u8","vcodec":"avc1","acodec":"mp4a","height":360}\n'
      exit 0
    fi
    if [ -f "$dir/tv-works" ]; then ok; fi; wall ;;
  *"player_client=visionos,android_vr,"*)
    if [ -f "$dir/alt-1080p" ]; then
      printf '{"title":"Upgraded 1080p","duration":30,"url":"http://127.0.0.1:9/v1080.mp4","vcodec":"avc1","acodec":"mp4a","height":1080}\n'
      exit 0
    fi
    if [ -f "$dir/alt-after-primary-works" ]; then ok; fi; wall ;;
  *"player_client=android_vr,web_embedded,"*) if [ -f "$dir/alt-after-guest-works" ]; then ok; fi; wall ;;
  *"--js-runtimes"*) if [ -f "$dir/js-works" ]; then ok; fi; wall ;;
esac
if [ -f "$dir/default-refused-stream" ]; then
  printf '{"title":"Refused","duration":5,"url":"http://127.0.0.1:9/refused.mp4"}\n'
  exit 0
fi
wall
"#;

    /// Extractor budget for tests that never expect a timeout. It only stops
    /// a genuinely hung run. A tight budget turned host stalls into failures:
    /// on a loaded shared CI runner, both cookie tests saw their fake script
    /// pass 10 s and failed together (#1362). Tests that exercise timeouts
    /// pass their own short budget.
    const HUNG_RUN_LIMIT: Duration = Duration::from_secs(120);

    struct Fake {
        root: tempfile::TempDir,
        executable: PathBuf,
    }

    impl Fake {
        fn new() -> Self {
            let root = tempfile::tempdir().expect("tempdir");
            let executable = root.path().join("yt-dlp");
            okp_test_fixtures::write_executable(&executable, SCRIPT);
            Self { root, executable }
        }

        fn enable(&self, flag: &str) {
            fs::write(self.root.path().join(flag), "").expect("flag");
        }

        /// Replaces the default script with a custom one. It logs each run to
        /// `calls.log` next to the executable, like the default script.
        fn write_script(&self, script: &str) {
            okp_test_fixtures::write_executable(&self.executable, script);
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
            self.resolve_with_timeout(url, start, material, HUNG_RUN_LIMIT)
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
        // The default run hangs until its timeout, and the same timeout has to
        // cover the start and the answer of the alternative run. A loaded host
        // does not manage that in 300 ms, so a miss is retried on a longer one.
        // A chain that stops at the timeout fails on every one of them.
        let mut last = None;
        for timeout in [300, 2_400, 19_200].map(Duration::from_millis) {
            let fake = Fake::new();
            fake.enable("timeout-first");
            fake.enable("alternative-works");
            let outcome = fake.resolve_with_timeout(
                URL,
                AccessStep::Default,
                AccessMaterial::default(),
                timeout,
            );
            let calls = fake.calls().len();
            let settled = outcome.result.is_ok() && calls == 2;
            last = Some((outcome, calls));
            if settled {
                break;
            }
        }
        let (outcome, calls) = last.expect("at least one attempt");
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
        assert_eq!(calls, 2);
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
        // Print the actual result and runs on failure: a bare `matches!` hid
        // them when this test failed under parallel load (#1161).
        let calls = fake.calls();
        assert!(
            matches!(
                outcome.result,
                Err(UrlResolveError::NotPlayableMedia { .. })
            ),
            "expected the private-video error, got {:?} after {} run(s) {calls:?}, tried {:?}",
            outcome.result,
            calls.len(),
            outcome.tried,
        );
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(outcome.tried, [AccessStep::Default]);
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
    fn cancelling_during_the_probe_discards_the_stream_without_a_retry() {
        thread_local! {
            static CONTROL: Arc<ResolveControl> = Arc::new(ResolveControl::new());
        }
        let fake = Fake::new();
        fake.enable("default-refused-stream");
        let control = CONTROL.with(Arc::clone);
        let outcome = resolve_with_recovery(
            &fake.executable,
            URL,
            "best",
            HUNG_RUN_LIMIT,
            &control,
            AccessStep::Default,
            &AccessMaterial {
                stream_check: Some(|_| {
                    CONTROL.with(|control| control.cancel());
                    StreamCheck::Served
                }),
                ..AccessMaterial::default()
            },
            |_| {},
        );
        assert!(matches!(outcome.result, Err(UrlResolveError::Cancelled)));
        assert_eq!(fake.calls().len(), 1);
    }

    #[test]
    fn managed_runtime_uses_a_single_default_attempt_and_no_extra_access() {
        let fake = Fake::new();
        fake.enable("js-works");
        let runtime = AccessMaterial {
            js_runtime: js_runtime_args(Path::new("/opt/okp/deno")),
            js_on_default: true,
            ..AccessMaterial::default()
        };
        let outcome = fake.resolve(URL, AccessStep::Default, runtime.clone());
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(outcome.tried, [AccessStep::Default]);
        let calls = fake.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].contains("--format best --js-runtimes deno:/opt/okp/deno -- "));
        assert!(!calls[0].contains("--cookies"));
        assert!(!calls[0].contains("--extractor-args"));

        let other = Fake::new();
        let outcome = other.resolve("https://example.com/page", AccessStep::Default, runtime);
        assert_eq!(outcome.tried, [AccessStep::Default]);
        assert!(!other.calls()[0].contains("--js-runtimes"));
    }

    #[test]
    fn managed_runtime_keeps_the_refusal_check_and_skips_only_the_duplicate_attempt() {
        let fake = Fake::new();
        fake.enable("js-works");
        fake.enable("alternative-works");
        let outcome = fake.resolve(
            URL,
            AccessStep::Default,
            AccessMaterial {
                js_runtime: js_runtime_args(Path::new("/opt/okp/deno")),
                js_on_default: true,
                stream_check: Some(|_| StreamCheck::Refused(403)),
                ..AccessMaterial::default()
            },
        );
        assert!(matches!(
            outcome.result,
            Err(UrlResolveError::BotWall { .. })
        ));
        assert_eq!(
            outcome.tried,
            [AccessStep::Default, AccessStep::AlternativeClients]
        );
        let calls = fake.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls.iter().all(|call| call.contains("--js-runtimes")));
        assert!(calls[1].contains("player_client=tv,android_vr,"));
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

    fn managed(fake: &Fake) -> AccessMaterial {
        AccessMaterial {
            js_runtime: js_runtime_args(Path::new("/opt/okp/deno")),
            js_on_default: true,
            prefer_direct_vod: true,
            cache_dir: Some(fake.root.path().join("yt-cache")),
            cookie_dir: fake.cookie_dir(),
            ..AccessMaterial::default()
        }
    }

    fn open_managed(fake: &Fake, url: &str, material: &AccessMaterial) -> RecoveryOutcome {
        resolve_with_recovery(
            &fake.executable,
            url,
            url_resolver::DEFAULT_YTDL_FORMAT,
            HUNG_RUN_LIMIT,
            &Arc::new(ResolveControl::new()),
            AccessStep::Default,
            material,
            |_| {},
        )
    }

    #[test]
    fn parallel_guest_refusal_applies_quality_floor_to_the_short_cutoff() {
        for (first_height, hd_delay, expected_height) in
            [(360, "0.2", 1080), (360, "3", 1080), (720, "3", 720)]
        {
            let fake = Fake::new();
            fake.write_script(&format!(r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls.log"
case "$*" in
    *player_client=tv_samsung,tv*)
        # A sequential resolver cannot release this gate.
        for i in 1 2 3 4 5 6 7 8 9 10; do
            [ -f "$dir/recovery-started" ] && break
            sleep 0.1
        done
        [ -f "$dir/recovery-started" ] || exit 1
        height={first_height} ;;
    *player_client=android_vr,web_embedded*)
        touch "$dir/recovery-started"
        sleep {hd_delay}
        height=1080 ;;
    *) exit 1 ;;
esac
printf '{{"title":"Guest retry","duration":30,"url":"http://127.0.0.1:9/v.mp4","vcodec":"avc1","acodec":"mp4a","height":%s}}\n' "$height"
"#));
            let settings = AccessMaterial {
                parallel_guest_refusal: true,
                ..managed(&fake)
            };
            let outcome = open_managed(&fake, URL, &settings);
            assert_eq!(outcome.result.unwrap().video_height, Some(expected_height));
            assert_eq!(fake.calls().len(), 2);
            assert!(!outcome.recovered_hd);
        }
    }

    #[test]
    #[ignore = "experiment replay with scripted wall-clock delays"]
    fn replay_1871_guest_open_timings() {
        // The brief supplies intervals and counts. These representative times
        // are fixture inputs, including the two initial starts before late 403s.
        let clean_starts = [
            1100, 1140, 1180, 1210, 1240, 1270, 1300, 1330, 1360, 1390, 1430, 1470, 1500,
        ];
        // Refusal time, initial start (if already released), and mock passes.
        // Each pass specifies (reply delay in seconds, height), with 0 = bot wall.
        let refusals = [
            (1250, None, ("0.2", 360), ("2.4", 1080)),
            (1290, None, ("0.2", 480), ("2.4", 720)),
            (1330, None, ("0.2", 720), ("2.4", 1080)),
            (1380, None, ("0.2", 720), ("0.8", 1080)),
            (1430, None, ("0.2", 1080), ("2.4", 1080)),
            (2260, Some(1220), ("0.2", 360), ("2.4", 0)),
            (2450, Some(1480), ("0.2", 720), ("2.4", 720)),
        ];
        let rows = refusals.into_iter().chain([
            (0, None, ("0.2", 0), ("0.8", 0)),
            (1250, None, ("0.2", 0), ("0.8", 0)),
        ]);

        // A successful guest start is common input. For Base/A the original
        // extractor carries on from t=0. B discards it at 403 and runs a fresh
        // race. The wall at t=0 models an initial refusal by all clients.
        std::thread::scope(|scope| {
            let runs = ["Base", "A", "B"].map(|variant| {
                let rows = rows.clone();
                scope.spawn(move || {
                    for (index, start) in clean_starts.into_iter().enumerate() {
                        println!(
                            "1871 {variant} clean{} {start} - 1080 2",
                            index + 1
                        );
                    }
                    for (index, (refusal, started, primary, alternate)) in rows.enumerate() {
                        let fake = Fake::new();
                        let (primary_delay, primary_height) = primary;
                        let (alternate_delay, alternate_height) = alternate;
                        fake.write_script(&format!(
                            r#"#!/bin/sh
printf '%s\n' "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
    *player_client=tv_samsung,tv*|*player_client=tv_samsung,visionos*)
        sleep {primary_delay}
        height={primary_height} ;;
    *)
        sleep {alternate_delay}
        height={alternate_height} ;;
esac
if [ "$height" = 0 ]; then
    echo "ERROR: [youtube] Sign in to confirm you're not a bot." >&2
    exit 1
fi
printf '{{"title":"Offline replay","duration":30,"url":"http://127.0.0.1:9/v.mp4","vcodec":"avc1","acodec":"mp4a","height":%s}}\n' "$height"
"#
                        ));
                        let race = variant == "B" && refusal > 0;
                        let material = AccessMaterial {
                            recovery_first: variant == "A",
                            parallel_guest_refusal: race,
                            ..managed(&fake)
                        };
                        let begun = std::time::Instant::now();
                        let outcome = open_managed(&fake, URL, &material);
                        let resolve_ms = begun.elapsed().as_millis();
                        let ready = if race {
                            refusal + resolve_ms
                        } else {
                            refusal.max(resolve_ms)
                        };
                        let calls = 1 + usize::from(race) + fake.calls().len();
                        let label = if index < 7 { "refusal" } else { "wall" };
                        match outcome.result {
                            Ok(stream) => {
                                let start = started.unwrap_or(ready);
                                println!(
                                    "1871 {variant} {label}{} {start} {ready} {} {calls}",
                                    index + 1,
                                    stream.video_height.unwrap()
                                );
                            }
                            Err(UrlResolveError::BotWall { .. }) => {
                                println!("1871 {variant} {label}{} - - wall {calls}", index + 1);
                                assert!(index >= 7);
                            }
                            Err(err) => panic!("{variant} case {}: {err:?}", index + 1),
                        }
                    }
                })
            });
            for run in runs {
                run.join().unwrap();
            }
        });
    }

    #[test]
    fn paired_clients_open_once_and_only_skip_a_confirmed_guest_refusal() {
        let fake = Fake::new();
        fake.enable("tv-works");
        let settings = managed(&fake);
        let outcome = open_managed(&fake, URL, &settings);
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(outcome.tried, [AccessStep::Default]);
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].contains("--js-runtimes deno:/opt/okp/deno"));
        assert!(calls[0].contains("player_client=tv_samsung,tv"));
        assert!(calls[0].contains("--ignore-config"));
        assert!(calls[0].contains(&format!(
            "--cache-dir {}",
            settings.cache_dir.unwrap().display()
        )));

        for (refused, flag, clients) in [
            (
                false,
                "alt-after-primary-works",
                FALLBACK_AFTER_PRIMARY_CLIENTS,
            ),
            (
                true,
                "alt-after-guest-works",
                FALLBACK_AFTER_PRIMARY_AND_GUEST_CLIENTS,
            ),
        ] {
            let fake = Fake::new();
            fake.enable(flag);
            let refused_guest = Arc::new(AtomicBool::new(false));
            let mut material = managed(&fake);
            material.guest_visionos_replied = Some(Arc::clone(&refused_guest));
            let outcome = resolve_with_recovery(
                &fake.executable,
                URL,
                url_resolver::DEFAULT_YTDL_FORMAT,
                HUNG_RUN_LIMIT,
                &Arc::new(ResolveControl::new()),
                AccessStep::Default,
                &material,
                |step| {
                    if step == AccessStep::AlternativeClients {
                        refused_guest.store(refused, Ordering::Release);
                    }
                },
            );
            assert!(outcome.result.is_ok());
            assert_eq!(
                outcome.tried,
                [AccessStep::Default, AccessStep::AlternativeClients]
            );
            let calls = fake.calls();
            assert_eq!(calls.len(), 2);
            assert!(calls[1].contains(&format!("player_client={clients}")));
            assert!(!calls[1].contains("tv_samsung"));
        }
    }

    #[test]
    fn a_recent_hd_recovery_keeps_the_primary_clients_in_reserve() {
        for refused in [true, false] {
            let fake = Fake::new();
            let mut settings = managed(&fake);
            settings.recovery_first = true;
            settings.guest_visionos_replied = Some(Arc::new(AtomicBool::new(refused)));
            fake.enable("tv-works");
            let result = open_managed(&fake, URL, &settings);
            assert!(result.result.is_ok());
            assert!(!result.recovered_hd);
            let calls = fake.calls();
            assert_eq!(calls.len(), 2);
            assert!(calls[0].contains("player_client=android_vr,web_embedded,ios_producer"));
            assert!(!calls[0].contains("visionos"));
            assert!(calls[1].contains("player_client=tv_samsung,tv"));
            assert_eq!(calls[1].contains("visionos"), !refused);
            assert!(!calls[1].contains("android_vr"));
        }
    }

    /// The YouTube answers seen on the Linux Beta gate (#1377): every client
    /// hits the bot wall except `web_embedded`, which answers only when its
    /// client config is fetched (`player_skip=configs` makes it reply ERROR).
    const WEB_EMBEDDED_NEEDS_CONFIGS: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls.log"
case "$*" in
  *"player_skip=configs"*) ;;
  *"web_embedded"*)
    printf '{"title":"Recovered","duration":5,"url":"http://127.0.0.1:9/v.mp4"}\n'
    exit 0 ;;
esac
printf "ERROR: [youtube] k7RM-ot2NWY: Sign in to confirm you\342\200\231re not a bot. Use --cookies-from-browser or --cookies for the authentication.\n" >&2
exit 1
"#;

    #[test]
    fn a_recent_recovery_starts_with_web_embedded_and_its_client_configs() {
        for refused in [None, Some(true), Some(false)] {
            let fake = Fake::new();
            fake.write_script(WEB_EMBEDDED_NEEDS_CONFIGS);
            let mut settings = managed(&fake);
            settings.recovery_first = true;
            settings.guest_visionos_replied = refused.map(|r| Arc::new(AtomicBool::new(r)));
            let result = open_managed(&fake, URL, &settings);
            let calls = fake.calls();
            assert!(
                result.result.is_ok(),
                "{refused:?} {:?} {calls:?}",
                result.result
            );
            assert_eq!(calls.len(), 1, "{calls:?}");
            assert!(calls[0].contains("player_client=android_vr,web_embedded,"));
            assert!(!calls[0].contains("player_skip=configs"), "{calls:?}");
        }
        // The primary clients keep the faster configs skip.
        let fake = Fake::new();
        fake.write_script(WEB_EMBEDDED_NEEDS_CONFIGS);
        let result = open_managed(&fake, URL, &managed(&fake));
        assert!(result.result.is_ok(), "{:?}", result.result);
        let calls = fake.calls();
        assert!(calls[0].contains("player_client=tv_samsung,tv;player_skip=configs"));
        assert!(!calls[1].contains("player_skip=configs"), "{calls:?}");
    }

    /// Two connections in a row never answer, then a third one does. The script
    /// does the sum instead of the waiting: a run that would outlast the real
    /// lookup fails at once, any other answers at once.
    fn two_silent_connections() -> String {
        // What a lookup on a healthy network took when this was measured.
        const LOOKUP_MS: u64 = 7_000;
        format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
  *"player_skip=configs"*) [ -f "$(dirname "$0")/fast-refused" ] && exit 1 ;;
esac
seconds=0
while [ $# -gt 0 ]; do
  [ "$1" = "--socket-timeout" ] && seconds=$2
  shift
done
[ $((2 * seconds * 1000 + {LOOKUP_MS})) -lt {limit} ] || exit 1
printf '{{"title":"Signed in","duration":5,"url":"http://127.0.0.1:9/v.mp4"}}\n'
"#,
            limit = url_resolver::DEFAULT_RESOLVE_TIMEOUT_MS
        )
    }

    fn open_signed_in_over_silent_connections(fake: &Fake) -> (Option<String>, Vec<String>) {
        fake.write_script(&two_silent_connections());
        let outcome = resolve_with_recovery(
            &fake.executable,
            URL,
            url_resolver::DEFAULT_YTDL_FORMAT,
            HUNG_RUN_LIMIT,
            &Arc::new(ResolveControl::new()),
            AccessStep::SignedIn,
            &AccessMaterial {
                cookies: Some(vec![cookie(".youtube.com", "SAPISID", "secret")]),
                cookie_dir: fake.cookie_dir(),
                js_on_default: true,
                ..AccessMaterial::default()
            },
            |_| {},
        );
        let calls = fake.calls();
        let stream = outcome
            .result
            .unwrap_or_else(|error| panic!("{error:?} {calls:?}"));
        (stream.title, calls)
    }

    #[test]
    fn a_signed_in_open_outlives_two_silent_connections() {
        let (title, calls) = open_signed_in_over_silent_connections(&Fake::new());
        assert_eq!(title.as_deref(), Some("Signed in"));
        assert_eq!(calls.len(), 1, "{calls:?}");
    }

    #[test]
    fn the_full_signed_in_run_outlives_two_silent_connections_too() {
        let fake = Fake::new();
        fake.enable("fast-refused");
        let (title, calls) = open_signed_in_over_silent_connections(&fake);
        assert_eq!(title.as_deref(), Some("Signed in"));
        assert_eq!(calls.len(), 2, "{calls:?}");
    }

    #[test]
    fn standby_key_follows_the_recovery_clients_without_configs_skip() {
        let dir = tempfile::tempdir().unwrap();
        let fake_yt = dir.path().join("yt-dlp");
        let js_rt = js_runtime_args(Path::new("/opt/okp/deno"));
        let key = |recovery_first| {
            public_vod_standby_key(
                &fake_yt,
                url_resolver::DEFAULT_YTDL_FORMAT,
                Some(&dir.path().join("cache")),
                Some(&dir.path().join("deno-cache")),
                &js_rt,
                &[],
                recovery_first,
            )
            .args
        };
        assert!(
            key(true)
                .iter()
                .any(|arg| arg == "youtube:player_client=android_vr,web_embedded,ios_producer,tv_embedded,android_sdkless"),
            "{:?}",
            key(true)
        );
        assert!(key(true).iter().all(|arg| !arg.contains("player_skip")));
        assert!(
            key(false)
                .iter()
                .any(|arg| arg == "youtube:player_client=tv_samsung,tv;player_skip=configs")
        );
    }

    #[test]
    fn reduced_formats_do_not_hide_hd_or_discard_a_working_vod() {
        for flag in ["tv-360p", "tv-272p", "tv-720p", "tv-format-miss"] {
            let fake = Fake::new();
            fake.enable(flag);
            fake.enable("alt-1080p");
            let result = open_managed(&fake, URL, &managed(&fake));
            assert_eq!(result.result.unwrap().video_height, Some(1080), "{flag}");
            assert_eq!(fake.calls().len(), 2);
        }
        let genuine = Fake::new();
        genuine.enable("tv-360p");
        let result = open_managed(&genuine, URL, &managed(&genuine));
        assert_eq!(result.result.unwrap().video_height, Some(360));
        assert_eq!(genuine.calls().len(), 2);

        let unavailable = Fake::new();
        unavailable.enable("alt-1080p");
        let result = open_managed(
            &unavailable,
            "https://www.youtube.com/watch?v=privateABCD",
            &managed(&unavailable),
        );
        assert!(matches!(
            result.result,
            Err(UrlResolveError::NotPlayableMedia { .. })
        ));
        assert_eq!(unavailable.calls().len(), 1);
    }

    #[test]
    fn paired_clients_respect_live_private_explicit_formats_and_other_sites() {
        let live = Fake::new();
        live.enable("tv-live-360p");
        live.enable("alt-1080p");
        assert!(
            open_managed(&live, URL, &managed(&live))
                .result
                .unwrap()
                .is_live
        );
        assert_eq!(live.calls().len(), 1);
        for (url, hidden, custom) in [
            ("https://www.youtube.com/live/yAOEZbQL2H0", false, false),
            (URL, true, false),
            (URL, false, true),
            ("https://example.com/video", false, false),
        ] {
            let fake = Fake::new();
            fake.enable("js-works");
            let mut opts = managed(&fake);
            opts.recovery_first = true;
            opts.no_cache = hidden;
            if custom {
                assert!(fake.resolve(url, AccessStep::Default, opts).result.is_ok());
            } else {
                let _ = open_managed(&fake, url, &opts);
            }
            let calls = fake.calls();
            assert_eq!(calls.len(), 1, "{calls:?}");
            assert!(!calls[0].contains("--extractor-args"));
            assert_eq!(calls[0].contains("--no-cache-dir"), hidden);
            if hidden || !youtube_open::is_youtube_url(url) {
                assert!(!calls[0].contains("--cache-dir"));
            }
        }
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

    #[test]
    fn cookies_withdrawn_while_they_are_used_leave_the_steps_that_were_passed_over() {
        let fake = Fake::new();
        // The runtime step asks for a sign-in, which leads past the other clients.
        fake.write_script(
            r#"#!/bin/sh
dir=$(dirname "$0")
echo "$*" >> "$dir/calls.log"
case "$*" in
  *--cookies-from-browser*) : > "$dir/signed"; exec sleep 600 ;;
  *player_client=*) printf '{"title":"Other clients","duration":5,"url":"http://127.0.0.1:9/a.mp4"}'; exit 0 ;;
  *--js-runtimes*) echo "ERROR: [youtube] yAOEZbQL2H0: Sign in to confirm your age." >&2; exit 1 ;;
esac
echo "ERROR: [youtube] yAOEZbQL2H0: Sign in to confirm you're not a bot." >&2
exit 1
"#,
        );
        let control = Arc::new(ResolveControl::new());
        let (withdraw, signed) = (Arc::clone(&control), fake.root.path().join("signed"));
        let viewer = std::thread::spawn(move || {
            let limit = Instant::now() + HUNG_RUN_LIMIT;
            while !signed.exists() && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(5));
            }
            withdraw.withdraw_viewer_cookies();
        });
        let resolve = |control: &Arc<ResolveControl>| {
            resolve_with_recovery(
                &fake.executable,
                URL,
                "best",
                HUNG_RUN_LIMIT,
                control,
                AccessStep::Default,
                &AccessMaterial {
                    external_cookies: Some(ExternalCookies::Browser("firefox".to_owned())),
                    js_runtime: js_runtime_args(Path::new("/opt/okp/deno")),
                    cookie_dir: fake.cookie_dir(),
                    ..AccessMaterial::default()
                },
                |_| {},
            )
        };
        let outcome = resolve(&control);
        viewer.join().unwrap();
        let title = outcome.result.expect("the other clients open it").title;
        assert_eq!(title.as_deref(), Some("Other clients"));
        assert!(!outcome.tried.contains(&AccessStep::SignedIn));
        let signed_runs =
            |calls: &[String]| calls.iter().filter(|c| c.contains("--cookies")).count();
        assert_eq!(signed_runs(&fake.calls()), 1);

        // Withdrawn before: nothing starts with them at all.
        let control = Arc::new(ResolveControl::new());
        control.withdraw_viewer_cookies();
        assert!(resolve(&control).result.is_ok());
        assert_eq!(signed_runs(&fake.calls()), 1);
    }

    #[test]
    fn public_probe_handoff_returns_on_headers_and_single_track_refusal_never_masks_as_served() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        fn mp4_head_frame() -> Vec<u8> {
            let mut out = vec![0xAB; 4096];
            let head = b"\x00\x00\x00\x10ftypisom\x00\x00\x00\x00";
            out[..head.len()].copy_from_slice(head);
            out
        }

        // The production budget is PROBE_TOTAL_TIMEOUT (3 s). This test asks what
        // the probe waits for, not how fast the host is, so it runs on a budget
        // no loaded runner uses up: a probe that waits for a peer that never
        // answers then takes all of it, and one that does not returns long before.
        const BUDGET: Duration = Duration::from_secs(60);

        // 1. Split video + audio whose bodies are held back after the headers
        // until the probe has returned, so the tracks it returns can only come
        // from the headers. A probe that needed a body byte would lose both
        // tracks to its body timeout (#1364).
        let spawn_delayed = |mime: &'static str, total_len: usize| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let (release, released) = std::sync::mpsc::channel::<()>();
            std::thread::spawn(move || {
                let Ok((mut conn, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut req = String::new();
                loop {
                    let n = reader.read_line(&mut req).unwrap_or(0);
                    if n == 0 || req.ends_with("\r\n\r\n") {
                        break;
                    }
                }
                let (s, e) = req
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|l| l.strip_prefix("range: bytes="))
                    .and_then(|r| r.split_once('-'))
                    .map(|(a, b)| {
                        (
                            a.trim().parse::<usize>().unwrap(),
                            b.trim().parse::<usize>().unwrap(),
                        )
                    })
                    .unwrap();
                let end = e.min(total_len - 1);
                let cl = end - s + 1;
                let _ = write!(
                    conn,
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nContent-Range: bytes {s}-{end}/{total_len}\r\nContent-Length: {cl}\r\nConnection: close\r\n\r\n"
                );
                let _ = conn.flush();
                // Returns once the test drops `release`.
                let _ = released.recv_timeout(BUDGET);
                let _ = conn.write_all(&mp4_head_frame());
            });
            (format!("http://{addr}/videoplayback"), release)
        };

        let mut stream = crate::url_resolver::parse_yt_dlp_json(
            r#"{"url":"https://r1.googlevideo.com/videoplayback","vcodec":"avc1","acodec":"mp4a"}"#,
            "https://www.youtube.com/watch?v=fixture0001",
        )
        .unwrap();
        let (video_url, release_video) = spawn_delayed("video/mp4", 600 * 1024);
        let (audio_url, release_audio) = spawn_delayed("audio/mp4", 300 * 1024);
        stream.media_url = video_url;
        stream.audio_url = Some(audio_url);
        stream.duration = Some(30.0);
        stream.media_content_length = Some(600 * 1024);
        stream.audio_content_length = Some(300 * 1024);

        let control = ResolveControl::new();
        let started = Instant::now();
        let (check, probed) = probe_public_vod_for_open_with_budget(&stream, &control, BUDGET);
        let elapsed = started.elapsed();
        drop((release_video, release_audio));
        assert_eq!(check, StreamCheck::Served);
        assert!(
            elapsed < BUDGET / 2,
            "probe must return on headers without waiting for the held body: {elapsed:?}"
        );
        let tracks = probed.expect("expected both open responses");
        assert_eq!(
            tracks.video.as_ref().unwrap().total_size_for_test(),
            Some(600 * 1024)
        );
        assert_eq!(
            tracks.audio.as_ref().unwrap().total_size_for_test(),
            Some(300 * 1024)
        );
        drop(tracks);

        // 2. Single-track refusal (403/410/429) must return Refused quickly even if peer stalls or drops first.
        for refused_status in [403u16, 410, 429] {
            let slow_v = TcpListener::bind("127.0.0.1:0").unwrap();
            let slow_addr = slow_v.local_addr().unwrap();
            // Leave the video connection queued and unanswered until the decision.
            let bad_a = TcpListener::bind("127.0.0.1:0").unwrap();
            let bad_addr = bad_a.local_addr().unwrap();
            std::thread::spawn(move || {
                if let Ok((mut conn, _)) = bad_a.accept() {
                    // Closing with an unread request can reset the connection and
                    // discard the refusal before the client receives its status.
                    conn.set_read_timeout(Some(BUDGET)).unwrap();
                    let mut reader = BufReader::new(&mut conn);
                    let mut headers = String::new();
                    while !headers.ends_with("\r\n\r\n") {
                        assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
                    }
                    write!(
                        conn,
                        "HTTP/1.1 {refused_status} Refused\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                }
            });

            stream.media_url = format!("http://{slow_addr}/v");
            stream.audio_url = Some(format!("http://{bad_addr}/a"));
            let t0 = Instant::now();
            let (check, probed) = probe_public_vod_for_open_with_budget(&stream, &control, BUDGET);
            let elapsed = t0.elapsed();
            drop(slow_v);
            assert_eq!(check, StreamCheck::Refused(refused_status));
            assert!(probed.is_none());
            // The slow peer never answers, so waiting on it costs the budget.
            assert!(
                elapsed < BUDGET / 2,
                "refusal took {elapsed:?} waiting on slow peer"
            );
        }
    }

    #[test]
    fn public_probe_handoff_aborts_on_cancel_and_rejects_overflow_or_bad_headers() {
        use std::net::TcpListener;

        let hung = TcpListener::bind("127.0.0.1:0").unwrap();
        let hung_addr = hung.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((_conn, _)) = hung.accept() {
                std::thread::sleep(Duration::from_secs(5));
            }
        });
        let mut stream = crate::url_resolver::parse_yt_dlp_json(
            r#"{"url":"https://r1.googlevideo.com/videoplayback","vcodec":"avc1","acodec":"mp4a"}"#,
            "https://www.youtube.com/watch?v=fixture0001",
        )
        .unwrap();
        stream.media_url = format!("http://{hung_addr}/v");
        stream.duration = Some(15.0);

        let control = Arc::new(ResolveControl::new());
        let cancel_handle = Arc::clone(&control);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            cancel_handle.cancel();
        });
        let started = Instant::now();
        let (_, probed) = probe_public_vod_for_open_with_control(&stream, &control);
        assert!(probed.is_none());
        // The hung peer holds the socket for 5 s and the probe budget is
        // PROBE_TOTAL_TIMEOUT (3 s); cancel fires at 40 ms. Any bound well under
        // the budget proves cancel aborted the probe, so leave headroom for
        // scheduler stalls on shared CI runners (#1341).
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "cancel took {:?} to abort hung probe",
            started.elapsed()
        );

        let spawn_raw = |raw_headers: String| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            std::thread::spawn(move || {
                if let Ok((mut conn, _)) = listener.accept() {
                    let _ = conn.write_all(raw_headers.as_bytes());
                }
            });
            format!("http://{addr}/videoplayback")
        };

        let fresh = ResolveControl::new();
        for (bad_url, cl) in [
            (
                spawn_raw("HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-18446744073709551615/*\r\nConnection: close\r\n\r\n".into()),
                Some(64 * 1024),
            ),
            (
                spawn_raw("HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-99999999/100000000\r\nContent-Length: 100000000\r\nConnection: close\r\n\r\n".into()),
                Some(64 * 1024),
            ),
            (
                spawn_raw("HTTP/1.1 206 Partial Content\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Range: bytes 0-63/64\r\nContent-Length: 64\r\nConnection: close\r\n\r\n".into()),
                Some(64),
            ),
        ] {
            stream.media_url = bad_url;
            stream.media_content_length = cl;
            let (check, probed) = probe_public_vod_for_open_with_control(&stream, &fresh);
            assert_eq!(check, StreamCheck::Served);
            assert!(probed.is_none());
        }
    }

    #[test]
    fn public_probe_handoff_enforces_hard_pair_header_deadline() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        // Peers hold their connection until the test ends (or this long), so a
        // probe that waited for one instead of its own deadline takes HELD.
        const HELD: Duration = Duration::from_secs(60);
        let stop = Arc::new(AtomicBool::new(false));
        let hold = |stop: &AtomicBool| {
            let until = Instant::now() + HELD;
            while !stop.load(Ordering::Acquire) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let spawn_hung_headers = || {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                if let Ok((_conn, _)) = listener.accept() {
                    hold(&stop);
                }
            });
            format!("http://{addr}/videoplayback")
        };
        let spawn_fast_video = || {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let Ok((mut conn, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut req = String::new();
                while reader.read_line(&mut req).unwrap_or(0) > 0 && !req.ends_with("\r\n\r\n") {}
                let _ = write!(
                    conn,
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-1023/102400\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n"
                );
                let _ = conn.flush();
                hold(&stop);
            });
            format!("http://{addr}/videoplayback")
        };
        // Never before the deadline, and never on the hung peer's terms.
        let assert_deadline = |what: &str, elapsed: Duration, budget: Duration| {
            assert!(
                elapsed >= budget - Duration::from_millis(50) && elapsed < budget + HELD / 2,
                "{what} missed the {budget:?} pair deadline: {elapsed:?}"
            );
        };

        let mut single = crate::url_resolver::parse_yt_dlp_json(
            r#"{"url":"https://r1.googlevideo.com/videoplayback","vcodec":"avc1","acodec":"mp4a"}"#,
            "https://www.youtube.com/watch?v=fixture0001",
        )
        .unwrap();
        single.media_url = spawn_hung_headers();
        single.duration = Some(15.0);

        let control = ResolveControl::new();
        let budget = Duration::from_millis(350);
        let t0 = Instant::now();
        let (check, probed) = probe_public_vod_for_open_with_budget(&single, &control, budget);
        let elapsed = t0.elapsed();
        assert_eq!(check, StreamCheck::Served);
        assert!(probed.is_none());
        assert_deadline("single hung header", elapsed, budget);

        // The ready video track survives its hung sibling. "Ready" needs the
        // video headers to arrive within the budget, which a loaded host does
        // not manage in 350 ms, so a miss is retried on a longer budget. A probe
        // that drops a ready track fails on every one of them.
        single.media_content_length = Some(102_400);
        let mut tracks = None;
        for budget in [350, 1_400, 5_600, 22_400].map(Duration::from_millis) {
            single.media_url = spawn_fast_video();
            single.audio_url = Some(spawn_hung_headers());
            let started = Instant::now();
            let (check, probed) = probe_public_vod_for_open_with_budget(&single, &control, budget);
            let elapsed = started.elapsed();
            assert_eq!(check, StreamCheck::Served);
            assert_deadline("split pair with hung sibling", elapsed, budget);
            tracks = probed;
            if tracks.is_some() {
                break;
            }
        }
        stop.store(true, Ordering::Release);
        let tracks = tracks.expect("ready video track should survive sibling timeout");
        assert!(tracks.video.is_some());
        assert!(tracks.audio.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn capture_public_vod_probe_falls_back_to_short_probe_when_capture_disallowed() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::sync::Mutex;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let ranges = Arc::new(Mutex::new(Vec::<String>::new()));
        let ranges_srv = Arc::clone(&ranges);

        let srv = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::Acquire) {
                if let Ok((mut conn, _)) = listener.accept() {
                    let _ = conn.set_nonblocking(false);
                    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut reader = BufReader::new(conn.try_clone().unwrap());
                    let mut req = String::new();
                    while reader.read_line(&mut req).unwrap_or(0) > 0 && !req.ends_with("\r\n\r\n")
                    {
                    }
                    let range_hdr = req
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|l| l.strip_prefix("range:"))
                        .map(|v| v.trim().to_owned())
                        .unwrap_or_default();
                    ranges_srv.lock().unwrap().push(range_hdr);
                    let _ = write!(
                        conn,
                        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("yt-dlp");
        let script = format!(
            "#!/bin/sh\nprintf '{{\"title\":\"Refused\",\"duration\":30,\"url\":\"http://{addr}/videoplayback\",\"vcodec\":\"avc1\",\"acodec\":\"mp4a\"}}\\n'\n"
        );
        okp_test_fixtures::write_executable(&exe, script);

        let watch_url = "https://www.youtube.com/watch?v=fixture0001";
        let custom_fmt = resolve_with_recovery(
            &exe,
            watch_url,
            "bestvideo+bestaudio",
            HUNG_RUN_LIMIT,
            &Arc::new(ResolveControl::new()),
            AccessStep::AlternativeClients,
            &AccessMaterial {
                capture_public_vod_probe: true,
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            |_| {},
        );
        assert!(matches!(
            custom_fmt.result,
            Err(UrlResolveError::BotWall { .. })
        ));
        assert!(custom_fmt.probed_tracks.is_none());

        let no_cache_run = resolve_with_recovery(
            &exe,
            watch_url,
            url_resolver::DEFAULT_YTDL_FORMAT,
            HUNG_RUN_LIMIT,
            &Arc::new(ResolveControl::new()),
            AccessStep::AlternativeClients,
            &AccessMaterial {
                capture_public_vod_probe: true,
                no_cache: true,
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            |_| {},
        );
        for confirm_at_open in [false, true] {
            let confirmed = Arc::new(AtomicBool::new(false));
            let outcome = resolve_with_recovery(
                &exe,
                watch_url,
                url_resolver::DEFAULT_YTDL_FORMAT,
                HUNG_RUN_LIMIT,
                &Arc::new(ResolveControl::new()),
                AccessStep::AlternativeClients,
                &AccessMaterial {
                    capture_public_vod_probe: true,
                    dialog_confirmed: Some(Arc::clone(&confirmed)),
                    ..AccessMaterial::default()
                },
                |_| confirmed.store(confirm_at_open, Ordering::Release),
            );
            assert!(matches!(
                outcome.result,
                Err(UrlResolveError::BotWall { .. })
            ));
            assert!(outcome.probed_tracks.is_none());
        }
        stop.store(true, Ordering::Release);
        srv.join().unwrap();

        assert!(matches!(
            no_cache_run.result,
            Err(UrlResolveError::BotWall { .. })
        ));
        assert!(no_cache_run.probed_tracks.is_none());
        let seen = ranges.lock().unwrap().clone();
        assert_eq!(
            seen,
            [
                "bytes=0-1023",
                "bytes=0-1023",
                "bytes=0-1023",
                "bytes=0-524287"
            ],
            "only a confirmed public Open may request the first playback range"
        );
    }

    #[cfg(unix)]
    #[test]
    fn public_open_sets_deno_dir_in_allowed_cache_dir_and_disables_update_check() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("yt-dlp");
        let log = dir.path().join("env.log");
        let script = format!(
            "#!/bin/sh\nprintf 'args=%s|deno=%s|noupdate=%s\\n' \"$*\" \"${{DENO_DIR:-}}\" \"${{DENO_NO_UPDATE_CHECK:-}}\" >> '{}'\nprintf '{{\"title\":\"OK\",\"duration\":30,\"url\":\"http://127.0.0.1:9/v.mp4\",\"vcodec\":\"avc1\",\"acodec\":\"mp4a\"}}\\n'\n",
            log.display()
        );
        okp_test_fixtures::write_executable(&exe, script);

        let yt_cache = dir.path().join("cache/yt-dlp");
        let deno_cache = dir.path().join("cache/deno");
        let outcome = resolve_with_recovery(
            &exe,
            "https://www.youtube.com/watch?v=fixture0001",
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(10),
            &Arc::new(ResolveControl::new()),
            AccessStep::Default,
            &AccessMaterial {
                js_runtime: js_runtime_args(Path::new("/opt/okp/deno")),
                js_on_default: true,
                cache_dir: Some(yt_cache.clone()),
                js_cache_dir: Some(deno_cache.clone()),
                stream_check: Some(|_| StreamCheck::Served),
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            |_| {},
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert!(yt_cache.is_dir());
        assert!(deno_cache.is_dir());

        let seen = fs::read_to_string(&log).unwrap();
        assert!(
            seen.contains(&format!("--cache-dir {}", yt_cache.display())),
            "{seen}"
        );
        assert!(seen.contains("--no-plugin-dirs"), "{seen}");
        assert!(
            seen.contains("--no-playlist") && !seen.contains("--ies"),
            "{seen}"
        );
        assert!(
            seen.contains(&format!("|deno={}|", deno_cache.display())),
            "{seen}"
        );
        assert!(seen.contains("|noupdate=1"), "{seen}");
    }

    #[cfg(unix)]
    #[test]
    fn private_and_authenticated_opens_isolate_deno_dir_into_ephemeral_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("yt-dlp");
        let log = dir.path().join("env.log");
        let script = format!(
            "#!/bin/sh\nprintf 'args=%s|deno=%s|noupdate=%s\\n' \"$*\" \"${{DENO_DIR:-}}\" \"${{DENO_NO_UPDATE_CHECK:-}}\" >> '{}'\nprintf '{{\"title\":\"OK\",\"duration\":30,\"url\":\"http://127.0.0.1:9/v.mp4\",\"vcodec\":\"avc1\",\"acodec\":\"mp4a\"}}\\n'\n",
            log.display()
        );
        okp_test_fixtures::write_executable(&exe, script);

        let forbidden_deno = dir.path().join("forbidden-deno");
        let forbidden_yt = dir.path().join("forbidden-yt");
        let cases = [
            AccessMaterial {
                no_cache: true,
                cache_dir: Some(forbidden_yt.clone()),
                js_cache_dir: Some(forbidden_deno.clone()),
                stream_check: Some(|_| StreamCheck::Served),
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            AccessMaterial {
                cookies: Some(vec![cookie(".youtube.com", "SAPISID", "abc")]),
                cache_dir: Some(forbidden_yt.clone()),
                js_cache_dir: Some(forbidden_deno.clone()),
                stream_check: Some(|_| StreamCheck::Served),
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            AccessMaterial {
                po_token: Some(PoToken {
                    video_id: "fixture0001".into(),
                    visitor_data: None,
                    content_token: "tok".into(),
                    session_token: None,
                }),
                cache_dir: Some(forbidden_yt.clone()),
                js_cache_dir: Some(forbidden_deno.clone()),
                stream_check: Some(|_| StreamCheck::Served),
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            AccessMaterial {
                external_cookies: Some(ExternalCookies::Browser("firefox".to_owned())),
                cache_dir: Some(forbidden_yt.clone()),
                js_cache_dir: Some(forbidden_deno.clone()),
                stream_check: Some(|_| StreamCheck::Served),
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
        ];

        for material in cases {
            let outcome = resolve_with_recovery(
                &exe,
                "https://www.youtube.com/watch?v=fixture0001",
                url_resolver::DEFAULT_YTDL_FORMAT,
                Duration::from_secs(10),
                &Arc::new(ResolveControl::new()),
                AccessStep::Default,
                &material,
                |_| {},
            );
            assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        }

        assert!(!forbidden_deno.exists());
        assert!(!forbidden_yt.exists());
        let recorded = fs::read_to_string(&log).unwrap();
        let lines: Vec<_> = recorded.lines().collect();
        assert_eq!(lines.len(), 4, "{recorded}");
        for line in lines {
            assert!(!line.contains("--cache-dir"), "{line}");
            let deno_val = line
                .split("|deno=")
                .nth(1)
                .and_then(|rest| rest.split('|').next())
                .unwrap_or_default();
            assert!(!deno_val.is_empty(), "expected isolated DENO_DIR: {line}");
            assert_ne!(deno_val, forbidden_deno.to_string_lossy());
            assert!(
                !Path::new(deno_val).exists(),
                "ephemeral DENO_DIR must be cleaned up on return: {deno_val}"
            );
            assert!(line.contains("|noupdate=1"), "{line}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn standby_batch_worker_resolves_public_vod_without_spawning_new_process_and_falls_back_on_mismatch()
     {
        use std::sync::Mutex;

        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("yt-dlp");
        let spawn_log = dir.path().join("spawns.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{}'
case "$*" in
  *"--batch-file -"*)
    if ! IFS= read -r batch_url; then
      exit 1
    fi
    printf '{{"title":"Standby Clip","duration":45,"url":"http://127.0.0.1:9/standby.mp4","vcodec":"avc1","acodec":"mp4a"}}\n'
    ;;
  *)
    printf '{{"title":"Fresh Spawn","duration":45,"url":"http://127.0.0.1:9/fresh.mp4","vcodec":"avc1","acodec":"mp4a"}}\n'
    ;;
esac
"#,
            spawn_log.display()
        );
        okp_test_fixtures::write_executable(&exe, script);

        let yt_cache = dir.path().join("cache/yt-dlp");
        let deno_cache = dir.path().join("cache/deno");
        let js_rt = js_runtime_args(Path::new("/opt/okp/deno"));
        let key = public_vod_standby_key(
            &exe,
            url_resolver::DEFAULT_YTDL_FORMAT,
            Some(&yt_cache),
            Some(&deno_cache),
            &js_rt,
            &[],
            false,
        );
        let holder: url_resolver::SharedStandby = Arc::new(Mutex::new(Some(
            url_resolver::StandbyYtDlp::spawn(key).expect("standby spawns"),
        )));

        let material = AccessMaterial {
            js_runtime: js_rt.clone(),
            js_on_default: true,
            prefer_direct_vod: true,
            cache_dir: Some(yt_cache.clone()),
            js_cache_dir: Some(deno_cache.clone()),
            standby: Some(Arc::clone(&holder)),
            stream_check: Some(|_| StreamCheck::Served),
            cookie_dir: dir.path().join("cookies"),
            ..AccessMaterial::default()
        };

        // 1. First public VOD claims the pre-spawned standby (zero additional process spawns).
        let first = resolve_with_recovery(
            &exe,
            "https://www.youtube.com/watch?v=fixture0001",
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(10),
            &Arc::new(ResolveControl::new()),
            AccessStep::Default,
            &material,
            |_| {},
        );
        let first_stream = first.result.expect("standby resolves first public open");
        assert_eq!(first_stream.title.as_deref(), Some("Standby Clip"));
        assert!(
            holder.lock().unwrap().is_none(),
            "standby must be consumed after one claim"
        );

        // 2. Private open must NEVER consume an eligible public standby in holder.
        let key2 = public_vod_standby_key(
            &exe,
            url_resolver::DEFAULT_YTDL_FORMAT,
            Some(&yt_cache),
            Some(&deno_cache),
            &js_rt,
            &[],
            false,
        );
        *holder.lock().unwrap() =
            Some(url_resolver::StandbyYtDlp::spawn(key2).expect("standby respawns"));
        let priv_out = resolve_with_recovery(
            &exe,
            "https://www.youtube.com/watch?v=fixture0002",
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(10),
            &Arc::new(ResolveControl::new()),
            AccessStep::Default,
            &AccessMaterial {
                no_cache: true,
                standby: Some(Arc::clone(&holder)),
                ..material.clone()
            },
            |_| {},
        );
        assert_eq!(
            priv_out
                .result
                .expect("private open succeeds")
                .title
                .as_deref(),
            Some("Fresh Spawn")
        );
        assert!(
            holder.lock().unwrap().is_some(),
            "Private open must leave standby untouched"
        );

        // 3. Mismatched recovery_first key leaves unmatched standby in place and falls back cleanly.
        let mismatch = resolve_with_recovery(
            &exe,
            "https://www.youtube.com/watch?v=fixture0003",
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(10),
            &Arc::new(ResolveControl::new()),
            AccessStep::Default,
            &AccessMaterial {
                recovery_first: true,
                ..material
            },
            |_| {},
        );
        assert_eq!(
            mismatch
                .result
                .expect("mismatch falls back")
                .title
                .as_deref(),
            Some("Fresh Spawn")
        );
        drop(holder);

        let log = fs::read_to_string(&spawn_log).unwrap();
        let batch_lines = log.lines().filter(|l| l.contains("--batch-file -")).count();
        assert_eq!(
            batch_lines, 2,
            "only the 2 standby spawns should exist: {log}"
        );
    }

    #[test]
    fn managed_video_links_keep_builtin_extractors_for_guest_standby_and_account() {
        use std::sync::Mutex;

        // A video with list= needs youtube:tab or a short-link redirect before
        // youtube can open it. Model the dispatch, not a playlist expansion.
        let fake = Fake::new();
        fs::write(
            &fake.executable,
            r#"#!/bin/sh
args="$*"
case "$args" in
  *"--batch-file -"*) IFS= read -r url || exit 1 ;;
  *) for url in "$@"; do :; done ;;
esac
printf '%s\n' "$args" >> "$(dirname "$0")/calls.log"
case "$url" in
  *"list="*) case "$args" in *"--ies youtube"*) exit 2 ;; esac ;;
esac
printf '{"title":"%s","duration":20,"url":"http://127.0.0.1:9/v.mp4","vcodec":"avc1","acodec":"mp4a","height":1080}\n' "$url"
"#,
        )
        .unwrap();
        for url in [
            "https://www.youtube.com/watch?v=fixture0001&list=PLfixture0001&index=2",
            "https://music.youtube.com/watch?v=fixture0001&list=RDAMVMfixture0001",
            "https://youtu.be/fixture0001?list=PLfixture0001",
            "https://www.youtube.com/watch?v=fixture0001",
            "https://music.youtube.com/watch?v=fixture0001",
            "https://www.youtube.com/shorts/fixture0001",
            "https://www.youtube.com/live/fixture0001",
        ] {
            for step in [AccessStep::Default, AccessStep::SignedIn] {
                let mut material = managed(&fake);
                let signed = step == AccessStep::SignedIn;
                if signed {
                    material.cookies = Some(vec![cookie(".youtube.com", "SAPISID", "fixture")]);
                }
                let result = fake.resolve(url, step, material);
                assert_eq!(result.tried, [step]);
                assert_eq!(result.result.unwrap().title.as_deref(), Some(url));
                let args = fake.calls().pop().unwrap();
                assert!(args.ends_with(&format!("-- {url}")), "{args}");
                assert_eq!(args.contains("--cookies "), signed);
                assert!(args.contains("--no-plugin-dirs") && args.contains("--no-playlist"));
                assert!(!args.contains("--ies") && !args.contains("--use-extractors"));
            }
            if url.contains("/live/") {
                continue;
            }
            let mut material = managed(&fake);
            let key = public_vod_standby_key(
                &fake.executable,
                url_resolver::DEFAULT_YTDL_FORMAT,
                material.cache_dir.as_deref(),
                None,
                &material.js_runtime,
                &[],
                false,
            );
            let worker = url_resolver::StandbyYtDlp::spawn(key).unwrap();
            material.standby = Some(Arc::new(Mutex::new(Some(worker))));
            let result = open_managed(&fake, url, &material);
            assert_eq!(result.result.unwrap().title.as_deref(), Some(url));
            let args = fake.calls().pop().unwrap();
            assert!(args.contains("--batch-file -") && !args.contains("--cookies"));
            assert!(args.contains("--no-plugin-dirs") && args.contains("--no-playlist"));
            assert!(!args.contains("--ies") && !args.contains("--use-extractors"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn managed_youtube_video_disables_plugins_without_restricting_other_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("yt-dlp");
        let log = dir.path().join("args.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nprintf '{{\"title\":\"OK\",\"duration\":20,\"url\":\"http://127.0.0.1:9/v.mp4\",\"vcodec\":\"avc1\",\"acodec\":\"mp4a\"}}\\n'\n",
            log.display()
        );
        okp_test_fixtures::write_executable(&exe, script);

        let control = Arc::new(ResolveControl::new());
        let _ = resolve_with_recovery(
            &exe,
            "https://www.youtube.com/watch?v=fixture0001",
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(10),
            &control,
            AccessStep::Default,
            &AccessMaterial {
                prefer_direct_vod: true,
                stream_check: Some(|_| StreamCheck::Served),
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            |_| {},
        );
        let _ = resolve_with_recovery(
            &exe,
            "https://vimeo.com/123456",
            "best",
            Duration::from_secs(10),
            &control,
            AccessStep::Default,
            &AccessMaterial {
                prefer_direct_vod: true,
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            |_| {},
        );

        let lines: Vec<_> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("--no-plugin-dirs") && lines[0].contains("--no-playlist"));
        assert!(!lines[0].contains("--ies"));
        assert!(!lines[1].contains("--ies") && !lines[1].contains("--no-plugin-dirs"));
    }

    #[cfg(unix)]
    #[test]
    fn private_and_cookies_fail_closed_when_isolated_deno_tempdir_fails_without_touching_shared_cache()
     {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("yt-dlp");
        let call_log = dir.path().join("calls.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nprintf '{{\"title\":\"ShouldNotRun\",\"duration\":10,\"url\":\"http://127.0.0.1:9/v.mp4\"}}\\n'\n",
            call_log.display()
        );
        okp_test_fixtures::write_executable(&exe, script);

        let shared_yt = dir.path().join("shared-yt");
        let shared_deno = dir.path().join("shared-deno");
        let broken_parent = dir.path().join("not-a-directory");
        fs::write(&broken_parent, b"regular file").unwrap();

        let cases = [
            AccessMaterial {
                no_cache: true,
                cache_dir: Some(shared_yt.clone()),
                js_cache_dir: Some(shared_deno.clone()),
                cookie_dir: broken_parent.clone(),
                ..AccessMaterial::default()
            },
            AccessMaterial {
                cookies: Some(vec![cookie(".youtube.com", "SAPISID", "secret")]),
                cache_dir: Some(shared_yt.clone()),
                js_cache_dir: Some(shared_deno.clone()),
                cookie_dir: broken_parent.clone(),
                ..AccessMaterial::default()
            },
            AccessMaterial {
                external_cookies: Some(ExternalCookies::Browser("firefox".to_owned())),
                cache_dir: Some(shared_yt.clone()),
                js_cache_dir: Some(shared_deno.clone()),
                cookie_dir: broken_parent,
                ..AccessMaterial::default()
            },
        ];

        for material in cases {
            let outcome = resolve_with_recovery(
                &exe,
                "https://www.youtube.com/watch?v=fixture0001",
                url_resolver::DEFAULT_YTDL_FORMAT,
                Duration::from_secs(5),
                &Arc::new(ResolveControl::new()),
                AccessStep::Default,
                &material,
                |_| {},
            );
            assert!(
                matches!(outcome.result, Err(UrlResolveError::Failed { .. })),
                "expected fail-closed error, got {:?}",
                outcome.result
            );
        }

        assert!(
            !call_log.exists(),
            "yt-dlp must not run when isolated DENO_DIR creation fails"
        );
        assert!(!shared_yt.exists());
        assert!(!shared_deno.exists());
    }

    #[cfg(unix)]
    #[test]
    fn standby_worker_is_never_used_for_signed_in_cookies_or_private_opens() {
        use std::sync::Mutex;

        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("yt-dlp");
        let spawn_log = dir.path().join("spawns.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{}'
case "$*" in
  *"--batch-file -"*)
    sleep 30
    exit 0
    ;;
  *)
    printf '{{"title":"Fresh Auth","duration":30,"url":"http://127.0.0.1:9/v.mp4","vcodec":"avc1","acodec":"mp4a"}}\n'
    ;;
esac
"#,
            spawn_log.display()
        );
        okp_test_fixtures::write_executable(&exe, script);

        let yt_cache = dir.path().join("cache/yt-dlp");
        let deno_cache = dir.path().join("cache/deno");
        let js_rt = js_runtime_args(Path::new("/opt/okp/deno"));
        let key = public_vod_standby_key(
            &exe,
            url_resolver::DEFAULT_YTDL_FORMAT,
            Some(&yt_cache),
            Some(&deno_cache),
            &js_rt,
            &[],
            false,
        );
        let holder: url_resolver::SharedStandby = Arc::new(Mutex::new(Some(
            url_resolver::StandbyYtDlp::spawn(key).expect("spawn standby"),
        )));

        let base = AccessMaterial {
            js_runtime: js_rt,
            js_on_default: true,
            prefer_direct_vod: true,
            cache_dir: Some(yt_cache),
            js_cache_dir: Some(deno_cache),
            standby: Some(Arc::clone(&holder)),
            stream_check: Some(|_| StreamCheck::Served),
            cookie_dir: dir.path().join("cookies"),
            ..AccessMaterial::default()
        };

        for material in [
            AccessMaterial {
                cookies: Some(vec![cookie(".youtube.com", "SAPISID", "secret")]),
                ..base.clone()
            },
            AccessMaterial {
                external_cookies: Some(ExternalCookies::Browser("firefox".to_owned())),
                ..base.clone()
            },
            AccessMaterial {
                no_cache: true,
                ..base
            },
        ] {
            let outcome = resolve_with_recovery(
                &exe,
                "https://www.youtube.com/watch?v=fixture0001",
                url_resolver::DEFAULT_YTDL_FORMAT,
                Duration::from_secs(5),
                &Arc::new(ResolveControl::new()),
                AccessStep::Default,
                &material,
                |_| {},
            );
            assert_eq!(
                outcome
                    .result
                    .expect("auth/private resolves fresh")
                    .title
                    .as_deref(),
                Some("Fresh Auth")
            );
            assert!(
                holder.lock().unwrap().is_some(),
                "standby worker must remain untouched for cookies/external_cookies/private"
            );
        }
        drop(holder);
    }

    #[cfg(unix)]
    #[test]
    fn signed_in_capture_isolated_vod_probe_captures_isolated_handoff_and_excludes_private() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::sync::Mutex;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let ranges = Arc::new(Mutex::new(Vec::<String>::new()));
        let ranges_srv = Arc::clone(&ranges);
        let refuse_next = Arc::new(AtomicBool::new(false));
        let refuse_srv = Arc::clone(&refuse_next);

        let srv = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::Acquire) {
                if let Ok((mut conn, _)) = listener.accept() {
                    let _ = conn.set_nonblocking(false);
                    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut reader = BufReader::new(conn.try_clone().unwrap());
                    let mut req = String::new();
                    while reader.read_line(&mut req).unwrap_or(0) > 0 && !req.ends_with("\r\n\r\n")
                    {
                    }
                    let range_hdr = req
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|l| l.strip_prefix("range:"))
                        .map(|v| v.trim().to_owned())
                        .unwrap_or_default();
                    ranges_srv.lock().unwrap().push(range_hdr);
                    if refuse_srv.load(Ordering::Acquire) {
                        let _ = write!(
                            conn,
                            "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    } else {
                        let mut body = vec![b'x'; 512];
                        body[..16].copy_from_slice(b"\x00\x00\x00\x10ftypisom\x00\x00\x00\x00");
                        let _ = write!(
                            conn,
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-511/512\r\nContent-Length: 512\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                        );
                        let _ = conn.write_all(&body);
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("yt-dlp");
        let script = format!(
            "#!/bin/sh\nprintf '{{\"title\":\"Signed\",\"duration\":30,\"filesize\":512,\"url\":\"http://{addr}/videoplayback\",\"vcodec\":\"avc1\",\"acodec\":\"mp4a\"}}\\n'\n"
        );
        okp_test_fixtures::write_executable(&exe, script);

        let watch_url = "https://www.youtube.com/watch?v=fixture0001";
        let signed = resolve_with_recovery(
            &exe,
            watch_url,
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(10),
            &Arc::new(ResolveControl::new()),
            AccessStep::SignedIn,
            &AccessMaterial {
                capture_isolated_vod_probe: true,
                cookies: Some(vec![cookie(".youtube.com", "SAPISID", "secret")]),
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            |_| {},
        );
        assert!(signed.result.is_ok());
        let tracks = signed
            .probed_tracks
            .expect("signed-in open must capture isolated probe");
        assert!(tracks.is_isolated());
        drop(tracks);

        // Private opens (cookies: None, no_cache: true) must NOT capture a probe even when the flag is set.
        let priv_open = resolve_with_recovery(
            &exe,
            watch_url,
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(10),
            &Arc::new(ResolveControl::new()),
            AccessStep::Default,
            &AccessMaterial {
                capture_isolated_vod_probe: true,
                no_cache: true,
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            |_| {},
        );
        assert!(priv_open.result.is_ok());
        assert!(priv_open.probed_tracks.is_none());

        // 403 refusal on signed-in stream fails fast with BotWall without retry.
        refuse_next.store(true, Ordering::Release);
        let refused = resolve_with_recovery(
            &exe,
            watch_url,
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(10),
            &Arc::new(ResolveControl::new()),
            AccessStep::SignedIn,
            &AccessMaterial {
                capture_isolated_vod_probe: true,
                cookies: Some(vec![cookie(".youtube.com", "SAPISID", "secret")]),
                cookie_dir: dir.path().join("cookies"),
                ..AccessMaterial::default()
            },
            |_| {},
        );
        assert!(matches!(
            refused.result,
            Err(UrlResolveError::BotWall { .. })
        ));
        assert!(refused.probed_tracks.is_none());

        stop.store(true, Ordering::Release);
        srv.join().unwrap();
        let seen = ranges.lock().unwrap().clone();
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(seen[0], "bytes=0-511");
        assert_eq!(seen[1], "bytes=0-1023");
        assert_eq!(seen[2], "bytes=0-511");
    }

    #[test]
    fn standby_worker_matches_without_cache_dir_and_dead_standby_is_reaped() {
        let dir = okp_test_fixtures::unique_temp_dir("okp-standby-nocache");
        let calls_log = dir.path().join("calls.log");
        let fake_yt = dir.path().join("yt-dlp");
        okp_test_fixtures::write_executable(
            &fake_yt,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nprintf '{{\"title\":\"Standby Video\",\"duration\":30,\"url\":\"http://127.0.0.1:9/v.mp4\",\"ext\":\"mp4\"}}'\n",
                calls_log.display()
            ),
        );
        let format = url_resolver::DEFAULT_YTDL_FORMAT;
        let js_runtime = vec!["--js-runtimes".to_owned(), "deno:/usr/bin/deno".to_owned()];
        // Key with cache_dir = None must include --ignore-config matching resolve_with_recovery.
        let key_no_cache =
            public_vod_standby_key(&fake_yt, format, None, None, &js_runtime, &[], false);
        assert!(key_no_cache.args.contains(&"--ignore-config".to_owned()));
        assert!(key_no_cache.args.contains(&"--no-plugin-dirs".to_owned()));

        // A dead standby sitting in SharedStandby must be reaped when checked by a public open.
        let dead_yt = dir.path().join("dead-standby");
        okp_test_fixtures::write_executable(&dead_yt, "#!/bin/sh\nexit 0\n");
        let dead_key =
            public_vod_standby_key(&dead_yt, format, None, None, &js_runtime, &[], false);
        let dead_worker = url_resolver::StandbyYtDlp::spawn(dead_key).unwrap();
        let shared: url_resolver::SharedStandby =
            Arc::new(std::sync::Mutex::new(Some(dead_worker)));
        // Observe the exit without taking the entry. Only the public open
        // below may remove the mismatched worker from the shared slot.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !shared
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .is_expired_or_dead()
        {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "standby did not exit within 5 seconds"
            );
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
        let mat = AccessMaterial {
            prefer_direct_vod: true,
            js_on_default: true,
            js_runtime,
            standby: Some(Arc::clone(&shared)),
            ..AccessMaterial::default()
        };
        let control = Arc::new(ResolveControl::new());
        let outcome = resolve_with_recovery(
            &fake_yt,
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
            format,
            Duration::from_secs(5),
            &control,
            AccessStep::Default,
            &mat,
            |_| {},
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert!(
            shared.lock().unwrap().is_none(),
            "dead/expired standby entry must be proactively reaped on inspect"
        );
    }
    #[test]
    fn player_skip_configs_applies_to_managed_vod_and_standby_but_not_live_or_custom_format() {
        let dir = tempfile::tempdir().unwrap();
        let fake_yt = dir.path().join("yt-dlp");
        let js_rt = js_runtime_args(Path::new("/opt/okp/deno"));
        let standby_key = public_vod_standby_key(
            &fake_yt,
            url_resolver::DEFAULT_YTDL_FORMAT,
            Some(&dir.path().join("cache")),
            Some(&dir.path().join("deno-cache")),
            &js_rt,
            &[],
            false,
        );
        assert!(
            standby_key
                .args
                .iter()
                .any(|arg| arg == "youtube:player_client=tv_samsung,tv;player_skip=configs"),
            "{:?}",
            standby_key.args
        );

        let pub_fake = Fake::new();
        pub_fake.enable("tv-works");
        let pub_vod = open_managed(&pub_fake, URL, &managed(&pub_fake));
        assert!(pub_vod.result.is_ok(), "{:?}", pub_vod.result);
        assert!(
            pub_fake
                .calls()
                .iter()
                .any(|c| c.contains("youtube:player_client=tv_samsung,tv;player_skip=configs")),
            "{:?}",
            pub_fake.calls()
        );

        let fake = Fake::new();
        let mut opts = managed(&fake);
        opts.cookies = Some(vec![WebCookie {
            name: "SAPISID".to_owned(),
            value: "cookieval".to_owned(),
            domain: ".youtube.com".to_owned(),
            path: "/".to_owned(),
            secure: true,
            http_only: true,
            expires: None,
        }]);
        let vod = resolve_with_recovery(
            &fake.executable,
            URL,
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(5),
            &Arc::new(ResolveControl::new()),
            AccessStep::SignedIn,
            &opts,
            |_| {},
        );
        assert!(vod.result.is_ok(), "{:?}", vod.result);
        assert!(
            fake.calls()[0].contains("youtube:player_skip=configs"),
            "{:?}",
            fake.calls()
        );

        // Live URLs and custom formats must not inject player_skip=configs.
        let live_fake = Fake::new();
        let mut live_opts = managed(&live_fake);
        live_opts.cookies = opts.cookies.clone();
        let _ = resolve_with_recovery(
            &live_fake.executable,
            "https://www.youtube.com/live/yAOEZbQL2H0",
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(5),
            &Arc::new(ResolveControl::new()),
            AccessStep::SignedIn,
            &live_opts,
            |_| {},
        );
        assert!(!live_fake.calls()[0].contains("player_skip=configs"));

        let fmt_fake = Fake::new();
        let mut fmt_opts = managed(&fmt_fake);
        fmt_opts.cookies = opts.cookies;
        let _ = resolve_with_recovery(
            &fmt_fake.executable,
            URL,
            "bestvideo+bestaudio",
            Duration::from_secs(5),
            &Arc::new(ResolveControl::new()),
            AccessStep::SignedIn,
            &fmt_opts,
            |_| {},
        );
        assert!(!fmt_fake.calls()[0].contains("player_skip=configs"));
    }

    #[test]
    fn signed_in_retries_without_player_skip_configs_when_fast_signed_open_fails() {
        let fake = Fake::new();
        fake.write_script(
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
  *player_skip=configs*)
    echo "ERROR: [youtube] ysz5S6PUM-U: Requested format is not available." >&2
    exit 1
    ;;
esac
printf '{"id":"ysz5S6PUM-U","title":"Chilled Serenity #5","url":"https://example.invalid/signed.mp4","ext":"mp4"}'
"#,
        );
        let mut opts = managed(&fake);
        opts.cookies = Some(vec![WebCookie {
            name: "SID".to_owned(),
            value: "v".to_owned(),
            domain: ".youtube.com".to_owned(),
            path: "/".to_owned(),
            secure: true,
            http_only: true,
            expires: None,
        }]);
        let outcome = resolve_with_recovery(
            &fake.executable,
            "https://www.youtube.com/watch?v=ysz5S6PUM-U",
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(5),
            &Arc::new(ResolveControl::new()),
            AccessStep::SignedIn,
            &opts,
            |_| {},
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        let calls = fake.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].contains("--cookies"), "{calls:?}");
        assert!(
            calls[0].contains("youtube:player_skip=configs"),
            "{calls:?}"
        );
        assert!(calls[1].contains("--cookies"), "{calls:?}");
        assert!(!calls[1].contains("player_skip=configs"), "{calls:?}");
    }

    #[test]
    fn recovery_first_fallback_clients_keep_embed_configs_without_player_skip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake_yt = dir.path().join("yt-dlp");
        fs::write(&fake_yt, "#!/bin/sh\n").expect("write yt-dlp");
        let js_rt = vec![
            "--js-runtimes".to_owned(),
            format!("deno:{}", dir.path().join("deno").display()),
        ];

        let standby_recovery = public_vod_standby_key(
            &fake_yt,
            url_resolver::DEFAULT_YTDL_FORMAT,
            Some(&dir.path().join("cache")),
            Some(&dir.path().join("deno-cache")),
            &js_rt,
            &[],
            true,
        );
        assert!(
            standby_recovery.args.iter().any(|arg| arg
                == &format!("youtube:player_client={FALLBACK_AFTER_PRIMARY_AND_GUEST_CLIENTS}")),
            "{:?}",
            standby_recovery.args
        );
        assert!(
            !standby_recovery
                .args
                .iter()
                .any(|arg| arg.contains("player_skip=configs")),
            "{:?}",
            standby_recovery.args
        );

        let standby_primary = public_vod_standby_key(
            &fake_yt,
            url_resolver::DEFAULT_YTDL_FORMAT,
            Some(&dir.path().join("cache")),
            Some(&dir.path().join("deno-cache")),
            &js_rt,
            &[],
            false,
        );
        assert!(
            standby_primary
                .args
                .iter()
                .any(|arg| arg == "youtube:player_client=tv_samsung,tv;player_skip=configs"),
            "{:?}",
            standby_primary.args
        );

        let fake = Fake::new();
        fake.write_script(
            r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls.log"
case "$*" in
  *player_skip=configs*)
    printf "ERROR: [youtube] aqz-KE-bpKQ: Sign in to confirm you\342\200\231re not a bot.\n" >&2
    exit 1
    ;;
  *web_embedded*)
    printf '{"title":"Big Buck Bunny","duration":30,"url":"http://127.0.0.1:9/v.mp4","vcodec":"avc1","acodec":"mp4a","height":1080}\n'
    exit 0
    ;;
esac
exit 1
"#,
        );
        let mut opts = managed(&fake);
        opts.recovery_first = true;
        let outcome = resolve_with_recovery(
            &fake.executable,
            "https://www.youtube.com/watch?v=aqz-KE-bpKQ",
            url_resolver::DEFAULT_YTDL_FORMAT,
            Duration::from_secs(5),
            &Arc::new(ResolveControl::new()),
            AccessStep::Default,
            &opts,
            |_| {},
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(outcome.tried, [AccessStep::Default]);
        let calls = fake.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(
            calls[0].contains(&format!(
                "youtube:player_client={FALLBACK_AFTER_PRIMARY_AND_GUEST_CLIENTS}"
            )),
            "{calls:?}"
        );
        assert!(!calls[0].contains("player_skip=configs"), "{calls:?}");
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

#[test]
fn browse_sign_in_requires_login_info_and_an_apisid_cookie() {
    let now = 1_800_000_000;
    let stale_rotated = vec![
        cookie(".youtube.com", "__Secure-3PAPISID", "rotated"),
        cookie(".youtube.com", "PREF", "f6=40000000"),
    ];
    // The player-path check still accepts the leftover 3P cookie; the browse
    // check must not, because YouTube cleared LOGIN_INFO on logout.
    assert!(has_youtube_sign_in(&stale_rotated, now));
    assert!(!has_youtube_browse_sign_in(&stale_rotated, now));

    let login_only = vec![cookie(".youtube.com", "LOGIN_INFO", "AFmmF2sw")];
    assert!(!has_youtube_browse_sign_in(&login_only, now));

    for apisid in ["SAPISID", "__Secure-1PAPISID", "__Secure-3PAPISID"] {
        let live = vec![
            cookie(".youtube.com", "LOGIN_INFO", "AFmmF2sw"),
            cookie(".youtube.com", apisid, "sapisid"),
        ];
        assert!(has_youtube_browse_sign_in(&live, now), "{apisid}");
    }

    let mut expired_login = vec![
        cookie(".youtube.com", "LOGIN_INFO", "AFmmF2sw"),
        cookie(".youtube.com", "SAPISID", "sapisid"),
    ];
    expired_login[0].expires = Some(now as i64 - 1);
    assert!(!has_youtube_browse_sign_in(&expired_login, now));

    let google_only = vec![
        cookie(".google.com", "LOGIN_INFO", "AFmmF2sw"),
        cookie(".youtube.com", "SAPISID", "sapisid"),
    ];
    assert!(!has_youtube_browse_sign_in(&google_only, now));
}

#[test]
fn web_cookie_debug_never_prints_the_value() {
    let secret = cookie(".youtube.com", "__Secure-1PSIDTS", "sidts-secret-value");
    let text = format!("{secret:?} {:?}", vec![secret.clone()]);
    assert!(!text.contains("sidts-secret-value"), "{text}");
    assert!(text.contains("__Secure-1PSIDTS"));
    assert!(text.contains("<redacted>"));
    let deletion = cookie(".youtube.com", "LOGIN_INFO", "");
    assert!(format!("{deletion:?}").contains("value: \"\""));
}

#[test]
fn helium_cookie_spec_reads_its_chromium_user_data_dir() {
    let config = std::path::Path::new("/home/user/.config");
    let helium = config.join("net.imput.helium");
    assert_eq!(
        expand_browser_spec("helium", Some(config)),
        format!("chromium:{}", helium.display())
    );
    assert_eq!(
        expand_browser_spec("Helium:Profile 1", Some(config)),
        format!("chromium:{}", helium.join("Profile 1").display())
    );
    assert_eq!(expand_browser_spec("firefox", Some(config)), "firefox");
    assert_eq!(expand_browser_spec("helium", None), "helium");
    assert!(
        SUPPORTED_COOKIE_BROWSERS
            .iter()
            .any(|(id, _)| *id == "helium")
    );
}
