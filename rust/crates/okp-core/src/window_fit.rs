//! Pure geometry for sizing a player window to loaded video. This ports
//! `src/OkPlayer.Core/WindowFit.cs`; the C# suite in
//! `tests/OkPlayer.Tests/WindowFitTests.cs` is the executable compatibility spec.

/// Keep a small desktop margin around videos that need to be scaled down.
/// This matches the Windows player's existing fit-to-video behavior.
pub const WORK_AREA_FILL: f64 = 0.94;

/// Reserve the canonical custom titlebar band in addition to the desktop edge
/// margin. The titlebar overlays the video, but keeping its full logical height
/// inside the fit budget prevents the caption controls from settling against or
/// beyond a monitor edge.
pub const PLAYER_CHROME_RESERVE: i32 = 42;

/// Canonical compact-player shorter edge from the compact-modes handoff.
pub const COMPACT_DEFAULT_SHORT_EDGE: i32 = 270;

/// Smallest compact-player shorter edge that still leaves the transport usable.
pub const COMPACT_MIN_SHORT_EDGE: i32 = 160;

/// Canonical desktop inset for a compact-player corner rest.
pub const COMPACT_SNAP_INSET: i32 = 16;

/// Maximum release distance on each axis that settles into a corner rest.
pub const COMPACT_SNAP_THRESHOLD: i32 = 48;

/// A logical client size requested from the platform windowing API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowSize {
    pub width: i32,
    pub height: i32,
}

/// A logical point in the desktop coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPoint {
    pub x: i32,
    pub y: i32,
}

/// A monitor work area in logical desktop coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// The one-time logical size and preferred desktop position for a loaded video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPlacement {
    pub size: WindowSize,
    pub position: WindowPoint,
}

/// Resolve a monitor-local fit area from optional size-only compositor bounds.
///
/// `GdkToplevelSize` deliberately exposes only the largest usable width and
/// height, not which monitor edge owns a panel or dock. When those dimensions
/// are smaller than the monitor, use the intersection of every possible
/// placement of that rectangle inside the monitor. The result is conservative,
/// but it cannot overlap a reserved top, bottom, left, or right edge merely
/// because the shell guessed the missing origin. If no bounds were published,
/// the monitor geometry is the only available fallback.
pub fn monitor_fit_work_area(
    monitor_geometry: WindowRect,
    reported_bounds: Option<WindowSize>,
) -> Option<WindowRect> {
    if monitor_geometry.width <= 0 || monitor_geometry.height <= 0 {
        return None;
    }

    let Some(bounds) = reported_bounds.filter(|bounds| bounds.width > 0 && bounds.height > 0)
    else {
        return Some(monitor_geometry);
    };
    let (x, width) =
        conservative_bounds_axis(monitor_geometry.x, monitor_geometry.width, bounds.width);
    let (y, height) =
        conservative_bounds_axis(monitor_geometry.y, monitor_geometry.height, bounds.height);
    Some(WindowRect {
        x,
        y,
        width,
        height,
    })
}

fn conservative_bounds_axis(origin: i32, monitor_length: i32, bounds_length: i32) -> (i32, i32) {
    let bounds_length = bounds_length.clamp(1, monitor_length);
    let total_reserved = monitor_length - bounds_length;
    let guaranteed_length = bounds_length - total_reserved;

    // A reported bound smaller than half the monitor has no non-empty interval
    // common to every possible origin. Treat that implausible value as
    // unusable instead of collapsing the player to a sliver.
    if guaranteed_length <= 0 {
        return (origin, monitor_length);
    }

    (origin.saturating_add(total_reserved), guaranteed_length)
}

/// Predictable contract for the explicit "Fit window to media" command.
///
/// Automatic source-load fitting never exits a user-selected window state.
/// The explicit command is different: choosing it authorizes the shell to
/// restore a normal window first, then run the same monitor-aware fit
/// transaction. Playback and media loading are intentionally absent from this
/// plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplicitWindowFitAction {
    Disabled,
    FitWindowed,
    RestoreWindowedAndFit,
}

pub const fn explicit_window_fit_action(
    has_media_geometry: bool,
    fullscreen: bool,
    maximized: bool,
) -> ExplicitWindowFitAction {
    if !has_media_geometry {
        ExplicitWindowFitAction::Disabled
    } else if fullscreen || maximized {
        ExplicitWindowFitAction::RestoreWindowedAndFit
    } else {
        ExplicitWindowFitAction::FitWindowed
    }
}

/// Size a compact video window from the real display aspect, keeping the
/// shorter edge fixed and letting the longer edge follow the source.
pub fn compact_size_for_video(
    video_width: i32,
    video_height: i32,
    short_edge: i32,
) -> Option<WindowSize> {
    if video_width <= 0 || video_height <= 0 || short_edge <= 0 {
        return None;
    }

    let scale = if video_width >= video_height {
        f64::from(short_edge) / f64::from(video_height)
    } else {
        f64::from(short_edge) / f64::from(video_width)
    };
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }

    Some(WindowSize {
        width: (f64::from(video_width) * scale).round_ties_even().max(1.0) as i32,
        height: (f64::from(video_height) * scale).round_ties_even().max(1.0) as i32,
    })
}

/// Size a compact window on the current display. During resize, the axis
/// moved farther leads. A display too small for the source's floor takes
/// precedence, while the source aspect still holds.
pub fn constrain_compact_size(
    video: WindowSize,
    maximum: WindowSize,
    resize: Option<(WindowSize, WindowSize)>,
) -> Option<WindowSize> {
    if video.width <= 0 || video.height <= 0 || maximum.width <= 0 || maximum.height <= 0 {
        return None;
    }
    let width = f64::from(video.width);
    let height = f64::from(video.height);
    let desired = match resize {
        Some((proposed, current))
            if proposed.height.abs_diff(current.height)
                > proposed.width.abs_diff(current.width) =>
        {
            f64::from(proposed.height) / height
        }
        Some((proposed, _)) => f64::from(proposed.width) / width,
        None => f64::from(COMPACT_DEFAULT_SHORT_EDGE) / width.min(height),
    };
    let floor = f64::from(COMPACT_MIN_SHORT_EDGE) / width.min(height);
    let ceiling = (f64::from(maximum.width) / width).min(f64::from(maximum.height) / height);
    let scale = desired.max(floor).min(ceiling);
    Some(WindowSize {
        width: (width * scale).round_ties_even().max(1.0) as i32,
        height: (height * scale).round_ties_even().max(1.0) as i32,
    })
}

/// Recover a saved frame on its display, or keep it entirely visible on the
/// replacement work area if the display configuration has changed.
pub fn restore_window_frame(frame: WindowRect, work_area: WindowRect) -> Option<WindowRect> {
    if frame.width <= 0 || frame.height <= 0 || work_area.width <= 0 || work_area.height <= 0 {
        return None;
    }
    let width = frame.width.min(work_area.width);
    let height = frame.height.min(work_area.height);
    Some(WindowRect {
        x: frame.x.clamp(
            work_area.x,
            work_area
                .x
                .saturating_add(work_area.width.saturating_sub(width)),
        ),
        y: frame.y.clamp(
            work_area.y,
            work_area
                .y
                .saturating_add(work_area.height.saturating_sub(height)),
        ),
        width,
        height,
    })
}

/// Settle a compact window into the nearest work-area corner when the release
/// position is within the configured threshold on both axes.
pub fn compact_corner_snap(
    position: WindowPoint,
    size: WindowSize,
    work_area: WindowRect,
    inset: i32,
    threshold: i32,
) -> Option<WindowPoint> {
    if size.width <= 0
        || size.height <= 0
        || work_area.width <= 0
        || work_area.height <= 0
        || inset < 0
        || threshold < 0
    {
        return None;
    }
    let left = work_area.x.saturating_add(inset);
    let top = work_area.y.saturating_add(inset);
    let right = i64::from(work_area.x)
        .saturating_add(i64::from(work_area.width))
        .saturating_sub(i64::from(size.width))
        .saturating_sub(i64::from(inset))
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let bottom = i64::from(work_area.y)
        .saturating_add(i64::from(work_area.height))
        .saturating_sub(i64::from(size.height))
        .saturating_sub(i64::from(inset))
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let corners = [
        WindowPoint { x: left, y: top },
        WindowPoint { x: right, y: top },
        WindowPoint { x: left, y: bottom },
        WindowPoint {
            x: right,
            y: bottom,
        },
    ];
    corners
        .into_iter()
        .filter(|corner| {
            i64::from(position.x).abs_diff(i64::from(corner.x)) <= threshold as u64
                && i64::from(position.y).abs_diff(i64::from(corner.y)) <= threshold as u64
        })
        .min_by_key(|corner| {
            i64::from(position.x).abs_diff(i64::from(corner.x)).pow(2)
                + i64::from(position.y).abs_diff(i64::from(corner.y)).pow(2)
        })
}

/// What a return to idle should do with a remembered pre-playback geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleRestore {
    /// No reading is held.
    Nothing,
    /// The user chose this window state after the fit; drop the reading.
    Forget,
    /// Compact mode has not auto-exited yet; keep the reading and try again.
    Wait,
    /// Give the window its pre-playback shape back.
    Restore,
}

/// The idle geometry a playback session borrowed the window from.
///
/// Fitting to media is a feature, but the shape it chooses belongs to that
/// media. When playback ends the window is idle again and must go back to the
/// size the user had before it opened, or the idle surface inherits a shape
/// chosen for something that is no longer on screen.
///
/// Only the *first* fit of a session records anything, so a portrait file
/// followed by a landscape file still returns to the one geometry the user
/// chose instead of accumulating each fit's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrePlaybackGeometry {
    remembered: Option<WindowSize>,
}

impl PrePlaybackGeometry {
    /// Record the geometry the window is about to lose to a media fit.
    ///
    /// Returns whether this call is the one that took the reading, which is the
    /// fact a diagnostic wants to report.
    pub fn observe_fit(&mut self, before_fit: WindowSize) -> bool {
        if self.remembered.is_some() || before_fit.width <= 0 || before_fit.height <= 0 {
            return false;
        }
        self.remembered = Some(before_fit);
        true
    }

    /// The geometry a return to idle should restore, consumed once.
    ///
    /// Nothing is restored when no fit ever ran - a session that never resized
    /// the window has no idle geometry to give back, and inventing one would
    /// move a window the user placed themselves.
    pub fn take_for_idle(&mut self) -> Option<WindowSize> {
        self.remembered.take()
    }

    /// Whether a restore is pending, without consuming it.
    pub const fn is_pending(&self) -> bool {
        self.remembered.is_some()
    }

    /// What a return to idle should do with the reading it is holding.
    ///
    /// Compact mode is not the user choosing a shape after the fit: when media
    /// closes, compact mode exits on its own and puts back the window state it
    /// captured — which, for media that resized the window, is the fitted shape.
    /// Forgetting the reading there hands the idle surface the media's geometry
    /// by a second route, so the restore waits for the auto-exit instead.
    pub const fn idle_restore(
        &self,
        fullscreen: bool,
        maximized: bool,
        compact: bool,
    ) -> IdleRestore {
        if !self.is_pending() {
            return IdleRestore::Nothing;
        }
        if fullscreen || maximized {
            return IdleRestore::Forget;
        }
        if compact {
            return IdleRestore::Wait;
        }
        IdleRestore::Restore
    }

    /// Drop the reading without restoring it.
    ///
    /// A window that is fullscreen, maximized or in compact mode when playback
    /// ends is in a state the user chose after the fit; putting the fitted
    /// window's predecessor back underneath it would resize a surface the user
    /// is looking at.
    pub fn forget(&mut self) {
        self.remembered = None;
    }
}

/// One source generation waiting for its one-time initial window fit.
///
/// Shells feed dimensions from event payloads, then consume the request for one
/// bounded initial-fit transaction. Keeping the one-shot state here prevents
/// duplicate reconfigure events from turning window sizing into a shell-owned
/// state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitialFitRequest {
    pub source_generation: u64,
    pub video: WindowSize,
}

/// Portable lifecycle for the one-time fit attached to each media generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InitialFitState {
    source_generation: Option<u64>,
    video: Option<WindowSize>,
    consumed: bool,
}

impl InitialFitState {
    /// Start waiting for dimensions from a newly loaded source.
    pub fn begin_source(&mut self, source_generation: u64) {
        self.source_generation = Some(source_generation);
        self.video = None;
        self.consumed = false;
    }

    /// Record the first valid dimension payload for the current source.
    pub fn observe_dimensions(
        &mut self,
        source_generation: u64,
        video_width: i32,
        video_height: i32,
    ) -> bool {
        if self.source_generation != Some(source_generation)
            || self.consumed
            || self.video.is_some()
            || video_width <= 0
            || video_height <= 0
        {
            return false;
        }
        self.video = Some(WindowSize {
            width: video_width,
            height: video_height,
        });
        true
    }

    /// Record the current source's latest valid dimensions while its fit is
    /// still owed. A size reported before the source settles (a rotated video
    /// read before its rotation is known) is replaced by the settled one, so the
    /// fit a shell takes matches the size it has seen. Once taken, later sizes
    /// never become a fit.
    pub fn observe_latest_dimensions(
        &mut self,
        source_generation: u64,
        video_width: i32,
        video_height: i32,
    ) -> bool {
        if self.source_generation != Some(source_generation)
            || self.consumed
            || video_width <= 0
            || video_height <= 0
        {
            return false;
        }
        let video = WindowSize {
            width: video_width,
            height: video_height,
        };
        let changed = self.video != Some(video);
        self.video = Some(video);
        changed
    }

    /// Whether a valid fit is ready without consuming it.
    pub fn is_ready(&self, source_generation: u64) -> bool {
        self.source_generation == Some(source_generation) && self.video.is_some() && !self.consumed
    }

    /// Consume the fit once for the current source generation.
    pub fn take(&mut self, source_generation: u64) -> Option<InitialFitRequest> {
        if !self.is_ready(source_generation) {
            return None;
        }
        self.consumed = true;
        Some(InitialFitRequest {
            source_generation,
            video: self.video?,
        })
    }
}

/// Fit physical video pixels into a logical monitor work area.
///
/// `monitor_scale` maps logical/application pixels to physical device pixels.
/// The result never exceeds the video's natural physical size, uses one scale
/// for both axes, reserves the Windows-compatible 6% edge budget plus the
/// canonical player chrome band, and is centered inside the work area.
pub fn fit_physical_video_to_work_area(
    video_width: i32,
    video_height: i32,
    monitor_scale: f64,
    work_area: WindowRect,
) -> Option<WindowPlacement> {
    if video_width <= 0
        || video_height <= 0
        || !monitor_scale.is_finite()
        || monitor_scale <= 0.0
        || work_area.width <= 0
        || work_area.height <= 0
    {
        return None;
    }

    let budget = work_area_budget(work_area.width, work_area.height)?;
    let scale = (1.0 / monitor_scale)
        .min(f64::from(budget.width) / f64::from(video_width))
        .min(f64::from(budget.height) / f64::from(video_height));
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }

    let size = WindowSize {
        // Floor rather than round: a half logical pixel becomes a real device
        // pixel at HiDPI scale, so rounding up can cross either the work area
        // or the video's natural physical size.
        width: (f64::from(video_width) * scale).floor().max(1.0) as i32,
        height: (f64::from(video_height) * scale).floor().max(1.0) as i32,
    };
    Some(WindowPlacement {
        size,
        position: centered_position(size, work_area),
    })
}

/// Which axes of a fit the desktop does not keep on `monitor` by itself: `(horizontal, vertical)`.
///
/// On Wayland a window grows right and down from its corner, and only the compositor can move
/// it. A compositor pushes a grown window back from the edge of the whole desktop, but it may let
/// it run over the edge between two monitors (Mutter does). So only an axis on which the desktop
/// continues past this monitor needs the room measured.
pub fn fit_axes_open_to_another_monitor(monitor: WindowRect, desktop: WindowRect) -> (bool, bool) {
    let end = |origin: i32, length: i32| i64::from(origin) + i64::from(length);
    (
        end(desktop.x, desktop.width) > end(monitor.x, monitor.width),
        end(desktop.y, desktop.height) > end(monitor.y, monitor.height),
    )
}

/// Shrink a fitted size to the room between the window's fixed corner and the monitor's far edges.
///
/// `shift` is how far a rectangle of the `wanted` size at that corner has to move to be inside the
/// monitor: negative when it would run over the right or bottom edge. Only `open_axes` (see
/// [`fit_axes_open_to_another_monitor`]) are limited. The aspect is kept, and a window the viewer
/// left partly outside is never made smaller than it already is on that account.
pub fn fit_from_fixed_corner(
    wanted: WindowSize,
    current: WindowSize,
    shift: WindowPoint,
    open_axes: (bool, bool),
) -> WindowSize {
    let available = |open: bool, wanted: i32, current: i32, shift: i32| {
        if open {
            wanted
                .saturating_add(shift.min(0))
                .max(current.min(wanted))
                .max(1)
        } else {
            wanted
        }
    };
    let width = available(open_axes.0, wanted.width, current.width, shift.x);
    let height = available(open_axes.1, wanted.height, current.height, shift.y);
    let scale = (f64::from(width) / f64::from(wanted.width.max(1)))
        .min(f64::from(height) / f64::from(wanted.height.max(1)));
    if scale >= 1.0 {
        return wanted;
    }
    // The limiting axis takes its room exactly; the other is rounded down like the fit itself.
    let scaled = |wanted: i32, room: i32| {
        ((f64::from(wanted) * scale + 1e-6).floor() as i32).clamp(1, room.max(1))
    };
    WindowSize {
        width: scaled(wanted.width, width),
        height: scaled(wanted.height, height),
    }
}

/// The largest whole-window size available after the standard edge and chrome
/// reservations have been applied.
pub fn work_area_budget(work_width: i32, work_height: i32) -> Option<WindowSize> {
    if work_width <= 0 || work_height <= 0 {
        return None;
    }
    let width = (f64::from(work_width) * WORK_AREA_FILL).floor() as i32;
    let height = (f64::from(work_height) * WORK_AREA_FILL).floor() as i32 - PLAYER_CHROME_RESERVE;
    (width > 0 && height > 0).then_some(WindowSize { width, height })
}

/// Center a window in the work area, then clamp the result for defensive use
/// with off-origin monitors and compositor-adjusted sizes.
pub fn centered_position(size: WindowSize, work_area: WindowRect) -> WindowPoint {
    let x =
        i64::from(work_area.x) + (i64::from(work_area.width) - i64::from(size.width)).max(0) / 2;
    let y =
        i64::from(work_area.y) + (i64::from(work_area.height) - i64::from(size.height)).max(0) / 2;
    clamp_position(
        WindowPoint {
            x: x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            y: y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        },
        size,
        work_area,
    )
}

/// Clamp a requested logical position so all window edges remain within the
/// work area. If the compositor made the window larger than the work area,
/// anchor it to that work area's origin instead of producing an inverted range.
pub fn clamp_position(
    requested: WindowPoint,
    size: WindowSize,
    work_area: WindowRect,
) -> WindowPoint {
    let max_x =
        i64::from(work_area.x) + (i64::from(work_area.width) - i64::from(size.width)).max(0);
    let max_y =
        i64::from(work_area.y) + (i64::from(work_area.height) - i64::from(size.height)).max(0);
    WindowPoint {
        x: i64::from(requested.x)
            .clamp(i64::from(work_area.x), max_x)
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        y: i64::from(requested.y)
            .clamp(i64::from(work_area.y), max_y)
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    }
}

/// Return the video's native logical size, scaled down only when it would exceed
/// the current monitor's work-area budget. One scale is used for both axes so
/// the display aspect is preserved.
pub fn fit_to_work_area(
    video_width: i32,
    video_height: i32,
    work_width: i32,
    work_height: i32,
) -> Option<WindowSize> {
    if video_width <= 0 || video_height <= 0 || work_width <= 0 || work_height <= 0 {
        return None;
    }

    let scale = 1.0_f64.min(
        (f64::from(work_width) * WORK_AREA_FILL / f64::from(video_width))
            .min(f64::from(work_height) * WORK_AREA_FILL / f64::from(video_height)),
    );

    Some(WindowSize {
        width: (f64::from(video_width) * scale).round_ties_even().max(1.0) as i32,
        height: (f64::from(video_height) * scale).round_ties_even().max(1.0) as i32,
    })
}

/// Apply the compatibility correction using the same work-area budget as the
/// initial native-size request.
pub fn fill_client_to_work_area(
    video_width: i32,
    video_height: i32,
    client_width: i32,
    client_height: i32,
    work_width: i32,
    work_height: i32,
) -> Option<WindowSize> {
    if work_width <= 0 || work_height <= 0 {
        return None;
    }
    let max_client_width = (f64::from(work_width) * WORK_AREA_FILL).floor() as i32;
    let max_client_height = (f64::from(work_height) * WORK_AREA_FILL).floor() as i32;
    fill_client(
        video_width,
        video_height,
        client_width,
        client_height,
        max_client_width,
        max_client_height,
    )
}

/// Correct a client size that the window manager clamped above the requested
/// size. The clamped axis is preserved and the other axis grows to remove black
/// bars, capped to the work area. Returns `None` when the current client already
/// matches within approximately one pixel.
pub fn fill_client(
    video_width: i32,
    video_height: i32,
    client_width: i32,
    client_height: i32,
    max_client_width: i32,
    max_client_height: i32,
) -> Option<WindowSize> {
    if video_width <= 0 || video_height <= 0 || client_width <= 0 || client_height <= 0 {
        return None;
    }

    let video_aspect = f64::from(video_width) / f64::from(video_height);
    let side_bars = f64::from(client_width) - f64::from(client_height) * video_aspect;
    let vertical_bars = f64::from(client_height) - f64::from(client_width) / video_aspect;

    if side_bars >= 1.0 {
        let mut target_height = (f64::from(client_width) / video_aspect).round_ties_even() as i32;
        if max_client_height > 0 {
            target_height = target_height.min(max_client_height);
        }
        return (target_height > 0 && target_height != client_height).then_some(WindowSize {
            width: client_width,
            height: target_height,
        });
    }

    if vertical_bars >= 1.0 {
        let mut target_width = (f64::from(client_height) * video_aspect).round_ties_even() as i32;
        if max_client_width > 0 {
            target_width = target_width.min(max_client_width);
        }
        return (target_width > 0 && target_width != client_width).then_some(WindowSize {
            width: target_width,
            height: client_height,
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_CAP_WIDTH: i32 = 4096;
    const NO_CAP_HEIGHT: i32 = 4096;

    const IDLE: WindowSize = WindowSize {
        width: 1120,
        height: 680,
    };
    const PORTRAIT_FIT: WindowSize = WindowSize {
        width: 547,
        height: 972,
    };

    #[test]
    fn leaving_playback_restores_the_geometry_the_media_borrowed() {
        let mut memory = PrePlaybackGeometry::default();

        assert!(!memory.is_pending());
        assert_eq!(memory.take_for_idle(), None);

        assert!(memory.observe_fit(IDLE));
        assert!(memory.is_pending());
        assert_eq!(memory.take_for_idle(), Some(IDLE));
        assert!(!memory.is_pending());
        assert_eq!(memory.take_for_idle(), None);
    }

    #[test]
    fn a_second_fit_in_one_session_does_not_move_the_idle_geometry() {
        // The operator's case: a portrait file, then a landscape file, then
        // idle. The window must land back on the geometry that preceded the
        // portrait file, not on the shape the portrait fit left behind.
        let mut memory = PrePlaybackGeometry::default();

        assert!(memory.observe_fit(IDLE));
        assert!(!memory.observe_fit(PORTRAIT_FIT));
        assert!(!memory.observe_fit(WindowSize {
            width: 1600,
            height: 900
        }));

        assert_eq!(memory.take_for_idle(), Some(IDLE));

        // The next session starts from whatever idle the restore produced.
        assert!(memory.observe_fit(IDLE));
        assert_eq!(memory.take_for_idle(), Some(IDLE));
    }

    #[test]
    fn a_forgotten_reading_restores_nothing() {
        let mut memory = PrePlaybackGeometry::default();
        assert!(memory.observe_fit(IDLE));
        memory.forget();
        assert!(!memory.is_pending());
        assert_eq!(memory.take_for_idle(), None);
    }

    #[test]
    fn an_unmapped_window_is_not_a_geometry_worth_returning_to() {
        let mut memory = PrePlaybackGeometry::default();
        assert!(!memory.observe_fit(WindowSize {
            width: 0,
            height: 680
        }));
        assert!(!memory.observe_fit(WindowSize {
            width: 1120,
            height: 0
        }));
        assert!(!memory.is_pending());
        // The real geometry still lands once the window has one.
        assert!(memory.observe_fit(IDLE));
    }

    #[test]
    fn compact_sizes_follow_real_video_aspect() {
        assert_eq!(
            compact_size_for_video(1920, 1080, COMPACT_DEFAULT_SHORT_EDGE),
            Some(WindowSize {
                width: 480,
                height: 270
            })
        );
        assert_eq!(
            compact_size_for_video(1080, 1920, COMPACT_DEFAULT_SHORT_EDGE),
            Some(WindowSize {
                width: 270,
                height: 480
            })
        );
        assert_eq!(
            compact_size_for_video(2390, 1000, COMPACT_DEFAULT_SHORT_EDGE),
            Some(WindowSize {
                width: 645,
                height: 270
            })
        );
    }

    #[test]
    fn explicit_fit_only_restores_window_state_after_deliberate_activation() {
        assert_eq!(
            explicit_window_fit_action(false, true, true),
            ExplicitWindowFitAction::Disabled
        );
        assert_eq!(
            explicit_window_fit_action(true, false, false),
            ExplicitWindowFitAction::FitWindowed
        );
        assert_eq!(
            explicit_window_fit_action(true, true, false),
            ExplicitWindowFitAction::RestoreWindowedAndFit
        );
        assert_eq!(
            explicit_window_fit_action(true, false, true),
            ExplicitWindowFitAction::RestoreWindowedAndFit
        );
    }

    #[test]
    fn compact_floor_uses_the_limiting_dimension() {
        assert_eq!(
            compact_size_for_video(1920, 1080, COMPACT_MIN_SHORT_EDGE),
            Some(WindowSize {
                width: 284,
                height: 160
            })
        );
        assert_eq!(
            compact_size_for_video(1080, 1920, COMPACT_MIN_SHORT_EDGE),
            Some(WindowSize {
                width: 160,
                height: 284
            })
        );
    }

    #[test]
    fn compact_size_rejects_non_positive_inputs() {
        assert_eq!(compact_size_for_video(0, 1080, 270), None);
        assert_eq!(compact_size_for_video(1920, 0, 270), None);
        assert_eq!(compact_size_for_video(1920, 1080, 0), None);
    }

    #[test]
    fn compact_window_snaps_to_each_inset_corner() {
        let work_area = WindowRect {
            x: 100,
            y: 50,
            width: 1280,
            height: 900,
        };
        let size = WindowSize {
            width: 480,
            height: 270,
        };
        for (release, expected) in [
            (WindowPoint { x: 120, y: 70 }, WindowPoint { x: 116, y: 66 }),
            (WindowPoint { x: 870, y: 75 }, WindowPoint { x: 884, y: 66 }),
            (
                WindowPoint { x: 110, y: 650 },
                WindowPoint { x: 116, y: 664 },
            ),
            (
                WindowPoint { x: 900, y: 680 },
                WindowPoint { x: 884, y: 664 },
            ),
        ] {
            assert_eq!(
                compact_corner_snap(
                    release,
                    size,
                    work_area,
                    COMPACT_SNAP_INSET,
                    COMPACT_SNAP_THRESHOLD,
                ),
                Some(expected)
            );
        }
    }

    #[test]
    fn compact_window_does_not_snap_from_the_middle() {
        assert_eq!(
            compact_corner_snap(
                WindowPoint { x: 400, y: 300 },
                WindowSize {
                    width: 480,
                    height: 270,
                },
                WindowRect {
                    x: 0,
                    y: 0,
                    width: 1280,
                    height: 900,
                },
                COMPACT_SNAP_INSET,
                COMPACT_SNAP_THRESHOLD,
            ),
            None
        );
    }

    #[test]
    fn small_video_keeps_native_size() {
        assert_eq!(
            fit_to_work_area(320, 180, 1280, 900),
            Some(WindowSize {
                width: 320,
                height: 180
            })
        );
    }

    #[test]
    fn missing_toplevel_bounds_fall_back_to_the_current_monitor() {
        let monitor = WindowRect {
            x: 1920,
            y: -120,
            width: 2560,
            height: 1440,
        };
        assert_eq!(monitor_fit_work_area(monitor, None), Some(monitor));
    }

    #[test]
    fn size_only_bounds_cannot_overlap_an_unknown_reserved_edge() {
        let monitor = WindowRect {
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let resolved = monitor_fit_work_area(
            monitor,
            Some(WindowSize {
                width: 1880,
                height: 1040,
            }),
        )
        .expect("valid monitor-local workarea");

        assert_eq!(
            resolved,
            WindowRect {
                x: 1960,
                y: 40,
                width: 1840,
                height: 1000,
            }
        );
        for possible_work_area in [
            WindowRect {
                x: 1960,
                y: 40,
                width: 1880,
                height: 1040,
            },
            WindowRect {
                x: 1920,
                y: 0,
                width: 1880,
                height: 1040,
            },
            WindowRect {
                x: 1940,
                y: 20,
                width: 1880,
                height: 1040,
            },
        ] {
            assert!(rect_contains(possible_work_area, resolved));
        }
    }

    #[test]
    fn desktop_union_bounds_are_clamped_to_one_monitor() {
        let monitor = WindowRect {
            x: -1280,
            y: 24,
            width: 1280,
            height: 1024,
        };
        assert_eq!(
            monitor_fit_work_area(
                monitor,
                Some(WindowSize {
                    width: 3200,
                    height: 1040,
                })
            ),
            Some(monitor)
        );
    }

    #[test]
    fn invalid_or_implausibly_small_bounds_keep_a_usable_monitor_fallback() {
        let monitor = WindowRect {
            x: 0,
            y: 0,
            width: 1280,
            height: 900,
        };
        assert_eq!(
            monitor_fit_work_area(
                monitor,
                Some(WindowSize {
                    width: 0,
                    height: 800,
                })
            ),
            Some(monitor)
        );
        assert_eq!(
            monitor_fit_work_area(
                monitor,
                Some(WindowSize {
                    width: 500,
                    height: 400,
                })
            ),
            Some(monitor)
        );
        assert_eq!(
            monitor_fit_work_area(
                WindowRect {
                    width: 0,
                    ..monitor
                },
                None
            ),
            None
        );
    }

    fn rect_contains(outer: WindowRect, inner: WindowRect) -> bool {
        i64::from(inner.x) >= i64::from(outer.x)
            && i64::from(inner.y) >= i64::from(outer.y)
            && i64::from(inner.x) + i64::from(inner.width)
                <= i64::from(outer.x) + i64::from(outer.width)
            && i64::from(inner.y) + i64::from(inner.height)
                <= i64::from(outer.y) + i64::from(outer.height)
    }

    #[test]
    fn four_k_video_fits_work_area_with_aspect_preserved() {
        assert_eq!(
            fit_to_work_area(3840, 2160, 1280, 900),
            Some(WindowSize {
                width: 1203,
                height: 677
            })
        );
    }

    #[test]
    fn physical_video_is_converted_to_logical_size_without_upscale() {
        assert_eq!(
            fit_physical_video_to_work_area(
                320,
                180,
                2.0,
                WindowRect {
                    x: 0,
                    y: 0,
                    width: 1280,
                    height: 900,
                }
            ),
            Some(WindowPlacement {
                size: WindowSize {
                    width: 160,
                    height: 90,
                },
                position: WindowPoint { x: 560, y: 405 },
            })
        );
    }

    #[test]
    fn initial_fit_state_consumes_each_source_once() {
        let mut state = InitialFitState::default();
        state.begin_source(7);
        assert!(!state.observe_dimensions(6, 3840, 2160));
        assert!(!state.observe_dimensions(7, 0, 2160));
        assert!(state.observe_dimensions(7, 3840, 2160));
        assert!(!state.observe_dimensions(7, 1920, 1080));
        assert_eq!(
            state.take(7),
            Some(InitialFitRequest {
                source_generation: 7,
                video: WindowSize {
                    width: 3840,
                    height: 2160,
                },
            })
        );
        assert_eq!(state.take(7), None);

        state.begin_source(8);
        assert!(state.observe_dimensions(8, 1920, 1080));
        assert_eq!(state.take(7), None);
        assert_eq!(state.take(8).map(|request| request.video.width), Some(1920));
    }

    #[test]
    fn an_owed_fit_follows_the_latest_size_until_it_is_taken() {
        let mut state = InitialFitState::default();
        state.begin_source(3);
        assert!(!state.observe_latest_dimensions(2, 2160, 3840));
        assert!(!state.observe_latest_dimensions(3, 2160, 0));
        // A rotated phone video first reads as its stored landscape frame.
        assert!(state.observe_latest_dimensions(3, 3840, 2160));
        assert!(state.observe_latest_dimensions(3, 2160, 3840));
        assert!(!state.observe_latest_dimensions(3, 2160, 3840));
        assert_eq!(
            state.take(3).map(|request| request.video),
            Some(WindowSize {
                width: 2160,
                height: 3840,
            })
        );
        assert!(!state.observe_latest_dimensions(3, 1920, 1080));
        assert_eq!(state.take(3), None, "a later size never refits");
    }

    #[test]
    fn fractional_monitor_scale_keeps_the_physical_natural_size_ceiling() {
        let placement = fit_physical_video_to_work_area(
            300,
            150,
            1.5,
            WindowRect {
                x: 0,
                y: 0,
                width: 1280,
                height: 900,
            },
        )
        .expect("valid fractional-scale fit");
        assert_eq!(
            placement.size,
            WindowSize {
                width: 200,
                height: 100,
            }
        );
    }

    #[test]
    fn scaled_four_k_video_reserves_edges_and_chrome() {
        let placement = fit_physical_video_to_work_area(
            3840,
            2160,
            2.0,
            WindowRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1040,
            },
        )
        .expect("valid scaled fit");

        assert_eq!(
            work_area_budget(1920, 1040),
            Some(WindowSize {
                width: 1804,
                height: 935,
            })
        );
        assert_eq!(
            placement,
            WindowPlacement {
                size: WindowSize {
                    width: 1662,
                    height: 935,
                },
                position: WindowPoint { x: 129, y: 52 },
            }
        );
        assert!(placement.size.width * 2 <= 3840);
        assert!(placement.size.height * 2 <= 2160);
    }

    #[test]
    fn oversized_video_is_aspect_fit_and_centered_on_offset_monitor() {
        assert_eq!(
            fit_physical_video_to_work_area(
                3840,
                2160,
                1.0,
                WindowRect {
                    x: 1920,
                    y: -120,
                    width: 1024,
                    height: 768,
                }
            ),
            Some(WindowPlacement {
                size: WindowSize {
                    width: 962,
                    height: 541,
                },
                position: WindowPoint { x: 1951, y: -7 },
            })
        );
    }

    const LEFT_HEAD: WindowRect = WindowRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    const TWO_HEADS: WindowRect = WindowRect {
        x: 0,
        y: 0,
        width: 3072,
        height: 1080,
    };

    /// The fit a Wayland window at `corner` gets on the left head.
    fn fit_at(
        corner: WindowPoint,
        current: WindowSize,
        video: WindowSize,
        desktop: WindowRect,
    ) -> WindowSize {
        let work_area = WindowRect {
            y: 32,
            height: 1016,
            ..LEFT_HEAD
        };
        let wanted = fit_physical_video_to_work_area(video.width, video.height, 2.0, work_area)
            .unwrap()
            .size;
        // How a compositor slides a rectangle of that size back onto the monitor.
        let shift = WindowPoint {
            x: (1920 - wanted.width - corner.x).min(0),
            y: (1080 - wanted.height - corner.y).min(0),
        };
        fit_from_fixed_corner(
            wanted,
            current,
            shift,
            fit_axes_open_to_another_monitor(LEFT_HEAD, desktop),
        )
    }

    const FOUR_K: WindowSize = WindowSize {
        width: 3840,
        height: 2160,
    };

    #[test]
    fn a_four_k_fit_stays_on_its_monitor_from_wherever_the_window_was_put() {
        let current = WindowSize {
            width: 1120,
            height: 680,
        };
        // Centered (#781: 1623 wide from x=400 ended at 2023), and beside another window.
        for x in [0, 50, 400, 800] {
            let size = fit_at(WindowPoint { x, y: 100 }, current, FOUR_K, TWO_HEADS);
            assert!(x + size.width <= 1920, "{size:?} at {x}");
            assert!(size.width >= current.width, "{size:?} at {x}");
            let aspect = f64::from(size.width) / f64::from(size.height);
            assert!((aspect - 16.0 / 9.0).abs() < 0.01, "{size:?} at {x}");
        }
        assert_eq!(
            fit_at(WindowPoint { x: 400, y: 216 }, current, FOUR_K, TWO_HEADS),
            WindowSize {
                width: 1520,
                height: 855
            }
        );
    }

    #[test]
    fn a_fit_with_room_or_without_a_further_monitor_is_unchanged() {
        let current = WindowSize {
            width: 1280,
            height: 800,
        };
        let full = WindowSize {
            width: 1623,
            height: 913,
        };
        let corner = WindowPoint { x: 320, y: 156 };
        assert_eq!(fit_at(corner, current, FOUR_K, LEFT_HEAD), full);
        assert_eq!(
            fit_at(WindowPoint { x: 100, y: 156 }, current, FOUR_K, TWO_HEADS),
            full
        );
        let full_hd = WindowSize {
            width: 1920,
            height: 1080,
        };
        assert_eq!(
            fit_at(corner, current, full_hd, TWO_HEADS),
            WindowSize {
                width: 960,
                height: 540
            }
        );
    }

    #[test]
    fn a_window_left_partly_outside_does_not_collapse() {
        let current = WindowSize {
            width: 1280,
            height: 720,
        };
        assert_eq!(
            fit_at(WindowPoint { x: 1700, y: 100 }, current, FOUR_K, TWO_HEADS),
            WindowSize {
                width: 1280,
                height: 720
            }
        );
    }

    #[test]
    fn a_monitor_below_limits_the_height() {
        let below = WindowRect {
            height: 2160,
            ..LEFT_HEAD
        };
        assert_eq!(
            fit_axes_open_to_another_monitor(LEFT_HEAD, below),
            (false, true)
        );
        let current = WindowSize {
            width: 1280,
            height: 600,
        };
        let size = fit_at(WindowPoint { x: 0, y: 380 }, current, FOUR_K, below);
        assert_eq!(size.height, 700);
    }

    #[test]
    fn requested_position_is_clamped_to_every_workarea_edge() {
        let work_area = WindowRect {
            x: -1920,
            y: 24,
            width: 1920,
            height: 1056,
        };
        let size = WindowSize {
            width: 1200,
            height: 800,
        };
        assert_eq!(
            clamp_position(WindowPoint { x: -2500, y: -100 }, size, work_area),
            WindowPoint { x: -1920, y: 24 }
        );
        assert_eq!(
            clamp_position(WindowPoint { x: -100, y: 900 }, size, work_area),
            WindowPoint { x: -1200, y: 280 }
        );
    }

    #[test]
    fn window_larger_than_workarea_clamps_to_origin() {
        assert_eq!(
            clamp_position(
                WindowPoint { x: 900, y: 900 },
                WindowSize {
                    width: 1200,
                    height: 900,
                },
                WindowRect {
                    x: 100,
                    y: 50,
                    width: 800,
                    height: 600,
                }
            ),
            WindowPoint { x: 100, y: 50 }
        );
    }

    #[test]
    fn tall_video_is_limited_by_work_area_height() {
        assert_eq!(
            fit_to_work_area(1080, 1920, 1280, 900),
            Some(WindowSize {
                width: 476,
                height: 846
            })
        );
    }

    #[test]
    fn exact_aspect_needs_no_correction() {
        assert_eq!(
            fill_client(640, 480, 640, 480, NO_CAP_WIDTH, NO_CAP_HEIGHT),
            None
        );
    }

    #[test]
    fn sub_pixel_mismatch_needs_no_correction() {
        assert_eq!(
            fill_client(3840, 1606, 1805, 755, NO_CAP_WIDTH, NO_CAP_HEIGHT),
            None
        );
    }

    #[test]
    fn width_clamped_up_grows_height_to_fill() {
        assert_eq!(
            fill_client(640, 480, 704, 480, NO_CAP_WIDTH, NO_CAP_HEIGHT),
            Some(WindowSize {
                width: 704,
                height: 528
            })
        );
    }

    #[test]
    fn height_clamped_up_grows_width_to_fill() {
        assert_eq!(
            fill_client(480, 640, 480, 704, NO_CAP_WIDTH, NO_CAP_HEIGHT),
            Some(WindowSize {
                width: 528,
                height: 704
            })
        );
    }

    #[test]
    fn growth_is_capped_to_work_area() {
        assert_eq!(fill_client(720, 1280, 704, 647, 1203, 647), None);
        assert_eq!(
            fill_client(720, 1280, 704, 647, 1203, 900),
            Some(WindowSize {
                width: 704,
                height: 900
            })
        );
    }

    #[test]
    fn work_area_correction_uses_the_same_margin_budget() {
        assert_eq!(
            fill_client_to_work_area(640, 480, 704, 480, 1280, 900),
            Some(WindowSize {
                width: 704,
                height: 528
            })
        );
        assert_eq!(
            fill_client_to_work_area(720, 1280, 704, 846, 1280, 900),
            None
        );
    }

    #[test]
    fn filled_result_is_stable() {
        let filled = fill_client(640, 480, 704, 480, NO_CAP_WIDTH, NO_CAP_HEIGHT)
            .expect("minimum-width clamp should need correction");
        assert_eq!(
            fill_client(
                640,
                480,
                filled.width,
                filled.height,
                NO_CAP_WIDTH,
                NO_CAP_HEIGHT
            ),
            None
        );
    }

    #[test]
    fn non_positive_inputs_are_rejected() {
        for input in [
            (0, 480, 704, 480),
            (640, 0, 704, 480),
            (640, 480, 0, 480),
            (640, 480, 704, 0),
        ] {
            assert_eq!(
                fill_client(
                    input.0,
                    input.1,
                    input.2,
                    input.3,
                    NO_CAP_WIDTH,
                    NO_CAP_HEIGHT
                ),
                None
            );
        }
        assert_eq!(fit_to_work_area(0, 180, 1280, 900), None);
        assert_eq!(fit_to_work_area(320, 180, 0, 900), None);
        assert_eq!(fill_client_to_work_area(640, 480, 704, 480, 0, 900), None);
    }

    #[test]
    fn compact_mode_defers_the_idle_restore_instead_of_dropping_it() {
        // Closing media while compact mode is on: compact exits by itself a moment
        // later and restores the window state it captured *after* the media fit, so
        // dropping the reading here would hand the idle surface the portrait shape
        // by the back door (#716).
        let mut memory = PrePlaybackGeometry::default();
        memory.observe_fit(WindowSize {
            width: 1120,
            height: 680,
        });
        assert_eq!(
            memory.idle_restore(false, false, true),
            IdleRestore::Wait,
            "compact mode must defer, not forget"
        );
        assert!(memory.is_pending(), "the reading must survive the deferral");
        assert_eq!(
            memory.idle_restore(false, false, false),
            IdleRestore::Restore,
            "once compact has exited the restore runs"
        );
    }

    #[test]
    fn a_state_the_user_chose_after_the_fit_drops_the_reading() {
        for (fullscreen, maximized) in [(true, false), (false, true)] {
            let mut memory = PrePlaybackGeometry::default();
            memory.observe_fit(WindowSize {
                width: 1120,
                height: 680,
            });
            assert_eq!(
                memory.idle_restore(fullscreen, maximized, false),
                IdleRestore::Forget
            );
        }
    }

    #[test]
    fn nothing_is_reported_when_no_fit_ever_ran() {
        let memory = PrePlaybackGeometry::default();
        assert_eq!(
            memory.idle_restore(false, false, false),
            IdleRestore::Nothing
        );
        assert_eq!(
            memory.idle_restore(false, false, true),
            IdleRestore::Nothing
        );
    }
}
