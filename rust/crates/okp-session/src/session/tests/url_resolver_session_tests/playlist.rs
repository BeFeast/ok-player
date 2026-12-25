use super::*;

#[test]
fn youtube_playlist_opens_canonical_tracks_on_demand_in_queue_order() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"for url do :; done
printf '%s\n' "$url" >> "$(dirname "$0")/calls"
case "$*" in
  *--flat-playlist*)
    case "$*" in *--playlist-end*) ;; *) exit 2 ;; esac
    cat <<'JSON'
{"_type":"playlist","entries":[null,{"id":"private0001","availability":"private"},
{"id":"fixture0001","title":"First"},{"id":"fixture0002","title":"Second"},
{"id":"fixture0003","title":"Third","url":"https://www.youtube.com/watch?v=fixture0003&si=discard"},
{"id":"fixture0001","title":"First"}]}
JSON
    ;;
  *--no-playlist*) echo '{"title":"Track","url":"http://127.0.0.1:9/stream.mp4"}' ;;
  *) exit 3 ;;
esac"#,
    );
    let (session, engine) = fake_session();
    configure_fake(&session, fake);
    let list = "https://music.youtube.com/playlist?list=PLfixture0001&si=discard";
    let first = "https://www.youtube.com/watch?v=fixture0001";
    let second = "https://www.youtube.com/watch?v=fixture0002";
    let third = "https://www.youtube.com/watch?v=fixture0003";
    assert!(matches!(
        session.dispatch(&open_url_cmd(list)),
        DispatchResult::Accepted { .. }
    ));
    let check_open = |count: usize, index: usize, expected: &str| {
        assert!(wait_for(|| lock(&engine.resolved_opens).len() == count));
        assert_eq!(
            lock(&engine.resolved_opens)[count - 1].0.original_url,
            expected
        );
        let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
            panic!("expected playlist");
        };
        assert_eq!(playlist.current_index, Some(index));
        assert_eq!(
            playlist
                .items
                .iter()
                .map(|item| item.source.location.as_str())
                .collect::<Vec<_>>(),
            [first, second, third, first]
        );
        assert_eq!(playlist.items[1].title, "Second");
        assert_eq!(
            playlist.original_url.as_deref(),
            Some("https://www.youtube.com/playlist?list=PLfixture0001")
        );
        assert_eq!(session.snapshot().source.unwrap().location, expected);
    };
    check_open(1, 0, first);
    let calls = || fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert_eq!(
        calls().lines().count(),
        2,
        "flat lookup and first track only"
    );
    assert!(!calls().contains("si="));
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Next {},
    });
    check_open(2, 1, second);
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Previous {},
    });
    check_open(3, 0, first);
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Jump { index: 2 },
    });
    check_open(4, 2, third);
    assert_eq!(calls().matches("/playlist?").count(), 1);
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Remove { index: 0 },
    });
    let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
        panic!("expected edited playlist");
    };
    assert_eq!(playlist.items.len(), 3);
    assert!(playlist.original_url.is_some());
    session.dispatch(&Command::Close {});
    let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
        panic!("expected closed playlist");
    };
    assert_eq!(playlist.original_url, None);
}

const PAGE: &str = "https://music.youtube.com/playlist?list=PLfixture0001&si=discard";

#[test]
fn playlist_cancel_applies_to_both_flat_lookup_and_first_video() {
    for block_flat in [true, false] {
        let tmp = TestDir::new();
        let fake = write_fake_yt_dlp(
            tmp.path(),
            r#"
case "$*" in
  *--flat-playlist*)
    if [ ! -f "$0.block" ]; then
      echo '{"entries":[{"id":"fixture0001","title":"Queued song"}]}'
      exit 0
    fi ;;
esac
echo "$$" > "$0.pid"
exec sleep 600"#,
        );
        if block_flat {
            fs::write(tmp.path().join("fake-yt-dlp.block"), "").unwrap();
        }
        let (session, engine) = fake_session();
        configure_fake(&session, fake);
        let DispatchResult::Accepted { request_id } = session.dispatch(&open_url_cmd(PAGE)) else {
            panic!("playlist open should be accepted");
        };
        let pid_file = tmp.path().join("fake-yt-dlp.pid");
        let read_pid = || {
            fs::read_to_string(&pid_file)
                .ok()?
                .trim()
                .parse::<libc::pid_t>()
                .ok()
        };
        assert!(wait_for(|| read_pid().is_some()));
        let pid = read_pid().unwrap();
        assert!(pid > 1);
        let current = session.snapshot().source.unwrap().location;
        assert_eq!(current.contains("/playlist?"), block_flat);
        assert!(!current.contains("si="));
        if !block_flat {
            assert_eq!(session.snapshot().title.as_deref(), Some("Queued song"));
            let QueryResult::QueueView { view } = session.query(&Query::QueueView {}) else {
                panic!("expected queue");
            };
            assert_eq!(view.rows[0].title, "Queued song");
        }
        let cancel = Command::CancelUrlOpen { request_id };
        assert!(matches!(
            session.dispatch(&cancel),
            DispatchResult::Accepted { .. }
        ));
        assert!(wait_for(|| {
            // SAFETY: signal zero only checks a positive fixture process id.
            let result = unsafe { libc::kill(pid, 0) };
            result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        }));
        assert_eq!(session.snapshot().status, Status::Idle);
        let next = "https://example.com/next.mp4";
        session.dispatch(&open_url_cmd(next));
        assert_eq!(session.dispatch(&cancel), DispatchResult::NoOp {});
        assert_eq!(session.snapshot().source.unwrap().location, next);
        assert!(lock(&engine.resolved_opens).is_empty());
    }
}

#[test]
fn playlist_skips_stale_unavailable_entry_and_advances_at_eof() {
    check_playlist_eof(PlaylistAction::Open {
        sources: vec![MediaSource::from_item(&PlaylistItem::Url(PAGE.to_owned()))],
        subtitles: Vec::new(),
    });
}

#[test]
fn open_title_skips_stale_unavailable_entry_and_advances_at_eof() {
    check_playlist_eof(PlaylistAction::OpenTitle {
        source: MediaSource::from_item(&PlaylistItem::Url(PAGE.to_owned())),
        resume_from: None,
    });
}

fn check_playlist_eof(action: PlaylistAction) {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"
case "$*" in
  *--flat-playlist*) echo '{"entries":[{"id":"fixture0001"},{"id":"fixture0002"},{"id":"fixture0003","title":"Last"}]}' ;;
  *fixture0001*) echo 'ERROR: Video unavailable' >&2; exit 1 ;;
  *) echo '{"title":"Song","url":"http://127.0.0.1:9/item.mp4"}' ;;
esac"#,
    );
    let (session, engine) = fake_session();
    configure_fake(&session, fake);
    session.dispatch(&Command::Playlist { action });
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    let first = "https://www.youtube.com/watch?v=fixture0002";
    assert_eq!(lock(&engine.resolved_opens)[0].0.original_url, first);
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    let QueryResult::QueueView { view } = session.query(&Query::QueueView {}) else {
        panic!("expected queue");
    };
    assert_eq!(view.rows.len(), 2);
    assert_eq!(view.current_index, Some(0));
    assert_eq!(view.rows[1].title, "Last");
    let QueryResult::History {
        result: HistoryQueryResult::WelcomeShelf { entries, .. },
    } = session.query(&Query::History {
        query: HistoryQuery::WelcomeShelf {
            limit: 5,
            utc_offset_seconds: 0,
        },
    })
    else {
        panic!("expected history");
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].source.location, first);
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
    assert_eq!(
        lock(&engine.resolved_opens)[1].0.original_url,
        "https://www.youtube.com/watch?v=fixture0003"
    );
}

#[test]
fn empty_playlist_fails_cleanly_and_a_watch_link_with_list_still_plays_one_video() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"
case "$*" in
  *--flat-playlist*) echo '{"entries":[null,{"id":"fixture0001","availability":"private"}]}' ;;
  *--no-playlist*) echo '{"title":"Single","url":"http://127.0.0.1:9/item.mp4"}' ;;
  *) exit 1 ;;
esac"#,
    );
    let (session, engine) = fake_session();
    configure_fake(&session, fake);
    session.dispatch(&open_url_cmd(PAGE));
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    let QueryResult::StatusSurface {
        surface: StatusSurface::Failed { card },
    } = session.query(&Query::StatusSurface {})
    else {
        panic!("expected failed playlist");
    };
    assert_eq!(card.title, "No playable playlist entries");
    assert!(!card.detail.contains("si="));
    assert!(lock(&engine.resolved_opens).is_empty());
    let video = "https://music.youtube.com/watch?v=fixture0001&list=PLfixture0001";
    session.dispatch(&open_url_cmd(video));
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    assert_eq!(lock(&engine.resolved_opens)[0].0.original_url, video);
    let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
        panic!("expected playlist");
    };
    assert_eq!(playlist.items.len(), 1);
    assert_eq!(playlist.items[0].source.location, video);
}

#[test]
fn queued_items_follow_the_expanded_tracks_and_truncation_is_visible() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"
case "$*" in
  *--flat-playlist*)
    while [ ! -f "$0.release" ]; do sleep 0.02; done
    echo '{"playlist_count":999,"entries":[{"id":"fixture0001","title":"One"},{"id":"fixture0002","title":"Two"}]}' ;;
  *) echo '{"url":"http://127.0.0.1:9/item.mp4"}' ;;
esac"#,
    );
    let (session, engine) = fake_session();
    configure_fake(&session, fake);
    session.dispatch(&open_url_cmd(PAGE));
    let last = MediaSource::from_item(&PlaylistItem::Url(
        "https://example.com/last.mp4".to_owned(),
    ));
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Queue {
                sources: vec![last.clone()],
                mode: QueueMode::Append,
            }
        }),
        DispatchResult::Applied {}
    );
    fs::write(tmp.path().join("fake-yt-dlp.release"), "").unwrap();
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    let QueryResult::Playlist { playlist } = session.query(&Query::Playlist {}) else {
        panic!("expected playlist");
    };
    assert_eq!(playlist.current_index, Some(0));
    assert_eq!(playlist.items.len(), 3);
    assert_eq!(playlist.items[2].source, last);
    assert!(session.drain_events().iter().any(|event| matches!(
        event, Event::Notice { text } if text.contains("first 500 playlist entries")
    )));
}

#[test]
fn playlist_metadata_timeout_never_falls_back_to_playing_the_page() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(tmp.path(), "exec sleep 30");
    let (session, engine) = fake_session();
    session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(fake),
        timeout_ms: Some(100),
    });
    session.dispatch(&open_url_cmd(PAGE));
    assert!(wait_for(|| session.snapshot().status == Status::Ended));
    let QueryResult::StatusSurface {
        surface: StatusSurface::Failed { card },
    } = session.query(&Query::StatusSurface {})
    else {
        panic!("expected failed playlist");
    };
    assert_eq!(card.title, "Playlist lookup timed out");
    assert!(lock(&engine.resolved_opens).is_empty());
    assert!(engine.forwarded().is_empty());
}

#[test]
fn queue_prefetch_starts_for_the_next_track_while_the_current_one_plays() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"
case "$*" in
  *--flat-playlist*) echo '{"entries":[{"id":"aaaaaaaaaa1"},{"id":"aaaaaaaaaa2"}]}' ;;
  *--no-playlist*) echo '{"title":"Track","url":"http://127.0.0.1:9/stream.mp4"}' ;;
  *) exit 1 ;;
esac"#,
    );
    let (session, engine) = fake_session();
    configure_fake(&session, fake);
    let second = "https://www.youtube.com/watch?v=aaaaaaaaaa2";
    session.dispatch(&open_url_cmd(PAGE));
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    loaded(&engine, 120.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    assert!(
        wait_for(|| session.test_prefetching_url(second)),
        "the next watch URL should prefetch during playback"
    );
}

#[test]
fn jump_while_prefetching_retargets_the_upcoming_resolve() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"
case "$*" in
  *--flat-playlist*)
    echo '{"entries":[{"id":"aaaaaaaaaa1"},{"id":"aaaaaaaaaa2"},{"id":"aaaaaaaaaa3"}]}' ;;
  *--no-playlist*) echo '{"title":"Track","url":"http://127.0.0.1:9/stream.mp4"}' ;;
  *) exit 1 ;;
esac"#,
    );
    let (session, engine) = fake_session();
    configure_fake(&session, fake);
    let second = "https://www.youtube.com/watch?v=aaaaaaaaaa2";
    let third = "https://www.youtube.com/watch?v=aaaaaaaaaa3";
    session.dispatch(&open_url_cmd(PAGE));
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    loaded(&engine, 120.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    assert!(wait_for(|| session.test_prefetching_url(second)));
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Jump { index: 2 },
    });
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
    assert!(
        wait_for(|| !session.test_prefetching_url(second)),
        "stale prefetch for the skipped entry must be cancelled"
    );
    assert_eq!(session.snapshot().source.unwrap().location, third);
    assert!(
        !session.test_prefetching_url(third),
        "last item has no follow-up prefetch"
    );
}

#[test]
fn manual_next_adopts_the_queue_prefetch_instead_of_starting_a_second_resolve() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> calls
case "$*" in
  *--flat-playlist*) echo '{"entries":[{"id":"aaaaaaaaaa1"},{"id":"aaaaaaaaaa2"}]}' ;;
  *aaaaaaaaaa2*)
    while [ ! -f release ]; do sleep 0.02; done
    echo '{"title":"Second","url":"http://127.0.0.1:9/second.mp4"}' ;;
  *--no-playlist*) echo '{"title":"First","url":"http://127.0.0.1:9/first.mp4"}' ;;
  *) exit 1 ;;
esac"#,
    );
    let (session, engine) = fake_session();
    configure_fake(&session, fake);
    let calls = tmp.path().join("calls");
    session.dispatch(&open_url_cmd(PAGE));
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    loaded(&engine, 120.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    assert!(wait_for(
        || calls.is_file() && fs::read_to_string(&calls).unwrap().contains("aaaaaaaaaa2")
    ));
    fs::write(tmp.path().join("release"), "").unwrap();
    assert!(wait_for(|| session.test_queue_prefetch_ready()));
    let resolves_before = fs::read_to_string(&calls).unwrap().lines().count();
    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Next {},
    });
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
    let resolves_after = fs::read_to_string(&calls).unwrap().lines().count();
    assert_eq!(
        resolves_after, resolves_before,
        "Next should adopt the resolved queue prefetch"
    );
}

#[test]
fn single_watch_link_with_list_does_not_prefetch_another_track() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"
case "$*" in
  *--no-playlist*) echo '{"title":"Single","url":"http://127.0.0.1:9/item.mp4"}' ;;
  *) exit 1 ;;
esac"#,
    );
    let (session, engine) = fake_session();
    configure_fake(&session, fake);
    let video = "https://music.youtube.com/watch?v=fixture0001&list=PLfixture0001";
    session.dispatch(&open_url_cmd(video));
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    loaded(&engine, 120.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    assert!(!session.test_prefetching_url("https://www.youtube.com/watch?v=aaaaaaaaaa2"));
}

#[test]
fn open_url_dialog_prefetch_survives_queue_prefetch_ticks_and_edits() {
    let tmp = TestDir::new();
    let fake = write_fake_yt_dlp(
        tmp.path(),
        r#"
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> calls
case "$*" in
  *--flat-playlist*) echo '{"entries":[{"id":"aaaaaaaaaa1"},{"id":"aaaaaaaaaa2"}]}' ;;
  *dddddddddd1*)
    while [ ! -f release ]; do sleep 0.02; done
    echo '{"title":"Dialog","url":"http://127.0.0.1:9/dialog.mp4"}' ;;
  *--no-playlist*) echo '{"title":"Track","url":"http://127.0.0.1:9/stream.mp4"}' ;;
  *) exit 1 ;;
esac"#,
    );
    let _release = ReleaseFile(tmp.path().join("release"));
    let (session, engine) = fake_session();
    configure_fake(&session, fake);
    let second = "https://www.youtube.com/watch?v=aaaaaaaaaa2";
    let third = "https://www.youtube.com/watch?v=aaaaaaaaaa3";
    let dialog = "https://www.youtube.com/watch?v=dddddddddd1";
    session.dispatch(&open_url_cmd(PAGE));
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    loaded(&engine, 120.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    assert!(wait_for(|| session.test_prefetching_url(second)));

    // The dialog starts its own speculative resolve while the queue plays.
    assert_eq!(
        session.dispatch(&Command::PrefetchUrl {
            url: Some(dialog.to_owned())
        }),
        DispatchResult::Applied {}
    );
    assert_eq!(session.test_dialog_prefetch_url().as_deref(), Some(dialog));
    assert!(
        session.test_prefetching_url(second),
        "the dialog's prefetch must not evict the queue's"
    );

    // The extractor is a process of its own: let it start before counting its runs.
    let dialog_runs = || {
        let calls = fs::read_to_string(tmp.path().join("calls")).unwrap();
        calls.matches("dddddddddd1").count()
    };
    assert!(wait_for(|| dialog_runs() > 0));

    // Periodic observations re-sync the queue prefetch: the dialog's stays.
    for _ in 0..10 {
        let _ = session.snapshot();
        let _ = session.query(&Query::Playlist {});
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(session.test_dialog_prefetch_url().as_deref(), Some(dialog));

    // A queue edit retargets the queue's prefetch only.
    assert_eq!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Queue {
                sources: vec![MediaSource {
                    kind: SourceKind::Url,
                    location: third.to_owned(),
                    path_bytes: None,
                }],
                mode: crate::protocol::QueueMode::PlayNext,
            },
        }),
        DispatchResult::Applied {}
    );
    assert!(wait_for(|| session.test_prefetching_url(third)));
    assert_eq!(
        session.test_dialog_prefetch_url().as_deref(),
        Some(dialog),
        "queue commands must not cancel the dialog's prefetch"
    );
    assert_eq!(
        dialog_runs(),
        1,
        "the dialog's resolve ran once, never restarted by queue ticks"
    );

    // Cancelling the dialog leaves the queue's prefetch alone.
    session.dispatch(&Command::PrefetchUrl { url: None });
    assert_eq!(session.test_dialog_prefetch_url(), None);
    assert!(session.test_prefetching_url(third));
}

/// Lets a blocked fake `yt-dlp` finish when the test ends, pass or fail.
struct ReleaseFile(PathBuf);

impl Drop for ReleaseFile {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, "");
    }
}

fn kept_in_history(session: &Session) -> Vec<String> {
    let QueryResult::History {
        result: HistoryQueryResult::WelcomeShelf { entries, .. },
    } = session.query(&Query::History {
        query: HistoryQuery::WelcomeShelf {
            limit: 5,
            utc_offset_seconds: 0,
        },
    })
    else {
        panic!("expected history");
    };
    entries
        .into_iter()
        .map(|entry| entry.source.location)
        .collect()
}

/// The page is read only once the file `go` is there. Its first video is gone.
fn a_page_with_a_gate(root: &Path) -> String {
    write_fake_yt_dlp(
        root,
        r#"
case "$*" in
  *--flat-playlist*)
    while [ ! -f "$(dirname "$0")/go" ]; do sleep 0.02; done
    echo '{"entries":[{"id":"fixture0001"},{"id":"fixture0002"}]}' ;;
  *fixture0001*) echo 'ERROR: Video unavailable' >&2; exit 1 ;;
  *) echo '{"title":"Song","url":"http://127.0.0.1:9/item.mp4"}' ;;
esac"#,
    )
}

#[test]
fn a_page_chosen_in_a_private_session_leaves_no_trace_when_its_video_starts_after_it() {
    let tmp = TestDir::new();
    let (session, engine) = fake_session();
    configure_fake(&session, a_page_with_a_gate(tmp.path()));
    let set_private = |enabled| {
        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled },
        })
    };
    set_private(true);
    session.dispatch(&open_url_cmd(PAGE));
    set_private(false);
    fs::write(tmp.path().join("go"), "").unwrap();
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    assert!(kept_in_history(&session).is_empty());
}

#[test]
fn a_removed_video_stays_out_when_a_queue_comes_to_the_page_that_begins_with_it() {
    let tmp = TestDir::new();
    fs::write(tmp.path().join("go"), "").unwrap();
    let (session, engine) = fake_session();
    configure_fake(&session, a_page_with_a_gate(tmp.path()));
    let video = "https://www.youtube.com/watch?v=fixture0002";
    let before = "https://example.com/before.mp4";
    session.dispatch(&open_url_cmd(video));
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 1));
    loaded(&engine, 180.0);
    assert!(wait_for(|| kept_in_history(&session) == [video]));
    let source = |url: &str| MediaSource::from_item(&PlaylistItem::Url(url.to_owned()));
    session.dispatch(&Command::History {
        action: HistoryAction::Remove {
            source: source(video),
        },
    });
    assert!(kept_in_history(&session).is_empty());

    session.dispatch(&Command::Playlist {
        action: PlaylistAction::Open {
            sources: vec![source(before), source(PAGE)],
            subtitles: Vec::new(),
        },
    });
    loaded(&engine, 180.0);
    assert!(wait_for(|| kept_in_history(&session) == [before]));
    engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 2));
    assert_eq!(lock(&engine.resolved_opens)[1].0.original_url, video);
    loaded(&engine, 180.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    assert_eq!(kept_in_history(&session), [before]);

    session.dispatch(&open_url_cmd(video));
    assert!(wait_for(|| lock(&engine.resolved_opens).len() == 3));
    loaded(&engine, 180.0);
    assert!(wait_for(
        || kept_in_history(&session).contains(&video.to_owned())
    ));
}

/// #1641: the first row is refused at once, and the queue is there all the same.
#[test]
fn the_rest_of_a_queue_whose_first_row_is_refused_is_as_private_as_its_session() {
    for private in [true, false] {
        let (session, engine) = fake_session();
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Missing,
            executable: None,
            timeout_ms: None,
        });
        let set_private = |enabled| {
            session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled },
            })
        };
        let film = "https://example.com/film.mp4";
        let next = "https://example.com/next.mp4";
        // What was in front left the flag of the other kind.
        set_private(true);
        session.dispatch(&open_url_cmd("https://example.com/before.mp4"));
        if private {
            session.dispatch(&Command::Close {});
        } else {
            set_private(false);
        }
        let refused = "https://www.youtube.com/watch?v=fixture0001";
        let sources = [refused, film, next];
        let result = session.dispatch(&Command::Playlist {
            action: PlaylistAction::Open {
                sources: sources
                    .map(|url| MediaSource::from_item(&PlaylistItem::Url(url.to_owned())))
                    .to_vec(),
                subtitles: Vec::new(),
            },
        });
        assert!(
            matches!(result, DispatchResult::Failed { .. }),
            "{result:?}"
        );
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Next {},
        });
        loaded(&engine, 180.0);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        set_private(false);
        engine.publish(|_| {}, vec![ended(EndFileReason::Eof)]);
        assert!(wait_for(|| {
            session
                .snapshot()
                .source
                .is_some_and(|source| source.location == next)
        }));
        loaded(&engine, 180.0);
        assert!(wait_for(|| session.snapshot().status == Status::Playing));
        let kept = kept_in_history(&session);
        assert_eq!(kept.contains(&next.to_owned()), !private, "{kept:?}");
        assert_eq!(kept.contains(&film.to_owned()), !private, "{kept:?}");
    }
}
