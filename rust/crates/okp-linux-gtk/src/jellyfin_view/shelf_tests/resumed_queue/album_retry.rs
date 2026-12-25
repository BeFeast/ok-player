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
            player.later(24 * 3600);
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
        player.later(24 * 3600);
        assert_eq!(player.library.albums_tries.get(), 0);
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
            player.later(24 * 3600);
        }
        let last = policies();
        assert!((3..=8).contains(&last), "{last}");
    });
}
