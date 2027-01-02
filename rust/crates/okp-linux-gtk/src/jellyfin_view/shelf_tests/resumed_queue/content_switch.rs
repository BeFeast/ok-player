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
pub(super) fn music_page(player: &Player) -> (Rc<crate::music_view::MusicSurface>, Given) {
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

pub(super) fn found(music: &crate::music_view::MusicSurface) -> Vec<String> {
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

/// A library for anyone, and one that the server labels for adults.
fn two_libraries(server: &Server) {
    let view = |id: &str, name: &str| {
        json!({"Id":id,"Name":name,"Type":"CollectionFolder","CollectionType":"movies",
            "IsFolder":true})
    };
    let mut adult = view("00000000000000000000000000000906", "Late Night");
    adult["Tags"] = json!(["Adult"]);
    *server.host.more_views.lock().unwrap() = vec![view(MOVIES, "Movies"), adult];
}

/// A film anyone may see, one for adults, and a library of each kind. Adult content is shown.
fn shown_all(server: &Server, folder: &Path) -> Player {
    server.change(OTHER, |item| item["Tags"] = json!(["Adult"]));
    let player = Player::plain_start(folder);
    player.sign_in(server);
    player.library.set_show_adult(true);
    player.settle();
    player
}

impl Player {
    pub(super) fn lists_on_home(&self) -> Vec<String> {
        let model = self.library.model.borrow();
        let mut ids: Vec<_> = model
            .home_movies
            .iter()
            .map(|movie| movie.id.clone())
            .collect();
        ids.sort();
        ids
    }

    fn lists_in_library(&self) -> Vec<String> {
        let model = self.library.model.borrow();
        let ids = model.overview.iter().filter_map(|row| row["id"].as_str());
        let mut ids: Vec<_> = ids.map(str::to_owned).collect();
        ids.sort();
        ids
    }

    fn collections(&self) -> Vec<String> {
        let model = self.library.model.borrow();
        let titles = model.roots.iter().filter_map(|root| root["title"].as_str());
        titles.map(str::to_owned).collect()
    }

    fn shows_nothing(&self) -> bool {
        self.state.borrow().current_url.is_none()
    }
}

/// Adult content is turned off between the click on a film and the answer of the server.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_was_chosen_before_the_switch_opens_only_when_it_is_allowed() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = shown_all(&server, folder.path());
        player.library.play_home_movie(OTHER.to_owned(), 0.0);
        player.library.set_show_adult(false);
        player.settle();
        assert!(player.shows_nothing());
        assert_eq!(player.told("This title is not in"), 1);

        // From a phone: it hears the same.
        player.library.set_show_adult(true);
        player.settle();
        let heard = Rc::new(RefCell::new(Vec::new()));
        let hears = Rc::clone(&heard);
        let phone = PhonePlay::new(
            || true,
            move |message| hears.borrow_mut().push(message.to_owned()),
        );
        let start = VideoStart::Beginning;
        player
            .library
            .play_for_phone(OTHER.to_owned(), start, phone);
        player.library.set_show_adult(false);
        player.settle();
        assert!(player.shows_nothing());
        assert_eq!(
            *heard.borrow(),
            ["This title is not in your Jellyfin library now."]
        );

        // The server does not answer the policy: nothing opens unchecked.
        player.library.set_show_adult(true);
        player.settle();
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        let asked = || server.host.lines.lock().unwrap().len();
        let before = asked();
        player.until("the film was asked for", || asked() > before);
        player.library.set_show_adult(false);
        server.host.away.store(true, Ordering::SeqCst);
        player.settle();
        assert!(player.shows_nothing());
        server.host.away.store(false, Ordering::SeqCst);

        // One that is allowed opens all the same.
        player.library.set_show_adult(true);
        player.settle();
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        player.library.set_show_adult(false);
        player.settle();
        player.is_on_screen(&player.stream());
        assert_eq!(
            player.library.playing_item(&player.stream()).as_deref(),
            Some(FILM)
        );
        let toasts = player.toasts.borrow();
        assert!(toasts.iter().all(|toast| !toast.contains("Harbour")));
    });
}

/// The same for an album, from the Library and from the Music page.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_that_was_chosen_before_the_switch_does_not_play() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        for from_the_page in [false, true] {
            player.library.set_show_adult(true);
            player.settle();
            player.play_album(); // the client has listed it
            player.open_local("other.mkv");
            player.library.show_toast("Next."); // the same text twice is no new toast
            player.toasts.borrow_mut().clear();
            if from_the_page {
                // Its songs are not read yet: the page asks for them first, and then plays.
                let (root, id) = (MUSIC.to_owned(), ALBUM.to_owned());
                player
                    .library
                    .read_and_play_album(root, id, 0, false, false, |_| {});
            } else {
                let ids = vec![SONG.to_owned()];
                player
                    .library
                    .queue_songs(MUSIC.to_owned(), ALBUM.to_owned(), ids, 0, false);
            }
            player.library.set_show_adult(false);
            player.settle();
            assert!(player.shows_nothing(), "{from_the_page}");
            assert_eq!(player.told(CHOOSE_ALBUM_AGAIN), 1, "{from_the_page}");
            player.play_album(); // chosen again
        }
    });
}

/// The server is away as adult content is turned off: what it cannot vouch for is not shown.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn hidden_films_leave_every_list_at_once_also_without_the_server() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        two_libraries(&server);
        let folder = tempfile::tempdir().unwrap();
        let player = shown_all(&server, folder.path());
        assert_eq!(player.lists_on_home(), [FILM, OTHER]);
        assert_eq!(player.lists_in_library(), [FILM, OTHER]);
        assert_eq!(player.collections(), ["Movies", "Late Night"]);
        let given = Rc::new(RefCell::new(Vec::new()));
        let lists = Rc::clone(&given);
        player.library.set_on_home_movies(Rc::new(move |movies, _| {
            let ids: Vec<_> = movies.iter().map(|movie| movie.id.clone()).collect();
            lists.borrow_mut().push(ids);
        }));
        let page = json!({"id":OTHER,"title":"Harbour"});
        player.library.open_details(page, OTHER.to_owned(), 0.0);
        player.settle();

        // An answer to the old policy is on its way.
        player.library.load_shelves();
        given.borrow_mut().clear();
        let asked = || server.host.lines.lock().unwrap().len();
        let before = asked();
        player.until("the films were asked for", || asked() > before);
        player.library.set_show_adult(false);
        let hidden = || {
            assert!(player.lists_on_home().is_empty());
            assert!(player.lists_in_library().is_empty());
            assert_eq!(player.collections(), ["Movies"], "known to be for anyone");
            assert!(player.library.details_box.first_child().is_none());
            let shown = player.library.browse_stack.visible_child_name();
            assert_eq!(shown.as_deref(), Some("grid"));
            assert!(player.library.grid.first_child().is_none());
        };
        hidden();
        server.host.away.store(true, Ordering::SeqCst);
        player.settle();
        assert!(player.library.policy_owed.get());
        hidden();
        assert!(given.borrow().iter().all(Vec::is_empty), "{given:?}");

        server.host.away.store(false, Ordering::SeqCst);
        let long_ago = Instant::now().checked_sub(Duration::from_secs(31));
        player.library.policy_failed.set(long_ago);
        player.poll();
        assert_eq!(player.lists_on_home(), [FILM]);
        assert_eq!(player.lists_in_library(), [FILM]);
        assert_eq!(player.collections(), ["Movies"]);
    });
}

/// The switch is used while the first policy of a sign-in is on its way.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_lists_agree_with_a_switch_that_was_used_during_the_sign_in() {
    on_gtk_thread(|| {
        for on in [true, false] {
            let server = two_films_and_an_album();
            two_libraries(&server);
            server.change(OTHER, |item| item["Tags"] = json!(["Adult"]));
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.library.set_show_adult(!on);
            player.library.server_entry.set_text(&server.url);
            player.library.user_entry.set_text("Viewer");
            player.library.password_entry.set_text("a secret");
            player.library.keep_signed_in.set_active(false);
            player.library.sign_in();
            player.until("the policy is on its way", || {
                player.library.policy_sent.get().is_some()
            });
            assert!(!player.library.is_signed_in());
            player.library.set_show_adult(on);
            player.settle();
            assert!(player.library.is_signed_in());
            let (films, libraries): (&[&str], &[&str]) = if on {
                (&[FILM, OTHER], &["Movies", "Late Night"])
            } else {
                (&[FILM], &["Movies"])
            };
            assert_eq!(player.lists_on_home(), films, "{on}");
            assert_eq!(player.collections(), libraries, "{on}");
        }
    });
}

/// A cover that was asked for as the policy changed is asked for again.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_cover_that_the_old_policy_owed_is_asked_for_again() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let asked = || {
            let lines = server.host.lines.lock().unwrap();
            let covers = lines.iter().filter(|line| line.contains("/Images/"));
            covers.filter(|line| line.contains(ALBUM)).count()
        };
        let before = asked();
        assert!(before > 0, "it has a cover");
        // The server had no picture for it, so none is there yet.
        player.library.set_show_adult(true);
        player.settle();
        assert!(asked() > before);
    });
}

/// An album whose songs cannot be read says why, and is asked for again at the next click.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_that_the_server_does_not_tell_plays_at_the_next_click() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        let (music, _given) = music_page(&player);
        player.sign_in(&server);
        let album = player.library.model.borrow().music_albums[0].clone();
        server.host.away.store(true, Ordering::SeqCst);
        player.library.set_show_adult(true); // the page forgets the songs it has read
        player.settle();
        player.library.model.borrow_mut().music_albums.clear();
        player.library.notify_music_albums();
        music.play_remote_album(&album, 0, false, false);
        player.settle();
        assert!(player.shows_nothing());
        assert_eq!(player.told(CHOOSE_ALBUM_AGAIN), 0, "nothing was turned off");

        server.host.away.store(false, Ordering::SeqCst);
        player.library.set_show_adult(false);
        player.settle();
        player.play_album(); // lists it again
        player.open_local("other.mkv");
        music.play_remote_album(&album, 0, false, false);
        player.settle();
        player.is_on_screen(&player.stream());
    });
}

/// What the viewer chose after the switch is not replaced by what they chose before it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_later_choice_wins_over_one_from_before_the_switch() {
    on_gtk_thread(|| {
        for from_a_phone in [false, true] {
            let server = Server::start(vec![film(FILM, "A Night at Sea"), film(OTHER, "Harbour")]);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.library.set_show_adult(true);
            player.settle();
            let heard = Rc::new(RefCell::new(Vec::new()));
            let hears = Rc::clone(&heard);
            let phone = from_a_phone.then(|| {
                PhonePlay::new(
                    || true,
                    move |message| hears.borrow_mut().push(message.to_owned()),
                )
            });
            let start = VideoStart::Beginning;
            player
                .library
                .open_video(FILM.to_owned(), None, start, phone);
            player.library.set_show_adult(false);
            player.library.play_home_movie(OTHER.to_owned(), 0.0);
            player.settle();
            let playing = player.library.playing_item(&player.stream());
            assert_eq!(playing.as_deref(), Some(OTHER));
            let expected: &[&str] = if from_a_phone {
                &["Something else was chosen on the player."]
            } else {
                &[]
            };
            assert_eq!(*heard.borrow(), expected);
        }
    });
}

/// The history is cleared and the switch turned off before the server answers.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_cleared_place_stays_cleared_when_the_film_is_asked_for_again() {
    on_gtk_thread(|| {
        let server = Server::start(vec![reported(film(FILM, "A Night at Sea"), 60.0)]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.set_show_adult(true);
        player.settle();
        player.library.play_home_movie(FILM.to_owned(), 60.0);
        player.library.viewing.places_cleared();
        player.library.set_show_adult(false);
        player.settle();
        player.is_on_screen(&player.stream());
        assert!(player.playback().time_pos.is_some_and(|time| time < 30.0));
    });
}

/// A film on its way back from under a song, and a page that was still loading.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_switch_says_what_it_ended_and_leaves_no_loading_page() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        two_libraries(&server);
        let folder = tempfile::tempdir().unwrap();
        let player = shown_all(&server, folder.path());
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.poll_at(20.0);
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.play_song("song.wav");
        player.poll();
        player.return_to_film();
        player.library.open_root(MOVIES);
        assert_eq!(player.library.status.text(), "Loading…");
        player.library.set_show_adult(false);
        assert_ne!(player.library.status.text(), "Loading…");
        assert_eq!(player.told(CHOOSE_FILM_AGAIN), 1);
        player.settle();
        assert_ne!(player.library.status.text(), "Loading…");

        // A photo in a window of its own.
        player.library.set_show_adult(true);
        player.settle();
        player.library.open_root(MOVIES);
        player.settle();
        let photo = json!({"id":EPISODE,"title":"A photo","kind":"Photo"});
        if let Some(folder) = player.library.model.borrow_mut().path.last_mut() {
            folder.entries.push(photo.clone());
        }
        player.library.open_photo(&photo);
        player.library.open_photo(&photo);
        let windows: Vec<_> = {
            let open = player.library.photo_windows.borrow();
            open.iter()
                .map(|window| window.upgrade().unwrap())
                .collect()
        };
        assert_eq!(windows.len(), 2);
        assert!(windows.iter().all(|window| window.is_visible()));
        player.library.set_show_adult(false);
        assert!(windows.iter().all(|window| !window.is_visible()));
    });
}

/// An album of the Music page is chosen in a private session, which ends as its songs are read.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_of_the_music_page_that_was_chosen_in_private_stays_private() {
    on_gtk_thread(|| {
        // The account signed in before the session, or in it.
        for before in [true, false] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = if before {
                let player = Player::plain_start(folder.path());
                player.sign_in(&server);
                player.set_private(true);
                player
            } else {
                Player::signed_in_private(&server, folder.path())
            };
            let (music, _given) = music_page(&player);
            let album = player.library.model.borrow().music_albums[0].clone();
            player.settle();
            music.forget_tracks();
            music.play_remote_album(&album, 0, false, false);
            crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
            player.library.resume_queue(None);
            player.settle();
            let song = player.stream();
            assert!(song.ends_with("/Music.audio"), "{before}: {song}");
            player.is_on_screen(&song);
            assert!(
                crate::playlist_ops::names_nothing(&player.state.borrow()),
                "{before}: the desktop would name it"
            );
            assert_eq!(player.told("Check the Jellyfin"), 0, "{before}");
            let next_start = player.state.borrow().playlist.for_next_start().is_some();
            assert!(!next_start, "{before}");
        }
    });
}

/// The server was away as the album was opened. It is no album without songs.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_that_was_opened_during_an_outage_has_its_songs_later() {
    on_gtk_thread(|| {
        for by_play in [false, true] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            let (music, _given) = music_page(&player);
            player.settle();
            music.forget_tracks();
            server.host.away.store(true, Ordering::SeqCst);
            let album = player.library.model.borrow().music_albums[0].clone();
            music.play_remote_album(&album, 0, false, false);
            player.settle();
            let failed = "Jellyfin did not answer. Press Play to try again.".to_owned();
            let shown = music.detail_text();
            assert!(shown.contains(&failed), "{shown:?}");
            let asked = || server.host.lines.lock().unwrap().len();
            let before = asked();
            music.update();
            player.settle();
            assert_eq!(asked(), before, "one question");
            for read in [true, false] {
                music.another_album_is_answered(read);
                music.update();
                player.settle();
                assert_eq!(asked(), before, "nobody looks at it");
            }

            server.host.away.store(false, Ordering::SeqCst);
            if by_play {
                music.play_remote_album(&album, 0, false, false);
                player.settle();
                player.is_on_screen(&player.stream());
            } else {
                music.set_page_shown(false);
                music.set_page_shown(true);
                music.update();
                player.settle();
            }
            let shown = music.detail_text();
            assert!(shown.contains(&"A Song".to_owned()), "{by_play}: {shown:?}");
        }
    });
}

/// The switch was turned on during the sign-in, and off again with a hidden library open.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_picker_does_not_name_a_hidden_library() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        two_libraries(&server);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.library.server_entry.set_text(&server.url);
        player.library.user_entry.set_text("Viewer");
        player.library.password_entry.set_text("a secret");
        player.library.keep_signed_in.set_active(false);
        player.library.sign_in();
        player.until("the policy is on its way", || {
            player.library.policy_sent.get().is_some()
        });
        player.library.set_show_adult(true);
        player.settle();
        player.library.open_root("00000000000000000000000000000906");
        player.settle();
        let named = || player.library.toolbar.crumb_title.text();
        assert_eq!(named(), "Late Night");
        server.host.away.store(true, Ordering::SeqCst);
        player.library.set_show_adult(false);
        assert_eq!(named(), "Overview");
        assert_eq!(
            player.collections(),
            ["Movies"],
            "the first policy told that"
        );
        player.settle();
        assert_eq!(named(), "Overview");

        // An account that has nothing else.
        let server = two_films_and_an_album();
        two_libraries(&server);
        server.host.more_views.lock().unwrap().remove(0);
        let folder = tempfile::tempdir().unwrap();
        let player = shown_all(&server, folder.path());
        player.library.open_root("00000000000000000000000000000906");
        player.settle();
        let named = || player.library.toolbar.crumb_title.text();
        assert_eq!(named(), "Late Night");
        player.library.set_show_adult(false);
        assert_eq!(named(), "Overview");
        player.settle();
        assert!(player.collections().is_empty());
        assert_eq!(named(), "Overview");
    });
}

/// The account is left, or the server ends the sign-in.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn nothing_names_a_hidden_title_after_the_account_is_gone() {
    on_gtk_thread(|| {
        for (film, name) in [(OTHER, "Harbour"), (FILM, "A Night at Sea")] {
            for expired in [false, true] {
                let server = two_films_and_an_album();
                two_libraries(&server);
                let folder = tempfile::tempdir().unwrap();
                let player = shown_all(&server, folder.path());
                let stream = player.open(film);
                player.is_on_screen(&stream);
                player.poll_at(20.0);
                player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
                player.play_song("song.wav");
                player.poll();
                let pill = || {
                    let state = player.state.borrow();
                    crate::music_lane::parked_summary(&state).map(|(_, title, _)| title)
                };
                assert_eq!(pill().as_deref(), Some(name));
                player.library.open_root(MOVIES);
                player.settle();
                let photo = json!({"id":EPISODE,"title":"A photo","kind":"Photo"});
                if let Some(folder) = player.library.model.borrow_mut().path.last_mut() {
                    folder.entries.push(photo.clone());
                }
                player.library.open_photo(&photo);
                let window = player.library.photo_windows.borrow()[0].upgrade().unwrap();
                assert!(window.is_visible());
                if expired {
                    server.host.expired.store(true, Ordering::SeqCst);
                    player.library.load_shelves();
                    player.settle();
                    server.host.expired.store(false, Ordering::SeqCst);
                } else {
                    player.library.sign_out();
                }
                assert!(!player.library.is_signed_in());
                assert!(!window.is_visible(), "{expired}");
                let unnamed = expired.then_some("Jellyfin title");
                assert_eq!(pill().as_deref(), unnamed);
                if !expired {
                    continue;
                }
                player.sign_in(&server);
                assert_eq!(pill().as_deref(), unnamed, "nobody has allowed it yet");
                player.return_to_film();
                player.settle();
                if film == FILM {
                    player.is_on_screen(&player.stream());
                    let title = crate::current_media_title(&player.state.borrow());
                    assert_eq!(title, name, "it is back");
                } else {
                    assert_eq!(pill().as_deref(), unnamed);
                }
            }
        }
    });
}

/// The album is the later choice, although its songs were still to be read.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_was_left_for_an_album_does_not_open_after_the_switch() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = shown_all(&server, folder.path());
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        let (root, id) = (MUSIC.to_owned(), ALBUM.to_owned());
        player
            .library
            .read_and_play_album(root, id, 0, false, false, |_| {});
        player.library.set_show_adult(false);
        player.settle();
        assert!(player.shows_nothing());
        assert_eq!(player.told(CHOOSE_ALBUM_AGAIN), 1);
    });
}

/// The viewer goes elsewhere while a page of the folder is on its way.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_page_that_loads_belongs_to_its_folder() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        two_libraries(&server);
        let row = |n: usize| {
            json!({"Id":format!("000000000000000000000000000c{n:04}"),"Name":format!("Show {n}"),
                "Type":"Series","IsFolder":true})
        };
        let rows: Vec<_> = (0..100).map(row).collect();
        let season = json!({"Id":EPISODE,"Name":"Season 1","Type":"Season","IsFolder":true});
        *server.host.folders.lock().unwrap() = HashMap::from([
            (MOVIES.to_owned(), rows),
            ("000000000000000000000000000c0001".to_owned(), vec![season]),
        ]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let library = &player.library;
        let listed = || {
            let model = library.model.borrow();
            let folder = model.path.last().expect("a folder is open");
            folder.entries.len()
        };
        let ready = |step: &str| {
            assert!(
                !library.status.is_visible(),
                "{step}: {}",
                library.status.text()
            );
            assert!(library.more_button.is_sensitive(), "{step}");
        };
        for step in ["back at once", "back later", "a film"] {
            library.open_root("");
            library.model.borrow_mut().kept.clear(); // read from its start each time
            library.open_root(MOVIES);
            player.settle();
            assert_eq!(listed(), 36);
            let show = library.model.borrow().path[0].entries[1].clone();
            library.load_more();
            assert!(!library.more_button.is_sensitive());
            if step == "a film" {
                let page = json!({"id":FILM,"title":"A Night at Sea"});
                library.open_details(page, FILM.to_owned(), 0.0);
                player.settle();
            } else {
                library.open_folder(&show);
                if step == "back later" {
                    player.settle();
                    ready(step);
                    assert_eq!(listed(), 1);
                }
                library.back();
                player.settle();
            }
            ready(step);
            assert_eq!(listed(), 72, "{step}");
            library.load_more();
            player.settle();
            ready(step);
            assert_eq!(listed(), 100, "{step}");
        }

        // Back from a folder that still loads.
        let show = library.model.borrow().path[0].entries[1].clone();
        library.open_folder(&show);
        assert!(!library.more_button.is_sensitive());
        library.back();
        ready("back from a page on its way");
        player.settle();

        library.open_root(MOVIES);
        assert_eq!(library.status.text(), "Loading…");
        library.open_root("");
        player.settle();
        let loading = library.status.is_visible() && library.status.text() == "Loading…";
        assert!(!loading);
    });
}

/// The library was asked for with adult content, and is opened again after the switch.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_late_page_with_hidden_films_does_not_fill_the_folder() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        two_libraries(&server);
        let folder = tempfile::tempdir().unwrap();
        let player = shown_all(&server, folder.path());
        let library = &player.library;
        library.open_root(MOVIES);
        player.settle();
        let listed = || {
            let model = library.model.borrow();
            let entries = model.path[0].entries.iter();
            let ids: Vec<_> = entries.filter_map(|row| row["id"].as_str()).collect();
            ids.join(" ")
        };
        assert_eq!(listed(), format!("{FILM} {OTHER}"));
        library.open_root(MOVIES);
        library.set_show_adult(false);
        library.open_root(MOVIES);
        player.until("the folder is read", || !listed().is_empty());
        assert_eq!(listed(), FILM);
        player.settle();
        assert_eq!(listed(), FILM);
        assert!(!library.status.is_visible(), "{}", library.status.text());
    });
}

/// The film is asked for once more under the new policy, and the viewer opens a file meanwhile.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_is_asked_for_again_does_not_replace_a_later_choice() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = shown_all(&server, folder.path());
        let policies = || {
            let lines = server.host.lines.lock().unwrap();
            lines
                .iter()
                .filter(|line| line.contains("/UserViews"))
                .count()
        };
        let before = policies();
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        player.library.set_show_adult(false);
        // Its first answer is taken before the policy is sent.
        player.until("the policy is asked for", || policies() > before);
        let file = player.open_local("later.mkv");
        player.settle();
        assert!(
            player.shows_nothing(),
            "{:?}",
            player.state.borrow().current_url
        );
        let open = crate::current_history_source(&player.state.borrow());
        assert_eq!(open, Some(PlaylistItem::Local(file)));
    });
}

/// A film, then an album, and the switch. The film is asked for again behind the album, so it would
/// be the last to be answered.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_gives_way_to_an_album_that_was_chosen_after_it_and_has_not_opened() {
    on_gtk_thread(|| {
        for (songs_known, switch_first) in
            [(true, false), (false, false), (true, true), (false, true)]
        {
            let step = format!("songs known {songs_known}, switch first {switch_first}");
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = shown_all(&server, folder.path());
            player.play_album(); // the client has listed it
            player.open_local("other.mkv");
            let heard = Rc::new(RefCell::new(Vec::new()));
            let hears = Rc::clone(&heard);
            let phone = PhonePlay::new(
                || true,
                move |message| hears.borrow_mut().push(message.to_owned()),
            );
            let policies = || {
                let lines = server.host.lines.lock().unwrap();
                let policies = lines.iter().filter(|line| line.contains("/UserViews"));
                policies.count()
            };
            let choose_album = || {
                let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
                if songs_known {
                    let ids = vec![SONG.to_owned()];
                    player.library.queue_songs(root, album, ids, 0, false);
                } else {
                    let library = &player.library;
                    library.read_and_play_album(root, album, 0, false, false, |_| {});
                }
            };
            let before = policies();
            let start = VideoStart::Beginning;
            player.library.play_for_phone(FILM.to_owned(), start, phone);
            if switch_first {
                player.library.set_show_adult(false);
                // The film has been asked for again by then, behind the policy.
                player.until("the policy is asked for", || policies() > before);
                choose_album();
            } else {
                choose_album();
                player.library.set_show_adult(false);
            }
            player.settle();
            let open = player.state.borrow().current_url.clone();
            let film = open.and_then(|open| player.library.playing_item(&open));
            assert_eq!(film, None, "{step}");
            assert_eq!(
                *heard.borrow(),
                ["Something else was chosen on the player."],
                "{step}"
            );
        }
    });
}

/// A film in several editions is asked for twice, and the viewer chooses something else between.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_in_several_editions_gives_way_to_what_was_chosen_after_the_click() {
    on_gtk_thread(|| {
        for another_film in [false, true] {
            let films = [film(FILM, "A Night at Sea"), film(OTHER, "Harbour")];
            let films = films.map(|mut film| {
                film["MediaSourceCount"] = 2.into();
                film
            });
            let server = Server::start(films.to_vec());
            server.host.music.store(true, Ordering::SeqCst);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.library.set_show_adult(true);
            player.settle();
            let next = if another_film { OTHER } else { ALBUM };
            let asked = || {
                let lines = server.host.lines.lock().unwrap();
                lines.iter().filter(|line| line.contains(next)).count()
            };
            let before = asked();
            player.library.play_home_movie(FILM.to_owned(), 0.0);
            if another_film {
                player.library.play_home_movie(OTHER.to_owned(), 0.0);
            } else {
                let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
                let library = &player.library;
                library.read_and_play_album(root, album, 0, false, false, |_| {});
            }
            // The first answer about the film is taken by then: it names its editions.
            player.until("the later choice is asked for", || asked() > before);
            player.library.set_show_adult(false);
            player.settle();
            let open = player.state.borrow().current_url.clone();
            let film = open.and_then(|open| player.library.playing_item(&open));
            assert_eq!(film.as_deref(), another_film.then_some(OTHER));
        }
    });
}

/// The drawer of the Music page and the window about the open title.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn up_next_and_media_information_do_not_go_on_naming_what_is_hidden() {
    on_gtk_thread(|| {
        for sign_out in [false, true] {
            let leave = |player: &Player| {
                if sign_out {
                    player.library.sign_out();
                } else {
                    player.library.set_show_adult(false);
                }
            };
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = shown_all(&server, folder.path());
            let (music, _given) = music_page(&player);
            player.play_album();
            music.update();
            assert!(music.queue_text().contains(&"A Song".to_owned()));
            leave(&player);
            music.update();
            let texts = music.queue_text();
            assert!(!texts.contains(&"A Song".to_owned()), "{texts:?}");

            for of_the_library in [true, false] {
                let folder = tempfile::tempdir().unwrap();
                let player = shown_all(&server, folder.path());
                if of_the_library {
                    let film = player.open(OTHER);
                    player.is_on_screen(&film);
                } else {
                    player.open_local("own.mkv");
                }
                let parent = gtk::ApplicationWindow::builder()
                    .application(&crate::tests::test_application())
                    .build();
                let sheet = crate::media_info_sheet(&crate::media_info_preview_sample(), None);
                let toast = Rc::new(crate::StatusToast::new());
                crate::show_media_info_window(&parent, &player.state, &sheet, toast);
                let kind = crate::CompanionWindowKind::MediaInfo;
                let window = crate::existing_companion_window(&player.state, kind).unwrap();
                assert!(window.is_visible());
                leave(&player);
                player.settle();
                assert_eq!(window.is_visible(), !of_the_library);
                window.destroy();
            }
        }
    });
}

/// "Choose it again" is for who still waits for it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_switch_asks_for_no_choice_that_was_already_replaced() {
    on_gtk_thread(|| {
        for songs_known in [false, true] {
            let server = two_films_and_an_album();
            let folder = tempfile::tempdir().unwrap();
            let player = shown_all(&server, folder.path());
            player.play_album();
            let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
            if songs_known {
                let ids = vec![SONG.to_owned()];
                player.library.queue_songs(root, album, ids, 0, false);
            } else {
                let library = &player.library;
                library.read_and_play_album(root, album, 0, false, false, |_| {});
            }
            player.open_local("later.mkv");
            player.library.set_show_adult(false);
            player.settle();
            assert_eq!(player.told(CHOOSE_ALBUM_AGAIN), 0, "{songs_known}");
        }

        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = shown_all(&server, folder.path());
        let film = player.open(FILM);
        player.is_on_screen(&film);
        player.poll_at(20.0);
        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        player.play_song("song.wav");
        player.poll();
        player.return_to_film();
        player.play_song("later.wav");
        player.library.set_show_adult(false);
        player.settle();
        assert_eq!(player.told(CHOOSE_FILM_AGAIN), 0);
    });
}

/// The viewer waits for a film, and presses Play on an album that has no songs.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_without_songs_replaces_no_film() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        let (root, album) = (MUSIC.to_owned(), ALBUM.to_owned());
        player
            .library
            .play_remote_music_album(root, album, Vec::new(), 0, false, false);
        assert_eq!(player.told("No playable tracks"), 1);
        player.settle();
        let film = player.library.playing_item(&player.stream());
        assert_eq!(film.as_deref(), Some(FILM));
    });
}

/// The library that the viewer marks as adult. Nothing on the server says what it is.
const LATE_NIGHT: &str = "00000000000000000000000000000906";

impl Player {
    /// Choose the one entry of the menu that a right click on this library opens.
    fn library_menu(&self, title: &str, entry: &str) {
        let id = {
            let model = self.library.model.borrow();
            let mut roots = model.roots.iter();
            let root = roots.find(|root| root["title"] == title).expect("listed");
            root["id"].as_str().unwrap().to_owned()
        };
        let buttons = self.library.toolbar.collection_buttons();
        let (_, button) = buttons.iter().find(|(known, _)| *known == id).unwrap();
        let menus =
            crate::tests::descendants_with_class(button.upcast_ref(), "okp-library-adult-menu");
        let [menu] = &menus[..] else {
            panic!("one menu, not {}", menus.len());
        };
        let rows = crate::tests::descendants_with_class(menu, "okp-topbar-menu-row");
        let row = rows[0].downcast_ref::<gtk::Button>().unwrap();
        let text = row.child().unwrap().first_child().unwrap().next_sibling();
        let text = text.and_downcast::<gtk::Label>().unwrap().text();
        assert_eq!(text, entry);
        row.emit_clicked();
        settle_main_loop(1); // the choice is carried out once the click is over
        self.settle();
    }
}

/// #2066: a library that has no label on the server is marked as adult in the player.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_that_is_marked_as_adult_is_hidden_everywhere_until_the_switch_is_on() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        two_libraries(&server);
        if let Some(view) = server.host.more_views.lock().unwrap().last_mut() {
            view["Tags"] = json!([]);
        }
        server.change(OTHER, |item| item["ParentId"] = json!(LATE_NIGHT));
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let hidden = |player: &Player| {
            assert_eq!(player.collections(), ["Movies"]);
            assert_eq!(player.lists_on_home(), [FILM]);
            assert_eq!(player.lists_in_library(), [FILM]);
        };
        let shown = |player: &Player| {
            assert_eq!(player.collections(), ["Movies", "Late Night"]);
            assert_eq!(player.lists_on_home(), [FILM, OTHER]);
            assert_eq!(player.lists_in_library(), [FILM, OTHER]);
        };
        shown(&player);

        player.library_menu("Late Night", "Mark as adult");
        hidden(&player);
        player.library.set_show_adult(true);
        player.settle();
        shown(&player);
        player.library.set_show_adult(false);
        player.settle();
        hidden(&player);
        drop(player);

        // The next start knows it, and there the mark is taken away.
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        hidden(&player);
        player.library.set_show_adult(true);
        player.settle();
        player.library_menu("Late Night", "Remove adult mark");
        player.library.set_show_adult(false);
        player.settle();
        shown(&player);
    });
}

/// #2066: the menu comes with a right click, on a tab and on a row of the picker.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_right_click_on_a_library_opens_its_menu() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        two_libraries(&server);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let toolbar = &player.library.toolbar;
        for narrow in [false, true] {
            toolbar.layout(narrow, false, false);
            let list = &toolbar.libraries;
            let holder = gtk::Window::new();
            list.unparent();
            holder.set_child(Some(list));
            holder.present();
            settle_main_loop(5);
            let buttons = toolbar.collection_buttons();
            let menu_of = |button: &gtk::Button| {
                crate::tests::descendants_with_class(button.upcast_ref(), "okp-library-adult-menu")
                    .pop()
            };
            let (_, library) = buttons.iter().find(|(id, _)| id == MOVIES).unwrap();
            let menu = menu_of(library).expect("a library has a menu");
            assert!(!menu.is_mapped());
            let controllers = library.observe_controllers();
            let right_click = (0..controllers.n_items())
                .filter_map(|at| controllers.item(at).and_downcast::<gtk::GestureClick>())
                .find(|click| click.button() == gdk::BUTTON_SECONDARY)
                .expect("a library listens for a right click");
            right_click.emit_by_name::<()>("pressed", &[&1_i32, &1.0_f64, &1.0_f64]);
            settle_main_loop(5);
            assert!(menu.is_mapped() && menu.width() > 50, "{narrow}");
            menu.downcast_ref::<gtk::Popover>().unwrap().popdown();
            settle_main_loop(5);
            for other in ["", COMPUTER_ID] {
                let (_, button) = buttons.iter().find(|(id, _)| id == other).unwrap();
                assert!(menu_of(button).is_none(), "{other:?} is no library");
            }
            holder.destroy();
        }
    });
}
