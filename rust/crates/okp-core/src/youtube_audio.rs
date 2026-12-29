//! The sound of one public YouTube video as a file, for a transcription (#1189).
//!
//! It comes from the guest request that also starts playback: no sign-in, no cookies. The
//! extractor often gets no separate sound without a sign-in, so it is only the spare.
//!
//! Who has the address can watch an unlisted video too, and a guest's reply does not tell the
//! two apart. The page does: it carries a `PRIVACY_…` badge for everything that is not public.
use crate::youtube_access::youtube_video_id;
use crate::youtube_direct::GuestPlayer;
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

/// Four hours of YouTube sound stay well below this.
const MAX_BYTES: u64 = 256 * 1024 * 1024;
/// YouTube slows down a request for more than about ten megabytes.
const PIECE: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoAudio {
    Canceled,
    /// The page says that it is unlisted or private.
    NotPublic,
    /// The page did not come, or not in a form that says it.
    Unknown,
    /// The video is public. Its sound did not come this way.
    Refused,
}

/// Write the sound into `folder`: `audio.m4a` or `audio.webm`, as YouTube has it.
pub fn fetch(page: &str, folder: &Path, cancel: &AtomicBool) -> Result<PathBuf, NoAudio> {
    fetch_with(&GuestPlayer::default(), page, folder, cancel)
}

fn fetch_with(
    guest: &GuestPlayer,
    page: &str,
    folder: &Path,
    cancel: &AtomicBool,
) -> Result<PathBuf, NoAudio> {
    let go_on = || {
        if cancel.load(Ordering::Acquire) {
            Err(NoAudio::Canceled)
        } else {
            Ok(())
        }
    };
    go_on()?;
    let id = youtube_video_id(page).ok_or(NoAudio::Unknown)?;
    let html = guest.watch_page(&id);
    go_on()?;
    let html = html.ok_or(NoAudio::Unknown)?;
    if !is_public(&html, &id)? {
        return Err(NoAudio::NotPublic);
    }
    let sound = guest.sound(&id, page, &html).ok_or(NoAudio::Refused)?;
    go_on()?;
    let extension = match sound.extension.as_str() {
        "m4a" => "m4a",
        "webm" => "webm",
        _ => return Err(NoAudio::Refused),
    };
    let path = folder.join(format!("audio.{extension}"));
    let saved = save(&sound, &path, cancel);
    if saved.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    saved.map(|()| path)
}

fn is_public(html: &str, id: &str) -> Result<bool, NoAudio> {
    if !html.contains("\"videoPrimaryInfoRenderer\"")
        || !html.contains(&format!("\"videoId\":\"{id}\""))
    {
        return Err(NoAudio::Unknown);
    }
    Ok(!html.contains("\"PRIVACY_"))
}

/// Where the sound is.
pub(crate) struct Sound {
    pub(crate) url: String,
    pub(crate) length: u64,
    pub(crate) extension: String,
    pub(crate) agent: String,
}

fn save(sound: &Sound, path: &Path, cancel: &AtomicBool) -> Result<(), NoAudio> {
    if !(1..=MAX_BYTES).contains(&sound.length) {
        return Err(NoAudio::Refused);
    }
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(90)))
            .timeout_connect(Some(Duration::from_secs(8)))
            .max_redirects(0)
            .build(),
    );
    let mut file = File::create(path).map_err(|_| NoAudio::Refused)?;
    let (mut at, mut failures) = (0, 0);
    while at < sound.length {
        let before = at;
        match piece(&agent, sound, &mut file, &mut at, cancel) {
            Ok(()) => (),
            Err(NoAudio::Canceled) => return Err(NoAudio::Canceled),
            // What came before the connection broke stays. The next request goes on from there.
            Err(error) => {
                failures = if at > before { 1 } else { failures + 1 };
                if failures > 2 {
                    return Err(error);
                }
            }
        }
    }
    file.flush().map_err(|_| NoAudio::Refused)
}

fn piece(
    agent: &ureq::Agent,
    sound: &Sound,
    file: &mut File,
    at: &mut u64,
    cancel: &AtomicBool,
) -> Result<(), NoAudio> {
    let end = (*at + PIECE).min(sound.length);
    if cancel.load(Ordering::Acquire) {
        return Err(NoAudio::Canceled);
    }
    let reply = agent
        .get(&sound.url)
        .header("User-Agent", &sound.agent)
        .header("Accept-Encoding", "identity")
        .header("Range", format!("bytes={at}-{}", end - 1))
        .call()
        .map_err(|_| NoAudio::Refused)?;
    let expected = format!("bytes {at}-{}/{}", end - 1, sound.length);
    if reply.status() != 206
        || reply
            .headers()
            .get("Content-Range")
            .is_none_or(|range| range.as_bytes() != expected.as_bytes())
    {
        return Err(NoAudio::Refused);
    }
    let mut body = reply.into_body().into_reader().take(end - *at);
    let mut buffer = [0; 64 * 1024];
    while *at < end {
        if cancel.load(Ordering::Acquire) {
            return Err(NoAudio::Canceled);
        }
        let read = body.read(&mut buffer).map_err(|_| NoAudio::Refused)?;
        if read == 0 {
            return Err(NoAudio::Refused);
        }
        file.write_all(&buffer[..read])
            .map_err(|_| NoAudio::Refused)?;
        *at += read as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::{Arc, Mutex},
        thread,
    };

    const ID: &str = "fixture0001";

    fn html(badge: &str) -> String {
        format!(
            r#"{{"VISITOR_DATA":"CgtGuest%3D"}}{{"videoPrimaryInfoRenderer":{{"videoId":"{ID}"{badge}}}}}"#
        )
    }

    #[test]
    fn only_a_page_without_a_privacy_badge_is_public() {
        assert_eq!(is_public(&html(""), ID), Ok(true));
        for badge in ["UNLISTED", "PRIVATE"] {
            let badge = format!(r#","icon":{{"iconType":"PRIVACY_{badge}"}}"#);
            assert_eq!(is_public(&html(&badge), ID), Ok(false));
        }
        for other in [
            "",
            "<html>consent</html>",
            &html("").replace(ID, "another0001"),
        ] {
            assert_eq!(is_public(other, ID), Err(NoAudio::Unknown), "{other}");
        }
    }

    type Requests = Arc<Mutex<Vec<String>>>;

    /// Serves `body` in ranges and closes the second connection after `cut` bytes.
    fn media(body: Vec<u8>, cut: Option<usize>) -> (String, Requests) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/videoplayback", listener.local_addr().unwrap());
        let requests = Requests::default();
        let seen = Arc::clone(&requests);
        thread::spawn(move || {
            for socket in listener.incoming() {
                let mut reader = BufReader::new(socket.unwrap());
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut head).unwrap() == 0 {
                        break;
                    }
                }
                let range = head.to_ascii_lowercase();
                let range = range
                    .split("range: bytes=")
                    .nth(1)
                    .and_then(|r| r.lines().next())
                    .unwrap()
                    .to_owned();
                let (from, to) = range.split_once('-').unwrap();
                let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
                let number = {
                    let mut seen = seen.lock().unwrap();
                    seen.push(range.clone());
                    seen.len()
                };
                let part = &body[from..=to];
                let mut socket = reader.into_inner();
                let _ = write!(
                    socket,
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{to}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len(),
                    part.len()
                );
                let part = match cut {
                    Some(cut) if number == 2 => &part[..cut],
                    _ => part,
                };
                let _ = socket.write_all(part);
            }
        });
        (url, requests)
    }

    fn sound(url: String, length: u64) -> Sound {
        Sound {
            url,
            length,
            extension: "webm".to_owned(),
            agent: "player".to_owned(),
        }
    }

    #[test]
    fn the_sound_comes_in_pieces_and_goes_on_after_a_broken_connection() {
        let body: Vec<u8> = (0..PIECE as usize * 2 + 500)
            .map(|n| (n % 251) as u8)
            .collect();
        let (url, requests) = media(body.clone(), Some(1000));
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("audio.webm");
        let whole = sound(url, body.len() as u64);
        save(&whole, &path, &AtomicBool::new(false)).unwrap();
        assert!(std::fs::read(&path).unwrap() == body, "every byte, once");
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert_eq!(requests[0], format!("0-{}", PIECE - 1));
        assert_eq!(requests[1], format!("{PIECE}-{}", PIECE * 2 - 1));
        assert!(requests[2].starts_with(&format!("{}-", PIECE + 1000)));
    }

    #[test]
    fn a_canceled_or_refused_download_ends() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("audio.webm");
        let (url, requests) = media(vec![1; 100], None);
        let stopped = AtomicBool::new(true);
        assert_eq!(
            save(&sound(url.clone(), 100), &path, &stopped),
            Err(NoAudio::Canceled)
        );
        assert!(requests.lock().unwrap().is_empty());
        let go = AtomicBool::new(false);
        // Another length than the one that was announced is another file.
        assert_eq!(save(&sound(url, 90), &path, &go), Err(NoAudio::Refused));
        assert_eq!(requests.lock().unwrap().len(), 3);
        for length in [0, MAX_BYTES + 1] {
            let refused = save(&sound("http://127.0.0.1:9/".to_owned(), length), &path, &go);
            assert_eq!(refused, Err(NoAudio::Refused));
        }
    }
}
