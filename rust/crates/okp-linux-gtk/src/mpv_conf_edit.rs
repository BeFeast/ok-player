//! Unsaved edits of mpv.conf in Settings, and the question before they are lost. The editor keeps
//! its text while the viewer looks at another page, so only closing Settings or the player asks.

use super::*;

/// The editor of mpv.conf, for as long as the Settings window exists.
pub(crate) struct MpvConfEdit {
    buffer: gtk::TextBuffer,
    status: gtk::Label,
    status_toast: Rc<StatusToast>,
    question: RefCell<Option<gtk::Window>>,
    /// The saved text that the editor was filled with.
    shown: RefCell<String>,
}

impl MpvConfEdit {
    pub(crate) fn new(
        buffer: gtk::TextBuffer,
        status: gtk::Label,
        status_toast: Rc<StatusToast>,
        shown: String,
    ) -> Rc<Self> {
        Rc::new(Self {
            buffer,
            status,
            status_toast,
            question: RefCell::new(None),
            shown: RefCell::new(shown),
        })
    }

    pub(crate) fn shown(&self) -> String {
        self.shown.borrow().clone()
    }

    pub(crate) fn set_shown(&self, saved: &str) {
        saved.clone_into(&mut self.shown.borrow_mut());
    }

    fn save(&self, state: &Rc<RefCell<PlayerState>>) -> bool {
        let text = text_buffer_string(&self.buffer);
        apply_raw_mpv_config_setting(&text, &self.status, state, &self.status_toast)
    }

    fn give_up(&self, state: &Rc<RefCell<PlayerState>>) {
        let (saved, status) = {
            let state = state.borrow();
            let saved = state.settings.raw_mpv_config().to_owned();
            (saved, saved_mpv_config_status(&state))
        };
        self.buffer.set_text(&saved);
        self.set_shown(&saved);
        self.status.set_text(&status); // not the error of the text that goes
    }
}

/// Ask about edits of mpv.conf that `go_on` would lose. False when there are none: nothing is
/// asked, and the caller goes on by itself. Otherwise `go_on` runs once they are saved or given
/// up; Cancel, or text that cannot be saved, leaves everything as it is.
pub(crate) fn asks_about_mpv_conf_edits(
    state: &Rc<RefCell<PlayerState>>,
    go_on: impl Fn() + 'static,
) -> bool {
    let Some(edit) = state.borrow().mpv_conf_edit.clone() else {
        return false;
    };
    let text = text_buffer_string(&edit.buffer);
    if text == edit.shown() || !state.borrow().settings.changes_raw_mpv_config(&text) {
        return false;
    }
    let settings = existing_companion_window(state, CompanionWindowKind::Settings);
    if let Some(settings) = &settings {
        settings.present(); // it may be minimized, and the question with it
    }
    let question = open_question_dialog(
        settings.as_ref(),
        "Save changes to mpv.conf?",
        None,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("Don't Save", gtk::ResponseType::Reject),
            ("Save", gtk::ResponseType::Accept),
        ],
        gtk::ResponseType::Accept,
        {
            let (state, edit) = (Rc::clone(state), Rc::clone(&edit));
            move |answer| {
                drop(edit.question.take());
                match answer {
                    gtk::ResponseType::Accept if edit.save(&state) => go_on(),
                    gtk::ResponseType::Accept => {
                        // The page says what is wrong with the text.
                        let switcher = state.borrow().settings_page_switcher.clone();
                        if let Some(switch) = switcher {
                            switch(SettingsPage::Advanced);
                        }
                    }
                    gtk::ResponseType::Reject => {
                        edit.give_up(&state);
                        go_on();
                    }
                    _ => {}
                }
            }
        },
    );
    // One question, and whoever asks last goes on: the player closes after Settings was to.
    if let Some(earlier) = edit.question.replace(Some(question)) {
        earlier.destroy();
    }
    true
}

/// Whether the question is open already. Closing Settings then leaves it alone: a desktop that
/// quits the player closes all its windows, and the answer must still close the player.
pub(crate) fn presents_open_mpv_conf_question(state: &Rc<RefCell<PlayerState>>) -> bool {
    let edit = state.borrow().mpv_conf_edit.clone();
    let question = edit.and_then(|edit| edit.question.borrow().clone());
    if let Some(question) = &question {
        question.present();
    }
    question.is_some()
}

/// Settings with unsaved edits of mpv.conf, over a player window, for tests that close things.
#[cfg(test)]
pub(crate) mod edited {
    use super::*;
    use crate::tests::{find_descendant, settle_main_loop, test_application};

    pub(crate) const QUESTION: &str = "Save changes to mpv.conf?";
    pub(crate) const SAVED: &str = "cache=yes\n";
    pub(crate) const EDITED: &str = "cache=yes\ndeband=yes\n";

    pub(crate) struct Player {
        pub(crate) app: gtk::Application,
        pub(crate) window: gtk::ApplicationWindow,
        pub(crate) settings: gtk::Window,
        pub(crate) editor: gtk::TextBuffer,
        pub(crate) state: Rc<RefCell<PlayerState>>,
        pub(crate) toast: Rc<StatusToast>,
        root: tempfile::TempDir,
    }

    impl Player {
        pub(crate) fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let mut store = settings::SettingsStore::open_at(root.path().join("settings.json"));
            store.set_raw_mpv_config(SAVED);
            store.save().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: store,
                ..PlayerState::default()
            }));
            let toast = Rc::new(StatusToast::new());
            let app = test_application();
            let window = gtk::ApplicationWindow::builder().application(&app).build();
            window.present();
            open_settings_window_at_page(
                &window,
                Rc::clone(&state),
                Rc::clone(&toast),
                Some(SettingsPage::Advanced),
            );
            settle_main_loop(10);
            let settings =
                existing_companion_window(&state, CompanionWindowKind::Settings).unwrap();
            let editor = find_descendant::<gtk::TextView>(settings.upcast_ref())
                .expect("the editor")
                .buffer();
            editor.set_text(EDITED);
            Self {
                app,
                window,
                settings,
                editor,
                state,
                toast,
                root,
            }
        }

        /// What the next start of the player reads.
        pub(crate) fn on_disk(&self) -> String {
            settings::SettingsStore::open_at(self.root.path().join("settings.json"))
                .raw_mpv_config()
                .to_owned()
        }

        pub(crate) fn text(&self) -> String {
            text_buffer_string(&self.editor)
        }

        pub(crate) fn answer(&self, button: &str) {
            press_button(&open_question(QUESTION).expect("the question"), button);
            assert!(
                open_question(QUESTION).is_none(),
                "{button} left a question"
            );
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            if let Some(question) = open_question(QUESTION) {
                question.destroy();
            }
            self.settings.destroy();
            self.window.destroy();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::edited::{EDITED, Player, QUESTION, SAVED};
    use super::*;
    use crate::tests::{find_descendant, on_gtk_thread, settle_main_loop};

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn closing_settings_asks_about_an_edited_mpv_conf() {
        on_gtk_thread(|| {
            let player = Player::new();
            let settings = &player.settings;
            let editor = find_descendant::<gtk::TextView>(settings.upcast_ref()).unwrap();
            // Another page and back: the text waits in the editor.
            let switch = player
                .state
                .borrow()
                .settings_page_switcher
                .clone()
                .unwrap();
            switch(SettingsPage::Playback);
            switch(SettingsPage::Advanced);
            settle_main_loop(2);
            assert_eq!(player.text(), EDITED);
            assert!(open_question(QUESTION).is_none());

            settings.close();
            assert!(settings.is_visible(), "Settings closed without a question");
            let question = open_question(QUESTION).expect("the question");
            assert_eq!(question.transient_for().as_ref(), Some(settings));
            player.answer("Cancel");
            assert!(settings.is_visible());
            assert_eq!(
                (player.text().as_str(), player.on_disk().as_str()),
                (EDITED, SAVED)
            );

            switch(SettingsPage::Playback);
            player.editor.set_text("no option\n");
            settings.close();
            player.answer("Save");
            assert!(settings.is_visible(), "text with an error is not lost");
            assert_eq!(
                (player.text().as_str(), player.on_disk().as_str()),
                ("no option\n", SAVED)
            );
            assert!(editor.is_mapped(), "the page with the error is shown");

            player.editor.set_text(EDITED);
            settings.close();
            player.answer("Save");
            assert!(!settings.is_visible());
            assert_eq!(player.on_disk(), EDITED);

            settings.present();
            player.editor.set_text("");
            settings.close();
            player.answer("Don't Save");
            assert!(!settings.is_visible());
            assert_eq!(
                (player.text().as_str(), player.on_disk().as_str()),
                (EDITED, EDITED)
            );

            settings.present();
            settings.close();
            assert!(!settings.is_visible(), "a question without an edit");
            assert!(open_question(QUESTION).is_none());
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn an_edited_mpv_conf_that_is_given_up_takes_its_error_along() {
        on_gtk_thread(|| {
            let player = Player::new();
            let edit = player.state.borrow().mpv_conf_edit.clone().unwrap();
            let give_up_after_an_error = || {
                player.editor.set_text("no option\n");
                player.settings.close();
                player.answer("Save");
                let error = edit.status.text();
                player.settings.close();
                player.answer("Don't Save");
                player.settings.present();
                (error, edit.status.text())
            };
            let first = edit.status.text();
            let (error, status) = give_up_after_an_error();
            assert_ne!(error, first);
            assert_eq!((player.text().as_str(), status), (SAVED, first.clone()));

            // A problem that the start had with the saved text goes with that text.
            player.state.borrow_mut().mpv_conf_startup_problem = Some("cache".to_owned());
            assert_eq!(give_up_after_an_error().1, "cache");
            player.editor.set_text(EDITED);
            player.settings.close();
            player.answer("Save");
            player.settings.present();
            assert_eq!(give_up_after_an_error().1, first);
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn an_update_that_restarts_the_player_asks_about_an_edited_mpv_conf() {
        on_gtk_thread(|| {
            let player = Player::new();
            let restart = build_linux_update_preview(InstallKind::Deb, "replaced-on-disk").unwrap();
            assert!(restart.describe().action_closes_the_app);
            player.state.borrow_mut().linux_update = restart;

            take_primary_update_action(Rc::clone(&player.state), Rc::clone(&player.toast));
            assert!(
                open_question(QUESTION).is_some(),
                "restarted without a question"
            );
            // Pressed once more, there is still one question.
            take_primary_update_action(Rc::clone(&player.state), Rc::clone(&player.toast));
            player.answer("Save");
            assert_eq!(player.on_disk(), EDITED);
        });
    }
}
