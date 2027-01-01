//! Repeat One of a video of YouTube (#1764), over the real libmpv and a host that counts what it is
//! asked for. No test here contacts YouTube.

use super::*;
use okp_core::url_resolver::{Av1Video, UrlResolverMode, parse_yt_dlp_json};
use std::io::{BufRead, BufReader, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

const LENGTH: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    OneFile,
    TwoFiles,
    Hls,
}

/// How the host answers. The first lookup names `/a/` addresses and any later one of yt-dlp `/b/`.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::tests) enum Host {
    Answers,
    /// The connection breaks in the middle of the file.
    BreaksOff,
    /// The first address has run out.
    RefusesTheFirst,
    /// Allow the resolver probe, then refuse the engine's first request.
    RefusesAfterProbe,
    RefusesAll,
}

struct Page {
    player: Player,
    host: Arc<Mutex<Host>>,
    asked: Arc<AtomicUsize>,
    guests: Arc<AtomicUsize>,
    loaded: Cell<usize>,
}

/// Frames of MP3 without a sound: what a segment of HLS can be made of.
fn quiet_mp3(seconds: u32) -> Vec<u8> {
    let mut frame = vec![0xff, 0xfb, 0x90, 0x00];
    frame.resize(417, 0);
    frame.repeat((f64::from(seconds) * 44_100.0 / 1152.0) as usize)
}

pub(in crate::tests) fn serve(
    media: Vec<u8>,
    media_type: &'static str,
    host: Arc<Mutex<Host>>,
    asked: Arc<AtomicUsize>,
) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let list = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:3\n#EXTINF:3.0,\npart.mp3\n#EXT-X-ENDLIST\n";
    let files = Arc::new([list.as_bytes().to_vec(), quiet_mp3(LENGTH), media]);
    thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let (files, host, asked) = (files.clone(), host.clone(), asked.clone());
            thread::spawn(move || {
                let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
                let Some(Ok(first)) = lines.next() else {
                    return;
                };
                let mut from = 0;
                while let Some(Ok(line)) = lines.next()
                    && !line.is_empty()
                {
                    let line = line.to_ascii_lowercase();
                    if let Some(range) = line.strip_prefix("range: bytes=") {
                        from = range.split('-').next().unwrap().parse().unwrap();
                    }
                }
                let previous = asked.fetch_add(1, Ordering::SeqCst);
                let host = *host.lock().unwrap();
                if host == Host::RefusesAfterProbe && previous == 0 {
                    let _ =
                        socket.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
                    return;
                }
                if matches!(host, Host::RefusesAll | Host::RefusesAfterProbe)
                    || host == Host::RefusesTheFirst && first.contains("/a/")
                {
                    let _ = socket.write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    return;
                }
                let (file, kind) = if first.contains(".m3u8") {
                    (&files[0], "application/vnd.apple.mpegurl")
                } else if first.contains(".mp3") {
                    (&files[1], "audio/mpeg")
                } else {
                    (&files[2], media_type)
                };
                let (size, rest) = (file.len(), &file[from.min(file.len())..]);
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: {kind}\r\nAccept-Ranges: bytes\r\n\
                     Content-Range: bytes {from}-{}/{size}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    size - 1,
                    rest.len()
                );
                let _ = socket.write_all(head.as_bytes());
                let most = match host {
                    Host::BreaksOff => (size / 2).saturating_sub(from),
                    _ => rest.len(),
                };
                let _ = socket.write_all(&rest[..most.min(rest.len())]);
            });
        }
    });
    port
}

impl Page {
    /// `PAGE` is open and repeats, and `OTHER` follows it in Up Next.
    fn new(kind: Kind, seconds: u32) -> Self {
        let player = Player::new();
        let sound = player.root.path().join("short.wav");
        silence(&sound, seconds);
        let host = Arc::new(Mutex::new(Host::Answers));
        let (asked, guests) = (Arc::default(), Arc::<AtomicUsize>::default());
        let port = serve(
            fs::read(sound).unwrap(),
            "audio/wav",
            Arc::clone(&host),
            Arc::clone(&asked),
        );
        let reply = move |which: &str| {
            let at = format!("http://127.0.0.1:{port}/{which}");
            let streams = match kind {
                Kind::OneFile => {
                    format!(r#""url":"{at}/one.mp4","vcodec":"avc1","acodec":"mp4a","height":360"#)
                }
                Kind::Hls => format!(
                    r#""url":"{at}/list.m3u8","protocol":"m3u8_native","vcodec":"avc1","acodec":"mp4a","height":360"#
                ),
                Kind::TwoFiles => format!(
                    r#""requested_formats":[{{"url":"{at}/h264","vcodec":"avc1","acodec":"none","height":1080}},{{"url":"{at}/sound","vcodec":"none","acodec":"opus"}}]"#
                ),
            };
            format!(r#"{{"title":"T","duration":{seconds},{streams}}}"#)
        };
        let root = player.root.path().join("data");
        super::super::av1_choice::install_tools(&root);
        {
            use okp_core::managed_tools::{ManagedTool, ToolSpec};
            let tool = ManagedTool::new(&root, ToolSpec::yt_dlp().unwrap()).executable_path();
            let runs = player.root.path().join("runs");
            let answer = format!(
                "#!/bin/sh\necho run >> '{}'\ncat <<'END'\n{}\nEND\n",
                runs.display(),
                reply("b")
            );
            okp_test_fixtures::write_executable(&tool, answer);
        }
        let count = Arc::clone(&guests);
        let resolves = Arc::new(move |page: &str, _: &_, _: &_| {
            count.fetch_add(1, Ordering::SeqCst);
            // One without a sound of its own would give way to that of yt-dlp at once.
            if kind != Kind::TwoFiles {
                return None;
            }
            let mut stream = parse_yt_dlp_json(&reply("a"), page).ok()?;
            stream.av1 = Some(Av1Video {
                media_url: format!("http://127.0.0.1:{port}/a/av1"),
                content_length: None,
                ext: None,
            });
            Some(stream)
        });
        {
            let resolver = &mut player.state.borrow_mut().url_resolver;
            let system = UrlResolverMode::System;
            resolver.configure(system, None, Some(3000)).unwrap();
            resolver.set_data_dir(Some(root));
            resolver.configure_access(false, true);
            resolver.set_guest_resolvers(Some(resolves.clone()), Some(resolves));
        }
        let page = Self {
            player,
            host,
            asked,
            guests,
            loaded: Cell::new(0),
        };
        page.open();
        page
    }

    fn open(&self) {
        let rows = [PAGE, OTHER].map(|url| PlaylistItem::Url(url.to_owned()));
        assert!(play_list(&self.player.state, rows.to_vec()));
        let mut state = self.player.state.borrow_mut();
        state.playlist.set_repeat(RepeatMode::One);
    }

    /// One poll of the window.
    fn look(&self) {
        let state = &self.player.state;
        let events = {
            let state = &mut *state.borrow_mut();
            let mpv = state.mpv.as_ref().unwrap();
            state
                .resolved_playback
                .take_entry_events(mpv, &mut state.url_resolver)
        };
        for event in events {
            let entry = event.playlist_entry_id;
            let resolves = state.borrow().url_resolver.is_resolving();
            if resolves || is_stale_engine_entry(state, entry) {
                continue;
            }
            match event.event {
                MpvEvent::FileLoaded { .. } => {
                    self.loaded.set(self.loaded.get() + 1);
                    state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
                    history_media_loaded(state);
                    try_pending_playback_preferences(state);
                }
                MpvEvent::EndFile {
                    reason,
                    path,
                    last_duration,
                    ..
                } if reason.is_eof() => {
                    if !handle_interrupted_eof(state, path.as_deref(), last_duration) {
                        current_item_ended(state, entry, path.as_deref(), last_duration);
                    }
                }
                MpvEvent::EndFile {
                    reason: EndFileReason::Error(error),
                    path,
                    diagnostic_messages,
                    ..
                } => {
                    let path = path.as_deref();
                    if !fallback_cached_replay_to_url(state, path)
                        && !fallback_guest_or_kept_stream(state, path)
                        && !retry_refused_stream(state, path, &diagnostic_messages)
                    {
                        apply_endfile_error(state, error, entry, path, &diagnostic_messages);
                    }
                }
                _ => {}
            }
        }
        poll_url_resolution(state);
        refresh_history(state);
        poll_playlist(state);
        sync_round(state, Instant::now());
    }

    fn until(&self, what: &str, done: impl Fn() -> bool) {
        self.player.until(what, || {
            self.look();
            thread::sleep(Duration::from_millis(15));
            done()
        });
    }

    fn time(&self) -> f64 {
        let place = self.player.mpv(Mpv::observed_playback_state).time_pos;
        place.unwrap_or_default()
    }

    /// It has loaded for the `times`th time, and plays.
    fn plays(&self, times: usize, what: &str) {
        self.until(what, || {
            self.loaded.get() >= times && self.is(network_media::MediaLoadState::Playing) && {
                let at = self.time();
                at > 0.2 && at < 2.0
            }
        });
        assert_eq!(self.loaded.get(), times, "{what}");
    }

    fn is(&self, load: network_media::MediaLoadState) -> bool {
        self.player.state.borrow().media_load_state == load
    }

    /// Guests that were asked, and runs of yt-dlp.
    fn lookups(&self) -> (usize, usize) {
        let runs = fs::read_to_string(self.player.root.path().join("runs"));
        let runs = runs.map_or(0, |runs| runs.lines().count());
        (self.guests.load(Ordering::SeqCst), runs)
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }

    /// Nothing more is asked for in the next two seconds.
    fn is_quiet(&self, what: &str) {
        let before = (self.asked(), self.lookups(), self.loaded.get());
        let since = Instant::now();
        self.until("two seconds", || since.elapsed() > Duration::from_secs(2));
        let now = (self.asked(), self.lookups(), self.loaded.get());
        assert_eq!(now, before, "{what}");
    }

    fn answers(&self, host: Host) {
        *self.host.lock().unwrap() = host;
    }

    fn queue(&self) -> (Vec<PlaylistItem>, Option<usize>) {
        let state = self.player.state.borrow();
        let list = state.playlist.list();
        (list.items().to_vec(), list.current_index())
    }

    /// The desktop is told that it does not play, and Play begins the video from its start.
    fn stands_until_play(&self, times: usize) {
        let state = &self.player.state;
        assert!(crate::queue_resume::page_waits(&state.borrow()));
        let card = state.borrow().last_load_diagnostic.clone().unwrap();
        assert_eq!(card.message, "T", "the title of the video");
        let playback = self.player.mpv(Mpv::observed_playback_state);
        let shown = crate::playback::presented_playback(&state.borrow(), Some(playback));
        let told = mpris_snapshot_from_state(&state.borrow(), shown);
        assert_eq!(told.playback_status(), "Paused");
        self.is_quiet("it stands");
        self.answers(Host::Answers);
        crate::playback::toggle_play_pause(state);
        self.plays(times, "Play begins it again");
    }

    /// Whether History has the video as watched to its end.
    fn finished(&self) -> bool {
        use okp_core::history_format::HistoryStateKind::Finished;
        let page = PlaylistItem::Url(PAGE.to_owned());
        let rows = self.player.state.borrow().history.search("");
        rows.iter()
            .any(|row| row.source() == page && row.state_kind == Finished)
    }

    fn a_round_loads(&self) {
        self.until("a round loads", || {
            self.is(network_media::MediaLoadState::Loading)
        });
    }

    fn history(&self) -> Option<f64> {
        let page = PlaylistItem::Url(PAGE.to_owned());
        save_current_progress(&self.player.state);
        let state = self.player.state.borrow();
        state.history.resume_position_for_source(&page)
    }
}

fn every_round_plays(kind: Kind) {
    let page = Page::new(kind, LENGTH);
    page.plays(1, "it opens");
    page.until("the lookups are over", || page.time() > 1.0);
    let (lookups, asked, queue) = (page.lookups(), page.asked(), page.queue());
    for round in 1..=3 {
        page.a_round_loads();
        assert!(page.finished(), "one viewing for each round");
        page.plays(1 + round, &format!("{kind:?}, round {round}"));
        assert!(page.history().is_none_or(|at| at < 2.0), "not at its end");
    }
    assert_eq!(page.lookups(), lookups, "the address is known");
    assert!(
        page.asked() - asked <= 3 * asked,
        "{asked} of the first one"
    );
    assert_eq!(page.queue(), queue);
}

#[test]
fn a_video_of_one_file_repeats() {
    every_round_plays(Kind::OneFile);
}

#[test]
fn a_video_of_two_files_repeats() {
    every_round_plays(Kind::TwoFiles);
}

#[test]
fn a_video_in_hls_repeats() {
    every_round_plays(Kind::Hls);
}

#[test]
fn a_video_that_repeats_keeps_what_the_viewer_chose() {
    let page = Page::new(Kind::TwoFiles, LENGTH);
    let player = &page.player;
    page.plays(1, "it opens");
    assert_eq!(
        crate::av1_choice::change(&mut player.state.borrow_mut()),
        Some(true)
    );
    page.plays(2, "in AV1");
    player.add("a.srt");
    player.add("scribe.srt");
    let files = ["a.srt", "scribe.srt"];
    player.has_files(&files, Some("scribe.srt"), None, "added");
    let first = player.number_of("a.srt");
    assert!(pick_track(&player.state, TrackSlot::Subtitle, first));
    adjust_subtitle_delay(&player.state, 0.25);
    player.mpv(|mpv| mpv.set_volume(40.0)).unwrap();
    player.mpv(|mpv| mpv.set_speed(1.25)).unwrap();
    player.engine_has_answered();
    save_current_preferences(&player.state);
    for round in 3..=5 {
        page.plays(round, "a round");
        player.has_files(&files, Some("a.srt"), None, "after a round");
        assert_eq!(player.shown().subtitle_delay, 0.25);
        let playback = player.mpv(Mpv::observed_playback_state);
        assert_eq!((playback.volume, playback.speed), (Some(40.0), Some(1.25)));
        let url = player.state.borrow().resolved_engine_url.clone().unwrap();
        assert!(url.contains("/av1"), "{url}");
    }
}

#[test]
fn a_saved_copy_repeats_without_the_network() {
    let page = Page::new(Kind::OneFile, LENGTH);
    let state = &page.player.state;
    page.plays(1, "it opens");
    let copy = page.player.root.path().join("short.wav");
    let entry = page.player.mpv(|mpv| mpv.load_file_async(&copy)).unwrap();
    {
        let state = &mut *state.borrow_mut();
        state.resolved_playback.clear();
        state.resolved_engine_url = None;
        state.current_engine_entry = entry;
        state.replay_engine_path = Some(copy.clone());
        state.media_load_state = network_media::MediaLoadState::Loading;
    }
    page.plays(2, "the copy");
    let before = (page.asked(), page.lookups());
    for round in 3..=5 {
        page.plays(round, "a round of the copy");
        assert_eq!(state.borrow().replay_engine_path.as_ref(), Some(&copy));
    }
    assert_eq!((page.asked(), page.lookups()), before);
    // The copy is gone: the page goes on from the network.
    fs::remove_file(copy).unwrap();
    page.plays(6, "from the network");
    assert_eq!(state.borrow().replay_engine_path, None);
    assert!(page.asked() > before.0);
}

#[test]
fn a_connection_that_breaks_is_no_end_of_a_round() {
    // In the middle: a second and a half from either limit, for a slow computer.
    let page = Page::new(Kind::OneFile, 7);
    page.answers(Host::BreaksOff);
    page.open();
    page.until("it stops", || {
        page.is(network_media::MediaLoadState::Failed)
    });
    let times = page.loaded.get() + 1;
    page.stands_until_play(times);
}

#[test]
fn an_address_that_has_run_out_is_looked_up_once() {
    let page = Page::new(Kind::TwoFiles, LENGTH);
    page.plays(1, "it opens");
    page.until("the lookups are over", || page.time() > 1.0);
    let (guests, runs) = page.lookups();
    page.answers(Host::RefusesTheFirst);
    page.until("the next round", || {
        page.loaded.get() > 1 && page.time() > 0.2 && page.time() < 2.0
    });
    let now = page.lookups();
    assert!(now.0 + now.1 <= guests + runs + 2, "{now:?}");
    let url = page.player.state.borrow().resolved_engine_url.clone();
    assert!(url.unwrap().contains("/b/"));
    let times = page.loaded.get();
    page.plays(times + 1, "and the one after it");
    assert_eq!(page.lookups(), now, "the new address is known");
}

#[test]
fn a_host_that_refuses_ends_the_rounds() {
    let page = Page::new(Kind::TwoFiles, LENGTH);
    page.plays(1, "it opens");
    page.until("the end comes near", || page.time() > 1.0);
    page.answers(Host::RefusesAll);
    page.until("it is given up", || {
        page.is(network_media::MediaLoadState::Failed)
    });
    let state = &page.player.state;
    assert!(!crate::queue_resume::page_waits(&state.borrow()));
    page.is_quiet("the card is in front");
}

#[test]
fn a_video_that_the_viewer_moves_to_its_end_repeats_and_was_not_watched() {
    let page = Page::new(Kind::OneFile, 60);
    page.plays(1, "it opens");
    assert!(crate::playback::seek_absolute(&page.player.state, 60.0));
    page.a_round_loads();
    assert!(!page.finished());
    page.plays(2, "it begins again");
}

#[test]
fn a_video_that_repeats_in_a_private_session_leaves_nothing() {
    let page = Page::new(Kind::OneFile, LENGTH);
    page.player.private(true);
    page.open();
    let times = page.loaded.get() + 1;
    page.plays(times, "in private");
    page.plays(times + 1, "a round");
    page.a_round_loads();
    assert!(!page.finished());
}

#[test]
fn what_the_viewer_does_while_a_round_loads_wins() {
    let page = Page::new(Kind::OneFile, LENGTH);
    let state = &page.player.state;
    page.plays(1, "it opens");
    page.a_round_loads();
    page.player.mpv(|mpv| mpv.set_paused(true)).unwrap();
    page.until("it has loaded", || page.loaded.get() == 2);
    page.is_quiet("a pause stays");
    assert!(page.player.mpv(Mpv::observed_playback_state).paused);
    page.player.mpv(|mpv| mpv.set_paused(false)).unwrap();

    // Repeat is off: the round that has begun is the last one, and Up Next goes on.
    page.plays(2, "Play");
    page.a_round_loads();
    state.borrow_mut().playlist.set_repeat(RepeatMode::Off);
    page.plays(3, "the round that had begun");
    page.plays(4, "the next row");
    assert_eq!(state.borrow().current_url.as_deref(), Some(OTHER));

    state.borrow_mut().playlist.set_repeat(RepeatMode::One);
    page.a_round_loads();
    assert!(navigate_playlist(state, -1));
    page.plays(5, "Previous");
    assert_eq!(state.borrow().current_url.as_deref(), Some(PAGE));
    page.a_round_loads();
    let song = page.player.song.clone();
    assert!(play_list(state, vec![song.clone()]));
    page.until("a song", || page.loaded.get() == 6);
    page.is_quiet("the page does not come back");
    assert_eq!(current_history_source(&state.borrow()), Some(song));
}
