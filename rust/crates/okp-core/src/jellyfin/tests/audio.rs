use super::*;

const AUDIO_PROBE: &str =
    "Content-Range: bytes 0-0/32\r\nContent-Type: audio/mp4\r\nETag: \"track\"\r\n";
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
    data.extend([(206, vec![1], AUDIO_PROBE), (206, vec![7; 32], AUDIO_READ)]);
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
    for req in &requests[4..] {
        assert!(
            req.line
                .starts_with(&format!("GET /jf/OKPlayer/Audio/{ID}/{ID}/0 "))
        );
        assert!(req.auth.contains("private-token"));
    }
    assert_eq!(requests[5].validator, "\"track\"");
}
#[test]
fn mismatched_translation_responses_cannot_replace_playing_video() {
    for probe in [
        "Content-Range: bytes 0-0/32\r\nContent-Type: video/mp4\r\nETag: \"track\"\r\n",
        "Content-Range: bytes 0-0/32\r\nContent-Type: audio/mp4\r\n",
        "Content-Range: bytes 0-0/2000000000\r\nContent-Type: audio/mp4\r\nETag: \"track\"\r\n",
    ] {
        let mut data = replies();
        data.push((206, vec![1], probe));
        let (address, calls) = serve_with_headers(data);
        let (_client, video, track) = play(&address);
        assert!(DirectStream::open(&track.uri).is_none());
        assert!(video.size() > 0);
        calls.join().unwrap();
    }
}

/// The server answers for the sound when the viewer has just signed out (#1875).
#[test]
fn a_translation_that_comes_after_the_sign_out_does_not_open() {
    for leaves in [false, true] {
        let mut data = replies();
        data.push((206, vec![1], AUDIO_PROBE));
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
        assert_eq!(DirectStream::open(&track.uri).is_some(), !leaves);
        calls.join().unwrap();
    }
}
