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
