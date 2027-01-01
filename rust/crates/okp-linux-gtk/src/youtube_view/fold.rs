//! A place in a row that opens and closes sideways, and its neighbours move along.
//!
//! A `GtkRevealer` goes by the clock: a frame that takes long, as the one right after a click does on a
//! full page, is time in which nothing is drawn, and the movement jumps over it. This one goes by the
//! frames that are drawn, so it can be a moment longer, and never leaps.
use super::*;
use gtk::subclass::prelude::*;

/// From one end to the other, in microseconds.
const LENGTH: f64 = 240_000.;
/// What one frame may move, however long the one before it took.
const LONGEST_STEP: i64 = 25_000;

mod imp {
    use super::*;

    #[derive(Default)]
    pub(crate) struct Fold {
        /// 0 is closed and 1 is open.
        pub(super) at: Cell<f64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Fold {
        const NAME: &'static str = "OkpFold";
        type Type = super::Fold;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Fold {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Fold {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let Some(child) = self.obj().first_child() else {
                return (0, 0, -1, -1);
            };
            let width = child.measure(gtk::Orientation::Horizontal, -1).1;
            let size = if orientation == gtk::Orientation::Horizontal {
                let at = self.at.get();
                // It begins and ends gently.
                (f64::from(width) * at * at * (3. - 2. * at)).round() as i32
            } else {
                child.measure(orientation, width).1
            };
            (size, size, -1, -1)
        }

        /// The child keeps its width, and is cut off where the next one begins.
        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            if let Some(child) = self.obj().first_child() {
                let whole = child.measure(gtk::Orientation::Horizontal, -1).1;
                child.size_allocate(&gdk::Rectangle::new(0, 0, whole.max(width), height), -1);
            }
        }
    }
}

glib::wrapper! {
    pub(crate) struct Fold(ObjectSubclass<imp::Fold>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Fold {
    pub fn new(child: &gtk::Box, open: bool) -> Self {
        let fold: Self = glib::Object::builder().build();
        fold.set_overflow(gtk::Overflow::Hidden);
        fold.set_child(child);
        fold.put(f64::from(open));
        fold
    }
    pub fn set_child(&self, child: &gtk::Box) {
        while let Some(old) = self.first_child() {
            old.unparent();
        }
        child.set_parent(self);
    }
    fn put(&self, at: f64) {
        self.imp().at.set(at);
        if let Some(child) = self.first_child() {
            child.set_opacity(at);
        }
        self.queue_resize();
    }
    /// Open or close, and then `done`.
    pub fn go(&self, open: bool, done: impl Fn(&Self) + 'static) {
        let end = f64::from(open);
        let moves = gtk::Settings::default().is_none_or(|it| it.is_gtk_enable_animations());
        if !moves || !self.is_mapped() {
            self.put(end);
            done(self);
            return;
        }
        let before = Cell::new(None);
        self.add_tick_callback(move |fold, clock| {
            let now = clock.frame_time();
            let passed = before.replace(Some(now)).map_or(0, |it: i64| now - it);
            let step = passed.clamp(0, LONGEST_STEP) as f64 / LENGTH;
            let at = fold.imp().at.get() + if open { step } else { -step };
            fold.put(at.clamp(0., 1.));
            if fold.imp().at.get() == end {
                done(fold);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
}
