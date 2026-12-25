//! The Music page and the Library read the same list of albums, each at its own place, and the viewer
//! does not wait for what did not come (#1628, #1636).

use super::*;

const ALBUMS: usize = 100;

fn many_albums() -> Server {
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

    fn listed(&self) -> usize {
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
        for (status, page) in [(500, 0), (500, 72), (403, 0), (403, 72)] {
            let server = many_albums();
            server.host.bad_page.store(page, Ordering::SeqCst);
            server.host.bad_status.store(status, Ordering::SeqCst);
            let folder = tempfile::tempdir().unwrap();
            let player = Player::plain_start(folder.path());
            player.sign_in(&server);
            assert_eq!(player.albums_on_page(), page, "{status}");
            let start = format!("startIndex={page}&");
            let tries = if status == 500 { 2 } else { 1 };
            let of_albums = || {
                let lines = server.host.lines.lock().unwrap();
                let pages = lines.iter().filter(|line| line.contains(&start));
                pages
                    .filter(|line| line.contains(&format!("parentId={MUSIC}")))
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
        server.host.bad_status.store(403, Ordering::SeqCst);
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
        assert_eq!(player.listed(), 2);
        assert_eq!(asked(&server, "/UserViews"), 1);
    });
}

/// The policy did not get through, and the server is back: the viewer does not wait for the next try.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_click_in_the_library_sends_the_policy_that_is_due() {
    on_gtk_thread(|| {
        for by_folder in [false, true] {
            let server = two_films_and_an_album();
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
                if by_folder {
                    player.library.open_folder(&album);
                } else {
                    player.library.open_root(MUSIC);
                }
                player.settle();
            };
            click();
            assert!(player.library.policy_owed.get(), "still away");
            assert!(
                player.library.notice.is_visible(),
                "and the viewer hears it"
            );
            server.host.away.store(false, Ordering::SeqCst);
            click();
            assert!(!player.library.policy_owed.get(), "{by_folder}");
            assert_eq!(player.listed(), 2);
            assert!(!player.library.status.is_visible());
        }
    });
}
