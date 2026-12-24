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

pub mod advanced_settings;
pub mod audio_settings;
mod chapter_frames;
pub mod chapters;
pub mod clip_export;
pub mod clip_stream;
mod coalesce;
pub mod commands;
mod engine;
pub mod history;
pub mod integration;
pub mod karaoke;
mod local_handoff;
pub mod lyrics;
pub mod machine;
pub mod media_download;
pub mod media_info;
pub mod open_paths;
pub mod playlist;
mod presentation;
pub mod protocol;
pub mod queue;
pub mod queue_handoff;
pub mod queue_prefetch;
pub mod reconcile;
pub mod replay_cache;
pub mod save_video;
pub mod screenshots;
pub mod seek_details;
mod session;
mod settings;
pub mod status;
pub mod storyboard_hover;
pub mod subtitles;
mod tracks;
pub mod transcription_audio;
mod transport;
pub mod url_poster;
pub mod url_resolve;
pub mod video;
pub mod window;
pub mod wire_path;
pub mod youtube_access;

pub use coalesce::TIMELINE_INTERVAL;
pub use commands::{CommandRegistry, WindowState};
pub use machine::SessionMachine;
pub use playlist::FOLDER_SCAN_LIMIT;
pub use protocol::SCHEMA_VERSION;
pub use session::{JellyfinAuthorizer, RenderUpdate, Session, Wakeup};
pub use tracks::SUBTITLE_SCALE_STEP;
