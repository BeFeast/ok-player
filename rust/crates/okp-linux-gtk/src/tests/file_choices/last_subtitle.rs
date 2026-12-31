//! The subtitles that were chosen last are those of the next film (#1770, #1848).

use super::*;

/// A film with a sound in `sound` and these subtitles inside: their language and whether they are
/// the forced ones. The first one is the default of the file.
fn film(folder: &Path, name: &str, sound: &str, subtitles: &[(&str, bool)]) -> PlaylistItem {
    let (tone, cues) = (folder.join("tone.wav"), folder.join("cues.srt"));
    // Longer than anything here waits: at its end every subtitle is off.
    silence(&tone, 180);
    fs::write(&cues, "1\n00:00:00,000 --> 00:00:50,000\nA line\n\n").unwrap();
    let film = folder.join(name);
    let mut ffmpeg = std::process::Command::new("ffmpeg");
    ffmpeg.args(["-v", "error", "-y", "-i"]).arg(&tone);
    ffmpeg.arg("-i").arg(&cues).args(["-map", "0:a"]);
    ffmpeg.args(["-metadata:s:a:0", &format!("language={sound}")]);
    for (at, (language, forced)) in subtitles.iter().enumerate() {
        let flags = match (at, forced) {
            (0, true) => "default+forced",
            (0, false) => "default",
            (_, true) => "forced",
            (_, false) => "0",
        };
        ffmpeg.args(["-map", "1:s"]);
        ffmpeg.args([
            format!("-metadata:s:s:{at}"),
            format!("language={language}"),
        ]);
        ffmpeg.args([format!("-disposition:s:{at}"), flags.to_owned()]);
    }
    let made = ffmpeg.args(["-c:s", "srt"]).arg(&film).output();
    let made = made.expect("this test needs ffmpeg");
    assert!(made.status.success(), "{made:?}");
    PlaylistItem::Local(film)
}

/// The subtitle that the engine turns on by itself, with nobody to tell it otherwise.
fn chosen_by_libmpv(film: &PlaylistItem) -> Option<i64> {
    let PlaylistItem::Local(path) = film else {
        unreachable!()
    };
    let silent = [("ao".to_owned(), "null".to_owned())];
    let mut mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
    mpv.start_event_pump();
    mpv.load_file_async(path).unwrap();
    let deadline = Instant::now() + LIMIT;
    loop {
        let tracks = mpv.observed_tracks();
        let mut subtitles = tracks.iter().filter(|it| it.kind == TrackKind::Subtitle);
        if let Some(track) = subtitles.find(|track| track.selected) {
            return Some(track.id);
        }
        if Instant::now() > deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

impl Player {
    fn opens(&self, film: &PlaylistItem) {
        assert!(play_list(&self.state, vec![film.clone()]));
        self.has_loaded(film);
    }

    fn has_first(&self, first: Option<i64>, what: &str) {
        self.until(&format!("{what}: {first:?}"), || {
            self.shown().first == first
        });
    }

    fn last_on_disk(&self) -> Option<String> {
        let store = settings::SettingsStore::open_at(self.root.path().join("settings.json"));
        store.last_subtitle_choice().map(str::to_owned)
    }
}

/// The forced track is the default of the file and stands before the full one.
#[test]
fn the_full_text_goes_before_the_forced_one_that_is_the_default_of_the_file() {
    for sound in ["rus", "eng"] {
        let player = Player::with(|it| it.set_subtitle_default_language(Some("ru,rus")));
        let subtitles = [("rus", true), ("rus", false)];
        let film = film(player.root.path(), "film.mkv", sound, &subtitles);
        player.opens(&film);
        player.has_first(Some(2), sound);
    }
}

/// Before there is a choice and a language, nothing inside the film comes on by itself (#1770). A file
/// beside it does, and what the viewer turns on in the film stays its own.
#[test]
fn without_a_choice_nothing_inside_a_film_comes_on() {
    let player = Player::new();
    let folder = player.root.path();
    let forced = film(
        folder,
        "forced.mkv",
        "rus",
        &[("rus", true), ("rus", false)],
    );
    let full = film(folder, "full.mkv", "eng", &[("rus", false)]);
    for (inside, what) in [(&forced, "forced"), (&full, "full")] {
        assert_eq!(chosen_by_libmpv(inside), Some(1), "{what}");
        player.opens(inside);
        // It is told after the film has loaded, so a look too early would also see none.
        thread::sleep(Duration::from_millis(500));
        player.has_first(None, what);
        assert_eq!(player.last_on_disk(), None, "nobody chose that");
    }
    player.queue(&[0]);
    assert!(player.shown().first.is_some(), "a file beside the film");
    player.opens(&forced);
    assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(1)));
    player.opens(&full);
    player.opens(&forced);
    player.has_first(Some(1), "the forced one was chosen there");
}

#[test]
fn a_film_gets_the_language_that_was_chosen_last_or_none_after_off() {
    let player = Player::new();
    let folder = player.root.path();
    let subtitles = [("eng", false), ("rus", true), ("rus", false)];
    let films = ["one", "two", "three", "four"];
    let films = films.map(|name| film(folder, &format!("{name}.mkv"), "eng", &subtitles));

    player.opens(&films[0]);
    assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(3)));
    assert_eq!(player.last_on_disk().as_deref(), Some("ru"));
    player.opens(&films[1]);
    player.has_first(Some(3), "the language goes on");

    // It was not chosen for that film, so Off in another one counts there too.
    player.opens(&films[2]);
    player.has_first(Some(3), "and further");
    assert!(pick_track(&player.state, TrackSlot::Subtitle, None));
    assert_eq!(player.last_on_disk().as_deref(), Some("off"));
    player.opens(&films[1]);
    player.has_first(None, "after Off");
    player.opens(&films[0]);
    player.has_first(Some(3), "a film keeps what was chosen in it");

    // A private session leaves nothing behind.
    player.private(true);
    player.opens(&films[3]);
    assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(1)));
    assert_eq!(player.last_on_disk().as_deref(), Some("off"));
    player.private(false);
    player.opens(&films[3]);
    player.has_first(None, "after the private session");

    // The language of the settings begins anew.
    assert!(crate::settings_pages::set_subtitle_language(
        &player.state,
        Some("ru,rus")
    ));
    assert_eq!(player.last_on_disk(), None);
    player.opens(&films[3]);
    player.has_first(Some(3), "the language of the settings");
}

/// The song has a queue of its own, and what is chosen under it counts in both.
#[test]
fn both_queues_have_the_same_last_choice() {
    let player = Player::new();
    let subtitles = [("eng", false), ("rus", false)];
    let films = ["one", "two"];
    let films = films.map(|name| {
        let name = format!("{name}.mkv");
        film(player.root.path(), &name, "eng", &subtitles)
    });
    let song = vec![player.song.clone()];
    player.opens(&films[0]);
    assert!(start_lane(&player.state, MediaLane::Music, song, 0, 0.0));
    player.has_loaded(&player.song);
    assert_eq!(swap_lanes(&player.state), LaneReturn::Swapped);
    player.has_loaded(&films[0]);
    assert!(pick_track(&player.state, TrackSlot::Subtitle, Some(2)));
    assert_eq!(swap_lanes(&player.state), LaneReturn::Swapped);
    player.has_loaded(&player.song);
    let next = vec![films[1].clone()];
    assert!(start_lane(&player.state, MediaLane::Video, next, 0, 0.0));
    player.has_loaded(&films[1]);
    player.has_first(Some(2), "from the other queue");
}

/// The rule gives a film its first subtitle, but the second one was chosen for that film.
#[test]
fn the_second_subtitle_of_a_film_stays_when_the_last_choice_is_the_same_track() {
    let player = Player::new();
    let subtitles = [("eng", false), ("rus", false)];
    let films = ["one", "two"];
    let films = films.map(|name| {
        let name = format!("{name}.mkv");
        film(player.root.path(), &name, "eng", &subtitles)
    });
    let last = |language: &str| {
        let settings = &mut player.state.borrow_mut().settings;
        settings.set_last_subtitle_choice(language);
    };
    last("ru");
    player.opens(&films[0]);
    player.has_first(Some(2), "by the rule");
    let slot = TrackSlot::SecondarySubtitle;
    assert!(pick_track(&player.state, slot, Some(1)));
    player.until("both are on", || player.shown().second == Some(1));
    player.opens(&films[1]);
    last("en");
    player.opens(&films[0]);
    player.until("the second one is on, and is not the first", || {
        let shown = player.shown();
        (shown.first, shown.second) == (None, Some(1))
    });
}
