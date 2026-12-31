//! The query, the command and the event of docs/session-abi.md, with a host on this computer.

use super::*;
use okp_test_fixtures::TextHost;
use serde_json::{Value, json};
use std::sync::mpsc;

const PAGE: &str = "https://www.youtube.com/watch?v=capsess0001";
const TEXT: &str = "1\n00:00:00,000 --> 00:00:50,000\nA line\n\n";

fn listed(session: &Session) -> Value {
    let query = json!({"schema_version": 1, "query": {"captions": {}}});
    let reply: Value = serde_json::from_str(&session.query_json(&query.to_string())).unwrap();
    reply["result"]["captions"]["captions"].clone()
}

fn select(session: &Session, language: &str, automatic: bool) -> DispatchResult {
    let command = json!({"select_caption": {"language": language, "automatic": automatic}});
    session.dispatch(&serde_json::from_value(command).unwrap())
}

fn told(session: &Session) -> bool {
    let changed = |event: &Event| matches!(event, Event::CaptionsChanged {});
    wait_for(|| session.drain_events().iter().any(changed))
}

fn added(engine: &FakeState) -> Vec<PathBuf> {
    let forwarded = engine.forwarded().into_iter();
    let added = forwarded.filter_map(|command| match command {
        Command::AddSubtitle { path } => Some(PathBuf::from(path)),
        _ => None,
    });
    added.collect()
}

#[test]
fn a_chosen_subtitle_of_youtube_is_read_and_added_unless_the_viewer_turns_to_another_one() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"printf '%s\n' '{"id":"capsess0001","title":"First","url":"http://127.0.0.1:9/video.mp4"}'"#,
    );
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let host = TextHost::start(move |_| {
        let _ = lock(&wait).recv();
        (200, TEXT.to_owned())
    });
    let [russian, hebrew] = ["lang=ru", "lang=iw"].map(|query| host.address(query));
    okp_core::youtube_captions::remember_for_tests(
        PAGE,
        &[("ru", true, &russian), ("iw", false, &hebrew)],
    );
    let engine = Arc::new(FakeState::default());
    lock(&engine.observation).playback.volume = Some(100.0);
    let profile = tmp.path().join("settings.json");
    let last = || {
        let store = SettingsStore::open_at(profile.clone());
        store.last_subtitle_choice().map(str::to_owned)
    };
    let session = Session::start_with_cache(
        Box::new(FakeEngine(Arc::clone(&engine))),
        SessionHistory::with_store(crate::history::HistoryStore::in_memory()),
        Some(SettingsStore::open_at(profile.clone())),
        None,
    );
    engine.report_loads.store(true, Ordering::SeqCst);
    configure_fake(&session, fake);
    assert_eq!(listed(&session), json!([]), "nothing is open");
    session.dispatch(&open_url_cmd(PAGE));
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    engine.publish_for_loads(
        |obs| obs.playback.duration = Some(600.0),
        vec![(file_loaded(), Some(1))],
    );
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    assert!(told(&session), "the list is there");
    let row = |language: &str, automatic: bool, label: &str, state: &str| json!({"language": language, "automatic": automatic, "label": label, "state": state});
    let hebrew = |state| row("he", false, "עברית · YouTube", state);
    let russian = |state| row("ru", true, "Русский · YouTube, automatic", state);
    assert_eq!(
        listed(&session),
        json!([hebrew("offered"), russian("offered")])
    );
    assert!(matches!(
        select(&session, "ru", false),
        DispatchResult::Rejected { .. }
    ));

    assert_eq!(select(&session, "ru", true), DispatchResult::Applied {});
    assert!(told(&session), "it loads");
    assert_eq!(
        listed(&session),
        json!([hebrew("offered"), russian("loading")])
    );
    assert!(added(&engine).is_empty());
    go.send(()).unwrap();
    // Nobody asks the session here: the answer wakes it.
    assert!(wait_for(|| added(&engine).len() == 1));
    assert!(
        wait_for(|| last().as_deref() == Some("ru")),
        "the next films get its language too"
    );
    let file = added(&engine).remove(0);
    assert_eq!(fs::read_to_string(&file).unwrap(), TEXT);
    let track = okp_mpv::Track {
        id: 1,
        kind: okp_mpv::TrackKind::Subtitle,
        selected: true,
        external: true,
        external_filename: Some(file.to_string_lossy().into_owned()),
        default: false,
        forced: false,
        hearing_impaired: false,
        visual_impaired: false,
        title: Some("YouTube, automatic".to_owned()),
        lang: Some("ru".to_owned()),
        codec: Some("subrip".to_owned()),
        audio_channels: None,
    };
    engine.publish(|obs| obs.tracks = vec![track], vec![]);
    assert!(wait_for(|| listed(&session) == json!([hebrew("offered")])));

    // The later choice counts: another track, Off, or a file of the viewer.
    let mine = tmp.path().join("mine.srt");
    fs::write(&mine, TEXT).unwrap();
    let kind = TrackKind::Subtitle;
    for later in [
        Command::SelectTrack { kind, id: Some(1) },
        Command::SelectTrack { kind, id: None },
        Command::AddSubtitle {
            path: mine.to_string_lossy().into_owned(),
        },
    ] {
        let asked = host.asked().len();
        assert_eq!(select(&session, "he", false), DispatchResult::Applied {});
        assert_eq!(listed(&session), json!([hebrew("loading")]));
        assert!(wait_for(|| host.asked().len() == asked + 1));
        session.dispatch(&later);
        assert_eq!(listed(&session), json!([hebrew("offered")]), "{later:?}");
        go.send(()).unwrap();
        thread::sleep(Duration::from_millis(150));
        session.snapshot();
        let others = added(&engine).into_iter().skip(1);
        assert!(others.into_iter().all(|path| path == mine), "{later:?}");
    }

    // The text goes with its video.
    assert!(file.exists());
    session.dispatch(&open("/media/local.mkv"));
    assert!(wait_for(|| !file.exists()));
    assert_eq!(listed(&session), json!([]));
}
