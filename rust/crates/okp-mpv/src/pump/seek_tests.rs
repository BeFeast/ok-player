use super::Snapshot;
use okp_core::jellyfin::stream_read;
use okp_test_fixtures::seek::{CASES, Event};
use std::time::{Duration, Instant};

#[test]
fn reader_breaks_match_the_host_clock() {
    for &(name, events) in CASES {
        let location = format!("okpjellyfin://pump-parity-{name}/film.mkv");
        let mut snapshot = Snapshot {
            location: Some(location.clone()),
            ..Snapshot::default()
        };
        snapshot.playback.duration = Some(600.0);
        let mut now = Instant::now();
        for &event in events {
            now += Duration::from_millis(100);
            match event {
                Event::ReadFailed => stream_read(&location, now, 5000, None),
                Event::ReadResumed => stream_read(&location, now, 5000, Some(100)),
                Event::Seek(to) => snapshot.heads(&["seek", &to.to_string(), "absolute"], now),
                Event::Position(at) => snapshot.moves_to(Some(at), true, now),
                Event::Check(at) => assert_eq!(snapshot.place, Some(at), "{name}"),
                Event::End(real) => {
                    snapshot.ends(true, now);
                    snapshot.moves_to(Some(600.0), false, now);
                    assert_eq!(
                        snapshot.end.is_some() && !snapshot.broke_off(),
                        real,
                        "{name}"
                    );
                }
            }
        }
    }
}

#[test]
fn web_reconnects_match_the_host_clock() {
    use okp_core::web_stream::{is_lost_connection, is_web_address};
    use okp_test_fixtures::seek::{RECONNECT, WebEvent, web};
    for &(name, events) in web::CASES {
        let location = web::location(name);
        let mut snapshot = Snapshot {
            location: Some(location.clone()),
            ..Snapshot::default()
        };
        snapshot.playback.duration = Some(600.0);
        let mut now = Instant::now();
        for &event in events {
            now += Duration::from_millis(100);
            match event {
                WebEvent::Live => snapshot.playback.duration = None,
                WebEvent::Accept => {}
                WebEvent::Reconnect => snapshot.web.lost |= is_lost_connection(RECONNECT),
                WebEvent::Bytes(read, size) => {
                    snapshot.web.read = Some(read);
                    if size > 0 {
                        snapshot.web.size = Some(size);
                    }
                }
                WebEvent::Seek(to) | WebEvent::Ask(to) => {
                    snapshot.heads(&["seek", &to.to_string(), "absolute"], now)
                }
                WebEvent::Position(at)
                | WebEvent::Paused(at)
                | WebEvent::Seeking(at)
                | WebEvent::EofClock(at) => {
                    snapshot.seeks_now = matches!(event, WebEvent::Seeking(_));
                    let eof = matches!(event, WebEvent::EofClock(_));
                    snapshot.ends(eof, now);
                    snapshot.playback.paused = matches!(event, WebEvent::Paused(_));
                    snapshot.playback.time_pos = Some(at);
                    if is_web_address(&location) {
                        snapshot.web.position = Some(at);
                    }
                    snapshot.moves_to(Some(at), !snapshot.seeks_now && !eof, now);
                }
                WebEvent::Played(at) => assert_eq!(snapshot.place, Some(at), "{name}"),
                WebEvent::Leave(at) => {
                    // No seek is outstanding: queue_resume::place_to_keep uses the displayed clock.
                    assert!(snapshot.diagnostics().arriving().is_none());
                    assert_eq!(snapshot.told().time_pos, Some(at), "{name}");
                }
                WebEvent::End(real) | WebEvent::HeldEnd { unloaded: real, .. } => {
                    snapshot.ends(true, now);
                    snapshot.web.duration = snapshot.playback.duration;
                    snapshot.cut_short = is_web_address(&location) && snapshot.web.cut_short();
                    assert_eq!(!snapshot.cut_short, real, "{name}");
                }
            }
        }
    }
}
