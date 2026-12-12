//! Layout of the resume shelf. The controls are ordinary GTK buttons, so the
//! focus ring, accessibility tree and pointer target all follow the same bounds.

use super::*;
use gtk::subclass::prelude::*;

fn frames(width: i32, height: i32, count: usize) -> Vec<gtk::Allocation> {
    let gap = (width / 58).clamp(6, 16);
    let lead = if count == 1 {
        width
    } else if count == 2 {
        (width - gap) * 11 / 20
    } else {
        (width - gap) * if width < 540 { 58 } else { 65 } / 100
    };
    let mut result = vec![gtk::Allocation::new(0, 0, lead, height)];
    if count > 1 {
        let x = lead + gap;
        let top = if count == 2 {
            height
        } else {
            (height - gap) / 2
        };
        result.push(gtk::Allocation::new(x, 0, width - x, top));
        if count > 2 {
            let y = top + gap;
            result.push(gtk::Allocation::new(x, y, width - x, height - y));
        }
    }
    result
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ResumeShelf;

    #[glib::object_subclass]
    impl ObjectSubclass for ResumeShelf {
        const NAME: &'static str = "OkpResumeShelf";
        type Type = super::ResumeShelf;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for ResumeShelf {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for ResumeShelf {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                return (236, 864, -1, -1);
            }
            let width = if size < 0 { 864 } else { size };
            let natural = (width * 3 / 8).clamp(164, 324);
            (114, natural, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let shelf = self.obj();
            let count =
                std::iter::successors(shelf.first_child(), |child| child.next_sibling()).count();
            let mut child = shelf.first_child();
            for frame in frames(width, height, count) {
                let Some(card) = child else { break };
                card.size_allocate(&frame, baseline);
                child = card.next_sibling();
            }
        }
    }
}

glib::wrapper! {
    pub struct ResumeShelf(ObjectSubclass<imp::ResumeShelf>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl ResumeShelf {
    pub(crate) fn with_cards(cards: impl Iterator<Item = gtk::Button>) -> Self {
        let shelf: Self = glib::Object::new();
        shelf.add_css_class("okp-recents-shelf");
        for card in cards {
            card.set_parent(&shelf);
        }
        shelf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_two_and_three_videos_fill_their_allocation_without_overlap() {
        for width in [236, 349, 408, 540, 779, 864] {
            for height in [114, 169, 315] {
                for count in 1..=3 {
                    let rects = frames(width, height, count);
                    assert_eq!(rects.len(), count);
                    assert_eq!(rects[0].height(), height);
                    let last = rects.last().unwrap();
                    assert_eq!(last.x() + last.width(), width);
                    assert_eq!(last.y() + last.height(), height);
                    for (index, rect) in rects.iter().enumerate() {
                        assert!(rect.height() >= 48 && rect.width() >= 80);
                        for other in &rects[..index] {
                            assert!(rect.intersect(other).is_none());
                        }
                    }
                }
            }
        }
    }
}
