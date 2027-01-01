//! Limit both decoded images and concurrent requests. Only fetch near the viewport.
use super::*;
use std::collections::VecDeque;

const CAPACITY: usize = 160;
struct Lru<T>(VecDeque<(String, T)>);
impl<T> Default for Lru<T> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}
impl<T> Lru<T> {
    fn get(&mut self, key: &str) -> Option<&T> {
        let index = self.0.iter().position(|(k, _)| k == key)?;
        let hit = self.0.remove(index)?;
        self.0.push_front(hit);
        Some(&self.0.front()?.1)
    }
    fn put(&mut self, key: String, value: T) {
        self.0.retain(|(k, _)| k != &key);
        self.0.push_front((key, value));
        self.0.truncate(CAPACITY);
    }
}

fn allowed(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|s| s.split_once('/'))
        .is_some_and(|(host, _)| {
            matches!(
                host,
                "i.ytimg.com"
                    | "i1.ytimg.com"
                    | "i2.ytimg.com"
                    | "i3.ytimg.com"
                    | "i4.ytimg.com"
                    | "img.youtube.com"
            )
        })
}
fn download(url: &str) -> Option<image::RgbImage> {
    if !allowed(url) {
        return None;
    }
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(7)))
        .build();
    let mut reply = okp_core::web_agent::agent(config).get(url).call().ok()?;
    let bytes = reply
        .body_mut()
        .with_config()
        .limit(3 * 1024 * 1024)
        .read_to_vec()
        .ok()?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2560);
    limits.max_image_height = Some(2560);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    Some(scaled(img))
}
fn scaled(img: image::DynamicImage) -> image::RgbImage {
    if img.width() > 320 || img.height() > 180 {
        img.thumbnail(320, 180).into_rgb8()
    } else {
        img.into_rgb8()
    }
}
#[derive(Default)]
pub(super) struct Thumbnails {
    cache: RefCell<Lru<gdk::Texture>>,
    pending: RefCell<Vec<(String, glib::WeakRef<gtk::Picture>)>>,
    /// Asked for once and not loaded; asked for again with the next render.
    failed: RefCell<Vec<(String, glib::WeakRef<gtk::Picture>)>>,
    loading: RefCell<HashSet<String>>,
    epoch: Cell<u64>,
}
impl Thumbnails {
    pub fn loaded(&self, url: &str) -> Option<gdk::Texture> {
        self.cache.borrow_mut().get(url).cloned()
    }
    #[cfg(test)]
    pub fn keep(&self, url: &str, picture: gdk::Texture) {
        self.cache.borrow_mut().put(url.into(), picture);
    }
    pub fn reset_targets(&self) {
        self.pending.borrow_mut().clear();
        self.failed.borrow_mut().clear();
    }
    /// A failed picture gets one more try with every render, never in a tight loop.
    pub fn retry_failed(&self) {
        let failed = self.failed.take();
        self.pending
            .borrow_mut()
            .extend(failed.into_iter().filter(|(_, p)| p.upgrade().is_some()));
    }
    pub fn clear(&self) {
        self.epoch.set(self.epoch.get() + 1);
        self.reset_targets();
        self.cache.replace(Lru::default());
    }
    /// A picture that is there already needs no empty frame first.
    pub fn show_loaded(&self, picture: &gtk::Picture, url: &str) {
        if let Some(texture) = self.cache.borrow_mut().get(url) {
            picture.set_paintable(Some(texture));
        }
    }
    pub fn request(self: &Rc<Self>, picture: &gtk::Picture, url: &str) {
        self.pending
            .borrow_mut()
            .push((url.into(), picture.downgrade()));
    }
    pub fn pump(self: &Rc<Self>, view: &gtk::ScrolledWindow) {
        if !view.is_mapped() {
            return;
        }
        // Pictures hold strong references too. Release them outside the prefetch
        // band, otherwise paging through a long feed would bypass the LRU bound.
        let mut requests = Vec::new();
        for (url, target) in self.pending.borrow().iter() {
            let Some(p) = target.upgrade().filter(|p| p.is_mapped() && p.width() > 0) else {
                continue;
            };
            let Some(rect) = p.compute_bounds(view) else {
                continue;
            };
            if rect.y() < -500. || rect.y() > view.height() as f32 + 400. {
                if p.paintable().is_some() {
                    p.set_paintable(gdk::Paintable::NONE);
                }
            } else if p.paintable().is_none() {
                if let Some(t) = self.cache.borrow_mut().get(url) {
                    p.set_paintable(Some(t));
                } else if self.loading.borrow().len() + requests.len() < 5
                    && !self.loading.borrow().contains(url)
                    && !requests.contains(url)
                {
                    requests.push(url.clone());
                }
            }
        }
        for url in requests {
            self.loading.borrow_mut().insert(url.clone());
            let epoch = self.epoch.get();
            let weak = Rc::downgrade(self);
            let scroller = view.downgrade();
            glib::spawn_future_local(async move {
                let src = url.clone();
                let result = gtk::gio::spawn_blocking(move || download(&src)).await;
                let Some(pool) = weak.upgrade() else {
                    return;
                };
                pool.loading.borrow_mut().remove(&url);
                if epoch == pool.epoch.get() {
                    let texture = result.ok().flatten().map(|img| {
                        let (w, h) = img.dimensions();
                        gdk::MemoryTexture::new(
                            w as i32,
                            h as i32,
                            gdk::MemoryFormat::R8g8b8,
                            &glib::Bytes::from_owned(img.into_raw()),
                            w as usize * 3,
                        )
                        .upcast::<gdk::Texture>()
                    });
                    if let Some(t) = texture {
                        pool.cache.borrow_mut().put(url, t);
                    } else {
                        let (failed, pending) = pool
                            .pending
                            .take()
                            .into_iter()
                            .partition(|(key, _)| key == &url);
                        pool.pending.replace(pending);
                        pool.failed.borrow_mut().extend::<Vec<_>>(failed);
                    }
                }
                if let Some(scroller) = scroller.upgrade() {
                    pool.pump(&scroller);
                }
            });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{on_gtk_thread, settle_main_loop};

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_picture_that_did_not_load_is_asked_for_again_with_the_next_render() {
        on_gtk_thread(|| {
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let window = gtk::ApplicationWindow::builder()
                .default_width(1050)
                .default_height(640)
                .build();
            let surface = build_empty_surface(&window, state, Rc::new(StatusToast::new()));
            let view = &surface.youtube;
            // Refused before any request is made, which is a failure like any other.
            let url = "http://i.ytimg.com/refused.jpg";
            let page = okp_core::youtube_browse::BrowsePage {
                videos: vec![FeedVideo {
                    video_id: "video000000".into(),
                    title: "Episode".into(),
                    thumbnail_url: Some(url.into()),
                    ..Default::default()
                }],
                ..Default::default()
            };
            view.data
                .borrow_mut()
                .page(Some(&FeedKey::Subscriptions), &page, true);
            window.set_child(Some(surface.widget()));
            window.present();
            surface.show_youtube();
            settle_main_loop(40);
            let pool = &view.thumbnails;
            let card = view.cards.borrow()[0].0.clone();
            assert!(pool.loading.borrow().is_empty() && pool.pending.borrow().is_empty());
            assert_eq!(pool.failed.borrow().len(), 1);

            view.render_feed();
            assert_eq!(view.cards.borrow()[0].0, card, "the card itself is kept");
            assert!(pool.loading.borrow().contains(url), "one new try");
            settle_main_loop(20);
            assert!(pool.loading.borrow().is_empty(), "and no loop");
            window.close();
        });
    }
    #[test]
    fn youtube_thumbnail_limits() {
        assert_eq!(
            scaled(image::DynamicImage::new_rgb8(1280, 720)).dimensions(),
            (320, 180)
        );
        assert_eq!(
            scaled(image::DynamicImage::new_rgb8(90, 360)).dimensions(),
            (45, 180)
        );
        assert_eq!(
            scaled(image::DynamicImage::new_rgb8(80, 45)).dimensions(),
            (80, 45)
        );
        let mut cache = Lru::default();
        for i in 0..200 {
            cache.put(i.to_string(), i);
        }
        assert_eq!(cache.0.len(), 160);
    }
    #[test]
    fn recently_used_thumbnails_survive_eviction_and_untrusted_urls_are_refused() {
        let mut cache = Lru::default();
        for i in 0..CAPACITY {
            cache.put(i.to_string(), i);
        }
        assert_eq!(cache.get("0"), Some(&0));
        cache.put("new".into(), 555);
        assert_eq!(cache.0.len(), CAPACITY);
        assert!(cache.get("1").is_none());
        assert_eq!(cache.get("0"), Some(&0));
        assert!(allowed("https://i.ytimg.com/vi/image.jpg"));
        assert!(!allowed("http://i.ytimg.com/vi/image.jpg"));
        assert!(!allowed("https://i.ytimg.com@invalid.example/test"));
    }
}
