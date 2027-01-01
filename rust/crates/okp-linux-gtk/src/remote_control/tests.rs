use super::*;
use crate::tests::{on_gtk_thread, settle_main_loop, test_application};
use okp_remote_check::phone::{Answer, Failure, Phone};
use serde_json::json;

struct Fixture {
    window: gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    toast: Rc<StatusToast>,
    mpris: Arc<Mutex<MprisSnapshot>>,
    _directory: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let mut settings = settings::SettingsStore::open_at(directory.path().join("settings.json"));
    settings.set_remote_control_name("Desk");
    let state = Rc::new(RefCell::new(PlayerState {
        settings,
        remote: RemoteControl {
            announce: false,
            address: Ipv4Addr::LOCALHOST,
            port: 0,
            ..RemoteControl::default()
        },
        ..PlayerState::default()
    }));
    let window = gtk::ApplicationWindow::builder()
        .application(&test_application())
        .build();
    let toast = Rc::new(StatusToast::new());
    let mpris = Arc::default();
    connect(&window, &state, &toast, Arc::clone(&mpris));
    Fixture {
        window,
        state,
        toast,
        mpris,
        _directory: directory,
    }
}

impl Fixture {
    fn wait(&self, what: &str, done: impl Fn(&PlayerState) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(&self.state.borrow()) {
            assert!(Instant::now() < end, "{what}");
            settle_main_loop(1);
        }
    }

    fn port(&self) -> u16 {
        let state = self.state.borrow();
        state.remote.running.as_ref().unwrap().server.port()
    }

    fn phone(&self) -> Phone {
        Phone::new((Ipv4Addr::LOCALHOST, self.port()).into())
    }

    /// The phone acts on another thread while the main loop runs.
    fn with<T: Send>(&self, phone: &mut Phone, act: impl FnOnce(&mut Phone) -> T + Send) -> T {
        thread::scope(|scope| {
            let phone = scope.spawn(|| act(phone));
            let end = Instant::now() + Duration::from_secs(30);
            while !phone.is_finished() {
                assert!(Instant::now() < end, "the player did not answer");
                settle_main_loop(1);
            }
            phone.join().unwrap()
        })
    }

    fn get(&self, phone: &mut Phone, path: &str) -> Answer {
        self.with(phone, |phone| phone.get(path).unwrap())
    }

    fn enable(&self) {
        self.state
            .borrow_mut()
            .settings
            .set_remote_control_enabled(true);
        self.wait("the server starts", |state| state.remote.running.is_some());
    }

    fn pair(&self) -> Phone {
        let mut phone = self.phone();
        self.with(&mut phone, |phone| phone.pair("<b>Phone</b>").unwrap());
        let code = self.code();
        self.with(&mut phone, |phone| {
            phone.login(&code).unwrap();
            phone.finish().unwrap();
        });
        self.wait("the code goes away", |state| state.remote.dialog.is_none());
        phone
    }

    /// The six letters, as a person reads them from the window.
    fn code(&self) -> String {
        self.wait("the code appears", |state| state.remote.dialog.is_some());
        let window = self
            .state
            .borrow()
            .remote
            .dialog
            .as_ref()
            .unwrap()
            .window()
            .clone();
        let labels = labels(window.upcast_ref());
        assert!(labels.iter().any(|text| text.contains("“<b>Phone</b>”")));
        labels
            .iter()
            .map(|text| text.replace(' ', ""))
            .find(|text| text.len() == 6 && text.bytes().all(|b| b.is_ascii_uppercase()))
            .unwrap()
    }
}

fn walk(widget: &gtk::Widget, visit: &mut dyn FnMut(&gtk::Widget)) {
    visit(widget);
    let mut child = widget.first_child();
    while let Some(current) = child {
        walk(&current, visit);
        child = current.next_sibling();
    }
}

fn labels(root: &gtk::Widget) -> Vec<String> {
    let mut found = Vec::new();
    walk(root, &mut |widget| {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            found.push(label.text().to_string());
        }
    });
    found
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_phone_pairs_controls_the_player_and_loses_it_in_a_private_session() {
    on_gtk_thread(|| {
        let player = fixture();
        settle_main_loop(20);
        assert!(
            player.state.borrow().remote.running.is_none(),
            "off by default"
        );
        player.enable();
        let info = player.get(&mut player.phone(), "/v1/info").json;
        assert_eq!(
            (&info["name"], &info["platform"]),
            (&"Desk".into(), &"linux".into())
        );

        let mut phone = player.pair();
        let state = player.get(&mut phone, "/v1/state");
        assert_eq!((state.status, &state.json["status"]), (200, &"idle".into()));
        let volume = json!({"id":"a","action":"volume","value":35});
        let state = player.with(&mut phone, |phone| {
            phone.post("/v1/command", &volume).unwrap()
        });
        assert_eq!(state.json["volume"], 35);
        assert_eq!(player.state.borrow().volume_state.level(), 35.0);

        // No library in this window: the phone hears it from the state.
        play(
            &player.state,
            PlayRequest {
                id: "p".into(),
                title: "Film".into(),
                media: PlayMedia::Jellyfin {
                    item: "x".into(),
                    position: 0.0,
                },
                resume: true,
            },
        );
        let failed = player.state.borrow().remote.host.state().failed_play;
        assert_eq!(failed.unwrap().id, "p");

        let port = player.port();
        set_private_session(&mut player.state.borrow_mut(), true);
        player.wait("the server stops", |state| state.remote.running.is_none());
        okp_test_fixtures::assert_port_closes((Ipv4Addr::LOCALHOST, port));
        set_private_session(&mut player.state.borrow_mut(), false);
        player.wait("the server returns", |state| state.remote.running.is_some());
        phone.move_to((Ipv4Addr::LOCALHOST, player.port()).into());
        assert_eq!(player.get(&mut phone, "/v1/state").status, 200);

        player.state.borrow_mut().remote.shut_down();
        settle_main_loop(20);
        assert!(player.state.borrow().remote.running.is_none());
        player.window.destroy();
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn cancel_on_the_player_ends_the_pairing() {
    on_gtk_thread(|| {
        let player = fixture();
        player.enable();
        let mut phone = player.phone();
        player.with(&mut phone, |phone| phone.pair("<b>Phone</b>").unwrap());
        let code = player.code();
        let window = player
            .state
            .borrow()
            .remote
            .dialog
            .as_ref()
            .unwrap()
            .window()
            .clone();
        let mut cancel = None;
        walk(window.upcast_ref(), &mut |widget| {
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && button.label().as_deref() == Some("Cancel")
            {
                cancel = Some(button.clone());
            }
        });
        cancel.unwrap().emit_clicked();
        player.wait("the code goes away", |state| state.remote.dialog.is_none());
        let refused = player.with(&mut phone, |phone| phone.login(&code));
        assert!(matches!(refused, Err(Failure::Refused(answer)) if answer.status == 410));
        player.state.borrow_mut().remote.shut_down();
        player.window.destroy();
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_name_that_came_after_the_page_was_filled_is_not_erased_by_a_visit() {
    on_gtk_thread(|| {
        let player = fixture();
        let section = settings_section(&player.state, &player.toast);
        player.window.set_child(Some(&section));
        player.window.present();
        let mut entry = None;
        walk(section.upcast_ref(), &mut |widget| {
            if let Some(found) = widget.downcast_ref::<gtk::Entry>() {
                entry = Some(found.clone());
            }
        });
        let entry = entry.unwrap();
        let name = || {
            let state = player.state.borrow();
            state.settings.remote_control_name().map(str::to_owned)
        };
        {
            let settings = &mut player.state.borrow_mut().settings;
            settings.set_remote_control_name("TV");
            settings.save().unwrap();
        }
        entry.emit_activate();
        assert_eq!(name().as_deref(), Some("TV"));
        entry.set_text("Studio");
        entry.emit_activate();
        assert_eq!(name().as_deref(), Some("Studio"));
        player.window.destroy();
    });
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn settings_turn_it_on_and_take_a_phone_away() {
    on_gtk_thread(|| {
        let player = fixture();
        let section = settings_section(&player.state, &player.toast);
        player.window.set_child(Some(&section));
        player.window.present();
        let find = |name: &str| {
            let mut found = None;
            walk(section.upcast_ref(), &mut |widget| {
                if widget.widget_name() == name {
                    found = Some(widget.clone());
                }
            });
            found.unwrap()
        };
        let mut toggle = None;
        walk(section.upcast_ref(), &mut |widget| {
            if widget.has_css_class("okp-settings-switch") {
                toggle = widget.downcast_ref::<gtk::Button>().cloned();
            }
        });
        let toggle = toggle.unwrap();
        assert!(!toggle.has_css_class("is-active"));
        toggle.emit_clicked();
        assert!(toggle.has_css_class("is-active"));
        player.wait("the server starts", |state| state.remote.running.is_some());
        let mut phone = player.pair();

        let phones = find("okp-remote-phones");
        let end = Instant::now() + Duration::from_secs(5);
        while phones.first_child().is_none() {
            assert!(Instant::now() < end, "the phone is listed");
            settle_main_loop(1);
        }
        let status = find("okp-remote-status").downcast::<gtk::Label>().unwrap();
        assert!(status.text().contains("Avahi is not available"));
        let mut remove = None;
        walk(&phones, &mut |widget| {
            if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                remove = Some(button.clone());
            }
        });
        remove.unwrap().emit_clicked();
        assert_eq!(player.get(&mut phone, "/v1/state").status, 401);
        toggle.emit_clicked();
        player.wait("the server stops", |state| state.remote.running.is_none());
        player.window.destroy();
    });
}

#[test]
fn what_was_opened_privately_stays_unnamed_after_the_session() {
    let mut source = PrivateSource::default();
    source.follow(false, 3);
    source.follow(true, 3);
    // It was open before the session, so the phone has seen it already.
    assert!(!source.is(3));
    source.follow(true, 4);
    source.follow(false, 4);
    assert!(source.is(4));
    source.follow(false, 5);
    assert!(!source.is(5));

    let mut state = PlayerState {
        current_url: Some("https://example.com/private.mkv".into()),
        source_generation: 4,
        media_load_state: network_media::MediaLoadState::Playing,
        ..PlayerState::default()
    };
    let mpris = Mutex::new(MprisSnapshot {
        has_media: true,
        paused: false,
        source_generation: 4,
        title: "Private film".into(),
        art_url: Some("file:///covers/private.jpg".into()),
        ..MprisSnapshot::default()
    });
    publish(&state, "Desk", &mpris);
    assert_eq!(
        state.remote.host.state().title.as_deref(),
        Some("Private film")
    );
    state.remote.private_source = PrivateSource {
        opened: Some(4),
        ..PrivateSource::default()
    };
    publish(&state, "Desk", &mpris);
    let shown = state.remote.host.state();
    assert_eq!(shown.status, PlaybackStatus::Playing);
    assert_eq!(
        (shown.title, shown.media, shown.item, shown.artwork),
        (None, None, None, None)
    );
}

#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn a_video_opened_in_a_private_session_stays_unnamed_for_the_phone_after_it() {
    on_gtk_thread(|| {
        let player = fixture();
        player.enable();
        let mut phone = player.pair();
        let open = |source: u64, title: &str| {
            let mut state = player.state.borrow_mut();
            state.current_url = Some(format!("https://example.com/{source}.mkv"));
            state.source_generation = source;
            state.media_load_state = network_media::MediaLoadState::Playing;
            *player.mpris.lock().unwrap() = MprisSnapshot {
                has_media: true,
                paused: false,
                source_generation: source,
                title: title.into(),
                ..MprisSnapshot::default()
            };
        };
        // One turn of the timer that hands the server its picture.
        let settle = || {
            let end = Instant::now() + 3 * TICK;
            while Instant::now() < end {
                settle_main_loop(1);
            }
        };
        set_private_session(&mut player.state.borrow_mut(), true);
        player.wait("the server stops", |state| state.remote.running.is_none());
        settle();
        open(41, "Private film");
        settle();
        set_private_session(&mut player.state.borrow_mut(), false);
        player.wait("the server returns", |state| state.remote.running.is_some());
        settle();
        phone.move_to((Ipv4Addr::LOCALHOST, player.port()).into());
        let state = player.get(&mut phone, "/v1/state").json;
        assert_eq!(state["status"], "playing");
        assert!(!state.to_string().contains("Private film"), "{state}");

        open(42, "Film");
        settle();
        let state = player.get(&mut phone, "/v1/state").json;
        assert!(state.to_string().contains("Film"), "{state}");
        player.state.borrow_mut().remote.shut_down();
        player.window.destroy();
    });
}

#[test]
fn desktop_and_phone_steps_require_another_playable_row() {
    let current = PlaylistItem::Url("https://example.org/current.mp4".into());
    let hidden = okp_core::queue_resume::JellyfinRef {
        profile: "a".repeat(64),
        item: "00000000000000000000000000000001".parse().unwrap(),
        edition: "edit1".into(),
    };
    let mut rows = vec![current.clone(), PlaylistItem::Url(hidden.unavailable_row())];
    let mut state = PlayerState {
        current_url: Some("https://example.org/current.mp4".into()),
        media_load_state: network_media::MediaLoadState::Playing,
        ..PlayerState::default()
    };
    for expected in [false, true] {
        state.playlist = crate::SessionPlaylist::from(okp_core::playlist::Playlist::from_items(
            rows.clone(),
            Some(&current),
            false,
        ));
        let desktop = crate::mpris::mpris_snapshot_from_state(&state, None);
        let phone = host_state(&state, &Mutex::new(desktop.clone()));
        assert_eq!(
            (
                desktop.can_go_next,
                desktop.can_go_previous,
                phone.can_next,
                phone.can_previous
            ),
            (expected, expected, expected, expected)
        );
        rows.push(PlaylistItem::Url("https://example.org/next.mp4".into()));
    }
}

#[test]
fn the_state_follows_the_source_and_never_quotes_an_address() {
    let mut state = PlayerState::default();
    let mpris = Mutex::new(MprisSnapshot::default());
    assert_eq!(host_state(&state, &mpris).status, PlaybackStatus::Idle);

    state.current_url = Some("https://example.com/film.mkv".into());
    state.source_generation = 4;
    state.media_load_state = network_media::MediaLoadState::Playing;
    *mpris.lock().unwrap() = MprisSnapshot {
        has_media: true,
        paused: true,
        position_us: 2_500_000,
        duration_us: Some(9_000_000),
        source_generation: 4,
        title: "Film".into(),
        art_url: Some("file:///covers/a%20b.jpg".into()),
        can_go_next: true,
        ..MprisSnapshot::default()
    };
    state.volume_state.set_level(60.0);
    state.volume_state.toggle_mute();
    let view = host_state(&state, &mpris);
    assert_eq!(view.status, PlaybackStatus::Paused);
    assert_eq!((view.position, view.duration), (2.5, Some(9.0)));
    assert!(view.can_seek && view.can_next && !view.can_previous);
    assert_eq!((view.volume, view.muted), (60.0, true));
    assert_eq!(view.artwork, Some(PathBuf::from("/covers/a b.jpg")));

    // The poll has not seen the next source yet.
    state.source_generation = 5;
    state.media_load_state = network_media::MediaLoadState::Loading;
    let view = host_state(&state, &mpris);
    assert_eq!((view.status, view.position), (PlaybackStatus::Opening, 0.0));
    assert_eq!(view.title, None);
    // A file on this computer is never announced as a stream.
    state.current_file = Some(PathBuf::from("/films/Part 2.mkv"));
    let view = host_state(&state, &mpris);
    assert_eq!(view.title.as_deref(), Some("Part 2.mkv"));
    state.current_file = None;

    state.media_load_state = network_media::MediaLoadState::Failed;
    let mut diagnostic =
        okp_core::playback_failure::PlaybackFailureDiagnostic::application("reason");
    diagnostic.message = "Could not open https://example.com/film.mkv?token=1".into();
    state.last_load_diagnostic = Some(diagnostic);
    let view = host_state(&state, &mpris);
    assert_eq!(view.status, PlaybackStatus::Error);
    assert_eq!(
        view.message.as_deref(),
        Some("OK Player could not open this source.")
    );
}

#[test]
fn a_second_process_with_the_same_settings_leaves_the_first_one_alone() {
    let directory = tempfile::tempdir().unwrap();
    let control = || RemoteControl {
        announce: false,
        address: Ipv4Addr::LOCALHOST,
        port: 0,
        ..RemoteControl::default()
    };
    let (mut first, mut second) = (control(), control());
    first.reconcile(true, "Desk", directory.path());
    second.reconcile(true, "Desk", directory.path());
    assert!(first.running.is_some());
    assert!(second.running.is_none());
    assert_eq!(
        second.status(true),
        Status::Problem("Another OK Player with the same settings is running.".into())
    );
    // Once the first one is gone, the second takes over by itself.
    first.shut_down();
    drop(first);
    second.retry_after = None;
    let end = Instant::now() + Duration::from_secs(5);
    while second.running.is_none() {
        assert!(Instant::now() < end, "the profile was not given back");
        second.reconcile(true, "Desk", directory.path());
        second.retry_after = None;
        thread::sleep(Duration::from_millis(10));
    }
    second.shut_down();
}

#[test]
fn a_service_name_fits_one_dns_label_and_keeps_whole_letters() {
    assert_eq!(service_name("Desk"), "Desk");
    let long = service_name(&"ж".repeat(60));
    assert_eq!((long.len(), long.chars().count()), (62, 31));
}
