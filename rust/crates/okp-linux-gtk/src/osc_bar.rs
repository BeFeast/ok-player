//! Adaptive Video III OSC control bar container (OK Player III, issue #1329).
//!
//! The bar holds controls only. What is playing, and its chapter, are named in the window's
//! top strip, where a long title has the whole width instead of a corner of the transport.
//!
//! Wide windows (>= 680 px) use two rows:
//! - Row 1: Elapsed + full-width Seek slider + Duration.
//! - Row 2: Speed, Subtitles, Audio, Screenshot, Video Details / Media Information and More
//!   flush left; Play/Pause (plus Previous/Next only when > 1 item) strictly centered on the
//!   window axis; Volume, the Chapters / Up Next panel buttons and Fullscreen on the right.
//!
//! Narrow windows (< 680 px) keep the same two rows with fewer controls:
//! - Row 1: Elapsed + full-width Seek slider + Duration.
//! - Row 2: Chapters, Subtitles, Audio and Video Details / Media Information when they fit
//!   (left), centered Play/Pause, Volume when it fits, More + Up Next (right).

use super::*;
use gtk::graphene;
use gtk::gsk;
use gtk::subclass::prelude::*;
use okp_core::osc_overflow::{self, OscControlId};

/// Horizontal inset of the control content from the pill edge. Matches the
/// `.okp-controls` design padding; kept here (with CSS padding zeroed) so the
/// custom allocation owns the geometry rather than fighting GTK's CSS gadget.
pub(crate) const PAD_HORIZONTAL: i32 = 14;
/// Vertical inset of the control content from the pill edge.
pub(crate) const PAD_VERTICAL: i32 = 7;
/// Maximum floating OSC width on wide/4K displays so controls stay sculpted and cohesive.
pub(crate) const MAX_WIDE_WIDTH: i32 = 1160;
/// Gap between adjacent visible controls.
pub(crate) const SPACING: i32 = 8;

/// Breakpoint below which the OSC switches from the two-row wide layout to the
/// three-row narrow layout.
pub(crate) const NARROW_BREAKPOINT: i32 = 680;
const WIDE_ROW1_HEIGHT: i32 = 24;
const WIDE_ROW2_HEIGHT: i32 = 44;
const WIDE_ROW_GAP: i32 = 6;
const NARROW_TIMELINE_HEIGHT: i32 = 24;
const NARROW_CONTROLS_HEIGHT: i32 = 44;
const NARROW_ROW_GAP: i32 = 6;
/// Widest a Chapters / Up Next button gets in a narrow bar, where it shows its icon alone.
const NARROW_PANEL_BUTTON_WIDTH: i32 = 40;

/// Marker CSS class for the OSC Video Details / Media Information button slot.
pub(crate) const MEDIA_INFO_SLOT_CSS_CLASS: &str = "okp-osc-slot-media-info";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VideoIIIKind {
    Core(OscControlId),
    MediaInfo,
    MediaInfoButton,
    PanelDivider,
    UpNext,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VideoIIIRect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VideoIIIPlacement {
    pub(crate) kind: VideoIIIKind,
    pub(crate) visible: bool,
    pub(crate) rect: VideoIIIRect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VideoIIILayout {
    pub(crate) narrow: bool,
    pub(crate) placements: Vec<VideoIIIPlacement>,
    pub(crate) collapsed: Vec<OscControlId>,
}

/// Pure, unit-tested geometry planner for the Video III OSC bar.
///
/// Guarantees that `Play` is strictly centered on `width / 2` regardless of
/// title length, timecode width, playlist count, or side-panel toggle state.
pub(crate) fn plan_video_iii_layout(
    width: i32,
    height: i32,
    slots: &[(VideoIIIKind, i32, i32)],
    show_prev_next: bool,
) -> VideoIIILayout {
    let narrow = width < NARROW_BREAKPOINT;
    let pad_h = if width < 420 { 10 } else { PAD_HORIZONTAL };
    let mut placements: Vec<VideoIIIPlacement> = slots
        .iter()
        .map(|(kind, _, _)| VideoIIIPlacement {
            kind: *kind,
            visible: false,
            rect: VideoIIIRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
        })
        .collect();

    let find_idx = |target: VideoIIIKind| slots.iter().position(|(k, _, _)| *k == target);
    let nat_w =
        |target: VideoIIIKind| -> i32 { find_idx(target).map_or(0, |idx| slots[idx].1.max(0)) };
    let set_rect =
        |placements: &mut [VideoIIIPlacement], target: VideoIIIKind, rect: VideoIIIRect| {
            if let Some(idx) = find_idx(target) {
                placements[idx].visible = rect.width > 0 && rect.height > 0;
                placements[idx].rect = rect;
            }
        };

    let play_w = nat_w(VideoIIIKind::Core(OscControlId::Play)).max(36);
    let prev_w = nat_w(VideoIIIKind::Core(OscControlId::Previous)).max(30);
    let next_w = nat_w(VideoIIIKind::Core(OscControlId::Next)).max(30);
    let elapsed_w = nat_w(VideoIIIKind::Core(OscControlId::Elapsed)).max(44);
    let duration_w = nat_w(VideoIIIKind::Core(OscControlId::Duration)).max(44);

    if narrow {
        let row1_y = PAD_VERTICAL;
        let row2_y = row1_y + NARROW_TIMELINE_HEIGHT + NARROW_ROW_GAP;
        let content_right = (width - pad_h).max(pad_h);

        // Row 1: Elapsed + Seek + Duration
        let seek_left = pad_h + elapsed_w + SPACING;
        let seek_right = content_right - duration_w - SPACING;
        if seek_right - seek_left >= 40 {
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Elapsed),
                VideoIIIRect {
                    x: pad_h,
                    y: row1_y,
                    width: elapsed_w,
                    height: NARROW_TIMELINE_HEIGHT,
                },
            );
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Timeline),
                VideoIIIRect {
                    x: seek_left,
                    y: row1_y,
                    width: seek_right - seek_left,
                    height: NARROW_TIMELINE_HEIGHT,
                },
            );
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Duration),
                VideoIIIRect {
                    x: content_right - duration_w,
                    y: row1_y,
                    width: duration_w,
                    height: NARROW_TIMELINE_HEIGHT,
                },
            );
        } else {
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Timeline),
                VideoIIIRect {
                    x: pad_h,
                    y: row1_y,
                    width: (content_right - pad_h).max(1),
                    height: NARROW_TIMELINE_HEIGHT,
                },
            );
        }

        // Row 2: Play/Pause strictly centered, panels and tracks around it.
        let play_x = (width - play_w) / 2;
        set_rect(
            &mut placements,
            VideoIIIKind::Core(OscControlId::Play),
            VideoIIIRect {
                x: play_x,
                y: row2_y,
                width: play_w,
                height: NARROW_CONTROLS_HEIGHT,
            },
        );
        let mut center_left = play_x;
        let mut center_right = play_x + play_w;

        let chap_w =
            nat_w(VideoIIIKind::Core(OscControlId::Chapters)).min(NARROW_PANEL_BUTTON_WIDTH);
        let up_next_w = nat_w(VideoIIIKind::UpNext).min(NARROW_PANEL_BUTTON_WIDTH);
        let more_w = nat_w(VideoIIIKind::Core(OscControlId::Overflow)).max(32);
        let vol_w = nat_w(VideoIIIKind::Core(OscControlId::Volume)).min(NARROW_PANEL_BUTTON_WIDTH);

        if show_prev_next
            && play_x - prev_w - SPACING >= pad_h + chap_w + SPACING
            && play_x + play_w + SPACING + next_w
                <= content_right - up_next_w - more_w - vol_w - SPACING * 2
        {
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Previous),
                VideoIIIRect {
                    x: play_x - SPACING - prev_w,
                    y: row2_y,
                    width: prev_w,
                    height: NARROW_CONTROLS_HEIGHT,
                },
            );
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Next),
                VideoIIIRect {
                    x: play_x + play_w + SPACING,
                    y: row2_y,
                    width: next_w,
                    height: NARROW_CONTROLS_HEIGHT,
                },
            );
            center_left = play_x - SPACING - prev_w;
            center_right = play_x + play_w + SPACING + next_w;
        }

        // Left of Play, in the order they are reached for: the chapter list, tracks, then details.
        let mut left_cursor = pad_h;
        for (kind, slot_w) in [
            (VideoIIIKind::Core(OscControlId::Chapters), chap_w),
            (
                VideoIIIKind::Core(OscControlId::Subtitles),
                nat_w(VideoIIIKind::Core(OscControlId::Subtitles)),
            ),
            (
                VideoIIIKind::Core(OscControlId::Audio),
                nat_w(VideoIIIKind::Core(OscControlId::Audio)),
            ),
            (
                VideoIIIKind::MediaInfoButton,
                nat_w(VideoIIIKind::MediaInfoButton),
            ),
        ] {
            if slot_w > 0 && left_cursor + slot_w + SPACING <= center_left {
                set_rect(
                    &mut placements,
                    kind,
                    VideoIIIRect {
                        x: left_cursor,
                        y: row2_y,
                        width: slot_w,
                        height: NARROW_CONTROLS_HEIGHT,
                    },
                );
                left_cursor += slot_w + 6;
            }
        }

        // Right of Play, from the edge inwards: Up Next (only when both required pillars
        // still fit), More, then compact Volume (mute + wick button). Volume and Overflow
        // stay visible all the way down to the portrait-fit floor.
        let right_avail = (content_right - (center_right + SPACING)).max(0);
        let required_right = more_w + if vol_w > 0 { 6 + vol_w } else { 0 };
        let include_up_next = up_next_w > 0 && up_next_w + 6 + required_right <= right_avail;
        let mut right_cursor = content_right;
        for (kind, slot_w) in [
            (
                VideoIIIKind::UpNext,
                if include_up_next { up_next_w } else { 0 },
            ),
            (VideoIIIKind::Core(OscControlId::Overflow), more_w),
            (VideoIIIKind::Core(OscControlId::Volume), vol_w),
        ] {
            if slot_w > 0 && right_cursor - slot_w >= center_right + SPACING {
                right_cursor -= slot_w;
                set_rect(
                    &mut placements,
                    kind,
                    VideoIIIRect {
                        x: right_cursor,
                        y: row2_y,
                        width: slot_w,
                        height: NARROW_CONTROLS_HEIGHT,
                    },
                );
                right_cursor -= 6;
            }
        }
    } else {
        let row1_y = PAD_VERTICAL;
        let row2_y = row1_y + WIDE_ROW1_HEIGHT + WIDE_ROW_GAP;
        let row2_h = (height - row2_y - PAD_VERTICAL).max(WIDE_ROW2_HEIGHT);
        let content_right = (width - pad_h).max(pad_h);

        // Row 1: Elapsed + full-width Seek + Duration
        set_rect(
            &mut placements,
            VideoIIIKind::Core(OscControlId::Elapsed),
            VideoIIIRect {
                x: pad_h,
                y: row1_y,
                width: elapsed_w,
                height: WIDE_ROW1_HEIGHT,
            },
        );
        set_rect(
            &mut placements,
            VideoIIIKind::Core(OscControlId::Duration),
            VideoIIIRect {
                x: content_right - duration_w,
                y: row1_y,
                width: duration_w,
                height: WIDE_ROW1_HEIGHT,
            },
        );
        let seek_x = pad_h + elapsed_w + SPACING;
        let seek_w = (content_right - duration_w - SPACING - seek_x).max(48);
        set_rect(
            &mut placements,
            VideoIIIKind::Core(OscControlId::Timeline),
            VideoIIIRect {
                x: seek_x,
                y: row1_y,
                width: seek_w,
                height: WIDE_ROW1_HEIGHT,
            },
        );

        // Row 2 Center: strictly centered Play/Pause (+ Prev/Next only when >1 item)
        let play_x = (width - play_w) / 2;
        set_rect(
            &mut placements,
            VideoIIIKind::Core(OscControlId::Play),
            VideoIIIRect {
                x: play_x,
                y: row2_y,
                width: play_w,
                height: row2_h,
            },
        );
        let (center_left, center_right) = if show_prev_next {
            let prev_x = play_x - SPACING - prev_w;
            let next_x = play_x + play_w + SPACING;
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Previous),
                VideoIIIRect {
                    x: prev_x,
                    y: row2_y,
                    width: prev_w,
                    height: row2_h,
                },
            );
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Next),
                VideoIIIRect {
                    x: next_x,
                    y: row2_y,
                    width: next_w,
                    height: row2_h,
                },
            );
            (prev_x, next_x + next_w)
        } else {
            (play_x, play_x + play_w)
        };

        // Row 2 Right (right-to-left): Fullscreen, Up Next, Chapters, Volume
        let mut right_cursor = content_right;
        let right_min = center_right + 8;
        let vol_w = nat_w(VideoIIIKind::Core(OscControlId::Volume));
        let vol_reserve = if vol_w > 0 { vol_w + 6 } else { 0 };

        let fs_w = nat_w(VideoIIIKind::Core(OscControlId::Fullscreen));
        if fs_w > 0 && right_cursor - fs_w >= right_min {
            right_cursor -= fs_w;
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Fullscreen),
                VideoIIIRect {
                    x: right_cursor,
                    y: row2_y,
                    width: fs_w,
                    height: row2_h,
                },
            );
            right_cursor -= 4;
        }

        let up_next_w = nat_w(VideoIIIKind::UpNext);
        if up_next_w > 0 && right_cursor - up_next_w >= right_min + vol_reserve {
            right_cursor -= up_next_w;
            set_rect(
                &mut placements,
                VideoIIIKind::UpNext,
                VideoIIIRect {
                    x: right_cursor,
                    y: row2_y,
                    width: up_next_w,
                    height: row2_h,
                },
            );
            right_cursor -= 4;
        }

        let chap_w = nat_w(VideoIIIKind::Core(OscControlId::Chapters));
        if chap_w > 0 && right_cursor - chap_w >= right_min + vol_reserve {
            right_cursor -= chap_w;
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Chapters),
                VideoIIIRect {
                    x: right_cursor,
                    y: row2_y,
                    width: chap_w,
                    height: row2_h,
                },
            );
            right_cursor -= 6;
        }

        let vol_avail = (right_cursor - right_min).max(0);
        if vol_w > 0 && vol_avail >= vol_w {
            right_cursor -= vol_w;
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Volume),
                VideoIIIRect {
                    x: right_cursor,
                    y: row2_y,
                    width: vol_w,
                    height: row2_h,
                },
            );
        }

        // Row 2 left: the secondary controls, flush left. The title and the chapter live in
        // the window's top strip, so nothing here competes with them for width.
        let center_gap = if width >= 1060 { 20 } else { 14 };
        let left_limit = (center_left - center_gap).max(pad_h);
        let left_avail = (left_limit - pad_h).max(0);

        // More (`...`) stays reachable first; the rest fit in priority order.
        let secondary_priority = [
            VideoIIIKind::Core(OscControlId::Overflow),
            VideoIIIKind::Core(OscControlId::Subtitles),
            VideoIIIKind::Core(OscControlId::Audio),
            VideoIIIKind::Core(OscControlId::Speed),
            VideoIIIKind::MediaInfoButton,
            VideoIIIKind::Core(OscControlId::Screenshot),
        ];
        // Display order, left to right: Speed, Subtitles, Audio, Screenshot, Info, More
        let secondary_order = [
            VideoIIIKind::Core(OscControlId::Speed),
            VideoIIIKind::Core(OscControlId::Subtitles),
            VideoIIIKind::Core(OscControlId::Audio),
            VideoIIIKind::Core(OscControlId::Screenshot),
            VideoIIIKind::MediaInfoButton,
            VideoIIIKind::Core(OscControlId::Overflow),
        ];

        let mut chosen_secondary: Vec<VideoIIIKind> = Vec::new();
        let mut secondary_total = 0;
        for kind in secondary_priority {
            let w = nat_w(kind);
            if w == 0 {
                continue;
            }
            let gap = if chosen_secondary.is_empty() { 0 } else { 6 };
            if secondary_total + gap + w <= left_avail {
                secondary_total += gap + w;
                chosen_secondary.push(kind);
            }
        }

        let mut sec_cursor = pad_h;
        for kind in secondary_order {
            if !chosen_secondary.contains(&kind) {
                continue;
            }
            let w = nat_w(kind);
            set_rect(
                &mut placements,
                kind,
                VideoIIIRect {
                    x: sec_cursor,
                    y: row2_y,
                    width: w,
                    height: row2_h,
                },
            );
            sec_cursor += w + 6;
        }
    }

    let collapsed = placements
        .iter()
        .filter_map(|p| match p.kind {
            VideoIIIKind::Core(id) if !p.visible => Some(id),
            _ => None,
        })
        .collect();

    VideoIIILayout {
        narrow,
        placements,
        collapsed,
    }
}

fn measure_children(children: &[(gtk::Widget, VideoIIIKind)]) -> Vec<(VideoIIIKind, i32, i32)> {
    children
        .iter()
        .map(|(child, kind)| {
            let (min_w, nat_w, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
            let (min_h, nat_h, _, _) = child.measure(gtk::Orientation::Vertical, -1);
            (*kind, nat_w.max(min_w).max(0), nat_h.max(min_h).max(0))
        })
        .collect()
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub(crate) struct OscBar {
        pub(super) children: RefCell<Vec<(gtk::Widget, VideoIIIKind)>>,
        pub(super) collapsed_sink: RefCell<Option<Rc<RefCell<Vec<OscControlId>>>>>,
        pub(super) show_prev_next: Cell<bool>,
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
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (300, MAX_WIDE_WIDTH, -1, -1),
                gtk::Orientation::Vertical => {
                    let narrow = for_size > 0 && for_size < NARROW_BREAKPOINT;
                    let total = if narrow {
                        PAD_VERTICAL * 2
                            + NARROW_TIMELINE_HEIGHT
                            + NARROW_ROW_GAP
                            + NARROW_CONTROLS_HEIGHT
                    } else {
                        PAD_VERTICAL * 2 + WIDE_ROW1_HEIGHT + WIDE_ROW_GAP + WIDE_ROW2_HEIGHT
                    };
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
            let measured = measure_children(&children);
            let layout = plan_video_iii_layout(width, height, &measured, self.show_prev_next.get());

            if layout.narrow {
                self.obj().add_css_class("is-narrow");
            } else {
                self.obj().remove_css_class("is-narrow");
            }
            let compact_panels = width < 1040;
            if compact_panels {
                self.obj().add_css_class("is-compact-panels");
            } else {
                self.obj().remove_css_class("is-compact-panels");
            }
            for (child, kind) in children.iter() {
                if (*kind == VideoIIIKind::Core(OscControlId::Chapters)
                    || *kind == VideoIIIKind::UpNext)
                    && let Some(content) = child.first_child()
                    && let Some(label) = content.last_child()
                    && label.has_css_class("okp-osc-panel-button-label")
                    && label.is_visible() == compact_panels
                {
                    let label = label.clone();
                    let want = !compact_panels;
                    glib::idle_add_local_once(move || label.set_visible(want));
                }
                if *kind == VideoIIIKind::Core(OscControlId::Volume)
                    && let Some(capsule) = child.last_child()
                    && capsule.has_css_class("okp-volume-capsule")
                    && capsule.is_visible() == layout.narrow
                {
                    let capsule = capsule.clone();
                    let want = !layout.narrow;
                    glib::idle_add_local_once(move || capsule.set_visible(want));
                }
            }

            if let Some(sink) = self.collapsed_sink.borrow().as_ref()
                && *sink.borrow() != layout.collapsed
            {
                sink.replace(layout.collapsed.clone());
            }

            let log_layout = env::var_os("OKP_DEBUG_OSC_LAYOUT").is_some()
                && self.debug_last_size.replace(Some((width, height))) != Some((width, height));
            let rtl = self.obj().direction() == gtk::TextDirection::Rtl;

            for ((child, _), placement) in children.iter().zip(layout.placements.iter()) {
                if !placement.visible {
                    child.set_child_visible(false);
                    continue;
                }
                child.set_child_visible(true);
                let x = if rtl {
                    width - placement.rect.x - placement.rect.width
                } else {
                    placement.rect.x
                };
                let (child_h, y) = if placement.kind == VideoIIIKind::Core(OscControlId::Play)
                    || placement.kind == VideoIIIKind::Core(OscControlId::Timeline)
                    || placement.kind == VideoIIIKind::MediaInfo
                {
                    (placement.rect.height, placement.rect.y)
                } else {
                    let (_, nat_h, _, _) = child.measure(gtk::Orientation::Vertical, -1);
                    let h = nat_h.clamp(1, placement.rect.height);
                    (h, placement.rect.y + (placement.rect.height - h) / 2)
                };
                let transform =
                    gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32));
                child.allocate(placement.rect.width, child_h, -1, Some(transform));
                if log_layout {
                    eprintln!(
                        "osc-layout: kind={:?} narrow={} x={} y={} width={} height={} bar_width={width} bar_height={height}",
                        placement.kind,
                        layout.narrow,
                        x,
                        placement.rect.y,
                        placement.rect.width,
                        placement.rect.height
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

    pub(crate) fn push(&self, child: &impl IsA<gtk::Widget>, id: OscControlId) {
        let child = child.clone().upcast::<gtk::Widget>();
        child.add_css_class(osc_overflow::SLOT_CSS_CLASS);
        child.add_css_class(id.slot_css_class());
        child.set_parent(self);
        self.imp()
            .children
            .borrow_mut()
            .push((child, VideoIIIKind::Core(id)));
    }

    pub(crate) fn push_media_info(&self, child: &impl IsA<gtk::Widget>) {
        let child = child.clone().upcast::<gtk::Widget>();
        child.set_parent(self);
        self.imp()
            .children
            .borrow_mut()
            .push((child, VideoIIIKind::MediaInfo));
    }

    pub(crate) fn push_media_info_button(&self, child: &impl IsA<gtk::Widget>) {
        let child = child.clone().upcast::<gtk::Widget>();
        child.add_css_class(osc_overflow::SLOT_CSS_CLASS);
        child.add_css_class(MEDIA_INFO_SLOT_CSS_CLASS);
        child.set_parent(self);
        self.imp()
            .children
            .borrow_mut()
            .push((child, VideoIIIKind::MediaInfoButton));
    }

    pub(crate) fn push_panel_divider(&self, child: &impl IsA<gtk::Widget>) {
        let child = child.clone().upcast::<gtk::Widget>();
        child.set_parent(self);
        self.imp()
            .children
            .borrow_mut()
            .push((child, VideoIIIKind::PanelDivider));
    }

    pub(crate) fn push_up_next(&self, child: &impl IsA<gtk::Widget>) {
        let child = child.clone().upcast::<gtk::Widget>();
        child.set_parent(self);
        self.imp()
            .children
            .borrow_mut()
            .push((child, VideoIIIKind::UpNext));
    }

    pub(crate) fn set_show_prev_next(&self, show: bool) {
        if self.imp().show_prev_next.replace(show) != show {
            self.queue_allocate();
        }
    }

    pub(crate) fn set_collapsed_sink(&self, sink: Rc<RefCell<Vec<OscControlId>>>) {
        self.imp().collapsed_sink.replace(Some(sink));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_slots(media_info_w: i32, elapsed_w: i32) -> Vec<(VideoIIIKind, i32, i32)> {
        vec![
            (VideoIIIKind::MediaInfo, media_info_w, 32),
            (VideoIIIKind::Core(OscControlId::Play), 40, 40),
            (VideoIIIKind::Core(OscControlId::Previous), 32, 32),
            (VideoIIIKind::Core(OscControlId::Next), 32, 32),
            (VideoIIIKind::Core(OscControlId::Elapsed), elapsed_w, 20),
            (VideoIIIKind::Core(OscControlId::Timeline), 48, 20),
            (VideoIIIKind::Core(OscControlId::Duration), elapsed_w, 20),
            (VideoIIIKind::Core(OscControlId::Volume), 196, 34),
            (VideoIIIKind::Core(OscControlId::Speed), 48, 30),
            (VideoIIIKind::Core(OscControlId::Subtitles), 32, 30),
            (VideoIIIKind::Core(OscControlId::Audio), 32, 30),
            (VideoIIIKind::PanelDivider, 1, 20),
            (VideoIIIKind::Core(OscControlId::Chapters), 92, 30),
            (VideoIIIKind::UpNext, 86, 30),
            (VideoIIIKind::Core(OscControlId::Screenshot), 32, 30),
            (VideoIIIKind::MediaInfoButton, 32, 30),
            (VideoIIIKind::Core(OscControlId::Fullscreen), 32, 30),
            (VideoIIIKind::Core(OscControlId::Overflow), 32, 30),
        ]
    }

    fn placement(layout: &VideoIIILayout, kind: VideoIIIKind) -> &VideoIIIPlacement {
        layout
            .placements
            .iter()
            .find(|p| p.kind == kind)
            .expect("slot present")
    }

    #[test]
    fn wide_video_iii_keeps_play_strictly_centered_across_title_time_and_playlist_changes() {
        let width = 1248;
        let height = 86;
        let single_short = plan_video_iii_layout(width, height, &sample_slots(120, 48), false);
        let single_long = plan_video_iii_layout(width, height, &sample_slots(420, 64), false);
        let multi = plan_video_iii_layout(width, height, &sample_slots(420, 64), true);

        assert!(!single_short.narrow);
        let expected_play_x = (width - 40) / 2;
        assert_eq!(
            placement(&single_short, VideoIIIKind::Core(OscControlId::Play))
                .rect
                .x,
            expected_play_x
        );
        assert_eq!(
            placement(&single_long, VideoIIIKind::Core(OscControlId::Play))
                .rect
                .x,
            expected_play_x
        );
        assert_eq!(
            placement(&multi, VideoIIIKind::Core(OscControlId::Play))
                .rect
                .x,
            expected_play_x
        );

        // Single-item hides Previous/Next; multi-item shows both around Play.
        assert!(!placement(&single_short, VideoIIIKind::Core(OscControlId::Previous)).visible);
        assert!(!placement(&single_short, VideoIIIKind::Core(OscControlId::Next)).visible);
        assert!(placement(&multi, VideoIIIKind::Core(OscControlId::Previous)).visible);
        assert!(placement(&multi, VideoIIIKind::Core(OscControlId::Next)).visible);

        // Row 1 is Seek above Row 2 Play, Chapters, and Up Next.
        let seek = placement(&single_short, VideoIIIKind::Core(OscControlId::Timeline));
        let play = placement(&single_short, VideoIIIKind::Core(OscControlId::Play));
        let chapters = placement(&single_short, VideoIIIKind::Core(OscControlId::Chapters));
        let up_next = placement(&single_short, VideoIIIKind::UpNext);
        assert!(seek.visible && seek.rect.y < play.rect.y);
        assert!(chapters.visible && up_next.visible);
        assert!(chapters.rect.x + chapters.rect.width < up_next.rect.x);
    }

    #[test]
    fn narrow_video_iii_keeps_two_rows_with_centered_play() {
        let width = 440;
        let height = 88;
        let layout = plan_video_iii_layout(width, height, &sample_slots(200, 52), false);
        assert!(layout.narrow);

        let seek = placement(&layout, VideoIIIKind::Core(OscControlId::Timeline));
        let play = placement(&layout, VideoIIIKind::Core(OscControlId::Play));
        let chapters = placement(&layout, VideoIIIKind::Core(OscControlId::Chapters));
        let subtitles = placement(&layout, VideoIIIKind::Core(OscControlId::Subtitles));
        let up_next = placement(&layout, VideoIIIKind::UpNext);
        let more = placement(&layout, VideoIIIKind::Core(OscControlId::Overflow));
        let volume = placement(&layout, VideoIIIKind::Core(OscControlId::Volume));

        assert_eq!(seek.rect.y, PAD_VERTICAL);
        assert!(play.visible && play.rect.y > seek.rect.y);
        assert_eq!(play.rect.x, (width - 40) / 2);
        assert!(
            chapters.visible
                && subtitles.visible
                && up_next.visible
                && more.visible
                && volume.visible
        );
        assert_eq!(chapters.rect.y, play.rect.y);
        assert_eq!(up_next.rect.y, play.rect.y);
        assert!(chapters.rect.x + chapters.rect.width <= subtitles.rect.x);
        assert!(subtitles.rect.x + subtitles.rect.width < play.rect.x);
        assert!(play.rect.x + play.rect.width < volume.rect.x);
        assert!(volume.rect.x + volume.rect.width <= more.rect.x);
        assert!(more.rect.x + more.rect.width <= up_next.rect.x);
        // Required pillars (Play, Timeline, Volume, Overflow) survive down to the narrow floor.
        for narrow_w in [300, 349, 440, 519] {
            for show_prev_next in [false, true] {
                let narrow =
                    plan_video_iii_layout(narrow_w, height, &sample_slots(200, 52), show_prev_next);
                for required in [
                    OscControlId::Play,
                    OscControlId::Timeline,
                    OscControlId::Volume,
                    OscControlId::Overflow,
                ] {
                    let slot = placement(&narrow, VideoIIIKind::Core(required));
                    assert!(
                        slot.visible,
                        "{required:?} must stay visible at {narrow_w}px (prev_next={show_prev_next})"
                    );
                    assert!(
                        slot.rect.x >= 0 && slot.rect.x + slot.rect.width <= narrow_w,
                        "{required:?} clipped at {narrow_w}px: {:?}",
                        slot.rect
                    );
                }
            }
        }
        // Nothing reaches below the two rows.
        for slot in &layout.placements {
            assert!(
                !slot.visible || slot.rect.y + slot.rect.height <= height - PAD_VERTICAL,
                "{slot:?}"
            );
        }
    }

    #[test]
    fn the_transport_never_carries_the_title() {
        for width in [360, 440, 679, 680, 928, 1160, 1248] {
            let layout = plan_video_iii_layout(width, 88, &sample_slots(260, 48), true);
            assert!(
                !placement(&layout, VideoIIIKind::MediaInfo).visible,
                "title in the transport at {width}"
            );
        }
    }

    #[test]
    fn half_hd_tile_keeps_tracks_panels_and_volume_visible() {
        let width = 928;
        let height = 88;
        let layout = plan_video_iii_layout(width, height, &sample_slots(260, 48), false);
        assert!(!layout.narrow);
        let chapters = placement(&layout, VideoIIIKind::Core(OscControlId::Chapters));
        let up_next = placement(&layout, VideoIIIKind::UpNext);
        let vol = placement(&layout, VideoIIIKind::Core(OscControlId::Volume));
        assert!(chapters.visible, "Chapters toggle should fit at {width}px");
        assert!(up_next.visible, "Up Next toggle should fit at {width}px");
        assert!(vol.visible, "Volume should fit at {width}px");
        assert!(
            placement(&layout, VideoIIIKind::MediaInfoButton).visible,
            "MediaInfoButton should fit at {width}px"
        );
        for id in [
            OscControlId::Speed,
            OscControlId::Subtitles,
            OscControlId::Audio,
            OscControlId::Screenshot,
            OscControlId::Overflow,
        ] {
            assert!(
                placement(&layout, VideoIIIKind::Core(id)).visible,
                "{id:?} should fit at {width}px"
            );
        }
    }

    #[test]
    fn the_secondary_cluster_starts_at_the_left_edge_in_reading_order() {
        let width = MAX_WIDE_WIDTH;
        let height = 88;
        let layout = plan_video_iii_layout(width, height, &sample_slots(220, 48), false);
        assert!(!layout.narrow);
        let speed = placement(&layout, VideoIIIKind::Core(OscControlId::Speed));
        let subtitles = placement(&layout, VideoIIIKind::Core(OscControlId::Subtitles));
        let info = placement(&layout, VideoIIIKind::MediaInfoButton);
        let overflow = placement(&layout, VideoIIIKind::Core(OscControlId::Overflow));
        let play = placement(&layout, VideoIIIKind::Core(OscControlId::Play));
        assert_eq!(speed.rect.x, PAD_HORIZONTAL);
        assert_eq!(subtitles.rect.x, speed.rect.x + speed.rect.width + 6);
        assert!(info.visible);
        assert!(subtitles.rect.x < info.rect.x);
        assert!(info.rect.x < overflow.rect.x);
        assert!(overflow.rect.x + overflow.rect.width + 20 <= play.rect.x);
    }

    #[test]
    fn media_info_button_stays_visible_across_wide_and_standard_narrow_widths_without_overlap() {
        for width in [680, 928, MAX_WIDE_WIDTH, 1248] {
            for show_prev_next in [false, true] {
                let layout =
                    plan_video_iii_layout(width, 88, &sample_slots(220, 48), show_prev_next);
                let info = placement(&layout, VideoIIIKind::MediaInfoButton);
                assert!(
                    info.visible,
                    "MediaInfoButton must be visible at wide width {width} (prev_next={show_prev_next})"
                );
            }
        }
        let narrow_440 = plan_video_iii_layout(440, 88, &sample_slots(200, 52), false);
        assert!(placement(&narrow_440, VideoIIIKind::MediaInfoButton).visible);
        let narrow_300 = plan_video_iii_layout(300, 88, &sample_slots(200, 52), false);
        assert!(!placement(&narrow_300, VideoIIIKind::MediaInfoButton).visible);
        assert!(placement(&narrow_300, VideoIIIKind::Core(OscControlId::Overflow)).visible);
    }
}
