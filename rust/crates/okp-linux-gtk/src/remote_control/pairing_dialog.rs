//! The six letters over the player window while a phone pairs.
use super::*;

/// Closes its window when dropped: on success, expiry, stop or replacement.
pub(crate) struct PairingDialog {
    id: String,
    window: gtk::Window,
    countdown: Rc<Cell<Option<glib::SourceId>>>,
}

impl PairingDialog {
    #[allow(deprecated)]
    pub(crate) fn open(
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        prompt: &PairingPrompt,
    ) -> Self {
        let dialog = gtk::Dialog::builder()
            .title("Pair a Phone")
            .transient_for(parent)
            .modal(true)
            .build();
        window_frame::command(&dialog);
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        let content = dialog.content_area();
        content.set_spacing(10);
        content.set_margin_top(12);
        content.set_margin_end(12);
        content.set_margin_bottom(12);
        content.set_margin_start(12);
        content.append(&command_dialog_title("Pair a Phone"));

        // Plain text on purpose: the phone chose this name.
        let intro = gtk::Label::new(Some(&format!(
            "“{}” wants to control OK Player. Enter this code on the phone.",
            prompt.client_name
        )));
        intro.set_xalign(0.0);
        intro.set_wrap(true);
        intro.set_wrap_mode(pango::WrapMode::WordChar);
        intro.set_max_width_chars(40);
        content.append(&intro);

        let (left, right) = prompt.code.split_at(prompt.code.len() / 2);
        let code = gtk::Label::new(Some(&format!("{left} {right}")));
        let look = pango::AttrList::new();
        look.insert(pango::AttrFloat::new_scale(3.0));
        look.insert(pango::AttrInt::new_weight(pango::Weight::Bold));
        look.insert(pango::AttrInt::new_letter_spacing(4 * pango::SCALE));
        code.set_attributes(Some(&look));
        code.set_widget_name("okp-remote-code");
        code.set_margin_top(6);
        code.set_margin_bottom(6);
        content.append(&code);

        let left = Rc::new(Cell::new(prompt.expires_in));
        let expiry = gtk::Label::new(Some(&expiry_text(left.get())));
        expiry.add_css_class("okp-info-label");
        expiry.set_xalign(0.0);
        content.append(&expiry);

        // A response, the close button and Escape all mean no.
        let answered_state = Rc::downgrade(state);
        let answered_id = prompt.pairing_id.clone();
        dialog.connect_response(move |_, _| {
            let Some(state) = answered_state.upgrade() else {
                return;
            };
            let mut state = state.borrow_mut();
            let remote = &mut state.remote;
            if !remote
                .dialog
                .as_ref()
                .is_some_and(|dialog| dialog.is_for(&answered_id))
            {
                return;
            }
            if let Some(running) = &remote.running {
                running.server.cancel_pairing(&answered_id);
            }
            let closed = remote.dialog.take();
            drop(state);
            drop(closed);
        });

        let countdown = Rc::new(Cell::new(None));
        let ticking = Rc::clone(&countdown);
        let expired_state = Rc::downgrade(state);
        let expired_id = prompt.pairing_id.clone();
        countdown.set(Some(glib::timeout_add_seconds_local(1, move || {
            left.set(left.get().saturating_sub(1));
            expiry.set_text(&expiry_text(left.get()));
            if left.get() > 0 {
                return glib::ControlFlow::Continue;
            }
            // This source ends here, so the dialog must not remove it again.
            ticking.set(None);
            if let Some(state) = expired_state.upgrade() {
                let mut state = state.borrow_mut();
                let remote = &mut state.remote;
                if remote
                    .dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.is_for(&expired_id))
                {
                    let closed = remote.dialog.take();
                    drop(state);
                    drop(closed);
                }
            }
            glib::ControlFlow::Break
        })));
        dialog.present();
        Self {
            id: prompt.pairing_id.clone(),
            window: dialog.upcast(),
            countdown,
        }
    }

    pub(crate) fn is_for(&self, pairing_id: &str) -> bool {
        self.id == pairing_id
    }

    #[cfg(test)]
    pub(crate) fn window(&self) -> &gtk::Window {
        &self.window
    }
}

impl Drop for PairingDialog {
    fn drop(&mut self) {
        if let Some(source) = self.countdown.take() {
            source.remove();
        }
        // Later: whoever drops this may hold the player state, and losing a
        // window makes the player window react.
        let window = self.window.clone();
        glib::idle_add_local_once(move || window.destroy());
    }
}

fn expiry_text(seconds: u64) -> String {
    format!("The code expires in {seconds} s.")
}
