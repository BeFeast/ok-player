//! Classified, sanitized `yt-dlp` failures on the failure card and in the log
//! (#1251).

use super::*;

/// Private material a real `yt-dlp` failure can echo back.
const SECRETS: &[&str] = &[
    "SAPISIDvalue123",
    "ya29.SecretBearer",
    "AOq0QJ8wRQIgSignature",
    "Zm9vYmFyYmF6cXV4MTIzNDU2Nzg5MGFiY2RlZg",
    "si=sharetracker",
    "alice",
    "pot=MnNlY3JldA",
];

fn assert_clean(text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "{secret:?} leaked into {text:?}");
    }
}

fn assert_card_and_log_clean(error: &UrlResolveError) {
    let card = diagnose_resolve_error(error);
    for text in [&card.title, &card.message, &card.detail] {
        assert_clean(text);
    }
    assert_clean(&error.log_line());
}

#[test]
fn each_common_failure_has_its_own_class_on_the_card_and_in_the_log() {
    let cases: &[(&str, ExtractorFailureClass, &str)] = &[
        (
            "ERROR: [youtube] fixture0001: Sign in to confirm you\u{2019}re not a bot. \
             Use --cookies-from-browser or --cookies for the authentication.\n",
            ExtractorFailureClass::BotCheck,
            "YouTube blocked this video",
        ),
        (
            "ERROR: [youtube] fixture0001: Sign in to confirm your age. \
             This video may be inappropriate for some users.\n",
            ExtractorFailureClass::SignInRequired,
            "Sign-in required",
        ),
        (
            "ERROR: [facebook] 1: You need to log in to access this content\n",
            ExtractorFailureClass::SignInRequired,
            "Sign-in required",
        ),
        (
            "ERROR: [youtube] fixture0001: Private video. Sign in if you've been granted access to this video\n",
            ExtractorFailureClass::Unavailable,
            "No playable video found",
        ),
        (
            "ERROR: [youtube] fixture0001: Video unavailable. This video has been removed by the uploader\n",
            ExtractorFailureClass::Unavailable,
            "No playable video found",
        ),
        (
            "ERROR: [youtube] fixture0001: nsig extraction failed: Some formats may be missing\n",
            ExtractorFailureClass::OutdatedExtractor,
            "Update yt-dlp",
        ),
        (
            "ERROR: [generic] Unable to download webpage: <urlopen error [Errno -3] Temporary failure in name resolution>\n",
            ExtractorFailureClass::ExtractorError,
            "Playback failed",
        ),
    ];
    for (stderr, class, title) in cases {
        let error = classify_yt_dlp_stderr(stderr, Some(1));
        assert_eq!(error.failure_class(), *class, "{stderr}");
        let card = diagnose_resolve_error(&error);
        assert_eq!(card.title, *title, "{stderr}");
        let log = error.log_line();
        assert!(
            log.starts_with(&format!(
                "yt-dlp resolve failed: class={} reason=\"",
                class.as_str()
            )),
            "{log}"
        );
        if *class == ExtractorFailureClass::BotCheck {
            // The bot wall keeps its own wording on the card (#1117); only the
            // log carries yt-dlp's text.
            assert!(!card.message.contains(EXTRACTOR_REASON_PREFIX), "{card:?}");
            assert!(log.contains("not a bot"), "{log}");
        } else {
            // The card names yt-dlp's reason on its own line.
            let reason = error.reason().expect("a reason");
            assert!(
                card.message
                    .ends_with(&format!("\n{EXTRACTOR_REASON_PREFIX}{reason}")),
                "{card:?}"
            );
            assert_eq!(card.detail, reason);
            assert!(!reason.starts_with("ERROR:"), "{reason}");
        }
    }

    // The two failures that never reach stderr.
    assert_eq!(
        UrlResolveError::TimedOut.log_line(),
        "yt-dlp resolve failed: class=timeout reason=\"yt-dlp timed out while resolving the stream.\""
    );
    assert_eq!(
        UrlResolveError::ToolMissing.log_line(),
        format!(
            "yt-dlp resolve failed: class=tool-missing reason=\"{YOUTUBE_RESOLVER} is not installed.\""
        )
    );
    assert_eq!(
        UrlResolveError::Cancelled.log_line(),
        "yt-dlp resolve failed: class=cancelled"
    );
}

#[test]
fn private_data_in_yt_dlp_stderr_never_reaches_the_card_or_the_log() {
    let stderrs = [
        "WARNING: [youtube] cookies are no longer valid\n\
         ERROR: [youtube] fixture0001: Unable to download API page: HTTP Error 400: Bad Request \
         (caused by <HTTPError 400: Bad Request>); Cookie: SAPISID=SAPISIDvalue123; HSID=x\n",
        "ERROR: [generic] Unable to download webpage: \
         https://rr3---sn-abc.googlevideo.com/videoplayback/ei/Zm9vYmFyYmF6cXV4MTIzNDU2Nzg5MGFiY2RlZg?sig=AOq0QJ8wRQIgSignature&pot=MnNlY3JldA\n",
        "ERROR: [youtube] fixture0001: Video unavailable \
         (https://www.youtube.com/watch?v=fixture0001&si=sharetracker) Authorization: Bearer ya29.SecretBearer\n",
        "ERROR: could not load cookies from /home/alice/.local/share/ok-player/youtube-cookies.txt\n",
    ];
    for stderr in stderrs {
        let error = classify_yt_dlp_stderr(stderr, Some(1));
        assert_card_and_log_clean(&error);
        // The reason is still actionable: it keeps yt-dlp's words.
        let reason = error.reason().expect("a reason");
        assert!(reason.len() > 10, "{reason}");
    }
    let unavailable = classify_yt_dlp_stderr(stderrs[2], Some(1));
    assert_eq!(
        unavailable.reason().as_deref(),
        Some(
            "[youtube] fixture0001: Video unavailable (https://www.youtube.com/watch?v=fixture0001&…) Authorization: [redacted]"
        )
    );
}

#[cfg(unix)]
#[test]
fn a_failing_yt_dlp_run_reports_a_clean_classified_reason() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("tempdir");
    let fake = root.path().join("fake-yt-dlp");
    fs::write(
        &fake,
        r#"#!/bin/sh
case "$*" in
  *agegate*) echo "ERROR: [youtube] fixture0002: Sign in to confirm your age (cookies: /home/alice/c.txt)" >&2 ;;
  *) echo "[debug] Cookie: SAPISID=SAPISIDvalue123" >&2
     echo "ERROR: [youtube] fixture0001: Video unavailable. https://www.youtube.com/watch?v=fixture0001&si=sharetracker" >&2 ;;
esac
exit 1
"#,
    )
    .expect("write fake");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).expect("chmod");
    let control = Arc::new(ResolveControl::new());

    let unavailable = resolve_with_yt_dlp(
        &fake,
        "https://www.youtube.com/watch?v=fixture0001&si=sharetracker",
        DEFAULT_YTDL_FORMAT,
        Duration::from_secs(5),
        &control,
    )
    .expect_err("yt-dlp failed");
    assert_eq!(
        unavailable.failure_class(),
        ExtractorFailureClass::Unavailable
    );
    assert_card_and_log_clean(&unavailable);
    assert!(
        diagnose_resolve_error(&unavailable)
            .message
            .contains("yt-dlp: [youtube] fixture0001: Video unavailable."),
    );

    let age = resolve_with_yt_dlp(
        &fake,
        "https://www.youtube.com/watch?v=agegate",
        DEFAULT_YTDL_FORMAT,
        Duration::from_secs(5),
        &control,
    )
    .expect_err("yt-dlp failed");
    assert_eq!(age.failure_class(), ExtractorFailureClass::SignInRequired);
    assert_card_and_log_clean(&age);

    let missing = resolve_with_yt_dlp(
        &root.path().join("not-installed"),
        "https://www.youtube.com/watch?v=fixture0001",
        DEFAULT_YTDL_FORMAT,
        Duration::from_secs(5),
        &control,
    )
    .expect_err("no yt-dlp");
    assert_eq!(missing.failure_class(), ExtractorFailureClass::ToolMissing);
}

/// Review of #1253: quoted headers, a marker beside a secret and home paths
/// with spaces or forward slashes stay out of the card and the log.
#[test]
fn review_counterexamples_never_reach_the_card_or_the_log() {
    let cases: &[(&str, &[&str])] = &[
        (
            "ERROR: [youtube] fixture0001: HTTP Error 401 with Authorization: \"Bearer abc123\"\n",
            &["abc123"],
        ),
        (
            "ERROR: [youtube] fixture0001: request {'Authorization': 'Bearer abc123', 'Cookie': 'SID=xyz789'} failed\n",
            &["abc123", "xyz789"],
        ),
        (
            "ERROR: [generic] Unable to download webpage: token=[redacted]&password=canary\n",
            &["canary"],
        ),
        (
            "ERROR: could not load cookies from C:/Users/alice/AppData/Roaming/ok-player/cookies.txt\n",
            &["alice", "AppData"],
        ),
        (
            "ERROR: could not load cookies from '/home/alice smith/.local/share/ok-player/cookies.txt'\n",
            &["alice", "smith", ".local/share"],
        ),
        // #1257: unquoted home paths and `--cookies` arguments with spaces.
        (
            "ERROR: could not load cookies from C:/Users/Alice Mary Smith/AppData/cookies.txt\n",
            &["Alice", "Mary", "Smith", "AppData"],
        ),
        (
            "ERROR: could not load cookies from /home/Alice Mary Smith/.config/cookies.txt: denied\n",
            &["Alice", "Mary", "Smith", ".config"],
        ),
        (
            "ERROR: bad option --cookies C:/Users/Alice Mary Smith/cookies.txt given\n",
            &["Alice", "Mary", "Smith", "cookies.txt"],
        ),
        (
            "ERROR: bad option --cookies /home/Alice Mary Smith/cookies.txt given\n",
            &["Alice", "Mary", "Smith", "cookies.txt"],
        ),
    ];
    for (stderr, secrets) in cases {
        let error = classify_yt_dlp_stderr(stderr, Some(1));
        let card = diagnose_resolve_error(&error);
        let log = error.log_line();
        for text in [&card.title, &card.message, &card.detail, &log] {
            for secret in *secrets {
                assert!(!text.contains(secret), "{secret:?} leaked into {text:?}");
            }
        }
    }
}

/// #1257: the redacted multi-word path leaves yt-dlp's own words after it
/// readable on the card and in the log.
#[test]
fn multi_word_home_paths_leave_the_error_words_readable() {
    let error = classify_yt_dlp_stderr(
        "ERROR: --cookies /home/Alice Mary Smith/cookies.txt does not look like a Netscape format cookies file\n",
        Some(1),
    );
    let expected = "--cookies [redacted] does not look like a Netscape format cookies file";
    assert_eq!(error.reason().as_deref(), Some(expected));
    assert!(error.log_line().contains(expected), "{}", error.log_line());
    let card = diagnose_resolve_error(&error);
    for text in [&card.title, &card.message, &card.detail] {
        for secret in ["Alice", "Mary", "Smith"] {
            assert!(!text.contains(secret), "{secret:?} leaked into {text:?}");
        }
    }

    let error = classify_yt_dlp_stderr(
        "ERROR: unable to open C:/Users/Alice Mary Smith/c.txt: No such file or directory\n",
        Some(1),
    );
    let expected = "unable to open [local path]: No such file or directory";
    assert_eq!(error.reason().as_deref(), Some(expected));
    assert!(error.log_line().contains(expected), "{}", error.log_line());
}

/// Review of #1253: a warning about age-restricted formats does not overrule
/// yt-dlp's own `ERROR:` verdict; without an ERROR line the warning counts.
#[test]
fn the_error_line_decides_the_sign_in_class() {
    let private = classify_yt_dlp_stderr(
        "WARNING: [youtube] fixture0001: Skipping age-restricted formats\n\
         ERROR: [youtube] fixture0001: Private video. Sign in if you've been granted access to this video\n",
        Some(1),
    );
    assert_eq!(private.failure_class(), ExtractorFailureClass::Unavailable);
    let warning_only = classify_yt_dlp_stderr(
        "WARNING: [youtube] fixture0001: This video is age-restricted\n",
        Some(1),
    );
    assert_eq!(
        warning_only.failure_class(),
        ExtractorFailureClass::SignInRequired
    );
}
