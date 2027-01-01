use super::*;

const AUDIO_READ: &str =
    "Content-Range: bytes 0-31/32\r\nContent-Type: audio/mp4\r\nETag: \"track\"\r\n";
fn replies() -> Vec<(u16, Vec<u8>, &'static str)> {
    let info = json!({"MediaSources":[{"Id":ID,"Container":"mp4","Protocol":"File","SupportsDirectPlay":true,
    "MediaStreams":[
        {"Type":"Audio","IsExternal":true,"Index":0,"Language":"RUS","Codec":"AAC","Path":"/private/Film.ru.m4a","DeliveryUrl":"https://example.invalid/untrusted"},
        {"Type":"Audio","Index":1,"Codec":"aac"},
        {"Type":"Audio","IsExternal":true,"Index":2,"Codec":"aac"},
        {"Type":"Video","Index":2},
        {"Type":"Audio","IsExternal":true,"Index":3,"Codec":"aac","Path":"/private/other.ts"},
        {"Type":"Audio","IsExternal":true,"Index":-1,"Codec":"aac"},
        {"Type":"Audio","IsExternal":true,"Index":4,"Codec":"opus"}
    ]}]});
    vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, info.to_string().into_bytes(), ""),
        (206, vec![1], PROBE),
    ]
}
fn play(address: &str) -> (Jellyfin, DirectStream, AudioChoice) {
    let mut client = signed_in(address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    let uri = reply["stream"].as_str().unwrap();
    assert!(audio_choices(uri).is_empty());
    let video = DirectStream::open(uri).unwrap();
    let [choice]: [AudioChoice; 1] = audio_choices(uri).try_into().ok().unwrap();
    assert_eq!(choice.title, "Русский");
    assert!(is_sidecar_choice(choice.id));
    assert!(!choice.uri.contains("private") && !choice.uri.contains(ID));
    assert!(direct_play_title(&choice.uri).is_none());
    (client, video, choice)
}

#[test]
fn translation_stays_with_its_edition_and_closing_video_revokes_even_buffered_audio() {
    let mut data = replies();
    data.push((206, vec![7; 32], AUDIO_READ));
    let (address, calls) = serve_with_headers(data);
    let (_client, video, track) = play(&address);
    let mut audio = DirectStream::open(&track.uri).unwrap();
    assert_eq!(audio.read_chunk(2).unwrap(), [7, 7]);
    assert!(audio.seek_to(27));
    assert_eq!(audio.read_chunk(9).unwrap(), [7; 5]);
    assert!(audio.seek_to(10));
    drop(video);
    assert!(audio.read_chunk(1).is_err());
    assert!(DirectStream::open(&track.uri).is_none());
    let requests = calls.join().unwrap();
    let [req] = &requests[4..] else {
        panic!("the sidecar should be served by one range");
    };
    assert!(
        req.line
            .starts_with(&format!("GET /jf/OKPlayer/Audio/{ID}/{ID}/0 "))
    );
    assert!(req.auth.contains("private-token"));
    assert_eq!(req.range, "bytes=0-1048575");
    assert!(req.validator.is_empty());
}
#[test]
fn mismatched_translation_responses_cannot_replace_playing_video() {
    for (status, body_len, headers) in [
        (200, 32, "Content-Type: audio/mp4\r\nETag: \"track\"\r\n"),
        (206, 32, "Content-Type: audio/mp4\r\nETag: \"track\"\r\n"),
        (206, 31, AUDIO_READ),
        (
            206,
            1,
            "Content-Range: bytes 0-0/32\r\nContent-Type: audio/mp4\r\nETag: \"track\"\r\n",
        ),
        (
            206,
            32,
            "Content-Range: bytes 0-31/32\r\nContent-Type: video/mp4\r\nETag: \"track\"\r\n",
        ),
        (
            206,
            32,
            "Content-Range: bytes 0-31/32\r\nContent-Type: audio/mp4\r\n",
        ),
        (
            206,
            32,
            "Content-Range: bytes 0-31/2000000000\r\nContent-Type: audio/mp4\r\nETag: \"track\"\r\n",
        ),
    ] {
        let mut data = replies();
        data.push((status, vec![7; body_len], headers));
        let (address, calls) = serve_with_headers(data);
        let (_client, video, track) = play(&address);
        let Err(error) = direct::audio::open(&track.uri) else {
            panic!("invalid sidecar response was accepted");
        };
        if status == 200 || !headers.contains("Content-Range") {
            assert!(matches!(error, super::super::server::Failure::InvalidRange));
            assert!(error.message().contains("requires HTTP range support"));
        }
        assert!(video.size() > 0);
        calls.join().unwrap();
    }
}

/// The server answers for the sound when the viewer has just signed out (#1875).
#[test]
fn a_translation_that_comes_after_the_sign_out_does_not_open() {
    for leaves in [false, true] {
        let mut data = replies();
        data.push((206, vec![7; 32], AUDIO_READ));
        let left = std::sync::Arc::new(std::sync::OnceLock::<SignOut>::new());
        let leave = left.clone();
        let (address, calls) = serve_with_hook(data, move |request| {
            if let Some(leave) = leave.get().filter(|_| request.line.contains("/Audio/")) {
                leave.now();
            }
        });
        let (client, _video, track) = play(&address);
        if leaves {
            assert!(left.set(client.sign_out()).is_ok());
        }
        let opened = direct::audio::open(&track.uri);
        if leaves {
            assert!(matches!(
                opened,
                Err(super::super::server::Failure::Expired)
            ));
        } else {
            let mut audio = opened.unwrap();
            assert_eq!(audio.read_chunk(1).unwrap(), [7]);
            client.sign_out().now();
            assert_eq!(
                audio.read_chunk(1).unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
        calls.join().unwrap();
    }
}

#[test]
fn later_translation_ranges_must_keep_the_initial_strong_etag_and_length() {
    const FIRST: &str =
        "Content-Range: bytes 0-1048575/1048577\r\nContent-Type: audio/mp4\r\nETag: \"track\"\r\n";
    const SAME: &str = "Content-Range: bytes 1048576-1048576/1048577\r\nContent-Type: audio/mp4\r\nETag: \"track\"\r\n";
    const CHANGED_TAG: &str = "Content-Range: bytes 1048576-1048576/1048577\r\nContent-Type: audio/mp4\r\nETag: \"changed\"\r\n";
    const CHANGED_LENGTH: &str = "Content-Range: bytes 1048576-1048576/1048578\r\nContent-Type: audio/mp4\r\nETag: \"track\"\r\n";
    for (headers, valid) in [(SAME, true), (CHANGED_TAG, false), (CHANGED_LENGTH, false)] {
        let mut data = replies();
        data.extend([(206, vec![7; 1 << 20], FIRST), (206, vec![9], headers)]);
        let (address, calls) = serve_with_headers(data);
        let (_client, _video, track) = play(&address);
        let mut audio = DirectStream::open(&track.uri).unwrap();
        assert_eq!(audio.size(), (1 << 20) + 1);
        let mut received = 0;
        while received < 1 << 20 {
            let bytes = audio.read_chunk((1 << 20) - received).unwrap();
            assert!(!bytes.is_empty() && bytes.iter().all(|&byte| byte == 7));
            received += bytes.len();
        }
        let last = audio.read_chunk(1);
        if valid {
            assert_eq!(last.unwrap(), [9]);
        } else {
            assert!(last.is_err());
        }
        let requests = calls.join().unwrap();
        assert_eq!(requests[4].range, "bytes=0-1048575");
        assert_eq!(requests[5].range, "bytes=1048576-1048576");
        assert_eq!(requests[5].validator, "\"track\"");
    }
}

#[test]
fn weak_translation_etag_is_checked_without_sending_it_in_if_range() {
    const MIB: usize = 1 << 20;
    const FIRST: &str = "Content-Range: bytes 0-1048575/1048577\r\nContent-Type: audio/mp4\r\nETag: W/\"track\"\r\n";
    const SAME: &str = "Content-Range: bytes 1048576-1048576/1048577\r\nContent-Type: audio/mp4\r\nETag: W/\"track\"\r\n";
    const CHANGED: &str = "Content-Range: bytes 1048576-1048576/1048577\r\nContent-Type: audio/mp4\r\nETag: W/\"changed\"\r\n";
    for (headers, valid) in [(SAME, true), (CHANGED, false)] {
        let mut data = replies();
        data.extend([(206, vec![7; MIB], FIRST), (206, vec![9], headers)]);
        let (address, calls) = serve_with_headers(data);
        let (_client, _video, track) = play(&address);
        let mut audio = direct::audio::open(&track.uri).expect("weak ETag should open");
        assert_eq!(audio.size(), (MIB + 1) as i64);
        let mut received = 0;
        while received < MIB {
            let bytes = audio.read_chunk(MIB - received).unwrap();
            assert!(!bytes.is_empty() && bytes.iter().all(|&byte| byte == 7));
            received += bytes.len();
        }
        let last = audio.read_chunk(1);
        if valid {
            assert_eq!(last.unwrap(), [9]);
        } else {
            assert!(last.is_err());
        }
        let requests = calls.join().unwrap();
        let [first, second] = &requests[4..] else {
            panic!("expected two sidecar requests");
        };
        assert_eq!(first.range, "bytes=0-1048575");
        assert_eq!(second.range, "bytes=1048576-1048576");
        assert!(second.validator.is_empty());
    }
}

#[test]
fn translation_drop_before_first_chunk_retries_once_from_zero() {
    assert_translation_resumes_after_drop(
        0,
        AUDIO_READ,
        AUDIO_READ,
        "bytes=0-31",
        (0..32).collect(),
    );
}

#[test]
fn translation_drop_after_first_chunk_resumes_at_first_undelivered_byte() {
    const CHUNK: usize = 128 * 1024;
    // Files that fit in the initial range are read in one chunk. Use a
    // larger file to exercise a drop after a decoder chunk was delivered.
    const FIRST: &str =
        "Content-Range: bytes 0-1048575/1048577\r\nContent-Type: audio/mp4\r\nETag: \"track\"\r\n";
    const RETRY: &str = "Content-Range: bytes 131072-1048576/1048577\r\nContent-Type: audio/mp4\r\nETag: \"track\"\r\n";
    let expected = (0..1_048_577)
        .map(|i| ((i / 4096 + i % 4096) % 251) as u8)
        .collect();
    assert_translation_resumes_after_drop(CHUNK, FIRST, RETRY, "bytes=131072-1048576", expected);
}

fn assert_translation_resumes_after_drop(
    resume_at: usize,
    first_headers: &'static str,
    retry_headers: &'static str,
    retry_range: &str,
    expected: Vec<u8>,
) {
    let first_len = expected.len().min(1 << 20);
    let mut data = replies();
    data.extend([
        (206, expected[..first_len].to_vec(), first_headers),
        (206, expected[resume_at..].to_vec(), retry_headers),
    ]);
    let mut response = 0;
    let (address, calls) = serve_with_writer(
        data,
        |_| {},
        move |stream, body| {
            response += 1;
            let bytes = if response == 5 {
                &body[..resume_at + 13]
            } else {
                body
            };
            stream.write_all(bytes).unwrap();
        },
    );
    let (_client, _video, track) = play(&address);
    let mut audio = direct::audio::open(&track.uri).unwrap();
    let mut received = Vec::new();
    loop {
        let bytes = audio.read_chunk(128 * 1024).expect("sidecar should retry");
        if bytes.is_empty() {
            break;
        }
        received.extend_from_slice(bytes);
        assert!(received.len() <= expected.len());
    }
    assert!(received == expected, "sidecar bytes changed after retry");
    let requests = calls.join().unwrap();
    let [first, retry] = &requests[4..] else {
        panic!("expected the initial sidecar request and one retry");
    };
    assert_eq!(first.range, "bytes=0-1048575");
    assert_eq!(retry.range, retry_range);
    assert_eq!(retry.validator, "\"track\"");
}
