//! Adaptive Video III OSC control bar container (OK Player III, issue #1329).
//!
//! Wide windows (>= 680 px) use the two-row Video III transport layout:
//! - Row 1: Elapsed + full-width Seek slider + Duration.
//! - Row 2: Thumbnail + title and secondary actions (left), Play/Pause (plus
//!   Previous/Next only when > 1 item) strictly centered on the window axis,
//!   inline Mute + neutral Volume slider + editable 0-130% entry, vertical
//!   divider, and separated Chapters / Up Next panel buttons (right).
//!
//! Narrow windows (< 680 px) adapt to the compact three-row Video III layout:
//! - Row 1: Title (left) + Volume (right).
//! - Row 2: Elapsed + full-width Seek slider + Duration.
//! - Row 3: Chapters (left), centered Play/Pause, More + Up Next (right).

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
const NARROW_ROW1_HEIGHT: i32 = 34;
const NARROW_ROW2_HEIGHT: i32 = 24;
const NARROW_ROW3_HEIGHT: i32 = 44;
const NARROW_ROW_GAP: i32 = 6;
const MEDIA_INFO_MAX_WIDTH: i32 = 340;
const MEDIA_INFO_MIN_WIDTH: i32 = 96;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VideoIIIKind {
    Core(OscControlId),
    MediaInfo,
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
        let row2_y = row1_y + NARROW_ROW1_HEIGHT + NARROW_ROW_GAP;
        let row3_y = row2_y + NARROW_ROW2_HEIGHT + NARROW_ROW_GAP;
        let content_right = (width - pad_h).max(pad_h);

        // Row 1: Title (left) + Volume (right)
        let vol_w = nat_w(VideoIIIKind::Core(OscControlId::Volume))
            .min((width - pad_h * 2) / 2)
            .max(0);
        let vol_x = (content_right - vol_w).max(pad_h);
        if vol_w > 0 {
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Volume),
                VideoIIIRect {
                    x: vol_x,
                    y: row1_y,
                    width: vol_w,
                    height: NARROW_ROW1_HEIGHT,
                },
            );
        }
        let info_w = (vol_x - SPACING - pad_h).max(0);
        if info_w >= 48 {
            set_rect(
                &mut placements,
                VideoIIIKind::MediaInfo,
                VideoIIIRect {
                    x: pad_h,
                    y: row1_y,
                    width: info_w,
                    height: NARROW_ROW1_HEIGHT,
                },
            );
        }

        // Row 2: Elapsed + Seek + Duration
        let seek_left = pad_h + elapsed_w + SPACING;
        let seek_right = content_right - duration_w - SPACING;
        if seek_right - seek_left >= 40 {
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Elapsed),
                VideoIIIRect {
                    x: pad_h,
                    y: row2_y,
                    width: elapsed_w,
                    height: NARROW_ROW2_HEIGHT,
                },
            );
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Timeline),
                VideoIIIRect {
                    x: seek_left,
                    y: row2_y,
                    width: seek_right - seek_left,
                    height: NARROW_ROW2_HEIGHT,
                },
            );
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Duration),
                VideoIIIRect {
                    x: content_right - duration_w,
                    y: row2_y,
                    width: duration_w,
                    height: NARROW_ROW2_HEIGHT,
                },
            );
        } else {
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Timeline),
                VideoIIIRect {
                    x: pad_h,
                    y: row2_y,
                    width: (content_right - pad_h).max(1),
                    height: NARROW_ROW2_HEIGHT,
                },
            );
        }

        // Row 3: Chapters (left), Play/Pause strictly centered, More + Up Next (right)
        let play_x = (width - play_w) / 2;
        set_rect(
            &mut placements,
            VideoIIIKind::Core(OscControlId::Play),
            VideoIIIRect {
                x: play_x,
                y: row3_y,
                width: play_w,
                height: NARROW_ROW3_HEIGHT,
            },
        );
        let mut center_left = play_x;
        let mut center_right = play_x + play_w;

        let chap_w = nat_w(VideoIIIKind::Core(OscControlId::Chapters)).min(110);
        let up_next_w = nat_w(VideoIIIKind::UpNext).min(110);
        let more_w = nat_w(VideoIIIKind::Core(OscControlId::Overflow)).max(32);

        if show_prev_next
            && play_x - prev_w - SPACING >= pad_h + chap_w + SPACING
            && play_x + play_w + SPACING + next_w
                <= content_right - up_next_w - more_w - SPACING * 2
        {
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Previous),
                VideoIIIRect {
                    x: play_x - SPACING - prev_w,
                    y: row3_y,
                    width: prev_w,
                    height: NARROW_ROW3_HEIGHT,
                },
            );
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Next),
                VideoIIIRect {
                    x: play_x + play_w + SPACING,
                    y: row3_y,
                    width: next_w,
                    height: NARROW_ROW3_HEIGHT,
                },
            );
            center_left = play_x - SPACING - prev_w;
            center_right = play_x + play_w + SPACING + next_w;
        }

        if chap_w > 0 && pad_h + chap_w + SPACING <= center_left {
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Chapters),
                VideoIIIRect {
                    x: pad_h,
                    y: row3_y,
                    width: chap_w,
                    height: NARROW_ROW3_HEIGHT,
                },
            );
        }

        let mut right_cursor = content_right;
        if up_next_w > 0 && right_cursor - up_next_w >= center_right + SPACING {
            right_cursor -= up_next_w;
            set_rect(
                &mut placements,
                VideoIIIKind::UpNext,
                VideoIIIRect {
                    x: right_cursor,
                    y: row3_y,
                    width: up_next_w,
                    height: NARROW_ROW3_HEIGHT,
                },
            );
            right_cursor -= SPACING;
        }
        if more_w > 0 && right_cursor - more_w >= center_right + SPACING {
            right_cursor -= more_w;
            set_rect(
                &mut placements,
                VideoIIIKind::Core(OscControlId::Overflow),
                VideoIIIRect {
                    x: right_cursor,
                    y: row3_y,
                    width: more_w,
                    height: NARROW_ROW3_HEIGHT,
                },
            );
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

        // Row 2 Right (right-to-left): Up Next, Chapters, Divider, Volume
        let mut right_cursor = content_right;
        let right_min = center_right + 8;
        let vol_w = nat_w(VideoIIIKind::Core(OscControlId::Volume));
        let vol_reserve = if vol_w > 0 { vol_w + 6 } else { 0 };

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
            right_cursor -= 1;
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

        let div_w = nat_w(VideoIIIKind::PanelDivider).max(1);
        if right_cursor < content_right && right_cursor - div_w >= right_min + vol_reserve {
            right_cursor -= 4;
            right_cursor -= div_w;
            set_rect(
                &mut placements,
                VideoIIIKind::PanelDivider,
                VideoIIIRect {
                    x: right_cursor,
                    y: row2_y + 10,
                    width: div_w,
                    height: (row2_h - 20).max(16),
                },
            );
            right_cursor -= 10;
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

        // Row 2 Left: MediaInfo flush-left, secondary controls right-aligned toward Play
        // so there is never an awkward empty canyon left of the center transport.
        let center_gap = if width >= 1060 { 20 } else { 14 };
        let left_limit = (center_left - center_gap).max(pad_h);
        let left_avail = (left_limit - pad_h).max(0);

        // Keep More (`...`) always available when space allows, and fit secondary controls in priority order.
        let secondary_priority = [
            OscControlId::Overflow,
            OscControlId::Subtitles,
            OscControlId::Audio,
            OscControlId::Fullscreen,
            OscControlId::Speed,
            OscControlId::Screenshot,
        ];
        // Display order (left-to-right toward Play) matches macOS 1392.24:
        // Speed, Subtitles, Audio, Screenshot, Fullscreen, More
        let secondary_order = [
            OscControlId::Speed,
            OscControlId::Subtitles,
            OscControlId::Audio,
            OscControlId::Screenshot,
            OscControlId::Fullscreen,
            OscControlId::Overflow,
        ];

        let mut chosen_secondary: Vec<OscControlId> = Vec::new();
        let mut secondary_total = 0;
        let reserved_for_info = if left_avail >= 240 {
            160
        } else if left_avail >= MEDIA_INFO_MIN_WIDTH + 48 {
            MEDIA_INFO_MIN_WIDTH
        } else {
            0
        };
        let budget_for_secondary = (left_avail - reserved_for_info).max(0);
        for id in secondary_priority {
            let w = nat_w(VideoIIIKind::Core(id));
            if w == 0 {
                continue;
            }
            let gap = if chosen_secondary.is_empty() { 0 } else { 6 };
            if secondary_total + gap + w <= budget_for_secondary {
                secondary_total += gap + w;
                chosen_secondary.push(id);
            }
        }

        let secondary_start = (left_limit - secondary_total).max(pad_h);
        let info_budget =
            (secondary_start - pad_h - if chosen_secondary.is_empty() { 0 } else { 16 })
                .clamp(0, MEDIA_INFO_MAX_WIDTH);
        if info_budget >= 64 {
            set_rect(
                &mut placements,
                VideoIIIKind::MediaInfo,
                VideoIIIRect {
                    x: pad_h,
                    y: row2_y,
                    width: info_budget,
                    height: row2_h,
                },
            );
        }
        let mut sec_cursor = secondary_start;
        for id in secondary_order {
            if !chosen_secondary.contains(&id) {
                continue;
            }
            let w = nat_w(VideoIIIKind::Core(id));
            if sec_cursor + w <= left_limit {
                set_rect(
                    &mut placements,
                    VideoIIIKind::Core(id),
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
                            + NARROW_ROW1_HEIGHT
                            + NARROW_ROW_GAP
                            + NARROW_ROW2_HEIGHT
                            + NARROW_ROW_GAP
                            + NARROW_ROW3_HEIGHT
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
            let compact_panels = !layout.narrow && width < 1040;
            if compact_panels {
                self.obj().add_css_class("is-compact-panels");
            } else {
                self.obj().remove_css_class("is-compact-panels");
            }
            for (child, kind) in children.iter() {
                if *kind == VideoIIIKind::MediaInfo
                    && let Some(first) = child.first_child()
                {
                    let has_poster = first.last_child().is_some_and(|pic| pic.is_visible());
                    let want_visible = !layout.narrow && has_poster;
                    first.set_child_visible(want_visible);
                    if first.is_visible() != want_visible {
                        let thumb = first.clone();
                        glib::idle_add_local_once(move || thumb.set_visible(want_visible));
                    }
                }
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
    fn narrow_video_iii_adapts_into_three_rows_with_centered_play() {
        let width = 440;
        let height = 124;
        let layout = plan_video_iii_layout(width, height, &sample_slots(200, 52), false);
        assert!(layout.narrow);

        let info = placement(&layout, VideoIIIKind::MediaInfo);
        let vol = placement(&layout, VideoIIIKind::Core(OscControlId::Volume));
        let seek = placement(&layout, VideoIIIKind::Core(OscControlId::Timeline));
        let play = placement(&layout, VideoIIIKind::Core(OscControlId::Play));
        let chapters = placement(&layout, VideoIIIKind::Core(OscControlId::Chapters));
        let up_next = placement(&layout, VideoIIIKind::UpNext);

        assert!(info.visible && vol.visible);
        assert_eq!(info.rect.y, vol.rect.y);
        assert!(seek.visible && seek.rect.y > info.rect.y);
        assert!(play.visible && play.rect.y > seek.rect.y);
        assert_eq!(play.rect.x, (width - 40) / 2);
        assert!(chapters.visible && up_next.visible);
        assert_eq!(chapters.rect.y, play.rect.y);
        assert_eq!(up_next.rect.y, play.rect.y);
    }

    #[test]
    fn half_hd_tile_keeps_chapters_up_next_volume_and_readable_title_visible() {
        let width = 928;
        let height = 86;
        let layout = plan_video_iii_layout(width, height, &sample_slots(260, 48), false);
        assert!(!layout.narrow);
        let info = placement(&layout, VideoIIIKind::MediaInfo);
        let chapters = placement(&layout, VideoIIIKind::Core(OscControlId::Chapters));
        let up_next = placement(&layout, VideoIIIKind::UpNext);
        let vol = placement(&layout, VideoIIIKind::Core(OscControlId::Volume));
        assert!(info.visible && info.rect.width >= 150, "{info:?}");
        assert!(chapters.visible, "Chapters toggle should fit at {width}px");
        assert!(up_next.visible, "Up Next toggle should fit at {width}px");
        assert!(vol.visible, "Volume should fit at {width}px");
    }

    #[test]
    fn max_wide_pill_right_aligns_secondary_cluster_toward_play_without_canyon() {
        let width = MAX_WIDE_WIDTH;
        let height = 86;
        let layout = plan_video_iii_layout(width, height, &sample_slots(220, 48), false);
        assert!(!layout.narrow);
        let info = placement(&layout, VideoIIIKind::MediaInfo);
        let speed = placement(&layout, VideoIIIKind::Core(OscControlId::Speed));
        let overflow = placement(&layout, VideoIIIKind::Core(OscControlId::Overflow));
        let play = placement(&layout, VideoIIIKind::Core(OscControlId::Play));
        assert_eq!(info.rect.x, PAD_HORIZONTAL);
        assert!(info.rect.x + info.rect.width + 16 <= speed.rect.x);
        assert_eq!(overflow.rect.x + overflow.rect.width, play.rect.x - 20);
    }
}
