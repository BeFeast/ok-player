use super::*;

const MUSIC_LINK: &str = "https://music.youtube.com/playlist?list=PL_A-123&si=discard#fragment";
const ORIGINAL: &str = "https://www.youtube.com/playlist?list=PL_A-123";

fn video(index: usize) -> PlaylistEntry {
    PlaylistEntry {
        label: format!("Song {index}"),
        source: PlaylistSource::YouTube {
            url: format!("https://www.youtube.com/watch?v=fixture{index:04}"),
        },
    }
}

fn local() -> PlaylistEntry {
    PlaylistEntry {
        label: "Été ♫".into(),
        source: PlaylistSource::Local {
            path: std::env::current_dir()
                .unwrap()
                .join("Offline Album")
                .join("Été.flac"),
        },
    }
}

fn concert() -> PlaylistEntry {
    PlaylistEntry {
        label: "Live concert".into(),
        source: PlaylistSource::Jellyfin {
            profile: "ab".repeat(32),
            item: Uuid::from_u128(123),
            edition: "concert_4k-v2.1".into(),
        },
    }
}

#[test]
fn original_and_edited_queue_round_trip_independently() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let library = PlaylistLibrary::new(&profile).unwrap();
    assert!(library.list().unwrap().is_empty());
    assert!(!profile.exists());

    let mut queue: Vec<_> = (1..=48).map(video).collect();
    queue.drain(7..10);
    queue.swap(0, 3);
    queue.insert(2, local());
    queue.push(concert());
    let saved = queue.clone();
    assert_eq!(saved.len(), 47);

    let link = library.save_original("Live", MUSIC_LINK).unwrap();
    let copy = library.save_snapshot("Live", &queue).unwrap();
    assert_ne!(link, copy);
    queue.splice(1..1, [video(49), video(50)]);
    let reopened = PlaylistLibrary::new(&profile).unwrap();
    let expected = vec![
        SavedPlaylist {
            id: link,
            label: "Live".into(),
            content: PlaylistContent::Original {
                url: ORIGINAL.into(),
            },
        },
        SavedPlaylist {
            id: copy,
            label: "Live".into(),
            content: PlaylistContent::Snapshot { entries: saved },
        },
    ];
    assert_eq!(reopened.list().unwrap(), expected);
    assert_eq!(queue[1..3], [video(49), video(50)]);
    assert!(reopened.replace_snapshot(link, &queue).is_err());
    assert!(reopened.replace_snapshot(Uuid::new_v4(), &queue).is_err());
    assert_eq!(library.list().unwrap(), expected);

    library.replace_snapshot(copy, &queue).unwrap();
    let updated = reopened.list().unwrap();
    assert_eq!(updated[0], expected[0]);
    assert_eq!(updated[1].id, copy);
    assert_eq!(
        updated[1].content,
        PlaylistContent::Snapshot { entries: queue }
    );
}

#[test]
fn renaming_keeps_the_identity_the_place_and_the_content() {
    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    let copy = library
        .save_snapshot("Evening", &[local(), concert()])
        .unwrap();
    let link = library.save_original("Live", MUSIC_LINK).unwrap();
    let mut expected = library.list().unwrap();

    library.rename(copy, "Été ♫").unwrap();
    library.rename(link, "Radio").unwrap();
    expected[0].label = "Été ♫".into();
    expected[1].label = "Radio".into();
    assert_eq!(library.list().unwrap(), expected);

    for label in ["", "  ", "https://cdn.example/x", "a\nb"] {
        let error = library.rename(copy, label).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
    }
    let error = library.rename(Uuid::new_v4(), "Lost").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound);
    assert_eq!(library.list().unwrap(), expected);
}

#[test]
fn the_refused_entries_are_the_ones_that_reject_a_save() {
    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    let mut short = video(1);
    short.source = PlaylistSource::YouTube {
        url: "https://youtu.be/fixture0001?si=discard".into(),
    };
    let mut address = local();
    address.label = "https://cdn.example/x?token=1".into();
    let mut stream = video(2);
    stream.source = PlaylistSource::YouTube {
        url: "https://media.example/direct.mp4".into(),
    };
    let relative = PlaylistEntry {
        label: "Relative".into(),
        source: PlaylistSource::Local {
            path: "a.flac".into(),
        },
    };
    let entries = [local(), short, address, stream, concert(), relative];
    let refused = refused_entries(&entries);
    assert_eq!(refused, [2, 3, 5]);
    for (index, entry) in entries.iter().enumerate() {
        let saved = library.save_snapshot("One", std::slice::from_ref(entry));
        assert_eq!(saved.is_err(), refused.contains(&index), "{index}");
    }
}

#[test]
#[cfg(unix)]
fn opening_the_original_refetches_membership_without_editing_a_saved_copy() {
    let Some(spec) = ToolSpec::yt_dlp() else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(root.path()).unwrap();
    let tool = ManagedTool::new(root.path(), spec);
    let executable = tool.executable_path();
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    let publish = |number| {
        let json = serde_json::json!({
            "entries": [{"id": format!("fixture{number:04}"), "title": format!("Song {number}")}]
        });
        okp_test_fixtures::write_executable(
            &executable,
            format!("#!/bin/sh\nprintf '%s\\n' '{json}'\n"),
        );
        assert_eq!(tool.installed().as_ref(), Some(&executable));
    };
    let preview = || preview_original(root.path(), MUSIC_LINK, &ResolveControl::new()).unwrap();
    publish(1);
    library.save_original("Live", MUSIC_LINK).unwrap();
    let first = preview();
    assert_eq!(first, [video(1)]);
    library.save_snapshot("Copy", &first).unwrap();
    let before = library.list().unwrap();
    publish(2);
    assert_eq!(preview(), [video(2)]);
    assert_eq!(library.list().unwrap(), before);
}

#[test]
fn preview_keeps_repeats_and_never_exposes_incomplete_or_unsafe_labels() {
    use crate::url_resolver::youtube_playlist::FlatEntry;
    let page = |truncated| FlatPlaylist {
        title: None,
        truncated,
        entries: ["First", "https://cdn.example/hidden?token=private"]
            .into_iter()
            .map(|title| FlatEntry {
                url: "https://www.youtube.com/watch?v=fixture0001".into(),
                title: Some(title.to_owned()),
            })
            .collect(),
    };
    assert_eq!(
        preview_entries(page(true)),
        Err(PreviewError::PlaylistTooLong)
    );
    let rows = preview_entries(page(false)).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].label, "First");
    assert_eq!(rows[1].label, "Video 2");
    assert_eq!(rows[0].source, video(1).source);
    assert_eq!(rows[1].source, rows[0].source);
}

#[test]
fn remove_targets_one_id_even_when_the_original_and_copy_share_a_label() {
    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    let link = library.save_original("Live", MUSIC_LINK).unwrap();
    let copy = library.save_snapshot("Live", &[video(1)]).unwrap();
    let saved = library.list().unwrap();
    library.remove(link).unwrap();
    let before = fs::read(&library.file).unwrap();
    assert_eq!(
        library.remove(link).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(fs::read(&library.file).unwrap(), before);
    assert_eq!(library.list().unwrap(), saved[1..]);
    library.remove(copy).unwrap();
    assert!(library.list().unwrap().is_empty());
}

#[test]
fn duplicate_occurrences_keep_labels_order_and_sources_after_queue_edits() {
    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    let mut encore = video(1);
    encore.label = "Encore".into();
    let original = vec![video(1), local(), concert(), encore, local(), concert()];
    let mut queue = original.clone();
    library.save_snapshot("Mix", &queue).unwrap();
    queue.clear();
    let mut opened = library.list().unwrap().remove(0);
    let PlaylistContent::Snapshot { entries } = &mut opened.content else {
        panic!()
    };
    assert_eq!(*entries, original);
    entries.swap(0, 1);
    entries.remove(3);
    entries[0].label.clear();
    assert_eq!(
        library.list().unwrap()[0].content,
        PlaylistContent::Snapshot { entries: original }
    );
}

#[test]
fn youtube_pages_store_only_the_video_or_playlist_identity() {
    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    let url = "https://music.youtube.com/watch?v=fixture0001&list=PLabc&token=discard#t=9";
    let mut entry = video(1);
    entry.source = PlaylistSource::YouTube { url: url.into() };
    library.save_original("Music", MUSIC_LINK).unwrap();
    library.save_snapshot("Copy", &[entry]).unwrap();
    let saved = library.list().unwrap();
    assert_eq!(
        saved[0].content,
        PlaylistContent::Original {
            url: ORIGINAL.into()
        }
    );
    assert_eq!(
        saved[1].content,
        PlaylistContent::Snapshot {
            entries: vec![video(1)]
        }
    );
    let raw = fs::read_to_string(&library.file).unwrap();
    assert!(!raw.contains("discard"));
    assert!(!raw.contains("PLabc"));
}

#[test]
fn unsafe_or_incomplete_sources_reject_the_whole_operation() {
    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    let id = library.save_snapshot("Keep", &[local()]).unwrap();
    let before = fs::read(&library.file).unwrap();
    for address in [
        "okpverified://handoff",
        "okpjellyfin://session",
        "https://cdn.example/video.mp4?sig=private",
        "https://user:pass@www.youtube.com/watch?v=fixture0001",
        "https://www.youtube.com.evil.example/watch?v=fixture0001",
        "https://user:pass@music.youtube.com/playlist?list=PLabc",
        "https://www.youtube.com/watch?v=bad",
        "https://www.youtube.com/watch?v=fixture0001&v=fixture0002",
        "https://www.youtube.com/watch?v=fixture0001&%76=fixture0002",
        "https://youtu.be/fixture0001/extra",
        "https://youtu.be/fixture0001?v=fixture0002",
        "https://www.youtube.com/playlist?list=a&list=b",
    ] {
        assert!(library.save_original("Link", address).is_err());
        let mut bad = video(1);
        bad.source = PlaylistSource::YouTube {
            url: address.into(),
        };
        assert!(library.save_snapshot("Mix", &[video(2), bad]).is_err());
    }
    assert!(
        library
            .save_original("Song", "https://youtu.be/fixture0001")
            .is_err()
    );
    assert!(library.save_snapshot("Mix", &[]).is_err());
    for path in [
        PathBuf::from("relative.flac"),
        PathBuf::from("https://cdn.example/private.mp4"),
        PathBuf::from(if cfg!(windows) {
            "//?/C:/song.flac"
        } else {
            "//server/share/song.flac"
        }),
        PathBuf::from("/music/../dev/stream.mp4"),
        std::env::temp_dir().join("nested.m3u"),
        std::env::temp_dir().join("token=private.mp4"),
    ] {
        let mut entry = local();
        entry.source = PlaylistSource::Local { path };
        assert!(library.replace_snapshot(id, &[entry]).is_err());
    }
    for (profile, item, edition) in [
        ("secret".into(), Uuid::new_v4(), "source"),
        ("z".repeat(64), Uuid::new_v4(), "source"),
        ("ab".repeat(32), Uuid::nil(), "source"),
        ("ab".repeat(32), Uuid::new_v4(), "okpverified://route"),
        ("ab".repeat(32), Uuid::new_v4(), "source?api_key=private"),
        ("ab".repeat(32), Uuid::new_v4(), ".."),
        ("ab".repeat(32), Uuid::new_v4(), ""),
    ] {
        let mut entry = concert();
        entry.source = PlaylistSource::Jellyfin {
            profile,
            item,
            edition: edition.into(),
        };
        assert!(library.save_snapshot("Mix", &[entry]).is_err());
    }
    assert_eq!(fs::read(&library.file).unwrap(), before);
}

#[test]
fn labels_cannot_carry_streams_or_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    for label in [
        " ",
        "line\nbreak",
        "Now playing okpverified://ticket",
        "https://cdn.example/video?sig=private",
        "X-Emby-Token: private",
        "Bearer private",
        "API_KEY=private",
        &"a".repeat(513),
    ] {
        let mut entry = video(1);
        entry.label = label.into();
        assert!(library.save_snapshot("Copy", &[entry]).is_err());
        assert!(library.save_original(label, MUSIC_LINK).is_err());
        assert!(library.save_snapshot(label, &[local()]).is_err());
    }
    assert!(!library.file.exists());
}

#[test]
fn corrupted_future_or_unsafe_documents_block_reads_and_edits_without_repair() {
    use serde_json::{Value, json};

    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    library.save_original("Link", MUSIC_LINK).unwrap();
    let id = library
        .save_snapshot("Mix", &[video(1), concert(), local()])
        .unwrap();
    let original: Value = serde_json::from_slice(&fs::read(&library.file).unwrap()).unwrap();
    let check = |bad: &[u8]| {
        fs::write(&library.file, bad).unwrap();
        assert_eq!(library.list().unwrap_err().kind(), ErrorKind::InvalidData);
        assert!(library.save_original("Another", MUSIC_LINK).is_err());
        assert!(library.save_snapshot("Another", &[video(1)]).is_err());
        assert!(library.replace_snapshot(id, &[video(2)]).is_err());
        assert!(library.remove(id).is_err());
        assert_eq!(fs::read(&library.file).unwrap(), bad);
    };
    check(b"{");
    check(b"");
    check(b"[1, []]");
    check(br#"{"version":1}"#);
    for (pointer, value) in [
        ("/version", json!(2)),
        ("/playlists/0/id", json!(id)),
        ("/playlists/0/content/url", json!(MUSIC_LINK)),
        ("/playlists/1/label", json!("Bearer secret")),
        ("/playlists/1/content/entries", json!([])),
        ("/playlists/1/content/entries/0/label", json!("")),
        (
            "/playlists/1/content/entries/0/source/url",
            json!("https://www.youtube.com/watch?v=fixture0001&sig=private"),
        ),
        (
            "/playlists/1/content/entries/1/source/edition",
            json!("okpverified://handoff"),
        ),
        (
            "/playlists/1/content/entries/1/source/profile",
            json!("private"),
        ),
        (
            "/playlists/1/content/entries/2/source/path",
            json!("relative.flac"),
        ),
    ] {
        let mut bad = original.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        check(&serde_json::to_vec(&bad).unwrap());
    }
    for pointer in [
        "",
        "/playlists/0",
        "/playlists/0/content",
        "/playlists/1/content/entries/1",
        "/playlists/1/content/entries/1/source",
    ] {
        let mut bad = original.clone();
        bad.pointer_mut(pointer).unwrap()["unexpected"] = json!("future data");
        check(&serde_json::to_vec(&bad).unwrap());
    }
}

#[test]
fn competing_writers_reload_after_lock_contention() {
    let dir = tempfile::tempdir().unwrap();
    let first = PlaylistLibrary::new(dir.path()).unwrap();
    let second = PlaylistLibrary::new(dir.path()).unwrap();
    let link = first.save_original("Live", MUSIC_LINK).unwrap();
    let lock = File::options()
        .read(true)
        .write(true)
        .open(first.file.with_extension("lock"))
        .unwrap();
    lock.try_lock().unwrap();
    // Model the short interval between fork and exec in a parallel lookup.
    #[cfg(unix)]
    let _inherited_descriptor = lock.try_clone().unwrap();
    let lock = WriteLock(lock);
    assert_eq!(
        second
            .save_snapshot("Copy", &[video(1)])
            .unwrap_err()
            .kind(),
        ErrorKind::WouldBlock
    );
    assert_eq!(second.list().unwrap().len(), 1);
    drop(lock);
    let copy = second.save_snapshot("Copy", &[video(1)]).unwrap();
    let saved = first.list().unwrap();
    assert_eq!([saved[0].id, saved[1].id], [link, copy]);
}

#[test]
fn oversized_or_non_file_library_is_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    File::create(&library.file)
        .unwrap()
        .set_len(MAX_BYTES + 1)
        .unwrap();
    assert!(library.list().is_err());
    assert!(library.save_snapshot("Copy", &[local()]).is_err());
    assert_eq!(library.file.metadata().unwrap().len(), MAX_BYTES + 1);
    fs::remove_file(&library.file).unwrap();
    fs::create_dir(&library.file).unwrap();
    assert!(library.list().is_err());
    assert!(library.save_original("Link", MUSIC_LINK).is_err());
    assert!(library.file.is_dir());
}

#[cfg(unix)]
#[test]
fn a_dangling_symlink_is_not_a_missing_library() {
    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    let target = dir.path().join("offline.json");
    std::os::unix::fs::symlink(&target, &library.file).unwrap();
    assert!(library.list().is_err());
    assert!(library.save_snapshot("Mix", &[video(1)]).is_err());
    assert_eq!(fs::read_link(&library.file).unwrap(), target);
    assert!(!target.exists());
}

#[test]
fn videos_are_added_after_the_rows_a_copy_already_has() {
    let dir = tempfile::tempdir().unwrap();
    let library = PlaylistLibrary::new(dir.path()).unwrap();
    let link = library.save_original("Link", MUSIC_LINK).unwrap();
    let copy = library.save_snapshot("Copy", &[local()]).unwrap();
    library
        .append_snapshot(copy, &[video(1), video(2)])
        .unwrap();
    let saved = library.list().unwrap();
    assert_eq!(
        saved[1].content,
        PlaylistContent::Snapshot {
            entries: vec![local(), video(1), video(2)]
        }
    );
    assert!(library.append_snapshot(link, &[video(3)]).is_err());
    assert!(
        library
            .append_snapshot(Uuid::new_v4(), &[video(3)])
            .is_err()
    );
    assert!(library.append_snapshot(copy, &[]).is_err());
    assert_eq!(library.list().unwrap(), saved);

    let film = |profile: &str| PlaylistEntry {
        label: "Film".into(),
        source: PlaylistSource::Jellyfin {
            profile: profile.repeat(64),
            item: Uuid::from_u128(1),
            edition: "cut".into(),
        },
    };
    library.append_snapshot(copy, &[film("a")]).unwrap();
    let saved = library.list().unwrap();
    assert!(library.append_snapshot(copy, &[film("b")]).is_err());
    assert_eq!(library.list().unwrap(), saved);
    library.append_snapshot(copy, &[film("a")]).unwrap();
}
