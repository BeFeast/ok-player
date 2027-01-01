use super::*;
use crate::osc_bar::OscBar;
use okp_core::osc_overflow::OscControlId;

pub(crate) const VOLUME_RESTING_SIZE: i32 = 34;
pub(crate) const VOLUME_WICK_WIDTH: i32 = 18;
pub(crate) const VOLUME_WICK_HEIGHT: i32 = 3;
pub(crate) const VOLUME_TRACK_WIDTH: i32 = 122;
pub(crate) const VOLUME_TRACK_HEIGHT: i32 = 6;
pub(crate) const VOLUME_THUMB_SIZE: i32 = 14;
#[cfg(test)]
pub(crate) const VOLUME_CAPSULE_OFFSET: i32 = 10;
#[cfg(test)]
pub(crate) const VOLUME_COLLAPSE_MS: u64 = 120;
pub(crate) const VOLUME_HOVER_GRACE_MS: u64 = 420;
pub(crate) const AUDIO_TRACK_ICON_SIZE: i32 = 19;
pub(crate) const TIMELINE_HEIGHT: i32 = 20;
/// Narrowest the seek bar is ever asked to be. It is the only control that
/// absorbs the bar's slack, so its own floor is also the bar's: a 120px floor
/// here put the whole pill above the width a portrait clip fits the window to,
/// and the tail of the row was clipped instead of reflowed (#729). At any
/// ordinary width the timeline is far wider than this; the floor only binds at
/// the extreme, where a short scrubber still beats an unreachable one.
pub(crate) const TIMELINE_MIN_WIDTH: i32 = 48;
pub(crate) const TIMELINE_RAIL_HEIGHT: f64 = 4.0;
pub(crate) const TIMELINE_THUMB_DIAMETER: f64 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TimelineLayerGeometry {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

impl TimelineLayerGeometry {
    pub(crate) fn center_y(self) -> f64 {
        self.y + self.height / 2.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TimelineGeometry {
    pub(crate) trough: TimelineLayerGeometry,
    pub(crate) buffered: TimelineLayerGeometry,
    pub(crate) played: TimelineLayerGeometry,
    pub(crate) thumb_center_x: f64,
    pub(crate) thumb_center_y: f64,
}

pub(crate) fn timeline_geometry(
    width: i32,
    height: i32,
    played_fraction: f64,
    buffered_fraction: f64,
) -> TimelineGeometry {
    let inset = TIMELINE_THUMB_DIAMETER / 2.0;
    let rail_width = (f64::from(width) - TIMELINE_THUMB_DIAMETER).max(0.0);
    let center_y = f64::from(height) / 2.0;
    let rail_y = center_y - TIMELINE_RAIL_HEIGHT / 2.0;
    let played_fraction = played_fraction.clamp(0.0, 1.0);
    let buffered_fraction = buffered_fraction.clamp(played_fraction, 1.0);
    let layer = |fraction: f64| TimelineLayerGeometry {
        x: inset,
        y: rail_y,
        width: rail_width * fraction,
        height: TIMELINE_RAIL_HEIGHT,
    };

    TimelineGeometry {
        trough: layer(1.0),
        buffered: layer(buffered_fraction),
        played: layer(played_fraction),
        thumb_center_x: inset + rail_width * played_fraction,
        thumb_center_y: center_y,
    }
}

#[derive(Clone)]
pub(crate) struct TimelineRail {
    area: gtk::DrawingArea,
    buffered_fraction: Rc<Cell<f64>>,
    loading: Rc<Cell<bool>>,
    loading_phase: Rc<Cell<f64>>,
    hovered: Rc<Cell<bool>>,
    marks: Rc<RefCell<Vec<TimelineMark>>>,
    /// Where YouTube's "Jump ahead" dot stands, in seconds.
    jump_dot: Rc<Cell<Option<f64>>>,
    pointer_x: Rc<Cell<Option<f64>>>,
}

impl TimelineRail {
    fn new(adjustment: &gtk::Adjustment) -> Self {
        let area = gtk::DrawingArea::new();
        area.add_css_class("okp-timeline-rail");
        area.set_content_width(TIMELINE_MIN_WIDTH);
        area.set_content_height(TIMELINE_HEIGHT);
        area.set_hexpand(true);
        area.set_can_target(false);

        let buffered_fraction = Rc::new(Cell::new(0.0));
        let loading = Rc::new(Cell::new(false));
        let loading_phase = Rc::new(Cell::new(0.0));
        let hovered = Rc::new(Cell::new(false));
        let marks = Rc::new(RefCell::new(Vec::new()));
        let jump_dot = Rc::new(Cell::new(None));
        let pointer_x = Rc::new(Cell::new(None));
        let draw_adjustment = adjustment.clone();
        let draw_buffered_fraction = Rc::clone(&buffered_fraction);
        let draw_loading = Rc::clone(&loading);
        let draw_loading_phase = Rc::clone(&loading_phase);
        let draw_hovered = Rc::clone(&hovered);
        let draw_marks = Rc::clone(&marks);
        let draw_jump_dot = Rc::clone(&jump_dot);
        let draw_pointer_x = Rc::clone(&pointer_x);
        area.set_draw_func(move |area, cr, width, height| {
            let marks = draw_marks.borrow();
            let snapshot = TimelineDrawSnapshot {
                adjustment: &draw_adjustment,
                buffered_fraction: draw_buffered_fraction.get(),
                loading: draw_loading.get(),
                loading_phase: draw_loading_phase.get(),
                hovered: draw_hovered.get(),
                on_dark: on_dark_chrome(area),
                marks: &marks,
                jump_dot: draw_jump_dot.get(),
                pointer_x: draw_pointer_x.get(),
            };
            draw_timeline_rail(cr, width, height, snapshot);
        });

        let redraw = area.clone();
        adjustment.connect_value_changed(move |_| redraw.queue_draw());
        let redraw = area.clone();
        adjustment.connect_changed(move |_| redraw.queue_draw());

        Self {
            area,
            buffered_fraction,
            loading,
            loading_phase,
            hovered,
            marks,
            jump_dot,
            pointer_x,
        }
    }

    fn set_hovered(&self, hovered: bool) {
        if self.hovered.replace(hovered) != hovered {
            self.area.queue_draw();
        }
    }

    fn widget(&self) -> &gtk::DrawingArea {
        &self.area
    }

    pub(crate) fn queue_draw(&self) {
        self.area.queue_draw();
    }

    pub(crate) fn set_buffered_fraction(&self, fraction: f64) {
        self.buffered_fraction.set(fraction.clamp(0.0, 1.0));
        self.area.queue_draw();
    }

    pub(crate) fn set_loading(&self, loading: bool) {
        if self.loading.replace(loading) != loading {
            self.area.queue_draw();
        }
    }

    pub(crate) fn pulse(&self) {
        self.loading_phase
            .set((self.loading_phase.get() + 0.08).rem_euclid(1.0));
        self.area.queue_draw();
    }

    pub(crate) fn set_marks(&self, marks: Vec<TimelineMark>) {
        if *self.marks.borrow() == marks {
            return;
        }
        self.marks.replace(marks);
        self.area.queue_draw();
    }

    pub(crate) fn set_jump_dot(&self, time: Option<f64>) {
        if self.jump_dot.replace(time) != time {
            self.area.queue_draw();
        }
    }

    fn set_pointer_x(&self, x: Option<f64>) {
        if self.pointer_x.replace(x) != x && self.jump_dot.get().is_some() {
            self.area.queue_draw();
        }
    }
}

struct TimelineDrawSnapshot<'a> {
    adjustment: &'a gtk::Adjustment,
    buffered_fraction: f64,
    loading: bool,
    loading_phase: f64,
    hovered: bool,
    /// The rail sits on the dark stage glass (a video is showing, or a dark palette).
    on_dark: bool,
    marks: &'a [TimelineMark],
    jump_dot: Option<f64>,
    pointer_x: Option<f64>,
}

/// Whether a widget is drawn on dark chrome: the nearest themed ancestor says so. Over a
/// video the root is dark in every palette, so the rail's ink is the stage's and not the
/// light palette's navy, which would vanish on the glass.
pub(crate) fn on_dark_chrome(widget: &impl IsA<gtk::Widget>) -> bool {
    let mut current = Some(widget.as_ref().clone());
    while let Some(node) = current {
        if node.has_css_class("is-dark") {
            return true;
        }
        if node.has_css_class("is-light") {
            return false;
        }
        current = node.parent();
    }
    palette::active_palette().is_dark()
}

/// Ink for a hand-drawn control: the stage's on dark chrome, the palette's text on light.
fn chrome_ink(on_dark: bool) -> palette::Rgb {
    if on_dark {
        palette::active_stage_color("text")
    } else {
        palette::active_surface_color("text")
    }
}

fn draw_timeline_rail(
    cr: &cairo::Context,
    width: i32,
    height: i32,
    snapshot: TimelineDrawSnapshot<'_>,
) {
    let lower = snapshot.adjustment.lower();
    let upper = snapshot.adjustment.upper();
    let range = upper - lower;
    let played_fraction = if range.is_finite() && range > 0.0 {
        ((snapshot.adjustment.value() - lower) / range).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let geometry = timeline_geometry(width, height, played_fraction, snapshot.buffered_fraction);
    let rail_height = if snapshot.hovered {
        5.5
    } else {
        TIMELINE_RAIL_HEIGHT
    };
    let thumb_diameter = if snapshot.hovered { 13.0 } else { 12.0 };
    let rail_center_y = geometry.trough.center_y();
    let rail_y = rail_center_y - rail_height / 2.0;
    let trough = TimelineLayerGeometry {
        y: rail_y,
        height: rail_height,
        ..geometry.trough
    };
    let buffered = TimelineLayerGeometry {
        y: rail_y,
        height: rail_height,
        ..geometry.buffered
    };
    let played = TimelineLayerGeometry {
        y: rail_y,
        height: rail_height,
        ..geometry.played
    };

    let is_dark = snapshot.on_dark;
    let (trough_r, trough_g, trough_b) = chrome_ink(is_dark).unit();
    fill_timeline_layer(
        cr,
        trough,
        (
            trough_r,
            trough_g,
            trough_b,
            if is_dark { 0.22 } else { 0.14 },
        ),
    );
    if snapshot.loading {
        let segment_fraction = 0.22;
        let travel = trough.width * (1.0 + segment_fraction);
        let segment_x =
            trough.x - trough.width * segment_fraction + travel * snapshot.loading_phase;
        let segment = TimelineLayerGeometry {
            x: segment_x.max(trough.x),
            y: trough.y,
            width: (trough.width * segment_fraction)
                .min(trough.x + trough.width - segment_x)
                .max(0.0),
            height: trough.height,
        };
        fill_timeline_layer(
            cr,
            segment,
            (
                trough_r,
                trough_g,
                trough_b,
                if is_dark { 0.62 } else { 0.46 },
            ),
        );
    } else {
        fill_timeline_layer(
            cr,
            buffered,
            (
                trough_r,
                trough_g,
                trough_b,
                if is_dark { 0.42 } else { 0.26 },
            ),
        );
    }
    let accent = palette::active_stage_color("accent");
    let (red, green, blue) = accent.unit();
    fill_timeline_layer(cr, played, (red, green, blue, 1.0));

    let (mark_red, mark_green, mark_blue) = palette::active_surface_color("warning").unit();
    // Draw a subtle translucent span bar between A and B loop markers when both exist.
    if range.is_finite() && range > 0.0 {
        let ab_start = snapshot
            .marks
            .iter()
            .find(|m| matches!(m.kind, TimelineMarkKind::AbStart))
            .map(|m| ((m.time - lower) / range).clamp(0.0, 1.0));
        let ab_end = snapshot
            .marks
            .iter()
            .find(|m| matches!(m.kind, TimelineMarkKind::AbEnd))
            .map(|m| ((m.time - lower) / range).clamp(0.0, 1.0));
        if let (Some(start_f), Some(end_f)) = (ab_start, ab_end) {
            let (lo, hi) = if start_f <= end_f {
                (start_f, end_f)
            } else {
                (end_f, start_f)
            };
            let span = TimelineLayerGeometry {
                x: trough.x + trough.width * lo,
                y: rail_y,
                width: (trough.width * (hi - lo)).max(0.0),
                height: rail_height,
            };
            fill_timeline_layer(cr, span, (mark_red, mark_green, mark_blue, 0.36));
        }
    }

    for mark in snapshot.marks {
        if !range.is_finite() || range <= 0.0 {
            continue;
        }
        let fraction = ((mark.time - lower) / range).clamp(0.0, 1.0);
        let x = trough.x + trough.width * fraction;
        let mark_amber = (mark_red, mark_green, mark_blue, 0.96);
        let notch_color = if is_dark {
            (15.0 / 255.0, 16.0 / 255.0, 22.0 / 255.0, 0.96)
        } else {
            (244.0 / 255.0, 248.0 / 255.0, 253.0 / 255.0, 0.98)
        };
        let (mark_width, mark_height, color, label) = match mark.kind {
            TimelineMarkKind::Chapter => (2.0, rail_height, notch_color, None),
            TimelineMarkKind::Interval => (1.5, rail_height, notch_color, None),
            TimelineMarkKind::Bookmark => (3.0, 9.0, mark_amber, None),
            TimelineMarkKind::AbStart => (3.0, 9.0, mark_amber, Some("A")),
            TimelineMarkKind::AbEnd => (3.0, 9.0, mark_amber, Some("B")),
            TimelineMarkKind::AbLoop => (3.0, 9.0, mark_amber, Some("A-B")),
        };
        let marker = TimelineLayerGeometry {
            x: x - mark_width / 2.0,
            y: rail_center_y - mark_height / 2.0,
            width: mark_width,
            height: mark_height,
        };
        fill_timeline_layer(cr, marker, color);
        if let Some(label) = label {
            let label_width = if label.len() > 1 { 18.0 } else { 9.0 };
            let label_x = (x + 3.0).clamp(
                trough.x,
                (trough.x + trough.width - label_width).max(trough.x),
            );
            cr.set_source_rgba(mark_red, mark_green, mark_blue, 0.98);
            cr.select_font_face("sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
            cr.set_font_size(8.0);
            cr.move_to(label_x, f64::from(height) - 1.0);
            let _ = cr.show_text(label);
        }
    }

    // YouTube's dot: white, on the rail, larger under the pointer.
    if let Some(time) = snapshot.jump_dot
        && range.is_finite()
        && range > 0.0
        && time > lower
        && time < upper
    {
        let x = trough.x + trough.width * ((time - lower) / range);
        let pointed = snapshot.pointer_x.is_some_and(|at| (at - x).abs() <= 6.0);
        let radius = if pointed { 4.5 } else { 3.0 };
        for (radius, color) in [
            (radius + 1.0, (0.0, 0.0, 0.0, 0.55)),
            (radius, (1.0, 1.0, 1.0, 1.0)),
        ] {
            cr.set_source_rgba(color.0, color.1, color.2, color.3);
            cr.arc(x, rail_center_y, radius, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        }
    }

    let radius = thumb_diameter / 2.0;
    cr.set_source_rgba(0.0, 0.0, 0.0, if is_dark { 0.42 } else { 0.22 });
    cr.arc(
        geometry.thumb_center_x,
        rail_center_y + 1.0,
        radius + 0.5,
        0.0,
        std::f64::consts::TAU,
    );
    let _ = cr.fill();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.98);
    cr.arc(
        geometry.thumb_center_x,
        rail_center_y,
        radius,
        0.0,
        std::f64::consts::TAU,
    );
    let _ = cr.fill();
    if !is_dark {
        cr.set_source_rgba(trough_r, trough_g, trough_b, 0.24);
        cr.set_line_width(1.0);
        cr.arc(
            geometry.thumb_center_x,
            rail_center_y,
            radius,
            0.0,
            std::f64::consts::TAU,
        );
        let _ = cr.stroke();
    }
}

fn fill_timeline_layer(
    cr: &cairo::Context,
    layer: TimelineLayerGeometry,
    color: (f64, f64, f64, f64),
) {
    if layer.width <= 0.0 || layer.height <= 0.0 {
        return;
    }
    timeline_rounded_rect(
        cr,
        layer.x,
        layer.y,
        layer.width,
        layer.height,
        layer.height / 2.0,
    );
    cr.set_source_rgba(color.0, color.1, color.2, color.3);
    let _ = cr.fill();
}

fn timeline_rounded_rect(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    radius: f64,
) {
    let radius = radius.min(width / 2.0).min(height / 2.0).max(0.0);
    let right = x + width;
    let bottom = y + height;
    cr.new_sub_path();
    cr.arc(
        right - radius,
        y + radius,
        radius,
        -std::f64::consts::FRAC_PI_2,
        0.0,
    );
    cr.arc(
        right - radius,
        bottom - radius,
        radius,
        0.0,
        std::f64::consts::FRAC_PI_2,
    );
    cr.arc(
        x + radius,
        bottom - radius,
        radius,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(
        x + radius,
        y + radius,
        radius,
        std::f64::consts::PI,
        std::f64::consts::PI * 1.5,
    );
    cr.close_path();
}

pub(crate) fn floating_volume_readout_rect(
    host_w: i32,
    host_h: i32,
    track_center_x: f64,
    bar_top_y: f64,
    pill_w: i32,
    pill_h: i32,
) -> (i32, i32) {
    let pill_w = pill_w.max(46);
    let pill_h = pill_h.max(24);
    let x = (track_center_x.round() as i32 - pill_w / 2).clamp(8, (host_w - pill_w - 8).max(8));
    let y = (bar_top_y.round() as i32 - pill_h - 8).clamp(4, (host_h - pill_h - 4).max(4));
    (x, y)
}

#[derive(Clone)]
pub(crate) struct VolumeControl {
    root: gtk::Box,
    button: gtk::Button,
    icon: gtk::Image,
    wick: gtk::DrawingArea,
    scale: gtk::Scale,
    track: gtk::DrawingArea,
    track_stack: gtk::Overlay,
    readout: gtk::Button,
    readout_input: gtk::Entry,
    readout_pill: gtk::Box,
    readout_host: Rc<RefCell<Option<gtk::Overlay>>>,
    #[allow(clippy::type_complexity)]
    readout_rect: Rc<Cell<Option<(i32, i32, i32, i32)>>>,
    readout_tick_active: Rc<Cell<bool>>,
    capsule: gtk::Box,
    model: Rc<Cell<volume::VolumeState>>,
    state: Rc<RefCell<PlayerState>>,
    updating: Rc<Cell<bool>>,
    close_source: Rc<RefCell<Option<glib::SourceId>>>,
    preview_override: Rc<Cell<bool>>,
    hovered: Rc<Cell<bool>>,
    pill_hovered: Rc<Cell<bool>>,
    exact_input_active: Rc<Cell<bool>>,
    exact_input_focused: Rc<Cell<bool>>,
    pointer_drag: Rc<Cell<bool>>,
}

impl VolumeControl {
    pub(crate) fn new(state: Rc<RefCell<PlayerState>>, updating: Rc<Cell<bool>>) -> Self {
        let initial_level = state.borrow().settings.volume();
        state.borrow_mut().volume_state.set_level(initial_level);
        let model = Rc::new(Cell::new(volume::VolumeState::new(initial_level)));

        let icon = gtk::Image::from_icon_name("okp-audio-volume-high-symbolic");
        icon.add_css_class("okp-volume-icon");

        let wick = gtk::DrawingArea::new();
        wick.add_css_class("okp-volume-wick");
        wick.set_content_width(VOLUME_WICK_WIDTH);
        wick.set_content_height(VOLUME_WICK_HEIGHT);
        wick.set_can_target(false);
        wick.set_visible(false);
        let wick_model = Rc::clone(&model);
        wick.set_draw_func(move |area, cr, width, height| {
            draw_volume_wick(cr, width, height, wick_model.get(), on_dark_chrome(area));
        });

        let resting = gtk::Box::new(gtk::Orientation::Vertical, 0);
        resting.set_halign(gtk::Align::Center);
        resting.set_valign(gtk::Align::Center);
        resting.append(&icon);
        resting.append(&wick);

        let button = gtk::Button::builder().focus_on_click(false).build();
        button.add_css_class("okp-volume-button");
        button.set_has_frame(false);
        button.set_size_request(VOLUME_RESTING_SIZE, VOLUME_RESTING_SIZE);
        button.set_tooltip_text(Some("Mute (M) · Ctrl-click: 100%"));
        button.set_child(Some(&resting));

        let root = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        root.add_css_class("okp-volume-control");
        root.add_css_class("okp-volume-inline");
        root.set_halign(gtk::Align::Center);
        root.set_valign(gtk::Align::Center);
        root.append(&button);

        let track = gtk::DrawingArea::new();
        track.add_css_class("okp-volume-track");
        track.set_content_width(VOLUME_TRACK_WIDTH);
        track.set_content_height(VOLUME_THUMB_SIZE);
        track.set_can_target(false);
        let track_model = Rc::clone(&model);
        track.set_draw_func(move |area, cr, width, height| {
            draw_volume_track(cr, width, height, track_model.get(), on_dark_chrome(area));
        });

        let scale = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            volume::MIN_VOLUME,
            volume::MAX_VOLUME,
            1.0,
        );
        scale.add_css_class("okp-volume-slider");
        scale.set_draw_value(false);
        scale.set_increments(1.0, 10.0);
        scale.set_round_digits(0);
        scale.set_size_request(VOLUME_TRACK_WIDTH, VOLUME_THUMB_SIZE);
        scale.set_value(initial_level);

        let track_stack = gtk::Overlay::new();
        track_stack.add_css_class("okp-volume-track-stack");
        track_stack.set_valign(gtk::Align::Center);
        track_stack.set_child(Some(&track));
        track_stack.add_overlay(&scale);
        track_stack.set_measure_overlay(&scale, true);

        let readout = gtk::Button::builder()
            .label("100%")
            .focus_on_click(true)
            .build();
        readout.add_css_class("okp-volume-readout");
        readout.set_has_frame(false);
        readout.set_tooltip_text(Some("Enter an exact volume (0–130%)"));

        let readout_input = gtk::Entry::new();
        readout_input.add_css_class("okp-volume-readout-input");
        readout_input.set_width_chars(5);
        readout_input.set_max_width_chars(6);
        readout_input.set_visible(false);
        readout_input.set_focusable(true);
        readout_input.set_input_purpose(gtk::InputPurpose::Number);

        let readout_stack = gtk::Overlay::new();
        readout_stack.add_css_class("okp-volume-readout-stack");
        readout_stack.set_valign(gtk::Align::Center);
        readout_stack.set_child(Some(&readout));
        readout_stack.add_overlay(&readout_input);
        readout_stack.set_measure_overlay(&readout_input, true);

        let animations_enabled =
            gtk::Settings::default().is_none_or(|settings| settings.is_gtk_enable_animations());

        // Floating readout pill sits in the bottom chrome overlay directly above the volume
        // slider so revealing `%` never changes VolumeControl's width or jumps controls at 960px.
        let readout_pill = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        readout_pill.add_css_class("okp-volume-readout-pill");
        readout_pill.set_halign(gtk::Align::Start);
        readout_pill.set_valign(gtk::Align::End);
        readout_pill.set_visible(false);
        readout_pill.append(&readout_stack);

        let capsule = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        capsule.add_css_class("okp-volume-capsule");
        capsule.add_css_class("is-inline");
        capsule.set_valign(gtk::Align::Center);
        capsule.append(&track_stack);
        root.append(&capsule);

        if !animations_enabled {
            capsule.add_css_class("reduce-motion");
        }

        let control = Self {
            root,
            button,
            icon,
            wick,
            scale,
            track,
            track_stack,
            readout,
            readout_input,
            readout_pill,
            readout_host: Rc::new(RefCell::new(None)),
            readout_rect: Rc::new(Cell::new(None)),
            readout_tick_active: Rc::new(Cell::new(false)),
            capsule,
            model,
            state,
            updating,
            close_source: Rc::new(RefCell::new(None)),
            preview_override: Rc::new(Cell::new(false)),
            hovered: Rc::new(Cell::new(false)),
            pill_hovered: Rc::new(Cell::new(false)),
            exact_input_active: Rc::new(Cell::new(false)),
            exact_input_focused: Rc::new(Cell::new(false)),
            pointer_drag: Rc::new(Cell::new(false)),
        };
        control.connect_events();
        control.project();
        control
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// A bar too narrow for the slider keeps the mute button; the keys and the scroll
    /// wheel still set the level.
    pub(crate) fn set_slider_visible(&self, visible: bool) {
        if self.capsule.is_visible() != visible {
            self.capsule.set_visible(visible);
        }
    }

    pub(crate) fn attach_readout_overlay(
        &self,
        host: &gtk::Overlay,
        _osc_bar: &impl IsA<gtk::Widget>,
    ) {
        host.add_overlay(&self.readout_pill);
        host.set_measure_overlay(&self.readout_pill, false);
        *self.readout_host.borrow_mut() = Some(host.clone());
        let target_pill = self.readout_pill.clone();
        let positioned = self.clone();
        host.connect_get_child_position(move |overlay, widget| {
            if widget != &target_pill {
                return None;
            }
            let rect = positioned.compute_readout_rect(overlay)?;
            positioned.readout_rect.set(Some(rect));
            Some(gdk::Rectangle::new(rect.0, rect.1, rect.2, rect.3))
        });
        let reposition = self.clone();
        let pill = self.readout_pill.clone();
        self.track_stack
            .connect_unmap(move |_| pill.set_visible(false));
        self.track_stack.connect_map(move |_| {
            if reposition.readout_pill.is_visible() {
                reposition.position_readout_pill();
            }
        });
    }

    fn compute_readout_rect(&self, host: &gtk::Overlay) -> Option<(i32, i32, i32, i32)> {
        let host_w = host.width();
        let host_h = host.height();
        let track_w = self.track_stack.width();
        let track_h = self.track_stack.height();
        if host_w <= 0 || host_h <= 0 || track_w <= 0 {
            return None;
        }
        let (anchor_x, anchor_y) =
            volume_readout_anchor(f64::from(track_w), f64::from(track_h), self.model.get());
        let anchor = gtk::graphene::Point::new(anchor_x as f32, anchor_y as f32);
        let pos = self.track_stack.compute_point(host, &anchor)?;
        let (_, pill_w, _, _) = self.readout_pill.measure(gtk::Orientation::Horizontal, -1);
        let (_, pill_h, _, _) = self
            .readout_pill
            .measure(gtk::Orientation::Vertical, pill_w);
        let pill_w = pill_w.max(46);
        let pill_h = pill_h.max(24);
        let (x, y) = floating_volume_readout_rect(
            host_w,
            host_h,
            f64::from(pos.x()),
            f64::from(pos.y()),
            pill_w,
            pill_h,
        );
        Some((x, y, pill_w, pill_h))
    }

    fn position_readout_pill(&self) {
        let Some(host) = self.readout_host.borrow().clone() else {
            return;
        };
        if let Some(rect) = self.compute_readout_rect(&host)
            && self.readout_rect.get() != Some(rect)
        {
            self.readout_rect.set(Some(rect));
            host.queue_allocate();
        }
    }

    pub(crate) fn queue_draw(&self) {
        self.wick.queue_draw();
        self.track.queue_draw();
        if self.readout_pill.is_visible() {
            self.position_readout_pill();
        }
    }

    pub(crate) fn sync_level(&self, level: f64) {
        if self.preview_override.get() {
            return;
        }
        let level = {
            let mut state = self.state.borrow_mut();
            let Some(level) = volume::reconcile_observed_level(&mut state.pending_volume, level)
            else {
                return;
            };
            state.volume_state.set_level(level)
        };
        let mut model = self.model.get();
        model.set_level(level);
        self.model.set(model);
        self.project();
    }

    pub(crate) fn open_preview(&self, mode: &str) {
        let level = match mode {
            "zero" | "muted" => 0.0,
            "normal" => 64.0,
            "unity" => 100.0,
            "boost" => 124.0,
            _ => 78.0,
        };
        self.preview_override.set(true);
        let mut model = volume::VolumeState::new(if mode == "muted" { 72.0 } else { level });
        if mode == "muted" {
            model.toggle_mute();
        }
        self.model.set(model);
        self.project();
        if mode != "rest" {
            self.open();
        }
    }

    fn connect_events(&self) {
        // Keep parity with the Windows volume control: Ctrl-click anywhere in
        // the volume affordance resets to audible unity instead of applying
        // the underlying mute/track click. Capture the sequence before the
        // child GtkButton/GtkScale gestures see it.
        let reset_click = gtk::GestureClick::new();
        reset_click.set_button(gdk::BUTTON_PRIMARY);
        reset_click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let reset = self.clone();
        reset_click.connect_pressed(move |gesture, _, _, _| {
            if gesture
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK)
            {
                reset.set_level_from_ui(volume::UNITY_VOLUME);
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                    eprintln!("interaction: volume-reset=100");
                }
            }
        });
        self.root.add_controller(reset_click);

        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            self.connect_pointer_diagnostics();
        }

        let clicked = self.clone();
        self.button.connect_clicked(move |_| clicked.toggle_mute());

        self.connect_pointer_tracking();

        let changed = self.clone();
        self.scale.connect_change_value(move |_, _, value| {
            if !changed.updating.get() {
                changed.set_level_from_ui(value);
            }
            glib::Propagation::Proceed
        });

        let exact = self.clone();
        self.readout
            .connect_clicked(move |_| exact.begin_exact_input());
        let apply = self.clone();
        self.readout_input
            .connect_activate(move |_| apply.apply_exact_input());
        let exact_focus = gtk::EventControllerFocus::new();
        let focused = self.clone();
        exact_focus.connect_enter(move |_| {
            focused.exact_input_focused.set(true);
            focused.open();
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                eprintln!("interaction: volume-exact-focus=entry");
            }
        });
        let blurred = self.clone();
        exact_focus.connect_leave(move |_| {
            if blurred.exact_input_focused.replace(false) && blurred.exact_input_active.get() {
                blurred.commit_exact_input_on_blur();
            }
            blurred.schedule_close();
        });
        self.readout_input.add_controller(exact_focus);

        let pill_motion = gtk::EventControllerMotion::new();
        let enter = self.clone();
        pill_motion.connect_enter(move |_, _, _| {
            enter.pill_hovered.set(true);
            enter.open();
        });
        let leave = self.clone();
        pill_motion.connect_leave(move |_| {
            leave.pill_hovered.set(false);
            leave.schedule_close();
        });
        self.readout_pill.add_controller(pill_motion);

        let motion = gtk::EventControllerMotion::new();
        let enter = self.clone();
        motion.connect_enter(move |_, _, _| {
            enter.hovered.set(true);
            enter.open();
        });
        let leave = self.clone();
        motion.connect_leave(move |_| {
            leave.hovered.set(false);
            leave.schedule_close();
        });
        self.root.add_controller(motion);

        let capsule_motion = gtk::EventControllerMotion::new();
        let enter = self.clone();
        capsule_motion.connect_enter(move |_, _, _| {
            enter.hovered.set(true);
            enter.open();
        });
        let moved = self.clone();
        capsule_motion.connect_motion(move |_, _, _| {
            // Under hidden controls this is GTK repeating the resting position.
            if !moved.root.is_sensitive() {
                return;
            }
            moved.hovered.set(true);
            if moved.readout_pill.is_visible() {
                moved.cancel_close();
            } else {
                moved.open();
            }
        });
        let leave = self.clone();
        capsule_motion.connect_leave(move |_| leave.schedule_close());
        self.capsule.add_controller(capsule_motion);
        // Controls hidden under a resting pointer get no leave event.
        let hidden = self.clone();
        self.root.connect_state_flags_changed(move |root, _| {
            if !root.is_sensitive() {
                hidden.close_with_controls();
            }
        });

        for widget in [
            self.button.clone().upcast::<gtk::Widget>(),
            self.scale.clone().upcast::<gtk::Widget>(),
            self.readout.clone().upcast::<gtk::Widget>(),
        ] {
            let focus = self.clone();
            widget.connect_has_focus_notify(move |widget| {
                if has_keyboard_focus(widget) {
                    focus.open();
                } else {
                    focus.schedule_close();
                }
            });
        }

        for widget in [
            self.root.clone().upcast::<gtk::Widget>(),
            self.capsule.clone().upcast::<gtk::Widget>(),
        ] {
            let scroll = gtk::EventControllerScroll::new(
                gtk::EventControllerScrollFlags::VERTICAL
                    | gtk::EventControllerScrollFlags::DISCRETE,
            );
            let scrolled = self.clone();
            scroll.connect_scroll(move |controller, _, dy| {
                let fine = controller
                    .current_event_state()
                    .contains(gdk::ModifierType::SHIFT_MASK);
                let Some(delta) = volume_scroll_delta(dy, fine) else {
                    return glib::Propagation::Proceed;
                };
                scrolled.nudge(delta);
                glib::Propagation::Stop
            });
            widget.add_controller(scroll);
        }

        let keys = gtk::EventControllerKey::new();
        let keyed = self.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if let Some(delta) = volume_key_delta(key) {
                keyed.nudge(delta);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.button.add_controller(keys);
    }

    /// Put the thumb centre under the pointer on press and keep it there while dragging.
    ///
    /// GtkRange's own pointer handling keeps the grab offset when the press lands on
    /// the thumb away from its centre, scales motion down after a long press (its
    /// fine-tune mode), and pages by 10% instead of jumping when the desktop turns
    /// primary-button warping off, so the thumb drifted away from the cursor (#1183).
    /// The capture-phase drag claims the sequence first and maps the pointer through
    /// the same track geometry the fill is drawn with. Ctrl-click reset still wins: the
    /// capsule's ancestor claims that press before this gesture sees it.
    fn connect_pointer_tracking(&self) {
        let drag = gtk::GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);

        let begin = self.clone();
        drag.connect_drag_begin(move |gesture, x, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            begin.pointer_drag.set(true);
            begin.open();
            if !begin.scale.has_focus() {
                begin.scale.grab_focus();
            }
            let fine = gesture
                .current_event_state()
                .contains(gdk::ModifierType::SHIFT_MASK);
            begin.apply_pointer(x, y, fine);
        });

        let update = self.clone();
        drag.connect_drag_update(move |gesture, dx, dy| {
            if let Some((x, y)) = gesture.start_point() {
                let fine = gesture
                    .current_event_state()
                    .contains(gdk::ModifierType::SHIFT_MASK);
                update.apply_pointer(x + dx, y + dy, fine);
            }
        });

        let end = self.clone();
        drag.connect_drag_end(move |gesture, dx, dy| {
            end.pointer_drag.set(false);
            let inside = gesture.start_point().is_some_and(|(x, y)| {
                let point = gtk::graphene::Point::new((x + dx) as f32, (y + dy) as f32);
                end.scale
                    .compute_point(&end.root, &point)
                    .is_some_and(|p| end.root.contains(f64::from(p.x()), f64::from(p.y())))
            });
            if !inside {
                end.hovered.set(false);
                end.schedule_close();
            }
        });

        let cancel = self.clone();
        drag.connect_cancel(move |_, _| {
            cancel.pointer_drag.set(false);
            cancel.schedule_close();
        });
        self.scale.add_controller(drag);
    }

    /// Apply the level under a pointer given in scale coordinates.
    fn apply_pointer(&self, x: f64, y: f64, fine: bool) {
        let point = gtk::graphene::Point::new(x as f32, y as f32);
        let Some(point) = self.scale.compute_point(&self.track, &point) else {
            return;
        };
        let geometry = volume_track_geometry(f64::from(self.track.width()));
        if let Some(mut level) = geometry.level_at(f64::from(point.x())) {
            if !fine {
                level = level.round();
            }
            if (level - self.model.get().level()).abs() > f64::EPSILON {
                self.set_level_from_ui(level);
            }
        }
    }

    /// Publish where the pointer, the GTK thumb and the drawn level fill sit on the
    /// track after each pointer step, in track coordinates, so a harness can assert
    /// that the thumb follows the cursor without reading pixels (#1183).
    fn connect_pointer_diagnostics(&self) {
        // Capture on the capsule, an ancestor of the scale, so the report sees every press,
        // drag and release before GtkRange or the pointer drag claims the sequence.
        let pointer = gtk::EventControllerLegacy::new();
        pointer.set_propagation_phase(gtk::PropagationPhase::Capture);
        let control = self.clone();
        pointer.connect_event(move |_, event| {
            let phase = match event.event_type() {
                gdk::EventType::ButtonPress => "press",
                gdk::EventType::ButtonRelease => "release",
                gdk::EventType::MotionNotify
                    if event
                        .modifier_state()
                        .contains(gdk::ModifierType::BUTTON1_MASK) =>
                {
                    "drag"
                }
                _ => return glib::Propagation::Proceed,
            };
            let x = control.track_x_of(event);
            let track = control.track.clone();
            let control = control.clone();
            // Report after GTK has laid the thumb out for this step.
            after_volume_pointer_layout(&track, move || {
                control.report_pointer_geometry(phase, x);
            });
            glib::Propagation::Proceed
        });
        self.capsule.add_controller(pointer);
    }

    fn report_track_geometry(&self) {
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_none() {
            return;
        }
        let Some(native) = self.track.native() else {
            return;
        };
        let Some(origin) = self.track.compute_point(
            native.upcast_ref::<gtk::Widget>(),
            &gtk::graphene::Point::new(0.0, 0.0),
        ) else {
            return;
        };
        let (w, h) = (self.track.width(), self.track.height());
        if w <= 0 || h <= 0 {
            return;
        }
        let (surface_x, surface_y) = native.surface_transform();
        let x = f64::from(origin.x()) + surface_x;
        let y = f64::from(origin.y()) + surface_y;
        eprintln!("interaction: volume-track window-x={x:.2} window-y={y:.2} width={w} height={h}");
    }

    /// Pointer x of a capsule event in track coordinates.
    fn track_x_of(&self, event: &gdk::Event) -> Option<f64> {
        let (x, y) = event.position()?;
        let native = self.track.native()?;
        let (surface_x, surface_y) = native.surface_transform();
        let point = gtk::graphene::Point::new((x - surface_x) as f32, (y - surface_y) as f32);
        let point = native
            .upcast_ref::<gtk::Widget>()
            .compute_point(&self.track, &point)?;
        Some(f64::from(point.x()))
    }

    fn report_pointer_geometry(&self, phase: &str, pointer: Option<f64>) {
        let thumb = range_slider(&self.scale).and_then(|thumb| thumb.compute_bounds(&self.track));
        let (Some(pointer), Some(bounds)) = (pointer, thumb) else {
            eprintln!(
                "interaction: volume-pointer-unresolved phase={phase} pointer={} thumb={}",
                pointer.is_some(),
                thumb.is_some()
            );
            return;
        };
        let thumb_center = f64::from(bounds.x() + bounds.width() / 2.0);
        let model = self.model.get();
        let fill_end = volume_fill_end(f64::from(self.track.width()), model);
        eprintln!(
            "interaction: volume-pointer phase={phase} pointer={pointer:.2} \
             thumb-center={thumb_center:.2} fill-end={fill_end:.2} level={:.2} \
             track-width={}",
            model.level(),
            self.track.width()
        );
    }

    fn set_level_from_ui(&self, level: f64) {
        let mut model = self.model.get();
        let level = model.set_level(level);
        self.model.set(model);
        self.project();
        set_volume_from_ui(&self.state, level);
    }

    fn nudge(&self, delta: f64) {
        let mut model = self.model.get();
        let level = model.nudge(delta);
        self.model.set(model);
        self.project();
        set_volume_from_ui(&self.state, level);
    }

    fn toggle_mute(&self) {
        let mut model = self.model.get();
        let level = model.toggle_mute();
        self.model.set(model);
        self.project();
        set_volume_from_ui(&self.state, level);
    }

    fn begin_exact_input(&self) {
        let level = self.model.get().level();
        let text = if (level - level.round()).abs() < 0.05 {
            format!("{}", level.round() as i64)
        } else {
            format!("{level:.1}")
        };
        self.readout_input.set_text(&text);
        self.exact_input_active.set(true);
        self.exact_input_focused.set(false);
        self.readout.set_visible(false);
        self.readout_input.set_visible(true);
        self.open();
        let input = self.readout_input.clone();
        glib::idle_add_local_once(move || {
            // Use GtkEntry's focus path so focus lands inside its editable child.
            // Setting root focus directly targets only the composite entry widget,
            // which reports focus while text input and activation are lost.
            input.grab_focus_without_selecting();
            input.select_region(0, -1);
        });
    }

    fn apply_exact_input(&self) {
        if self.commit_exact_input() {
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                eprintln!("interaction: volume-exact-commit=activate");
            }
            self.scale.grab_focus();
        }
    }

    fn commit_exact_input_on_blur(&self) {
        if self.commit_exact_input() && env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: volume-exact-commit=blur");
        }
    }

    fn commit_exact_input(&self) -> bool {
        if !self.exact_input_active.replace(false) {
            return false;
        }
        let text = self.readout_input.text();
        if let Some(level) = volume::parse_readout(text.as_str()) {
            self.set_level_from_ui(level);
        }
        self.readout_input.set_visible(false);
        self.readout.set_visible(true);
        self.exact_input_focused.set(false);
        self.schedule_close();
        true
    }

    fn project(&self) {
        let model = self.model.get();
        self.updating.set(true);
        self.scale.set_value(model.level());
        self.updating.set(false);

        self.icon.set_icon_name(Some(if model.is_muted() {
            "okp-audio-volume-muted-symbolic"
        } else if model.level() < 50.0 {
            "okp-audio-volume-low-symbolic"
        } else {
            "okp-audio-volume-high-symbolic"
        }));
        let display_readout = format!("{}%", model.level().round() as i64);
        self.readout.set_label(&display_readout);
        self.button.set_tooltip_text(Some(if model.is_muted() {
            "Unmute (M)"
        } else {
            "Mute (M)"
        }));
        set_state_class(&self.root, "is-muted", model.is_muted());
        set_state_class(&self.root, "is-boosted", model.is_boosted());
        set_state_class(&self.capsule, "is-muted", model.is_muted());
        set_state_class(&self.capsule, "is-boosted", model.is_boosted());
        set_state_class(&self.readout_pill, "is-muted", model.is_muted());
        set_state_class(&self.readout_pill, "is-boosted", model.is_boosted());
        self.wick.queue_draw();
        self.track.queue_draw();
        if self.readout_pill.is_visible() {
            self.position_readout_pill();
        }

        let value_text = model.readout();
        self.scale.update_property(&[
            gtk::accessible::Property::Label("Volume"),
            gtk::accessible::Property::ValueMin(volume::MIN_VOLUME),
            gtk::accessible::Property::ValueMax(volume::MAX_VOLUME),
            gtk::accessible::Property::ValueNow(model.level()),
            gtk::accessible::Property::ValueText(&value_text),
        ]);
        let button_label = if model.is_muted() {
            format!("Unmute volume to {:.1}%", model.remembered_nonzero())
        } else {
            format!("Mute volume at {:.1}%", model.level())
        };
        self.button
            .update_property(&[gtk::accessible::Property::Label(&button_label)]);
    }

    fn open(&self) {
        self.cancel_close();
        self.capsule.remove_css_class("is-closing");
        self.capsule.add_css_class("is-open");
        self.readout_pill.set_visible(true);
        self.readout_pill.add_css_class("is-open");
        self.position_readout_pill();
        self.report_track_geometry();
        if let Some(host) = self.readout_host.borrow().clone()
            && !self.readout_tick_active.replace(true)
        {
            let control = self.clone();
            host.add_tick_callback(move |_, _| {
                if !control.readout_pill.is_visible() {
                    control.readout_tick_active.set(false);
                    return glib::ControlFlow::Break;
                }
                control.position_readout_pill();
                glib::ControlFlow::Continue
            });
        }
    }

    /// Typing an exact level sends no pointer movement.
    fn keep_chrome_while_typing(&self, chrome: &Rc<ChromeVisibility>) {
        let shown = Rc::clone(chrome);
        self.readout_input.connect_map(move |_| shown.pin());
        let hidden = Rc::clone(chrome);
        self.readout_input.connect_unmap(move |_| hidden.unpin());
    }

    /// The controls went away, so the readout beside them goes at once. No grace
    /// and no pointer check: the pointer may well still rest where they were.
    fn close_with_controls(&self) {
        self.hovered.set(false);
        self.pill_hovered.set(false);
        if self.preview_override.get()
            || self.exact_input_active.get()
            || self.exact_input_focused.get()
        {
            return;
        }
        self.cancel_close();
        self.close();
    }

    fn close(&self) {
        self.capsule.remove_css_class("is-open");
        self.capsule.add_css_class("is-closing");
        self.readout_pill.remove_css_class("is-open");
        self.readout_pill.set_visible(false);
    }

    fn schedule_close(&self) {
        self.cancel_close();
        if self.preview_override.get() {
            return;
        }
        let control = self.clone();
        let source =
            glib::timeout_add_local_once(Duration::from_millis(VOLUME_HOVER_GRACE_MS), move || {
                control.close_source.borrow_mut().take();
                if control.preview_override.get()
                    || control.hovered.get()
                    || control.pill_hovered.get()
                    || control.pointer_drag.get()
                    || control.exact_input_active.get()
                    || control.exact_input_focused.get()
                    || has_keyboard_focus(&control.button)
                    || has_keyboard_focus(&control.scale)
                    || has_keyboard_focus(&control.readout)
                {
                    return;
                }
                control.close();
            });
        *self.close_source.borrow_mut() = Some(source);
    }

    fn cancel_close(&self) {
        if let Some(source) = self.close_source.borrow_mut().take() {
            source.remove();
        }
    }
}

pub(crate) fn volume_scroll_delta(dy: f64, fine: bool) -> Option<f64> {
    if !dy.is_finite() || dy == 0.0 {
        return None;
    }
    let step = if fine { 0.1 } else { 1.0 };
    Some(if dy < 0.0 { step } else { -step })
}

pub(crate) fn volume_key_delta(key: gdk::Key) -> Option<f64> {
    match key {
        gdk::Key::Up | gdk::Key::Right => Some(1.0),
        gdk::Key::Down | gdk::Key::Left => Some(-1.0),
        _ => None,
    }
}

fn has_keyboard_focus(widget: &impl IsA<gtk::Widget>) -> bool {
    widget.has_visible_focus()
}

fn set_state_class(widget: &impl IsA<gtk::Widget>, class: &str, enabled: bool) {
    if enabled {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

fn draw_volume_wick(
    cr: &cairo::Context,
    width: i32,
    height: i32,
    state: volume::VolumeState,
    is_dark: bool,
) {
    let y = f64::from(height) / 2.0;
    let (ink_r, ink_g, ink_b) = chrome_ink(is_dark).unit();
    cr.set_line_width(f64::from(VOLUME_WICK_HEIGHT));
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_source_rgba(ink_r, ink_g, ink_b, if is_dark { 0.22 } else { 0.16 });
    cr.move_to(1.5, y);
    cr.line_to(f64::from(width) - 1.5, y);
    let _ = cr.stroke();

    if !state.is_muted() {
        let fill = (f64::from(width) - 3.0) * state.level_fraction();
        let color = if state.is_boosted() {
            palette::active_surface_color("warning").unit()
        } else {
            palette::active_stage_color("accent").unit()
        };
        cr.set_source_rgb(color.0, color.1, color.2);
        cr.move_to(1.5, y);
        cr.line_to(1.5 + fill, y);
        let _ = cr.stroke();
    }
}

fn draw_volume_track(
    cr: &cairo::Context,
    width: i32,
    height: i32,
    state: volume::VolumeState,
    is_dark: bool,
) {
    let width = f64::from(width);
    let y = f64::from(height) / 2.0;
    let (ink_r, ink_g, ink_b) = chrome_ink(is_dark).unit();
    cr.set_line_width(f64::from(VOLUME_TRACK_HEIGHT));
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_source_rgba(ink_r, ink_g, ink_b, if is_dark { 0.22 } else { 0.16 });
    cr.move_to(3.0, y);
    cr.line_to(width - 3.0, y);
    let _ = cr.stroke();

    // Video III keeps the volume fill neutral so the Seek bar's accent stays focal;
    // boosted levels above 100% still signal with the warning role.
    let geometry = volume_track_geometry(width);
    let unity_x = geometry.x_for_level(volume::UNITY_VOLUME);
    if state.level() > volume::MIN_VOLUME {
        let level_end = geometry.x_for_level(state.level().min(volume::UNITY_VOLUME));
        cr.set_source_rgba(
            ink_r,
            ink_g,
            ink_b,
            if state.is_muted() {
                0.34
            } else if is_dark {
                0.88
            } else {
                0.80
            },
        );
        cr.move_to(3.0, y);
        cr.line_to(level_end, y);
        let _ = cr.stroke();
    }
    if state.is_boosted() && !state.is_muted() {
        let fill_end = volume_fill_end(width, state);
        if fill_end > unity_x + 0.5 {
            // Vivid clean amber strictly on the >100% boost segment.
            if is_dark {
                cr.set_source_rgb(0.984, 0.749, 0.141); // #FBBF24
            } else {
                cr.set_source_rgb(0.851, 0.467, 0.024); // #D97706
            }
            // Butt cap keeps the overboost stroke from bleeding left of unity behind the knob.
            cr.set_line_cap(cairo::LineCap::Butt);
            cr.move_to(unity_x, y);
            cr.line_to(fill_end, y);
            let _ = cr.stroke();
            cr.set_line_cap(cairo::LineCap::Round);
        }
    }

    // Flush internal 2px cutout notch strictly inside the track height (zero protrusion).
    let half_track = f64::from(VOLUME_TRACK_HEIGHT) / 2.0;
    if is_dark {
        cr.set_source_rgba(15.0 / 255.0, 16.0 / 255.0, 22.0 / 255.0, 0.96);
    } else {
        cr.set_source_rgba(244.0 / 255.0, 248.0 / 255.0, 253.0 / 255.0, 0.98);
    }
    cr.rectangle(
        unity_x - 1.0,
        y - half_track,
        2.0,
        f64::from(VOLUME_TRACK_HEIGHT),
    );
    let _ = cr.fill();
}

pub(crate) fn format_osc_speed(speed: f64) -> String {
    let rounded = (speed * 100.0).round() / 100.0;
    if (rounded - rounded.round()).abs() < 0.005 {
        format!("{}×", rounded.round() as i64)
    } else if ((rounded * 10.0) - (rounded * 10.0).round()).abs() < 0.005 {
        format!("{rounded:.1}×")
    } else {
        format!("{rounded:.2}×")
    }
}

/// The capsule track the pointer maps through and the fills are drawn on.
fn volume_track_geometry(width: f64) -> volume::TrackGeometry {
    volume::TrackGeometry::new(width, f64::from(VOLUME_THUMB_SIZE))
}

/// Where the drawn level fill ends on a track `width` px wide: the thumb centre.
pub(crate) fn volume_fill_end(width: f64, state: volume::VolumeState) -> f64 {
    volume_track_geometry(width).x_for_level(state.level())
}

/// Anchor point inside `track_stack` for the floating volume readout pill:
/// horizontally centered over the thumb, vertically at the thumb's top edge.
pub(crate) fn volume_readout_anchor(
    track_w: f64,
    track_h: f64,
    state: volume::VolumeState,
) -> (f64, f64) {
    let thumb_x = volume_fill_end(track_w, state);
    let thumb_top_y = ((track_h - f64::from(VOLUME_THUMB_SIZE)) / 2.0).max(0.0);
    (thumb_x, thumb_top_y)
}

/// The thumb gizmo GtkRange draws inside its trough.
fn range_slider(range: &impl IsA<gtk::Widget>) -> Option<gtk::Widget> {
    let mut stack = vec![range.as_ref().first_child()?];
    while let Some(widget) = stack.pop() {
        if widget.css_name() == "slider" {
            return Some(widget);
        }
        if let Some(next) = widget.next_sibling() {
            stack.push(next);
        }
        if let Some(child) = widget.first_child() {
            stack.push(child);
        }
    }
    None
}

fn after_volume_pointer_layout(widget: &impl IsA<gtk::Widget>, report: impl FnOnce() + 'static) {
    let Some(clock) = widget.frame_clock() else {
        return;
    };
    let report = Cell::new(Some(report));
    let handler = Rc::new(Cell::new(None));
    let own = Rc::clone(&handler);
    let id = clock.connect_after_paint(move |clock| {
        let report = report.take();
        if let Some(id) = own.take() {
            clock.disconnect(id);
        }
        if let Some(report) = report {
            report();
        }
    });
    handler.set(Some(id));
    // An input event that leaves the value unchanged still needs a sample.
    clock.request_phase(gdk::FrameClockPhase::PAINT);
}

/// Theme-independent audio-track identity used by both the OSC and its adaptive
/// overflow row. The canonical Windows/Claude composition uses a music-track
/// note here, keeping the speaker silhouette exclusively owned by Volume.
pub(crate) fn audio_track_icon(size: i32) -> gtk::DrawingArea {
    let icon = gtk::DrawingArea::new();
    icon.add_css_class("okp-audio-track-icon");
    icon.set_content_width(size);
    icon.set_content_height(size);
    icon.set_can_target(false);
    icon.set_focusable(false);
    let bounds_logged = Rc::new(Cell::new(false));
    icon.set_draw_func(move |widget, cr, width, height| {
        let glyph_size = size.min(width).min(height);
        cr.save().ok();
        cr.translate(
            f64::from(width - glyph_size) / 2.0,
            f64::from(height - glyph_size) / 2.0,
        );
        draw_audio_track_glyph(cr, glyph_size, glyph_size, widget.color());
        cr.restore().ok();
        if env::var_os("OKP_DEBUG_OSC_LAYOUT").is_some()
            && !bounds_logged.replace(true)
            && let Some(label) = widget.widget_name().strip_prefix("okp-debug-")
            && let Some(root) = widget.root()
            && let Ok(window) = root.downcast::<gtk::Window>()
            && let Some(bounds) = widget.compute_bounds(&window)
        {
            eprintln!(
                "osc-widget-bounds: label={label} x={} y={} width={} height={}",
                bounds.x().round() as i32,
                bounds.y().round() as i32,
                bounds.width().round() as i32,
                bounds.height().round() as i32
            );
        }
    });
    icon
}

pub(crate) fn draw_audio_track_glyph(
    cr: &cairo::Context,
    width: i32,
    height: i32,
    color: gdk::RGBA,
) {
    let scale = f64::from(width.min(height)) / 24.0;
    let offset_x = (f64::from(width) - 24.0 * scale) / 2.0;
    let offset_y = (f64::from(height) - 24.0 * scale) / 2.0;
    cr.save().ok();
    cr.translate(offset_x, offset_y);
    cr.scale(scale, scale);
    cr.set_source_rgba(
        f64::from(color.red()),
        f64::from(color.green()),
        f64::from(color.blue()),
        f64::from(color.alpha()),
    );
    cr.set_line_width(1.7);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);

    // Double eighth note from the canonical compact-mode audio action.
    cr.move_to(9.0, 18.0);
    cr.line_to(9.0, 7.0);
    cr.line_to(18.0, 5.0);
    cr.line_to(18.0, 16.0);
    let _ = cr.stroke();
    cr.arc(6.5, 18.0, 2.2, 0.0, std::f64::consts::TAU);
    let _ = cr.stroke();
    cr.arc(15.5, 16.0, 2.2, 0.0, std::f64::consts::TAU);
    let _ = cr.stroke();
    cr.restore().ok();
}

pub(crate) fn build_controls(
    window: &gtk::ApplicationWindow,
    window_bounds: Rc<RefCell<Option<PlayerWindowBounds>>>,
    state: Rc<RefCell<PlayerState>>,
    updating_seek: Rc<Cell<bool>>,
    updating_volume: Rc<Cell<bool>>,
    status_toast: Rc<StatusToast>,
    chrome: Rc<ChromeVisibility>,
) -> Controls {
    let play_button = gtk::Button::builder()
        .icon_name("okp-media-playback-start-symbolic")
        .build();
    play_button.set_has_frame(false);
    play_button.add_css_class("okp-control-button");
    play_button.add_css_class("okp-play-button");
    play_button.set_tooltip_text(Some("Play / Pause (Space)"));
    play_button.set_sensitive(false);

    let subtitle_button = gtk::MenuButton::builder()
        .icon_name("okp-media-view-subtitles-symbolic")
        .build();
    subtitle_button.set_has_frame(false);
    subtitle_button.add_css_class("okp-control-button");
    subtitle_button.add_css_class("okp-icon-button");
    subtitle_button.add_css_class("okp-utility-button");
    subtitle_button.set_tooltip_text(Some("Subtitles"));
    subtitle_button.set_sensitive(false);

    // Render the canonical music-track note ourselves instead of asking the
    // host icon theme for a symbolic name. Packaged desktops may omit optional
    // theme glyphs; a missing resource must never leave an empty OSC button.
    let audio_button = gtk::MenuButton::new();
    let audio_icon = audio_track_icon(AUDIO_TRACK_ICON_SIZE);
    if env::var_os("OKP_DEBUG_OSC_LAYOUT").is_some() {
        audio_icon.set_widget_name("okp-debug-audio-osc-icon");
    }
    audio_button.set_child(Some(&audio_icon));
    audio_button.set_has_frame(false);
    audio_button.add_css_class("okp-control-button");
    audio_button.add_css_class("okp-icon-button");
    audio_button.add_css_class("okp-utility-button");
    audio_button.set_tooltip_text(Some("Audio tracks / output"));
    audio_button.update_property(&[gtk::accessible::Property::Label("Audio tracks / output")]);
    audio_button.set_sensitive(false);

    let speed_button = gtk::MenuButton::builder().label("1×").build();
    speed_button.set_has_frame(false);
    speed_button.add_css_class("okp-control-button");
    speed_button.add_css_class("okp-speed-chip");
    speed_button.set_tooltip_text(Some("Playback speed"));
    speed_button.set_sensitive(false);

    let previous_button = gtk::Button::builder()
        .icon_name("okp-media-skip-backward-symbolic")
        .build();
    previous_button.set_has_frame(false);
    previous_button.add_css_class("okp-control-button");
    previous_button.add_css_class("okp-transport-button");
    previous_button.set_tooltip_text(Some("Previous chapter"));
    previous_button.set_sensitive(false);

    let elapsed_label = gtk::Label::new(Some("00:00"));
    elapsed_label.add_css_class("okp-time-label");
    elapsed_label.add_css_class("okp-elapsed-time");
    elapsed_label.set_xalign(1.0);

    let next_button = gtk::Button::builder()
        .icon_name("okp-media-skip-forward-symbolic")
        .build();
    next_button.set_has_frame(false);
    next_button.add_css_class("okp-control-button");
    next_button.add_css_class("okp-transport-button");
    next_button.set_tooltip_text(Some("Next chapter"));
    next_button.set_sensitive(false);

    let chapters_button = osc_panel_toggle_button("okp-user-bookmarks-symbolic", "Chapters");
    chapters_button.add_css_class("is-pair-start");
    chapters_button.set_tooltip_text(Some("Toggle Chapters panel"));
    chapters_button.set_sensitive(false);

    let up_next_button = osc_panel_toggle_button("okp-view-list-symbolic", "Up Next");
    up_next_button.add_css_class("is-pair-end");
    up_next_button.set_tooltip_text(Some("Toggle Up Next panel"));
    up_next_button.set_sensitive(false);

    let media_thumb_overlay = gtk::Overlay::new();
    media_thumb_overlay.add_css_class("okp-osc-thumb");
    media_thumb_overlay.set_size_request(56, 32);
    media_thumb_overlay.set_valign(gtk::Align::Center);
    media_thumb_overlay.set_halign(gtk::Align::Start);
    media_thumb_overlay.set_hexpand(false);
    media_thumb_overlay.set_overflow(gtk::Overflow::Hidden);
    media_thumb_overlay.set_visible(false);

    let media_thumb_placeholder = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    media_thumb_placeholder.set_size_request(56, 32);
    media_thumb_placeholder.set_hexpand(false);
    let media_thumb_icon = gtk::Image::from_icon_name("okp-video-x-generic-symbolic");
    media_thumb_icon.set_pixel_size(14);
    media_thumb_icon.set_halign(gtk::Align::Center);
    media_thumb_icon.set_valign(gtk::Align::Center);
    media_thumb_placeholder.append(&media_thumb_icon);
    media_thumb_overlay.set_child(Some(&media_thumb_placeholder));

    let media_thumb_picture = gtk::Picture::new();
    media_thumb_picture.set_size_request(56, 32);
    media_thumb_picture.set_can_shrink(true);
    media_thumb_picture.set_content_fit(gtk::ContentFit::Cover);
    media_thumb_picture.set_visible(false);
    media_thumb_overlay.add_overlay(&media_thumb_picture);

    let media_title_label = gtk::Label::new(Some("OK Player"));
    media_title_label.add_css_class("okp-osc-media-title");
    media_title_label.set_xalign(0.0);
    media_title_label.set_width_chars(1);
    media_title_label.set_ellipsize(pango::EllipsizeMode::End);

    let media_meta_label = gtk::Label::new(Some(""));
    media_meta_label.add_css_class("okp-osc-media-meta");
    media_meta_label.set_xalign(0.0);
    media_meta_label.set_width_chars(1);
    media_meta_label.set_ellipsize(pango::EllipsizeMode::End);

    let media_text_box = gtk::Box::new(gtk::Orientation::Vertical, 1);
    media_text_box.set_valign(gtk::Align::Center);
    media_text_box.set_hexpand(true);
    media_text_box.append(&media_title_label);
    media_text_box.append(&media_meta_label);

    let media_info_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    media_info_box.add_css_class("okp-osc-media-info");
    media_info_box.set_valign(gtk::Align::Center);
    media_info_box.append(&media_thumb_overlay);
    media_info_box.append(&media_text_box);

    let panel_divider = gtk::Box::new(gtk::Orientation::Vertical, 0);
    panel_divider.add_css_class("okp-osc-panel-divider");
    panel_divider.set_size_request(1, 20);
    panel_divider.set_valign(gtk::Align::Center);

    let screenshot_button = gtk::Button::builder()
        .icon_name("okp-camera-photo-symbolic")
        .build();
    screenshot_button.set_has_frame(false);
    screenshot_button.add_css_class("okp-control-button");
    screenshot_button.add_css_class("okp-icon-button");
    screenshot_button.add_css_class("okp-utility-button");
    screenshot_button.set_tooltip_text(Some("Save frame to Pictures/OK Player (C)"));
    screenshot_button.set_sensitive(false);

    let media_info_button = gtk::Button::builder()
        .icon_name("okp-dialog-information-symbolic")
        .build();
    media_info_button.set_has_frame(false);
    media_info_button.add_css_class("okp-control-button");
    media_info_button.add_css_class("okp-icon-button");
    media_info_button.add_css_class("okp-utility-button");
    media_info_button.add_css_class("okp-media-info-button");
    media_info_button.set_tooltip_text(Some("Video Details & Media Information (I)"));
    media_info_button.update_property(&[gtk::accessible::Property::Label(
        "Video Details & Media Information",
    )]);
    media_info_button.set_sensitive(false);

    let fullscreen_button = gtk::Button::builder()
        .icon_name("okp-view-fullscreen-symbolic")
        .build();
    fullscreen_button.set_has_frame(false);
    fullscreen_button.add_css_class("okp-control-button");
    fullscreen_button.add_css_class("okp-icon-button");
    fullscreen_button.add_css_class("okp-utility-button");
    fullscreen_button.set_tooltip_text(Some("Enter Fullscreen (F)"));
    fullscreen_button.set_sensitive(false);

    let more_button = gtk::MenuButton::builder()
        .icon_name("okp-view-more-symbolic")
        .build();
    more_button.set_has_frame(false);
    more_button.add_css_class("okp-control-button");
    more_button.add_css_class("okp-icon-button");
    more_button.add_css_class("okp-utility-button");
    more_button.set_tooltip_text(Some("More commands"));

    let duration_label = gtk::Label::new(Some("-00:00"));
    duration_label.add_css_class("okp-time-label");
    duration_label.add_css_class("okp-remaining-time");
    duration_label.set_xalign(0.0);
    duration_label.set_tooltip_text(Some("Show total time"));
    duration_label.set_can_target(true);
    let trailing_time_mode = Rc::new(Cell::new(time_code::TrailingTimeMode::Remaining));
    let time_click = gtk::GestureClick::new();
    time_click.set_button(gdk::BUTTON_PRIMARY);
    let time_mode = Rc::clone(&trailing_time_mode);
    let time_label = duration_label.clone();
    time_click.connect_released(move |_, press_count, _, _| {
        if press_count != 1 {
            return;
        }
        let mode = time_mode.get().toggled();
        time_mode.set(mode);
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: time-label={mode:?}");
        }
        time_label.set_tooltip_text(Some(match mode {
            time_code::TrailingTimeMode::Total => "Show remaining time",
            time_code::TrailingTimeMode::Remaining => "Show total time",
        }));
    });
    duration_label.add_controller(time_click);

    let seek = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
    seek.set_draw_value(false);
    seek.set_hexpand(true);
    seek.set_sensitive(false);
    seek.set_size_request(TIMELINE_MIN_WIDTH, TIMELINE_HEIGHT);
    seek.add_css_class("okp-seek");

    let timeline_rail = TimelineRail::new(&seek.adjustment());
    {
        let hover_motion = gtk::EventControllerMotion::new();
        let rail_enter = timeline_rail.clone();
        hover_motion.connect_enter(move |_, _, _| rail_enter.set_hovered(true));
        let rail_leave = timeline_rail.clone();
        hover_motion.connect_leave(move |_| {
            rail_leave.set_hovered(false);
            rail_leave.set_pointer_x(None);
        });
        let rail_motion = timeline_rail.clone();
        // The scale counts from the start of its rail, the drawing from its own edge.
        hover_motion.connect_motion(move |_, x, _| {
            rail_motion.set_pointer_x(Some(x + TIMELINE_THUMB_DIAMETER / 2.0));
        });
        seek.add_controller(hover_motion);
        // Controls hidden under a resting pointer get no leave event.
        let rail_hidden = timeline_rail.clone();
        seek.connect_state_flags_changed(move |seek, _| {
            if !seek.is_sensitive() {
                rail_hidden.set_hovered(false);
                rail_hidden.set_pointer_x(None);
            }
        });
    }

    let timeline = gtk::Overlay::new();
    timeline.add_css_class("okp-timeline");
    timeline.set_hexpand(true);
    timeline.set_valign(gtk::Align::Center);
    timeline.set_size_request(TIMELINE_MIN_WIDTH, TIMELINE_HEIGHT);
    timeline.set_child(Some(timeline_rail.widget()));
    timeline.add_overlay(&seek);
    timeline.set_measure_overlay(&seek, true);

    let volume = VolumeControl::new(Rc::clone(&state), Rc::clone(&updating_volume));
    volume.keep_chrome_while_typing(&chrome);

    let chapters_tab = side_panel_segment_button("Chapters", true);
    let up_next_tab = side_panel_segment_button("Up Next", false);
    let side_panel_mode = Rc::new(Cell::new(SidePanelMode::Chapters));
    // Two words with an underline on the one shown, like the browse bar's tabs.
    let side_panel_tabs = gtk::Box::new(gtk::Orientation::Horizontal, 20);
    side_panel_tabs.add_css_class("okp-side-panel-tabs");
    side_panel_tabs.set_halign(gtk::Align::Start);
    side_panel_tabs.set_hexpand(true);
    side_panel_tabs.append(&chapters_tab);
    side_panel_tabs.append(&up_next_tab);

    let side_panel_close = gtk::Button::from_icon_name("okp-window-close-symbolic");
    side_panel_close.add_css_class("okp-side-panel-close");
    side_panel_close.set_has_frame(false);
    side_panel_close.set_valign(gtk::Align::Center);
    side_panel_close.set_tooltip_text(Some("Close panel"));

    let up_next_list = gtk::ListBox::new();
    up_next_list.add_css_class("okp-up-next-list");
    up_next_list.set_selection_mode(gtk::SelectionMode::None);

    // The drawer is as tall as its rows, up to the space between the top strip and the
    // transport: a queue of one is a short card, a long chapter list fills the side.
    let chapters_scroller = gtk::ScrolledWindow::new();
    chapters_scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    up_next_list.set_margin_bottom(8);
    chapters_scroller.set_child(Some(&up_next_list));
    chapters_scroller.set_propagate_natural_height(true);

    // Up Next lives on its own page: a list view must be the scrolled window's direct
    // child to create rows only for what is on screen (#1035).
    let up_next = UpNextList::new(&state);
    up_next.scroller.set_vexpand(false);
    up_next.scroller.set_propagate_natural_height(true);
    let side_panel_stack = gtk::Stack::new();
    side_panel_stack.set_transition_type(gtk::StackTransitionType::None);
    side_panel_stack.set_vhomogeneous(false);
    side_panel_stack.add_named(&chapters_scroller, Some(SIDE_PANEL_PAGE_CHAPTERS));
    side_panel_stack.add_named(&up_next.scroller, Some(SIDE_PANEL_PAGE_UP_NEXT));
    side_panel_stack.set_visible_child_name(SIDE_PANEL_PAGE_CHAPTERS);

    let up_next_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    up_next_header.add_css_class("okp-side-panel-header");
    up_next_header.append(&side_panel_tabs);
    up_next_header.append(&side_panel_close);

    use okp_core::shell_layout::side_panel_width;
    let initial_win_w = if window.width() > 0 {
        window.width()
    } else {
        window.default_width()
    };
    let initial_win_h = if window.height() > 0 {
        window.height()
    } else {
        window.default_height()
    };
    let fit_panel_lists = {
        let chapters_scroller = chapters_scroller.clone();
        let queue_scroller = up_next.scroller.clone();
        let header = up_next_header.clone();
        Rc::new(move |window_height: i32| {
            let header_height = header.measure(gtk::Orientation::Vertical, -1).1;
            let tallest = okp_core::shell_layout::side_panel_list_max_height(
                window_height,
                SIDE_PANEL_TOP_INSET + 10,
                SIDE_PANEL_BOTTOM_INSET,
                header_height + 2,
            );
            for scroller in [&chapters_scroller, &queue_scroller] {
                if scroller.max_content_height() != tallest {
                    scroller.set_max_content_height(tallest);
                }
            }
        })
    };
    fit_panel_lists(initial_win_h);

    let up_next_panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
    up_next_panel.add_css_class("okp-up-next-panel");
    up_next_panel.set_width_request(side_panel_width(initial_win_w));
    up_next_panel.append(&up_next_header);
    up_next_panel.append(&side_panel_stack);

    let side_panel_fade_revealer = gtk::Revealer::new();
    side_panel_fade_revealer.set_transition_duration(if playback_animations_enabled() {
        SIDE_PANEL_TRANSITION_MS
    } else {
        0
    });
    side_panel_fade_revealer.set_transition_type(gtk::RevealerTransitionType::Crossfade);
    side_panel_fade_revealer.set_reveal_child(false);
    side_panel_fade_revealer.set_can_target(false);
    side_panel_fade_revealer.set_sensitive(false);
    side_panel_fade_revealer.set_child(Some(&up_next_panel));

    let up_next_revealer = gtk::Revealer::new();
    up_next_revealer.set_halign(gtk::Align::End);
    up_next_revealer.set_valign(gtk::Align::Start);
    up_next_revealer.set_margin_top(SIDE_PANEL_TOP_INSET + 10);
    up_next_revealer.set_margin_end(14);
    up_next_revealer.set_margin_bottom(SIDE_PANEL_BOTTOM_INSET);
    {
        let panel_box = up_next_panel.clone();
        let fit_lists = Rc::clone(&fit_panel_lists);
        window.connect_default_width_notify(move |win| {
            let w = if win.width() > 0 {
                win.width()
            } else {
                win.default_width()
            };
            let h = if win.height() > 0 {
                win.height()
            } else {
                win.default_height()
            };
            panel_box.set_width_request(side_panel_width(w));
            fit_lists(h);
        });
        let panel_box = up_next_panel.clone();
        let fit_lists = Rc::clone(&fit_panel_lists);
        window.connect_realize(move |win| {
            if let Some(surface) = win.surface() {
                let panel_box = panel_box.clone();
                let fit_lists = Rc::clone(&fit_lists);
                surface.connect_layout(move |_, width, height| {
                    panel_box.set_width_request(side_panel_width(width));
                    fit_lists(height);
                });
            }
        });
    }
    up_next_revealer.set_transition_duration(if playback_animations_enabled() {
        SIDE_PANEL_TRANSITION_MS
    } else {
        0
    });
    up_next_revealer.set_transition_type(gtk::RevealerTransitionType::SlideLeft);
    up_next_revealer.set_reveal_child(false);
    up_next_revealer.set_can_target(false);
    up_next_revealer.set_sensitive(false);
    up_next_revealer.set_child(Some(&side_panel_fade_revealer));

    let side_panel_user_visible = Rc::new(Cell::new(false));
    let side_panel_pinned = Rc::new(Cell::new(false));
    let side_panel_manual_mode = Rc::new(Cell::new(false));
    let side_panel_snapshot = Rc::new(RefCell::new(SidePanelSnapshot::default()));

    let close_panel = up_next_revealer.clone();
    let close_fade = side_panel_fade_revealer.clone();
    let close_toggle = chapters_button.clone();
    let close_up_next_toggle = up_next_button.clone();
    let close_visible = Rc::clone(&side_panel_user_visible);
    let close_pinned = Rc::clone(&side_panel_pinned);
    let close_chrome = Rc::clone(&chrome);
    side_panel_close.connect_clicked(move |_| {
        set_side_panel_user_visible(
            &close_panel,
            &close_fade,
            &close_toggle,
            &close_visible,
            &close_pinned,
            &close_chrome,
            false,
        );
        close_up_next_toggle.remove_css_class("is-selected");
    });

    let up_next_state = Rc::clone(&state);
    let up_next_actions = Rc::new(RefCell::new(Vec::<SidePanelAction>::new()));
    let chapter_detection = Rc::new(RefCell::new(ChapterDetector::default()));
    let row_actions = Rc::clone(&up_next_actions);
    let row_toast = Rc::clone(&status_toast);
    let row_parent = window.clone();
    let row_detection = Rc::clone(&chapter_detection);
    let (thumbnail_sender, thumbnail_receiver) = mpsc::channel();
    let dispatch_side_panel_action = Rc::new(move |action: SidePanelAction| {
        match action {
            SidePanelAction::None => {}
            SidePanelAction::Chapter(time) => seek_to_chapter(&up_next_state, time),
            SidePanelAction::Playlist(index) => {
                jump_playlist_index(&up_next_state, index);
            }
            SidePanelAction::AddBookmark => add_bookmark_at_position(&up_next_state, &row_toast),
            // The Up Next short-queue state's "Add files" affordance: opens the
            // same multi-select media dialog the overflow menu's "Add to Queue"
            // uses, so a single-URL / no-folder session can grow a queue without
            // leaving the panel (PRD §2.6).
            SidePanelAction::AddFiles => open_queue_media_dialog(
                &row_parent,
                Rc::clone(&up_next_state),
                Rc::clone(&row_toast),
                QueueInsertMode::Append,
            ),
            SidePanelAction::DetectChapters => detect_chapters(&row_detection, &row_toast),
        }
    });
    let chapters_dispatch = Rc::clone(&dispatch_side_panel_action);
    up_next_list.connect_row_activated(move |_, row| {
        let Ok(index) = usize::try_from(row.index()) else {
            return;
        };
        let action = row_actions
            .borrow()
            .get(index)
            .copied()
            .unwrap_or(SidePanelAction::None);
        chapters_dispatch(action);
    });
    up_next.view.connect_activate(move |view, position| {
        let action = view
            .model()
            .and_then(|model| model_entry(&model, position))
            .map_or(SidePanelAction::None, |entry| entry.action());
        dispatch_side_panel_action(action);
    });

    let chapters_tab_mode = Rc::clone(&side_panel_mode);
    let chapters_tab_manual_mode = Rc::clone(&side_panel_manual_mode);
    let chapters_tab_snapshot = Rc::clone(&side_panel_snapshot);
    let chapters_tab_button = chapters_tab.clone();
    let chapters_peer_tab = up_next_tab.clone();
    chapters_tab.connect_clicked(move |_| {
        chapters_tab_manual_mode.set(true);
        chapters_tab_mode.set(SidePanelMode::Chapters);
        chapters_tab_snapshot.borrow_mut().has_media = false;
        update_side_panel_tab_state(
            &chapters_tab_button,
            &chapters_peer_tab,
            SidePanelMode::Chapters,
        );
    });

    let up_next_tab_mode = Rc::clone(&side_panel_mode);
    let up_next_tab_manual_mode = Rc::clone(&side_panel_manual_mode);
    let up_next_tab_snapshot = Rc::clone(&side_panel_snapshot);
    let up_next_tab_button = up_next_tab.clone();
    let up_next_peer_tab = chapters_tab.clone();
    up_next_tab.connect_clicked(move |_| {
        up_next_tab_manual_mode.set(true);
        up_next_tab_mode.set(SidePanelMode::UpNext);
        up_next_tab_snapshot.borrow_mut().has_media = false;
        update_side_panel_tab_state(
            &up_next_peer_tab,
            &up_next_tab_button,
            SidePanelMode::UpNext,
        );
    });

    let subtitle_popover = gtk::Popover::new();
    prepare_track_popover(&subtitle_popover, PlayerPopoverKind::Subtitles);
    connect_popover_chrome_pin(&subtitle_popover, Rc::clone(&chrome));
    connect_popover_focus_return(&subtitle_popover, &subtitle_button);
    subtitle_button.set_popover(Some(&subtitle_popover));
    let subtitle_parent = window.clone();
    let subtitle_state = Rc::clone(&state);
    let subtitle_toast = Rc::clone(&status_toast);
    subtitle_popover.connect_show(move |popover| {
        populate_subtitle_popover(
            popover,
            &subtitle_parent,
            Rc::clone(&subtitle_state),
            Rc::clone(&subtitle_toast),
        );
    });

    let audio_popover = gtk::Popover::new();
    prepare_track_popover(&audio_popover, PlayerPopoverKind::Audio);
    connect_popover_chrome_pin(&audio_popover, Rc::clone(&chrome));
    connect_popover_focus_return(&audio_popover, &audio_button);
    audio_button.set_popover(Some(&audio_popover));
    let audio_state = Rc::clone(&state);
    audio_popover.connect_show(move |popover| {
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: audio-popover=shown");
        }
        populate_audio_popover(popover, Rc::clone(&audio_state));
    });

    let speed_popover = gtk::Popover::new();
    prepare_track_popover(&speed_popover, PlayerPopoverKind::Speed);
    connect_popover_chrome_pin(&speed_popover, Rc::clone(&chrome));
    connect_popover_focus_return(&speed_popover, &speed_button);
    speed_button.set_popover(Some(&speed_popover));
    let speed_state = Rc::clone(&state);
    speed_popover.connect_show(move |popover| {
        populate_speed_popover(popover, Rc::clone(&speed_state));
    });

    let more_popover = gtk::Popover::new();
    prepare_track_popover(&more_popover, PlayerPopoverKind::More);
    connect_popover_chrome_pin(&more_popover, Rc::clone(&chrome));
    connect_popover_focus_return(&more_popover, &more_button);
    more_button.set_popover(Some(&more_popover));
    let more_parent = window.clone();
    let more_state = Rc::clone(&state);
    let more_toast = Rc::clone(&status_toast);
    // Keep the adaptive OscBar's collapsed set observable for its layout
    // contract and regression coverage. Command availability comes from the
    // canonical registry rather than this width-dependent list.
    let overflow_collapsed: Rc<RefCell<Vec<OscControlId>>> = Rc::new(RefCell::new(Vec::new()));
    let more_reach = PlayerCommandReach {
        play: play_button.clone(),
        screenshot: screenshot_button.clone(),
        fullscreen: fullscreen_button.clone(),
        chapters: chapters_button.clone(),
        window_bounds,
    };
    more_popover.connect_show(move |popover| {
        populate_command_popover(
            popover,
            &more_parent,
            Rc::clone(&more_state),
            Rc::clone(&more_toast),
            &more_reach,
            PlayerCommandSurface::More,
        );
    });

    let previous_state = Rc::clone(&state);
    previous_button.connect_clicked(move |_| {
        step_transport(&previous_state, -1);
    });

    let play_state = Rc::clone(&state);
    play_button.connect_clicked(move |_| {
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: play-button-activate");
        }
        toggle_play_pause(&play_state);
    });
    play_button.connect_has_focus_notify(|button| {
        if button.has_focus() && env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: outside-target=play-focused");
        }
    });

    let next_state = Rc::clone(&state);
    next_button.connect_clicked(move |_| {
        step_transport(&next_state, 1);
    });

    let chapters_panel = up_next_revealer.clone();
    let chapters_fade = side_panel_fade_revealer.clone();
    let chapters_toggle = chapters_button.clone();
    let chapters_peer = up_next_button.clone();
    let chapters_visible = Rc::clone(&side_panel_user_visible);
    let chapters_pinned = Rc::clone(&side_panel_pinned);
    let chapters_chrome = Rc::clone(&chrome);
    let chapters_mode = Rc::clone(&side_panel_mode);
    let chapters_manual_mode = Rc::clone(&side_panel_manual_mode);
    let chapters_tab_for_toggle = chapters_tab.clone();
    let up_next_tab_for_toggle = up_next_tab.clone();
    let chapters_snapshot_for_toggle = Rc::clone(&side_panel_snapshot);
    chapters_button.connect_clicked(move |_| {
        let already_showing_chapters =
            chapters_visible.get() && chapters_mode.get() == SidePanelMode::Chapters;
        let next_visible = !already_showing_chapters;
        if next_visible {
            chapters_manual_mode.set(true);
            chapters_mode.set(SidePanelMode::Chapters);
            chapters_snapshot_for_toggle.borrow_mut().has_media = false;
            update_side_panel_tab_state(
                &chapters_tab_for_toggle,
                &up_next_tab_for_toggle,
                SidePanelMode::Chapters,
            );
            chapters_peer.remove_css_class("is-selected");
        }
        set_side_panel_user_visible(
            &chapters_panel,
            &chapters_fade,
            &chapters_toggle,
            &chapters_visible,
            &chapters_pinned,
            &chapters_chrome,
            next_visible,
        );
    });

    let up_next_panel_rev = up_next_revealer.clone();
    let up_next_fade = side_panel_fade_revealer.clone();
    let up_next_toggle = up_next_button.clone();
    let up_next_peer = chapters_button.clone();
    let up_next_visible = Rc::clone(&side_panel_user_visible);
    let up_next_pinned = Rc::clone(&side_panel_pinned);
    let up_next_chrome = Rc::clone(&chrome);
    let up_next_mode = Rc::clone(&side_panel_mode);
    let up_next_manual_mode = Rc::clone(&side_panel_manual_mode);
    let up_next_chapters_tab = chapters_tab.clone();
    let up_next_self_tab = up_next_tab.clone();
    let up_next_snapshot_for_toggle = Rc::clone(&side_panel_snapshot);
    up_next_button.connect_clicked(move |_| {
        let already_showing_up_next =
            up_next_visible.get() && up_next_mode.get() == SidePanelMode::UpNext;
        let next_visible = !already_showing_up_next;
        if next_visible {
            up_next_manual_mode.set(true);
            up_next_mode.set(SidePanelMode::UpNext);
            up_next_snapshot_for_toggle.borrow_mut().has_media = false;
            update_side_panel_tab_state(
                &up_next_chapters_tab,
                &up_next_self_tab,
                SidePanelMode::UpNext,
            );
            up_next_peer.remove_css_class("is-selected");
        }
        set_side_panel_user_visible(
            &up_next_panel_rev,
            &up_next_fade,
            &up_next_toggle,
            &up_next_visible,
            &up_next_pinned,
            &up_next_chrome,
            next_visible,
        );
    });

    let screenshot_state = Rc::clone(&state);
    let screenshot_toast = Rc::clone(&status_toast);
    screenshot_button
        .connect_clicked(move |_| save_screenshot(&screenshot_state, &screenshot_toast, false));

    let media_info_parent = window.clone();
    let media_info_state = Rc::clone(&state);
    let media_info_toast = Rc::clone(&status_toast);
    media_info_button.connect_clicked(move |_| {
        open_media_info_window(
            &media_info_parent,
            &media_info_state,
            Rc::clone(&media_info_toast),
        );
    });

    let fullscreen_parent = window.clone();
    let fullscreen_state = Rc::clone(&state);
    fullscreen_button
        .connect_clicked(move |_| toggle_fullscreen(&fullscreen_parent, &fullscreen_state));

    let seek_state = Rc::clone(&state);
    seek.connect_change_value(move |_, _, value| {
        if !updating_seek.get() {
            seek_absolute(&seek_state, value);
        }

        glib::Propagation::Proceed
    });
    let seek_hover_preview = connect_seek_hover(&seek, Rc::clone(&state));

    let bar = OscBar::new();
    let jump_ahead = jump_ahead::JumpAheadControl::new(&state);
    jump_ahead.stand_clear_of(&up_next_revealer);

    Controls {
        subtitle_button,
        audio_button,
        speed_button,
        previous_button,
        play_button,
        next_button,
        chapters_button,
        up_next_button,
        media_info_box,
        media_thumb_overlay,
        media_thumb_picture,
        media_thumb_path: RefCell::new(None),
        media_title_label,
        media_meta_label,
        panel_divider,
        osc_bar: bar,
        screenshot_button,
        media_info_button,
        fullscreen_button,
        more_button,
        overflow_collapsed,
        timeline,
        seek,
        timeline_rail,
        elapsed_label,
        duration_label,
        trailing_time_mode,
        volume,
        status_toast,
        up_next_revealer,
        side_panel_fade_revealer,
        chapters_tab,
        up_next_tab,
        up_next_list,
        up_next,
        side_panel_stack,
        side_panel_user_visible,
        side_panel_pinned,
        side_panel_mode,
        side_panel_manual_mode,
        side_panel_snapshot,
        side_panel_actions: up_next_actions,
        chapter_detection,
        chapters_view_cache: RefCell::new(None),
        jump_ahead,
        side_panel_preview_frozen: Rc::new(Cell::new(false)),
        seek_hover_preview,
        thumbnail_sender,
        thumbnail_events: RefCell::new(thumbnail_receiver),
    }
}

pub(crate) fn osc_panel_toggle_button(icon_name: &str, label: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.set_has_frame(false);
    button.add_css_class("okp-control-button");
    button.add_css_class("okp-osc-panel-button");
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    content.set_valign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(14);
    let text = gtk::Label::new(Some(label));
    text.add_css_class("okp-osc-panel-button-label");
    content.append(&icon);
    content.append(&text);
    button.set_child(Some(&content));
    button
}

pub(crate) fn controls_bar(controls: &Controls) -> gtk::Overlay {
    // Video III two-row wide / three-row narrow adaptive OSC container.
    let bar = controls.osc_bar.clone();
    bar.set_collapsed_sink(Rc::clone(&controls.overflow_collapsed));
    bar.add_css_class("okp-controls");
    bar.set_halign(gtk::Align::Center);
    bar.set_valign(gtk::Align::End);
    bar.set_margin_start(14);
    bar.set_margin_end(14);
    bar.set_margin_bottom(16);

    bar.push_media_info(&controls.media_info_box);
    bar.push(&controls.play_button, OscControlId::Play);
    bar.push(&controls.previous_button, OscControlId::Previous);
    bar.push(&controls.next_button, OscControlId::Next);
    bar.push(&controls.elapsed_label, OscControlId::Elapsed);
    bar.push(&controls.timeline, OscControlId::Timeline);
    bar.push(&controls.duration_label, OscControlId::Duration);
    bar.push(controls.volume.widget(), OscControlId::Volume);
    bar.push(&controls.speed_button, OscControlId::Speed);
    bar.push(&controls.subtitle_button, OscControlId::Subtitles);
    bar.push(&controls.audio_button, OscControlId::Audio);
    bar.push_panel_divider(&controls.panel_divider);
    bar.push(&controls.chapters_button, OscControlId::Chapters);
    bar.push_up_next(&controls.up_next_button);
    bar.push(&controls.screenshot_button, OscControlId::Screenshot);
    bar.push_media_info_button(&controls.media_info_button);
    bar.push(&controls.fullscreen_button, OscControlId::Fullscreen);
    bar.push(&controls.more_button, OscControlId::Overflow);

    let scrim = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    scrim.add_css_class("okp-bottom-scrim");
    scrim.set_halign(gtk::Align::Fill);
    scrim.set_valign(gtk::Align::End);
    scrim.set_height_request(156);
    scrim.set_can_target(false);

    let chrome = gtk::Overlay::new();
    chrome.add_css_class("okp-bottom-chrome");
    chrome.set_halign(gtk::Align::Fill);
    chrome.set_valign(gtk::Align::End);
    chrome.set_child(Some(&scrim));
    chrome.add_overlay(&bar);
    chrome
}

/// Lay the timeline hover card over the whole window. Inside the bottom chrome, which is shorter
/// than the card with a frame, it was pushed down over the timeline it describes.
pub(crate) fn attach_seek_preview(window_overlay: &gtk::Overlay, controls: &Controls) {
    window_overlay.add_overlay(controls.seek_hover_preview.widget());
}

pub(crate) fn connect_chrome_activity(overlay: &gtk::Overlay, chrome: Rc<ChromeVisibility>) {
    let activity = Rc::new(Cell::new(
        okp_core::osc_visibility::PointerActivity::default(),
    ));
    let motion = gtk::EventControllerMotion::new();
    // Capture: a slider that claims its drag must not hide the movement from the chrome.
    motion.set_propagation_phase(gtk::PropagationPhase::Capture);
    let moved = Rc::clone(&activity);
    let moved_chrome = Rc::clone(&chrome);
    motion.connect_motion(move |motion, x, y| {
        let button_held = motion.current_event_state().intersects(POINTER_BUTTONS);
        let mut pointer = moved.get();
        let is_activity = pointer.moved(x, y, button_held);
        moved.set(pointer);
        if is_activity {
            moved_chrome.show_for_activity();
        }
    });
    // Coming into the window may be the only event of a short movement.
    let entered = Rc::clone(&activity);
    let entered_chrome = Rc::clone(&chrome);
    motion.connect_enter(move |_, x, y| {
        let mut pointer = entered.get();
        pointer.moved(x, y, false);
        entered.set(pointer);
        entered_chrome.show_for_activity();
    });
    motion.connect_leave(move |_| {
        let mut pointer = activity.get();
        pointer.left();
        activity.set(pointer);
    });
    overlay.add_controller(motion);

    // Use that sends no motion. A finger always counts; a click or the wheel keeps
    // shown controls up, but does not bring hidden ones back.
    let input = gtk::EventControllerLegacy::new();
    input.set_propagation_phase(gtk::PropagationPhase::Capture);
    input.connect_event(move |_, event| {
        let in_use = match event.event_type() {
            gdk::EventType::TouchBegin | gdk::EventType::TouchUpdate => true,
            gdk::EventType::ButtonPress | gdk::EventType::Scroll => chrome.is_revealed(),
            _ => false,
        };
        if in_use {
            chrome.show_for_activity();
        }
        glib::Propagation::Proceed
    });
    overlay.add_controller(input);
}

pub(crate) fn connect_popover_chrome_pin(popover: &gtk::Popover, chrome: Rc<ChromeVisibility>) {
    let show_chrome = Rc::clone(&chrome);
    popover.connect_show(move |_| {
        show_chrome.pin();
    });

    popover.connect_closed(move |_| {
        chrome.unpin();
    });
}

pub(crate) fn sync_popover_theme(popover: &gtk::Popover) {
    // A menu opened over the picture belongs to the dark chrome there, whatever the palette.
    let over_video = std::iter::successors(popover.parent(), gtk::Widget::parent)
        .find(|widget| widget.has_css_class("okp-root"))
        .is_some_and(|root| root.has_css_class("has-video-scrim"));
    if over_video || idle_theme_is_dark() {
        popover.add_css_class("is-dark");
        popover.remove_css_class("is-light");
    } else {
        popover.add_css_class("is-light");
        popover.remove_css_class("is-dark");
    }
}

pub(crate) fn prepare_track_popover(popover: &gtk::Popover, kind: PlayerPopoverKind) {
    popover.add_css_class("okp-track-popover");
    sync_popover_theme(popover);
    let theme_popover = popover.clone();
    popover.connect_map(move |_| sync_popover_theme(&theme_popover));
    popover.add_css_class(kind.css_class());
    popover.set_has_arrow(false);
    popover.set_position(gtk::PositionType::Top);
}

pub(crate) fn connect_popover_focus_return(popover: &gtk::Popover, source: &gtk::MenuButton) {
    let source = source.clone();
    popover.connect_closed(move |_| {
        source.grab_focus();
    });
}

pub(crate) fn side_panel_segment_button(label: &str, selected: bool) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.add_css_class("okp-side-panel-tab");
    button.set_has_frame(false);
    if selected {
        button.add_css_class("is-selected");
    }
    button
}

pub(crate) fn update_side_panel_tab_state(
    chapters_tab: &gtk::Button,
    up_next_tab: &gtk::Button,
    mode: SidePanelMode,
) {
    match mode {
        SidePanelMode::Chapters => {
            chapters_tab.add_css_class("is-selected");
            up_next_tab.remove_css_class("is-selected");
        }
        SidePanelMode::UpNext => {
            up_next_tab.add_css_class("is-selected");
            chapters_tab.remove_css_class("is-selected");
        }
    }
}

pub(crate) fn set_side_panel_user_visible(
    revealer: &gtk::Revealer,
    fade_revealer: &gtk::Revealer,
    toggle: &gtk::Button,
    user_visible: &Rc<Cell<bool>>,
    pinned: &Rc<Cell<bool>>,
    chrome: &ChromeVisibility,
    visible: bool,
) {
    user_visible.set(visible);
    // Both nested revealers remain mapped while their transitions settle. Sensitivity is
    // inherited by descendants, so the visually closed panel cannot leave one of its child
    // controls above an unrelated History action in GTK's pointer target tree.
    revealer.set_sensitive(visible);
    revealer.set_can_target(visible);
    fade_revealer.set_sensitive(visible);
    fade_revealer.set_can_target(visible);
    fade_revealer.set_reveal_child(visible);
    revealer.set_reveal_child(visible);

    if visible {
        toggle.add_css_class("is-selected");
        if pinned.get() {
            chrome.show_persistently();
        } else {
            chrome.pin();
            pinned.set(true);
        }
    } else {
        toggle.remove_css_class("is-selected");
        if pinned.replace(false) {
            chrome.unpin();
        }
    }
}

/// Name the Previous and Next buttons after what they step through, and disable them when
/// there is nothing to step to.
pub(crate) fn sync_transport_buttons(
    previous: &gtk::Button,
    next: &gtk::Button,
    steps: [Option<chapter_math::TransportStep>; 2],
) {
    let [back, forward] = steps;
    for (button, step, item, chapter) in [
        (previous, back, "Previous item", "Previous chapter"),
        (next, forward, "Next item", "Next chapter"),
    ] {
        let tip = match step {
            Some(chapter_math::TransportStep::Item) => item,
            Some(chapter_math::TransportStep::Chapter) | None => chapter,
        };
        button.set_sensitive(step.is_some());
        if button.tooltip_text().as_deref() != Some(tip) {
            button.set_tooltip_text(Some(tip));
        }
    }
}

pub(crate) fn update_fullscreen_button(button: &gtk::Button, is_fullscreen: bool) {
    if is_fullscreen {
        button.set_icon_name("okp-view-restore-symbolic");
        button.set_tooltip_text(Some("Exit Fullscreen (F / Esc)"));
        button.add_css_class("is-selected");
    } else {
        button.set_icon_name("okp-view-fullscreen-symbolic");
        button.set_tooltip_text(Some("Enter Fullscreen (F)"));
        button.remove_css_class("is-selected");
    }
}

pub(crate) fn connect_seek_hover(
    seek: &gtk::Scale,
    state: Rc<RefCell<PlayerState>>,
) -> Rc<SeekHoverPreview> {
    let preview = Rc::new(SeekHoverPreview::new());
    let motion = gtk::EventControllerMotion::new();

    motion.connect_enter(move |_, _, _| {
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: seek-hover=entered");
        }
    });

    let motion_seek = seek.clone();
    let motion_state = Rc::clone(&state);
    let motion_preview = Rc::clone(&preview);
    motion.connect_motion(move |_, x, _| {
        let width = f64::from(motion_seek.width().max(1));
        let view = seek_hover_view(&motion_state.borrow(), x / width, &motion_preview);
        if !view.visible {
            motion_preview.hide();
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                eprintln!("interaction: seek-hover=unavailable");
            }
            return;
        }
        motion_preview.show(
            &motion_seek,
            x,
            &view.time_label,
            view.chapter_title.as_deref(),
            view.thumbnail_key,
        );
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: seek-hover=shown");
        }
    });

    let leave_preview = Rc::clone(&preview);
    motion.connect_leave(move |_| {
        leave_preview.hide();
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: seek-hover=left");
        }
    });

    seek.add_controller(motion);
    // The controls also hide under a resting pointer; the card goes with them.
    let hidden_preview = Rc::clone(&preview);
    seek.connect_state_flags_changed(move |seek, _| {
        if !seek.is_sensitive() {
            hidden_preview.hide();
        }
    });
    preview
}

fn seek_hover_view(
    state: &PlayerState,
    fraction: f64,
    preview: &SeekHoverPreview,
) -> SeekPreviewView {
    preview.sync_frames(seek_hover_source(state));
    let duration = state
        .mpv
        .as_ref()
        .and_then(|mpv| mpv.observed_playback_state().duration);
    seek_hover_projection(state, duration, fraction, &preview.worker)
}

/// The tooltip contents at `fraction` of `duration` for the source `worker`
/// already follows.
pub(crate) fn seek_hover_projection<F: Send + 'static>(
    state: &PlayerState,
    duration: Option<f64>,
    fraction: f64,
    worker: &SessionPreviewWorker<F>,
) -> SeekPreviewView {
    use okp_core::seek_preview::PreviewChapter;

    let has_frames = seek_hover_source(state).is_some();
    let chapters: Vec<_> = state
        .chapters_snapshot
        .iter()
        .enumerate()
        .map(|(index, chapter)| PreviewChapter {
            index,
            time: chapter.time,
            title: chapter.title.as_deref(),
        })
        .collect();
    SeekPreviewView::project_hover(
        has_loaded_media_state(state),
        has_frames,
        duration,
        &chapters,
        fraction,
        worker,
    )
}

/// Where hover frames come from: the playing file (a cached replay included), else the
/// YouTube storyboard of the current stream (#1441), else nowhere — a timecode-only
/// tooltip. The Private Session flag is part of a storyboard source, so toggling it
/// drops every cached cell.
pub(crate) fn seek_hover_source(
    state: &PlayerState,
) -> Option<okp_core::seek_preview::PreviewSource> {
    use okp_core::seek_preview::PreviewSource;

    // A video replayed from the replay cache keeps its page URL but plays from disk, with no
    // resolver run to bring a storyboard: its frames are in the saved file.
    if let Some(path) = state
        .current_file
        .as_deref()
        .or(state.replay_engine_path.as_deref())
    {
        return Some(PreviewSource::Local(path.to_owned()));
    }
    state
        .storyboard_timeline
        .as_ref()
        .map(|timeline| PreviewSource::Storyboard {
            timeline: Arc::clone(timeline),
            private: state.private_session,
        })
}

/// Visual smoke hook: pop the seek hover tooltip over the timeline with a
/// representative timecode and chapter and no thumbnail — the deliberate
/// timecode-only fallback the tooltip shows for a stream, a not-yet-generated frame,
/// or an unavailable source. Presentational only; production code never calls this.
/// The pop is deferred so the seek scale has a real allocation to anchor against.
pub(crate) fn open_seek_preview(controls: &Controls) {
    let seek = controls.seek.clone();
    let preview = Rc::clone(&controls.seek_hover_preview);
    glib::timeout_add_local_once(Duration::from_millis(300), move || {
        let width = f64::from(seek.width().max(1));
        preview.show(
            &seek,
            width / 2.0,
            "15:33",
            Some("The Long Walk Home"),
            None,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{
        AppStylesheet, descendants_with_class, find_descendant, on_gtk_thread, settle_main_loop,
        test_application,
    };

    /// The production controls over a picture, in a mapped window that listens for clicks.
    fn player_with_controls() -> (
        gtk::ApplicationWindow,
        gtk::Overlay,
        Controls,
        Rc<ChromeVisibility>,
    ) {
        let window = gtk::ApplicationWindow::builder()
            .application(&test_application())
            .default_width(1100)
            .default_height(600)
            .build();
        let state = Rc::new(RefCell::new(PlayerState::default()));
        let toast = Rc::new(StatusToast::new());
        let chrome = Rc::new(ChromeVisibility::new());
        let bounds = Rc::new(RefCell::new(None));
        let controls = build_controls(
            &window,
            Rc::clone(&bounds),
            Rc::clone(&state),
            Rc::new(Cell::new(false)),
            Rc::new(Cell::new(false)),
            Rc::clone(&toast),
            Rc::clone(&chrome),
        );
        let player = gtk::Overlay::new();
        player.set_child(Some(&gtk::DrawingArea::new()));
        player.add_overlay(&controls_bar(&controls));
        let reach = PlayerCommandReach {
            play: controls.play_button.clone(),
            screenshot: controls.screenshot_button.clone(),
            fullscreen: controls.fullscreen_button.clone(),
            chapters: controls.chapters_button.clone(),
            window_bounds: bounds,
        };
        connect_player_context_menu(&player, &window, state, toast, Rc::clone(&chrome), reach);
        window.set_child(Some(&player));
        window.present();
        settle_main_loop(40);
        (window, player, controls, chrome)
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn volume_pointer_sample_waits_for_thumb_allocation_on_a_busy_main_loop() {
        on_gtk_thread(|| {
            let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
            let window = gtk::Window::builder()
                .default_width(200)
                .child(&scale)
                .build();
            window.present();
            settle_main_loop(10);

            let slider = range_slider(&scale).expect("the scale has a thumb");
            let old_x = slider.compute_bounds(&scale).unwrap().x();
            let sampled = Rc::new(Cell::new(None));
            let result = Rc::clone(&sampled);
            let sample_scale = scale.clone();
            let sample_slider = slider.clone();
            after_volume_pointer_layout(&scale, move || {
                result.set(Some(
                    sample_slider.compute_bounds(&sample_scale).unwrap().x(),
                ));
            });
            scale.set_value(100.0);
            assert_eq!(slider.compute_bounds(&scale).unwrap().x(), old_x);

            // Simulate time spent handling events before GTK can dispatch its frame.
            // When GLib resumes, the old default-priority timeout is already due.
            std::thread::sleep(Duration::from_millis(100));
            settle_main_loop(20);
            let laid_out_x = slider.compute_bounds(&scale).unwrap().x();
            window.destroy();
            assert!(
                laid_out_x > old_x,
                "GTK moved the actual thumb during layout"
            );
            assert_eq!(
                sampled.get(),
                Some(laid_out_x),
                "sampled the old GTK allocation"
            );
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn volume_and_audio_tracks_do_not_look_or_read_alike() {
        on_gtk_thread(|| {
            let _css = AppStylesheet::install();
            let (window, _, controls, _) = player_with_controls();
            let volume = find_descendant::<gtk::Image>(controls.volume.widget().upcast_ref())
                .and_then(|icon| icon.icon_name())
                .expect("the volume control shows a named icon");
            assert!(volume.starts_with("okp-audio-volume-"), "{volume}");

            let tracks = controls.audio_button.upcast_ref::<gtk::Widget>();
            assert_eq!(
                tracks.tooltip_text().as_deref(),
                Some("Audio tracks / output")
            );
            assert!(
                find_descendant::<gtk::DrawingArea>(tracks).is_some()
                    && find_descendant::<gtk::Image>(tracks).is_none(),
                "the audio tracks button draws its own note, not a second speaker"
            );
            for (name, control) in [
                ("volume", controls.volume.scale.upcast_ref::<gtk::Widget>()),
                ("audio tracks", tracks),
            ] {
                assert!(
                    gtk::test_accessible_has_property(control, gtk::AccessibleProperty::Label),
                    "a screen reader has no name for {name}"
                );
            }
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_three_dots_open_the_command_menu() {
        on_gtk_thread(|| {
            let _css = AppStylesheet::install();
            let (window, _, controls, _) = player_with_controls();
            controls.more_button.popup();
            settle_main_loop(10);
            let menu = controls.more_button.popover().expect("the menu");
            assert!(!descendants_with_class(menu.upcast_ref(), "okp-command-row").is_empty());
            controls.more_button.popdown();
            settle_main_loop(20);
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_right_click_opens_the_player_menu_over_the_picture_but_not_over_the_controls() {
        on_gtk_thread(|| {
            let _css = AppStylesheet::install();
            let (window, player, controls, chrome) = player_with_controls();

            let controllers = player.observe_controllers();
            let right_click = (0..controllers.n_items())
                .filter_map(|index| controllers.item(index).and_downcast::<gtk::GestureClick>())
                .find(|click| click.button() == gdk::BUTTON_SECONDARY)
                .expect("the player listens for a right click");
            let opens_menu = |x: f64, y: f64| {
                right_click.emit_by_name::<()>("pressed", &[&1_i32, &x, &y]);
                let menus: Vec<_> = descendants_with_class(
                    player.upcast_ref(),
                    PlayerPopoverKind::AdvancedCommands.css_class(),
                )
                .into_iter()
                .filter_map(|menu| menu.downcast::<gtk::Popover>().ok())
                .filter(|menu| menu.parent().as_ref() == Some(player.upcast_ref()))
                .collect();
                assert_eq!(
                    chrome.pin_count.get(),
                    menus.len() as u32,
                    "the controls stay for as long as the menu is open"
                );
                for menu in &menus {
                    menu.popdown();
                }
                settle_main_loop(30);
                !menus.is_empty()
            };

            assert!(opens_menu(550.0, 150.0), "over the picture");
            for (name, control) in [
                ("play", controls.play_button.upcast_ref::<gtk::Widget>()),
                ("elapsed time", controls.elapsed_label.upcast_ref()),
                ("total time", controls.duration_label.upcast_ref()),
                ("timeline", controls.timeline.upcast_ref()),
                ("volume", controls.volume.widget().upcast_ref()),
            ] {
                let area = control.compute_bounds(&player).expect("a laid out control");
                assert!(area.width() > 0.0 && area.height() > 0.0, "{name} is shown");
                assert!(
                    !opens_menu(
                        f64::from(area.x() + area.width() / 2.0),
                        f64::from(area.y() + area.height() / 2.0),
                    ),
                    "a right click on {name} opened the player menu"
                );
            }
            assert!(opens_menu(550.0, 150.0), "and over the picture again");

            let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
            panel.add_css_class("okp-up-next-panel");
            let edge = gtk::Box::new(gtk::Orientation::Vertical, 0);
            edge.add_css_class("okp-resize-handle");
            let others: [gtk::Widget; 9] = [
                panel.upcast(),
                edge.upcast(),
                gtk::Entry::new().upcast(),
                gtk::TextView::new().upcast(),
                gtk::SpinButton::with_range(0.0, 1.0, 1.0).upcast(),
                gtk::DropDown::from_strings(&["one"]).upcast(),
                gtk::Switch::new().upcast(),
                gtk::ListBoxRow::new().upcast(),
                gtk::Scrollbar::new(gtk::Orientation::Vertical, gtk::Adjustment::NONE).upcast(),
            ];
            for widget in others {
                player.add_overlay(&widget);
                assert!(
                    player_context_menu_target_is_interactive(&player, &widget),
                    "{widget:?} keeps its own clicks"
                );
            }
            window.destroy();
        });
    }
}
