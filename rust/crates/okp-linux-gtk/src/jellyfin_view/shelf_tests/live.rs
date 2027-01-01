//! A film that was added to the server appears in the pages that are open (#1917).
use super::*;

const NEW: &str = "00000000000000000000000000000955";

fn number(n: usize) -> String {
    format!("0000000000000000000000000000b{n:03}")
}

/// A library of films. The server tells what changes in it.
fn a_library(films: usize) -> Server {
    let films: Vec<_> = (0..films)
        .map(|n| film(&number(n), &format!("Film {:03}", n * 10)))
        .collect();
    let server = Server::start(films.clone());
    server.host.deaf.store(false, Ordering::SeqCst);
    let view = json!({"Id":MOVIES,"Name":"Movies","Type":"CollectionFolder",
        "CollectionType":"movies","IsFolder":true});
    *server.host.more_views.lock().unwrap() = vec![view];
    let mut folders = server.host.folders.lock().unwrap();
    folders.insert(MOVIES.to_owned(), films);
    drop(folders);
    server
}

impl Server {
    fn listens(&self, player: &Player) {
        player.until("the player listens", || {
            !self.host.peers.lock().unwrap().is_empty()
        });
    }

    /// `change` the library, and say so.
    fn library_changed(&self, event: &str, id: &str, change: impl FnOnce(&mut Vec<Value>)) {
        {
            let mut folders = self.host.folders.lock().unwrap();
            let films = folders.get_mut(MOVIES).unwrap();
            change(films);
            // The last one that came is the newest.
            *self.host.items.lock().unwrap() = films.iter().rev().cloned().collect();
            films.sort_by_key(|film| film["Name"].as_str().unwrap().to_owned());
        }
        let message = json!({"MessageType":"LibraryChanged",
            "Data":{(event):[id],"CollectionFolders":[MOVIES]}});
        let mut peers = self.host.peers.lock().unwrap();
        let peer = peers.last_mut().unwrap();
        peer.send(tungstenite::Message::text(message.to_string()))
            .unwrap();
    }
}

fn cards(player: &Player) -> Vec<gtk::FlowBoxChild> {
    let grid = &player.library.grid;
    (0..)
        .map_while(|index| grid.child_at_index(index))
        .collect()
}

fn names(player: &Player) -> Vec<String> {
    let model = player.library.model.borrow();
    let rows = &model.path.last().unwrap().entries;
    rows.iter().map(|row| entry_title(row).to_owned()).collect()
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_new_film_comes_between_the_cards_that_are_there() {
    on_gtk_thread(|| {
        let server = a_library(20);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        server.listens(&player);
        player.library.open_root(MOVIES);
        player.settle();
        let before = cards(&player);
        assert_eq!(before.len(), 20);
        let begun = Instant::now();
        server.library_changed("ItemsAdded", NEW, |films| films.push(film(NEW, "Film 155")));
        player.until("the new film", || names(&player).len() == 21);
        assert!(
            begun.elapsed() < Duration::from_secs(2),
            "{:?}",
            begun.elapsed()
        );
        player.settle();
        assert_eq!(names(&player)[16], "Film 155");
        let mut after = cards(&player);
        assert_eq!(after.len(), 21);
        after.remove(16);
        assert!(after == before, "the other cards were drawn anew");
        let model = player.library.model.borrow();
        // From the middle of a library it is the first on Home, not one of the many behind.
        assert_eq!(model.home_movies[0].id, NEW);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_filter_and_a_chosen_order_hold_when_films_come_and_go() {
    on_gtk_thread(|| {
        let server = a_library(20);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        server.listens(&player);
        player.library.open_root(MOVIES);
        player.settle();
        player.library.model.borrow_mut().sort = LibrarySort::NameDescending;
        player.library.toolbar.filter.set_text("Film 1");
        player.until("the filter", || cards(&player).len() == 10);
        // The server has looked for it as well, and found the same films.
        player.until("the search", || {
            let model = player.library.model.borrow();
            model
                .found
                .as_ref()
                .is_some_and(|found| found.rows.len() == 10)
        });
        player.settle();
        let before = cards(&player);
        server.library_changed("ItemsAdded", NEW, |films| films.push(film(NEW, "Film 155")));
        player.until("the new film", || names(&player).len() == 21);
        player.settle();
        let mut after = cards(&player);
        assert_eq!(after.len(), 11);
        after.remove(4); // behind 190, 180, 170 and 160
        assert!(after == before);
        assert_eq!(player.library.toolbar.filter.text(), "Film 1");

        let gone = number(19);
        server.library_changed("ItemsRemoved", &gone, |films| {
            films.retain(|film| film["Id"] != gone.as_str());
        });
        player.until("the film to go", || names(&player).len() == 20);
        player.settle();
        let after = cards(&player);
        assert_eq!(after.len(), 10);
        assert!(!after.contains(&before[0]) && after.contains(&before[1]));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_that_cannot_be_patched_is_read_again_behind_its_cards() {
    on_gtk_thread(|| {
        let server = a_library(50);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        server.listens(&player);
        player.library.open_root(MOVIES);
        player.settle();
        player.library.load_more();
        player.settle();
        let before = cards(&player);
        assert_eq!(before.len(), 50);
        // The client does not know these rows any more.
        player.library.model.borrow_mut().path[0].since = Some(u64::MAX);
        server.library_changed("ItemsAdded", NEW, |films| films.push(film(NEW, "Film 055")));
        let least = Cell::new(usize::MAX);
        player.until("the new film", || {
            least.set(least.get().min(cards(&player).len()));
            names(&player).len() == 51
        });
        assert_eq!(least.get(), 50, "the page was empty meanwhile");
        player.settle();
        let mut after = cards(&player);
        after.remove(6);
        assert!(after == before, "the other cards were drawn anew");
        assert_eq!(player.library.model.borrow().path[0].next, None);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_server_that_is_away_takes_nothing_off_home() {
    on_gtk_thread(|| {
        let server = a_library(5);
        server.change(&number(1), |film| *film = reported(film.clone(), 60.0));
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        let home = || player.library.model.borrow().home_movies.clone();
        let before = home();
        let begun: Vec<_> = before.iter().filter(|film| film.continues).collect();
        assert_eq!((begun.len(), before.len()), (1, 5));
        assert_eq!(begun[0].id, number(1), "and not among the new ones too");
        server.host.away.store(true, Ordering::SeqCst);
        player.library.load_shelves();
        player.settle();
        assert!(home() == before);
    });
}

/// A folder whose rows the client does not know any more.
fn unknown(player: &Player) -> Value {
    player.library.model.borrow_mut().path[0].since = Some(UNKNOWN);
    json!({"root":MOVIES, "parent":MOVIES})
}

fn asked(server: &Server, what: &str) -> usize {
    let lines = server.host.lines.lock().unwrap();
    lines.iter().filter(|line| line.contains(what)).count()
}

/// The server names a film before it has its poster.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_poster_that_comes_later_takes_the_place_of_a_frame() {
    on_gtk_thread(|| {
        let server = a_library(3);
        server.change(&number(1), |film| film["ImageTags"] = json!({}));
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        server.listens(&player);
        player.settle();
        let id = number(1);
        let frame = gdk::MemoryTexture::new(
            1,
            1,
            gdk::MemoryFormat::R8g8b8,
            &glib::Bytes::from_static(&[1, 2, 3]),
            3,
        );
        {
            let mut model = player.library.model.borrow_mut();
            model.requested_art.insert(id.clone());
            model.textures.insert(id.clone(), frame.upcast());
        }
        let poster = format!("/Items/{id}/Images/Primary");
        assert_eq!(asked(&server, &poster), 0);
        server.library_changed("ItemsUpdated", &id, |films| {
            let film = films.iter_mut().find(|film| film["Id"] == id.as_str());
            film.unwrap()["ImageTags"] = json!({"Primary":"the poster"});
        });
        player.until("the poster", || asked(&server, &poster) > 0);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn home_asks_again_for_the_newest_films_that_did_not_come() {
    on_gtk_thread(|| {
        let server = a_library(3);
        server.host.no_newest.store(true, Ordering::SeqCst);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        assert!(player.library.model.borrow().home_movies.is_empty());
        server.host.no_newest.store(false, Ordering::SeqCst);
        player.until("the newest films", || {
            player.library.model.borrow().home_movies.len() == 3
        });
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_that_was_read_behind_the_page_can_be_read_on() {
    on_gtk_thread(|| {
        let server = a_library(50);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        player.library.open_root(MOVIES);
        player.settle();
        for away in [false, true] {
            let folder = unknown(&player);
            server.host.away.store(away, Ordering::SeqCst);
            player.library.read_behind(&folder);
            player.library.show_loading(); // as Back does
            player.settle();
            assert!(!player.library.status.is_visible(), "Loading… stays");
            assert!(player.library.more_button.is_sensitive());
        }
        // What failed is read again soon, and not from where the rows end.
        server.host.away.store(false, Ordering::SeqCst);
        player.until("the rows", || {
            player.library.model.borrow().path[0].since != Some(UNKNOWN)
        });
        player.library.load_more();
        player.settle();
        let rows = names(&player);
        let once: HashSet<_> = rows.iter().collect();
        assert_eq!((rows.len(), once.len()), (50, 50));
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_change_while_a_folder_is_read_has_it_read_once_more() {
    on_gtk_thread(|| {
        let server = a_library(5);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        player.library.open_root(MOVIES);
        player.settle();
        let folder = unknown(&player);
        let read = || asked(&server, &format!("parentId={MOVIES}"));
        let before = read();
        player.library.read_behind(&folder);
        player.settle();
        let once = read() - before;
        assert!(once > 0);
        unknown(&player);
        player.library.read_behind(&folder);
        player.library.read_behind(&folder);
        player.settle();
        assert_eq!(read() - before, 3 * once);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_private_viewer_does_not_listen_and_sees_afterwards_what_came() {
    on_gtk_thread(|| {
        let server = a_library(3);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        server.listens(&player);
        assert!(crate::playback::switch_private_session(&player.state));
        player.until("the end of the connection", || {
            let mut peers = server.host.peers.lock().unwrap();
            let peer = peers.last_mut().unwrap();
            let wait = Some(Duration::from_millis(20));
            peer.get_ref().set_read_timeout(wait).unwrap();
            // The time that is up is no end.
            matches!(peer.read(), Err(error) if !matches!(&error, tungstenite::Error::Io(error)
                if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)))
        });
        server.host.peers.lock().unwrap().clear();
        server
            .host
            .items
            .lock()
            .unwrap()
            .insert(0, film(NEW, "Film 155"));
        assert!(!crate::playback::switch_private_session(&player.state));
        server.listens(&player);
        player.until("the new film", || {
            let model = player.library.model.borrow();
            model.home_movies.iter().any(|film| film.id == NEW)
        });
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_new_client_is_listened_to_as_well() {
    on_gtk_thread(|| {
        let server = a_library(3);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::plain_start(directory.path());
        player.library.unusable_client.set(true);
        player.library.renew_client();
        player.sign_in(&server);
        server.listens(&player);
        server.library_changed("ItemsAdded", NEW, |films| films.push(film(NEW, "Film 155")));
        player.until("the new film", || {
            let model = player.library.model.borrow();
            model.home_movies.iter().any(|film| film.id == NEW)
        });
    });
}

/// Nobody knows which library a begun film is in, so none of them is named until it is read again.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_begun_film_of_a_library_that_is_closed_leaves_home_at_once() {
    on_gtk_thread(|| {
        let server = a_library(3);
        server.change(&number(1), |film| *film = reported(film.clone(), 60.0));
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        let home = || player.library.model.borrow().home_movies.clone();
        assert!(home().iter().any(|film| film.continues));
        server
            .host
            .refused
            .lock()
            .unwrap()
            .insert(MOVIES.to_owned());
        player.library.open_root(MOVIES);
        player.settle();
        assert!(home().is_empty(), "{:?}", home().len());
        server.host.refused.lock().unwrap().clear();
        player.library.open_root(MOVIES);
        player.settle();
        assert!(home().iter().any(|film| film.continues));
        assert_eq!(home().len(), 3);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_that_is_opened_anew_while_it_was_read_again_can_be_read_on() {
    on_gtk_thread(|| {
        let server = a_library(90);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        player.library.open_root(MOVIES);
        player.settle();
        player.library.load_more();
        player.settle();
        assert_eq!(names(&player).len(), 72);
        let folder = unknown(&player);
        player.library.read_behind(&folder);
        player.library.open_root(MOVIES);
        player.settle();
        assert_eq!(names(&player).len(), 36);
        for rows in [72, 90] {
            player.library.load_more();
            player.settle();
            assert_eq!(names(&player).len(), rows);
        }
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_frame_that_is_ready_too_late_does_not_cover_the_poster() {
    on_gtk_thread(|| {
        let server = a_library(3);
        server.change(&number(1), |film| film["ImageTags"] = json!({}));
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        server.listens(&player);
        player.settle();
        let id = number(1);
        // The player makes a frame of its own first.
        player.until("the first frame", || {
            let model = player.library.model.borrow();
            !model.making_still && model.still_queue.is_empty()
        });
        {
            let mut model = player.library.model.borrow_mut();
            (model.making_still, model.still_of) = (true, (id.clone(), false));
        }
        server.library_changed("ItemsUpdated", &id, |films| {
            let film = films.iter_mut().find(|film| film["Id"] == id.as_str());
            film.unwrap()["ImageTags"] = json!({"Primary":"the poster"});
        });
        let poster = format!("/Items/{id}/Images/Primary");
        player.until("the poster", || asked(&server, &poster) > 0);
        player.settle();
        let now = |player: &Player| player.library.model.borrow().textures.get(&id).cloned();
        let before = now(&player);
        let frame = gdk::MemoryTexture::new(
            1,
            1,
            gdk::MemoryFormat::R8g8b8,
            &glib::Bytes::from_static(&[1, 2, 3]),
            3,
        );
        let frame = glib::base64_encode(&frame.save_to_png_bytes());
        let reply = json!({"images":{(id.as_str()):frame.as_str()}});
        player.library.still_done(&reply);
        assert_eq!(now(&player), before);
        assert!(!player.library.model.borrow().making_still);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_was_played_last_is_asked_for_again_when_it_did_not_come() {
    on_gtk_thread(|| {
        let server = a_library(3);
        server.host.no_played.store(true, Ordering::SeqCst);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        let before = asked(&server, "DatePlayed");
        assert!(before > 0);
        server.host.no_played.store(false, Ordering::SeqCst);
        player.until("another question", || asked(&server, "DatePlayed") > before);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_private_viewer_asks_for_no_news() {
    on_gtk_thread(|| {
        let server = a_library(3);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        player.settle();
        player.state.borrow_mut().private_session = true;
        player.library.live.seen.set(u64::MAX);
        player.library.news_came();
        assert!(!player.library.live.asked.get());
        player.state.borrow_mut().private_session = false;
        player.library.news_came();
        assert!(player.library.live.asked.get());
        player.settle();
    });
}

/// The film stands on Home too, and that list is older.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_poster_that_is_gone_from_one_list_is_not_kept() {
    on_gtk_thread(|| {
        let server = a_library(3);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        player.library.open_root(MOVIES);
        player.settle();
        let mut model = player.library.model.borrow_mut();
        let before = model.covers();
        let row = &mut model.path[0].entries[0];
        let id = row["id"].as_str().unwrap().to_owned();
        for title in ["/artworkTag", "/video/artworkTag"] {
            if let Some(tag) = row.pointer_mut(title) {
                *tag = Value::Null;
            }
        }
        assert_eq!(model.renew_covers(&before), [id]);
        let now = model.covers();
        assert!(model.renew_covers(&now).is_empty(), "asked for without end");
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn news_that_waited_until_the_viewer_was_private_are_asked_for_afterwards() {
    on_gtk_thread(|| {
        let server = a_library(3);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        player.settle();
        let live = &player.library.live;
        live.seen.set(u64::MAX);
        player.library.news_came();
        assert!(live.asked.get());
        player.state.borrow_mut().private_session = true;
        player.until("its turn", || !live.asked.get());
        player.settle();
        assert_eq!(live.seen.get(), u64::MAX, "it was asked for");
        player.state.borrow_mut().private_session = false;
        player.library.private_switched(false);
        player.until("the news", || live.seen.get() != u64::MAX);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_was_found_goes_at_once_when_the_poll_says_that_other_folders_hide() {
    on_gtk_thread(|| {
        let server = a_library(20);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        player.library.open_root(MOVIES);
        player.settle();
        player.library.toolbar.filter.set_text("Film 1");
        let rows = || {
            let model = player.library.model.borrow();
            model.found.as_ref().map_or(0, |found| found.rows.len())
        };
        player.until("the search", || rows() == 10);
        player.settle();
        player.library.model.borrow_mut().hidden_set = 99; // another one than the client has
        let library = &player.library;
        library.follow_folders(library.shelf_turn.get(), false);
        let left = Cell::new(usize::MAX);
        player.until("the answer", || {
            let told = library.model.borrow().hidden_set != 99;
            if told {
                left.set(rows());
            }
            told
        });
        assert_eq!(left.get(), 0);
        player.until("the search again", || rows() == 10);
    });
}

/// The first list did not come, and a search showed what it could prove by itself.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_was_found_goes_at_once_with_the_first_list_of_folders() {
    on_gtk_thread(|| {
        let server = a_library(20);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        player.library.open_root(MOVIES);
        player.settle();
        player.library.toolbar.filter.set_text("Film 1");
        let library = &player.library;
        let rows = || {
            let model = library.model.borrow();
            model.found.as_ref().map_or(0, |found| found.rows.len())
        };
        player.until("the search", || rows() == 10);
        player.settle();
        library.model.borrow_mut().hidden_set = 0;
        library.follow_folders(library.shelf_turn.get(), false);
        let left = Cell::new(usize::MAX);
        player.until("the answer", || {
            let told = library.model.borrow().hidden_set != 0;
            if told {
                left.set(rows());
            }
            told
        });
        assert_eq!(left.get(), 0);
        player.until("the search again", || rows() == 10);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn the_cards_of_an_open_folder_stay_and_keep_the_focus_when_other_folders_hide() {
    on_gtk_thread(|| {
        let server = a_library(20);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        player.library.open_root(MOVIES);
        player.settle();
        let library = &player.library;
        let window = gtk::Window::builder()
            .default_width(1200)
            .default_height(800)
            .child(&library.page)
            .build();
        window.present();
        player.settle();
        for filter in ["", "Film 1"] {
            library.toolbar.filter.set_text(filter);
            let found = || {
                let model = library.model.borrow();
                model.found.as_ref().map_or(0, |found| found.rows.len())
            };
            let wanted = if filter.is_empty() { (20, 0) } else { (10, 10) };
            player.until("the cards", || (cards(&player).len(), found()) == wanted);
            player.settle();
            let before = cards(&player);
            let button = crate::tests::find_descendant::<gtk::Button>(before[3].upcast_ref());
            assert!(button.expect("a card is a button").grab_focus());
            let held = || {
                let focus = gtk::prelude::GtkWindowExt::focus(&window);
                focus.is_some_and(|it| it == before[3] || it.is_ancestor(&before[3]))
            };
            assert!(held(), "{filter:?}");
            library.model.borrow_mut().hidden_set = 99; // another one than the client has
            library.follow_folders(library.shelf_turn.get(), false);
            player.until("the answer and the search after it", || {
                assert!(cards(&player) == before, "{filter:?}: a card went");
                assert!(held(), "{filter:?}: the focus went");
                library.model.borrow().hidden_set != 99 && found() == wanted.1
            });
            player.settle();
            assert!(cards(&player) == before && held(), "{filter:?}");
        }
        window.destroy();
    });
}

/// The queue was made when the song was chosen. The list that it is from can change as it likes.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn songs_that_come_and_go_above_the_playing_one_leave_the_queue_as_it_was() {
    on_gtk_thread(|| {
        let server = a_library(3);
        let song = |mut row: Value| {
            row["Type"] = "Audio".into();
            row["MediaType"] = "Audio".into();
            row
        };
        {
            let mut folders = server.host.folders.lock().unwrap();
            let rows = folders.get_mut(MOVIES).unwrap();
            *rows = rows.drain(..).map(song).collect();
            *server.host.items.lock().unwrap() = rows.clone();
        }
        let directory = tempfile::tempdir().unwrap();
        let player = start_player(&server, directory.path());
        server.listens(&player);
        player.library.open_root(MOVIES);
        player.settle();
        let second = player.library.model.borrow().path[0].entries[1].clone();
        player.library.play_song(&second);
        let queue = || {
            let state = player.state.borrow();
            let list = state.playlist.list();
            let title = |item| state.playlist.entry_title(item).unwrap_or_default();
            let rows: Vec<_> = list.items().iter().map(title).collect();
            (rows, state.current_url.clone())
        };
        player.until("the songs are queued", || queue().0.len() == 3);
        player.settle();
        let before = queue();
        assert_eq!(before.0, ["Film 000", "Film 010", "Film 020"]);
        assert!(before.1.is_some());

        server.library_changed("ItemsAdded", NEW, |rows| {
            rows.push(song(film(NEW, "Film 005")));
        });
        player.until("the new song is in the list", || names(&player).len() == 4);
        player.settle();
        assert!(queue() == before, "a song came above the playing one");
        server.library_changed("ItemsRemoved", &number(0), |rows| {
            rows.retain(|row| row["Id"] != number(0));
        });
        player.until("the first song is gone", || names(&player).len() == 3);
        player.settle();
        assert!(queue() == before, "a song above the playing one went");

        let third = player.state.borrow().playlist.list().items()[2].clone();
        go_to_next_row(&player);
        let PlaylistItem::Url(third) = third else {
            panic!("a song of the server has an address");
        };
        player.until("the third song is next", || {
            queue().1.as_ref() == Some(&third)
        });
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_that_could_not_be_read_again_is_asked_for_until_it_follows_the_server_again() {
    on_gtk_thread(|| {
        let server = a_library(5);
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        server.listens(&player);
        player.library.open_root(MOVIES);
        player.settle();
        let before = cards(&player);
        server.host.away.store(true, Ordering::SeqCst);
        player.library.read_behind(&unknown(&player));
        player.settle();
        let since = || player.library.model.borrow().path[0].since;
        assert_eq!(since(), Some(UNKNOWN));
        assert!(cards(&player) == before, "the films stay");
        server.host.away.store(false, Ordering::SeqCst);
        player.until("it is read by itself", || since() != Some(UNKNOWN));
        player.settle();
        let add = |rows: &mut Vec<Value>| rows.push(film(NEW, "Film 055"));
        server.library_changed("ItemsAdded", NEW, add);
        player.until("the next film", || names(&player).len() == 6);
    });
}

/// The server says that a folder hides now, and does not answer the search that follows.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn what_the_news_hide_leaves_an_open_search_that_cannot_be_asked_again() {
    on_gtk_thread(|| {
        let server = a_library(5);
        let beach = format!("{:032x}", 0x72);
        let folder = json!({"Id":beach,"Name":"Beach","Type":"Folder","IsFolder":true});
        *server.host.all_folders.lock().unwrap() = vec![folder];
        {
            let mut folders = server.host.folders.lock().unwrap();
            let rows = folders.get_mut(MOVIES).unwrap();
            rows[1]["ParentId"] = beach.clone().into();
            *server.host.items.lock().unwrap() = rows.clone();
        }
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        server.listens(&player);
        player.library.open_root(MOVIES);
        player.settle();
        player.library.toolbar.filter.set_text("Film");
        let found = || {
            let model = player.library.model.borrow();
            let found = model.found.as_ref();
            found.map_or_else(HashSet::new, |found| found.ids())
        };
        player.until("the search", || found().len() == 5);
        player.settle();
        assert!(found().contains(&number(1)));
        let set = || player.library.model.borrow().hidden_set;
        let before = set();
        server.host.no_search.store(true, Ordering::SeqCst);
        server.host.all_folders.lock().unwrap()[0]["Tags"] = json!(["Adult"]);
        server.library_changed("ItemsUpdated", &number(1), |_| {});
        let left = Cell::new(true);
        player.until("another folder hides", || {
            let told = set() != before;
            if told {
                left.set(found().contains(&number(1)));
            }
            told
        });
        assert!(!left.get(), "it goes before the search is asked again");
        player.settle();
        assert!(
            !found().contains(&number(1)),
            "a failed search brought it back"
        );
    });
}

/// A library on the disk, while the server does not list its folders. It does not say where the second
/// row is, which has a folder of its own: otherwise the first one would vouch for it.
fn a_library_with_an_unchecked_row(rows: usize, change: impl Fn(usize, &mut Value)) -> Server {
    let server = a_library(rows);
    let disk = format!("{:032x}", 0x71);
    let own = format!("{:032x}", 0x72);
    *server.host.all_folders.lock().unwrap() = vec![
        json!({"Id":disk,"Name":"Disk","Type":"Folder","IsFolder":true}),
        json!({"Id":own,"Name":"Own","Type":"Folder","IsFolder":true}),
    ];
    {
        let mut folders = server.host.folders.lock().unwrap();
        let rows = folders.get_mut(MOVIES).unwrap();
        for (index, row) in rows.iter_mut().enumerate() {
            row["ParentId"] = if index == 1 { &own } else { &disk }.clone().into();
            change(index, row);
        }
        *server.host.items.lock().unwrap() = rows.clone();
    }
    server.host.fail_folders.store(true, Ordering::SeqCst);
    server.host.unplaced.lock().unwrap().insert(number(1));
    server
}

fn retry_labels(player: &Player) -> Vec<String> {
    let buttons = crate::tests::descendants_with_class(
        player.library.retry_pages.upcast_ref(),
        "okp-library-secondary-btn",
    );
    let buttons = buttons
        .into_iter()
        .filter_map(|it| it.downcast::<gtk::Button>().ok());
    buttons
        .filter_map(|button| button.label())
        .map(Into::into)
        .collect()
}

/// The news have a folder read again behind its cards. What it says of itself is that of the new reading.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_that_is_read_again_says_whether_it_has_to_be_reloaded() {
    on_gtk_thread(|| {
        let server = a_library_with_an_unchecked_row(40, |_, _| {});
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        player.library.open_root(MOVIES);
        player.settle();
        player.library.load_more();
        player.settle();
        assert_eq!(names(&player).len(), 39);
        let marks = || {
            let model = player.library.model.borrow();
            let folder = &model.path[0];
            (
                folder.reload_folder,
                folder.partial.keys().copied().collect::<Vec<_>>(),
            )
        };
        assert_eq!(marks(), (true, vec![0]));
        {
            let folder = &mut player.library.model.borrow_mut().path[0];
            (folder.reload_folder, folder.partial) = (false, Default::default());
        }
        // The second page is complete, the first one is not.
        player.library.read_behind(&unknown(&player));
        player.settle();
        assert_eq!(marks(), (true, vec![0]));
        assert_eq!(retry_labels(&player), ["Reload folder"]);

        server.host.unplaced.lock().unwrap().clear();
        player.library.read_behind(&unknown(&player));
        player.settle();
        assert_eq!(names(&player).len(), 40);
        assert_eq!(marks(), (false, Vec::new()));
        assert!(retry_labels(&player).is_empty());
    });
}

/// The queue has its songs for itself. In a folder with films among them no song can be pressed here.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_folder_that_is_reloaded_while_its_songs_play_keeps_the_next_song() {
    on_gtk_thread(|| {
        let server = a_library_with_an_unchecked_row(5, |_, row| {
            row["Type"] = "Audio".into();
            row["MediaType"] = "Audio".into();
        });
        let directory = tempfile::tempdir().unwrap();
        let player = start_player(&server, directory.path());
        player.library.open_root(MOVIES);
        player.settle();
        assert!(player.library.model.borrow().path[0].reload_folder);
        let first = player.library.model.borrow().path[0].entries[0].clone();
        player.library.play_song(&first);
        let queue = || {
            let state = player.state.borrow();
            let items = state.playlist.list().items().to_vec();
            (items, state.current_url.clone())
        };
        player.until("the songs are queued", || queue().0.len() == 4);
        player.settle();
        let before = queue();
        server.host.unplaced.lock().unwrap().clear();
        player.library.read_folder_page(Some(0));
        player.settle();
        assert_eq!(names(&player).len(), 5);
        assert!(!player.library.model.borrow().path[0].reload_folder);
        assert!(queue() == before, "the queue is another one");
        go_to_next_row(&player);
        let PlaylistItem::Url(second) = &before.0[1] else {
            panic!("a song of the server has an address");
        };
        player.until("the second song is next", || {
            queue().1.as_ref() == Some(second)
        });
    });
}

/// The queue of the last start waits for Play, and the library is followed again. What the server tells
/// belongs to the pages, and the queue stays as it is. So does one that comes back after a private session.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_queue_that_came_back_stays_as_it_was_when_new_films_come() {
    on_gtk_thread(|| {
        let server = a_library(3);
        let watched = reported(film(FILM, "A Night at Sea"), 60.0);
        server.host.items.lock().unwrap().push(watched.clone());
        let mut folders = server.host.folders.lock().unwrap();
        folders.get_mut(MOVIES).unwrap().push(watched);
        drop(folders);
        let directory = tempfile::tempdir().unwrap();
        let place = Player::watched(&server, directory.path());
        server.host.peers.lock().unwrap().clear();

        let player = Player::plain_start(directory.path());
        player.shows_the_film();
        player.sign_in(&server);
        let waits = |player: &Player| {
            crate::queue_resume::poll_queue_resume(&player.state);
            player.paused_at(place)
        };
        player.until("the film is back", || waits(&player));
        server.listens(&player);
        let rows = || player.state.borrow().playlist.list().items().to_vec();
        let (stream, before) = (player.stream(), rows());
        assert_eq!(before.len(), 2);
        let on_home = |id: &str| {
            let model = player.library.model.borrow();
            model.home_movies.iter().any(|film| film.id == id)
        };
        server.library_changed("ItemsAdded", NEW, |films| films.push(film(NEW, "Film 155")));
        player.until("the new film", || on_home(NEW));
        player.settle();
        assert_eq!(player.stream(), stream);
        assert!(rows() == before, "the queue has changed");
        assert!(waits(&player));

        player.state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        assert!(crate::playback::switch_private_session(&player.state));
        player.play_song("guest.wav");
        server.host.peers.lock().unwrap().clear();
        let later = number(900);
        server
            .host
            .items
            .lock()
            .unwrap()
            .insert(0, film(&later, "Film 900"));
        assert!(!crate::playback::switch_private_session(&player.state));
        player.library.resume_queue(None);
        player.until("what came meanwhile", || on_home(&later));
        player.until("the film waits again", || waits(&player));
        let after = rows();
        assert_eq!(after.len(), 2);
        assert!(after[1] == before[1]);
    });
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn new_episodes_follow_recent_on_home_and_play_when_clicked() {
    on_gtk_thread(|| {
        let server = a_library(2);
        let directory = tempfile::tempdir().unwrap();
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(directory.path().join("settings.json")),
            ..PlayerState::default()
        }));
        let window = gtk::ApplicationWindow::builder()
            .default_width(1000)
            .default_height(900)
            .build();
        let toast = Rc::new(crate::StatusToast::new());
        let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
        window.set_child(Some(surface.widget()));
        window.present();
        let player = Player::with(
            &server,
            directory.path(),
            Rc::clone(&state),
            Rc::clone(&surface.library),
        );
        server.listens(&player);
        surface.open_browse(IdlePage::Welcome, &window, state, toast);
        settle_main_loop(20);

        let rails = || {
            crate::tests::descendants_with_class(
                surface.welcome_host.upcast_ref(),
                "okp-home-section-title",
            )
            .into_iter()
            .filter(gtk::Widget::is_mapped)
            .map(|heading| heading.downcast::<gtk::Label>().unwrap())
            .filter(|heading| {
                matches!(
                    heading.text().as_str(),
                    "Recently added" | "New episodes" | "New episodes and videos"
                )
            })
            .collect::<Vec<_>>()
        };
        let names = || rails().iter().map(|label| label.text()).collect::<Vec<_>>();
        assert_eq!(names(), ["Recently added"]);

        let add_recent = |item: Value| {
            let id = item["Id"].as_str().unwrap().to_owned();
            server.library_changed("ItemsAdded", &id, |items| items.push(item));
            player.until("the new title arrives in recent", || {
                let model = player.library.model.borrow();
                model
                    .shelves
                    .recent
                    .first()
                    .is_some_and(|row| row["id"] == id)
            });
            player.settle();
            settle_main_loop(20);
        };
        let add_episode = |id: &str, series: &str, number: u64| {
            let mut episode = film(id, "The episode");
            episode["Type"] = "Episode".into();
            episode["SeriesName"] = series.into();
            episode["SeriesId"] = format!("{number:032x}").into();
            episode["ParentIndexNumber"] = 1.into();
            episode["IndexNumber"] = 3.into();
            add_recent(episode);
        };
        add_episode(EPISODE, "Tides", 21);
        assert_eq!(names(), ["Recently added", "New episodes"]);

        let episode_cards = || {
            let heading = rails().pop().unwrap();
            let section = heading.parent().unwrap().parent().unwrap();
            crate::tests::descendants_with_class(&section, "okp-home-movie-card")
                .into_iter()
                .map(|card| card.downcast::<gtk::Button>().unwrap())
                .collect::<Vec<_>>()
        };
        let before = episode_cards();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].tooltip_text().as_deref(), Some("Tides"));
        assert!(before[0].grab_focus());

        add_episode(NEW, "Harbour", 22);
        let after = episode_cards();
        assert_eq!(after.len(), 2);
        assert_eq!(after[0].tooltip_text().as_deref(), Some("Harbour"));
        assert_eq!(after[1], before[0]);
        assert_eq!(
            gtk::prelude::RootExt::focus(&window),
            Some(after[1].clone().upcast())
        );
        after[0].emit_clicked();
        player.settle();
        let (_, item, _) = okp_core::jellyfin::resume_pin(&player.stream())
            .expect("an item from this server plays");
        assert_eq!(item.simple().to_string(), NEW);

        let video_id = number(22);
        let mut video = film(&video_id, "A home video");
        video["Type"] = "Video".into();
        add_recent(video);
        assert_eq!(names(), ["Recently added", "New episodes and videos"]);
        assert_eq!(
            episode_cards()[0].tooltip_text().as_deref(),
            Some("A home video")
        );

        let remove = |id: &str| {
            server.library_changed("ItemsRemoved", id, |items| {
                items.retain(|item| item["Id"] != id);
            });
            player.until("the title leaves recent", || {
                let model = player.library.model.borrow();
                model.shelves.recent.iter().all(|row| row["id"] != id)
            });
            player.settle();
            settle_main_loop(20);
        };
        remove(&video_id);
        assert_eq!(names(), ["Recently added", "New episodes"]);
        remove(NEW);
        remove(EPISODE);
        assert_eq!(names(), ["Recently added"]);
        window.destroy();
    });
}
