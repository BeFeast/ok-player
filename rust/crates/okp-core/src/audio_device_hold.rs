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
//!
//! The option is read when the output opens, so every change opens it anew. That must not fall
//! between the opening of a file's output and its first picture: libmpv then closes the output, never
//! opens it again and waits for it for ever, and the film stands still while it counts as playing
//! (#1984). So the output is left alone from an open or a seek until the engine has arrived there. A
//! resume does not wait for that: only the hold comes later.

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
    /// The engine shows the place of the last open or seek.
    arrived: bool,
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
        Self {
            held: false,
            arrived: false,
        }
    }

    #[must_use]
    pub const fn held(&self) -> bool {
        self.held
    }

    /// The engine reported its pause flag. `settling` is true while a pause or
    /// resume of the shell's is still on its way: the report may be older than
    /// that command and must not undo a hold taken for a resume. `seeking`: the
    /// engine says that it is on its way to a place, also by itself.
    /// Returns the hold to apply when it changes.
    pub fn observe(&mut self, paused: bool, settling: bool, seeking: bool) -> Option<bool> {
        if settling || seeking || !self.arrived {
            return None;
        }
        self.set(!paused)
    }

    /// A resume is about to reach the engine. Taking the hold now reopens the output while it is
    /// still silent. Before the engine has arrived the hold waits for [`Self::observe`].
    /// Returns the hold to apply when it changes.
    pub fn before_playing(&mut self) -> Option<bool> {
        self.arrived.then(|| self.set(true)).flatten()
    }

    /// An open is about to reach the engine. One that `plays` takes the hold: the output of the file
    /// is not open yet, and opens with it.
    /// Returns the hold to apply when it changes.
    pub fn before_opening(&mut self, plays: bool) -> Option<bool> {
        self.arrived = false;
        plays.then(|| self.set(true)).flatten()
    }

    /// A seek has reached the engine.
    pub fn seeking(&mut self) {
        self.arrived = false;
    }

    /// The engine shows the place of the last open or seek, or has refused the seek.
    pub fn arrived(&mut self) {
        self.arrived = true;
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

    /// A file is open and its first picture is there.
    fn arrived() -> AudioDeviceHold {
        let mut hold = AudioDeviceHold::new();
        hold.arrived();
        hold
    }

    #[test]
    fn the_output_is_left_alone_from_an_open_or_a_seek_until_the_engine_is_there() {
        for open in [true, false] {
            let mut hold = arrived();
            if open {
                assert_eq!(hold.before_opening(false), None);
            } else {
                hold.seeking();
            }
            assert_eq!(hold.before_playing(), None);
            assert_eq!(hold.observe(false, false, false), None);
            assert_eq!(hold.observe(true, false, false), None);
            hold.arrived();
            assert_eq!(hold.observe(false, false, true), None);
            assert_eq!(hold.observe(false, false, false), Some(true));
            hold.seeking();
            assert_eq!(hold.observe(true, false, false), None);
            hold.arrived();
            assert_eq!(hold.observe(true, false, false), Some(false));
        }
    }

    #[test]
    fn an_open_that_plays_takes_the_hold_before_its_output_exists() {
        let mut hold = AudioDeviceHold::new();
        assert_eq!(hold.before_opening(true), Some(true));
        assert_eq!(hold.before_opening(true), None);
        // Nothing of a file that never opens waits for the next one.
        assert_eq!(hold.before_opening(false), None);
        assert!(hold.held());
        hold.arrived();
        assert_eq!(hold.observe(true, false, false), Some(false));
    }

    #[test]
    fn only_macos_holds_the_device_across_seeks() {
        assert!(holds_across_seeks(Platform::MacOs));
        assert!(!holds_across_seeks(Platform::Linux));
    }

    #[test]
    fn playback_keeps_the_hold_taken_when_it_started() {
        let mut hold = arrived();
        assert!(!hold.held());
        assert_eq!(hold.before_playing(), Some(true));
        // Playing, and every later report while playing (seeks included), keeps it.
        assert_eq!(hold.observe(false, false, false), None);
        assert_eq!(hold.observe(false, false, false), None);
        assert!(hold.held());
    }

    #[test]
    fn a_pause_releases_the_device_and_a_resume_takes_it_back_first() {
        let mut hold = arrived();
        assert_eq!(hold.before_playing(), Some(true));
        assert_eq!(hold.observe(true, false, false), Some(false));
        assert!(!hold.held());
        assert_eq!(hold.observe(true, false, false), None);

        assert_eq!(hold.before_playing(), Some(true));
        // A report from before the resume landed does not release it again.
        assert_eq!(hold.observe(true, true, false), None);
        assert!(hold.held());
        assert_eq!(hold.observe(false, false, false), None);
        assert_eq!(hold.before_playing(), None);
    }

    #[test]
    fn a_settled_pause_after_a_refused_resume_releases_the_device() {
        let mut hold = arrived();
        // A file that opens paused never takes the hold.
        assert_eq!(hold.observe(true, false, false), None);
        assert_eq!(hold.before_playing(), Some(true));
        // The resume never landed: once nothing is in flight the pause wins.
        assert_eq!(hold.observe(true, false, false), Some(false));
    }

    #[test]
    fn a_pause_from_the_engine_itself_releases_the_device() {
        let mut hold = arrived();
        assert_eq!(hold.before_playing(), Some(true));
        assert_eq!(hold.observe(false, false, false), None);
        // End of file with keep-open, or a media key, pauses without a request.
        assert_eq!(hold.observe(true, false, false), Some(false));
        // So does the engine resuming on its own take it back.
        assert_eq!(hold.observe(false, false, false), Some(true));
    }
}
