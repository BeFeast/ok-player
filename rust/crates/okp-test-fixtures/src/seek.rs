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
