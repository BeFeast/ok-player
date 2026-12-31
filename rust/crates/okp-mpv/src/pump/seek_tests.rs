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
