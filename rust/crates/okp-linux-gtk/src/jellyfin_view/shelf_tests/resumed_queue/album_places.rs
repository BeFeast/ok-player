//! The Music page and the Library read the same list of albums, each at its own place, and the viewer
//! does not wait for what did not come (#1628, #1636).

use super::*;

const ALBUMS: usize = 100;

pub(super) fn many_albums() -> Server {
    let server = two_films_and_an_album();
    server.host.more_albums.store(ALBUMS, Ordering::SeqCst);
    server
}

fn asked(server: &Server, what: &str) -> usize {
    let lines = server.host.lines.lock().unwrap();
    lines.iter().filter(|line| line.contains(what)).count()
}

impl Player {
    fn albums_on_page(&self) -> usize {
        self.library.model.borrow().music_albums.len()
    }

    pub(super) fn listed(&self) -> usize {
        let model = self.library.model.borrow();
        model.path.last().map_or(0, |folder| folder.entries.len())
    }

    /// Read the open library to its end.
    fn reads_all_albums(&self) {
        for listed in [36, 72, ALBUMS] {
            let text = self.library.status.text();
            assert!(!self.library.status.is_visible(), "{listed}: {text}");
            assert_eq!(self.listed(), listed);
            self.library.load_more();
            self.settle();
        }
    }
}

/// The viewer opens the library at each moment of the reading of the Music page.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_music_page_and_the_library_read_the_albums_side_by_side() {
    on_gtk_thread(|| {
        for read in [0, 36, 72] {
            let server = many_albums();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.library.model.borrow_mut().music_albums.clear();
            player.library.fetch_music_albums_for_shell();
            player.until("the page has read so far", || {
                player.albums_on_page() == read
            });
            player.library.open_root(MUSIC);
            player.settle();
            assert_eq!(player.albums_on_page(), ALBUMS, "{read}");
            player.reads_all_albums();
        }

        // Ahead of the answer to a new policy.
        let server = many_albums();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.set_show_adult(true);
        player.library.open_root(MUSIC);
        player.settle();
        assert_eq!(player.albums_on_page(), ALBUMS);
        player.reads_all_albums();
    });
}

/// A page of albums does not come: it is asked for once more, and then when the viewer looks.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_page_of_albums_that_did_not_come_is_asked_for_when_the_viewer_looks() {
    on_gtk_thread(|| {
        for (status, page) in [(500, 0), (500, 72), (401, 0), (401, 72)] {
            let server = many_albums();
            server.host.bad_page.store(page, Ordering::SeqCst);
            server.host.bad_status.store(status, Ordering::SeqCst);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            let stay = if status == 401 { 0 } else { page };
            assert_eq!(player.albums_on_page(), stay, "{status}");
            let start = format!("startIndex={page}&");
            let tries = if status == 500 { 2 } else { 1 };
            let of_albums = || {
                let lines = server.host.lines.lock().unwrap();
                let pages = lines.iter().filter(|line| line.contains(&start));
                pages
                    .filter(|line| line.contains(&format!("parentId={MUSIC}")))
                    // What is new there is asked for by itself.
                    .filter(|line| !line.contains("DateCreated"))
                    .count()
            };
            assert_eq!(of_albums(), tries, "{status} {page}");
            for _ in 0..5 {
                player.poll();
            }
            assert_eq!(of_albums(), tries, "nobody looks");
            assert_eq!(asked(&server, "/UserViews"), 1);

            server.host.bad_status.store(0, Ordering::SeqCst);
            player.library.shown();
            player.settle();
            assert_eq!(player.albums_on_page(), ALBUMS, "{status} {page}");
            assert_eq!(asked(&server, "/UserViews"), 1, "no policy for that");
        }
    });
}

/// The server refuses the library of music, and the others stay open.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_refused_library_does_not_close_the_others() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let view = |id: &str, name: &str, kind: &str| json!({"Id":id,"Name":name,"Type":"CollectionFolder","CollectionType":kind,"IsFolder":true});
        *server.host.more_views.lock().unwrap() = vec![
            view(MUSIC, "Music", "music"),
            view(MOVIES, "Movies", "movies"),
        ];
        server.host.bad_status.store(401, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.open_root(MUSIC);
        player.settle();
        assert_eq!(player.listed(), 0);
        assert!(player.library.notice.text().contains("cannot access"));
        player.library.open_root(MOVIES);
        player.settle();
        let text = player.library.status.text();
        assert!(!player.library.status.is_visible(), "{text}");
        assert!(!player.library.notice.is_visible(), "this one is open");
        assert_eq!(player.listed(), 2);
        assert_eq!(asked(&server, "/UserViews"), 1);
        for elsewhere in ["", COMPUTER_ID] {
            player.library.open_root(MUSIC);
            player.settle();
            assert!(player.library.notice.is_visible());
            player.library.open_root(elsewhere);
            assert!(!player.library.notice.is_visible(), "{elsewhere}");
            player.settle();
        }
    });
}

/// The policy did not get through, and the server is back: the viewer does not wait for the next try.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_click_in_the_library_sends_the_policy_that_is_due() {
    on_gtk_thread(|| {
        for by in ["a library", "a folder", "more"] {
            let server = many_albums();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.library.open_root(MUSIC);
            player.settle();
            let album = player.library.model.borrow().path[0].entries[0].clone();
            server.host.away.store(true, Ordering::SeqCst);
            player.library.set_show_adult(true);
            player.settle();
            assert!(player.library.policy_owed.get());
            player.library.set_notice(None);
            let click = || {
                match by {
                    "a library" => player.library.open_root(MUSIC),
                    "a folder" => player.library.open_folder(&album),
                    _ => player.library.more_button.emit_clicked(),
                }
                player.settle();
            };
            click();
            assert!(player.library.policy_owed.get(), "still away");
            let heard = if by == "a library" {
                &player.library.status // the page of that library
            } else {
                &player.library.notice
            };
            assert!(heard.is_visible(), "and the viewer hears it");
            server.host.away.store(false, Ordering::SeqCst);
            click();
            assert!(!player.library.policy_owed.get(), "{by}");
            assert_eq!(player.listed(), 36, "{by}");
            assert!(!player.library.status.is_visible());
        }
    });
}

/// The viewer is refused the library while the Music page is in the middle of it.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_music_page_begins_anew_after_a_refusal_took_its_place() {
    on_gtk_thread(|| {
        let server = many_albums();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        player.library.model.borrow_mut().music_albums.clear();
        player.library.fetch_music_albums_for_shell();
        player.until("the page has begun", || player.albums_on_page() == 36);
        server.host.bad_status.store(401, Ordering::SeqCst); // the page that starts at 0
        player.library.open_root(MUSIC);
        player.settle();
        assert_eq!(player.albums_on_page(), 0, "the account may not open it");
        server.host.bad_status.store(0, Ordering::SeqCst);
        player.library.shown();
        player.settle();
        assert_eq!(player.albums_on_page(), ALBUMS);
    });
}

/// "Movies" on Home is clicked before the sign-in is back, and the first policy is lost.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_chosen_before_the_sign_in_opens_after_a_lost_policy() {
    on_gtk_thread(|| {
        let server = many_albums();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        server.host.no_views.store(true, Ordering::SeqCst);
        *player.library.pending_collection.borrow_mut() = Some("music".to_owned());
        player.library.server_entry.set_text(&server.url);
        player.library.user_entry.set_text("Viewer");
        player.library.password_entry.set_text("a secret");
        player.library.keep_signed_in.set_active(false);
        player.library.sign_in();
        player.settle();
        assert!(!player.library.is_signed_in());
        server.host.no_views.store(false, Ordering::SeqCst);
        player.sign_in(&server);
        assert_eq!(player.listed(), 36);
    });
}

/// Another library of music, with an album of its own, and another album in the first one.
pub(super) const RECORDS: &str = "00000000000000000000000000000921";
pub(super) const RECORD: &str = "00000000000000000000000000000922";
pub(super) const SPARE: &str = "00000000000000000000000000000923";

/// Two libraries of music and one of films, which nothing but that library lists.
pub(super) fn three_libraries() -> Server {
    let server = two_films_and_an_album();
    for id in [FILM, OTHER] {
        server.change(id, |film| film["AmongFilms"] = true.into());
    }
    let view = |id: &str, name: &str, kind: &str| json!({"Id":id,"Name":name,"Type":"CollectionFolder","CollectionType":kind,"IsFolder":true});
    *server.host.more_views.lock().unwrap() = vec![
        view(MUSIC, "Music", "music"),
        view(RECORDS, "Records", "music"),
        view(MOVIES, "Movies", "movies"),
    ];
    let album =
        |id: &str, name: &str| json!({"Id":id,"Name":name,"Type":"MusicAlbum","IsFolder":true});
    let song = |id: &str, name: &str, album: &str| json!({"Id":id,"Name":name,"Type":"Audio","AlbumId":album});
    server.host.folders.lock().unwrap().extend(
        [
            (
                MUSIC,
                vec![album(ALBUM, "An Album"), album(SPARE, "A Spare Album")],
            ),
            (RECORDS, vec![album(RECORD, "A Record Album")]),
            (ALBUM, vec![song(SONG, "A Song", ALBUM)]),
            (RECORD, vec![song(OTHER_SONG, "Another Song", RECORD)]),
            (SPARE, vec![]),
        ]
        .map(|(id, rows)| (id.to_owned(), rows)),
    );
    server
}

pub(super) fn refuse(server: &Server, folders: &[&str]) {
    let folders = folders.iter().map(|id| (*id).to_owned());
    *server.host.refused.lock().unwrap() = folders.collect();
}

impl Player {
    pub(super) fn album(&self, id: &str) -> Option<RemoteMusicAlbum> {
        let model = self.library.model.borrow();
        model.music_albums.iter().find(|a| a.id == id).cloned()
    }

    /// The open folders of the Library page, by title.
    pub(super) fn path(&self) -> Vec<String> {
        let model = self.library.model.borrow();
        model.path.iter().map(|f| f.title.clone()).collect()
    }
}

/// A library that the server refuses is named nowhere, and comes back once it is read again.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_refused_library_is_named_nowhere_until_it_is_read_again() {
    on_gtk_thread(|| {
        let server = three_libraries();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        let (music, _given) = content_switch::music_page(&player);
        player.sign_in(&server);
        music.play_remote_album(&player.album(ALBUM).unwrap(), 0, false, false);
        player.settle();
        let song = player.stream();
        player.is_on_screen(&song);
        music.play_remote_album(&player.album(RECORD).unwrap(), 0, false, true);
        player.settle();
        music.update();
        let named = |text: &str| music.queue_text().contains(&text.to_owned());
        assert!(named("A Song") && named("Another Song"));

        refuse(&server, &[MUSIC]);
        player.library.open_root(MUSIC);
        player.settle();
        music.update();
        assert!(player.path().is_empty());
        assert_eq!(content_switch::found(&music), ["A Record Album"]);
        assert!(!named("A Song"), "{:?}", music.queue_text());
        assert!(named("Another Song"));
        assert_ne!(player.stream(), song);
        player.is_on_screen(&player.stream()); // the song of the other library

        refuse(&server, &[]);
        player.library.shown();
        player.settle();
        assert_eq!(player.albums_on_page(), 3);
        // Its songs were known before the refusal, and the client has to list them again.
        music.play_remote_album(&player.album(ALBUM).unwrap(), 0, false, false);
        player.settle();
        assert_eq!(player.told("Check the Jellyfin"), 0);
        music.update();
        assert!(named("A Song"));

        for by_library in [true, false] {
            assert_eq!(player.lists_on_home(), [FILM, OTHER]);
            refuse(&server, &[MOVIES]);
            player.library.open_root(MOVIES);
            player.settle();
            assert!(player.lists_on_home().is_empty());
            assert!(named("A Song"), "that is another library");
            refuse(&server, &[]);
            server.host.away.store(true, Ordering::SeqCst);
            player.library.shown();
            player.settle();
            assert!(player.lists_on_home().is_empty());
            server.host.away.store(false, Ordering::SeqCst);
            if by_library {
                player.library.open_root(MOVIES);
            } else {
                player.library.shown();
            }
            player.settle();
            assert_eq!(player.lists_on_home(), [FILM, OTHER], "{by_library}");
        }
    });
}

/// The next song plays by itself, so what the viewer has asked for meanwhile still opens.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_film_that_was_asked_for_opens_after_a_refusal_ended_the_song() {
    on_gtk_thread(|| {
        let server = three_libraries();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        let (music, _given) = content_switch::music_page(&player);
        player.sign_in(&server);
        music.play_remote_album(&player.album(ALBUM).unwrap(), 0, false, false);
        player.settle();
        player.is_on_screen(&player.stream());
        music.play_remote_album(&player.album(RECORD).unwrap(), 0, false, true);
        player.settle();
        refuse(&server, &[MUSIC]);
        player.library.open_root(MUSIC);
        player.library.play_home_movie(FILM.to_owned(), 0.0);
        player.settle();
        assert_eq!(player.lanes(), (MediaLane::Video, Some(MediaLane::Music)));
        player.is_on_screen(&player.stream());
        let state = player.state.borrow();
        let songs = &state.lanes.parked().unwrap().queue;
        assert_eq!(songs.list().items().len(), 1, "the song that is still open");
    });
}

/// "Movies" on Home is clicked while the policy of a private session, which is over, is on its way.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_chosen_right_after_a_private_session_opens() {
    on_gtk_thread(|| {
        let server = three_libraries();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        crate::playback::set_private_session(&mut player.state.borrow_mut(), true);
        player.library.set_show_adult(true);
        crate::playback::set_private_session(&mut player.state.borrow_mut(), false);
        assert_eq!(player.library.policy_sent.get(), Some(true));
        player.library.open_collection("Movies");
        player.library.shown();
        player.settle();
        assert_eq!(player.path(), ["Movies"]);
        assert_eq!(player.listed(), 2);
        assert!(!player.library.private_policy.get());
    });
}

/// The only song that plays was of the album that is refused.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_refused_album_leaves_the_library_and_the_return_pill() {
    on_gtk_thread(|| {
        for parked in [false, true] {
            let server = three_libraries();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            let (music, _given) = content_switch::music_page(&player);
            player.sign_in(&server);
            music.play_remote_album(&player.album(ALBUM).unwrap(), 0, false, false);
            player.settle();
            player.is_on_screen(&player.stream());
            let film = parked.then(|| {
                player.library.open_root(MOVIES);
                player.settle();
                let film = player.open(FILM);
                player.is_on_screen(&film);
                film
            });
            assert_eq!(player.lanes().1.is_some(), parked);

            player.library.open_root(MUSIC);
            player.settle();
            let album = player.library.model.borrow().path[0].entries[0].clone();
            assert_eq!(album["id"], ALBUM);
            refuse(&server, &[ALBUM]);
            player.library.open_folder(&album);
            player.settle();
            assert_eq!(player.path(), ["Music"], "the library itself is open");
            assert_eq!(player.listed(), 1);
            assert!(player.library.notice.is_visible());
            assert!(player.album(ALBUM).is_none());
            assert!(player.album(SPARE).is_some());
            assert_eq!(player.lanes().1, None);
            assert_eq!(player.state.borrow().current_url, film);

            refuse(&server, &[]);
            player.library.shown();
            player.settle();
            music.play_remote_album(&player.album(ALBUM).unwrap(), 0, false, false);
            player.settle();
            player.is_on_screen(&player.stream());
        }
    });
}

/// The Music page opens another album in the place of a refused one, and does not go through all of
/// them. The refused one is asked for again when the viewer comes back.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn an_album_refused_on_the_music_page_is_asked_for_again_when_the_viewer_looks() {
    on_gtk_thread(|| {
        let server = three_libraries();
        refuse(&server, &[ALBUM, SPARE, RECORD]);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        let (music, _given) = content_switch::music_page(&player);
        player.sign_in(&server);
        for _ in 0..5 {
            music.update();
            player.settle();
        }
        assert!(player.album(ALBUM).is_none());
        assert_eq!(asked(&server, &format!("parentId={ALBUM}")), 1);
        assert_eq!(asked(&server, &format!("parentId={SPARE}")), 0);
        assert_eq!(asked(&server, &format!("parentId={RECORD}")), 0);
        let shown = music.detail_text();
        let hint = "Press Play to read the songs of this album.".to_owned();
        assert!(shown.contains(&hint), "{shown:?}");

        refuse(&server, &[]);
        music.set_page_shown(false);
        music.set_page_shown(true);
        player.settle();
        let album = player.album(ALBUM).expect("it is listed again");
        music.play_remote_album(&album, 0, false, false);
        player.settle();
        player.is_on_screen(&player.stream());
    });
}

/// A library is chosen on "This computer" while the policy is due: its own page says how that goes.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_that_waits_for_the_policy_has_its_own_page_at_once() {
    on_gtk_thread(|| {
        for by_name in [false, true] {
            let server = three_libraries();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.library.open_root(MOVIES);
            player.settle();
            server.host.away.store(true, Ordering::SeqCst);
            player.library.set_show_adult(true);
            player.settle();
            player.library.open_root(COMPUTER_ID);
            let click = || {
                if by_name {
                    player.library.open_collection("Music");
                    player.library.shown(); // as the link on Home does
                } else {
                    player.library.open_root(MUSIC);
                }
                assert_eq!(player.path(), ["Music"]);
                assert_eq!(player.listed(), 0);
                assert_eq!(player.library.status.text(), "Loading…");
                assert!(player.library.status.is_visible());
                assert!(!player.library.showing_computer.get());
                assert_eq!(player.library.toolbar.crumb_title.text(), "Music");
            };
            click();
            player.settle();
            assert!(player.library.policy_owed.get());
            assert_eq!(player.path(), ["Music"]);
            let why = player.library.policy_error.borrow().clone().unwrap();
            assert_eq!(player.library.status.text(), why);
            assert!(player.library.status.is_visible());

            server.host.away.store(false, Ordering::SeqCst);
            let policies = asked(&server, "/UserViews");
            if by_name {
                click();
            } else {
                player.library.resume_queue(None); // its next try gets through
            }
            player.settle();
            assert_eq!(asked(&server, "/UserViews"), policies + 1);
            assert_eq!(player.path(), ["Music"]);
            assert_eq!(player.listed(), 2);
            assert!(!player.library.status.is_visible());
        }
    });
}

/// A click on a folder waits for the policy, and the viewer goes elsewhere meanwhile.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_click_that_waits_for_the_policy_gives_way_to_a_later_one() {
    on_gtk_thread(|| {
        for by in ["nothing", "a page", "back", "a film"] {
            let server = many_albums();
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            player.library.open_root(MUSIC);
            player.settle();
            player.library.load_more();
            player.settle();
            let album = player.library.model.borrow().path[0].entries[0].clone();
            server.host.away.store(true, Ordering::SeqCst);
            player.library.set_show_adult(true);
            player.settle();
            server.host.away.store(false, Ordering::SeqCst);
            player.library.open_folder(&album);
            assert!(player.library.policy_sent.get().is_some());
            let film = json!({"id":FILM,"title":"A film"});
            match by {
                "a page" => player.library.open_details(film, FILM.to_owned(), 0.0),
                "back" => player.library.back(),
                "a film" => player.library.play_home_movie(FILM.to_owned(), 0.0),
                _ => {}
            }
            player.settle();
            // The library is read anew, wherever the viewer is.
            let listed = if by == "back" { 0 } else { 36 };
            assert_eq!(player.listed(), listed, "{by}");
            if listed > 0 {
                player.library.load_more();
                player.settle();
                assert_eq!(player.listed(), 72, "{by}: its rows are not dead");
            }
            let page = player.library.browse_stack.visible_child_name();
            assert_eq!(page.as_deref(), Some("grid"), "{by}");
        }
    });
}

/// Covers that waited as the library was refused are asked for once it is listed again.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn covers_that_waited_at_a_refusal_are_asked_for_again() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let id = |n: usize| format!("000000000000000000000000000b{n:04}");
        let album = |n| {
            json!({"Id":id(n),"Name":format!("Album {n}"),"Type":"MusicAlbum","IsFolder":true,
                "ImageTags":{"Primary":"one"}})
        };
        let albums = (0..40).map(album).collect();
        let mut folders = server.host.folders.lock().unwrap();
        folders.insert(MUSIC.to_owned(), albums);
        drop(folders);
        server.host.bad_page.store(36, Ordering::SeqCst);
        server.host.bad_status.store(401, Ordering::SeqCst);
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        assert_eq!(player.albums_on_page(), 0);
        server.host.bad_status.store(0, Ordering::SeqCst);
        player.library.shown();
        player.settle();
        assert_eq!(player.albums_on_page(), 40);
        for n in 0..40 {
            assert!(
                asked(&server, &format!("/Items/{}/Images/", id(n))) > 0,
                "{n}"
            );
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_shared_album_keeps_its_songs_when_one_library_is_refused() {
    on_gtk_thread(|| {
        let server = three_libraries();
        {
            let mut folders = server.host.folders.lock().unwrap();
            let shared = folders[MUSIC][0].clone();
            folders.get_mut(RECORDS).unwrap().push(shared);
        }
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        let (music, _given) = content_switch::music_page(&player);
        player.library.set_show_adult(true);
        player.sign_in(&server);
        let album = player.album(ALBUM).unwrap();
        assert_eq!(player.albums_on_page(), 3);
        music.play_remote_album(&album, 0, false, false);
        player.settle();
        let song = player.stream();
        player.is_on_screen(&song);
        refuse(&server, &[&album.root_id]);
        player.library.open_root(&album.root_id);
        player.settle();
        music.update();
        assert_eq!(player.stream(), song);
        assert_eq!(music.chip().unwrap().title, "A Song");
        let remaining = player.album(ALBUM).unwrap();
        assert_ne!(remaining.root_id, album.root_id);
        assert!(content_switch::found(&music).contains(&"An Album".to_owned()));
        player.open_local("between.mkv");
        music.play_remote_album(&remaining, 0, false, false);
        player.settle();
        assert_eq!(player.stream(), song);
        player.is_on_screen(&player.stream());
        refuse(&server, &[&album.root_id, &remaining.root_id]);
        player.library.open_root(&remaining.root_id);
        player.settle();
        assert!(player.album(ALBUM).is_none());
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_waiting_queue_title_keeps_the_library_chosen_after_an_outage() {
    on_gtk_thread(|| {
        let server = three_libraries();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        let profile = player.library.playlist_profile.borrow().clone().unwrap();
        let rows = [FILM, OTHER].map(|id| {
            let reference = okp_core::queue_resume::JellyfinRef {
                profile: profile.clone(),
                item: id.parse().unwrap(),
                edition: "edit1".to_owned(),
            };
            PlaylistItem::Url(reference.unavailable_row())
        });
        let list = okp_core::playlist::Playlist::from_items(rows.to_vec(), Some(&rows[0]), false);
        player.state.borrow_mut().playlist = SessionPlaylist::from(list);
        server.host.away.store(true, Ordering::SeqCst);
        player.library.set_show_adult(true);
        player.settle();
        server.host.away.store(false, Ordering::SeqCst);
        let policies = asked(&server, "/UserViews");
        player.library.open_root(MUSIC);
        assert_eq!(player.library.policy_sent.get(), Some(false));
        crate::playlist_ops::jump_playlist_index(&player.state, 1);
        player.settle();
        assert_eq!(player.path(), ["Music"]);
        assert_eq!(player.listed(), 2);
        assert_eq!(asked(&server, "/UserViews"), policies + 1);
        assert_eq!(
            player.library.playing_item(&player.stream()).as_deref(),
            Some(OTHER)
        );
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn closed_policy_reason_reaches_the_viewer_and_phone() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        server.host.away.store(true, Ordering::SeqCst);
        let reason = "Outside the allowed hours.";
        player.library.policy_error.replace(Some(reason.into()));
        let heard = Rc::new(RefCell::new(String::new()));
        let reply = Rc::clone(&heard);
        let phone = PhonePlay::new(
            || true,
            move |message| *reply.borrow_mut() = message.to_owned(),
        );
        player
            .library
            .open_video(FILM.into(), None, VideoStart::Beginning, Some(phone));
        player.settle();
        assert_eq!(heard.borrow().as_str(), reason);
        assert_eq!(player.library.notice.text().as_str(), reason);
    });
}

/// The Music page and Play need the same pages, whether the cover or its badge was first.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_long_album_is_read_once_for_the_page_and_play() {
    on_gtk_thread(|| {
        for play_first in [false, true] {
            let server = two_films_and_an_album();
            let mut songs = vec![json!({"Id":SONG,"Name":"First","Type":"Audio","AlbumId":ALBUM})];
            songs.extend((1..37).map(|n| {
                json!({"Id":format!("000000000000000000000000000b{n:04}"),
                    "Name":format!("Song {n}"),"Type":"Audio","AlbumId":ALBUM})
            }));
            server
                .host
                .folders
                .lock()
                .unwrap()
                .insert(ALBUM.to_owned(), songs);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            let listed = Rc::new(Cell::new(0));
            let page = || {
                let listed = Rc::clone(&listed);
                player.library.load_music_album_tracks(
                    MUSIC.to_owned(),
                    ALBUM.to_owned(),
                    move |tracks| {
                        listed.set(tracks.unwrap_or_default().len());
                    },
                );
            };
            let play = || {
                player.library.read_and_play_album(
                    MUSIC.to_owned(),
                    ALBUM.to_owned(),
                    0,
                    false,
                    false,
                    |_| {},
                )
            };
            if play_first {
                play();
                page();
            } else {
                page();
                play();
            }
            player.settle();
            assert_eq!(asked(&server, &format!("parentId={ALBUM}")), 2);
            assert_eq!(listed.get(), 37);
            assert_eq!(player.told("Check the Jellyfin"), 0);
            assert!(player.stream().ends_with("/Music.audio"));
            player.is_on_screen(&player.stream());
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_library_retries_a_failed_policy_inside_a_private_session() {
    on_gtk_thread(|| {
        let server = two_films_and_an_album();
        let folder = tempfile::tempdir().unwrap();
        let player = Player::plain_start(folder.path());
        player.sign_in(&server);
        server.host.away.store(true, Ordering::SeqCst);
        player.library.set_show_adult(true);
        player.settle();
        assert!(player.library.policy_owed.get());
        player.set_private(true);
        server.host.away.store(false, Ordering::SeqCst);
        player.library.open_root(MUSIC);
        player.settle();
        assert!(!player.library.policy_owed.get());
        assert!(player.library.private_policy.get());
        assert_eq!(player.listed(), 2);
        player.set_private(false);
        player.settle();
        assert!(!player.library.private_policy.get());
    });
}
