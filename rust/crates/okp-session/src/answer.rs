//! What a session and its parts answer, and the media source they are asked about. The parts
//! that also work without the session itself (karaoke, for the Windows shell) need these
//! alone, so they are apart from [`crate::protocol`], which offers them too.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[cfg(feature = "engine")]
use crate::protocol::{
    ChaptersActionResult, ClipExportActionResult, HistoryActionResult, ScreenshotActionResult,
    SeekDetailsActionResult, SubtitleActionResult,
};
use crate::save_video::SaveVideoActionResult;

/// A media source: a local path or a URL. URLs are handed to the engine as they
/// are; nothing resolves them yet.
///
/// Build a local source with [`MediaSource::local`] and read its path back with
/// [`MediaSource::local_path`]: a path that is not valid UTF-8 keeps its exact
/// bytes in `path_bytes` ([`crate::wire_path`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaSource {
    pub kind: SourceKind,
    /// The URL, or the local path as text (lossy when `path_bytes` is set).
    pub location: String,
    /// Unix only: the exact bytes of a local path that is not valid UTF-8.
    /// Absent for every other source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Local,
    Url,
}

impl MediaSource {
    /// A local file, carried losslessly even when its path is not valid UTF-8.
    pub fn local(path: &Path) -> Self {
        let (location, path_bytes) = crate::wire_path::encode(path);
        Self {
            kind: SourceKind::Local,
            location,
            path_bytes,
        }
    }

    /// A URL, handed to the engine as it is.
    pub fn url(url: impl Into<String>) -> Self {
        Self {
            kind: SourceKind::Url,
            location: url.into(),
            path_bytes: None,
        }
    }

    /// The exact local path of a local source; `None` for a URL.
    pub fn local_path(&self) -> Option<PathBuf> {
        (self.kind == SourceKind::Local)
            .then(|| crate::wire_path::decode(&self.location, self.path_bytes.as_deref()))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DispatchResult {
    /// Validated and handed to the engine. A later `error` event with the same
    /// `request_id` reports an asynchronous engine failure.
    Accepted { request_id: u64 },
    /// Valid, but it would change nothing; nothing reached the engine.
    NoOp {},
    /// Refused; nothing reached the engine.
    Rejected {
        reason: RejectReason,
        message: String,
    },
    /// Validated, but the engine refused it immediately. The session state has
    /// already absorbed the failure.
    Failed { request_id: u64, message: String },
    /// An invoked registry command the shell carries out itself. The session
    /// found it available; nothing reached the engine.
    Perform {},
    /// The answer to a `history` command.
    #[cfg(feature = "engine")]
    History { result: HistoryActionResult },
    /// The answer to a bookmark mutation inside a `chapters` command.
    #[cfg(feature = "engine")]
    Chapters { result: ChaptersActionResult },
    /// The answer to a `seek_details` command.
    #[cfg(feature = "engine")]
    SeekDetails { result: SeekDetailsActionResult },
    /// The answer to a `screenshot` command.
    #[cfg(feature = "engine")]
    Screenshot { result: ScreenshotActionResult },
    /// The answer to a `clip_export` command.
    #[cfg(feature = "engine")]
    ClipExport { result: ClipExportActionResult },
    /// The answer to a `subtitles` command.
    #[cfg(feature = "engine")]
    Subtitles { result: SubtitleActionResult },
    /// The answer to a `save_video` command.
    SaveVideo { result: SaveVideoActionResult },
    /// Carried out by the session itself (a playlist edit, or an open whose
    /// folders are being read); nothing reached the engine yet. Events report
    /// the effect.
    Applied {},
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    /// The command needs loaded media and there is none.
    NoActiveMedia,
    /// A number in the command is NaN or infinite.
    NotFinite,
    /// The document is not valid JSON or not a known command or query.
    Malformed,
    /// The envelope carries a `schema_version` this session does not speak.
    UnsupportedSchemaVersion,
    /// The C caller passed a null pointer or text that is not UTF-8, or
    /// `add_subtitle` named a file that is not a subtitle.
    InvalidArgument,
    /// `invoke_command` named an id that is not in the registry.
    UnknownCommand,
    /// `invoke_command` named a command this shell cannot run.
    Unavailable,
}
