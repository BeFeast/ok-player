//! One playback session behind a small, document-shaped interface.
//!
//! A [`Session`] owns the engine (libmpv through `okp-mpv`), the core
//! [`okp_core::player::PlayerMachine`] that validates every command before the
//! engine sees it, an event thread, and a coalescing event queue. A shell talks
//! to it in JSON documents ([`protocol`]): it dispatches commands, queries the
//! full state, and drains batches of events after the session's wakeup fires.
//! The C ABI over this lives in `okp-ffi` (`okp_session_*`). The session also
//! owns the playlist ([`protocol::PlaylistAction`]): folder playlists, opens of
//! several sources and M3U files, the queue, repeat, shuffle and auto-advance.
//!
//! The session decides; a shell only renders what it reports.
//!
//! Without the default `engine` feature there is no session and no libmpv, only
//! [`save_video`] with its downloader, and [`karaoke`].

// The fake yt-dlp and FFmpeg of the unit tests are shell scripts, so those tests are
// `cfg(unix)` and leave some test-only helpers without a caller elsewhere.
#![cfg_attr(all(test, not(unix)), allow(dead_code))]

/// When a test gives up on something that has to happen. A wait ends as soon as
/// its condition holds, so a passing test never spends this. It is far above what
/// a loaded build host adds to one step (3 to 5 s was not: starting a few fake
/// extractor processes or syncing one file took longer), and below
/// [`url_resolve::SHELL_ANSWER_TIMEOUT`], after which the resolver goes on by
/// itself and could satisfy a wait for the wrong reason. A fixture that hangs on
/// purpose has to outlast it.
#[cfg(test)]
pub(crate) const WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(40);

#[cfg(feature = "engine")]
pub mod advanced_settings;
pub mod answer;
#[cfg(feature = "engine")]
pub mod audio_settings;
#[cfg(feature = "engine")]
mod chapter_frames;
#[cfg(feature = "engine")]
pub mod chapters;
#[cfg(feature = "engine")]
pub mod clip_export;
#[cfg(feature = "engine")]
pub mod clip_stream;
#[cfg(feature = "engine")]
mod coalesce;
#[cfg(feature = "engine")]
pub mod commands;
#[cfg(feature = "engine")]
mod engine;
#[cfg(feature = "engine")]
pub mod history;
#[cfg(feature = "engine")]
pub mod integration;
pub mod karaoke;
#[cfg(feature = "engine")]
mod local_handoff;
#[cfg(feature = "engine")]
pub mod lyrics;
#[cfg(feature = "engine")]
pub mod machine;
// The replay cache uses the other half of the downloader.
#[cfg_attr(not(feature = "engine"), allow(dead_code, unused_imports))]
pub mod media_download;
#[cfg(feature = "engine")]
pub mod media_info;
#[cfg(feature = "engine")]
pub mod open_paths;
#[cfg(feature = "engine")]
mod page_details;
#[cfg(feature = "engine")]
pub mod playlist;
#[cfg(feature = "engine")]
mod presentation;
#[cfg(feature = "engine")]
pub mod protocol;
#[cfg(feature = "engine")]
pub mod queue;
#[cfg(feature = "engine")]
pub mod queue_handoff;
#[cfg(feature = "engine")]
pub mod queue_prefetch;
#[cfg(feature = "engine")]
pub mod reconcile;
#[cfg(feature = "engine")]
pub mod repeat_round;
#[cfg(feature = "engine")]
pub mod replay_cache;
#[cfg_attr(not(feature = "engine"), allow(dead_code))]
pub mod replay_share;
pub mod save_video;
#[cfg(feature = "engine")]
pub mod screenshots;
#[cfg(feature = "engine")]
pub mod seek_details;
#[cfg(feature = "engine")]
mod session;
#[cfg(feature = "engine")]
mod settings;
#[cfg(feature = "engine")]
pub mod status;
#[cfg(feature = "engine")]
pub mod storyboard_hover;
#[cfg(feature = "engine")]
pub mod subtitles;
#[cfg(feature = "engine")]
pub mod text_direction;
#[cfg(feature = "engine")]
mod tracks;
#[cfg(feature = "engine")]
pub mod transcription_audio;
#[cfg(feature = "engine")]
mod transport;
#[cfg(feature = "engine")]
pub mod url_poster;
#[cfg(feature = "engine")]
pub mod url_resolve;
#[cfg(feature = "engine")]
pub mod video;
#[cfg(feature = "engine")]
pub mod window;
pub mod wire_path;
#[cfg(feature = "engine")]
pub mod youtube_access;
pub mod youtube_captions;

#[cfg(feature = "engine")]
pub use coalesce::TIMELINE_INTERVAL;
#[cfg(feature = "engine")]
pub use commands::{CommandRegistry, WindowState};
#[cfg(feature = "engine")]
pub use machine::SessionMachine;
#[cfg(feature = "engine")]
pub use playlist::FOLDER_SCAN_LIMIT;
#[cfg(feature = "engine")]
pub use protocol::SCHEMA_VERSION;
#[cfg(feature = "engine")]
pub use session::{JellyfinAuthorizer, RenderUpdate, Session, Wakeup};
#[cfg(feature = "engine")]
pub use tracks::{SUBTITLE_SCALE_STEP, ShownSubtitle, core_track};
