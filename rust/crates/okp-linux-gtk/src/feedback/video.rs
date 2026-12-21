use super::*;
use okp_core::feedback::Video;

/// The picker is the only source of a path. Restored drafts use a private copy.
pub(super) struct VideoButton {
    pub button: gtk::Button,
    value: RefCell<Option<Video>>,
}

impl VideoButton {
    pub fn new(value: Option<Video>) -> Rc<Self> {
        let control = Rc::new(Self {
            button: gtk::Button::new(),
            value: RefCell::new(None),
        });
        control.button.set_halign(gtk::Align::Start);
        control.set(value);
        control
    }

    fn set(&self, value: Option<Video>) {
        if let Some(item) = &value {
            self.button.set_label(&format!(
                "Remove private video · {} · {}",
                item.label(),
                glib::format_size(item.size)
            ));
            self.button.set_tooltip_text(Some(
                "Remove the video from this report and its saved draft",
            ));
        } else {
            self.button.set_label("Attach private video…");
            self.button
                .set_tooltip_text(Some("One MP4, MOV or WebM file up to 90 MB"));
        }
        self.value.replace(value);
    }

    pub fn selection(&self) -> Option<Video> {
        self.value.borrow().clone()
    }

    pub fn connect<F: Future<Output = Result<(), &'static str>> + 'static>(
        self: &Rc<Self>,
        parent: &gtk::Window,
        controls: &gtk::Box,
        status: &gtk::Label,
        send: &gtk::Button,
        discard: &gtk::Button,
        detach: impl Fn() -> F + 'static,
    ) {
        let weak = Rc::downgrade(self);
        let parent = parent.downgrade();
        let controls = controls.downgrade();
        let (send, discard, status) = (send.downgrade(), discard.downgrade(), status.clone());
        let detach = Rc::new(detach);
        self.button.connect_clicked(move |_| {
            let (Some(control), Some(parent), Some(controls), Some(send), Some(discard)) = (
                weak.upgrade(),
                parent.upgrade(),
                controls.upgrade(),
                send.upgrade(),
                discard.upgrade(),
            ) else {
                return;
            };
            if !send.is_sensitive() || !controls.is_sensitive() {
                return;
            }
            let status = status.clone();
            let detach = detach.clone();
            controls.set_sensitive(false);
            send.set_sensitive(false);
            discard.set_sensitive(false);
            glib::spawn_future_local(async move {
                if control.selection().is_some() {
                    status.set_text("Removing private video…");
                    match detach().await {
                        Ok(()) => {
                            control.set(None);
                            status.set_text(
                                "Video removed from this draft. Your original file is unchanged.",
                            );
                        }
                        Err(message) => status.set_text(message),
                    }
                } else {
                    control.pick(&parent, &status).await;
                }
                controls.set_sensitive(true);
                send.set_sensitive(true);
                discard.set_sensitive(true);
            });
        });
    }

    async fn pick(&self, parent: &gtk::Window, status: &gtk::Label) {
        let filter = gtk::FileFilter::new();
        for mime in ["video/mp4", "video/quicktime", "video/webm"] {
            filter.add_mime_type(mime);
        }
        let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let picker = gtk::FileDialog::builder()
            .title("Attach one private video (up to 90 MB)")
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let Ok(file) = picker.open_future(Some(parent)).await else {
            return;
        };
        let path = file.path();
        status.set_text("Checking private video…");
        let result = gtk::gio::spawn_blocking(move || {
            Video::select(&path.ok_or("Choose a local recording.")?)
        })
        .await
        .unwrap_or(Err("Could not check the recording."));
        match result {
            Ok(item) => {
                self.set(Some(item));
                status.set_text(
                    "Private video attached. A local copy is kept while delivery is pending.",
                );
            }
            Err(message) => status.set_text(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn private_video_removal_preserves_selection_on_failure() {
        crate::tests::on_gtk_thread(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("personal-title.mov");
            std::fs::write(&path, b"\0\0\0\x14ftypqt  \0\0\0\x01qt  recording").unwrap();
            let item = VideoButton::new(Some(Video::select(&path).unwrap()));
            let window = gtk::Window::new();
            let controls = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let status = label("");
            let send = gtk::Button::new();
            let discard = gtk::Button::new();
            let first = Cell::new(true);
            item.connect(&window, &controls, &status, &send, &discard, move || {
                std::future::ready(if first.replace(false) {
                    Err("Draft changed")
                } else {
                    Ok(())
                })
            });
            assert!(!item.button.label().unwrap().contains("personal-title"));
            item.button.emit_clicked();
            assert!(!send.is_sensitive());
            while !send.is_sensitive() {
                glib::MainContext::default().iteration(true);
            }
            assert_eq!(status.text(), "Draft changed");
            assert!(item.selection().is_some());
            item.button.emit_clicked();
            assert!(!send.is_sensitive());
            while !send.is_sensitive() {
                glib::MainContext::default().iteration(true);
            }
            assert!(item.selection().is_none());
            assert!(path.is_file());
        });
    }
}
