//! Transcribe, in the bar over the video: one press sends the playing YouTube video to
//! Scribe, and the button itself then tells how far the transcript is.

use std::rc::Weak;

use super::*;

const REFRESH: Duration = Duration::from_millis(450);

/// What the button says about the playing video.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Idle,
    Sending,
    Working,
    Ready,
    /// Scribe may have it, or made no transcript of it. The window asks before it is sent.
    Doubt,
    /// Scribe took the audio but gave no transcript.
    Finished,
    NotSent,
}

impl Stage {
    fn of(dialog: Option<&ScribeSendDialog>) -> Self {
        let Some(dialog) = dialog else {
            return Self::Idle;
        };
        if dialog.sending.get() {
            Self::Sending
        } else if dialog.watching.get() {
            Self::Working
        } else if dialog.again.get() {
            Self::Doubt
        } else if dialog.transcript.get().is_some() {
            Self::Ready
        } else if dialog.link.borrow().is_some() {
            Self::Finished
        } else if dialog.canceled.get() || dialog.banner_title.text().is_empty() {
            Self::Idle
        } else {
            Self::NotSent
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Idle => "Transcribe",
            Self::Sending => "Sending…",
            Self::Working => "Transcribing…",
            Self::Ready => "Transcript ready",
            Self::Doubt => "Check Scribe",
            Self::Finished => "Open in Scribe",
            Self::NotSent => "Not sent",
        }
    }
}

struct ScribeButton {
    button: gtk::Button,
    spinner: gtk::Spinner,
    dot: gtk::Box,
    label: gtk::Label,
    popover: gtk::Popover,
    parent: gtk::ApplicationWindow,
    state: Weak<RefCell<PlayerState>>,
    toast: Rc<StatusToast>,
    /// What the open popover shows, so that it is rebuilt only when that changed.
    shown: RefCell<Option<(*const ScribeSendDialog, Stage, String, String)>>,
}

/// Bring the Transcribe button over the video to life.
pub(crate) fn connect_scribe_button(
    button: &gtk::Button,
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    toast: &Rc<StatusToast>,
) -> gtk::Popover {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    let spinner = gtk::Spinner::new();
    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.add_css_class("okp-scribe-dot");
    dot.set_valign(gtk::Align::Center);
    let label = gtk::Label::new(None);
    content.append(&spinner);
    content.append(&dot);
    content.append(&label);
    button.set_child(Some(&content));

    let popover = gtk::Popover::new();
    popover.add_css_class("okp-track-popover");
    popover.add_css_class("okp-scribe-popover");
    popover.add_css_class("is-dark");
    popover.set_has_arrow(false);
    popover.set_position(gtk::PositionType::Bottom);
    popover.set_parent(button);
    let orphan = popover.clone();
    button.connect_destroy(move |_| orphan.unparent());

    let view = Rc::new(ScribeButton {
        button: button.clone(),
        spinner,
        dot,
        label,
        popover: popover.clone(),
        parent: parent.clone(),
        state: Rc::downgrade(state),
        toast: Rc::clone(toast),
        shown: RefCell::default(),
    });
    view.refresh();
    let pressed = Rc::downgrade(&view);
    button.connect_clicked(move |_| {
        if let Some(view) = pressed.upgrade() {
            view.press();
        }
    });
    let alive = button.downgrade();
    glib::timeout_add_local(REFRESH, move || {
        if alive.upgrade().is_none_or(|button| button.root().is_none()) {
            return glib::ControlFlow::Break;
        }
        view.refresh();
        glib::ControlFlow::Continue
    });
    popover
}

impl ScribeButton {
    fn dialog(&self) -> Option<Rc<ScribeSendDialog>> {
        let state = self.state.upgrade()?;
        let state = state.borrow();
        state.scribe_send.dialog(&current_youtube_page(&state)?)
    }

    fn press(self: &Rc<Self>) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let dialog = self.dialog();
        let stage = Stage::of(dialog.as_deref());
        if let (Stage::Doubt, Some(dialog)) = (stage, &dialog) {
            dialog.window.present();
            return;
        }
        if stage == Stage::Idle {
            match dialog.filter(|dialog| dialog.canceled.get()) {
                // The user stopped this one: the next press sends it again.
                Some(dialog) => dialog.send.emit_clicked(),
                None => send_playing_video(&self.parent, &state, &self.toast, false),
            }
            // Without a remembered server the window is asking for one.
            if self
                .dialog()
                .is_none_or(|dialog| dialog.window.is_visible())
            {
                return;
            }
        }
        self.refresh();
        self.fill();
        self.popover.popup();
    }

    fn refresh(self: &Rc<Self>) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let (page, kept, timed) = {
            let state = state.borrow();
            let duration = state
                .mpv
                .as_ref()
                .and_then(|mpv| mpv.observed_playback_state().duration);
            let page = current_youtube_page(&state);
            let kept = page
                .as_deref()
                .and_then(|page| kept_from_scribe(&state, page));
            (
                page,
                kept,
                okp_core::network_media::duration_is_known(duration),
            )
        };
        if self.button.is_visible() != page.is_some() {
            self.button.set_visible(page.is_some());
        }
        if page.is_none() {
            self.popover.popdown();
            return;
        }
        let stage = Stage::of(self.dialog().as_deref());
        self.button
            .set_sensitive(stage != Stage::Idle || (kept.is_none() && timed));
        self.button
            .set_tooltip_text(Some(if let Some(reason) = kept {
                reason
            } else if !timed {
                "Live streams cannot be sent to Scribe"
            } else {
                "Transcribe this video with your Scribe server"
            }));
        if self.label.text() != stage.label() {
            self.label.set_text(stage.label());
        }
        let busy = matches!(stage, Stage::Sending | Stage::Working);
        self.spinner.set_visible(busy);
        self.spinner.set_spinning(busy);
        self.dot.set_visible(matches!(
            stage,
            Stage::Ready | Stage::NotSent | Stage::Doubt
        ));
        if matches!(stage, Stage::NotSent | Stage::Doubt) {
            self.dot.add_css_class("is-failed");
        } else {
            self.dot.remove_css_class("is-failed");
        }
        if self.popover.is_visible() {
            self.fill();
        }
    }

    /// The popover for the current stage: what happened, and what can be done next.
    fn fill(self: &Rc<Self>) {
        let Some(dialog) = self.dialog() else {
            self.popover.popdown();
            return;
        };
        let stage = Stage::of(Some(&dialog));
        let (title, detail) = match stage {
            Stage::Idle | Stage::Doubt => return self.popover.popdown(),
            Stage::Sending => (
                "Sending to Scribe".to_owned(),
                dialog.progress.text().to_string(),
            ),
            Stage::Working => (
                "Sent to Scribe".to_owned(),
                dialog.progress.text().to_string(),
            ),
            Stage::Ready => ("Transcript ready".to_owned(), dialog.title.clone()),
            Stage::Finished | Stage::NotSent => (
                dialog.banner_title.text().to_string(),
                dialog.banner_detail.text().to_string(),
            ),
        };
        let now = (Rc::as_ptr(&dialog), stage, title.clone(), detail.clone());
        if self.shown.borrow().as_ref() == Some(&now) && self.popover.child().is_some() {
            return;
        }
        self.shown.replace(Some(now));

        let body = gtk::Box::new(gtk::Orientation::Vertical, 2);
        body.add_css_class("okp-scribe-menu");
        body.set_width_request(250);
        let heading = gtk::Label::new(Some(&title));
        heading.add_css_class("okp-scribe-menu-title");
        heading.set_xalign(0.0);
        heading.set_wrap(true);
        heading.set_max_width_chars(36);
        body.append(&heading);
        if !detail.is_empty() {
            let detail = gtk::Label::new(Some(&detail));
            detail.add_css_class("okp-scribe-menu-detail");
            detail.set_xalign(0.0);
            detail.set_wrap(true);
            detail.set_max_width_chars(36);
            body.append(&detail);
        }
        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let press = |button: &gtk::Button| {
            let button = button.clone();
            move |_: &Rc<ScribeSendDialog>| button.emit_clicked()
        };
        match stage {
            Stage::Idle | Stage::Doubt => {}
            Stage::Sending => self.row(&body, "Cancel Sending", &dialog, press(&dialog.stop)),
            Stage::NotSent => {
                self.row(&body, "Try Again", &dialog, press(&dialog.send));
                self.row(&body, "Server Settings…", &dialog, |dialog| {
                    dialog.window.present();
                });
            }
            Stage::Working | Stage::Ready | Stage::Finished => {
                if stage == Stage::Ready {
                    self.row(&body, "Show as Subtitles", &dialog, press(&dialog.load));
                }
                if dialog.failed.get() {
                    self.row(&body, "Try Again", &dialog, press(&dialog.send));
                }
                let open = dialog.open.label().unwrap_or_default();
                self.row(&body, &open, &dialog, press(&dialog.open));
                self.row(&body, "Open Scribe Queue", &dialog, press(&dialog.queue));
            }
        }
        self.popover.set_child(Some(&body));
    }

    fn row(
        &self,
        body: &gtk::Box,
        text: &str,
        dialog: &Rc<ScribeSendDialog>,
        run: impl Fn(&Rc<ScribeSendDialog>) + 'static,
    ) {
        let label = gtk::Label::new(Some(text));
        label.set_xalign(0.0);
        let row = gtk::Button::new();
        row.set_child(Some(&label));
        row.set_has_frame(false);
        row.add_css_class("okp-scribe-menu-row");
        let popover = self.popover.downgrade();
        let dialog = Rc::downgrade(dialog);
        row.connect_clicked(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
            if let Some(dialog) = dialog.upgrade() {
                run(&dialog);
            }
        });
        body.append(&row);
    }
}
