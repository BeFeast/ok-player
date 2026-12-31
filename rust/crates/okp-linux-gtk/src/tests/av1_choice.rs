//! The viewer plays one YouTube video in AV1 (#797).

use super::*;
use crate::av1_choice::{Av1Choice, is_chosen, leaves, row, toggle};
use okp_core::url_resolver::{Av1Video, ResolvedUrlStream, UrlResolverMode, parse_yt_dlp_json};

const PAGE: &str = "https://www.youtube.com/watch?v=fixture0797";
const OTHER: &str = "https://www.youtube.com/watch?v=fixture0798";
const PLACE: &str = "https://www.youtube.com/watch?v=fixture0799";

/// The player's own tools, up to date, so that no open waits for a download. yt-dlp finds
/// nothing: the stream comes from the guest resolver of the test.
pub(super) fn install_tools(root: &Path) {
    use okp_core::managed_tools::{ManagedTool, ToolSpec};
    for spec in [ToolSpec::yt_dlp(), ToolSpec::deno()].into_iter().flatten() {
        let name = spec.name;
        let tool = ManagedTool::new(root, spec).executable_path();
        fs::create_dir_all(tool.parent().unwrap()).unwrap();
        okp_test_fixtures::write_executable(&tool, "#!/bin/sh\nexit 1\n");
        let state = root.join("tools").join(name).join("state.json");
        fs::write(state, r#"{"checked_at":4102444800}"#).unwrap();
    }
}

/// Pages that all have the same picture in both. Nothing answers at the addresses.
fn player(root: &Path) -> Rc<RefCell<PlayerState>> {
    install_tools(root);
    let state = PlayerState {
        mpv: Some(Mpv::new().unwrap()),
        history: history::HistoryStore::open_test(root.join("history.json")),
        ..PlayerState::default()
    };
    let state = Rc::new(RefCell::new(state));
    let mut player = state.borrow_mut();
    let resolver = &mut player.url_resolver;
    resolver
        .configure(UrlResolverMode::System, None, Some(3000))
        .unwrap();
    resolver.set_data_dir(Some(root.to_path_buf()));
    resolver.configure_access(false, true);
    let stream = |page: &str| -> ResolvedUrlStream {
        let reply = r#"{"title":"T","duration":600,"requested_formats":[
            {"url":"http://127.0.0.1:9/h264","vcodec":"avc1","acodec":"none","height":1080},
            {"url":"http://127.0.0.1:9/sound","vcodec":"none","acodec":"opus"}]}"#;
        ResolvedUrlStream {
            av1: Some(Av1Video {
                media_url: "http://127.0.0.1:9/av1".to_owned(),
                content_length: None,
                ext: None,
            }),
            ..parse_yt_dlp_json(reply, page).unwrap()
        }
    };
    resolver.set_guest_resolver(Arc::new(move |page, _, _| Some(stream(page))));
    drop(player);
    state
}

/// What plays once the page is resolved, and what the viewer is told.
fn plays(state: &Rc<RefCell<PlayerState>>) -> (&'static str, Option<String>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut told = None;
    while state.borrow().resolved_engine_url.is_none() {
        told = told.or(poll_url_resolution(state));
        assert!(Instant::now() < deadline, "the page was not resolved");
        std::thread::sleep(Duration::from_millis(5));
    }
    let url = state.borrow().resolved_engine_url.clone().unwrap();
    assert!(url.contains("sound"), "with its sound: {url}");
    let track = if url.contains("/av1") { "av1" } else { "h264" };
    assert_eq!(track == "h264", url.contains("/h264"));
    (track, told)
}

fn remembered(state: &Rc<RefCell<PlayerState>>, page: &str) -> Option<bool> {
    let source = PlaylistItem::Url(page.to_owned());
    state.borrow().history.repeat_choices(&source)?.av1
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_video_plays_in_av1_only_when_the_viewer_chose_that_for_it() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        let toast = StatusToast::new();
        assert_eq!(row(&state.borrow()), None, "nothing is open");
        assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
        assert_eq!(plays(&state), ("h264", None));
        let label = "1080p · AV1 (needs a faster computer)".to_owned();
        assert_eq!(row(&state.borrow()), Some((label.clone(), false)));

        toggle(&state, &toast);
        assert_eq!(plays(&state), ("av1", None));
        assert_eq!(row(&state.borrow()), Some((label.clone(), true)));
        assert_eq!(remembered(&state, PAGE), Some(true));

        // The next video starts in H.264 again, and this one comes back in AV1.
        assert_eq!(route_open_url_text(&state, OTHER.to_owned()), None);
        assert_eq!(plays(&state).0, "h264");
        assert_eq!(remembered(&state, OTHER), None);
        assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
        assert_eq!(plays(&state).0, "av1");

        // The engine cannot open it: H.264 plays, and the viewer is told once.
        let failed = state.borrow().resolved_engine_url.clone();
        assert!(fallback_guest_or_kept_stream(&state, failed.as_deref()));
        let told = Some("AV1 did not open. Playing in H.264.".to_owned());
        assert_eq!(plays(&state), ("h264", told));
        assert_eq!(row(&state.borrow()), Some((label, false)));

        // To H.264 for good.
        toggle(&state, &toast);
        assert_eq!(plays(&state).0, "av1", "another try");
        toggle(&state, &toast);
        assert_eq!(plays(&state), ("h264", None));
        assert_eq!(remembered(&state, PAGE), Some(false));
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn av1_plays_by_itself_where_the_graphics_card_decodes_it() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        let toast = StatusToast::new();
        state.borrow_mut().av1_by_itself = Some(true);
        route_open_url_text(&state, PAGE.to_owned());
        assert_eq!(plays(&state), ("av1", None));
        let label = "1080p · AV1".to_owned();
        assert_eq!(row(&state.borrow()), Some((label.clone(), true)));
        assert_eq!(remembered(&state, PAGE), None, "nobody has chosen it");
        assert!(
            !is_chosen(&state.borrow(), PAGE),
            "its saved copy is as good"
        );

        // It does not open: H.264 plays without a word, and the next video begins in AV1 again.
        let failed = state.borrow().resolved_engine_url.clone();
        assert!(fallback_guest_or_kept_stream(&state, failed.as_deref()));
        assert_eq!(plays(&state), ("h264", None));
        assert_eq!(row(&state.borrow()), Some((label, false)));
        route_open_url_text(&state, OTHER.to_owned());
        assert_eq!(plays(&state).0, "av1");
        // This one is not tried again, except when the viewer asks for it.
        route_open_url_text(&state, PAGE.to_owned());
        assert_eq!(plays(&state), ("h264", None));
        toggle(&state, &toast);
        assert_eq!(plays(&state).0, "av1");
        route_open_url_text(&state, OTHER.to_owned());
        assert_eq!(plays(&state).0, "av1");

        // The viewer wants H.264 for this one.
        toggle(&state, &toast);
        assert_eq!(plays(&state), ("h264", None));
        assert_eq!(remembered(&state, OTHER), Some(false));
        route_open_url_text(&state, PAGE.to_owned());
        assert_eq!(plays(&state).0, "av1");
        route_open_url_text(&state, OTHER.to_owned());
        assert_eq!(plays(&state).0, "h264");
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn av1_that_the_processor_has_to_decode_gives_way_to_h264() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        state.borrow_mut().av1_by_itself = Some(true);
        route_open_url_text(&state, PAGE.to_owned());
        assert_eq!(plays(&state).0, "av1");
        let polls = |hwdec: Option<&str>, times| {
            let mut player = state.borrow_mut();
            (0..times).any(|_| leaves(&mut player, hwdec))
        };
        assert!(!polls(Some("no"), 20), "it still loads");
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        assert!(!polls(Some("vaapi"), 20));
        assert!(!polls(None, 20), "no frame yet");
        assert!(!polls(Some("no"), 2), "of the video before");
        assert!(!polls(Some("vaapi"), 1));
        assert!(polls(Some("no"), 20));
        assert_eq!(plays(&state), ("h264", None));
        route_open_url_text(&state, OTHER.to_owned());
        assert_eq!(plays(&state).0, "h264", "this computer cannot");

        // A link to a place in the video still begins there.
        state.borrow_mut().av1_by_itself = Some(true);
        route_open_url_text(&state, format!("{PLACE}&t=90"));
        assert_eq!(plays(&state).0, "av1");
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        // The engine has been asked for that place, and is not there yet.
        let asked = state.borrow_mut().pending_resume.take().unwrap();
        assert_eq!(asked.target.seconds, 90.0);
        assert!(polls(Some("no"), 20));
        let deadline = Instant::now() + Duration::from_secs(5);
        let from = loop {
            if let Some(completion) = state.borrow_mut().url_resolver.poll() {
                break completion.resume_from;
            }
            assert!(Instant::now() < deadline, "the page was not resolved");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(from, Some(90.0));
        route_open_url_text(&state, OTHER.to_owned());
        assert_eq!(plays(&state).0, "h264");

        // Whoever asks for it has it all the same.
        toggle(&state, &StatusToast::new());
        assert_eq!(plays(&state).0, "av1");
        state.borrow_mut().media_load_state = network_media::MediaLoadState::Playing;
        assert!(!polls(Some("no"), 20));
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_private_session_leaves_no_choice_of_av1() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        // A private session asks yt-dlp, and this one never leaves the computer.
        let refuses = root.path().join("yt-dlp");
        okp_test_fixtures::write_executable(&refuses, "#!/bin/sh\nexit 1\n");
        let refuses = refuses.to_string_lossy().into_owned();
        let change = |private| {
            let mut player = state.borrow_mut();
            let mode = UrlResolverMode::Executable;
            let resolver = &mut player.url_resolver;
            resolver
                .configure(mode, Some(refuses.clone()), Some(3000))
                .unwrap();
            set_private_session(&mut player, private);
        };
        change(true);
        route_open_url_text(&state, PAGE.to_owned());
        state.borrow_mut().av1 = Av1Choice::offered(PAGE);
        toggle(&state, &StatusToast::new());
        assert_eq!(state.borrow().choices.av1(), Some(true), "it holds for now");
        assert_eq!(remembered(&state, PAGE), None);
        change(false);
        state.borrow_mut().history.save_progress();
        assert_eq!(remembered(&state, PAGE), None);
        let file = fs::read_to_string(root.path().join("history.json")).unwrap_or_default();
        assert!(!file.contains("av1"), "{file}");
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn the_search_of_the_menu_finds_av1_and_enter_takes_it() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        assert_eq!(route_open_url_text(&state, PAGE.to_owned()), None);
        assert_eq!(plays(&state).0, "h264");
        let window = gtk::ApplicationWindow::builder().build();
        let more = gtk::MenuButton::new();
        let popover = gtk::Popover::new();
        more.set_popover(Some(&popover));
        window.set_child(Some(&more));
        window.present();
        settle_main_loop(20);
        let reach = PlayerCommandReach {
            play: gtk::Button::new(),
            screenshot: gtk::Button::new(),
            fullscreen: gtk::Button::new(),
            chapters: gtk::Button::new(),
            window_bounds: Rc::new(RefCell::new(None)),
        };
        let search = || {
            populate_command_popover(
                &popover,
                &window,
                Rc::clone(&state),
                Rc::new(StatusToast::new()),
                &reach,
                PlayerCommandSurface::More,
            );
            let entry = descendants_with_class(popover.upcast_ref(), "okp-command-search");
            entry[0].clone().downcast::<gtk::Entry>().unwrap()
        };
        let labels = || -> Vec<String> {
            let rows = descendants_with_class(popover.upcast_ref(), "okp-command-results");
            let mut found = Vec::new();
            let mut left = vec![rows[0].clone()];
            while let Some(widget) = left.pop() {
                if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                    found.push(label.text().to_string());
                }
                let mut child = widget.last_child();
                while let Some(widget) = child {
                    child = widget.prev_sibling();
                    left.push(widget);
                }
            }
            found
        };
        let av1 = "1080p · AV1 (needs a faster computer)";
        popover.popup();
        let entry = search();
        for query in ["av1", "AV1", "h.264"] {
            entry.set_text(query);
            assert_eq!(labels(), [av1], "{query}");
        }
        // Media Information is about the codec too.
        entry.set_text("codec");
        assert_eq!(labels().last().unwrap(), av1);
        // Behind the commands of the menu, because Enter takes the first one.
        entry.set_text("a");
        let all = labels();
        assert!(all.len() > 2 && all.last().unwrap() == av1, "{all:?}");
        entry.set_text("av1");
        entry.emit_activate();
        assert_eq!(plays(&state).0, "av1");

        // A video without the choice: nothing is found.
        state.borrow_mut().av1 = Av1Choice::default();
        search().set_text("av1");
        assert!(labels().contains(&"No commands found".to_owned()));
        window.destroy();
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_remembered_av1_choice_survives_hls_and_is_explained_once() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let state = player(root.path());
        let resolve = |page: &str| {
            route_open_url_text(&state, page.to_owned());
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(completion) = state.borrow_mut().url_resolver.poll() {
                    break completion;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let hls = |page: &str| {
            let mut completion = resolve(page);
            let stream = completion.outcome.as_mut().unwrap();
            stream.av1 = None;
            stream.media_url.push_str(".m3u8");
            stream.audio_url = None;
            let h264 = stream.media_url.clone();
            let mut player = state.borrow_mut();
            let notice = crate::av1_choice::resolved(&mut player, &mut completion);
            assert_eq!(completion.outcome.as_ref().unwrap().media_url, h264);
            assert_eq!(row(&player), None);
            assert_eq!(
                crate::av1_choice::resolved(&mut player, &mut completion),
                None
            );
            notice
        };
        assert_eq!(hls(OTHER), None);
        route_open_url_text(&state, PAGE.to_owned());
        assert_eq!(plays(&state).0, "h264");
        toggle(&state, &StatusToast::new());
        assert_eq!(plays(&state).0, "av1");
        assert_eq!(hls(OTHER), None);
        assert_eq!(
            hls(PAGE).as_deref(),
            Some("AV1 is unavailable. Playing in H.264.")
        );
        assert_eq!(remembered(&state, PAGE), Some(true));
        assert_eq!(hls(OTHER), None);
        route_open_url_text(&state, PAGE.to_owned());
        assert_eq!(plays(&state), ("av1", None));

        // The viewer's own selector can supply VP9 or even AV1 without an AV1 alternative.
        assert_eq!(hls(OTHER), None);
        let mut custom = resolve(PAGE);
        custom.outcome.as_mut().unwrap().av1 = None;
        let mut player = state.borrow_mut();
        player
            .settings
            .set_raw_mpv_config("--ytdl-format=best[vcodec^=vp9]\n");
        assert_eq!(crate::av1_choice::resolved(&mut player, &mut custom), None);
        drop(player);
        assert_eq!(remembered(&state, PAGE), Some(true));
    });
}
