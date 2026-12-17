//! #1251: an Open URL that `yt-dlp` cannot resolve shows yt-dlp's reason on
//! the failure card, classified and sanitized.

use super::*;
use okp_core::url_resolver::UrlResolverMode;
use std::os::unix::fs::PermissionsExt;

fn player(root: &Path) -> Rc<RefCell<PlayerState>> {
    let executable = root.join("yt-dlp");
    fs::write(
        &executable,
        r#"#!/bin/sh
case "$*" in
    *"--cookies-from-browser firefox"*)
        printf '{"title":"Recovered via browser","duration":5,"url":"http://127.0.0.1:9/v.mp4"}\n'
        exit 0 ;;
    *"mweb.gvs+GOOD"*)
        printf '{"title":"Recovered via PO token","duration":5,"url":"http://127.0.0.1:9/v.mp4"}\n'
        exit 0 ;;
    *"--cookies "*)
        printf '{"title":"Recovered via cookies file","duration":5,"url":"http://127.0.0.1:9/v.mp4"}\n'
        exit 0 ;;
    *botwall0001*)
        echo "ERROR: [youtube] botwall0001: Sign in to confirm you're not a bot. Use --cookies-from-browser or --cookies for the authentication." >&2 ;;
    *agegate0001*)
        echo "ERROR: [youtube] agegate0001: Sign in to confirm your age. This video may be inappropriate for some users." >&2 ;;
    *private01*) echo "ERROR: [youtube] private01: Private video. Sign in if you've been granted access to this video" >&2 ;;
    *) echo "[debug] Cookie: SAPISID=SAPISIDsecret1" >&2
       echo "ERROR: [youtube] fixture001: Unable to download API page: HTTP Error 400 (https://www.youtube.com/youtubei/v1/player?key=AIzaSecretKey123&pot=MnNlY3JldA)" >&2 ;;
esac
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = PlayerState {
        mpv: Some(Mpv::new().unwrap()),
        history: history::HistoryStore::open_test(root.join("history.json")),
        ..PlayerState::default()
    };
    state
        .url_resolver
        .configure(
            UrlResolverMode::Executable,
            Some(executable.to_string_lossy().into_owned()),
            Some(3000),
        )
        .unwrap();
    Rc::new(RefCell::new(state))
}

fn settle(state: &Rc<RefCell<PlayerState>>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.borrow().url_resolver.is_resolving() {
        poll_url_resolution(state);
        assert!(Instant::now() < deadline, "Open URL failed to complete");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn failed_card(
    state: &Rc<RefCell<PlayerState>>,
    url: &str,
) -> okp_core::playback_failure::PlaybackFailureDiagnostic {
    assert_eq!(route_open_url_text(state, url.to_owned()), None);
    settle(state);
    let state = state.borrow();
    assert_eq!(
        state.media_load_state,
        network_media::MediaLoadState::Failed
    );
    state.last_load_diagnostic.clone().expect("a failure card")
}

#[test]
fn open_url_failure_card_shows_the_sanitized_yt_dlp_reason() {
    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());

    let generic = failed_card(&state, "https://www.youtube.com/watch?v=fixture001");
    assert_eq!(generic.title, "Playback failed");
    // The error body (MediaStateOverlay) shows `message`: yt-dlp's reason is
    // on its own line, with the API key and token gone.
    assert!(
        generic.message.ends_with(
            "\nyt-dlp: [youtube] fixture001: Unable to download API page: HTTP Error 400 (https://www.youtube.com/youtubei/v1/player?…)"
        ),
        "{generic:?}"
    );

    let private = failed_card(&state, "https://www.youtube.com/watch?v=private01");
    assert_eq!(private.title, "No playable video found");
    assert!(
        private
            .message
            .contains("yt-dlp: [youtube] private01: Private video."),
        "{private:?}"
    );

    for card in [&generic, &private] {
        for text in [&card.title, &card.message, &card.detail] {
            for secret in ["SAPISIDsecret1", "AIzaSecretKey123", "MnNlY3JldA"] {
                assert!(!text.contains(secret), "{secret} leaked into {text}");
            }
        }
    }
}

#[test]
fn linux_bot_wall_offers_settings_recovery_and_recovers_with_cookies_or_po_token() {
    use okp_core::playback_failure::PlaybackFailureKind;
    use okp_core::youtube_access::{ExternalCookies, MAX_PO_TOKEN_LIFETIME, SessionPoToken};

    let root = tempfile::tempdir().unwrap();
    let state = player(root.path());

    // Without cookies/token, BotWall surfaces SignInRequired + actionable Settings recovery.
    let card = failed_card(&state, "https://www.youtube.com/watch?v=botwall0001");
    assert_eq!(card.kind, PlaybackFailureKind::SignInRequired);
    assert_eq!(card.title, "YouTube blocked this video");
    assert!(
        card.message
            .contains("Settings → Integration → Online video"),
        "{card:?}"
    );

    // Configuring opt-in browser cookies recovers the blocked video.
    state
        .borrow_mut()
        .url_resolver
        .set_external_cookies(Some(ExternalCookies::Browser("firefox".to_owned())));
    assert_eq!(
        route_open_url_text(
            &state,
            "https://www.youtube.com/watch?v=botwall0001".to_owned()
        ),
        None
    );
    settle(&state);
    assert_eq!(
        state.borrow().resolved_url_title.as_deref(),
        Some("Recovered via browser")
    );

    // Private session disables configured cookies and PO tokens.
    let private_state = player(root.path());
    {
        let mut guard = private_state.borrow_mut();
        guard
            .url_resolver
            .set_external_cookies(Some(ExternalCookies::Browser("firefox".to_owned())));
        assert!(guard.url_resolver.set_session_po_token(
            Some(SessionPoToken {
                content_token: "GOOD".to_owned(),
                visitor_data: None,
            }),
            MAX_PO_TOKEN_LIFETIME,
        ));
        crate::playback::set_private_session(&mut guard, true);
    }
    let private_card = failed_card(
        &private_state,
        "https://www.youtube.com/watch?v=botwall0001",
    );
    assert_eq!(private_card.kind, PlaybackFailureKind::Application);
    assert!(
        private_card.message.contains("private session"),
        "{private_card:?}"
    );

    // YouTube SignInRequired shows both sanitized yt-dlp reason and Settings recovery,
    // and recovers when cookies are configured.
    let age_state = player(root.path());
    let age_card = failed_card(&age_state, "https://www.youtube.com/watch?v=agegate0001");
    assert_eq!(age_card.kind, PlaybackFailureKind::SignInRequired);
    assert!(
        age_card
            .message
            .contains("Settings → Integration → Online video"),
        "{age_card:?}"
    );
    assert!(
        age_card
            .message
            .contains("yt-dlp: [youtube] agegate0001: Sign in to confirm your age."),
        "{age_card:?}"
    );

    age_state
        .borrow_mut()
        .url_resolver
        .set_external_cookies(Some(ExternalCookies::Browser("firefox".to_owned())));
    assert_eq!(
        route_open_url_text(
            &age_state,
            "https://www.youtube.com/watch?v=agegate0001".to_owned()
        ),
        None
    );
    settle(&age_state);
    assert_eq!(
        age_state.borrow().resolved_url_title.as_deref(),
        Some("Recovered via browser")
    );
}
