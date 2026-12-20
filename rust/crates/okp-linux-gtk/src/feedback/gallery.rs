use super::*;
use okp_core::feedback::gallery::{MAX_SCREENSHOTS, import_screenshot, preview};

pub(super) struct Gallery {
    pub row: gtk::Box,
    pub capture: gtk::Button,
    pub choose: gtk::Button,
    items: RefCell<Vec<(gtk::Box, String)>>,
}

impl Gallery {
    pub fn new() -> Rc<Self> {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_visible(false);
        Rc::new(Self {
            row,
            capture: gtk::Button::with_label("Capture Player Window"),
            choose: gtk::Button::with_label("Add PNG…"),
            items: RefCell::new(Vec::new()),
        })
    }

    pub fn append(self: &Rc<Self>, data: String) -> Result<(), &'static str> {
        if self.items.borrow().len() >= MAX_SCREENSHOTS {
            return Err("Remove a screenshot before adding another.");
        }
        let bytes = glib::Bytes::from_owned(preview(&data)?);
        let texture = gdk::Texture::from_bytes(&bytes).map_err(|_| "Cannot preview this PNG.")?;
        let picture = gtk::Picture::for_paintable(&texture);
        picture.set_size_request(78, 56);
        picture.set_content_fit(gtk::ContentFit::Contain);
        picture.set_alternative_text(Some("Attached public screenshot"));
        let remove = gtk::Button::from_icon_name("window-close-symbolic");
        remove.set_tooltip_text(Some("Remove screenshot"));
        remove.set_valign(gtk::Align::Center);
        remove.add_css_class("flat");
        let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        cell.append(&picture);
        cell.append(&remove);
        self.row.append(&cell);
        self.items.borrow_mut().push((cell, data));
        let weak = Rc::downgrade(self);
        remove.connect_clicked(move |button| {
            if let (Some(gallery), Some(cell)) = (weak.upgrade(), button.parent()) {
                gallery
                    .items
                    .borrow_mut()
                    .retain(|(item, _)| item.upcast_ref::<gtk::Widget>() != &cell);
                gallery.row.remove(&cell);
                gallery.update();
            }
        });
        self.update();
        Ok(())
    }

    fn update(&self) {
        let count = self.items.borrow().len();
        self.row.set_visible(count != 0);
        self.capture.set_sensitive(count < MAX_SCREENSHOTS);
        self.choose.set_sensitive(count < MAX_SCREENSHOTS);
    }

    pub fn selection(&self) -> (Option<String>, Vec<String>) {
        let items = self.items.borrow();
        let mut frames = items.iter().map(|(_, data)| data.clone());
        (frames.next(), frames.collect())
    }

    pub fn connect_picker(
        self: &Rc<Self>,
        parent: &gtk::Window,
        status: &gtk::Label,
        send: &gtk::Button,
    ) {
        let (parent, status, send) = (parent.downgrade(), status.clone(), send.downgrade());
        let weak = Rc::downgrade(self);
        self.choose.connect_clicked(move |_| {
            let (Some(parent), Some(send), Some(gallery)) =
                (parent.upgrade(), send.upgrade(), weak.upgrade())
            else {
                return;
            };
            let filter = gtk::FileFilter::new();
            filter.add_mime_type("image/png");
            let picker = gtk::FileDialog::builder()
                .title("Add a public screenshot")
                .modal(true)
                .default_filter(&filter)
                .build();
            let status = status.clone();
            send.set_sensitive(false);
            gallery.choose.set_sensitive(false);
            gallery.capture.set_sensitive(false);
            gallery.row.set_sensitive(false);
            glib::spawn_future_local(async move {
                if let Ok(file) = picker.open_future(Some(&parent)).await {
                    let path = file.path();
                    let result = gtk::gio::spawn_blocking(move || {
                        import_screenshot(&path.ok_or("Choose a local PNG.")?)
                    })
                    .await
                    .unwrap_or(Err("Cannot read this PNG."));
                    match result.and_then(|png| gallery.append(png)) {
                        Ok(()) => status
                            .set_text("Screenshot added. Review all public images before sending."),
                        Err(message) => status.set_text(message),
                    }
                }
                gallery.update();
                gallery.row.set_sensitive(true);
                send.set_sensitive(true);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn gallery_previews_and_removes_only_the_selected_frame() {
        crate::tests::on_gtk_thread(|| {
            let gallery = Gallery::new();
            let mut frames = Vec::new();
            for n in 1..=4 {
                let mut buf = std::io::Cursor::new(Vec::new());
                image::RgbImage::new(n * 32, 24)
                    .write_to(&mut buf, image::ImageFormat::Png)
                    .unwrap();
                let frame = Report::encode_screenshot(buf.get_ref()).unwrap();
                gallery.append(frame.clone()).unwrap();
                frames.push(frame);
            }
            assert!(!gallery.capture.is_sensitive());
            assert!(gallery.append(frames[0].clone()).is_err());
            let second = gallery.row.first_child().unwrap().next_sibling().unwrap();
            assert!(
                second
                    .first_child()
                    .unwrap()
                    .downcast::<gtk::Picture>()
                    .unwrap()
                    .paintable()
                    .is_some()
            );
            second
                .last_child()
                .unwrap()
                .downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
            assert!(gallery.choose.is_sensitive());
            assert_eq!(
                gallery.selection(),
                (Some(frames[0].clone()), frames[2..].to_vec())
            );
            assert!(gallery.append("broken".into()).is_err());
            while let Some(cell) = gallery.row.first_child() {
                cell.last_child()
                    .unwrap()
                    .downcast::<gtk::Button>()
                    .unwrap()
                    .emit_clicked();
            }
            assert_eq!(gallery.selection(), (None, vec![]));
            assert!(!gallery.row.is_visible());
        });
    }
}
