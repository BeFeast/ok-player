use super::*;
use crate::jellyfin::direct::BlockCache;
use crate::jellyfin::{broke_off, goes_on, stream_read};
use std::sync::{Arc, Mutex};

#[test]
fn a_healthy_sequential_range_can_outlive_the_metadata_deadline() {
    const MIB: usize = 1024 * 1024;
    let (address, calls) = serve_with_writer(
        vec![
            (200, LOGIN.as_bytes().to_vec(), ""),
            (200, item_page(), ""),
            (200, playback_info("edition"), ""),
            (
                206,
                vec![7],
                "Content-Range: bytes 0-0/17825792\r\nETag: \"one\"\r\n",
            ),
            (
                206,
                vec![7; MIB],
                "Content-Range: bytes 0-1048575/17825792\r\nETag: \"one\"\r\n",
            ),
            (
                206,
                vec![8; 16 * MIB],
                "Content-Range: bytes 1048576-17825791/17825792\r\nETag: \"one\"\r\n",
            ),
        ],
        |_| {},
        |stream, bytes| {
            if bytes.len() != 16 * MIB {
                stream.write_all(bytes).unwrap();
                return;
            }
            // Eight evenly paced segments span the 12 s metadata deadline.
            // Leave a full socket read pending across it, even with the
            // transport's one-second floor for an already elapsed deadline.
            let start = Instant::now();
            for (i, chunk) in bytes.chunks(2 * MIB).enumerate() {
                let target = start + Duration::from_millis(1900 * (i as u64 + 1));
                thread::sleep(target.saturating_duration_since(Instant::now()));
                if stream.write_all(chunk).is_err() {
                    return;
                }
            }
        },
    );
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    let mut reader = DirectStream::open(reply["stream"].as_str().unwrap()).unwrap();
    let mut pos = 0;
    while pos < 17 * MIB {
        let bytes = reader.read_chunk(MIB / 8).unwrap();
        let value = if pos < MIB { 7 } else { 8 };
        assert!(!bytes.is_empty() && bytes.iter().all(|byte| *byte == value));
        pos += bytes.len();
    }
    let requests = calls.join().unwrap();
    assert_eq!(requests[5].range, "bytes=1048576-17825791");
    assert_eq!(requests[5].validator, "\"one\"");
    assert!(reader.seek_to(1));
    assert_eq!(reader.read_chunk(1).unwrap(), [7]);
}

fn sequential_replies(
    second: Vec<(u16, Vec<u8>, &'static str)>,
) -> Vec<(u16, Vec<u8>, &'static str)> {
    const MIB: usize = 1024 * 1024;
    let mut replies = vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info("edition"), ""),
        (
            206,
            vec![7],
            "Content-Range: bytes 0-0/17825792\r\nETag: \"one\"\r\n",
        ),
        (
            206,
            vec![7; MIB],
            "Content-Range: bytes 0-1048575/17825792\r\nETag: \"one\"\r\n",
        ),
    ];
    replies.extend(second);
    replies
}

#[test]
fn a_slow_continuous_sequential_range_has_no_total_transfer_deadline() {
    // About 2.9 Mbit/s: 16 MiB arrive steadily over roughly 47 s, longer
    // than any fixed lifetime the response used to have. Every gap stays
    // well below the idle limit, so the reader must not reopen the range.
    const MIB: usize = 1024 * 1024;
    let (address, calls) = serve_with_writer(
        sequential_replies(vec![(
            206,
            vec![8; 16 * MIB],
            "Content-Range: bytes 1048576-17825791/17825792\r\nETag: \"one\"\r\n",
        )]),
        |_| {},
        |stream, bytes| {
            if bytes.len() != 16 * MIB {
                stream.write_all(bytes).unwrap();
                return;
            }
            let start = Instant::now();
            for (i, chunk) in bytes.chunks(MIB / 2).enumerate() {
                let target = start + Duration::from_millis(1470 * (i as u64 + 1));
                thread::sleep(target.saturating_duration_since(Instant::now()));
                if stream.write_all(chunk).is_err() {
                    return;
                }
            }
        },
    );
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    let mut reader = DirectStream::open(reply["stream"].as_str().unwrap()).unwrap();
    let started = Instant::now();
    let mut pos = 0;
    while pos < 17 * MIB {
        let bytes = reader.read_chunk(MIB / 8).unwrap();
        let value = if pos < MIB { 7 } else { 8 };
        assert!(!bytes.is_empty() && bytes.iter().all(|byte| *byte == value));
        pos += bytes.len();
    }
    assert!(started.elapsed() > Duration::from_secs(46));
    assert!(reader.read_chunk(1).unwrap().is_empty());
    let requests = calls.join().unwrap();
    assert_eq!(requests.len(), 6, "a healthy range was reopened");
    assert_eq!(requests[5].range, "bytes=1048576-17825791");
}

#[test]
fn a_stalled_sequential_range_resumes_at_the_first_missing_byte() {
    // The origin keeps the socket open but stops sending. The idle limit
    // ends the wait and the reader asks for the rest under the same tag.
    const MIB: usize = 1024 * 1024;
    const _: () = assert!(server::SEQUENTIAL_IDLE.as_secs() <= 10);
    let stalled = Arc::new(Mutex::new(None::<Instant>));
    let mark = stalled.clone();
    // Keeps the stalled connection open while the server takes the next request
    // at once: a server that slept through the stall left the reader only part
    // of its time to headers, which a loaded host used up.
    let mut held = Vec::new();
    let (address, calls) = serve_with_writer(
        sequential_replies(vec![
            (
                206,
                vec![8; 16 * MIB],
                "Content-Range: bytes 1048576-17825791/17825792\r\nETag: \"one\"\r\n",
            ),
            (
                206,
                vec![9; 12 * MIB],
                "Content-Range: bytes 5242880-17825791/17825792\r\nETag: \"one\"\r\n",
            ),
        ]),
        |_| {},
        move |stream, bytes| {
            if bytes.len() != 16 * MIB {
                stream.write_all(bytes).unwrap();
                return;
            }
            stream.write_all(&bytes[..4 * MIB]).unwrap();
            *mark.lock().unwrap() = Some(Instant::now());
            held.push(stream.try_clone().unwrap());
        },
    );
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    let mut reader = DirectStream::open(reply["stream"].as_str().unwrap()).unwrap();
    let mut pos = 0;
    let mut resumed = None;
    while pos < 17 * MIB {
        let bytes = reader.read_chunk(MIB / 8).unwrap();
        let value = match pos {
            p if p < MIB => 7,
            p if p < 5 * MIB => 8,
            _ => 9,
        };
        if pos == 5 * MIB {
            resumed = Some(Instant::now());
        }
        assert!(!bytes.is_empty() && bytes.iter().all(|byte| *byte == value));
        pos += bytes.len();
    }
    let waited = resumed.unwrap() - stalled.lock().unwrap().unwrap();
    assert!(waited < SERVER_WAIT / 2, "stall detected after {waited:?}");
    let requests = calls.join().unwrap();
    assert_eq!(requests.len(), 7);
    assert_eq!(requests[5].range, "bytes=1048576-17825791");
    assert_eq!(requests[6].range, "bytes=5242880-17825791");
    assert_eq!(requests[6].validator, "\"one\"");
}

#[test]
fn seeking_back_uses_an_earlier_range_until_sign_out() {
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info("edition"), ""),
        (206, vec![7], PROBE),
        (
            206,
            vec![7; 1_048_576],
            "Content-Range: bytes 10-1048585/2097155\r\nETag: \"one\"\r\n",
        ),
        (
            206,
            vec![3, 4, 5],
            "Content-Range: bytes 2097152-2097154/2097155\r\nETag: \"one\"\r\n",
        ),
        (204, vec![], ""),
    ]);
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    let mut reader = DirectStream::open(reply["stream"].as_str().unwrap()).unwrap();
    assert!(reader.seek_to(10));
    assert_eq!(reader.read_chunk(2).unwrap(), [7, 7]);
    let mut buffered = 2;
    while buffered < 1_048_576 {
        let chunk = reader.read_chunk(1_048_576).unwrap();
        assert!(!chunk.is_empty());
        buffered += chunk.len();
    }
    assert!(reader.seek_to(2_097_152));
    assert_eq!(reader.read_chunk(2).unwrap(), [3, 4]);
    assert!(reader.seek_to(1_048_584));
    assert_eq!(reader.read_chunk(8).unwrap(), [7, 7]);
    assert!(reader.seek_to(2_097_153));
    assert_eq!(reader.read_chunk(8).unwrap(), [4, 5]);
    assert_eq!(request(&mut client, json!({"action":"logout"})), json!({}));
    assert!(reader.seek_to(10));
    assert_eq!(
        reader.read_chunk(1).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let requests = calls.join().unwrap();
    assert_eq!(requests[4].range, "bytes=10-1048585");
    assert_eq!(requests[5].range, "bytes=2097152-2097154");
    assert!(requests[6].line.starts_with("POST /jf/Sessions/Logout"));
}

#[test]
fn range_cache_evicts_the_least_recently_read_block_and_never_shares_data() {
    let mut cache = BlockCache::default();
    // 32 MiB at 128 KiB per block.
    for n in 0..256 {
        cache.read(n, || Ok(vec![n as u8])).unwrap();
    }
    assert_eq!(
        cache
            .read(0, || panic!("block 0 was evicted early"))
            .unwrap(),
        [0]
    );
    cache.read(256, || Ok(vec![32])).unwrap();
    assert_eq!(
        cache
            .read(0, || panic!("block 0 was recently used"))
            .unwrap(),
        [0]
    );
    assert_eq!(cache.read(1, || Ok(vec![99])).unwrap(), [99]);
    assert_eq!(
        BlockCache::default().read(0, || Ok(vec![42])).unwrap(),
        [42]
    );
}

#[test]
fn playback_starts_before_the_first_range_finishes_and_combines_contiguous_reads() {
    const CHUNK: usize = 128 * 1024;
    const MIB: usize = 1024 * 1024;
    let (proceed, first_delivered) = std::sync::mpsc::channel();
    let (address, calls) = serve_with_writer(
        vec![
            (200, LOGIN.as_bytes().to_vec(), ""),
            (200, item_page(), ""),
            (200, playback_info("edition"), ""),
            (
                206,
                vec![7],
                "Content-Range: bytes 0-0/4194304\r\nETag: \"one\"\r\n",
            ),
            (
                206,
                vec![7; MIB],
                "Content-Range: bytes 0-1048575/4194304\r\nETag: \"one\"\r\n",
            ),
            (
                206,
                vec![9; 3 * MIB],
                "Content-Range: bytes 1048576-4194303/4194304\r\nETag: \"one\"\r\n",
            ),
        ],
        |_| {},
        move |stream, bytes| {
            if bytes.len() == MIB {
                stream.write_all(&bytes[..CHUNK]).unwrap();
                first_delivered
                    .recv_timeout(Duration::from_secs(3))
                    .expect("decoder waited for the whole range");
                stream.write_all(&bytes[CHUNK..]).unwrap();
            } else {
                stream.write_all(bytes).unwrap();
            }
        },
    );
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    let mut reader = DirectStream::open(reply["stream"].as_str().unwrap()).unwrap();
    assert_eq!(reader.read_chunk(MIB).unwrap(), vec![7; CHUNK]);
    proceed.send(()).unwrap();
    for offset in (CHUNK..4 * MIB).step_by(CHUNK) {
        let expected = if offset < MIB { 7 } else { 9 };
        assert_eq!(reader.read_chunk(MIB).unwrap(), vec![expected; CHUNK]);
        if offset == MIB {
            assert!(reader.seek_to(100));
            assert_eq!(reader.read_chunk(2).unwrap(), [7, 7]);
            assert!(reader.seek_to((offset + CHUNK) as i64));
        }
    }
    assert!(reader.read_chunk(1).unwrap().is_empty());
    assert!(reader.seek_to(3_000_000));
    assert_eq!(reader.read_chunk(2).unwrap(), [9, 9]);
    let requests = calls.join().unwrap();
    assert_eq!(requests[4].range, "bytes=0-1048575");
    assert_eq!(requests[5].range, "bytes=1048576-4194303");
    assert_eq!(requests[5].validator, "\"one\"");
}

#[test]
fn interrupted_range_resumes_at_first_unconsumed_byte_with_the_original_validator() {
    const CHUNK: usize = 128 * 1024;
    let (address, calls) = serve_with_writer(
        vec![
            (200, LOGIN.as_bytes().to_vec(), ""),
            (200, item_page(), ""),
            (200, playback_info("edition"), ""),
            (206, vec![7], PROBE),
            (
                206,
                vec![7; 1_048_576],
                "Content-Range: bytes 0-1048575/2097155\r\nETag: \"one\"\r\n",
            ),
            (
                206,
                vec![8; 2_097_155 - CHUNK],
                "Content-Range: bytes 131072-2097154/2097155\r\nETag: \"one\"\r\n",
            ),
        ],
        |_| {},
        |stream, bytes| {
            // Close the socket halfway through the second decoder chunk.
            let body = if bytes.len() == 1_048_576 {
                &bytes[..CHUNK + 42]
            } else {
                bytes
            };
            stream.write_all(body).unwrap();
        },
    );
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    let mut reader = DirectStream::open(reply["stream"].as_str().unwrap()).unwrap();
    assert_eq!(reader.read_chunk(CHUNK).unwrap(), vec![7; CHUNK]);
    let mut read = CHUNK;
    while read < 2_097_155 {
        let bytes = reader.read_chunk(CHUNK).unwrap();
        assert!(!bytes.is_empty() && bytes.iter().all(|v| *v == 8));
        read += bytes.len();
    }
    let requests = calls.join().unwrap();
    assert_eq!(requests[5].range, "bytes=131072-2097154");
    assert_eq!(requests[5].validator, "\"one\"");
}

#[test]
fn a_changed_weak_tag_is_rejected_without_sending_it_in_if_range() {
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info("edition"), ""),
        (
            206,
            vec![7],
            "Content-Range: bytes 0-0/1\r\nETag: W/\"one\"\r\n",
        ),
        (
            206,
            vec![8],
            "Content-Range: bytes 0-0/1\r\nETag: W/\"two\"\r\n",
        ),
    ]);
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    let mut reader = DirectStream::open(reply["stream"].as_str().unwrap()).unwrap();
    assert!(reader.read_chunk(1).is_err());
    assert!(calls.join().unwrap()[4].validator.is_empty());
}

#[test]
fn changed_original_invalidates_already_buffered_ranges() {
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info("edition"), ""),
        (206, vec![7], PROBE),
        (
            206,
            vec![3],
            "Content-Range: bytes 2097154-2097154/2097155\r\nETag: \"one\"\r\n",
        ),
        (
            206,
            vec![4, 5],
            "Content-Range: bytes 2097153-2097154/2097155\r\nETag: \"two\"\r\n",
        ),
        (
            206,
            vec![6],
            "Content-Range: bytes 2097154-2097154/2097156\r\nETag: \"one\"\r\n",
        ),
    ]);
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    let mut reader = DirectStream::open(reply["stream"].as_str().unwrap()).unwrap();
    assert!(reader.seek_to(2_097_154));
    assert_eq!(reader.read_chunk(1).unwrap(), [3]);
    assert!(reader.seek_to(2_097_153));
    assert!(reader.read_chunk(1).is_err());
    assert!(reader.seek_to(2_097_154));
    assert!(reader.read_chunk(1).is_err());
    let requests = calls.join().unwrap();
    assert_eq!(requests[6].range, "bytes=2097154-2097154");
    assert_eq!(requests[6].validator, "\"one\"");
}

/// What ends a break, and what only looks like it. The film plays the whole time.
#[test]
fn a_break_ends_with_a_later_seek_or_when_the_film_plays_on() {
    let location = "okpjellyfin://break-test/Jellyfin.mkv";
    let played = Instant::now();
    let later = || {
        std::thread::sleep(Duration::from_millis(5));
        Instant::now()
    };
    let longer = || std::thread::sleep(Duration::from_millis(520));
    let read = |offset, count| stream_read(location, Instant::now(), offset, count);
    let goes = |sought| goes_on(location, sought, Some((played, Instant::now())));

    let early = later();
    read(1000, None);
    longer();
    goes(Some(early));
    assert!(broke_off(location), "it plays what it had");
    read(9000, Some(100));
    longer();
    goes(Some(early));
    assert!(broke_off(location), "the tail of the file");
    goes(Some(later()));
    assert!(broke_off(location), "a seek that nothing has answered");

    read(950, Some(100));
    goes(None);
    assert!(broke_off(location), "it has only been read");
    longer();
    goes_on(location, None, None);
    assert!(broke_off(location), "it stands still");
    let begun = later();
    goes_on(location, None, Some((begun, later())));
    assert!(broke_off(location), "it has just begun to play");
    goes(None);
    assert!(!broke_off(location), "it plays on");

    read(1000, None);
    let sought = later();
    later();
    read(5000, Some(100));
    goes_on(location, Some(sought), None);
    assert!(
        !broke_off(location),
        "the viewer went elsewhere, paused too"
    );

    read(1000, None);
    read(1000, Some(100));
    read(2000, None);
    longer();
    goes(None);
    assert!(broke_off(location), "it broke again");
    read(2000, Some(100));
    longer();
    goes(None);
    assert!(!broke_off(location));

    // The server hangs, the viewer seeks once more, and only then the old read fails.
    let hangs = || {
        let began = later();
        let sought = later();
        later();
        stream_read(location, began, 3000, None);
        later();
        sought
    };
    let sought = hangs();
    longer();
    goes(Some(sought));
    assert!(broke_off(location), "nothing came, it plays what it had");
    read(6000, Some(100));
    longer();
    goes_on(location, Some(sought), None);
    assert!(
        broke_off(location),
        "it stands still: this can be the tail of the file"
    );
    goes(Some(sought));
    assert!(!broke_off(location), "it plays from where the viewer went");

    // libmpv asks twice more for what it waits for, before it goes where the viewer wants.
    let sought = hangs();
    read(3000, None);
    read(3000, None);
    read(6000, Some(100));
    longer();
    goes(Some(sought));
    assert!(!broke_off(location), "three failures of one read");

    let before = later();
    hangs();
    read(6000, Some(100));
    longer();
    goes(Some(before));
    assert!(broke_off(location), "a seek from before the read");

    // Something came between two failures, so the second one is a break of its own.
    read(3000, None);
    read(6000, Some(100));
    let sought = later();
    later();
    read(8000, None);
    read(9000, Some(100));
    longer();
    goes(Some(sought));
    assert!(broke_off(location), "the seek was before the second one");
    let _ = DirectStream::open(location);
}

/// #1762: the engine cannot tell a film that was cut short from one that has ended.
#[test]
fn a_stream_knows_whether_it_ended_or_broke_off() {
    const MIB: usize = 1024 * 1024;
    const TAIL: &str = "Content-Range: bytes 1048576-2097151/2097152\r\nETag: \"one\"\r\n";
    let mut answers = 0;
    let (address, calls) = serve_with_writer(
        vec![
            (200, LOGIN.as_bytes().to_vec(), ""),
            (200, item_page(), ""),
            (200, playback_info("edition"), ""),
            (
                206,
                vec![7],
                "Content-Range: bytes 0-0/2097152\r\nETag: \"one\"\r\n",
            ),
            (
                206,
                vec![7; MIB],
                "Content-Range: bytes 0-1048575/2097152\r\nETag: \"one\"\r\n",
            ),
            // Closed in good order, and too early.
            (206, vec![8; MIB], TAIL),
            (206, vec![8; MIB], TAIL),
        ],
        |_| {},
        move |stream, bytes| {
            answers += 1;
            let short = answers == 6;
            let bytes = if short { &bytes[..1000] } else { bytes };
            stream.write_all(bytes).unwrap();
        },
    );
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    let location = reply["stream"].as_str().unwrap();
    let mut reader = DirectStream::open(location).unwrap();
    let read_to = |reader: &mut DirectStream, mut from: usize, to: usize| {
        while from < to {
            from += reader.read_chunk(MIB / 8).unwrap().len();
        }
    };
    read_to(&mut reader, 0, MIB);
    assert!(!broke_off(location));
    assert!(reader.read_chunk(MIB / 8).is_err());
    assert!(broke_off(location));
    assert!(reader.read_chunk(0).unwrap().is_empty());
    assert!(broke_off(location), "nothing was read");
    // The server is back, and that alone does not say that the film goes on.
    let sought = Instant::now();
    read_to(&mut reader, MIB, 2 * MIB);
    assert!(broke_off(location));
    goes_on(location, Some(sought), None);
    assert!(!broke_off(location));
    assert!(reader.read_chunk(1).unwrap().is_empty());
    assert!(!broke_off(location), "a whole film");
    // The account leaves, and the shell looks when the stream is closed already.
    drop(client);
    assert!(reader.read_chunk(1).is_err());
    drop(reader);
    assert!(broke_off(location));
    assert!(DirectStream::open(location).is_none());
    assert!(
        broke_off(location),
        "nothing was opened, so the place holds"
    );
    drop(calls);
}
