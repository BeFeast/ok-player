use super::*;
use crate::tests::{on_gtk_thread, settle_main_loop, test_application};
use std::io::Write;
use std::net::TcpStream;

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

    /// Ask like a real phone, which signs once it has a token.
    fn ask(&self, method: &str, path: &str, token: &str, body: &str) -> (u16, serde_json::Value) {
        let auth = if token.is_empty() {
            String::new()
        } else {
            let (_, info) = self.send("GET", "/v1/info", "", "");
            let value = okp_core::remote::phone_authorization(
                &info,
                "6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c01",
                token,
                method,
                path,
                body.as_bytes(),
            );
            format!("Authorization: {value}\r\n")
        };
        self.send(method, path, &auth, body)
    }

    /// From another thread while the main loop runs.
    fn send(&self, method: &str, path: &str, auth: &str, body: &str) -> (u16, serde_json::Value) {
        let port = self.port();
        let kind = if method == "POST" {
            "Content-Type: application/json\r\n"
        } else {
            ""
        };
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: okplayer.local\r\n{auth}{kind}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let phone = thread::spawn(move || {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            reply
        });
        let end = Instant::now() + Duration::from_secs(15);
        while !phone.is_finished() {
            assert!(Instant::now() < end, "the player did not answer {path}");
            settle_main_loop(1);
        }
        let reply = phone.join().unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        (
            head.split(' ').nth(1).unwrap().parse().unwrap(),
            serde_json::from_str(body).unwrap(),
        )
    }

    fn enable(&self) {
        self.state
            .borrow_mut()
            .settings
            .set_remote_control_enabled(true);
        self.wait("the server starts", |state| state.remote.running.is_some());
    }

    fn pair(&self) -> String {
        let (status, asked) = self.ask(
            "POST",
            "/v1/pair",
            "",
            r#"{"client_id":"6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c01","client_name":"<b>Phone</b>"}"#,
        );
        assert_eq!(status, 202);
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
        let code = labels
            .iter()
            .map(|text| text.replace(' ', ""))
            .find(|text| text.len() == 6 && text.bytes().all(|b| b.is_ascii_digit()))
            .unwrap();
        let id = asked["pairing_id"].as_str().unwrap();
        let (status, reply) = self.ask(
            "POST",
            "/v1/pair/confirm",
            "",
            &format!(r#"{{"pairing_id":"{id}","code":"{code}"}}"#),
        );
        assert_eq!(status, 200);
        self.wait("the code goes away", |state| state.remote.dialog.is_none());
        reply["token"].as_str().unwrap().to_owned()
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
        let (_, info) = player.ask("GET", "/v1/info", "", "");
        assert_eq!(
            (&info["name"], &info["platform"]),
            (&"Desk".into(), &"linux".into())
        );

        let token = player.pair();
        let (status, state) = player.ask("GET", "/v1/state", &token, "");
        assert_eq!((status, &state["status"]), (200, &"idle".into()));
        let (_, state) = player.ask(
            "POST",
            "/v1/command",
            &token,
            r#"{"id":"a","action":"volume","value":35}"#,
        );
        assert_eq!(state["volume"], 35);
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
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
        set_private_session(&mut player.state.borrow_mut(), false);
        player.wait("the server returns", |state| state.remote.running.is_some());
        assert_eq!(player.ask("GET", "/v1/state", &token, "").0, 200);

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
        let ask = r#"{"client_id":"6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c01","client_name":"Phone"}"#;
        let (_, asked) = player.ask("POST", "/v1/pair", "", ask);
        player.wait("the code appears", |state| state.remote.dialog.is_some());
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
        let body = format!(
            r#"{{"pairing_id":{},"code":"000000"}}"#,
            asked["pairing_id"]
        );
        assert_eq!(player.ask("POST", "/v1/pair/confirm", "", &body).0, 410);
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
        let token = player.pair();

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
        assert_eq!(player.ask("GET", "/v1/state", &token, "").0, 401);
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
        let token = player.pair();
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
        let (_, state) = player.ask("GET", "/v1/state", &token, "");
        assert_eq!(state["status"], "playing");
        assert!(!state.to_string().contains("Private film"), "{state}");

        open(42, "Film");
        settle();
        let (_, state) = player.ask("GET", "/v1/state", &token, "");
        assert!(state.to_string().contains("Film"), "{state}");
        player.state.borrow_mut().remote.shut_down();
        player.window.destroy();
    });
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
