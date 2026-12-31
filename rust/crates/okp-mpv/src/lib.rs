mod ffi;
mod ffmpeg_log;
#[cfg(debug_assertions)]
mod guard;
mod player;
mod pump;
mod sidecar_subtitles;
mod subtitle_charset;
mod subtitle_layout;

pub use subtitle_layout::{AskGiven, GivenSubtitles, SubtitlePlace};

pub use player::{
    AbLoopState, AlbumPlayer, AlbumState, AudioDevice, AudioMetadata, AudioOutput, Chapter,
    EndFileReason, EntryEvent, InfoRow, InfoSection, InfoTrack, MediaInfo, Mpv, MpvError, MpvEvent,
    NativeWaylandDisplay, OpenGlRenderer, PlaybackDiagnostics, PlaybackState, RawScreenshot,
    RenderTargetSize, RenderUpdate, RenderUpdateHandle, SeekUnderWay, SubtitleLayout, Track,
    TrackKind, VideoDimensions, WaylandDmabufTarget, WaylandPresentationFeedback,
    audio_device_observation_available, current_gl_renderer, current_render_target_size,
    edl_restricts_callbacks, error_description, resolve_render_target_size, software_render_format,
};
pub use player::{
    MARKER_THUMB_HEIGHT, MARKER_THUMB_WIDTH, POSTER_HEIGHT, POSTER_WIDTH, PosterSample,
    decode_frame_at, decode_history_poster, history_poster_key, sample_history_poster,
};
