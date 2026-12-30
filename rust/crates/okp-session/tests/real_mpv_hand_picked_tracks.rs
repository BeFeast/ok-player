//! The tracks picked by hand go on along the queue (#1648), over the real libmpv: its own
//! numbers, those of History and the delays still end with their file.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{engine_lock, headless_config, wait_for, write_tone, write_two_audio_fixture};
use okp_session::Session;
use okp_session::protocol::{
    Command, DispatchResult, HistoryAction, MediaSource, PlaylistAction, Query, QueryResult,
    SourceKind, Status, SubtitleAction, SubtitleActionResult, TrackKind,
};
use okp_test_fixtures::unique_temp_dir;

const CUE: &str = "1\n00:00:00,000 --> 00:00:02,000\nA line\n\n";

/// Audio, first and second subtitles.
type Selected = (Option<i64>, Option<i64>, Option<i64>);

struct Season {
    root: tempfile::TempDir,
    session: Session,
}

impl Season {
    fn new() -> Self {
        let root = unique_temp_dir("okp-session-hand-picked");
        let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
        Self { root, session }
    }

    /// Two audio tracks and two files of subtitles, in a folder of its own.
    fn episode(&self, name: &str) -> PathBuf {
        let folder = self.root.path().join(name);
        fs::create_dir(&folder).unwrap();
        let media = folder.join(format!("{name}.mkv"));
        // libmpv knows an EDL by its first line, whatever its name is.
        fs::rename(write_two_audio_fixture(&folder), &media).unwrap();
        for lang in ["de", "en"] {
            fs::write(folder.join(format!("{name}.{lang}.srt")), CUE).unwrap();
        }
        media
    }

    /// Sounds in their order, each with its language and its title. The engine takes the first one.
    fn dubbed(&self, name: &str, sounds: &[(&str, &str)]) -> PathBuf {
        let folder = self.root.path().join(name);
        fs::create_dir(&folder).unwrap();
        let mut edl = "# mpv EDL v0\n".to_owned();
        for (index, (lang, title)) in sounds.iter().enumerate() {
            let tone = folder.join(format!("{index}.wav"));
            write_tone(&tone, 2);
            let tone = tone.to_str().unwrap();
            let new = if index > 0 { "!new_stream\n" } else { "" };
            let title = format!("%{}%{title}", title.len());
            edl += &format!("{new}!track_meta,lang={lang},title={title}\n");
            edl += &format!("%{}%{tone},0,2\n", tone.len());
        }
        let media = folder.join(format!("{name}.mkv"));
        fs::write(&media, edl).unwrap();
        media
    }

    /// Which sound is on once `episode` has loaded.
    fn sound_of(&self, episode: &Path, sounds: usize) -> Option<i64> {
        let source = source(episode);
        let loaded = || {
            let snapshot = self.session.snapshot();
            snapshot.status == Status::Paused
                && snapshot.source.as_ref() == Some(&source)
                && snapshot.tracks.len() == sounds
        };
        assert!(wait_for(loaded), "{:?}", self.session.snapshot());
        self.engine_has_answered();
        self.selected().0
    }

    fn dispatch(&self, command: Command) {
        let reply = self.session.dispatch(&command);
        assert!(
            matches!(
                reply,
                DispatchResult::Accepted { .. }
                    | DispatchResult::Applied {}
                    | DispatchResult::History { .. }
                    | DispatchResult::Subtitles {
                        result: SubtitleActionResult::Done { .. }
                    }
            ),
            "{command:?}: {reply:?}"
        );
    }

    fn queue(&self, episodes: &[&PathBuf]) {
        self.dispatch(Command::Playlist {
            action: PlaylistAction::Open {
                sources: episodes.iter().map(|path| source(path)).collect(),
                subtitles: vec![],
            },
        });
        self.is_open(episodes[0]);
    }

    fn jump(&self, index: usize, episode: &Path) {
        self.dispatch(Command::Playlist {
            action: PlaylistAction::Jump { index },
        });
        self.is_open(episode);
    }

    fn next(&self, episode: &Path) {
        self.dispatch(Command::Playlist {
            action: PlaylistAction::Next {},
        });
        self.is_open(episode);
    }

    /// `episode` has loaded, and the engine has carried out what it was told until then: it
    /// takes its commands in turn, and has reported one that was sent after them.
    fn is_open(&self, episode: &Path) {
        let source = source(episode);
        assert!(
            wait_for(|| {
                let snapshot = self.session.snapshot();
                snapshot.status == Status::Paused
                    && snapshot.source.as_ref() == Some(&source)
                    && snapshot.tracks.len() == 4
            }),
            "never open: {:?}",
            self.session.snapshot()
        );
        self.engine_has_answered();
    }

    /// Twice: the first answer can be reported one look before the tracks that changed ahead of it.
    fn engine_has_answered(&self) {
        for _ in 0..2 {
            let scale = if self.scale() == Some(1.5) { 1.25 } else { 1.5 };
            self.dispatch(Command::SetSubtitleScale { scale });
            assert!(wait_for(|| self.scale() == Some(scale)));
        }
    }

    fn scale(&self) -> Option<f64> {
        self.view().subtitle_scale.reported
    }

    fn view(&self) -> okp_session::protocol::TracksView {
        match self.session.query(&Query::Tracks {}) {
            QueryResult::Tracks { tracks } => tracks,
            other => panic!("not a tracks reply: {other:?}"),
        }
    }

    /// Whether a shell is told that the subtitles are those of an earlier episode.
    fn carried(&self) -> bool {
        match self.session.query(&Query::SceneSelection {}) {
            QueryResult::SceneSelection {
                subtitle_carried, ..
            } => subtitle_carried,
            other => panic!("not a scene selection: {other:?}"),
        }
    }

    fn pick(&self, kind: TrackKind, id: Option<i64>) {
        self.dispatch(Command::SelectTrack { kind, id });
    }

    fn pick_second(&self, id: Option<i64>) {
        self.dispatch(Command::Subtitles {
            action: SubtitleAction::SelectSecondary { id },
        });
    }

    fn private(&self, enabled: bool) {
        self.dispatch(Command::History {
            action: HistoryAction::SetPrivate { enabled },
        });
    }

    fn selected(&self) -> Selected {
        let view = self.view();
        let audio = view.audio.iter().find(|row| row.selected);
        let first = view.subtitles.iter().find(|row| row.selected);
        let first = first.and_then(|row| row.id);
        let snapshot = self.session.snapshot();
        let mut subtitles = snapshot
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Subtitle);
        let second = subtitles.find(|track| track.selected && Some(track.id) != first);
        (
            audio.and_then(|row| row.id),
            first,
            second.map(|track| track.id),
        )
    }

    fn has(&self, expected: Selected, what: &str) {
        assert!(
            wait_for(|| self.selected() == expected),
            "{what}: {:?}, not {expected:?}",
            self.selected()
        );
    }

    /// The language that was chosen last goes to every new film (#1848). Without it the tests below
    /// see what the queue and History do.
    fn forget_the_last_choice(&self) {
        self.dispatch(Command::Subtitles {
            action: SubtitleAction::UpdateSettings {
                scale: None,
                position: None,
                style: None,
                default_language: None,
                clear_default_language: true,
                auto_load_external: None,
            },
        });
    }

    /// What libmpv chooses for an episode that nobody has touched.
    fn own(&self) -> Selected {
        self.queue(&[&self.episode("untouched")]);
        let own = self.selected();
        assert_eq!(own.0, Some(1));
        assert_eq!(own.2, None);
        own
    }
}

fn source(path: &Path) -> MediaSource {
    MediaSource {
        kind: SourceKind::Local,
        location: path.to_string_lossy().into_owned(),
        path_bytes: None,
    }
}

/// The subtitles that libmpv did not choose.
fn other_subtitle(own: Selected) -> i64 {
    if own.1 == Some(1) { 2 } else { 1 }
}

#[test]
fn tracks_picked_by_hand_go_on_and_the_delay_does_not() {
    let _engine = engine_lock();
    let season = Season::new();
    let own = season.own();
    let [one, two, three] = ["one", "two", "three"].map(|name| season.episode(name));
    season.queue(&[&one, &two, &three]);
    let first = other_subtitle(own);
    let second = 3 - first;
    let all = (Some(2), Some(first), Some(second));
    season.pick(TrackKind::Audio, Some(2));
    season.pick(TrackKind::Subtitle, Some(first));
    // It may have been the first one until now, and one track is not both.
    season.has((Some(2), Some(first), None), "episode 1, the first ones");
    season.pick_second(Some(second));
    season.dispatch(Command::SetSubtitleDelay { seconds: 0.5 });
    season.has(all, "episode 1");
    assert!(!season.carried(), "it was picked here");
    season.next(&two);
    season.has(all, "episode 2");
    assert!(season.carried());
    assert_eq!(season.session.snapshot().subtitle_delay, 0.0);

    // Off is a choice too.
    season.pick(TrackKind::Audio, None);
    season.pick(TrackKind::Subtitle, None);
    season.pick_second(None);
    season.has((None, None, None), "episode 2, all off");
    season.next(&three);
    season.has((None, None, None), "episode 3");
    assert!(season.carried(), "Off as well");

    // Episode 2 has them as its own when it is opened by itself, and a film has nothing of them.
    season.queue(&[&two]);
    season.has((None, None, None), "episode 2 again");
    season.forget_the_last_choice();
    season.queue(&[&season.episode("film")]);
    assert_eq!(season.selected(), own, "a film opened by itself");
    assert!(!season.carried());
}

/// #1848: the engine takes the first file by its name, which is the German one. A film that is opened
/// by itself has the language that was chosen last, also after the player was started anew.
#[test]
fn a_new_film_has_the_language_that_was_chosen_last_or_none() {
    let _lock = engine_lock();
    let mut season = Season::new();
    let films: Vec<_> = ["one", "two", "three", "four", "five", "six"]
        .iter()
        .map(|name| season.episode(name))
        .collect();
    let subtitle = |season: &Season, id| {
        season.dispatch(Command::SelectTrack {
            kind: TrackKind::Subtitle,
            id,
        });
        assert!(wait_for(|| season.selected().1 == id));
    };
    season.queue(&[&films[0]]);
    let first = season.selected().1;
    let other = other_subtitle(season.selected());
    assert_ne!(first, Some(other));
    subtitle(&season, Some(other));
    season.queue(&[&films[1]]);
    assert_eq!(season.selected().1, Some(other), "a new film");

    let restart = |season: Season| {
        let Season { root, session } = season;
        drop(session);
        let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
        Season { root, session }
    };
    season = restart(season);
    season.queue(&[&films[2]]);
    assert_eq!(season.selected().1, Some(other), "after a restart");

    subtitle(&season, None);
    season.queue(&[&films[3]]);
    assert_eq!(season.selected().1, None, "turned off");
    // That one was given its subtitles and nobody chose them there, so Off counts for it too.
    season.queue(&[&films[1]]);
    assert_eq!(season.selected().1, None, "a film seen before");

    // A private session has the choice, and leaves none.
    season.private(true);
    season.queue(&[&films[4]]);
    assert_eq!(season.selected().1, None);
    subtitle(&season, Some(other));
    season = restart(season);
    season.queue(&[&films[5]]);
    assert_eq!(season.selected().1, None, "nothing of the private session");
}

#[test]
fn an_entry_that_history_knows_has_its_own_tracks_and_leaves_them_to_nobody() {
    let _engine = engine_lock();
    let season = Season::new();
    let own = season.own();
    let [one, known, three] = ["one", "known", "three"].map(|name| season.episode(name));
    season.queue(&[&known]);
    season.pick(TrackKind::Audio, Some(2));
    season.pick(TrackKind::Subtitle, None);
    season.has((Some(2), None, None), "it is left like that");

    // In the middle of a queue its numbers end with it.
    season.forget_the_last_choice();
    let before = season.episode("before");
    season.queue(&[&before, &known, &one]);
    assert_eq!(season.selected(), own);
    season.next(&known);
    season.has((Some(2), None, None), "it has them back");
    season.next(&one);
    assert_eq!(season.selected(), own, "nothing was picked in this queue");

    let first = other_subtitle(own);
    let picked = (own.0, Some(first), None);
    let one = season.episode("another");
    season.queue(&[&one, &known, &three]);
    season.pick(TrackKind::Subtitle, Some(first));
    season.has(picked, "episode 1");
    season.next(&known);
    season.has((Some(2), None, None), "its own");
    season.next(&three);
    season.has(picked, "what was picked in episode 1");
}

/// The memory of a shell keeps to the same rule as History.
#[test]
fn what_a_shell_restores_in_an_entry_goes_no_further_and_leaves_the_wish() {
    let _engine = engine_lock();
    let season = Season::new();
    let own = season.own();
    let first = other_subtitle(own);
    let restore = |id: Option<i64>, path: Option<&Path>| {
        season.dispatch(Command::Subtitles {
            action: SubtitleAction::Restore {
                id,
                path: path.map(|path| path.to_string_lossy().into_owned()),
                remembered: true,
            },
        });
    };
    let [one, two, three] = ["one", "two", "three"].map(|name| season.episode(name));
    season.queue(&[&one, &two, &three]);
    season.next(&two);
    restore(None, None);
    season.has((own.0, None, None), "Off is remembered for episode 2");
    season.next(&three);
    assert_eq!(season.selected(), own, "nothing was picked");
    assert!(!season.carried());

    let [one, two, three, four] = ["a", "b", "c", "d"].map(|name| season.episode(name));
    season.queue(&[&one, &two, &three, &four]);
    season.pick(TrackKind::Subtitle, None);
    season.has((own.0, None, None), "episode 1, off by hand");
    season.next(&two);
    restore(Some(first), None);
    season.has((own.0, Some(first), None), "episode 2 has its own");
    season.next(&three);
    season.has((own.0, None, None), "off, as in episode 1");
    let missing = season.root.path().join("missing.srt");
    fs::write(&missing, CUE).unwrap();
    let by_path = |path: &Path| {
        season.session.dispatch(&Command::Subtitles {
            action: SubtitleAction::Restore {
                id: None,
                path: Some(path.to_string_lossy().into_owned()),
                remembered: true,
            },
        })
    };
    assert_eq!(by_path(&missing), DispatchResult::NoOp {});
    assert_eq!(season.view().subtitles.len(), 3, "Off and two tracks");
    let german = three.with_extension("de.srt");
    assert!(matches!(by_path(&german), DispatchResult::Accepted { .. }));
    season.has((own.0, Some(1), None), "by its file in episode 3");
    assert_eq!(season.view().subtitles.len(), 3, "it is not there twice");
    season.next(&four);
    season.has((own.0, None, None), "still off");
    assert!(season.carried());
}

#[test]
fn what_a_shell_remembers_for_the_first_entry_is_the_wish_unless_the_viewer_picked() {
    let _engine = engine_lock();
    let season = Season::new();
    let own = season.own();
    let first = other_subtitle(own);
    let restore = |id: Option<i64>, remembered: bool| {
        season.dispatch(Command::Subtitles {
            action: SubtitleAction::Restore {
                id,
                path: None,
                remembered,
            },
        });
        season.has((own.0, id, None), "restored");
    };
    // `picked` by hand before it, and what the second episode has.
    for (n, id, remembered, picked, then) in [
        (0, None, true, false, None),
        (1, Some(first), true, false, Some(first)),
        (2, Some(first), false, false, own.1),
        (3, Some(first), true, true, None),
    ] {
        let [one, two, three] =
            ["one", "two", "three"].map(|name| season.episode(&format!("{name} {n}")));
        season.queue(&[&one, &two, &three]);
        if picked {
            season.pick(TrackKind::Subtitle, None);
            season.has((own.0, None, None), "off by hand");
        }
        restore(id, remembered);
        season.next(&two);
        season.has((own.0, then, None), &format!("episode 2 of queue {n}"));
        assert_eq!(season.carried(), remembered);
        // Further on it is that episode's own.
        restore(own.1, true);
        season.next(&three);
        season.has((own.0, then, None), &format!("episode 3 of queue {n}"));
    }
}

#[test]
fn an_entry_with_other_tracks_plays_with_its_own() {
    let _engine = engine_lock();
    let season = Season::new();
    let own = season.own();
    let [one, other] = ["one", "other"].map(|name| season.episode(name));
    let last = season.episode("last");
    for name in ["other", "last"] {
        let folder = season.root.path().join(name);
        let named = |lang: &str| folder.join(format!("{name}.{lang}.srt"));
        fs::rename(named("de"), named("fr")).unwrap();
    }
    season.queue(&[&one, &other, &last]);
    season.pick(TrackKind::Audio, Some(2));
    season.has((Some(2), own.1, None), "episode 1");
    season.next(&other);
    let selected = season.selected();
    assert_eq!(selected.0, Some(1));
    assert!(selected.1.is_some());

    // Subtitles that are off stay off whatever the tracks are.
    let one = season.episode("again");
    season.queue(&[&one, &last]);
    season.pick(TrackKind::Audio, Some(2));
    season.pick(TrackKind::Subtitle, None);
    season.has((Some(2), None, None), "episode 1, no subtitles");
    season.next(&last);
    season.has((Some(1), None, None), "the last one");
}

#[test]
fn a_series_that_is_continued_goes_on_with_the_tracks_of_its_episode() {
    let _engine = engine_lock();
    let season = Season::new();
    let own = season.own();
    let [one, two] = ["one", "two"].map(|name| season.episode(name));
    season.queue(&[&one]);
    season.pick(TrackKind::Audio, Some(2));
    season.pick(TrackKind::Subtitle, None);
    season.has((Some(2), None, None), "it is left like that");
    season.dispatch(Command::Close {});
    assert!(wait_for(|| season.session.snapshot().status == Status::Idle));

    season.queue(&[&one, &two]);
    season.has((Some(2), None, None), "from History");
    season.next(&two);
    season.has((Some(2), None, None), "the next one");
    season.forget_the_last_choice();
    season.queue(&[&season.episode("film")]);
    assert_eq!(season.selected(), own, "a film opened by itself");
}

#[test]
fn what_a_private_session_picked_does_not_come_to_an_ordinary_queue() {
    let _engine = engine_lock();
    let season = Season::new();
    let own = season.own();
    let [one, two, three] = ["one", "two", "three"].map(|name| season.episode(name));
    season.private(true);
    season.queue(&[&one, &two]);
    season.pick(TrackKind::Audio, Some(2));
    season.has((Some(2), own.1, None), "episode 1");
    season.next(&two);
    season.has((Some(2), own.1, None), "the queue of the session");
    season.private(false);
    season.queue(&[&one, &three]);
    assert_eq!(season.selected(), own, "History knows nothing of it");
    season.next(&three);
    assert_eq!(season.selected(), own);
}

/// Subtitles were off until the viewer added a file of them, which only this episode has.
#[test]
fn an_added_file_of_subtitles_ends_the_wish_for_none() {
    let _engine = engine_lock();
    let season = Season::new();
    let own = season.own();
    let [one, two] = ["one", "two"].map(|name| season.episode(name));
    season.queue(&[&one, &two]);
    season.pick(TrackKind::Subtitle, None);
    season.has((own.0, None, None), "no subtitles");
    let added = season.root.path().join("added.srt");
    fs::write(&added, CUE).unwrap();
    season.dispatch(Command::AddSubtitle {
        path: added.to_string_lossy().into_owned(),
    });
    season.has((own.0, Some(3), None), "the added ones");
    season.next(&two);
    assert_eq!(season.selected(), own, "episode 2 has subtitles of its own");
}

/// The episode that plays goes to the Trash. Up Next stays, and so does what was picked in it.
#[test]
fn an_episode_that_goes_to_the_trash_leaves_the_picks_to_its_queue() {
    let _engine = engine_lock();
    let season = Season::new();
    let own = season.own();
    let [one, known, three] = ["one", "known", "three"].map(|name| season.episode(name));
    season.queue(&[&known]);
    season.pick(TrackKind::Audio, Some(1));
    season.pick(TrackKind::Subtitle, None);
    season.has((Some(1), None, None), "it is left like that");
    season.forget_the_last_choice();
    season.queue(&[&one, &known, &three]);
    season.pick(TrackKind::Audio, Some(2));
    season.has((Some(2), own.1, None), "episode 1");
    fs::remove_file(&one).unwrap();
    season.dispatch(Command::History {
        action: HistoryAction::CommitTrashed {
            source: source(&one),
        },
    });
    assert!(wait_for(|| season.session.snapshot().source.is_none()));
    season.jump(0, &known);
    season.has((Some(1), None, None), "it has its own");
    season.jump(1, &three);
    season.has((Some(2), own.1, None), "what was picked in episode 1");
}

/// #1779: the episodes of a series have other tracks, in another order.
#[test]
fn a_sound_picked_by_hand_goes_on_by_its_language_and_its_kind() {
    let _engine = engine_lock();
    let season = Season::new();
    let one: &[_] = &[("rus", "Studio One"), ("eng", "Original")];
    // Which one was picked in `one`, the next episode, and what it plays with.
    type Sounds = [(&'static str, &'static str)];
    let cases: [(i64, &Sounds, i64); 6] = [
        (
            2,
            &[("rus", "Studio Two"), ("ger", ""), ("eng", "Stereo")],
            3,
        ),
        (2, &[("rus", ""), ("eng", "Surround"), ("eng", "Stereo")], 2),
        (
            2,
            &[("rus", ""), ("eng", "Commentary"), ("eng", "Stereo")],
            3,
        ),
        (2, &[("rus", ""), ("eng", "Commentary")], 1),
        (
            1,
            &[("eng", ""), ("rus", "Studio Two"), ("rus", "Studio One")],
            3,
        ),
        (2, &[("rus", ""), ("ger", "")], 1),
    ];
    for (n, (picked, sounds, plays)) in cases.into_iter().enumerate() {
        let first = season.dubbed(&format!("first {n}"), one);
        let next = season.dubbed(&format!("next {n}"), sounds);
        let last = season.dubbed(
            &format!("last {n}"),
            &[("ger", ""), ("eng", ""), ("rus", "")],
        );
        season.dispatch(Command::Playlist {
            action: PlaylistAction::Open {
                sources: [&first, &next, &last].map(|path| source(path)).to_vec(),
                subtitles: vec![],
            },
        });
        assert_eq!(season.sound_of(&first, 2), Some(1), "{n}: its own");
        season.pick(TrackKind::Audio, Some(picked));
        assert!(wait_for(|| season.selected().0 == Some(picked)), "{n}");
        season.dispatch(Command::Playlist {
            action: PlaylistAction::Next {},
        });
        assert_eq!(season.sound_of(&next, sounds.len()), Some(plays), "{n}");
        season.dispatch(Command::Playlist {
            action: PlaylistAction::Next {},
        });
        let wish = if picked == 2 { 2 } else { 3 };
        assert_eq!(
            season.sound_of(&last, 3),
            Some(wish),
            "{n}: the wish stands"
        );
    }
}
