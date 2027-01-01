use super::*;
use std::fs;

struct Profile {
    root: tempfile::TempDir,
    choices: SubtitleChoices,
    source: PathBuf,
}

impl Profile {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let choices = SubtitleChoices::at(root.path().join("jellyfin-subtitles.json"));
        let source = root.path().join("from-search.srt");
        fs::write(&source, b"1\n00:00:01,000 --> 00:00:04,000\nHello\n").unwrap();
        Self {
            root,
            choices,
            source,
        }
    }

    fn open(&self, film: &SubtitleEdition) -> (OpenSubtitleEdition, Vec<StoredSubtitle>) {
        self.choices
            .open_subtitle_edition(film, false)
            .unwrap()
            .unwrap()
    }

    fn save(&self, open: &OpenSubtitleEdition) -> StoredSubtitle {
        self.choices
            .store_subtitle(open, &self.source, SubtitleOrigin::Found, "eng", false)
            .unwrap()
            .unwrap()
    }
}

fn film(item: &str, edition: &str) -> SubtitleEdition {
    SubtitleEdition {
        account: "account".into(),
        item: item.into(),
        edition: edition.into(),
    }
}

#[test]
fn keeps_a_copy_and_returns_it_only_for_that_film_and_edition() {
    let mut profile = Profile::new();
    let film_a = film("a", "theatrical");
    let saved = profile.save(&profile.open(&film_a).0);
    assert_eq!(saved.label, "English · Found");
    fs::remove_file(&profile.source).unwrap();
    profile.choices = SubtitleChoices::at(profile.root.path().join("jellyfin-subtitles.json"));
    let (_, restored) = profile.open(&film_a);
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id, saved.id);
    assert_eq!(
        fs::read(&restored[0].path).unwrap(),
        b"1\n00:00:01,000 --> 00:00:04,000\nHello\n"
    );
    assert!(profile.open(&film("a", "extended")).1.is_empty());
    assert!(profile.open(&film("b", "theatrical")).1.is_empty());
    let mut another_account = film_a;
    another_account.account = "other".into();
    assert!(profile.open(&another_account).1.is_empty());
}

#[test]
fn private_playback_neither_reads_nor_writes() {
    let profile = Profile::new();
    let film = film("a", "extended");
    assert!(
        profile
            .choices
            .open_subtitle_edition(&film, true)
            .unwrap()
            .is_none()
    );
    assert!(!profile.root.path().join("jellyfin-subtitle-files").exists());
    let (open, _) = profile.open(&film);
    assert!(
        profile
            .choices
            .store_subtitle(&open, &profile.source, SubtitleOrigin::Added, "", true)
            .unwrap()
            .is_none()
    );
    assert!(profile.open(&film).1.is_empty());
    profile.save(&open);
    assert!(
        profile
            .choices
            .open_subtitle_edition(&film, true)
            .unwrap()
            .is_none()
    );
    assert_eq!(profile.open(&film).1.len(), 1);
}

#[test]
fn clear_remove_and_sign_out_delete_copies_and_end_in_flight_imports() {
    let mut profile = Profile::new();
    let original = film("a", "extended");
    let (open, _) = profile.open(&original);
    let first = profile.save(&open);
    let second = profile.save(&profile.open(&film("a", "theatrical")).0);
    let other = profile.save(&profile.open(&film("b", "extended")).0);
    profile
        .choices
        .remove_subtitle_editions("account", Some("a"))
        .unwrap();
    assert!(!first.path.exists());
    assert!(!second.path.exists());
    assert!(other.path.exists());
    assert!(
        profile
            .choices
            .store_subtitle(&open, &profile.source, SubtitleOrigin::Added, "", false)
            .unwrap()
            .is_none()
    );
    profile
        .choices
        .remove_subtitle_editions("account", None)
        .unwrap();
    assert!(!other.path.exists());
    let (open, _) = profile.open(&original);
    let saved = profile.save(&open);
    let mut memory = super::super::SubtitleMemory::new(profile.choices);
    memory.clear_now().unwrap();
    assert!(!saved.path.exists());
    assert!(
        memory
            .choices
            .store_subtitle(&open, &profile.source, SubtitleOrigin::Added, "", false)
            .unwrap()
            .is_none()
    );
}

#[test]
fn oversized_files_are_rejected_and_open_editions_are_protected() {
    let profile = Profile::new();
    let (open, _) = profile.open(&film("a", "extended"));
    fs::File::create(&profile.source)
        .unwrap()
        .set_len(MAX_FILE_BYTES + 1)
        .unwrap();
    assert!(
        profile
            .choices
            .store_subtitle(&open, &profile.source, SubtitleOrigin::Added, "", false)
            .unwrap()
            .is_none()
    );
    for i in 0..MAX_FILM_FILES {
        fs::write(&profile.source, format!("subtitle {i}")).unwrap();
        profile.save(&open);
    }
    fs::write(&profile.source, "one too many").unwrap();
    assert!(
        profile
            .choices
            .store_subtitle(&open, &profile.source, SubtitleOrigin::Added, "", false)
            .unwrap()
            .is_none()
    );
    assert_eq!(profile.open(&film("a", "extended")).1.len(), MAX_FILM_FILES);
}

#[test]
fn global_budget_evicts_the_oldest_closed_film_across_players() {
    let profile = Profile::new();
    let second_player = SubtitleChoices::at(profile.root.path().join("jellyfin-subtitles.json"));
    let put = |open: &OpenSubtitleEdition, marker| {
        fs::write(&profile.source, [marker; 10]).unwrap();
        second_player
            .store_with_budget(
                open,
                &profile.source,
                SubtitleOrigin::Scribe,
                "eng",
                || true,
                30,
            )
            .unwrap()
            .unwrap()
    };
    let (held, _) = profile.open(&film("held", "one"));
    let protected = put(&held, 1);
    let oldest = put(&profile.open(&film("oldest", "one")).0, 2);
    let recent = put(&profile.open(&film("recent", "one")).0, 3);
    let new = put(&profile.open(&film("new", "one")).0, 4);
    assert!(protected.path.is_file());
    assert!(!oldest.path.exists());
    assert!(recent.path.is_file());
    assert!(new.path.is_file());
    assert!(profile.open(&film("oldest", "one")).1.is_empty());
}

/// A store that holds `old` of a closed film and no room for another file, and the open film that wants to
/// keep one.
fn full_store(profile: &Profile) -> (StoredSubtitle, OpenSubtitleEdition) {
    fs::write(&profile.source, [1; 10]).unwrap();
    let old = profile.save(&profile.open(&film("old", "one")).0);
    fs::write(&profile.source, [2; 10]).unwrap();
    (old, profile.open(&film("new", "one")).0)
}

fn save_with_room_for_one(
    profile: &Profile,
    open: &OpenSubtitleEdition,
) -> io::Result<Option<StoredSubtitle>> {
    let (source, origin) = (&profile.source, SubtitleOrigin::Added);
    let choices = &profile.choices;
    choices.store_with_budget(open, source, origin, "eng", || true, 15)
}

#[test]
fn a_file_that_cannot_be_written_removes_no_older_one() {
    let profile = Profile::new();
    let (old, open) = full_store(&profile);
    // No file can take the place of a folder, whoever runs this.
    let name = format!("{}.srt", sha256_hex(&[2; 10]));
    let in_the_way = open.root.join(open.edition.key()).join(name);
    fs::create_dir(&in_the_way).unwrap();
    assert!(save_with_room_for_one(&profile, &open).is_err());
    assert!(old.path.is_file(), "the older file made room for nothing");
    let kept = profile.open(&film("old", "one")).1;
    assert_eq!(kept.len(), 1, "its entry is gone");
    assert_eq!(kept[0].id, old.id);
    assert!(profile.open(&film("new", "one")).1.is_empty());

    // The disk takes it now, and the limit holds.
    fs::remove_dir(in_the_way).unwrap();
    let new = save_with_room_for_one(&profile, &open).unwrap().unwrap();
    assert!(new.path.is_file() && !old.path.exists());
    assert_eq!(all_files(&profile), 1);
    assert!(profile.open(&film("old", "one")).1.is_empty());
}

/// Something holds the older file for a moment. The new one is stored, and the shell has to hear of it.
#[test]
fn an_older_file_that_cannot_be_removed_now_goes_later() {
    let profile = Profile::new();
    let (old, open) = full_store(&profile);
    let aside = profile.root.path().join("aside");
    fs::rename(&old.path, &aside).unwrap();
    fs::create_dir(&old.path).unwrap(); // which is not removed as a file
    let new = save_with_room_for_one(&profile, &open).unwrap().unwrap();
    assert!(new.path.is_file());
    fs::remove_dir(&old.path).unwrap();
    fs::rename(aside, &old.path).unwrap();
    assert!(profile.open(&film("old", "one")).1.is_empty());
    profile.choices.reconcile_stored_subtitles(false).unwrap();
    assert!(!old.path.exists());
    assert_eq!(profile.open(&film("new", "one")).1.len(), 1);
}

#[test]
fn a_file_whose_entry_cannot_be_written_is_not_left_behind() {
    let profile = Profile::new();
    let store = profile.choices.file.clone().unwrap();
    let (old, open) = full_store(&profile);
    // The index has no room for one more entry, and the film that fills it is open.
    let held = profile.open(&film("old", "one"));
    let mut entries = read_store(&store, None).unwrap();
    let left = (1 << 20) - serde_json::to_vec(&entries).unwrap().len() - 20;
    let key = film("old", "one").key();
    entries.get_mut(&key).unwrap()["unknown"] = "a".repeat(left).into();
    persist_films(&store, &entries).unwrap();
    let choices = &profile.choices;
    let (source, origin) = (&profile.source, SubtitleOrigin::Added);
    assert!(
        choices
            .store_subtitle(&open, source, origin, "eng", false)
            .is_err()
    );
    assert!(old.path.is_file());
    assert_eq!(
        all_files(&profile),
        1,
        "the new file stays without an entry"
    );
    assert_eq!(read_store(&store, None).unwrap(), entries);
    drop(held);
}

/// The player is stopped after one of the steps.
#[test]
fn a_stop_between_the_file_and_its_entry_or_the_removal_leaves_nothing() {
    let profile = Profile::new();
    let (old, open) = full_store(&profile);
    // The new file is there, and its entry is not.
    let name = format!("{}.srt", sha256_hex(&[2; 10]));
    let folder = open.root.join(open.edition.key());
    fs::write(folder.join(&name), [2; 10]).unwrap();
    assert!(profile.open(&film("new", "one")).1.is_empty());
    assert_eq!(profile.open(&film("old", "one")).1.len(), 1);
    drop(open);
    profile.choices.reconcile_stored_subtitles(false).unwrap();
    assert!(!folder.join(name).exists());
    assert!(old.path.is_file());

    // The entry is there, and the older file has not been removed.
    let (open, _) = profile.open(&film("new", "one"));
    let bytes = fs::read(&old.path).unwrap();
    let new = save_with_room_for_one(&profile, &open).unwrap().unwrap();
    fs::create_dir_all(old.path.parent().unwrap()).unwrap();
    fs::write(&old.path, bytes).unwrap();
    assert!(profile.open(&film("old", "one")).1.is_empty());
    profile.choices.reconcile_stored_subtitles(false).unwrap();
    assert!(!old.path.exists());
    assert!(new.path.is_file());
}

#[test]
fn relaunch_discards_orphans_corrupt_and_missing_payloads() {
    let profile = Profile::new();
    let edition = film("film", "one");
    let (open, _) = profile.open(&edition);
    let damaged = profile.save(&open);
    fs::write(&profile.source, "another").unwrap();
    let missing = profile.save(&open);
    drop(open);
    fs::write(&damaged.path, "wrong payload").unwrap();
    fs::remove_file(missing.path).unwrap();
    let orphan = root(profile.choices.file.as_deref().unwrap()).join(film("orphan", "one").key());
    fs::create_dir(&orphan).unwrap();
    fs::write(orphan.join("old.srt"), "untracked").unwrap();
    profile.choices.reconcile_stored_subtitles(true).unwrap();
    assert!(orphan.exists());
    profile.choices.reconcile_stored_subtitles(false).unwrap();
    assert!(!orphan.exists());
    assert!(profile.open(&edition).1.is_empty());
    assert!(!damaged.path.exists());
}

#[test]
fn files_round_trip_with_legacy_choices_and_an_unlocked_legacy_mac_writer() {
    let profile = Profile::new();
    let old_mac = profile.root.path().join("jellyfin-subtitles.json");
    let mut modern = SubtitleChoices::isolated_from_legacy(old_mac.clone());
    let editions = ["delay", "pick", "off", "empty"].map(|item| film(item, "one"));
    let old: Map<_, _> = editions
        .iter()
        .zip([
            json!({"used": 4, "delay": -1.25}),
            json!({"used": 3, "delay": 0, "pick": {"embedded": {"id": 7}}}),
            json!({"used": 2, "delay": 0, "pick": {"off": {}}}),
            json!({"used": 1, "delay": 0}),
        ])
        .map(|(edition, entry)| (edition.key(), entry))
        .collect();
    fs::write(&old_mac, serde_json::to_vec(&old).unwrap()).unwrap();
    for edition in &editions {
        let (open, _) = modern
            .open_subtitle_edition(edition, false)
            .unwrap()
            .unwrap();
        modern
            .store_subtitle(&open, &profile.source, SubtitleOrigin::Added, "eng", false)
            .unwrap()
            .unwrap();
    }
    let mut before = old.clone();
    before.get_mut(&editions[0].key()).unwrap()["delay"] = json!(9.0);
    fs::write(&old_mac, serde_json::to_vec(&before).unwrap()).unwrap();
    for edition in &editions {
        let key = edition.key();
        let legacy = &old[&key];
        let new = read_store(modern.file.as_deref().unwrap(), Some(&old_mac)).unwrap();
        for (field, expected) in legacy.as_object().unwrap() {
            assert_eq!(&new[&key][field], expected);
        }
        assert_eq!(new[&key]["files"][0]["label"], "English · Added");
    }
    modern
        .remove_subtitle_editions("account", Some("pick"))
        .unwrap();
    let new = read_store(modern.file.as_deref().unwrap(), Some(&old_mac)).unwrap();
    assert_eq!(
        new[&editions[1].key()]["pick"],
        old[&editions[1].key()]["pick"]
    );
}

fn overflowing_index_evicts_the_oldest_closed_edition(by_bytes: bool) {
    let mut profile = Profile::new();
    let store = profile.choices.file.clone().unwrap();
    let held_edition = film("held", "cut");
    let (held, _) = profile.open(&held_edition);
    let kept = profile.save(&held);
    let closed_edition = film("closed", "cut");
    let removed = profile.save(&profile.open(&closed_edition).0);
    let key = closed_edition.key();

    let mut entries = read_store(&store, None).unwrap();
    entries.get_mut(&held_edition.key()).unwrap()["used"] = 0.into();
    entries.get_mut(&key).unwrap()["used"] = 1.into();
    if by_bytes {
        let overhead = serde_json::to_vec(&entries).unwrap().len();
        let provision = (1 << 20) - overhead - 20;
        entries.get_mut(&key).unwrap()["unknown"] = "a".repeat(provision).into();
    } else {
        let template = entries[&key].clone();
        for n in 0..998 {
            let mut entry = template.clone();
            entry["used"] = 2.into();
            entries.insert(format!("{n}"), entry);
        }
    }
    persist_films(&store, &entries).unwrap();
    let current = film("current", "cut");
    let (open, _) = profile.open(&current);
    profile.choices.keep_pick(
        super::super::subtitle_choices::Place::First,
        &current.key(),
        super::super::subtitle_choices::Pick::Off,
        0,
    );
    let entries = read_store(&store, None).unwrap();
    assert!(
        entries.contains_key(&current.key()),
        "the new choice is on disk"
    );
    assert!(
        !entries.contains_key(&key),
        "the oldest closed edition was evicted"
    );
    assert!(!removed.path.exists());
    assert!(kept.path.is_file());
    assert!(profile.save(&open).path.is_file());
}

#[test]
fn a_1001st_subtitle_edition_evicts_the_oldest_closed_edition() {
    overflowing_index_evicts_the_oldest_closed_edition(false);
}

#[test]
fn crossing_one_mib_evicts_the_oldest_closed_edition() {
    overflowing_index_evicts_the_oldest_closed_edition(true);
}

/// Nothing can go while the films of the store are all open. The choice holds in this player meanwhile, and
/// is written with the next occasion once one of them is closed.
#[test]
fn a_choice_that_finds_the_store_full_is_not_lost() {
    use super::super::subtitle_choices::{Pick, Place};

    let mut profile = Profile::new();
    let store = profile.choices.file.clone().unwrap();
    let edition = film("open", "cut");
    let (open, _) = profile.open(&edition);
    profile.save(&open);
    let mut entries = read_store(&store, None).unwrap();
    let left = (1 << 20) - serde_json::to_vec(&entries).unwrap().len() - 20;
    entries.get_mut(&edition.key()).unwrap()["unknown"] = "a".repeat(left).into();
    persist_films(&store, &entries).unwrap();

    let new = film("new", "cut").key();
    let pick = |choices: &SubtitleChoices| choices.choice(&new).and_then(|it| it.pick);
    profile.choices.keep_pick(Place::First, &new, Pick::Off, 0);
    assert!(!read_store(&store, None).unwrap().contains_key(&new));
    assert!(profile.choices.has_unsaved());
    assert_eq!(pick(&profile.choices), Some(Pick::Off));

    drop(open);
    // As when a film goes, a private session begins or the player quits.
    super::super::SubtitleMemory::new(std::mem::take(&mut profile.choices)).settle(None);
    let restarted = SubtitleChoices::at(store);
    assert_eq!(pick(&restarted), Some(Pick::Off));
}

/// Another player writes to a slow disk. The film opens and keeps its file once that is over.
#[test]
fn a_store_that_another_player_holds_for_a_while_costs_no_file() {
    let profile = Profile::new();
    let file = profile.choices.file.clone().unwrap();
    let edition = film("a", "cut");
    let held = || {
        let lock = lock(&file, LOCK_TRIES).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(lock);
        })
    };
    let writer = held();
    let (open, _) = profile.open(&edition);
    writer.join().unwrap();
    let writer = held();
    assert!(profile.save(&open).path.is_file());
    writer.join().unwrap();

    // Nobody waits for a film that has gone meanwhile.
    let _held = lock(&file, LOCK_TRIES).unwrap();
    let asked = std::cell::Cell::new(0);
    let current = || asked.replace(asked.get() + 1) < 2;
    let gone = profile
        .choices
        .open_subtitle_edition_while(&edition, current);
    assert!(gone.unwrap().is_none());
}

/// A player from before this makes room in the index and does not know that the film is open here.
#[test]
fn an_open_film_keeps_its_files_when_an_older_player_drops_its_entry() {
    let profile = Profile::new();
    let store = profile.choices.file.clone().unwrap();
    let edition = film("a", "cut");
    let (open, _) = profile.open(&edition);
    let kept = profile.save(&open);
    persist_films(&store, &Map::new()).unwrap();
    drop(profile.open(&film("b", "cut")));
    assert!(kept.path.is_file(), "it plays with this file");
    drop(open);
    drop(profile.open(&film("b", "cut")));
    assert!(!kept.path.exists());
}

fn all_files(profile: &Profile) -> usize {
    let folders = directories(&root(profile.choices.file.as_deref().unwrap())).unwrap();
    let files = folders.iter().flat_map(|it| fs::read_dir(it).unwrap());
    files
        .filter(|it| it.as_ref().unwrap().file_name() != ".open")
        .count()
}

/// Another player holds the store for longer than anybody waits, and the viewer signs out or removes a film.
/// The player is closed before the store is free.
#[test]
fn files_that_could_not_be_removed_at_once_go_at_the_next_launch_and_are_offered_to_nobody() {
    for (item, by_opening) in [
        (None, false),
        (None, true),
        (Some("a"), false),
        (Some("a"), true),
    ] {
        let mut profile = Profile::new();
        let file = profile.choices.file.clone().unwrap();
        let edition = film("a", "cut");
        profile.save(&profile.open(&edition).0);
        let mut other = film("b", "cut");
        other.account = "another account".into();
        profile.save(&profile.open(&other).0);
        assert_eq!(all_files(&profile), 2);

        let held = lock(&file, LOCK_TRIES).unwrap();
        let since = Instant::now();
        let wish = Removal::Films {
            account: "account".into(),
            item: item.map(str::to_owned),
        };
        note_removal(&file, &wish).unwrap(); // and here the player is closed
        assert!(since.elapsed() < Duration::from_secs(1));
        drop(held);

        profile.choices = SubtitleChoices::at(file.clone());
        if by_opening {
            assert!(profile.open(&edition).1.is_empty(), "nobody is offered it");
        } else {
            profile.choices.reconcile_stored_subtitles(false).unwrap();
        }
        assert_eq!(all_files(&profile), 1, "{item:?}");
        assert_eq!(profile.open(&other).1.len(), 1, "that of the other account");
        assert_eq!(fs::read_dir(removals(&file)).unwrap().count(), 0);
        // The wish was for what was there. The account comes back and keeps files as before.
        profile.save(&profile.open(&edition).0);
        assert_eq!(profile.open(&edition).1.len(), 1);
    }
}

/// The same, and the player goes on. It does not wait for the store, and nothing is left once that is free.
#[test]
fn files_go_as_soon_as_the_store_is_free() {
    let mut profile = Profile::new();
    let file = profile.choices.file.clone().unwrap();
    profile.save(&profile.open(&film("a", "cut")).0);
    let held = lock(&file, LOCK_TRIES).unwrap();
    let since = Instant::now();
    profile
        .choices
        .remove_subtitle_editions("account", None)
        .unwrap();
    assert!(since.elapsed() < Duration::from_secs(1));
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(all_files(&profile), 1, "the other player still holds it");
    drop(held);
    while all_files(&profile) > 0 {
        assert!(since.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The history is cleared, and the disk does not let the files go.
#[cfg(unix)]
#[test]
fn a_cleared_history_removes_the_files_later_when_the_disk_refuses_now() {
    use std::os::unix::fs::PermissionsExt;

    let mut profile = Profile::new();
    let file = profile.choices.file.clone().unwrap();
    let saved = profile.save(&profile.open(&film("a", "cut")).0);
    let folder = saved.path.parent().unwrap().to_owned();
    let allow = |mode| fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o500);
    if File::create(folder.join("probe")).is_ok() {
        return; // root is refused nothing
    }
    let mut memory = super::super::SubtitleMemory::new(std::mem::take(&mut profile.choices));
    assert!(memory.clear_now().is_err(), "the viewer hears of it");
    allow(0o700);
    profile.choices = SubtitleChoices::at(file);
    profile.choices.reconcile_stored_subtitles(false).unwrap();
    assert_eq!(all_files(&profile), 0);
}

/// Sign-out on a thread that may not wait, and the player is closed right after it.
#[test]
fn a_removal_is_on_the_disk_before_anybody_waits() {
    let profile = Profile::new();
    let file = profile.choices.file.clone().unwrap();
    profile.save(&profile.open(&film("a", "cut")).0);
    let held = lock(&file, LOCK_TRIES).unwrap();
    let since = Instant::now();
    profile
        .choices
        .remove_subtitle_editions_soon("account", None)
        .unwrap();
    assert!(since.elapsed() < Duration::from_millis(100));
    assert!(has_removals(&file));
    drop(held);
    while all_files(&profile) > 0 {
        assert!(since.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The history of a host that clears it in one call. The choices could not go, and that is told.
#[test]
fn a_history_that_is_cleared_beside_a_busy_store_costs_the_files_later() {
    let mut profile = Profile::new();
    let file = profile.choices.file.clone().unwrap();
    profile.save(&profile.open(&film("a", "cut")).0);
    let held = lock(&file, LOCK_TRIES).unwrap();
    let mut memory = super::super::SubtitleMemory::new(std::mem::take(&mut profile.choices));
    assert!(memory.clear_now().is_err());
    profile.choices = SubtitleChoices::at(file);
    assert_eq!(all_files(&profile), 1);
    drop(held);
    let since = Instant::now();
    while all_files(&profile) > 0 {
        assert!(since.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A player ended while it wrote a wish. What is left of that is no wish, and goes after a while.
#[test]
fn half_a_removal_stops_nobody() {
    let profile = Profile::new();
    let file = profile.choices.file.clone().unwrap();
    let edition = film("a", "cut");
    let kept = profile.save(&profile.open(&edition).0);
    let half = removals(&file).join(".tmpAbCdEf");
    private_dir(&removals(&file)).unwrap();
    fs::write(&half, b"{\"films\":{\"acc").unwrap();
    assert!(
        profile
            .choices
            .has_stored_subtitle(&edition.key(), &kept.id)
    );
    assert_eq!(profile.open(&edition).1.len(), 1);
    assert!(half.exists(), "another player may be writing it");
    let old = std::time::SystemTime::now() - 2 * BROKEN_OFF;
    File::options()
        .write(true)
        .open(&half)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert_eq!(profile.open(&edition).1.len(), 1);
    assert!(!half.exists());
}
