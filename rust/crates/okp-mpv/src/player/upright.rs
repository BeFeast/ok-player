//! Upright video for libmpv's software renderer.
//!
//! `vo_libmpv` declares that it rotates by quarter turns, so mpv never inserts its own
//! rotation filter. The OpenGL renderer honours that; the software renderer does not: it
//! crops the stored frame with the rotated rectangle and aborts in `mp_image_crop` for every
//! source with a 90° display rotation (portrait phone videos).
//!
//! A software playback session therefore runs with `video-rotate=no`, so no frame reaching
//! the renderer carries a rotation, and turns the picture in the filter chain instead. The
//! turn is the source's display rotation plus the user's rotation, applied as one labelled
//! `vf` entry. Because the frame is upright before it reaches the renderer, mpv lays out the
//! picture, the subtitles and the OSD at the upright aspect, as the OpenGL path does.

use std::sync::Mutex;

use super::{MpvError, RawReader, normalized_video_rotation};

const FILTER_LABEL: &str = "@okp-upright";

/// The `vf` entry that turns a stored frame clockwise by `degrees` (a multiple of 90).
pub(crate) fn upright_filter(degrees: i64) -> Option<&'static str> {
    match normalized_video_rotation(degrees) {
        90 => Some("@okp-upright:lavfi=[transpose=clock]"),
        180 => Some("@okp-upright:lavfi=[hflip,vflip]"),
        270 => Some("@okp-upright:lavfi=[transpose=cclock]"),
        _ => None,
    }
}

/// Rotation state of one player, shared between the shell thread and the event pump.
#[derive(Default)]
pub(crate) struct SoftwareRotation {
    state: Mutex<RotationState>,
}

#[derive(Default)]
struct RotationState {
    /// Set once the player renders in software; until then `video-rotate` does the work.
    enabled: bool,
    /// The user's clockwise rotation in degrees.
    user: i64,
    /// The display rotation of the selected video track.
    source: i64,
    /// The clockwise turn the filter chain applies now.
    applied: i64,
}

impl SoftwareRotation {
    pub(crate) fn is_enabled(&self) -> bool {
        self.lock().enabled
    }

    /// Switch the player to filter rotation. The user's rotation so far moves from
    /// `video-rotate` into the filter.
    pub(crate) fn enable(&self, reader: &RawReader) -> Result<(), MpvError> {
        let mut state = self.lock();
        if state.enabled {
            return Ok(());
        }
        state.user = reader
            .get_i64("video-rotate")?
            .map_or(0, normalized_video_rotation);
        reader.set_string_property("video-rotate", "no")?;
        state.enabled = true;
        state.source = source_rotation(reader);
        apply(&mut state, reader)
    }

    /// Record the user's rotation and turn the picture to match.
    pub(crate) fn set_user(&self, reader: &RawReader, degrees: i64) -> Result<(), MpvError> {
        let mut state = self.lock();
        state.user = normalized_video_rotation(degrees);
        apply(&mut state, reader)
    }

    /// Re-read the selected track's display rotation after a load or a track change.
    pub(crate) fn refresh_source(&self, reader: &RawReader) {
        let mut state = self.lock();
        if !state.enabled {
            return;
        }
        state.source = source_rotation(reader);
        if let Err(error) = apply(&mut state, reader) {
            eprintln!("[okp-mpv] could not turn the software video upright: {error}");
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RotationState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The clockwise display rotation of the selected video track, from its container. With
/// `video-rotate=no` the decoded frame no longer carries it.
pub(super) fn source_rotation(reader: &RawReader) -> i64 {
    reader
        .get_i64("current-tracks/video/demux-rotation")
        .ok()
        .flatten()
        .map_or(0, normalized_video_rotation)
}

fn apply(state: &mut RotationState, reader: &RawReader) -> Result<(), MpvError> {
    let turn = normalized_video_rotation(state.source + state.user);
    if !state.enabled || turn == state.applied {
        return Ok(());
    }
    // Removing an absent label is not an error worth reporting.
    let _ = reader.command(&["vf", "remove", FILTER_LABEL]);
    state.applied = 0;
    if let Some(filter) = upright_filter(turn) {
        reader.command(&["vf", "add", filter])?;
        state.applied = turn;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upright_filter_turns_clockwise_by_quarter_turns() {
        assert_eq!(upright_filter(0), None);
        assert_eq!(upright_filter(360), None);
        assert_eq!(
            upright_filter(90),
            Some("@okp-upright:lavfi=[transpose=clock]")
        );
        assert_eq!(
            upright_filter(180),
            Some("@okp-upright:lavfi=[hflip,vflip]")
        );
        assert_eq!(
            upright_filter(-90),
            Some("@okp-upright:lavfi=[transpose=cclock]")
        );
        assert_eq!(
            upright_filter(450),
            Some("@okp-upright:lavfi=[transpose=clock]")
        );
        for degrees in [90, 180, 270] {
            assert!(upright_filter(degrees).unwrap().starts_with(FILTER_LABEL));
        }
    }
}
