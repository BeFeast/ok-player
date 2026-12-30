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
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

/// Four hours of YouTube sound stay well below this.
const MAX_BYTES: u64 = 256 * 1024 * 1024;
/// YouTube slows down a request for more than about ten megabytes.
const PIECE: u64 = 8 * 1024 * 1024;
/// For one request. What came until then stays, and the next request goes on from there.
const PATIENCE: Duration = Duration::from_secs(20);
const MAX_REDIRECTS: usize = 5;
/// YouTube tells about three guests in ten where the sound is and then answers 403 for it. That
/// stays so for this guest, and another one gets the sound at once (measured on 2026-12-30). More
/// requests from one address could cost the viewer the playback of YouTube.
const GUESTS: usize = 3;
/// Guests that YouTube refuses the player itself, for example until they sign in.
const REFUSALS: usize = 2;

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
    let (page, folder) = (page.to_owned(), folder.to_owned());
    apart(cancel, move |cancel| {
        fetch_with(&GuestPlayer::default(), &page, &folder, cancel)
    })
}

/// Run `work` on its own thread, so that a cancel counts at once and not when a silent server
/// gives up. The thread sees the cancel at its next step. The caller removes the folder.
fn apart(
    cancel: &AtomicBool,
    work: impl FnOnce(&AtomicBool) -> Result<PathBuf, NoAudio> + Send + 'static,
) -> Result<PathBuf, NoAudio> {
    let stopped = Arc::new(AtomicBool::new(cancel.load(Ordering::Acquire)));
    let seen = Arc::clone(&stopped);
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(work(&seen));
    });
    loop {
        match result.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(NoAudio::Refused),
            Err(mpsc::RecvTimeoutError::Timeout) if cancel.load(Ordering::Acquire) => {
                stopped.store(true, Ordering::Release);
                return Err(NoAudio::Canceled);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    }
}

/// `playing` lends its address only: its guest and its connections belong to the video that plays.
pub(crate) fn fetch_with(
    playing: &GuestPlayer,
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
    let own = playing.fresh();
    let id = youtube_video_id(page).ok_or(NoAudio::Unknown)?;
    let html = own.watch_page(&id);
    go_on()?;
    let html = html.ok_or(NoAudio::Unknown)?;
    if !is_public(&html, &id)? {
        return Err(NoAudio::NotPublic);
    }
    with_guests(
        |number| match number {
            0 => GuestPlayer::guest_of(&html),
            _ => own.new_guest(),
        },
        |visitor| own.sound(&id, page, visitor),
        folder,
        cancel,
    )
}

/// Ask as one guest after another until one gets the sound.
fn with_guests(
    guests: impl Fn(usize) -> Option<String>,
    sound: impl Fn(&str) -> Option<Sound>,
    folder: &Path,
    cancel: &AtomicBool,
) -> Result<PathBuf, NoAudio> {
    let (mut asked, mut refusals) = (Vec::new(), 0);
    for number in 0..GUESTS {
        if cancel.load(Ordering::Acquire) {
            return Err(NoAudio::Canceled);
        }
        let Some(guest) = guests(number).filter(|guest| !asked.contains(guest)) else {
            continue;
        };
        let found = sound(&guest);
        asked.push(guest);
        let Some(sound) = found else {
            refusals += 1;
            if refusals == REFUSALS {
                break;
            }
            continue;
        };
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
        match saved {
            Ok(()) => return Ok(path),
            Err(Fault::Canceled) => return Err(NoAudio::Canceled),
            Err(Fault::Forbidden) => (),
            Err(Fault::Broken) => return Err(NoAudio::Refused),
        }
    }
    Err(NoAudio::Refused)
}

/// Why a download ended early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    Canceled,
    /// Not for this guest.
    Forbidden,
    Broken,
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
    /// Where a redirect may lead.
    pub(crate) trusts: fn(&str) -> bool,
}

fn save(sound: &Sound, path: &Path, cancel: &AtomicBool) -> Result<(), Fault> {
    if !(1..=MAX_BYTES).contains(&sound.length) {
        return Err(Fault::Broken);
    }
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(PATIENCE))
            .timeout_connect(Some(Duration::from_secs(8)))
            .max_redirects(0)
            .build(),
    );
    let mut file = File::create(path).map_err(|_| Fault::Broken)?;
    let mut url = sound.url.clone();
    let (mut at, mut failures) = (0, 0);
    while at < sound.length {
        let before = at;
        match piece(&agent, sound, &mut url, &mut file, &mut at, cancel) {
            Ok(()) => (),
            Err(fault @ (Fault::Canceled | Fault::Forbidden)) => return Err(fault),
            // What came before the connection broke stays. The next request goes on from there.
            Err(error) => {
                failures = if at > before { 1 } else { failures + 1 };
                if failures > 2 {
                    return Err(error);
                }
            }
        }
    }
    file.flush().map_err(|_| Fault::Broken)
}

fn piece(
    agent: &ureq::Agent,
    sound: &Sound,
    url: &mut String,
    file: &mut File,
    at: &mut u64,
    cancel: &AtomicBool,
) -> Result<(), Fault> {
    let end = (*at + PIECE).min(sound.length);
    let mut redirects = 0;
    let reply = loop {
        if cancel.load(Ordering::Acquire) {
            return Err(Fault::Canceled);
        }
        let reply = agent
            .get(url.as_str())
            .header("User-Agent", &sound.agent)
            .header("Accept-Encoding", "identity")
            .header("Range", format!("bytes={at}-{}", end - 1))
            .call()
            .map_err(|error| match error {
                ureq::Error::StatusCode(403) => Fault::Forbidden,
                _ => Fault::Broken,
            })?;
        if !matches!(reply.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            break reply;
        }
        // As in playback: to another server of YouTube and nowhere else.
        redirects += 1;
        let target = reply.headers().get("Location");
        let target = target.and_then(|target| target.to_str().ok());
        match target.map(str::trim) {
            Some(target) if redirects <= MAX_REDIRECTS && (sound.trusts)(target) => {
                *url = target.to_owned();
            }
            _ => return Err(Fault::Forbidden),
        }
    };
    let expected = format!("bytes {at}-{}/{}", end - 1, sound.length);
    if reply.status() != 206
        || reply
            .headers()
            .get("Content-Range")
            .is_none_or(|range| range.as_bytes() != expected.as_bytes())
    {
        return Err(Fault::Broken);
    }
    let mut body = reply.into_body().into_reader().take(end - *at);
    let mut buffer = [0; 64 * 1024];
    while *at < end {
        if cancel.load(Ordering::Acquire) {
            return Err(Fault::Canceled);
        }
        let read = body.read(&mut buffer).map_err(|_| Fault::Broken)?;
        if read == 0 {
            return Err(Fault::Broken);
        }
        file.write_all(&buffer[..read]).map_err(|_| Fault::Broken)?;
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
        sync::Mutex,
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
                if let Some(target) = head.strip_prefix("GET /to/") {
                    // `/to/HOST/PATH` leads to `http://HOST/PATH`.
                    let target = target.split(' ').next().unwrap();
                    let _ = write!(
                        socket,
                        "HTTP/1.1 302 Found\r\nLocation: http://{target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    continue;
                }
                if head.starts_with("GET /forbidden") {
                    let _ = write!(
                        socket,
                        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    continue;
                }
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
            trusts: |url| url.starts_with("http://127.0.0.1:"),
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
            Err(Fault::Canceled)
        );
        assert!(requests.lock().unwrap().is_empty());
        let go = AtomicBool::new(false);
        // Another length than the one that was announced is another file.
        assert_eq!(save(&sound(url, 90), &path, &go), Err(Fault::Broken));
        assert_eq!(requests.lock().unwrap().len(), 3);
        for length in [0, MAX_BYTES + 1] {
            let refused = save(&sound("http://127.0.0.1:9/".to_owned(), length), &path, &go);
            assert_eq!(refused, Err(Fault::Broken));
        }
    }

    /// Runs over the guests named here. `403`: the sound is forbidden for this one, `no`: its
    /// request for the player is refused, `-`: no such guest came.
    fn over(
        guests: &[&str],
        cancel: &AtomicBool,
    ) -> (Result<Vec<u8>, NoAudio>, Vec<String>, usize) {
        let (url, requests) = media(vec![7; 100], None);
        let origin = url.strip_suffix("/videoplayback").unwrap();
        let folder = tempfile::tempdir().unwrap();
        let asked = Mutex::new(Vec::new());
        let result = with_guests(
            |number| {
                let guest = guests.get(number)?;
                (*guest != "-").then(|| (*guest).to_owned())
            },
            |guest| {
                asked.lock().unwrap().push(guest.to_owned());
                match guest {
                    _ if guest.starts_with("no") => None,
                    _ if guest.starts_with("403") => {
                        Some(sound(format!("{origin}/forbidden"), 100))
                    }
                    _ => Some(sound(url.clone(), 100)),
                }
            },
            folder.path(),
            cancel,
        );
        let result = result.map(|path| std::fs::read(path).unwrap());
        if result.is_err() {
            assert_eq!(
                folder.path().read_dir().unwrap().count(),
                0,
                "nothing stays"
            );
        }
        let requests = requests.lock().unwrap().len();
        (result, asked.into_inner().unwrap(), requests)
    }

    #[test]
    fn a_guest_that_gets_no_sound_makes_room_for_another_one_at_once() {
        let go = AtomicBool::new(false);
        let whole = || Ok(vec![7; 100]);
        // One request for a forbidden guest: asking again as the same one does not help.
        for (guests, asked, requests) in [
            (&["good"][..], &["good"][..], 1),
            (&["403a", "good"], &["403a", "good"], 2),
            (&["403a", "403b", "good"], &["403a", "403b", "good"], 3),
            (&["403a", "403a", "good"], &["403a", "good"], 2),
            (&["-", "good"], &["good"], 1),
            (&["no", "good"], &["no", "good"], 1),
        ] {
            let (result, by, made) = over(guests, &go);
            assert_eq!(result, whole(), "{guests:?}");
            assert_eq!(
                (by, made),
                (asked.iter().map(|s| (*s).to_owned()).collect(), requests)
            );
        }
    }

    #[test]
    fn the_search_for_a_guest_ends() {
        let go = AtomicBool::new(false);
        for (guests, asked, requests) in [
            (&["403a", "403b", "403c", "good"][..], 3, 3),
            (&["403a", "403a", "403a", "good"], 1, 1),
            (&["no1", "no2", "good"], 2, 0),
        ] {
            let (result, by, made) = over(guests, &go);
            assert_eq!(
                (result, by.len(), made),
                (Err(NoAudio::Refused), asked, requests)
            );
        }
        let (result, asked, _) = over(&["good"], &AtomicBool::new(true));
        assert_eq!((result, asked.len()), (Err(NoAudio::Canceled), 0));
    }

    #[test]
    fn a_cancel_between_two_guests_ends_the_search() {
        let folder = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let asked = Mutex::new(0);
        let result = with_guests(
            |number| Some(number.to_string()),
            |_| {
                *asked.lock().unwrap() += 1;
                cancel.store(true, Ordering::Release);
                None
            },
            folder.path(),
            &cancel,
        );
        assert_eq!(
            (result, *asked.lock().unwrap()),
            (Err(NoAudio::Canceled), 1)
        );
    }

    #[test]
    fn a_redirect_is_followed_to_a_trusted_server_only() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("audio.webm");
        let go = AtomicBool::new(false);
        let body = vec![9; PIECE as usize + 10];
        let (there, asked) = media(body.clone(), None);
        let (here, first) = media(body.clone(), None);
        let here = here.strip_suffix("/videoplayback").unwrap();
        let target = there.strip_prefix("http://").unwrap();
        let length = body.len() as u64;
        save(&sound(format!("{here}/to/{target}"), length), &path, &go).unwrap();
        assert!(std::fs::read(&path).unwrap() == body);
        assert_eq!(asked.lock().unwrap().len(), 2);
        assert_eq!(
            first.lock().unwrap().len(),
            1,
            "the next piece goes there at once"
        );

        let elsewhere = sound(format!("{here}/to/localhost:9/videoplayback"), length);
        assert_eq!(save(&elsewhere, &path, &go), Err(Fault::Forbidden));
        // A circle ends.
        let circle = here.strip_prefix("http://").unwrap();
        let circle = format!(
            "{here}/to/{circle}/to/{circle}/to/{circle}/to/{circle}/to/{circle}/to/{target}"
        );
        assert_eq!(
            save(&sound(circle, length), &path, &go),
            Err(Fault::Forbidden)
        );
    }

    #[test]
    fn a_cancel_does_not_wait_for_a_silent_server() {
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/videoplayback", silent.local_addr().unwrap());
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("audio.webm");
        let cancel = Arc::new(AtomicBool::new(false));
        let viewer = Arc::clone(&cancel);
        // The request has reached the server, which never answers.
        thread::spawn(move || {
            let connection = silent.accept().unwrap();
            viewer.store(true, Ordering::Release);
            thread::sleep(PATIENCE);
            drop(connection);
        });
        let started = std::time::Instant::now();
        let result = apart(&cancel, move |cancel| {
            save(&sound(url, 100), &path, cancel)
                .map(|()| path)
                .map_err(|_| NoAudio::Refused)
        });
        assert_eq!(result, Err(NoAudio::Canceled));
        assert!(started.elapsed() < PATIENCE / 4, "{:?}", started.elapsed());
    }
}
