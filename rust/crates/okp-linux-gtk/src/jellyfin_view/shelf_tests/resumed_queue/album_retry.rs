//! The Music page and the Library read the same list of albums, and the client keeps one place in
//! it (#1628).

use super::*;

const ALBUMS: usize = 100;

fn many_albums() -> Server {
    let server = two_films_and_an_album();
    server.host.more_albums.store(ALBUMS, Ordering::SeqCst);
    server
}

impl Player {
    fn albums_listed(&self) -> usize {
        let model = self.library.model.borrow();
        let entries = &model.path.last().expect("a folder is open").entries;
        let ids: HashSet<_> = entries.iter().map(|row| row["id"].to_string()).collect();
        assert_eq!(ids.len(), entries.len(), "one of them twice");
        entries.len()
    }

    fn albums_on_page(&self) -> usize {
        self.library.model.borrow().music_albums.len()
    }

    fn load_more_albums(&self) {
        self.library.load_more();
        self.settle();
        assert!(
            !self.library.status.is_visible(),
            "{}",
            self.library.status.text()
        );
        assert!(self.library.more_button.is_sensitive());
    }

    /// `seconds` after the last failure, one poll of the engine.
    fn later(&self, seconds: u64) {
        let then = Instant::now().checked_sub(Duration::from_secs(seconds));
        let library = &self.library;
        library
            .albums_failed
            .set(library.albums_failed.get().and(then));
        library
            .policy_failed
            .set(library.policy_failed.get().and(then));
        self.poll();
    }
}

fn asked(server: &Server, what: &str) -> usize {
    let lines = server.host.lines.lock().unwrap();
    lines.iter().filter(|line| line.contains(what)).count()
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn load_more_goes_on_while_the_music_page_reads_the_same_albums() {
    on_gtk_thread(|| {
        let server = many_albums();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        assert_eq!(player.albums_on_page(), ALBUMS);
        // The page reads them again, and the viewer opens the library of music meanwhile.
        player.library.model.borrow_mut().music_albums.clear();
        player.library.fetch_music_albums_for_shell();
        player.library.open_root(MUSIC);
        player.settle();
        assert_eq!(player.albums_listed(), 36);
        player.load_more_albums();
        assert_eq!(player.albums_listed(), 72);
        // The page gets the rest later, which moves the place again.
        player.later(31);
        player.library.fetch_music_albums_for_shell();
        player.settle();
        assert_eq!(player.albums_on_page(), ALBUMS);
        player.load_more_albums();
        assert_eq!(player.albums_listed(), ALBUMS);
        assert!(player.library.model.borrow().path[0].next.is_none());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_page_of_albums_that_never_comes_is_asked_for_less_and_less_and_then_not_at_all() {
    on_gtk_thread(|| {
        let server = many_albums();
        server.host.bad_page.store(72, Ordering::SeqCst);
        server.host.bad_status.store(500, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        assert_eq!(player.albums_on_page(), 72);
        let page = "startIndex=72";
        assert_eq!(asked(&server, page), 1);
        player.later(29);
        assert_eq!(asked(&server, page), 1);
        player.later(31);
        assert_eq!(asked(&server, page), 2);
        player.later(31);
        assert_eq!(asked(&server, page), 2, "the pause grows");
        player.later(61);
        assert_eq!(asked(&server, page), 3);
        for _ in 0..20 {
            player.later(3000);
        }
        let last = asked(&server, page);
        assert!(last <= 6, "{last}");

        // The folder in the Library is not touched by it.
        player.library.open_root(MUSIC);
        player.settle();
        player.load_more_albums();
        assert_eq!(player.albums_listed(), 72);

        // The server is well again, and the viewer opens the Library.
        server.host.bad_status.store(0, Ordering::SeqCst);
        player.library.shown();
        player.later(31);
        assert_eq!(player.albums_on_page(), ALBUMS);
        player.load_more_albums();
        assert_eq!(player.albums_listed(), ALBUMS);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_refused_page_of_albums_asks_for_the_policy_and_the_open_folder_goes_on() {
    on_gtk_thread(|| {
        let server = many_albums();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.open_root(MUSIC);
        player.settle();
        let policies = || asked(&server, "/UserViews");
        assert_eq!(policies(), 1);
        server.host.bad_page.store(72, Ordering::SeqCst);
        server.host.bad_status.store(403, Ordering::SeqCst);
        player.library.fetch_music_albums_for_shell();
        player.settle();
        // Once, as a permission that has just changed on the server.
        server.host.bad_status.store(0, Ordering::SeqCst);
        player.poll();
        assert_eq!(
            policies(),
            2,
            "at once: the client gives no folder without it"
        );
        assert_eq!(player.albums_on_page(), ALBUMS);
        player.load_more_albums();
        assert_eq!(player.albums_listed(), 72);
        player.load_more_albums();
        assert_eq!(player.albums_listed(), ALBUMS);

        // For good: that ends as well.
        server.host.bad_status.store(403, Ordering::SeqCst);
        player.library.fetch_music_albums_for_shell();
        player.settle();
        for _ in 0..20 {
            player.later(3000);
        }
        let last = policies();
        assert!((3..=8).contains(&last), "{last}");
    });
}

fn view(id: &str, name: &str, kind: &str) -> Value {
    json!({"Id":id,"Name":name,"Type":"CollectionFolder","CollectionType":kind,"IsFolder":true})
}

/// One library of music answers, and the other one never does.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_that_answers_does_not_make_the_other_one_ask_for_ever() {
    on_gtk_thread(|| {
        const OTHER_MUSIC: &str = "00000000000000000000000000000907";
        for status in [403, 500] {
            let server = two_films_and_an_album();
            *server.host.more_views.lock().unwrap() = vec![
                view(MUSIC, "Music", "music"),
                view(OTHER_MUSIC, "More Music", "music"),
            ];
            OTHER_MUSIC.clone_into(&mut server.host.bad_parent.lock().unwrap());
            server.host.bad_status.store(status, Ordering::SeqCst);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            for _ in 0..20 {
                player.poll();
            }
            let soon = asked(&server, OTHER_MUSIC);
            assert!(soon <= 2, "{status}: {soon}");
            for _ in 0..20 {
                player.later(3000);
            }
            let last = asked(&server, OTHER_MUSIC);
            assert!(last <= 6, "{status}: {last}");
            assert_eq!(player.albums_on_page(), 1);

            // The viewer opens the Music page, and the server is well by then.
            server.host.bad_status.store(0, Ordering::SeqCst);
            player.library.look_again();
            player.later(31);
            assert!(asked(&server, OTHER_MUSIC) > last, "{status}");
            assert!(player.library.albums_failed.get().is_none());
        }
    });
}

/// The viewer is inside a show as the albums are refused. The policy is asked for again, and the
/// folders on screen still open.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_inside_a_library_goes_on_after_the_policy_was_asked_for_again() {
    on_gtk_thread(|| {
        const SHOWS: &str = "00000000000000000000000000000908";
        const SHOW: &str = "00000000000000000000000000000909";
        let server = many_albums();
        *server.host.more_views.lock().unwrap() = vec![
            view(MUSIC, "Music", "music"),
            view(SHOWS, "Shows", "tvshows"),
        ];
        let season = |n| json!({"Id":format!("000000000000000000000000000b{n:04}"),"Name":format!("Season {n}"),"Type":"Season","IsFolder":true});
        let show = json!({"Id":SHOW,"Name":"A Show","Type":"Series","IsFolder":true});
        let seasons = (0..80).map(season).collect();
        *server.host.folders.lock().unwrap() =
            HashMap::from([(SHOWS.to_owned(), vec![show]), (SHOW.to_owned(), seasons)]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.open_root(SHOWS);
        player.settle();
        let entry = player.library.model.borrow().path[0].entries[0].clone();
        player.library.open_folder(&entry);
        player.settle();
        player.load_more_albums();
        assert_eq!(player.albums_listed(), 72);

        for lost in [false, true] {
            server.host.bad_status.store(403, Ordering::SeqCst);
            player.library.look_again();
            player.library.fetch_music_albums_for_shell();
            player.settle();
            server.host.bad_status.store(0, Ordering::SeqCst);
            if lost {
                // The first question for the policy fails, and a later one gets through.
                server.host.away.store(true, Ordering::SeqCst);
                player.poll();
                server.host.away.store(false, Ordering::SeqCst);
                assert!(player.library.policy_owed.get());
                player.later(3000);
            } else {
                player.poll();
            }
            assert!(!player.library.policy_owed.get());
            assert_eq!(player.library.model.borrow().path.len(), 2, "{lost}");
            // A season on screen opens, and the way back leads to the show.
            let season = player.library.model.borrow().path[1].entries[50].clone();
            player.library.open_folder(&season);
            player.settle();
            let text = player.library.status.text();
            assert!(!text.contains("Jellyfin request"), "{lost}: {text}");
            player.library.back();
            player.settle();
        }
        player.load_more_albums();
        assert_eq!(player.albums_listed(), 80);
    });
}

/// The viewer opens the folder that is refused, and not the Music page.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_that_is_refused_to_the_viewer_brings_the_policy_as_well() {
    on_gtk_thread(|| {
        let server = many_albums();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        for again in [1, 2, 3] {
            server.host.bad_status.store(403, Ordering::SeqCst);
            player.library.open_root(MUSIC);
            player.settle();
            assert!(player.library.model.borrow().path.is_empty());
            let toasts = player.toasts.borrow().len();
            assert_eq!(toasts, again, "why it closed");
            server.host.bad_status.store(0, Ordering::SeqCst);
            player.poll();
            assert_eq!(asked(&server, "/UserViews"), 1 + again, "at once");
        }
        player.library.open_root(MUSIC);
        player.settle();
        assert_eq!(player.albums_listed(), 36);
    });
}

/// The viewer opens a library while the client has no policy, and an album was open before that.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_is_open_works_again_once_the_policy_gets_through() {
    on_gtk_thread(|| {
        for album in [false, true] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            if album {
                player.library.open_root(MUSIC);
                player.settle();
                let entry = player.library.model.borrow().path[0].entries[0].clone();
                assert_eq!(entry["id"], ALBUM);
                player.library.open_folder(&entry);
                player.settle();
            }
            server.host.away.store(true, Ordering::SeqCst);
            player.library.set_show_adult(true);
            player.settle();
            if !album {
                player.library.open_root(MUSIC);
                player.settle();
                assert_eq!(player.albums_listed(), 0);
            }
            // Away for hours: the policy is still asked for, only seldom.
            for _ in 0..10 {
                player.later(3000);
            }
            server.host.away.store(false, Ordering::SeqCst);
            player.later(3000);
            assert!(!player.library.policy_owed.get());
            assert!(!player.library.status.is_visible(), "{album}");
            if album {
                let song = player.library.model.borrow().path[1].entries[0].clone();
                player.library.play_song(&song);
                player.settle();
                assert_eq!(player.told("Check the Jellyfin"), 0);
                player.is_on_screen(&player.stream());
            } else {
                assert_eq!(player.albums_listed(), 2);
            }
        }
    });
}

/// The policy got through, and the first albums after it did not.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_albums_come_back_when_only_the_first_page_after_a_new_policy_failed() {
    on_gtk_thread(|| {
        let server = many_albums();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        server.host.bad_status.store(500, Ordering::SeqCst); // the page that starts at 0
        player.library.set_show_adult(true);
        player.settle();
        assert!(!player.library.policy_owed.get());
        assert_eq!(player.albums_on_page(), 0);
        server.host.bad_status.store(0, Ordering::SeqCst);
        player.later(31);
        assert_eq!(player.albums_on_page(), ALBUMS);
        assert_eq!(asked(&server, "/UserViews"), 2, "no other policy");
    });
}

/// The viewer opens the albums ahead of the answer to a new policy, and the Music page then reads
/// past their place.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn load_more_goes_on_after_the_music_page_went_past_the_viewer() {
    on_gtk_thread(|| {
        let server = many_albums();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.set_show_adult(true);
        player.library.open_root(MUSIC);
        player.settle();
        assert_eq!(player.albums_listed(), 36);
        assert_eq!(player.albums_on_page(), ALBUMS);
        player.load_more_albums();
        assert_eq!(player.albums_listed(), 72);
        player.load_more_albums();
        assert_eq!(player.albums_listed(), ALBUMS);
    });
}

/// A policy in a private session makes the client forget the film from before it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_pauses_through_a_private_session_keeps_its_place_when_a_folder_is_refused() {
    on_gtk_thread(|| {
        for lost in [false, true] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            let film = player.open(FILM);
            player.is_on_screen(&film);
            player.poll_at(20.0);
            if lost {
                server.host.away.store(true, Ordering::SeqCst);
                player.library.set_show_adult(true);
                player.settle();
                server.host.away.store(false, Ordering::SeqCst);
            }
            let paused = Playhead::new(Some(20.0), Some(LENGTH), false);
            player.set_private(true);
            player.library.follow_playback(Some(&film), paused, true);
            if lost {
                let long_ago = Instant::now().checked_sub(Duration::from_secs(3000));
                player.library.policy_failed.set(long_ago);
            } else {
                server.host.bad_status.store(403, Ordering::SeqCst);
                player.library.open_root(MUSIC);
                player.settle();
                server.host.bad_status.store(0, Ordering::SeqCst);
            }
            player.library.follow_playback(Some(&film), paused, true);
            player.settle();
            player.set_private(false);
            for at in [21.0, 40.0, 80.0] {
                player.poll_at(at);
            }
            assert!(!player.library.policy_owed.get(), "{lost}");
            assert!(!player.library.albums_denied.get(), "{lost}");
            assert_eq!(player.told("Your place in this film"), 0, "{lost}");
            player.open_local("other.mkv");
            player.poll();
            player.continues(&[(FILM, 80)]);
        }
    });
}

/// After a new policy the folders are listed as far as the viewer has read, also when they open
/// one of them meanwhile.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_that_is_opened_while_the_way_to_it_is_listed_again_opens() {
    on_gtk_thread(|| {
        const SHOWS: &str = "00000000000000000000000000000908";
        let show = |n: usize| format!("000000000000000000000000000c{n:04}");
        let server = many_albums();
        *server.host.more_views.lock().unwrap() = vec![
            view(MUSIC, "Music", "music"),
            view(SHOWS, "Shows", "tvshows"),
        ];
        let shows = (0..180)
            .map(|n| json!({"Id":show(n),"Name":format!("Show {n}"),"Type":"Series","IsFolder":true}))
            .collect();
        let season = json!({"Id":"000000000000000000000000000b0001","Name":"Season 1","Type":"Season","IsFolder":true});
        *server.host.folders.lock().unwrap() = HashMap::from([
            (SHOWS.to_owned(), shows),
            (show(1), vec![season.clone()]),
            (show(100), vec![season]),
        ]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.open_root(SHOWS);
        player.settle();
        for _ in 0..2 {
            player.load_more_albums();
        }
        assert_eq!(player.albums_listed(), 108);
        let row = |n: usize| player.library.model.borrow().path[0].entries[n].clone();
        let pages = || {
            let lines = server.host.lines.lock().unwrap();
            let of_shows = |line: &&String| line.contains(&format!("parentId={SHOWS}"));
            lines.iter().filter(of_shows).count()
        };

        // A policy that is asked for once more, and a show of the third page.
        let refuse = || {
            server.host.bad_status.store(403, Ordering::SeqCst);
            player.library.look_again();
            player.library.fetch_music_albums_for_shell();
            player.settle();
            server.host.bad_status.store(0, Ordering::SeqCst);
        };
        refuse();
        let (late, before) = (row(100), pages());
        crate::playlist_ops::refresh_history(&player.state);
        player.until("the first page is asked for", || pages() > before);
        player.library.open_folder(&late);
        player.settle();
        let text = player.library.status.text();
        assert!(!player.library.status.is_visible(), "{text}");
        assert_eq!(player.albums_listed(), 1);

        // And one of the first page: the rest of the library is not read for it.
        player.library.back();
        player.settle();
        player.library.open_folder(&row(1));
        player.settle();
        refuse();
        let before = pages();
        player.poll();
        assert_eq!(pages() - before, 3, "as far as the viewer has read");
        assert_eq!(player.albums_listed(), 1);
    });
}

/// A policy is due for the film as the viewer asks for more of a folder.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_policy_waits_for_the_page_that_the_viewer_asked_for() {
    on_gtk_thread(|| {
        let server = many_albums();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.poll_at(20.0);
        player.library.open_root(MUSIC);
        player.settle();
        server.host.away.store(true, Ordering::SeqCst);
        player.library.set_show_adult(true);
        player.settle();
        server.host.away.store(false, Ordering::SeqCst);
        assert!(player.library.policy_owed.get());
        let long_ago = Instant::now().checked_sub(Duration::from_secs(3000));
        player.library.policy_failed.set(long_ago);
        player.library.load_more();
        player.poll_at(21.0);
        player.poll_at(22.0);
        assert!(!player.library.policy_owed.get(), "it is sent after that");
        assert!(player.library.more_button.is_sensitive(), "still loading");
        assert_eq!(player.albums_listed(), 36);
        player.load_more_albums();
        assert_eq!(player.albums_listed(), 72);
    });
}
