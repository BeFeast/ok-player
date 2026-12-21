//! Keeping the audio device running across seeks (#1187).
//!
//! mpv resets its audio output on every seek. For a pull output such as
//! CoreAudio that stops the output unit, and starting it again once the seek
//! has landed leaves an audible gap of up to a few hundred milliseconds, the
//! longest on Bluetooth and AirPlay outputs. The seek itself takes a few
//! milliseconds. Clicking a karaoke line to replay it, or any other seek, then
//! sounds like the music stops for a moment.
//!
//! With `audio-stream-silence` mpv keeps the device running and fills the seek
//! with silence instead. It also keeps the device running while paused, which
//! would hold the output (and keep the Mac awake) for as long as playback stays
//! paused. So the hold is taken just before playback starts (a resume, or an
//! open that plays), while the output is still silent, and dropped once
//! playback has settled paused. A file that opens paused never holds it.

use crate::app::Platform;

/// The mpv option that keeps the audio device running through seeks.
pub const STREAM_SILENCE_OPTION: &str = "audio-stream-silence";

/// Whether this platform's audio output stops and restarts the device on a
/// seek, so the engine should hold it while playing. CoreAudio does. The
/// PipeWire and PulseAudio outputs only flush their buffers.
#[must_use]
pub fn holds_across_seeks(platform: Platform) -> bool {
    platform == Platform::MacOs
}

/// When the engine should hold the audio device. Every change it returns is
/// applied by the engine, which reopens its audio output to take it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioDeviceHold {
    held: bool,
}

impl Default for AudioDeviceHold {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioDeviceHold {
    /// The engine starts with its own default, the device released.
    #[must_use]
    pub const fn new() -> Self {
        Self { held: false }
    }

    #[must_use]
    pub const fn held(&self) -> bool {
        self.held
    }

    /// The engine reported its pause flag. `settling` is true while a pause or
    /// resume of the shell's is still on its way: the report may be older than
    /// that command and must not undo a hold taken for a resume.
    /// Returns the hold to apply when it changes.
    pub fn observe(&mut self, paused: bool, settling: bool) -> Option<bool> {
        if settling {
            return None;
        }
        self.set(!paused)
    }

    /// A resume, or an open that starts playing, is about to reach the engine.
    /// Taking the hold now reopens the output while it is still silent.
    /// Returns the hold to apply when it changes.
    pub fn before_playing(&mut self) -> Option<bool> {
        self.set(true)
    }

    fn set(&mut self, held: bool) -> Option<bool> {
        (self.held != held).then(|| {
            self.held = held;
            held
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_macos_holds_the_device_across_seeks() {
        assert!(holds_across_seeks(Platform::MacOs));
        assert!(!holds_across_seeks(Platform::Linux));
    }

    #[test]
    fn playback_keeps_the_hold_taken_when_it_started() {
        let mut hold = AudioDeviceHold::new();
        assert!(!hold.held());
        assert_eq!(hold.before_playing(), Some(true));
        // Playing, and every later report while playing (seeks included), keeps it.
        assert_eq!(hold.observe(false, false), None);
        assert_eq!(hold.observe(false, false), None);
        assert!(hold.held());
    }

    #[test]
    fn a_pause_releases_the_device_and_a_resume_takes_it_back_first() {
        let mut hold = AudioDeviceHold::new();
        assert_eq!(hold.before_playing(), Some(true));
        assert_eq!(hold.observe(true, false), Some(false));
        assert!(!hold.held());
        assert_eq!(hold.observe(true, false), None);

        assert_eq!(hold.before_playing(), Some(true));
        // A report from before the resume landed does not release it again.
        assert_eq!(hold.observe(true, true), None);
        assert!(hold.held());
        assert_eq!(hold.observe(false, false), None);
        assert_eq!(hold.before_playing(), None);
    }

    #[test]
    fn a_settled_pause_after_a_refused_resume_releases_the_device() {
        let mut hold = AudioDeviceHold::new();
        // A file that opens paused never takes the hold.
        assert_eq!(hold.observe(true, false), None);
        assert_eq!(hold.before_playing(), Some(true));
        // The resume never landed: once nothing is in flight the pause wins.
        assert_eq!(hold.observe(true, false), Some(false));
    }

    #[test]
    fn a_pause_from_the_engine_itself_releases_the_device() {
        let mut hold = AudioDeviceHold::new();
        assert_eq!(hold.before_playing(), Some(true));
        assert_eq!(hold.observe(false, false), None);
        // End of file with keep-open, or a media key, pauses without a request.
        assert_eq!(hold.observe(true, false), Some(false));
        // So does the engine resuming on its own take it back.
        assert_eq!(hold.observe(false, false), Some(true));
    }
}
