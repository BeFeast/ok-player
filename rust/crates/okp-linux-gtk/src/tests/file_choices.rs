//! Tracks, delays and the A-B loop belong to one file (#1662), over the real libmpv.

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

pub(super) fn silence(path: &Path, seconds: u32) {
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
        assert_eq!(shown(&list), "Auto (file default)");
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

    // A film that is opened by itself has nothing of them, and episode 1 has all of its own.
    player.queue(&[2]);
    assert_eq!(player.shown(), own);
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
    let added = player.root.path().join("added.srt");
    fs::write(&added, "1\n00:00:00,000 --> 00:00:50,000\nA line\n\n").unwrap();
    assert!(load_subtitle_path(&player.state, added));
    let first = Some(3);
    player.has(Shown { first, ..own }, "the added ones");
    player.next(1);
    assert_eq!(player.shown(), own);
}
