//! The content switch: in Settings (#1626), on the Music page (#1628), and what a policy that is
//! due must leave alone (#1618).

use super::*;

/// #1626: the switch in Settings, there and back.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_content_switch_in_settings_goes_on_and_off() {
    on_gtk_thread(|| {
        for plays in ["nothing", "a film", "a film of the last start", "a song"] {
            let server = two_films_and_an_album();
            server.change(FILM, |item| *item = reported(item.clone(), 60.0));
            let folder = tempfile::tempdir().unwrap();
            let player = if plays == "a film of the last start" {
                Player::returned(&server, folder.path()).0
            } else {
                let player = Player::plain_start(folder.path());
                player.sign_in(&server);
                player
            };
            if plays == "a film" {
                let film = player.open(FILM);
                player.is_on_screen(&film);
            } else if plays == "a song" {
                player.play_album();
            }
            let toast = Rc::new(crate::StatusToast::new());
            let page =
                crate::settings_pages::settings_jellyfin_section(Rc::clone(&player.state), toast);
            let switch =
                crate::tests::descendants_with_class(page.upcast_ref(), "okp-settings-switch")
                    .into_iter()
                    .find_map(|widget| widget.downcast::<gtk::Button>().ok())
                    .expect("the switch");
            for on in [true, false, true, false] {
                switch.emit_clicked();
                assert_eq!(player.library.show_adult(), on, "{plays}");
                assert_eq!(switch.has_css_class("is-active"), on, "{plays}");
                player.settle();
            }
        }
    });
}

/// The titles of every list of albums that the Music page was given.
type Given = Rc<RefCell<Vec<Vec<String>>>>;

/// The Music page over the library of `player`.
fn music_page(player: &Player) -> (Rc<crate::music_view::MusicSurface>, Given) {
    let window = gtk::ApplicationWindow::builder().build();
    let music = crate::music_view::MusicSurface::new(&window, Rc::clone(&player.state));
    music.set_library(&player.library);
    let given = Given::default();
    let (page, lists) = (Rc::clone(&music), Rc::clone(&given));
    player
        .library
        .set_on_music_albums(Rc::new(move |albums, textures| {
            let titles = albums.iter().map(|album| album.title.clone()).collect();
            lists.borrow_mut().push(titles);
            page.set_remote_albums(albums.to_vec(), textures.clone());
        }));
    (music, given)
}

fn found(music: &crate::music_view::MusicSurface) -> Vec<String> {
    let found = music.search_albums("Album", 10);
    found.into_iter().map(|album| album.title).collect()
}

/// #1628
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_music_page_lists_and_plays_what_the_content_policy_allows() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        let (music, given) = music_page(&player);
        player.sign_in(&server);
        assert_eq!(found(&music), ["An Album"]);
        assert!(music.shows_jellyfin());
        let play = || {
            let album = {
                let model = player.library.model.borrow();
                let mut albums = model.music_albums.iter();
                albums.find(|album| album.id == ALBUM).cloned().unwrap()
            };
            music.play_remote_album(&album, 0, false, false);
            player.settle();
            player.is_on_screen(&player.stream());
        };
        play(); // the page has read its songs

        player.library.set_show_adult(true);
        player.settle();
        assert_eq!(found(&music).len(), 2);
        assert!(music.shows_jellyfin());
        play();

        // An answer to the old policy is on its way as the switch is turned off.
        player.library.fetch_music_albums_for_shell();
        given.borrow_mut().clear();
        player.library.set_show_adult(false);
        assert!(found(&music).is_empty(), "at once");
        player.settle();
        assert_eq!(found(&music), ["An Album"]);
        for titles in given.borrow().iter() {
            assert!(!titles.contains(&"Another Album".to_owned()), "{titles:?}");
        }
        assert!(music.shows_jellyfin());
        play();
        assert_eq!(player.told("Check the Jellyfin"), 0);

        // Local is a choice, and so it stays.
        music.pick_source(false);
        player.library.set_show_adult(true);
        player.settle();
        assert_eq!(found(&music).len(), 2);
        assert!(!music.shows_jellyfin());

        // An album that the viewer opened from the command field is still open after a policy.
        let again = || {
            let user = player.library.model.borrow().user.clone().unwrap();
            player.library.apply_visibility_mode(user, false, true);
            player.settle();
        };
        music.open_album_by_id(HIDDEN);
        again();
        assert!(music.shows_jellyfin());
        assert_eq!(music.open_album().as_deref(), Some(HIDDEN));

        // The server is away: what the switch hides is hidden all the same. The rest comes later.
        let long_ago = || Instant::now().checked_sub(Duration::from_secs(31));
        server.host.away.store(true, Ordering::SeqCst);
        player.library.set_show_adult(false);
        player.settle();
        assert!(found(&music).is_empty());
        server.host.away.store(false, Ordering::SeqCst);
        player.poll();
        assert!(found(&music).is_empty(), "not at every poll");
        player.library.policy_failed.set(long_ago());
        player.poll();
        assert_eq!(found(&music), ["An Album"]);
        assert!(music.shows_jellyfin());

        // The viewer goes to Local while they are gone, and stays there.
        player.library.model.borrow_mut().music_albums.clear();
        player.library.notify_music_albums();
        music.pick_source(false);
        player.library.fetch_music_albums_for_shell();
        player.settle();
        assert_eq!(found(&music), ["An Album"]);
        assert!(!music.shows_jellyfin());
    });
}

/// #1618: a video of the last start that waits for Play needs no Jellyfin account.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_youtube_video_that_comes_back_from_the_pill_leaves_the_album_there() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let rows = a_video_waits_in(folder.path());
        let player = Player::plain_start(folder.path());
        player.the_video_waits(&rows);
        player.set_private(true);
        player.sign_in(&server);
        player.play_album();
        player.set_private(false);
        let song = player.play_album();
        player.poll();
        assert_eq!(player.lanes(), (MediaLane::Music, Some(MediaLane::Video)));
        player.return_to_film();
        player.settle();
        player.poll();
        player.settle();
        assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
        assert!(!okp_core::jellyfin::is_withdrawn_song(&song));
        player.return_to_film();
        player.settle();
        player.is_on_screen(&song);
    });
}

/// #1618: songs of the library that wait behind a local one.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn library_songs_behind_a_local_one_play_after_the_private_session() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::signed_in_private(&server, folder.path());
        player.play_album(); // the client has listed it
        player.play_song("song.wav");
        let ids = vec![SONG.to_owned()];
        player
            .library
            .queue_songs(MUSIC.to_owned(), ALBUM.to_owned(), ids, 0, true);
        player.settle();
        assert_eq!(player.state.borrow().playlist.list().len(), 2);
        player.set_private(false);
        player.poll();
        player.poll();
        assert!(player.library.private_policy.get());
        assert!(crate::playlist_ops::navigate_playlist(&player.state, 1));
        let song = player.stream();
        assert!(song.ends_with("/Music.audio"), "{song}");
        player.is_on_screen(&song);

        // A film that needs the public policy does not wait for them.
        player.open(FILM);
        assert!(!player.library.private_policy.get());
    });
}

/// The client keeps one place in the list of albums. The Music page was still reading it as the
/// viewer opened the same library, and must not move it again after that.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn load_more_goes_on_after_the_music_page_was_reading_the_same_albums() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        server.host.more_albums.store(100, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let on_page = || player.library.model.borrow().music_albums.len();
        assert_eq!(on_page(), 100);

        player.library.model.borrow_mut().music_albums.clear();
        player.library.fetch_music_albums_for_shell();
        player.until("the page has read its first albums", || on_page() == 36);
        player.library.open_root(MUSIC); // behind the second page, and ahead of the third
        player.settle();
        assert_eq!(on_page(), 72, "the client refused the third");
        let later = Instant::now().checked_sub(Duration::from_secs(3600));
        let failed = &player.library.albums_failed;
        failed.set(failed.get().and(later));
        player.poll();
        player.settle();

        for listed in [36, 72, 100] {
            let text = player.library.status.text();
            assert!(!player.library.status.is_visible(), "{listed}: {text}");
            assert_eq!(player.library.model.borrow().path[0].entries.len(), listed);
            player.library.load_more();
            player.settle();
        }
    });
}
