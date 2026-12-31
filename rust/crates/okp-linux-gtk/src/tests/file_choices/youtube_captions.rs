//! The subtitles of YouTube beside the other choices for a video, over the real libmpv and a host on
//! this computer. No test here contacts YouTube.

use super::*;
use crate::youtube_captions::{choose, offers, poll};
use okp_session::youtube_captions::CaptionState;
use okp_test_fixtures::TextHost;
use std::sync::{Mutex, mpsc};

const TEXT: &str = "1\n00:00:00,000 --> 00:00:50,000\nA line\n\n";

impl Player {
    /// The viewer chooses the only row that YouTube has for the open page.
    fn choose_caption(&self) {
        poll(&self.state);
        let row = offers(&[], &self.state.borrow()).remove(0);
        choose(&mut self.state.borrow_mut(), &row);
    }

    /// The title of the first subtitle.
    fn title_on(&self) -> Option<String> {
        let on = self.shown().first?;
        let tracks = self.mpv(Mpv::observed_tracks);
        let mut subtitles = tracks.iter().filter(|it| it.kind == TrackKind::Subtitle);
        subtitles.find(|track| track.id == on)?.title.clone()
    }

    fn has_caption(&self, what: &str) {
        self.until(what, || {
            poll(&self.state);
            for event in self.mpv(Mpv::take_lifecycle_events) {
                if let MpvEvent::CommandReply { request_id, error } = event {
                    complete_subtitle_import(&mut self.state.borrow_mut(), request_id, error);
                }
            }
            self.title_on().as_deref() == Some("YouTube")
        });
    }
}

#[test]
fn a_subtitle_of_youtube_is_on_again_after_a_song_over_the_video() {
    const PAGE: &str = "https://www.youtube.com/watch?v=capsgtk0001";
    let host = TextHost::start(|_| (200, TEXT.to_owned()));
    let captions = [("en", false, host.address("lang=en"))];
    let captions = captions
        .each_ref()
        .map(|(tag, by, url)| (*tag, *by, url.as_str()));
    okp_core::youtube_captions::remember_for_tests(PAGE, &captions);
    let player = Player::with_pages(false);
    player.open_page(PAGE);
    player.choose_caption();
    let last = || {
        let state = player.state.borrow();
        state.settings.last_subtitle_choice().map(str::to_owned)
    };
    assert_eq!(last(), None);
    player.has_caption("it is read and turned on");
    assert_eq!(last().as_deref(), Some("en"), "the next films get it too");

    let song = vec![player.song.clone()];
    assert!(start_lane(&player.state, MediaLane::Music, song, 0, 0.0));
    player.has_loaded(&player.song);
    poll(&player.state); // as the window does all the time
    assert!(offers(&[], &player.state.borrow()).is_empty());
    assert_eq!(swap_lanes(&player.state), LaneReturn::Swapped);
    player.page_loads(PAGE);
    player.has_caption("it is on again");
    assert_eq!(host.asked().len(), 1, "and is not read twice");
}

/// Hold a real engine reply until the test delivers it to the window.
fn subtitle_reply(player: &Player) -> (u64, i32) {
    let reply = std::cell::Cell::new(None);
    player.until("the engine replies to sub-add", || {
        poll(&player.state);
        for event in player.mpv(Mpv::take_lifecycle_events) {
            if let MpvEvent::CommandReply { request_id, error } = event {
                assert!(error >= 0);
                reply.set(Some((request_id, error)));
            }
        }
        reply.get().is_some()
    });
    reply.get().unwrap()
}

#[test]
fn a_caption_confirmed_after_the_song_opens_belongs_only_to_the_video() {
    const PAGE: &str = "https://www.youtube.com/watch?v=capsgtk0003";
    let host = TextHost::start(|_| (200, TEXT.to_owned()));
    let address = host.address("lang=en");
    okp_core::youtube_captions::remember_for_tests(PAGE, &[("en", false, address.as_str())]);
    let player = Player::with_pages(false);
    player.private(true);
    player.open_page(PAGE);
    player.choose_caption();

    // The read has succeeded. Deliver the reply to selection only after the song opens.
    let (id, error) = subtitle_reply(&player);
    assert_eq!(
        complete_subtitle_import(&mut player.state.borrow_mut(), id, error),
        None
    );
    let (selected, error) = subtitle_reply(&player);
    assert_eq!(selected, id);
    player.until("on before the song", || {
        player.title_on().as_deref() == Some("YouTube")
    });

    let song = vec![player.song.clone()];
    assert!(start_lane(&player.state, MediaLane::Music, song, 0, 0.0));
    player.has_loaded(&player.song);
    assert_eq!(
        complete_subtitle_import(&mut player.state.borrow_mut(), selected, error),
        None
    );
    player.has_files(&[], None, None, "the song has no subtitle");

    assert_eq!(swap_lanes(&player.state), LaneReturn::Swapped);
    player.page_loads(PAGE);
    player.has_caption("the chosen subtitle returns with its video");
    assert_eq!(host.asked().len(), 1);
    player.private(false);
    player.open_page(OTHER);
    player.has_files(&[], None, None, "the next video has no subtitle");
    assert_eq!(player.state.borrow().settings.last_subtitle_choice(), None);
}

#[test]
fn a_file_that_the_viewer_adds_while_youtube_answers_stays_on() {
    const PAGE: &str = "https://www.youtube.com/watch?v=capsgtk0002";
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let host = TextHost::start(move |_| {
        let _ = wait.lock().unwrap().recv();
        (200, TEXT.to_owned())
    });
    let address = host.address("lang=en");
    let captions = [("en", false, address.as_str())];
    okp_core::youtube_captions::remember_for_tests(PAGE, &captions);
    let player = Player::with_pages(false);
    player.open_page(PAGE);
    player.choose_caption();
    player.until("YouTube is asked", || host.asked().len() == 1);
    player.add("mine.srt");
    player.has_files(&["mine.srt"], Some("mine.srt"), None, "added");
    let row = offers(&[], &player.state.borrow()).remove(0);
    assert_eq!(row.state, CaptionState::Offered, "nobody waits for it");
    go.send(()).unwrap();
    let since = Instant::now();
    while since.elapsed() < Duration::from_millis(500) {
        poll(&player.state);
        thread::sleep(Duration::from_millis(10));
    }
    player.has_files(&["mine.srt"], Some("mine.srt"), None, "after the answer");
}
