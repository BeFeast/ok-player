//! A settings file that cannot be read or understood is never lost (#1602).

use super::*;
use serde_json::json;

const SHORTCUTS: &str = "play-pause=K\n";

/// What a viewer has set up, and a key that this player does not know.
fn viewers_own() -> Value {
    json!({
        "version": SETTINGS_VERSION,
        "playback": { "volume": 30.0 },
        "advanced": { "keybindings": SHORTCUTS },
        "subtitles": { "scale": 1.5 },
        "lyrics": { "karaoke_service_url": "https://karaoke.example.test" },
        "tomorrow": { "keep": [1, 2] },
    })
}

struct Profile {
    dir: tempfile::TempDir,
    path: PathBuf,
}

impl Profile {
    fn with(text: &str) -> Self {
        let profile = Self::empty();
        fs::write(&profile.path, text).unwrap();
        profile
    }

    fn empty() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        Self { dir, path }
    }

    /// The viewer's own settings behind a file that cannot be read, for a root user either.
    fn unreadable() -> Self {
        let profile = Self::empty();
        fs::create_dir(&profile.path).unwrap();
        profile
    }

    fn becomes_readable(&self, document: &Value) {
        fs::remove_dir(&self.path).unwrap();
        fs::write(&self.path, document.to_string()).unwrap();
    }

    fn open(&self) -> SettingsStore {
        SettingsStore::open_at(self.path.clone())
    }

    fn text(&self) -> String {
        fs::read_to_string(&self.path).unwrap()
    }

    fn document(&self) -> Value {
        serde_json::from_str(&self.text()).unwrap()
    }

    /// What is in the copies beside the file.
    fn copies(&self) -> Vec<String> {
        fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| {
                let name = entry.file_name().into_string().unwrap();
                name.contains(".unreadable-")
            })
            .map(|entry| fs::read_to_string(entry.path()).unwrap())
            .collect()
    }
}

#[test]
fn a_damaged_file_is_copied_before_the_first_change_replaces_it() {
    let damaged = r#"{"version":2,"advanced":{"keybindings":"play-pause=K\n"},"#;
    let profile = Profile::with(damaged);
    let mut store = profile.open();
    assert_eq!(store.problem(), Some(FileProblem::Damaged));
    assert!(store.take_notice().unwrap().contains("damaged"));
    assert_eq!(store.take_notice(), None, "said once");
    assert_eq!(profile.text(), damaged, "opening changes nothing");
    assert!(profile.copies().is_empty());

    store.set_volume(50.0);
    store.save().unwrap();
    assert_eq!(profile.copies(), [damaged]);
    assert_eq!(profile.open().volume(), 50.0);

    store.set_volume(60.0);
    store.save().unwrap();
    assert_eq!(profile.copies(), [damaged], "one copy is enough");
}

#[test]
fn bytes_that_are_not_text_are_a_damaged_file() {
    let profile = Profile::empty();
    fs::write(&profile.path, b"{\"version\":2,\xff").unwrap();
    assert_eq!(profile.open().problem(), Some(FileProblem::Damaged));
}

#[test]
fn a_damaged_file_that_cannot_be_copied_stays() {
    let dir = tempfile::tempdir().unwrap();
    // Too long a name for anything to be added to it.
    let path = dir.path().join("s".repeat(250));
    fs::write(&path, "half of").unwrap();
    let mut store = SettingsStore::open_at(path.clone());
    store.set_volume(50.0);
    assert!(store.save().is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "half of");
}

#[test]
fn a_file_that_can_be_read_again_gets_the_changes_made_meanwhile() {
    let profile = Profile::unreadable();
    let mut store = profile.open();
    assert_eq!(store.problem(), Some(FileProblem::Unread));
    assert!(store.notice().unwrap().contains("can't be read"));
    store.set_subtitle_scale(2.0);
    assert!(store.save().is_err());
    // Another level, and back to the default: a choice too.
    store.set_volume(60.0);
    assert!(store.save().is_err());
    store.set_volume(100.0);
    assert!(store.save().is_err());
    assert!(profile.path.is_dir(), "nothing took the place of the file");

    profile.becomes_readable(&viewers_own());
    store.set_appearance_theme(AppearanceTheme::Dark);
    store.save().unwrap();

    let mut expected = viewers_own();
    expected["playback"]["volume"] = json!(100.0);
    expected["subtitles"]["scale"] = json!(2.0);
    expected["appearance"]["theme"] = json!("Dark");
    assert_eq!(profile.document(), expected);
    assert_eq!(store.raw_keybindings_config(), SHORTCUTS);
    assert_eq!(store.volume(), 100.0);
    assert_eq!(store.notice(), None, "there is nothing to tell any more");
    assert!(profile.copies().is_empty());
}

#[test]
fn the_file_of_a_newer_player_stays_as_it_is() {
    let mut newer = viewers_own();
    newer["version"] = json!(SETTINGS_VERSION + 1);
    let newer = newer.to_string();
    let profile = Profile::with(&newer);
    let mut store = profile.open();
    assert_eq!(store.problem(), Some(FileProblem::Newer));
    assert!(store.notice().unwrap().contains("newer"));
    store.set_volume(50.0);
    assert!(store.save().is_err());
    assert_eq!(store.volume(), 50.0, "it holds until the player closes");
    let path = store.path_for_edit();
    assert!(SettingsStore::edit_karaoke_vocal_level_at(path, 40).is_err());
    assert_eq!(profile.text(), newer);
    assert!(profile.copies().is_empty());
}

#[test]
fn keys_and_choices_of_a_newer_player_survive_a_change() {
    let mut document = viewers_own();
    document["playback"]["later"] = json!("x");
    document["updates"] = json!({ "auto_check": false, "channel": "nightly" });
    let profile = Profile::with(&document.to_string());
    let mut store = profile.open();
    assert_eq!(store.problem(), None);
    assert_eq!(store.raw_keybindings_config(), SHORTCUTS);
    assert!(!store.auto_check_updates());
    assert_eq!(store.update_channel(), UpdateChannel::Public);

    store.set_volume(50.0);
    store.save().unwrap();
    document["playback"]["volume"] = json!(50.0);
    assert_eq!(profile.document(), document);
}

#[test]
fn a_change_leaves_alone_what_another_program_wrote_meanwhile() {
    let profile = Profile::with(&viewers_own().to_string());
    let mut store = profile.open();
    SettingsStore::edit_karaoke_vocal_level_at(profile.path.clone(), 40).unwrap();
    store.set_volume(50.0);
    store.save().unwrap();
    let saved = profile.open();
    assert_eq!((saved.volume(), saved.karaoke_vocal_level()), (50.0, 40));
    assert_eq!(store.karaoke_vocal_level(), 40);
}

#[test]
fn the_first_start_says_nothing_and_writes_nothing() {
    let profile = Profile::empty();
    let mut store = profile.open();
    assert_eq!((store.problem(), store.notice()), (None, None));
    store.save().unwrap();
    assert!(!profile.path.exists());
    store.set_volume(50.0);
    store.save().unwrap();
    assert_eq!(profile.open().volume(), 50.0);
    assert!(profile.copies().is_empty());
}

#[cfg(unix)]
#[test]
fn a_link_to_a_place_that_is_away_is_not_a_first_start() {
    let profile = Profile::empty();
    let away = profile.dir.path().join("away.json");
    std::os::unix::fs::symlink(&away, &profile.path).unwrap();
    let mut store = profile.open();
    assert_eq!(store.problem(), Some(FileProblem::Unread));
    store.set_volume(50.0);
    assert!(store.save().is_err());
    assert_eq!(fs::read_link(&profile.path).unwrap(), away);
}

#[test]
fn an_editor_filled_while_the_file_could_not_be_read_does_not_replace_the_text() {
    let profile = Profile::unreadable();
    let mut store = profile.open();
    let shown = store.raw_keybindings_config().to_owned();
    let keys = SettingsStore::raw_keybindings_config;
    assert!(store.still_has(keys, &shown).is_err());
    profile.becomes_readable(&viewers_own());
    assert!(!store.still_has(keys, &shown).unwrap());
    assert!(store.still_has(keys, SHORTCUTS).unwrap());
    assert_eq!(profile.document(), viewers_own());
}

#[test]
fn a_section_can_be_edited_after_a_start_with_a_damaged_file() {
    let profile = Profile::with("{ half");
    let mut store = profile.open();
    let path = store.path_for_edit();
    SettingsStore::edit_karaoke_vocal_level_at(path, 40).unwrap();
    assert_eq!(profile.copies(), ["{ half"]);
    assert_eq!(profile.open().karaoke_vocal_level(), 40);
}

#[test]
fn a_file_damaged_later_is_not_replaced_by_an_edit_of_one_section() {
    let profile = Profile::with(&viewers_own().to_string());
    let mut store = profile.open();
    fs::write(&profile.path, "{ half").unwrap();
    let path = store.path_for_edit();
    assert!(SettingsStore::edit_karaoke_vocal_level_at(path, 40).is_err());
    assert_eq!(profile.text(), "{ half");

    // The store still has everything it read, so its own save repairs the file.
    store.set_volume(50.0);
    store.save().unwrap();
    assert_eq!(profile.copies(), ["{ half"]);
    assert_eq!(profile.open().raw_keybindings_config(), SHORTCUTS);
}

#[test]
fn a_skipped_version_that_could_not_be_saved_takes_no_earlier_one_away() {
    let profile = Profile::unreadable();
    let mut store = profile.open();
    let public = UpdateChannel::Public;
    store.set_skipped_update_version(public, Some("2.0.0".to_owned()));
    assert!(store.save().is_err());
    store.set_skipped_update_version(public, None); // as the shell does then
    let mut document = viewers_own();
    document["updates"] = json!({ "skipped_versions": { "public": "1.9.0" } });
    profile.becomes_readable(&document);
    store.set_volume(50.0);
    store.save().unwrap();
    assert_eq!(profile.open().skipped_update_version(public), Some("1.9.0"));
}

#[test]
fn the_notices_fit_a_toast() {
    let newer = r#"{"version":99}"#;
    for profile in [
        Profile::unreadable(),
        Profile::with("{ half"),
        Profile::with(newer),
    ] {
        let notice = profile.open().notice().unwrap();
        assert!(notice.chars().count() <= 72, "{notice}");
    }
}

#[test]
fn history_is_not_shortened_by_a_choice_that_was_not_saved() {
    let profile = Profile::unreadable();
    let mut store = profile.open();
    store.set_history_retention(HistoryRetention::Days7);
    assert!(store.save().is_err());
    assert_eq!(store.history_retention(), HistoryRetention::Forever);
    assert_eq!(store.chosen_history_retention(), HistoryRetention::Days7);

    profile.becomes_readable(&viewers_own());
    store.save().unwrap();
    assert_eq!(store.history_retention(), HistoryRetention::Days7);
    assert_eq!(profile.open().history_retention(), HistoryRetention::Days7);
}

#[test]
fn a_form_filled_before_the_file_could_be_read_does_not_replace_what_is_in_it() {
    let profile = Profile::unreadable();
    let mut store = profile.open();
    assert!(store.ensure_karaoke_service_seen().is_err());
    profile.becomes_readable(&viewers_own());
    let edited = SettingsStore::edit_appearance_at(store.path_for_edit(), AppearanceTheme::Dark);
    store.adopt(edited.unwrap().0);
    let again = SettingsStore::edit_appearance_at(store.path_for_edit(), AppearanceTheme::Light);
    store.adopt(again.unwrap().0);
    assert!(store.ensure_karaoke_service_seen().is_err());
    // There is no mpv.conf in the file, so nothing is lost by a new one.
    store.ensure_mpv_config_seen().unwrap();
    profile.open().ensure_karaoke_service_seen().unwrap();
}

#[test]
fn a_damaged_file_that_was_repaired_meanwhile_is_not_replaced_by_an_empty_form() {
    let profile = Profile::with("{ half");
    let mut store = profile.open();
    fs::write(&profile.path, viewers_own().to_string()).unwrap();
    assert!(store.ensure_karaoke_service_seen().is_err());
    assert_eq!(profile.document(), viewers_own());
}

#[test]
fn what_the_viewer_saved_after_a_bad_start_can_be_changed_again() {
    let save = |store: &mut SettingsStore| {
        store.ensure_mpv_config_seen().unwrap();
        let path = store.path_for_edit();
        store.adopt(
            SettingsStore::edit_raw_mpv_config_at(path, "cache=yes")
                .unwrap()
                .0,
        );
        store.ensure_mpv_config_seen().unwrap();
    };
    save(&mut Profile::with("{ half").open());

    let gone = Profile::unreadable();
    let mut store = gone.open();
    fs::remove_dir(&gone.path).unwrap();
    save(&mut store);

    let gone = Profile::unreadable();
    let mut store = gone.open();
    fs::remove_dir(&gone.path).unwrap();
    let path = store.path_for_edit();
    let edited = SettingsStore::edit_raw_mpv_config_at(path, "cache=yes").unwrap();
    store.adopt(edited.0);
    store.ensure_mpv_config_seen().unwrap();
}

#[test]
fn an_edit_that_is_saved_is_not_written_again_over_a_later_one() {
    let profile = Profile::with(&viewers_own().to_string());
    let path = || profile.path.clone();
    let brightness = |value| VideoSettingsEdit::SetPictureAdjustment {
        adjustment: PictureAdjustment::Brightness,
        value,
    };
    let edited = [
        SettingsStore::edit_raw_mpv_config_at(path(), "cache=yes")
            .unwrap()
            .0,
        SettingsStore::edit_audio_at(path(), AudioSettingsEdit::Device("one".into())).unwrap(),
        SettingsStore::edit_video_at(path(), brightness(10.0))
            .unwrap()
            .0,
    ];
    SettingsStore::edit_raw_mpv_config_at(path(), "cache=no").unwrap();
    SettingsStore::edit_audio_at(path(), AudioSettingsEdit::Device("two".into())).unwrap();
    SettingsStore::edit_video_at(path(), brightness(20.0)).unwrap();
    for mut store in edited {
        store.set_volume(store.volume() + 1.0);
        store.save().unwrap();
        let saved = profile.open();
        assert_eq!(saved.raw_mpv_config(), "cache=no");
        assert_eq!(saved.audio_device(), "two");
        assert_eq!(saved.brightness(), 20.0);
    }
}

#[test]
fn a_theme_can_be_chosen_although_the_section_has_another_type() {
    for odd in [json!("Dark"), json!(3), json!([1])] {
        let mut document = viewers_own();
        document["appearance"] = odd;
        let profile = Profile::with(&document.to_string());
        SettingsStore::edit_appearance_at(profile.path.clone(), AppearanceTheme::Dark).unwrap();
        document["appearance"] = json!({ "theme": "Dark" });
        assert_eq!(profile.document(), document);
    }
}

#[test]
fn an_edit_of_one_section_takes_the_waiting_changes_along() {
    let profile = Profile::unreadable();
    let mut store = profile.open();
    store.set_volume(50.0);
    assert!(store.save().is_err());
    store.set_shuffle_enabled(true); // not tried to be saved yet
    profile.becomes_readable(&viewers_own());

    let edit = AudioSettingsEdit::Normalization(true);
    let edited = SettingsStore::edit_audio_at(store.path_for_edit(), edit).unwrap();
    store.adopt(edited);
    for saved in [&store, &profile.open()] {
        assert!(saved.audio_normalization_enabled());
        assert_eq!(saved.volume(), 50.0);
        assert!(saved.shuffle_enabled());
        assert_eq!(saved.raw_keybindings_config(), SHORTCUTS);
    }
    assert!(store.ensure_karaoke_service_seen().is_err());
}

#[test]
fn an_edit_after_the_file_went_away_keeps_the_settings() {
    let profile = Profile::with(&viewers_own().to_string());
    let mut store = profile.open();
    fs::remove_file(&profile.path).unwrap();
    let path = store.path_for_edit();
    let edited = SettingsStore::edit_appearance_at(path, AppearanceTheme::Dark).unwrap();
    store.adopt(edited.0);
    for saved in [&store, &profile.open()] {
        assert_eq!(saved.appearance_theme(), AppearanceTheme::Dark);
        assert_eq!(saved.raw_keybindings_config(), SHORTCUTS);
        assert_eq!(saved.volume(), 30.0);
    }

    let fresh = Profile::empty();
    fresh.open().path_for_edit();
    assert!(!fresh.path.exists(), "a first start writes nothing");
}

#[test]
fn no_video_is_stored_or_removed_for_a_default_the_viewer_did_not_choose() {
    use crate::replay_cache::MAX_REPLAY_CACHE_CAPACITY_BYTES;
    assert!(Profile::empty().open().replay_cache_enabled());
    assert!(!Profile::with("{ half").open().replay_cache_enabled());
    let profile = Profile::unreadable();
    let mut store = profile.open();
    assert!(!store.replay_cache_enabled());
    assert_eq!(
        store.replay_cache_max_bytes(),
        MAX_REPLAY_CACHE_CAPACITY_BYTES
    );

    let mut document = viewers_own();
    document["online_video"] = json!({ "replay_cache_enabled": false });
    profile.becomes_readable(&document);
    store.refresh().unwrap();
    assert!(!store.replay_cache_enabled());

    // Turned on by the viewer meanwhile, it is on.
    let profile = Profile::unreadable();
    let mut store = profile.open();
    store.set_replay_cache_enabled(true);
    assert!(store.save().is_err());
    assert!(store.replay_cache_enabled());
    profile.becomes_readable(&document);
    store.save().unwrap();
    assert!(profile.open().replay_cache_enabled());
}

#[cfg(unix)]
#[test]
fn settings_that_are_a_link_are_changed_where_the_link_leads() {
    let profile = Profile::empty();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("my-settings.json");
    fs::write(&target, viewers_own().to_string()).unwrap();
    std::os::unix::fs::symlink(&target, &profile.path).unwrap();
    let mut store = profile.open();
    store.set_volume(50.0);
    store.save().unwrap();
    assert_eq!(fs::read_link(&profile.path).unwrap(), target);
    assert_eq!(SettingsStore::open_at(target).volume(), 50.0);
}

#[test]
fn ten_copies_of_damaged_files_are_enough_and_the_largest_is_one_of_them() {
    let profile = Profile::with("{ half");
    let copy = |name: &str| profile.dir.path().join(format!("settings.json.{name}"));
    let whole = viewers_own().to_string();
    fs::write(copy("unreadable-9"), &whole[..whole.len() - 1]).unwrap();
    for number in 0..12 {
        fs::write(copy(&format!("unreadable-10-{number}")), "{").unwrap();
    }
    fs::write(copy("unreadable-mine"), "of the viewer").unwrap();
    let mut store = profile.open();
    store.set_volume(50.0);
    store.save().unwrap();

    assert!(profile.copies().contains(&"{ half".to_owned()));
    assert_eq!(profile.copies().len(), 11, "ten, and one with another name");
    assert!(copy("unreadable-9").exists(), "the viewer's whole file");
    assert!(!copy("unreadable-10-3").exists());
    assert!(copy("unreadable-10-4").exists());
    assert!(copy("unreadable-mine").exists());
}

#[test]
fn a_new_copy_stays_although_the_others_seem_newer() {
    let profile = Profile::with("{ half");
    for ahead in 0..10 {
        let name = format!("settings.json.unreadable-{}", 99_999_999_990_u64 + ahead);
        fs::write(profile.dir.path().join(name), ahead.to_string()).unwrap();
    }
    let mut store = profile.open();
    store.set_volume(50.0);
    store.save().unwrap();
    assert_eq!(profile.copies().len(), 10);
    assert!(profile.copies().contains(&"{ half".to_owned()));
}

#[test]
fn a_browser_that_a_form_only_shows_does_not_replace_the_saved_one() {
    let browser = YoutubeCookiesSource::Browser;
    let mut document = viewers_own();
    document["online_video"] = json!({ "youtube_cookies_browser": "firefox:work" });
    let profile = Profile::unreadable();
    let mut store = profile.open();
    assert!(
        store
            .choose_youtube_cookies(browser, Some("brave"))
            .is_err()
    );
    assert_eq!(store.youtube_cookies_browser(), Some("brave"), "for now");
    profile.becomes_readable(&document);
    store
        .choose_youtube_cookies(browser, Some("brave"))
        .unwrap();
    let saved = profile.open();
    assert_eq!(saved.youtube_cookies_source(), browser);
    assert_eq!(saved.youtube_cookies_browser(), Some("firefox:work"));

    let mut fresh = Profile::empty().open();
    fresh
        .choose_youtube_cookies(browser, Some("brave"))
        .unwrap();
    assert_eq!(fresh.youtube_cookies_browser(), Some("brave"));
}
