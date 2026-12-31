//! The same reader events for the native pump and hosts driving the C ABI.
//! Each row advances the monotonic clock by 100 ms. Film length is ten minutes.
#[derive(Clone, Copy, Debug)]
pub enum Event {
    ReadFailed,
    ReadResumed,
    Position(f64),
    Seek(f64),
    Check(f64),
    End(bool),
}

use Event::{Check, End, Position, ReadFailed, ReadResumed, Seek};

pub const CASES: &[(&str, &[Event])] = &[
    (
        "cache",
        &[
            Position(180.0),
            ReadFailed,
            Position(180.1),
            Position(180.2),
            Position(180.3),
            Check(180.3),
            End(false),
            Position(598.0),
            Position(598.1),
            Position(598.2),
            Check(180.3),
            End(false),
        ],
    ),
    (
        "unseen-end",
        &[
            Position(180.0),
            Seek(300.0),
            ReadFailed,
            Position(598.0),
            Position(598.1),
            Position(598.2),
            Position(598.3),
            Check(180.0),
            End(false),
        ],
    ),
    (
        "recovered",
        &[
            Position(180.0),
            ReadFailed,
            Position(180.1),
            Position(180.2),
            ReadResumed,
            Position(180.3),
            Position(180.4),
            Position(180.5),
            Position(180.6),
            Position(180.7),
            Position(180.8),
            Position(180.9),
            Position(181.0),
            Check(181.0),
            Seek(599.5),
            Position(599.5),
            Check(599.5),
            End(true),
        ],
    ),
];

/// A web log line only says a read failed. The engine can reconnect by
/// itself. Byte counts are the last ones seen before the file is unloaded.
#[derive(Clone, Copy, Debug)]
pub enum WebEvent {
    Live,
    Ask(f64),
    Accept,
    Seeking(f64),
    EofClock(f64),
    /// END_FILE after unload and eof-reached with keep-open have different evidence.
    HeldEnd {
        unloaded: bool,
        held: bool,
    },
    Position(f64),
    Reconnect,
    Seek(f64),
    Paused(f64),
    Bytes(i64, i64),
    Played(f64),
    Leave(f64),
    End(bool),
}

pub const RECONNECT: &str = "http: Will reconnect at 300000 in 1 second(s)";

pub mod web {
    use super::WebEvent::{self, *};

    pub const CASES: &[(&str, &[WebEvent])] = &[
        (
            "unsized-mid-film",
            &[
                Position(240.0),
                Reconnect,
                HeldEnd {
                    unloaded: true,
                    held: false,
                },
                Leave(240.0),
            ],
        ),
        (
            "silent-mid-film",
            &[
                Position(240.0),
                Bytes(300000, 1000000),
                HeldEnd {
                    unloaded: true,
                    held: false,
                },
                Leave(240.0),
            ],
        ),
        (
            "live",
            &[
                Live,
                Position(240.0),
                HeldEnd {
                    unloaded: true,
                    held: false,
                },
                Leave(240.0),
            ],
        ),
        (
            "retry-without-a-picture",
            &[
                Position(240.0),
                Reconnect,
                Bytes(300000, 1000000),
                End(false),
                Ask(250.0),
                Position(600.0),
                Accept,
                Seeking(600.0),
                EofClock(600.0),
                HeldEnd {
                    unloaded: true,
                    held: false,
                },
                Played(240.0),
            ],
        ),
        (
            "queued-end-then-left",
            &[
                Position(599.8),
                Seek(590.0),
                HeldEnd {
                    unloaded: true,
                    held: false,
                },
                Played(599.8),
            ],
        ),
        (
            "resume-after-short-read",
            &[
                Position(240.0),
                Reconnect,
                Bytes(300000, 1000000),
                End(false),
                Position(220.0),
                Position(220.1),
                Played(240.0),
                Position(220.2),
                Played(220.2),
                Position(599.6),
                Position(599.7),
                Position(599.8),
                Bytes(999999, 1000000),
                End(true),
            ],
        ),
        (
            "leave-after-first-picture",
            &[
                Position(240.0),
                Reconnect,
                Seek(300.0),
                Position(299.5),
                Played(240.0),
                Leave(299.5),
            ],
        ),
        (
            "raw-clock-cannot-clear-the-cut",
            &[
                Position(240.0),
                Reconnect,
                Bytes(300000, 1000000),
                Ask(600.0),
                Position(600.0),
                Accept,
                Seeking(600.0),
                EofClock(600.0),
                HeldEnd {
                    unloaded: true,
                    held: false,
                },
                Played(240.0),
            ],
        ),
        (
            "unknown-size-keeps-the-last-count",
            &[
                Position(240.0),
                Reconnect,
                Bytes(300000, 1000000),
                Bytes(300000, 0),
                Seek(600.0),
                HeldEnd {
                    unloaded: false,
                    held: false,
                },
                Played(240.0),
            ],
        ),
        (
            "sized",
            &[
                Position(180.0),
                Reconnect,
                Position(599.6),
                Position(599.7),
                Position(599.8),
                Played(599.8),
                Bytes(999999, 1000000),
                End(true),
            ],
        ),
        (
            "unknown-size",
            &[
                Position(180.0),
                Reconnect,
                Position(599.6),
                Position(599.7),
                Position(599.8),
                Played(599.8),
                End(true),
            ],
        ),
        (
            "edl",
            &[
                Position(180.0),
                Reconnect,
                Position(599.6),
                Position(599.7),
                Position(599.8),
                Played(599.8),
                End(true),
            ],
        ),
        (
            "subtitle-jump",
            &[
                Position(180.0),
                Reconnect,
                Position(200.0),
                Position(200.1),
                Played(180.0),
                Position(200.2),
                Played(200.2),
                Leave(200.2),
            ],
        ),
        (
            "short",
            &[
                Position(180.0),
                Reconnect,
                Position(180.1),
                Position(180.2),
                Position(180.3),
                Played(180.3),
                Bytes(300000, 1000000),
                End(false),
                Played(180.3),
            ],
        ),
        (
            "paused",
            &[
                Position(180.0),
                Reconnect,
                Position(180.1),
                Position(180.2),
                Position(180.3),
                Seek(300.0),
                Paused(299.5),
                Played(180.3),
                Leave(299.5),
            ],
        ),
        (
            "paused-reconnect-during-seek",
            &[
                Position(180.0),
                Seek(300.0),
                Reconnect,
                Paused(299.5),
                Played(180.0),
                Leave(299.5),
            ],
        ),
        (
            "seek-end",
            &[
                Position(594.0),
                Reconnect,
                Position(594.1),
                Position(594.2),
                Position(594.3),
                Bytes(999999, 1000000),
                Seek(600.0),
                End(true),
            ],
        ),
        (
            "near-end",
            &[
                Position(599.5),
                Reconnect,
                Position(599.6),
                Position(599.7),
                Position(599.8),
                Bytes(300000, 1000000),
                End(true),
            ],
        ),
    ];

    pub fn location(name: &str) -> String {
        let scheme = if name == "edl" { "edl" } else { "https" };
        format!("{scheme}://example.invalid/{name}")
    }
}
