//! A video opened from a folder of the library is queued with the others of it (#1724).
use super::*;

const FOLDER: &str = "00000000000000000000000000000906";

fn clip(id: &str, name: &str) -> Value {
    let mut row = film(id, name);
    row["Type"] = "Video".into();
    row
}

/// A library with a folder of three videos.
pub(super) fn a_folder_of_videos() -> Server {
    let clips = [
        clip(FILM, "Part 1"),
        clip(OTHER, "Part 2"),
        clip(EPISODE, "Part 3"),
    ];
    let server = Server::start(clips.to_vec());
    let view = json!({"Id":MOVIES,"Name":"Fashion","Type":"CollectionFolder",
        "CollectionType":"homevideos","IsFolder":true});
    *server.host.more_views.lock().unwrap() = vec![view];
    let mut folders = server.host.folders.lock().unwrap();
    let folder = json!({"Id":FOLDER,"Name":"Awards 2024","Type":"Folder","IsFolder":true});
    folders.insert(MOVIES.to_owned(), vec![folder]);
    folders.insert(FOLDER.to_owned(), clips.to_vec());
    drop(folders);
    server
}

#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn a_video_of_a_folder_is_followed_by_the_others() {
    on_gtk_thread(|| {
        let server = a_folder_of_videos();
        let directory = tempfile::tempdir().unwrap();
        let player = Player::start(&server, directory.path());
        let silent = [("ao".to_owned(), "null".to_owned())];
        let mut mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
        mpv.start_event_pump();
        player.state.borrow_mut().mpv = Some(mpv);

        player.library.open_root(MOVIES);
        player.settle();
        let rows = player.library.model.borrow().path[0].entries.clone();
        assert_eq!(rows.len(), 1, "{rows:?}");
        player.library.open_folder(&rows[0]);
        player.settle();
        let rows = player.library.model.borrow().path[1].entries.clone();
        assert_eq!(rows.len(), 3, "{rows:?}");
        player
            .library
            .open_details(rows[1].clone(), OTHER.to_owned(), 0.0);
        player.settle();
        let page = player.library.details_box.upcast_ref();
        let play = crate::tests::descendants_with_class(page, "okp-library-primary-btn")
            .into_iter()
            .find_map(|widget| widget.downcast::<gtk::Button>().ok())
            .expect("Play");
        play.emit_clicked();
        player.settle();

        let queue = || {
            let state = player.state.borrow();
            let list = state.playlist.list();
            let names: Vec<_> = list
                .items()
                .iter()
                .map(|item| state.playlist.entry_title(item).unwrap_or_default())
                .collect();
            (names, list.current_index())
        };
        let parts = ["Part 1", "Part 2", "Part 3"].map(str::to_owned).to_vec();
        assert_eq!(queue(), (parts.clone(), Some(1)));

        let position = || {
            let state = player.state.borrow();
            let playback = state.mpv.as_ref().unwrap().observed_playback_state();
            playback.time_pos.unwrap_or(-1.0)
        };
        let seek = |to: f64| {
            let state = player.state.borrow();
            state.mpv.as_ref().unwrap().seek_absolute(to).unwrap();
        };
        player.until("the chosen video plays", || position() > 0.2);
        // Next, and back over the one that was chosen: each opens again.
        for index in [2, 1, 0] {
            seek(60.0);
            player.until("the row is in its middle", || position() > 60.0);
            crate::playlist_ops::jump_playlist_index(&player.state, index);
            player.settle();
            assert_eq!(queue(), (parts.clone(), Some(index)));
            player.until("the other row plays", || (0.2..30.0).contains(&position()));
        }
    });
}

#[test]
fn a_film_at_the_top_of_a_library_opens_alone() {
    let row = |id: &str, kind: &str| {
        let video = (kind != "Photo").then(|| json!({"id":id}));
        json!({"id":id,"title":id,"kind":kind,"folder":false,"video":video})
    };
    let films = [row("a", "Movie"), row("b", "Movie")];
    let order = LibrarySort::Default;
    assert!(folder_queue(&films, "a", false, order).is_empty());
    assert_eq!(folder_queue(&films, "a", true, order), ["a", "b"]);
    let clips = [row("b", "Video"), row("p", "Photo"), row("a", "Video")];
    assert_eq!(folder_queue(&clips, "a", false, order), ["b", "a"]);
    let by_name = LibrarySort::NameAscending;
    assert_eq!(folder_queue(&clips, "a", false, by_name), ["a", "b"]);
    assert!(folder_queue(&clips, "elsewhere", true, order).is_empty());
}
