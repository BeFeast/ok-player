//! Adaptive OSC control bar container (issue #328).
//!
//! One full-width seek strip and a transport row with Play pinned to centre.
//! The core lays out both rows from GTK's measurements and marks commands
//! that only fit in More. Unmap those controls so they cannot intercept a
//! click, grab focus or force a narrow tile wider than the visible content.

use super::*;
use gtk::graphene;
use gtk::gsk;
use gtk::subclass::prelude::*;
use okp_core::osc_overflow::{self, OscControlId, OscSlot};

/// Horizontal inset of the control content from the pill edge. Matches the
/// `.okp-controls` design padding; kept here (with CSS padding zeroed) so the
/// custom allocation owns the geometry rather than fighting GTK's CSS gadget.
pub(crate) const PAD_HORIZONTAL: i32 = 14;
/// Vertical inset of the control content from the pill edge.
pub(crate) const PAD_VERTICAL: i32 = 7;
/// Gap between adjacent visible controls.
pub(crate) const SPACING: i32 = 8;

/// Measure each child's baseline width. Fixed controls render at their natural
/// width; the flexible timeline reports its minimum so the policy can grow it
/// into the leftover slack.
fn measure_slots(children: &[(gtk::Widget, OscControlId)]) -> Vec<OscSlot> {
    children
        .iter()
        .map(|(child, id)| {
            let (min, nat, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
            let baseline = if id.is_flexible() {
                min.max(1)
            } else {
                nat.max(min)
            };
            OscSlot::new(*id, baseline.max(0))
        })
        .collect()
}

fn row_heights(children: &[(gtk::Widget, OscControlId)]) -> (i32, i32) {
    let (mut seek, mut transport) = (0, 0);
    for (child, id) in children {
        let (min, nat, _, _) = child.measure(gtk::Orientation::Vertical, -1);
        let row = if id.is_seek_row() {
            &mut seek
        } else {
            &mut transport
        };
        *row = (*row).max(nat.max(min));
    }
    (seek, transport)
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub(crate) struct OscBar {
        pub(super) children: RefCell<Vec<(gtk::Widget, OscControlId)>>,
        /// Shared sink for the controls the policy folded into the overflow
        /// menu at the current width. The overflow popover reads it to surface
        /// the collapsed actions. Written only when the set actually changes.
        pub(super) collapsed_sink: RefCell<Option<Rc<RefCell<Vec<OscControlId>>>>>,
        pub(super) debug_last_size: Cell<Option<(i32, i32)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for OscBar {
        const NAME: &'static str = "OkpOscBar";
        type Type = super::OscBar;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for OscBar {
        fn dispose(&self) {
            for (child, _) in self.children.borrow_mut().drain(..) {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for OscBar {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let children = self.children.borrow();
            match orientation {
                gtk::Orientation::Horizontal => {
                    let slots = measure_slots(&children);
                    // Report the floor at the *compact* metrics — the narrowest
                    // row this widget can actually honour. GTK never allocates a
                    // widget less than the minimum it reports, so a minimum the
                    // bar cannot lay out inside is handed back verbatim in a
                    // narrower window and the tail is clipped rather than
                    // reflowed (#729).
                    let min = osc_overflow::split_floor_width(
                        &slots,
                        SPACING,
                        osc_overflow::COMPACT_PADDING,
                    );
                    let nat = osc_overflow::natural_min_width(&slots, SPACING) + PAD_HORIZONTAL * 2;
                    (min, nat.max(min), -1, -1)
                }
                gtk::Orientation::Vertical => {
                    let (seek, transport) = row_heights(&children);
                    let total = seek + transport + PAD_VERTICAL * 2;
                    (total, total, -1, -1)
                }
                _ => (0, 0, -1, -1),
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let children = self.children.borrow();
            if children.is_empty() {
                return;
            }
            let slots = measure_slots(&children);
            let layout = osc_overflow::plan_split(&slots, width, SPACING, PAD_HORIZONTAL);
            let (seek_height, transport_height) = row_heights(&children);
            let log_layout = env::var_os("OKP_DEBUG_OSC_LAYOUT").is_some()
                && self.debug_last_size.replace(Some((width, height))) != Some((width, height));

            if let Some(sink) = self.collapsed_sink.borrow().as_ref() {
                let collapsed = layout.collapsed();
                if *sink.borrow() != collapsed {
                    sink.replace(collapsed);
                }
            }
            // Mirror the whole row for right-to-left locales so the visual order
            // of actions follows the text direction while Play stays centred.
            let rtl = self.obj().direction() == gtk::TextDirection::Rtl;
            for ((child, id), placement) in children.iter().zip(layout.placements.iter()) {
                debug_assert_eq!(
                    *id, placement.id,
                    "child order diverged from the policy plan"
                );
                if !placement.visible {
                    // Unmaps the control: it stops being painted, focusable, or
                    // hit-testable, and its action lives on in the overflow menu.
                    child.set_child_visible(false);
                    if log_layout {
                        eprintln!(
                            "osc-layout: id={id:?} visible=false bar_width={width} bar_height={height}"
                        );
                    }
                    continue;
                }
                child.set_child_visible(true);
                // The pill inset is whatever the policy laid the row out
                // against, not the design constant: it tightens at narrow
                // widths and the children have to follow it.
                let x = if rtl {
                    width - layout.pad_end - placement.x - placement.width
                } else {
                    layout.pad_start + placement.x
                };
                let (y, content_height) = if id.is_seek_row() {
                    (PAD_VERTICAL, seek_height)
                } else {
                    (PAD_VERTICAL + seek_height, transport_height)
                };
                let transform =
                    gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32));
                // Each control is allocated the content height and centres
                // itself with its own valign, matching the previous GtkBox.
                child.allocate(placement.width, content_height, -1, Some(transform));
                if log_layout {
                    eprintln!(
                        "osc-layout: id={id:?} visible=true x={} y={} width={} height={} bar_width={width} bar_height={height}",
                        x, y, placement.width, content_height
                    );
                }
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            for (child, _) in self.children.borrow().iter() {
                widget.snapshot_child(child, snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub(crate) struct OscBar(ObjectSubclass<imp::OscBar>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for OscBar {
    fn default() -> Self {
        Self::new()
    }
}

impl OscBar {
    pub(crate) fn new() -> Self {
        glib::Object::builder().build()
    }

    /// Append a control in canonical order, tagged with the policy id that
    /// governs its collapse priority.
    pub(crate) fn push(&self, child: &impl IsA<gtk::Widget>, id: OscControlId) {
        let child = child.clone().upcast::<gtk::Widget>();
        // Style-free markers so the geometry diagnostic can report each slot's
        // rectangle under the control's own name (#729).
        child.add_css_class(osc_overflow::SLOT_CSS_CLASS);
        child.add_css_class(id.slot_css_class());
        child.set_parent(self);
        self.imp().children.borrow_mut().push((child, id));
    }

    /// Point the bar at a shared vec that mirrors, at the live window width,
    /// the controls folded into the overflow menu, so the `…` popover can
    /// surface their actions.
    pub(crate) fn set_collapsed_sink(&self, sink: Rc<RefCell<Vec<OscControlId>>>) {
        self.imp().collapsed_sink.replace(Some(sink));
    }
}
