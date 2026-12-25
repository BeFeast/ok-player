//! A row of widgets of different widths: side by side in the middle while they fit, on
//! further lines when they do not. Every widget keeps its own width.
//!
//! A FlowBox does not do this for a row that is not stretched. With one child per line
//! allowed it asks for the width of one child, gets no more, and stacks them all, while its
//! parent has kept the height of the full width (#1624).

use super::*;
use gtk::subclass::prelude::*;

mod imp {
    use super::*;

    #[derive(Default)]
    pub(crate) struct WrapRow {
        pub(super) column_spacing: Cell<i32>,
        pub(super) line_spacing: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WrapRow {
        const NAME: &'static str = "OkpWrapRow";
        type Type = super::WrapRow;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for WrapRow {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for WrapRow {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                let least = self
                    .children()
                    .map(|child| child.measure(orientation, -1).0)
                    .max();
                let all = self.lines(i32::MAX).first().map(|line| line.width);
                return (least.unwrap_or(0), all.unwrap_or(0), -1, -1);
            }
            let lines = self.lines(if for_size < 0 { i32::MAX } else { for_size });
            let gaps = self.line_spacing.get() * (lines.len() as i32 - 1).max(0);
            let height = lines.iter().map(|line| line.height).sum::<i32>() + gaps;
            (height, height, -1, -1)
        }

        fn size_allocate(&self, width: i32, _height: i32, _baseline: i32) {
            let mut y = 0;
            for line in self.lines(width) {
                let mut x = (width - line.width) / 2;
                for (child, child_width) in line.children {
                    child.size_allocate(&gdk::Rectangle::new(x, y, child_width, line.height), -1);
                    x += child_width + self.column_spacing.get();
                }
                y += line.height + self.line_spacing.get();
            }
        }
    }

    #[derive(Default)]
    struct Line {
        children: Vec<(gtk::Widget, i32)>,
        width: i32,
        height: i32,
    }

    impl WrapRow {
        fn children(&self) -> impl Iterator<Item = gtk::Widget> + use<> {
            std::iter::successors(self.obj().first_child(), |child| child.next_sibling())
                .filter(|child| child.should_layout())
        }

        fn lines(&self, room: i32) -> Vec<Line> {
            let mut lines: Vec<Line> = Vec::new();
            for child in self.children() {
                let (least, natural, ..) = child.measure(gtk::Orientation::Horizontal, -1);
                let width = natural.min(room).max(least);
                let height = child.measure(gtk::Orientation::Vertical, width).1;
                let spacing = self.column_spacing.get();
                match lines.last_mut() {
                    Some(line) if width <= room - line.width - spacing => {
                        line.width += spacing + width;
                        line.height = line.height.max(height);
                        line.children.push((child, width));
                    }
                    _ => lines.push(Line {
                        children: vec![(child, width)],
                        width,
                        height,
                    }),
                }
            }
            lines
        }
    }
}

glib::wrapper! {
    pub(crate) struct WrapRow(ObjectSubclass<imp::WrapRow>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl WrapRow {
    pub(crate) fn new(
        class: &str,
        column_spacing: i32,
        line_spacing: i32,
        children: &[&gtk::Widget],
    ) -> Self {
        let row: Self = glib::Object::builder().build();
        row.add_css_class(class);
        row.imp().column_spacing.set(column_spacing);
        row.imp().line_spacing.set(line_spacing);
        for child in children {
            child.set_parent(&row);
        }
        row
    }
}
