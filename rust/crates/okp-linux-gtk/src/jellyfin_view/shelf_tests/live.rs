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
