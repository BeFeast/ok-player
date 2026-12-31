//! A shell with its own libmpv sends events in order on a single thread.
use okp_core::seek_place::{PlaybackClock, Reading};
use std::ffi::{CStr, c_char};
use std::time::{Duration, Instant};

pub struct OkpPlayhead {
    clock: PlaybackClock,
    opened: Instant,
}

/// Monotonic milliseconds from opening. Kind: 0 query, 1 seek, 2 command reply,
/// 3 sample, 4 diagnostic, 5 end, 6 drag. EOF is 0/1 or 2 when unknown.
/// Read and size are byte counts, or -1 when unavailable.
#[repr(C)]
#[derive(Default)]
pub struct OkpClockEvent {
    pub millis: u64,
    pub id: u64,
    pub position: f64,
    pub duration: f64,
    pub read: i64,
    pub size: i64,
    pub kind: u8,
    pub opening: u8,
    pub accepted: u8,
    pub seeking: u8,
    pub eof: u8,
    pub restart: u8,
    pub paused: u8,
    pub dragging: u8,
}

#[repr(C)]
#[derive(Default)]
pub struct OkpClockReply {
    pub played: f64,
    pub leaving: f64,
    pub pending: u8,
    pub show: u8,
    pub ended: u8,
    pub rejected: u8,
    pub resume: u8,
}

/// # Safety
/// Location must be null or a nul-terminated string. Release with okp_playhead_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playhead_new(location: *const c_char) -> *mut OkpPlayhead {
    if location.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(location) = unsafe { CStr::from_ptr(location) }.to_str() else {
        return std::ptr::null_mut();
    };
    Box::into_raw(Box::new(OkpPlayhead {
        clock: PlaybackClock::new(location.to_owned()),
        opened: Instant::now(),
    }))
}

/// # Safety
/// Handle must be null or owned, live and not in use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playhead_free(handle: *mut OkpPlayhead) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle) });
    }
}

/// # Safety
/// Handle must be null or live and exclusively held for the call.
/// Message must be null or a nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playhead_event(
    handle: *mut OkpPlayhead,
    event: OkpClockEvent,
    message: *const c_char,
) -> OkpClockReply {
    let Some(state) = (unsafe { handle.as_mut() }) else {
        return OkpClockReply::default();
    };
    let now = state
        .opened
        .checked_add(Duration::from_millis(event.millis))
        .unwrap_or_else(Instant::now);
    let clock = &mut state.clock;
    let mut answer = OkpClockReply::default();
    match event.kind {
        1 => clock.ask(event.id, event.position, event.opening != 0, now),
        2 => answer.rejected = u8::from(clock.reply(event.id, event.accepted != 0)),
        3 => {
            clock.bytes(event.read, event.size);
            answer.show = u8::from(clock.observe(
                Reading {
                    at: event.position,
                    duration: event.duration,
                    seeking: event.seeking != 0,
                    eof: match event.eof {
                        0 => Some(false),
                        1 => Some(true),
                        _ => None,
                    },
                    restart: event.restart != 0,
                    paused: event.paused != 0,
                },
                now,
            ))
        }
        4 if !message.is_null() => {
            if let Ok(text) = unsafe { CStr::from_ptr(message) }.to_str() {
                clock.diagnostic(text);
            }
        }
        5 => answer.ended = u8::from(clock.end(event.duration, event.read, event.size)),
        6 => {
            let (end, resume) = clock.drag(event.dragging != 0, event.paused != 0);
            answer.ended = u8::from(end);
            answer.resume = u8::from(resume);
        }
        _ => {}
    }
    answer.played = clock.place(now, false);
    answer.leaving = clock.place(now, true);
    answer.pending = u8::from(clock.pending());
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::jellyfin::stream_read;
    use okp_test_fixtures::seek::{CASES, Event};
    use std::ffi::CString;

    #[test]
    fn reader_breaks_match_the_native_pump() {
        for &(name, events) in CASES {
            let location = format!("okpjellyfin://abi-parity-{name}/film.mkv");
            let source = CString::new(location.as_str()).unwrap();
            let handle = unsafe { okp_playhead_new(source.as_ptr()) };
            assert!(!handle.is_null());
            let mut millis = 0;
            for &event in events {
                millis += 100;
                let send = |kind, position| unsafe {
                    okp_playhead_event(
                        handle,
                        OkpClockEvent {
                            millis,
                            kind,
                            position,
                            duration: 600.0,
                            id: 1,
                            accepted: 1,
                            restart: 1,
                            ..OkpClockEvent::default()
                        },
                        std::ptr::null(),
                    )
                };
                match event {
                    Event::ReadFailed => stream_read(&location, Instant::now(), 5000, None),
                    Event::ReadResumed => stream_read(&location, Instant::now(), 5000, Some(100)),
                    Event::Seek(target) => {
                        send(1, target);
                        send(2, 0.0);
                    }
                    Event::Position(at) => {
                        send(3, at);
                    }
                    Event::Check(at) => {
                        let reply = send(0, 0.0);
                        assert_eq!((reply.played, reply.leaving), (at, at), "{name}");
                    }
                    Event::End(real) => assert_eq!(send(5, 600.0).ended != 0, real, "{name}"),
                }
            }
            unsafe { okp_playhead_free(handle) };
        }
    }

    #[test]
    fn web_reconnects_match_the_native_pump() {
        use okp_test_fixtures::seek::{RECONNECT, WebEvent, web};
        let message = CString::new(RECONNECT).unwrap();
        let mut differences = Vec::new();
        for &(name, events) in web::CASES {
            let location = CString::new(web::location(name)).unwrap();
            let handle = unsafe { okp_playhead_new(location.as_ptr()) };
            assert!(!handle.is_null());
            let mut at = 0.0;
            let mut duration = 600.0;
            for (i, &event) in events.iter().enumerate() {
                let send = |kind, position| {
                    let (read, size) = match event {
                        WebEvent::Bytes(read, size) => (read, size),
                        _ => (-1, -1),
                    };
                    let input = OkpClockEvent {
                        millis: (i as u64 + 1) * 100,
                        kind,
                        position,
                        duration,
                        id: 1,
                        accepted: 1,
                        restart: 1,
                        read,
                        size,
                        paused: u8::from(matches!(event, WebEvent::Paused(_))),
                        seeking: u8::from(matches!(event, WebEvent::Seeking(_))),
                        eof: u8::from(matches!(event, WebEvent::EofClock(_))),
                        ..OkpClockEvent::default()
                    };
                    unsafe { okp_playhead_event(handle, input, message.as_ptr()) }
                };
                match event {
                    WebEvent::Live => duration = 0.0,
                    WebEvent::Ask(to) => {
                        send(1, to);
                    }
                    WebEvent::Accept => {
                        send(2, at);
                    }
                    WebEvent::Reconnect => {
                        send(4, at);
                    }
                    WebEvent::Seek(to) => {
                        send(1, to);
                        send(2, to);
                    }
                    WebEvent::Position(pos)
                    | WebEvent::Paused(pos)
                    | WebEvent::Seeking(pos)
                    | WebEvent::EofClock(pos) => {
                        at = pos;
                        send(3, at);
                    }
                    WebEvent::Bytes(..) => {
                        send(3, at);
                    }
                    WebEvent::Played(expected) => {
                        if send(0, at).played != expected {
                            differences.push((name, event));
                        }
                    }
                    WebEvent::Leave(expected) => {
                        if send(0, at).leaving != expected {
                            differences.push((name, event));
                        }
                    }
                    WebEvent::End(real) | WebEvent::HeldEnd { held: real, .. } => {
                        if (send(5, at).ended != 0) != real {
                            differences.push((name, event));
                        }
                    }
                }
            }
            unsafe { okp_playhead_free(handle) };
        }
        assert!(differences.is_empty(), "{differences:?}");
    }
}
