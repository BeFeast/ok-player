//! Tracks, delays and the A-B loop belong to one file (#1662), over the real libmpv.

mod last_subtitle;
mod live_statistics;
mod page_repeat;
mod youtube_captions;

use super::*;
use crate::file_choices::{looped, pick_track};
use crate::music_lane::{LaneReturn, start_lane, swap_lanes};
use okp_core::hand_picked_tracks::TrackSlot;
use okp_core::media_lanes::MediaLane;

const LIMIT: Duration = Duration::from_secs(60);
const LOOP: AbLoopState = AbLoopState {
    a: Some(1.0),
    b: Some(20.0),
};

/// What the engine has: audio, first and second subtitles, both delays and the loop.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shown {
    audio: Option<i64>,
    first: Option<i64>,
    second: Option<i64>,
    subtitle_delay: f64,
    audio_delay: f64,
    ab_loop: AbLoopState,
}

struct Player {
    state: Rc<RefCell<PlayerState>>,
    films: Vec<PlaylistItem>,
    song: PlaylistItem,
    root: tempfile::TempDir,
}

pub(crate) fn silence(path: &Path, seconds: u32) {
    let bytes = 16_000 * seconds;
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(8_000u32.to_le_bytes());
    wav.extend(16_000u32.to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend(bytes.to_le_bytes());
    wav.resize(44 + bytes as usize, 0);
    fs::write(path, wav).unwrap();
}

impl Player {
    /// Three episodes, each with two audio tracks and two files of subtitles, and a song.
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(set: impl FnOnce(&mut settings::SettingsStore)) -> Self {
        let root = tempfile::tempdir().unwrap();
        let song = root.path().join("song.wav");
        silence(&song, 60);
        let films = (1..=3).map(|number| {
            let folder = root.path().join(format!("episode-{number}"));
            fs::create_dir(&folder).unwrap();
            let sound = song.to_str().unwrap();
            let track = format!("%{}%{sound},0,60\n", sound.len());
            let film = folder.join(format!("episode-{number}.mkv"));
            fs::write(&film, format!("# mpv EDL v0\n{track}!new_stream\n{track}")).unwrap();
            for lang in ["de", "en"] {
                let subtitles = folder.join(format!("episode-{number}.{lang}.srt"));
                fs::write(subtitles, "1\n00:00:00,000 --> 00:00:50,000\nA line\n\n").unwrap();
            }
            PlaylistItem::Local(film)
        });
        let films = films.collect();
        let mut settings = settings::SettingsStore::open_at(root.path().join("settings.json"));
        set(&mut settings);
        let own_options = crate::mpv_bridge::configured_raw_mpv_options(&settings);
        let state = Rc::new(RefCell::new(PlayerState {
            settings,
            history: history::HistoryStore::open_test(root.path().join("history.json")),
            ..PlayerState::default()
        }));
        let mut silent = vec![("ao".to_owned(), "null".to_owned())];
        silent.extend(own_options);
        let mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
        let mut mpv = crate::mpv_bridge::finish_configured_mpv(&state, mpv);
        mpv.start_event_pump();
        state.borrow_mut().mpv = Some(mpv);
        Self {
            state,
            films,
            song: PlaylistItem::Local(song),
            root,
        }
    }

    fn mpv<T>(&self, ask: impl FnOnce(&Mpv) -> T) -> T {
        ask(self.state.borrow().mpv.as_ref().unwrap())
    }

    fn until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + LIMIT;
        while !done() {
            assert!(
                Instant::now() < deadline,
                "never happened: {what}: {:?}",
                self.shown()
            );
            // As the window does with every poll.
            crate::file_choices::follow_delays(&mut self.state.borrow_mut());
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// `item` has loaded, and the engine has carried out what it was told for it: it takes its
    /// commands in turn, and has reported one that was sent after them.
    fn has_loaded(&self, item: &PlaylistItem) {
        assert_eq!(
            current_history_source(&self.state.borrow()).as_ref(),
            Some(item)
        );
        let playing =
            || self.state.borrow().media_load_state == network_media::MediaLoadState::Playing;
        self.until("it loads", || {
            let events = {
                let state = &mut *self.state.borrow_mut();
                let mpv = state.mpv.as_ref().unwrap();
                state
                    .resolved_playback
                    .take_entry_events(mpv, &mut state.url_resolver)
            };
            for event in events {
                if matches!(event.event, MpvEvent::FileLoaded { .. })
                    && !is_stale_engine_entry(&self.state, event.playlist_entry_id)
                {
                    self.state.borrow_mut().media_load_state =
                        network_media::MediaLoadState::Playing;
                    // As the window does.
                    history_media_loaded(&self.state);
                    try_pending_playback_preferences(&self.state);
                    try_pending_launch_tracks(&self.state);
                }
            }
            playing()
        });
        crate::music_lane::sync_loaded(&self.state, true);
        self.engine_has_answered();
    }

    fn engine_has_answered(&self) {
        let scale = if self.mpv(Mpv::observed_subtitle_scale) == 1.5 {
            1.25
        } else {
            1.5
        };
        self.mpv(|mpv| mpv.set_subtitle_scale(scale)).unwrap();
        self.until("the engine answers", || {
            self.mpv(Mpv::observed_subtitle_scale) == scale
        });
    }

    fn shown(&self) -> Shown {
        self.mpv(|mpv| {
            let tracks = mpv.observed_tracks();
            let second = mpv.observed_secondary_subtitle_id();
            let selected = |kind| {
                let mut of_kind = tracks.iter().filter(|track| track.kind == kind);
                let first = of_kind.find(|track| {
                    track.selected && (Some(track.id) != second || kind == TrackKind::Audio)
                });
                first.map(|track| track.id)
            };
            Shown {
                audio: selected(TrackKind::Audio),
                first: selected(TrackKind::Subtitle),
                second,
                subtitle_delay: mpv.observed_subtitle_delay(),
                audio_delay: mpv.observed_audio_delay(),
                ab_loop: mpv.observed_ab_loop_state(),
            }
        })
    }

    fn has(&self, expected: Shown, what: &str) {
        self.until(&format!("{what}: {expected:?}"), || {
            self.shown() == expected
        });
    }

    fn private(&self, on: bool) {
        set_private_session(&mut self.state.borrow_mut(), on);
    }

    fn queue(&self, films: &[usize]) {
        let films: Vec<_> = films.iter().map(|&film| self.films[film].clone()).collect();
        assert!(play_list(&self.state, films.clone()));
        self.has_loaded(&films[0]);
    }

    fn next(&self, film: usize) {
        assert!(advance_playlist_on_eof(&self.state));
        self.has_loaded(&self.films[film]);
    }

    /// What libmpv chooses for an episode that nobody has touched.
    fn own(&self) -> Shown {
        let film = self.root.path().join("untouched.mkv");
        let PlaylistItem::Local(first) = &self.films[0] else {
            unreachable!()
        };
        fs::copy(first, &film).unwrap();
        for lang in ["de", "en"] {
            fs::copy(
                first.with_extension(format!("{lang}.srt")),
                film.with_extension(format!("{lang}.srt")),
            )
            .unwrap();
        }
        let film = PlaylistItem::Local(film);
        assert!(play_list(&self.state, vec![film.clone()]));
        self.has_loaded(&film);
        assert_eq!(self.mpv(|mpv| mpv.observed_tracks().len()), 4);
        let own = self.shown();
        assert_eq!((own.audio, own.second), (Some(1), None));
        assert_eq!((own.subtitle_delay, own.audio_delay), (0.0, 0.0));
        own
    }

    /// The viewer changes everything there is.
    fn change_all(&self, own: Shown) -> Shown {
        let first = if own.first == Some(1) { 2 } else { 1 };
        let second = 3 - first;
        assert!(pick_track(&self.state, TrackSlot::Audio, Some(2)));
        assert!(pick_track(&self.state, TrackSlot::Subtitle, Some(first)));
        self.engine_has_answered(); // one track is not both
        let slot = TrackSlot::SecondarySubtitle;
        assert!(pick_track(&self.state, slot, Some(second)));
        adjust_subtitle_delay(&self.state, 0.25);
        adjust_subtitle_delay(&self.state, 0.25); // before the engine has reported the first
        self.mpv(|mpv| mpv.set_audio_delay(0.25)).unwrap();
        save_current_preferences_with_audio_delay(&self.state, 0.25);
        self.mpv(|mpv| mpv.restore_ab_loop(LOOP)).unwrap();
        looped(&mut self.state.borrow_mut(), LOOP);
        let all = Shown {
            audio: Some(2),
            first: Some(first),
            second: Some(second),
            subtitle_delay: 0.5,
            audio_delay: 0.25,
            ab_loop: LOOP,
        };
        self.has(all, "all is changed");
        all
    }

    /// The tracks and the delays that History has for `film`, after the save of every ten seconds.
    fn in_history(&self, film: usize) -> (Option<i64>, Option<i64>, Option<f64>, Option<f64>) {
        save_current_progress(&self.state);
        let state = self.state.borrow();
        let source = &self.films[film];
        let choices = state.history.playback_preferences_for_source(source);
        let it = choices.unwrap_or_default();
        (
            it.audio_track_id,
            it.subtitle_track_id,
            it.subtitle_delay,
            it.audio_delay,
        )
    }
}

/// The language of the subtitles that are on.
fn language_on(player: &Player) -> Option<String> {
    let on = player.shown().first?;
    let tracks = player.mpv(Mpv::observed_tracks);
    let mut subtitles = tracks.iter().filter(|it| it.kind == TrackKind::Subtitle);
    subtitles.find(|track| track.id == on)?.lang.clone()
}

#[test]
fn the_subtitle_language_of_settings_is_that_of_the_next_file() {
    use crate::settings_pages::set_subtitle_language;
    for (saved, other) in [("de,ger,deu", "en,eng"), ("en,eng", "de,ger,deu")] {
        let is = |languages: &str| Some(languages[..2].to_owned());
        // It was saved before the start.
        let player = Player::with(|it| it.set_subtitle_default_language(Some(saved)));
        player.queue(&[0, 1]);
        assert_eq!(language_on(&player), is(saved));
        // The film that is open keeps what it has, and the next one follows.
        assert!(set_subtitle_language(&player.state, Some(other)));
        player.engine_has_answered();
        assert_eq!(language_on(&player), is(saved));
        player.next(1);
        assert_eq!(language_on(&player), is(other));
        let reopened = settings::SettingsStore::open_at(player.root.path().join("settings.json"));
        assert_eq!(reopened.subtitle_default_language().as_deref(), Some(other));

        // Auto is what it was without a language.
        let own = Player::new().own();
        assert!(set_subtitle_language(&player.state, None));
        player.queue(&[2]);
        assert_eq!(player.shown(), own);

        // The viewer's choice for a film is stronger, also when the film opens again.
        assert!(set_subtitle_language(&player.state, Some(saved)));
        player.queue(&[2]);
        assert!(pick_track(&player.state, TrackSlot::Subtitle, None));
        player.queue(&[1]);
        player.queue(&[2]);
        let off = Shown { first: None, ..own };
        player.has(off, "the film that was turned off");
    }
}

#[test]
fn the_language_in_mpv_conf_is_stronger_than_that_of_settings() {
    use crate::settings_pages::set_subtitle_language;
    let player = Player::with(|settings| {
        settings.set_raw_mpv_config("slang=de\n");
        settings.set_subtitle_default_language(Some("en,eng"));
    });
    player.queue(&[0]);
    assert_eq!(language_on(&player).as_deref(), Some("de"));
    assert!(set_subtitle_language(&player.state, Some("en,eng")));
    player.queue(&[1]);
    assert_eq!(language_on(&player).as_deref(), Some("de"));
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_row_for_the_subtitle_language_shows_and_saves_the_choice() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let row = |saved: Option<&str>| {
            let mut settings = settings::SettingsStore::open_at(path.clone());
            settings.set_subtitle_default_language(saved);
            let state = Rc::new(RefCell::new(PlayerState {
                settings,
                ..PlayerState::default()
            }));
            let toast = Rc::new(StatusToast::new());
            let page = crate::settings_pages::settings_subtitle_language_section(state, toast);
            find_descendant::<gtk::DropDown>(page.upcast_ref()).unwrap()
        };
        let shown = |row: &gtk::DropDown| {
            let item = row.selected_item().and_downcast::<gtk::StringObject>();
            item.unwrap().string().to_string()
        };
        let on_disk = || settings::SettingsStore::open_at(path.clone()).subtitle_default_language();
        let list = row(None);
        assert_eq!(shown(&list), "Last chosen language");
        list.set_selected(3);
        assert_eq!(shown(&list), "Hebrew");
        assert_eq!(on_disk().as_deref(), Some("he,heb"));
        let list = row(Some("he,heb"));
        assert_eq!(shown(&list), "Hebrew");
        list.set_selected(0);
        assert_eq!(on_disk(), None);
        // A language of the settings file that has no row stays what it is.
        assert_eq!(shown(&row(Some("ar,ara"))), "ar,ara");
    });
}

#[test]
fn tracks_picked_by_hand_go_on_and_delays_and_the_loop_end_with_their_file() {
    let player = Player::new();
    let own = player.own();
    player.queue(&[0, 1]);
    let all = player.change_all(own);
    let kept = (all.audio, all.first, Some(0.5), Some(0.25));
    assert_eq!(player.in_history(0), kept);
    player.next(1);
    let tracks_only = Shown {
        subtitle_delay: 0.0,
        audio_delay: 0.0,
        ab_loop: AbLoopState::default(),
        ..all
    };
    player.has(tracks_only, "the next episode");
    assert_eq!(player.in_history(1), (all.audio, all.first, None, None));

    // A film that is opened by itself has only the language that was chosen last, and not as its own
    // choice. Episode 1 has all of its own.
    player.queue(&[2]);
    let first = all.first;
    player.has(Shown { first, ..own }, "a film by itself");
    assert_eq!(player.in_history(2), (None, None, None, None));
    player.queue(&[0]);
    let without_loop = Shown {
        ab_loop: AbLoopState::default(),
        ..all
    };
    player.has(without_loop, "episode 1 again");
}

#[test]
fn what_history_has_for_one_file_comes_neither_to_the_next_one_nor_into_its_entry() {
    let player = Player::new();
    let own = player.own();
    let known = history::PlaybackPreferences {
        audio_enabled: Some(true),
        audio_track_id: Some(2),
        subtitle_delay: Some(0.5),
        ..history::PlaybackPreferences::default()
    };
    let mut state = player.state.borrow_mut();
    let history = &mut state.history;
    history.record_source_preferences(&player.films[1], known, false);
    drop(state);
    player.queue(&[0, 1, 2]);
    assert_eq!(player.shown(), own);
    player.next(1);
    let its_own = Shown {
        audio: Some(2),
        subtitle_delay: 0.5,
        ..own
    };
    player.has(its_own, "the one that History knows");
    player.next(2);
    assert_eq!(player.shown(), own);
    assert_eq!(player.in_history(2), (None, None, None, None));
}

#[test]
fn what_a_private_session_chose_is_neither_used_nor_written_down_after_it() {
    let player = Player::new();
    let own = player.own();
    player.private(true);
    player.queue(&[0, 1]);
    let all = player.change_all(own);
    player.private(false);
    // Its queue goes on, and is still of the session.
    player.next(1);
    player.until("its tracks go on", || {
        let shown = player.shown();
        (shown.audio, shown.first, shown.second) == (all.audio, all.first, all.second)
    });
    assert_eq!(player.in_history(1), (None, None, None, None));
    // The same files, opened anew.
    for film in [2, 0] {
        player.queue(&[film]);
        assert_eq!(player.shown(), own, "{film}");
        assert_eq!(player.in_history(film), (None, None, None, None));
    }
}

#[test]
fn a_film_that_comes_back_from_under_a_song_has_its_choices_and_the_song_none() {
    for private in [false, true] {
        let player = Player::new();
        let own = player.own();
        player.private(private);
        player.queue(&[0, 1]);
        let all = player.change_all(own);
        let song = vec![player.song.clone()];
        assert!(start_lane(&player.state, MediaLane::Music, song, 0, 0.0));
        player.has_loaded(&player.song);
        let shown = player.shown();
        assert_eq!((shown.subtitle_delay, shown.audio_delay), (0.0, 0.0));
        assert_eq!(shown.ab_loop, AbLoopState::default());
        assert_eq!(swap_lanes(&player.state), LaneReturn::Swapped);
        player.has_loaded(&player.films[0]);
        player.has(all, "it is back");
        // The rest of its queue goes on as if there had been no song.
        player.next(1);
        player.until("its tracks go on", || player.shown().audio == Some(2));
        assert_eq!(player.shown().subtitle_delay, 0.0);
    }
}

/// History says nothing in a private session, so the player has to know them itself.
#[test]
fn a_file_that_is_loaded_once_more_keeps_its_choices() {
    let player = Player::new();
    let own = player.own();
    player.private(true);
    player.queue(&[0]);
    let all = player.change_all(own);
    let film = player.films[0].clone();
    let PlaylistItem::Local(path) = film.clone() else {
        unreachable!()
    };

    // The stream broke off, and the player loads it again in place.
    let entry = player.mpv(|mpv| mpv.load_file_async(&path)).unwrap();
    {
        let mut state = player.state.borrow_mut();
        state.current_engine_entry = entry;
        state.media_load_state = network_media::MediaLoadState::Loading;
    }
    player.has_loaded(&film);
    player.has(all, "after a reload");

    // Repeat One.
    assert!(restart_current_file(&player.state));
    player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;
    player.has_loaded(&film);
    player.has(all, "after a repeat");

    // Retry on the failure card, in the session and after it.
    for ends in [false, true] {
        player.private(!ends);
        set_local_load_failure(&player.state, path.clone(), "it is away".to_owned());
        retry_failed_media(&player.state);
        player.has_loaded(&film);
        player.has(all, "after Retry");
    }
    assert_eq!(player.in_history(0), (None, None, None, None));
    // The viewer opens it anew, also right from the failure card.
    for failed in [true, false] {
        if failed {
            set_local_load_failure(&player.state, path.clone(), "it is away".to_owned());
        }
        player.queue(&[0]);
        assert_eq!(player.shown(), own, "failed: {failed}");
    }
}

#[test]
fn a_file_of_subtitles_that_is_added_ends_the_wish_for_none() {
    let player = Player::new();
    let own = player.own();
    player.queue(&[0, 1]);
    assert!(pick_track(&player.state, TrackSlot::Subtitle, None));
    player.has(Shown { first: None, ..own }, "no subtitles");
    player.add("added.srt");
    let first = Some(3);
    player.has(Shown { first, ..own }, "the added ones");
    player.next(1);
    assert_eq!(player.shown(), own);
}

#[test]
fn adding_a_subtitle_file_reports_completion_through_the_engine_events() {
    let player = Player::new();
    player.queue(&[0]);
    let added = player.root.path().join("added.srt");
    fs::write(&added, "1\n00:00:00,000 --> 00:00:50,000\nA line\n\n").unwrap();
    assert!(load_subtitle_path(&player.state, added.clone()));
    let mut result = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while result.is_none() && Instant::now() < deadline {
        for event in player.mpv(Mpv::take_lifecycle_events) {
            if let MpvEvent::CommandReply { request_id, error } = event
                && let Some(added) =
                    complete_subtitle_import(&mut player.state.borrow_mut(), request_id, error)
            {
                result = Some(added);
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(result, Some(true));
    assert!(player.mpv(Mpv::observed_tracks).iter().any(|track| {
        track.external_filename.as_deref().map(Path::new) == Some(added.as_path())
    }));
}

#[test]
fn an_imported_youtube_caption_keeps_its_name_and_leaves_the_offers() {
    let player = Player::new();
    player.queue(&[0]);
    let page = "https://www.youtube.com/watch?v=gtk00000002";
    okp_core::youtube_captions::remember_for_tests(
        page,
        &[("ru", true, "https://www.youtube.com/api/timedtext?lang=ru")],
    );
    player
        .state
        .borrow_mut()
        .choices
        .youtube_captions_mut()
        .follow(Some(page));
    let offers = |tracks: &[Track]| crate::youtube_captions::offers(tracks, &player.state.borrow());
    assert_eq!(offers(&[]).len(), 1);
    let file = player.add(".okp-youtube-subtitle-fixture.auto.ru.srt");
    player.engine_has_answered();
    let tracks = player.mpv(Mpv::observed_tracks);
    let track = tracks
        .iter()
        .find(|track| track.external_filename.as_deref().map(Path::new) == Some(file.as_path()))
        .unwrap();
    assert_eq!(track.title.as_deref(), Some("YouTube, automatic"));
    assert_eq!(track.lang.as_deref(), Some("ru"));
    assert!(offers(&tracks).is_empty());
}

impl Player {
    fn subtitle_pipe(&self) -> PathBuf {
        let file = self.root.path().join("slow.srt");
        assert!(
            Command::new("mkfifo")
                .arg(&file)
                .status()
                .unwrap()
                .success()
        );
        file
    }

    fn delayed_subtitle(&self) -> fs::File {
        let file = self.subtitle_pipe();
        assert!(load_subtitle_path(&self.state, file.clone()));
        Self::subtitle_writer(file)
    }

    fn subtitle_writer(file: PathBuf) -> fs::File {
        use std::os::unix::fs::OpenOptionsExt;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(writer) = fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&file)
            {
                fs::remove_file(&file).unwrap();
                return writer;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn finish_subtitles(&self, mut writer: fs::File, count: usize) {
        use std::io::Write;
        writer
            .write_all(b"1\n00:00:00,000 --> 00:00:50,000\nSlow\n\n")
            .unwrap();
        drop(writer);
        self.wait_for_imports(count);
    }

    fn wait_for_imports(&self, count: usize) {
        let mut done = 0;
        let deadline = Instant::now() + Duration::from_secs(10);
        while done < count {
            poll_playlist(&self.state);
            try_pending_subtitles(&self.state);
            for event in self.mpv(Mpv::take_lifecycle_events) {
                if let MpvEvent::CommandReply { request_id, error } = event
                    && let Some(ok) =
                        complete_subtitle_import(&mut self.state.borrow_mut(), request_id, error)
                {
                    assert!(ok);
                    done += 1;
                }
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        self.engine_has_answered();
    }
}

#[test]
fn delayed_subtitle_cannot_replace_a_track_or_off() {
    for choice in [None, Some(1)] {
        let player = Player::new();
        player.queue(&[0]);
        let writer = player.delayed_subtitle();
        assert!(pick_track(&player.state, TrackSlot::Subtitle, choice));
        player.finish_subtitles(writer, 1);
        assert_eq!(player.shown().first, choice);
        assert_eq!(player.in_history(0).1, choice);
    }
}

/// #1880. The viewer moves a file that is still being read. When something else was chosen meanwhile, or the
/// file cannot be read, the delay is of what is on.
#[test]
fn a_delay_while_a_file_is_read_is_of_that_file_unless_it_does_not_come_on() {
    for case in ["comes", "picks", "fails", "fails at zero"] {
        let player = Player::new();
        player.queue(&[0]);
        assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(1)));
        adjust_subtitle_delay(&player.state, 1.0);
        let looks = || {
            player.engine_has_answered();
            for _ in 0..3 {
                refresh_history(&player.state);
            }
        };
        looks();
        let delay_of = |id| {
            assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(id)));
            looks();
            crate::file_choices::subtitle_delay(&player.state.borrow())
        };
        let writer = player.delayed_subtitle();
        if case == "picks" {
            assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(2)));
            looks();
        }
        let is_on = crate::file_choices::subtitle_delay(&player.state.borrow());
        let wanted = if case == "fails at zero" { 0.0 } else { 0.25 };
        adjust_subtitle_delay(&player.state, wanted - is_on);
        if case.starts_with("fails") {
            let request = crate::playlist_ops::last_subtitle_request(&player.state.borrow());
            assert_eq!(
                complete_subtitle_import(&mut player.state.borrow_mut(), request, -13),
                Some(false)
            );
            looks();
            assert_eq!((delay_of(2), delay_of(1)), (0.0, wanted), "{case}");
            drop(writer);
            continue;
        }
        player.finish_subtitles(writer, 1);
        looks();
        let added = player.number_of("slow.srt").unwrap();
        let expected = if case == "comes" {
            (0.25, 1.0, 0.0)
        } else {
            (0.0, 1.0, 0.25)
        };
        let has = (delay_of(added), delay_of(1), delay_of(2));
        assert_eq!(has, expected, "{case}: the file, the first and the second");
    }
}

#[test]
fn only_the_last_subtitle_choice_returns_with_a_local_film() {
    for off in [false, true] {
        let player = Player::new();
        player.queue(&[0, 1]);
        let file = player.root.path().join("mine.srt");
        fs::write(&file, "1\n00:00:00,000 --> 00:00:50,000\nMine\n\n").unwrap();
        assert!(load_subtitle_path(&player.state, file));
        if off {
            assert!(pick_track(&player.state, TrackSlot::Subtitle, None));
        }
        // No command reply has reached the window, even for the initial read.
        let song = vec![player.song.clone()];
        assert!(start_lane(&player.state, MediaLane::Music, song, 0, 0.0));
        player.has_loaded(&player.song);
        assert_eq!(player.number_of("mine.srt"), None);
        assert_eq!(swap_lanes(&player.state), LaneReturn::Swapped);
        player.has_loaded(&player.films[0]);
        if off {
            // The engine tells of its tracks after the size that `has_loaded` waits for.
            player.until("Off is back", || player.shown().first.is_none());
            thread::sleep(Duration::from_millis(500));
            assert_eq!(player.shown().first, None, "and it stays");
        } else {
            player.wait_for_imports(1);
            let chosen = player
                .number_of("mine.srt")
                .expect("the added file is back");
            assert_eq!(player.shown().first, Some(chosen));
        }
        player.next(1);
        assert_eq!(player.number_of("mine.srt"), None);
    }
}

#[test]
fn a_second_file_chosen_during_a_slow_read_returns_with_the_film() {
    let player = Player::new();
    player.queue(&[0]);
    let writer = player.delayed_subtitle();
    let second = player.root.path().join("second.srt");
    fs::write(&second, "1\n00:00:00,000 --> 00:00:50,000\nSecond\n\n").unwrap();
    assert!(load_subtitle_path(&player.state, second));
    let song = vec![player.song.clone()];
    assert!(start_lane(&player.state, MediaLane::Music, song, 0, 0.0));
    drop(writer);
    player.has_loaded(&player.song);
    assert_eq!(player.number_of("second.srt"), None);
    assert_eq!(swap_lanes(&player.state), LaneReturn::Swapped);
    player.has_loaded(&player.films[0]);
    player.wait_for_imports(1);
    let selected = player.number_of("second.srt").unwrap();
    assert_eq!(player.shown().first, Some(selected));
}

#[test]
fn a_slow_subtitle_on_return_leaves_the_window_free_to_turn_it_off() {
    let player = Player::new();
    player.queue(&[0]);
    let file = player.add("slow.srt");
    let song = vec![player.song.clone()];
    assert!(start_lane(&player.state, MediaLane::Music, song, 0, 0.0));
    player.has_loaded(&player.song);
    fs::remove_file(file).unwrap();
    let pipe = player.subtitle_pipe();
    assert_eq!(swap_lanes(&player.state), LaneReturn::Swapped);
    player.has_loaded(&player.films[0]);

    // The film has loaded and the window accepts Off while the engine still waits for bytes.
    let writer = Player::subtitle_writer(pipe);
    assert!(pick_track(&player.state, TrackSlot::Subtitle, None));
    player.finish_subtitles(writer, 1);
    assert!(player.number_of("slow.srt").is_some());
    assert_eq!(player.shown().first, None);
}

#[test]
fn a_subtitle_waiting_for_media_keeps_a_later_off_choice() {
    let player = Player::new();
    player.queue(&[0]);
    let file = player.root.path().join("waiting.srt");
    fs::write(&file, "1\n00:00:00,000 --> 00:00:50,000\nWaiting\n\n").unwrap();
    player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Loading;
    assert!(load_subtitle_path(&player.state, file));
    assert!(pick_track(&player.state, TrackSlot::Subtitle, None));
    player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
    try_pending_subtitles(&player.state);
    player.wait_for_imports(1);
    assert_eq!(player.shown().first, None);
}

#[test]
fn a_missing_playlist_still_adds_subtitles_to_the_open_film() {
    let player = Player::new();
    player.queue(&[0]);
    let file = player.root.path().join("launch.srt");
    fs::write(&file, "1\n00:00:00,000 --> 00:00:50,000\nLaunch\n\n").unwrap();
    let launch = LaunchArgs {
        playlists: vec![player.root.path().join("gone.m3u")],
        subtitles: vec![file],
        ..LaunchArgs::default()
    };
    assert!(apply_launch_args(&player.state, &launch));
    player.wait_for_imports(1);
    assert_eq!(player.shown().first, Some(3));
    assert_eq!(player.number_of("launch.srt"), Some(3));
}

#[test]
fn an_unanswered_subtitle_does_not_block_a_later_file() {
    let player = Player::new();
    player.queue(&[0]);
    let writer = player.delayed_subtitle();
    let fast = player.root.path().join("fast.srt");
    fs::write(&fast, "1\n00:00:00,000 --> 00:00:50,000\nFast\n\n").unwrap();
    assert!(load_subtitle_path(&player.state, fast));
    // The first file is still held when the second one comes on.
    player.wait_for_imports(1);
    assert_eq!(player.number_of("fast.srt"), Some(3));
    assert_eq!(player.shown().first, Some(3));
    player.finish_subtitles(writer, 1);
    assert_eq!(player.number_of("slow.srt"), Some(4));
    assert_eq!(player.shown().first, Some(3));
}

#[test]
fn delayed_subtitle_files_follow_request_order() {
    let player = Player::new();
    player.queue(&[0]);
    let writer = player.delayed_subtitle();
    let fast = player.root.path().join("fast.srt");
    fs::write(&fast, "1\n00:00:00,000 --> 00:00:50,000\nFast\n\n").unwrap();
    assert!(load_subtitle_path(&player.state, fast));
    player.engine_has_answered();
    thread::sleep(Duration::from_millis(100));
    player.finish_subtitles(writer, 2);
    // libmpv numbers tracks in completion order. The viewer chose fast.srt last.
    let slow = player.number_of("slow.srt").unwrap();
    let fast = player.number_of("fast.srt").unwrap();
    assert_ne!(slow, fast);
    assert_eq!(player.shown().first, Some(fast));
}

const PAGE: &str = "https://www.youtube.com/watch?v=fixture1804";
const OTHER: &str = "https://www.youtube.com/watch?v=fixture1805";

/// Answers every request with a part of `file`, as a host of streams does.
/// `av1` is what it has under that address, and `file` all the rest.
fn stream_host(file: Vec<u8>, av1: Vec<u8>) -> u16 {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let files = Arc::new([file, av1]);
    thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let files = Arc::clone(&files);
            thread::spawn(move || {
                let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
                let (mut from, mut file) = (0, &files[0]);
                while let Some(Ok(line)) = lines.next()
                    && !line.is_empty()
                {
                    let line = line.to_ascii_lowercase();
                    if let Some(range) = line.strip_prefix("range: bytes=") {
                        from = range.split('-').next().unwrap().parse().unwrap();
                    }
                    if line.starts_with("get /av1") {
                        file = &files[1];
                    }
                }
                let (size, rest) = (file.len(), &file[from.min(file.len())..]);
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\n\
                     Content-Range: bytes {from}-{}/{size}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    size - 1,
                    rest.len()
                );
                // The engine leaves when it has enough.
                let _ = socket.write_all(head.as_bytes());
                let _ = socket.write_all(rest);
            });
        }
    });
    port
}

impl Player {
    /// Pages that all have one picture in H.264 and one in AV1, which is longer. yt-dlp knows them only in H.264,
    /// or not at all.
    fn with_pages(yt_dlp_answers: bool) -> Self {
        use okp_core::url_resolver::{Av1Video, UrlResolverMode, parse_yt_dlp_json};
        let player = Self::new();
        let PlaylistItem::Local(song) = &player.song else {
            unreachable!()
        };
        let av1 = player.root.path().join("av1.wav");
        silence(&av1, 70);
        let port = stream_host(fs::read(song).unwrap(), fs::read(av1).unwrap());
        let root = player.root.path().join("data");
        super::av1_choice::install_tools(&root);
        let reply = format!(
            r#"{{"title":"T","duration":60,"requested_formats":[
            {{"url":"http://127.0.0.1:{port}/h264","vcodec":"avc1","acodec":"none","height":1080}},
            {{"url":"http://127.0.0.1:{port}/sound","vcodec":"none","acodec":"opus"}}]}}"#
        );
        if yt_dlp_answers {
            use okp_core::managed_tools::{ManagedTool, ToolSpec};
            let tool = ManagedTool::new(&root, ToolSpec::yt_dlp().unwrap()).executable_path();
            let answer = format!(
                "#!/bin/sh\ncat <<'END'\n{}\nEND\n",
                reply.replace('\n', " ")
            );
            okp_test_fixtures::write_executable(&tool, answer);
        }
        let resolves = Arc::new(move |page: &str, _: &_, _: &_| {
            let mut stream = parse_yt_dlp_json(&reply, page).ok()?;
            stream.av1 = Some(Av1Video {
                media_url: format!("http://127.0.0.1:{port}/av1"),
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
        player
    }

    fn page_loads(&self, page: &str) {
        self.until("the page is resolved", || {
            poll_url_resolution(&self.state);
            self.state.borrow().resolved_engine_url.is_some()
        });
        self.has_loaded(&PlaylistItem::Url(page.to_owned()));
    }

    fn open_page(&self, page: &str) {
        assert_eq!(route_open_url_text(&self.state, page.to_owned()), None);
        self.page_loads(page);
    }

    /// The viewer changes between H.264 and AV1.
    fn change_codec(&self, to: &str) {
        let on = crate::av1_choice::change(&mut self.state.borrow_mut());
        assert_eq!(on, Some(to == "av1"));
        self.page_loads(PAGE);
        let url = self.state.borrow().resolved_engine_url.clone().unwrap();
        assert!(url.contains(&format!("/{to}")), "{to}: {url}");
    }

    fn add(&self, name: &str) -> PathBuf {
        let file = self.root.path().join(name);
        fs::write(&file, "1\n00:00:00,000 --> 00:00:50,000\nA line\n\n").unwrap();
        assert!(load_subtitle_path(&self.state, file.clone()));
        self.until("the subtitle import completes", || {
            self.mpv(Mpv::take_lifecycle_events)
                .into_iter()
                .any(|event| match event {
                    MpvEvent::CommandReply { request_id, error } => {
                        complete_subtitle_import(&mut self.state.borrow_mut(), request_id, error)
                            == Some(true)
                    }
                    _ => false,
                })
        });
        file
    }

    fn number_of(&self, name: &str) -> Option<i64> {
        let of = |track: &&okp_mpv::Track| {
            let file = track.external_filename.as_deref();
            file.is_some_and(|file| Path::new(file).ends_with(name))
        };
        self.mpv(|mpv| mpv.observed_tracks().iter().find(of).map(|track| track.id))
    }

    /// The files of the menu in their order, and the ones that are on.
    fn has_files(&self, files: &[&str], first: Option<&str>, second: Option<&str>, what: &str) {
        self.until(&format!("{what}: {files:?} {first:?} {second:?}"), || {
            let tracks = self.mpv(Mpv::observed_tracks);
            let subtitles = tracks.iter().filter(|it| it.kind == TrackKind::Subtitle);
            let names: Vec<_> = subtitles
                .map(|it| Path::new(it.external_filename.as_deref().unwrap()))
                .map(|it| it.file_name().unwrap().to_str().unwrap().to_owned())
                .collect();
            let shown = self.shown();
            let on = |name: Option<&str>| name.map(|name| self.number_of(name));
            names == files
                && Some(shown.first) == on(first).or(Some(None))
                && Some(shown.second) == on(second).or(Some(None))
        });
    }
}

#[test]
fn a_page_that_loads_once_more_has_the_subtitles_that_the_viewer_added() {
    let player = Player::with_pages(false);
    let pick = |slot, name: Option<&str>| {
        let id = name.map(|name| player.number_of(name).unwrap());
        assert!(pick_track(&player.state, slot, id));
        player.engine_has_answered(); // one track is not both
    };
    let (one, two) = (TrackSlot::Subtitle, TrackSlot::SecondarySubtitle);
    player.open_page(PAGE);
    player.add("a.srt");
    player.has_files(&["a.srt"], Some("a.srt"), None, "added");
    player.change_codec("av1");
    player.has_files(&["a.srt"], Some("a.srt"), None, "in AV1");

    let gone = player.add("b.srt");
    player.add("c.srt");
    let all = ["a.srt", "b.srt", "c.srt"];
    player.has_files(&all, Some("c.srt"), None, "three");
    pick(one, Some("b.srt"));
    pick(two, Some("a.srt"));
    adjust_subtitle_delay(&player.state, 0.25);
    player.has_files(&all, Some("b.srt"), Some("a.srt"), "picked");
    for codec in ["h264", "av1", "h264"] {
        player.change_codec(codec);
        player.has_files(&all, Some("b.srt"), Some("a.srt"), codec);
        player.until("the delay", || player.shown().subtitle_delay == 0.25);
    }

    // A file that is gone leaves nothing in its place, and the others stay.
    fs::remove_file(gone).unwrap();
    player.change_codec("av1");
    player.has_files(&["a.srt", "c.srt"], None, Some("a.srt"), "one is gone");
    pick(two, None);
    pick(one, Some("c.srt"));
    pick(one, None);
    player.change_codec("h264");
    player.has_files(&["a.srt", "c.srt"], None, None, "off");
}

#[test]
fn the_subtitles_that_the_viewer_added_stay_with_their_page() {
    let player = Player::with_pages(false);
    player.open_page(PAGE);
    player.add("a.srt");
    player.has_files(&["a.srt"], Some("a.srt"), None, "added");
    // Another video opens while this one loads once more.
    assert!(crate::av1_choice::change(&mut player.state.borrow_mut()).is_some());
    player.open_page(OTHER);
    player.has_files(&[], None, None, "another video");

    player.private(true);
    player.open_page(PAGE);
    player.has_files(&[], None, None, "a private session");
    player.add("b.srt");
    player.has_files(&["b.srt"], Some("b.srt"), None, "added in private");
    player.private(false);
    player.open_page(OTHER);
    player.has_files(&[], None, None, "after the private session");
}

#[test]
fn a_refused_stream_leaves_the_subtitles_that_the_viewer_added() {
    let player = Player::with_pages(true);
    player.open_page(PAGE);
    player.add("a.srt");
    player.add("b.srt");
    let files = ["a.srt", "b.srt"];
    player.has_files(&files, Some("b.srt"), None, "added");
    // yt-dlp takes over from the first stream; the next refusal looks the page up again.
    for what in ["the first refusal", "the second refusal"] {
        let url = player.state.borrow().resolved_engine_url.clone();
        let refused = [super::stream_refusal::REFUSED.to_owned()];
        assert!(
            retry_refused_stream(&player.state, url.as_deref(), &refused),
            "{what}"
        );
        player.page_loads(PAGE);
        player.has_files(&files, Some("b.srt"), None, what);
    }
}

/// #1880. Each step is asked for before the engine has told of the one before.
#[test]
fn each_subtitle_of_a_file_has_its_own_delay() {
    let player = Player::new();
    player.own();
    player.queue(&[0]);
    let choose = |id| assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(id)));
    let has = |id, delay| {
        player.until("it has its own delay", || {
            let shown = player.shown();
            (shown.first, shown.subtitle_delay) == (Some(id), delay)
        });
    };
    choose(1);
    adjust_subtitle_delay(&player.state, -0.5);
    has(1, -0.5);
    choose(2);
    adjust_subtitle_delay(&player.state, 0.25);
    has(2, 0.25);
    choose(1);
    has(1, -0.5);
    choose(2);
    has(2, 0.25);
    player.queue(&[2]);
    player.queue(&[0]);
    has(2, 0.25);
    choose(1);
    has(1, -0.5);
    // Without a first one the second decides, also before the engine has told of it.
    let second = |id| {
        assert!(pick_track(
            &player.state,
            TrackSlot::SecondarySubtitle,
            Some(id)
        ))
    };
    assert!(pick_track(&player.state, TrackSlot::Subtitle, None));
    second(1);
    adjust_subtitle_delay(&player.state, -0.5);
    second(2);
    adjust_subtitle_delay(&player.state, 0.25);
    player.until("the second one has its own", || {
        let shown = player.shown();
        (shown.first, shown.second, shown.subtitle_delay) == (None, Some(2), 0.5)
    });
    assert!(pick_track(
        &player.state,
        TrackSlot::SecondarySubtitle,
        None
    ));
    choose(1);
    has(1, -1.0);
}

fn late_sub_add(song: bool, same_path: bool) {
    use std::io::Write;

    let player = Player::new();
    player.queue(&[0, 1]);
    let mut writer = player.delayed_subtitle();
    // Keep the pipe open. When playback stops, libmpv interrupts the read but
    // FFmpeg can still finish parsing the cues it already has for the old film.
    let cues = b"1\n00:00:00,000 --> 00:00:50,000\nOld film\n\n".repeat(100_000);
    let mut rest = cues.as_slice();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !rest.is_empty() {
        match writer.write(rest) {
            Ok(n) => rest = &rest[n..],
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => thread::yield_now(),
            Err(error) => panic!("could not feed the old film's subtitles: {error}"),
        }
        assert!(Instant::now() < deadline, "the pipe stopped draining");
    }
    if song {
        assert!(start_lane(
            &player.state,
            MediaLane::Music,
            vec![player.song.clone()],
            0,
            0.0
        ));
    } else {
        assert!(advance_playlist_on_eof(&player.state));
    }
    drop(writer);

    // The pipe was unlinked as soon as the reader opened it. The new file
    // can therefore be chosen under exactly the same name while it parses.
    let name = if same_path { "slow.srt" } else { "mine.srt" };
    let path = player.root.path().join(name);
    fs::write(&path, "1\n00:00:00,000 --> 00:00:50,000\nNew film\n\n").unwrap();
    let mut replies = std::collections::HashSet::new();
    let mut chosen = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while replies.len() < 2 || chosen.is_none() {
        for event in player.mpv(Mpv::take_lifecycle_events_with_entries) {
            match event.event {
                MpvEvent::FileLoaded { .. }
                    if !is_stale_engine_entry(&player.state, event.playlist_entry_id) =>
                {
                    player.state.borrow_mut().media_load_state =
                        network_media::MediaLoadState::Playing;
                    assert!(load_subtitle_path(&player.state, path.clone()));
                }
                MpvEvent::CommandReply { request_id, error } if request_id >= 1 << 63 => {
                    replies.insert(request_id);
                    let result =
                        complete_subtitle_import(&mut player.state.borrow_mut(), request_id, error);
                    if let Some(ok) = result {
                        assert!(ok);
                        chosen = Some(player.number_of(name).expect("the user's new track"));
                    }
                }
                _ => {}
            }
        }
        assert!(
            Instant::now() < deadline,
            "waiting for both sub-add replies"
        );
        thread::sleep(Duration::from_millis(5));
    }
    player.engine_has_answered();
    let tracks = player.mpv(Mpv::observed_tracks);
    let subs: Vec<_> = tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Subtitle)
        .collect();
    assert_eq!(subs.len(), if song { 1 } else { 3 }, "{subs:?}");
    assert_eq!(player.number_of(name), chosen);
    assert_eq!(player.shown().first, chosen);
    assert_eq!(
        subs.iter()
            .find(|track| Some(track.id) == chosen)
            .unwrap()
            .title
            .as_deref(),
        Some(name)
    );
    assert!(same_path || player.number_of("slow.srt").is_none());
}

#[test]
fn late_sub_add_leaves_the_song_alone() {
    late_sub_add(true, false);
}

#[test]
fn late_sub_add_leaves_the_next_film_alone() {
    late_sub_add(false, false);
}

#[test]
fn late_sub_add_keeps_the_same_file_chosen_for_the_next_film() {
    late_sub_add(false, true);
}

/// Read the text the decoder actually gave libmpv, independently of the
/// window's subtitle search (which decodes files itself).
fn subtitle_on_screen(socket: &Path) -> String {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;

    let stream = UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut ipc = BufReader::new(stream);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        ipc.get_mut()
            .write_all(b"{\"command\":[\"get_property\",\"sub-text\"]}\n")
            .unwrap();
        loop {
            assert!(Instant::now() < deadline, "no subtitle on screen");
            let mut line = Vec::new();
            assert_ne!(ipc.read_until(b'\n', &mut line).unwrap(), 0);
            let reply: serde_json::Value =
                serde_json::from_str(&String::from_utf8_lossy(&line)).unwrap();
            if let Some(text) = reply["data"].as_str().filter(|s| !s.is_empty()) {
                return text.to_owned();
            }
            if reply.get("error").is_some() {
                break;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn utf16_import_preserves_the_first_letter_and_the_file_label() {
    let text = "Вы здесь?\nВы видите?";
    let mut results = Vec::new();
    for big in [false, true] {
        for select in [false, true] {
            let player = Player::new();
            let socket = player.root.path().join("mpv.sock");
            player
                .mpv(|mpv| {
                    mpv.apply_options(&[("input-ipc-server".into(), socket.display().to_string())])
                })
                .unwrap();
            player.queue(&[0]);
            assert!(pick_track(&player.state, TrackSlot::Subtitle, None));
            let name = "my subtitles.srt";
            let file = player.root.path().join(name);
            let cue = format!("\u{feff}1\n00:00:00,000 --> 00:00:50,000\n{text}\n\n");
            let bytes: Vec<_> = cue
                .encode_utf16()
                .flat_map(|unit| {
                    if big {
                        unit.to_be_bytes()
                    } else {
                        unit.to_le_bytes()
                    }
                })
                .collect();
            fs::write(&file, bytes).unwrap();
            if select {
                assert!(load_subtitle_path(&player.state, file));
            } else {
                restore_subtitles(&mut player.state.borrow_mut(), vec![file], None);
            }
            player.wait_for_imports(1);
            let id = player.number_of(name).unwrap();
            assert_eq!(player.shown().first, select.then_some(id));
            if !select {
                assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(id)));
                player.engine_has_answered();
            }
            let tracks = player.mpv(Mpv::observed_tracks);
            let track = tracks
                .iter()
                .find(|t| t.kind == TrackKind::Subtitle && t.id == id)
                .unwrap();
            assert_eq!(
                crate::track_popovers::track_label(track),
                "my subtitles.srt · SRT · External"
            );
            let info = player.mpv(Mpv::observed_media_info).unwrap();
            assert!(
                info.tracks
                    .iter()
                    .any(|t| t.kind == TrackKind::Subtitle && t.id == id && t.title == name)
            );
            let shown = subtitle_on_screen(&socket);
            eprintln!(
                "UTF16 big={big} select={select} shown={shown:?} title={:?}",
                track.title
            );
            results.push(shown);
        }
    }
    assert_eq!(results, [text; 4]);
}

/// The page of Settings and the small window stay open while another subtitle is chosen.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_step_of_an_open_page_goes_on_from_the_subtitle_that_is_on() {
    fn all<T: glib::object::IsA<gtk::Widget>>(
        widget: &impl glib::object::IsA<gtk::Widget>,
    ) -> Vec<T> {
        let mut found = Vec::new();
        let mut child = widget.first_child();
        while let Some(widget) = child {
            found.extend(widget.downcast_ref::<T>().cloned());
            found.extend(all(&widget));
            child = widget.next_sibling();
        }
        found
    }
    on_gtk_thread(|| {
        let player = Player::new();
        player.own();
        player.queue(&[0]);
        let app = crate::tests::test_application();
        let window = gtk::ApplicationWindow::builder().application(&app).build();
        let toast = Rc::new(StatusToast::new());
        let page = settings_subtitles_page(&window, Rc::clone(&player.state), toast);
        let small = compact_subtitle_delay_row(&player.state);
        let plus = |row: &gtk::Box| {
            let buttons = all::<gtk::Button>(row).into_iter();
            let mut plus = buttons.filter(|it| {
                it.label().as_deref() == Some("+50 ms")
                    || it.tooltip_text().is_some_and(|it| it.contains("later"))
            });
            plus.next().unwrap()
        };
        let shows = |row: &gtk::Box, text: &str| {
            assert!(
                all::<gtk::Label>(row).iter().any(|it| it.text() == text),
                "{text}"
            );
        };
        let choose = |id| assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(id)));
        let delay = || crate::file_choices::subtitle_delay(&player.state.borrow());
        choose(1);
        adjust_subtitle_delay(&player.state, 1.0);
        for (row, id, wanted) in [(&page, 2, 0.05), (&small, 1, 1.05)] {
            choose(id);
            let before = subtitle_delay::format_label(wanted - 0.05);
            for row in [&page, &small] {
                shows(row, &before);
            }
            plus(row).emit_clicked();
            okp_test_fixtures::assert_close(delay(), wanted, 1e-6);
            // At once and before the engine has told of the one before.
            plus(row).emit_clicked();
            okp_test_fixtures::assert_close(delay(), wanted + 0.05, 1e-6);
            for row in [&page, &small] {
                shows(row, &subtitle_delay::format_label(wanted + 0.05));
            }
            player.until("the engine has it", || {
                (player.shown().subtitle_delay - wanted - 0.05).abs() < 1e-6
            });
        }
    });
}

#[test]
fn reopening_stored_utf16_preserves_the_first_letter() {
    use okp_core::jellyfin::{SubtitleChoices, SubtitleEdition, SubtitleOrigin};
    use std::sync::atomic::AtomicBool;

    for big_endian in [false, true] {
        let player = Player::new();
        let socket = player.root.path().join("mpv.sock");
        player
            .mpv(|mpv| {
                mpv.apply_options(&[("input-ipc-server".into(), socket.display().to_string())])
            })
            .unwrap();
        let source = player.root.path().join("chosen.srt");
        let text = "Вы здесь?\nВы видите?";
        let bytes: Vec<_> = format!("\u{feff}1\n00:00:00,000 --> 00:00:50,000\n{text}\n\n")
            .encode_utf16()
            .flat_map(|unit| {
                if big_endian {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                }
            })
            .collect();
        fs::write(&source, bytes).unwrap();
        let choices = SubtitleChoices::at(player.root.path().join("subtitles.json"));
        let edition = SubtitleEdition {
            account: "profile".into(),
            item: "film".into(),
            edition: "cut".into(),
        };
        {
            let (opening, _) = choices
                .open_subtitle_edition(&edition, false)
                .unwrap()
                .unwrap();
            choices
                .store_subtitle(&opening, &source, SubtitleOrigin::Added, "rus", false)
                .unwrap()
                .unwrap();
        }
        fs::remove_file(source).unwrap();

        player.queue(&[1]);
        player.queue(&[0]);
        let (_opening, mut files) = choices
            .open_subtitle_edition(&edition, false)
            .unwrap()
            .unwrap();
        let file = files.pop().unwrap();
        let name = file.path.file_name().unwrap().to_str().unwrap().to_owned();
        crate::playlist_ops::restore_stored_subtitle(
            &mut player.state.borrow_mut(),
            file,
            Arc::new(AtomicBool::new(false)),
        );
        player.until("the stored subtitle", || player.number_of(&name).is_some());
        let track = player.number_of(&name).unwrap();
        assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(track)));
        player.engine_has_answered();
        assert_eq!(
            subtitle_on_screen(&socket),
            text,
            "big endian: {big_endian}"
        );
    }
}

#[test]
fn a_stored_subtitle_still_reading_after_a_lane_switch_does_not_land_on_the_song() {
    use okp_core::jellyfin::StoredSubtitle;
    use std::sync::atomic::{AtomicBool, Ordering};

    let player = Player::new();
    player.queue(&[0, 1]);
    let path = player.root.path().join("kept.srt");
    fs::write(&path, "1\n00:00:00,000 --> 00:00:50,000\nOld film\n\n").unwrap();
    let film_opening = Arc::new(AtomicBool::new(false));
    let file = StoredSubtitle {
        id: "saved".into(),
        path,
        label: "Kept".into(),
        language: "rus".into(),
    };

    // The storage read belongs to the film. Hold its result until the replacement
    // has loaded, regardless of how quickly this version of libmpv cancels reads.
    assert!(start_lane(
        &player.state,
        MediaLane::Music,
        vec![player.song.clone()],
        0,
        0.0,
    ));
    film_opening.store(true, Ordering::Release);
    player.has_loaded(&player.song);
    crate::playlist_ops::restore_stored_subtitle(
        &mut player.state.borrow_mut(),
        file,
        film_opening,
    );
    player.engine_has_answered();
    player.until("the delayed result was resolved", || {
        for event in player.mpv(Mpv::take_lifecycle_events) {
            if let MpvEvent::CommandReply { request_id, error } = event {
                complete_subtitle_import(&mut player.state.borrow_mut(), request_id, error);
            }
        }
        !crate::playlist_ops::stored_subtitles_pending(&player.state.borrow())
    });
    assert!(
        player
            .mpv(Mpv::observed_tracks)
            .iter()
            .all(|track| track.kind != TrackKind::Subtitle)
    );
}
