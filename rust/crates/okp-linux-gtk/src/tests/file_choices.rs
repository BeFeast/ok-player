//! Tracks, delays and the A-B loop belong to one file (#1662), over the real libmpv.

use super::*;
use crate::file_choices::{looped, pick_track, set_audio_delay, subtitle_delay};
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

/// Sound of one constant `level`, which says in the output what it came from.
fn sound(path: &Path, seconds: u32, level: i16) {
    let bytes = 16_000 * seconds;
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(8_000u32.to_le_bytes());
    wav.extend(16_000u32.to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend(bytes.to_le_bytes());
    wav.extend(level.to_le_bytes().repeat(8_000 * seconds as usize));
    fs::write(path, wav).unwrap();
}

impl Player {
    fn new() -> Self {
        Self::with_output(&[("ao", "null")])
    }

    /// Three episodes, each with two audio tracks and two files of subtitles, and a song.
    fn with_output(output: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let song = root.path().join("song.wav");
        sound(&song, 60, 0);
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
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            history: history::HistoryStore::open_test(root.path().join("history.json")),
            ..PlayerState::default()
        }));
        let output: Vec<_> = output
            .iter()
            .map(|(option, value)| ((*option).to_owned(), (*value).to_owned()))
            .collect();
        let mpv = Mpv::new_headless_with_options(&output).expect("libmpv is required");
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
        assert!(set_audio_delay(&self.state, 0.25));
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
    // Nor does episode 1 open without subtitles again.
    player.queue(&[0]);
    assert_eq!(player.shown(), own);
}

impl Player {
    fn path(&self, film: usize) -> PathBuf {
        let PlaylistItem::Local(path) = &self.films[film] else {
            unreachable!()
        };
        path.clone()
    }

    /// The film in front has failed, and the engine is empty.
    fn fails(&self, film: usize) {
        self.mpv(Mpv::stop_sync).unwrap();
        set_local_load_failure(&self.state, self.path(film), "it is away".to_owned());
        self.engine_has_answered();
    }

    fn no_subtitles_and_late(&self) {
        adjust_subtitle_delay(&self.state, 0.5);
        set_audio_delay(&self.state, 0.25);
        pick_track(&self.state, TrackSlot::Subtitle, None);
        pick_track(&self.state, TrackSlot::Audio, Some(2));
    }
}

#[test]
fn what_is_chosen_while_the_engine_is_empty_does_not_begin_every_file_after_it() {
    let player = Player::new();
    player.no_subtitles_and_late(); // nothing is open at all
    let own = player.own();
    player.queue(&[0]);
    player.fails(0);
    player.no_subtitles_and_late();
    for film in [1, 2] {
        player.queue(&[film]);
        assert_eq!(player.shown(), own, "{film}");
        assert_eq!(player.in_history(film), (None, None, None, None));
    }

    // It is for the film whose card is there, once that opens.
    player.queue(&[0]);
    let known = player.shown();
    player.fails(0);
    adjust_subtitle_delay(&player.state, 0.5);
    retry_failed_media(&player.state);
    player.has_loaded(&player.films[0]);
    let later = Shown {
        subtitle_delay: known.subtitle_delay + 0.5,
        ..known
    };
    player.has(later, "after Retry");

    // The film was the last one, and the engine has let go of it.
    player.queue(&[1]);
    player.mpv(Mpv::stop_sync).unwrap();
    player.engine_has_answered();
    player.no_subtitles_and_late();
    player.queue(&[2]);
    assert_eq!(player.shown(), own);

    // Home has no film.
    player.mpv(Mpv::stop_sync).unwrap();
    clear_loaded_media_state(&player.state);
    player.engine_has_answered();
    assert_eq!(subtitle_delay(&player.state.borrow()), 0.0);
    player.no_subtitles_and_late();
    player.queue(&[2]);
    assert_eq!(player.shown(), own);
}

#[test]
fn tracks_that_a_private_queue_handed_on_end_with_it() {
    let player = Player::new();
    let own = player.own();
    player.private(true);
    player.queue(&[0, 1]);
    assert!(pick_track(&player.state, TrackSlot::Audio, Some(2)));
    player.next(1);
    let handed = Shown {
        audio: Some(2),
        ..own
    };
    player.has(handed, "episode 2 in the session");
    player.fails(1);
    player.private(false);
    player.queue(&[1]);
    assert_eq!(player.shown(), own);
    assert_eq!(player.in_history(1), (None, None, None, None));
}

#[test]
fn a_card_that_comes_to_the_front_has_nothing_of_the_film_before_it() {
    let player = Player::new();
    player.queue(&[0]);
    adjust_subtitle_delay(&player.state, 0.5);
    assert_eq!(subtitle_delay(&player.state.borrow()), 0.5);
    let page = PlaylistItem::Url("https://www.youtube.com/watch?v=vidWaits001".to_owned());
    crate::queue_resume::wait_for_play(&player.state, page, 0.0);
    assert_eq!(subtitle_delay(&player.state.borrow()), 0.0);
}

/// What the engine plays goes into a file. The two tracks of an episode are told apart there: one
/// is loud and the other louder.
struct Heard {
    player: Player,
    folder: tempfile::TempDir,
}

const LOUD: i16 = 4_000;
const LOUDER: i16 = 12_000;

impl Heard {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let output = folder.path().join("sound.raw");
        let player = Player::with_output(&[
            ("ao", "pcm"),
            ("ao-pcm-file", output.to_str().unwrap()),
            ("ao-pcm-waveheader", "no"),
        ]);
        // The sound is written as fast as it is read. Each film waits until it is to be heard.
        let mut state = player.state.borrow_mut();
        state.settings.set_raw_mpv_config("pause=yes");
        drop(state);
        player.mpv(|mpv| mpv.set_paused(true)).unwrap();
        Self { player, folder }
    }

    fn episode(&self, number: usize, levels: [i16; 2]) -> PlaylistItem {
        let folder = self.player.root.path().join(format!("heard-{number}"));
        fs::create_dir(&folder).unwrap();
        let mut track = 0;
        let tracks = levels.map(|level| {
            track += 1;
            let file = folder.join(format!("{track}.wav"));
            sound(&file, 5, level);
            let file = file.to_str().unwrap().to_owned();
            format!("%{}%{file},0,5\n", file.len())
        });
        let film = folder.join("film.mkv");
        let list = "# mpv EDL v0\n".to_owned() + &tracks.join("!new_stream\n");
        fs::write(&film, list).unwrap();
        PlaylistItem::Local(film)
    }

    fn samples(&self, level: i16) -> usize {
        let bytes = fs::read(self.folder.path().join("sound.raw")).unwrap_or_default();
        let (samples, _) = bytes.as_chunks::<2>();
        let samples = samples.iter().map(|sample| i16::from_le_bytes(*sample));
        samples
            .filter(|sample| (sample - level).abs() < 100)
            .count()
    }

    /// The film plays, and the shell hears nothing of it. Returns how much of each track came.
    fn plays(&self) -> [usize; 2] {
        self.player.mpv(|mpv| mpv.set_paused(false)).unwrap();
        let heard = || [LOUD, LOUDER].map(|level| self.samples(level));
        self.player.until("a second is heard", || {
            heard().iter().sum::<usize>() > 8_000
        });
        heard()
    }
}

/// The shell hears of a loaded file on its timer, and by then it plays.
#[test]
fn not_a_sound_of_the_next_episode_is_in_another_language() {
    let alone = Heard::new();
    let film = alone.episode(1, [LOUD, LOUDER]);
    assert!(play_list(&alone.player.state, vec![film.clone()]));
    alone.player.has_loaded(&film);
    let own = alone.player.shown().audio.unwrap();
    let by_itself = alone.plays();
    assert!(by_itself.contains(&0), "one track: {by_itself:?}");

    let series = Heard::new();
    let episodes = vec![series.episode(1, [0, 0]), series.episode(2, [LOUD, LOUDER])];
    let state = &series.player.state;
    assert!(play_list(state, episodes.clone()));
    series.player.has_loaded(&episodes[0]);
    assert!(pick_track(state, TrackSlot::Audio, Some(3 - own)));
    series.player.engine_has_answered();
    assert!(advance_playlist_on_eof(state));
    let heard = series.plays();
    let other = by_itself.iter().position(|samples| *samples == 0).unwrap();
    assert_eq!(heard[1 - other], 0, "of the track nobody wants: {heard:?}");
}

#[test]
fn a_track_that_is_picked_while_its_episode_loads_wins_and_goes_on() {
    let player = Player::new();
    player.own();
    player.queue(&[0, 1, 2]);
    assert!(pick_track(&player.state, TrackSlot::Audio, Some(2)));
    player.engine_has_answered();
    assert!(advance_playlist_on_eof(&player.state));
    assert!(pick_track(&player.state, TrackSlot::Audio, Some(1)));
    player.has_loaded(&player.films[1]);
    player.until("the last choice", || player.shown().audio == Some(1));
    assert_eq!(player.in_history(1).0, Some(1));
    player.next(2);
    assert_eq!(player.shown().audio, Some(1));
    assert_eq!(player.in_history(2).0, Some(1));
}

#[test]
fn the_second_subtitles_can_become_the_first_ones() {
    let player = Player::new();
    let own = player.own();
    player.queue(&[0]);
    let all = player.change_all(own);
    assert!(pick_track(&player.state, TrackSlot::Subtitle, all.second));
    let swapped = Shown {
        first: all.second,
        second: None,
        ..all
    };
    player.has(swapped, "the second became the first");
    assert_eq!(player.in_history(0).1, all.second);
    let slot = TrackSlot::SecondarySubtitle;
    assert!(!pick_track(&player.state, slot, all.second), "it is both");
    player.queue(&[1]);
    player.queue(&[0]);
    let without_loop = Shown {
        ab_loop: AbLoopState::default(),
        ..swapped
    };
    player.has(without_loop, "episode 1 again");
}

/// Only a card came back from under the song. What the viewer opens then is no return.
#[test]
fn a_return_that_waits_is_not_the_return_of_another_film() {
    let player = Player::new();
    let own = player.own();
    player.queue(&[0]);
    player.change_all(own);
    let song = vec![player.song.clone()];
    assert!(start_lane(&player.state, MediaLane::Music, song, 0, 0.0));
    player.has_loaded(&player.song);
    let page = PlaylistItem::Url("https://www.youtube.com/watch?v=vidWaits001".to_owned());
    {
        let mut state = player.state.borrow_mut();
        let list = okp_core::playlist::Playlist::from_items(vec![page.clone()], Some(&page), false);
        state.lanes.parked_mut().unwrap().queue = list.into();
        state.queue_resume.wait(page.clone(), 1.0);
        assert!(state.queue_resume.waits_for_play(&page));
    }
    assert_eq!(swap_lanes(&player.state), LaneReturn::Swapped);
    assert_eq!(current_history_source(&player.state.borrow()), Some(page));
    player.queue(&[2]);
    assert_eq!(player.shown(), own);
    assert_eq!(player.in_history(2), (None, None, None, None));
}

fn button(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
    if let Some(button) = widget.downcast_ref::<gtk::Button>()
        && button.label().as_deref() == Some(label)
    {
        return Some(button.clone());
    }
    let mut child = widget.first_child();
    while let Some(next) = child {
        if let Some(found) = button(&next, label) {
            return Some(found);
        }
        child = next.next_sibling();
    }
    None
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_delay_rows_of_settings_are_about_the_film_that_is_open_now() {
    on_gtk_thread(|| {
        let player = Player::new();
        player.queue(&[0]);
        adjust_subtitle_delay(&player.state, 0.5);
        assert!(set_audio_delay(&player.state, 0.5));
        let window = gtk::ApplicationWindow::builder().build();
        let toast = Rc::new(StatusToast::new());
        let subtitles = settings_subtitles_page(&window, player.state.clone(), toast.clone());
        let sound = settings_audio_page(player.state.clone(), toast);
        let pages = gtk::Box::new(gtk::Orientation::Vertical, 0);
        pages.append(&subtitles);
        pages.append(&sound);
        window.set_child(Some(&pages));
        window.present();
        let shown = || {
            let texts = |page: &gtk::Box| format!("{:?}", texts_in(page.upcast_ref()));
            (texts(&subtitles), texts(&sound))
        };
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + LIMIT;
            while !done() {
                assert!(Instant::now() < deadline, "never: {what}: {:?}", shown());
                settle_main_loop(1);
            }
        };
        until("the delays of film 1", &|| {
            shown().0.contains("+500 ms") && shown().1.contains("\"500\"")
        });

        player.queue(&[1]);
        // At once, before the rows know of the film.
        button(subtitles.upcast_ref(), "+50 ms")
            .unwrap()
            .emit_clicked();
        button(sound.upcast_ref(), "+50").unwrap().emit_clicked();
        let (_, _, subtitle, audio) = player.in_history(1);
        assert_eq!((subtitle, audio), (Some(0.05), Some(0.05)));

        player.queue(&[2]);
        until("the delays of film 3", &|| {
            shown().0.contains("\"0 ms\"") && shown().1.contains("\"0\"")
        });
        window.close();
    });
}

/// What the labels and entries of `widget` say.
fn texts_in(widget: &gtk::Widget) -> Vec<String> {
    let mut texts = Vec::new();
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        texts.push(label.text().to_string());
    } else if let Some(entry) = widget.downcast_ref::<gtk::Entry>() {
        texts.push(entry.text().to_string());
    }
    let mut child = widget.first_child();
    while let Some(next) = child {
        texts.extend(texts_in(&next));
        child = next.next_sibling();
    }
    texts
}
