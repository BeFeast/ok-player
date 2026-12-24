//! Karaoke ([`okp_session::karaoke`]) for a shell with an engine of its own: the Windows
//! shell (#1524). The coordinator talks to the separation service, keeps finished songs,
//! decides what the viewer may do, and says which commands the engine has to carry out. The
//! shell names the song that plays, passes on the engine's track list and shows the view. It
//! needs no libmpv.

use okp_core::karaoke::{KaraokeCache, KaraokeTokenEdit, cache_key};
use okp_core::playback_failure::is_audio_graph_failure;
use okp_core::player::{EngineTrack, TrackKind};
use okp_core::settings_store::SettingsStore;
use okp_core::viewer_file::FileProblem;
use okp_session::answer::{DispatchResult, MediaSource};
use okp_session::karaoke::{
    KaraokeAction, KaraokeMode, KaraokeServiceView, KaraokeView, SessionKaraoke,
};
use serde::{Deserialize, Serialize};
use std::ffi::{CStr, CString, c_char};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// The service and the vocal level, in the `lyrics` section of the shared settings schema.
/// Not in `settings.json`: the Windows shell keeps that in memory and replaces it as a whole.
const SETTINGS: &str = "karaoke.json";

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Leave,
    Observe {
        /// The song that plays, or null when it is no song.
        path: Option<String>,
        title: Option<String>,
        private: bool,
    },
    Private {
        private: bool,
    },
    Start,
    Cancel,
    SetMode {
        mode: KaraokeMode,
    },
    SetVocalLevel {
        level: u8,
    },
    Poll,
    EngineLog {
        line: String,
    },
    SaveService {
        service_url: String,
        /// Replaces the saved token; null keeps it.
        token: Option<String>,
        remove_token: bool,
    },
    TestConnection,
    Cached {
        paths: Vec<String>,
    },
    ClearCache,
    Close {
        limit_ms: u64,
    },
}

#[derive(Serialize)]
struct Reply {
    view: KaraokeView,
    service: KaraokeServiceView,
    /// For the engine, at once and in this order.
    commands: Vec<Vec<String>>,
    /// Ask again soon: something still runs, or the engine has yet to list a track.
    pending: bool,
    lyrics_file: Option<PathBuf>,
    /// Why the request was refused, or what it has done, for the viewer.
    notice: Option<String>,
    refused: bool,
    /// The answer to `cached`, one for each path.
    cached: Vec<bool>,
}

/// The part of mpv's `track-list` that matters here.
#[derive(Deserialize)]
struct ListedTrack {
    id: i64,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    selected: bool,
    #[serde(default)]
    external: bool,
    title: Option<String>,
}

fn audio_tracks(json: &str) -> Option<Vec<EngineTrack>> {
    let listed: Vec<ListedTrack> = serde_json::from_str(json).ok()?;
    Some(
        listed
            .into_iter()
            .filter(|track| track.kind == "audio")
            .map(|track| EngineTrack {
                id: track.id,
                kind: TrackKind::Audio,
                selected: track.selected,
                external: track.external,
                external_filename: None,
                default: false,
                title: track.title,
                lang: None,
                codec: None,
                audio_channels: None,
            })
            .collect(),
    )
}

/// The karaoke coordinator of one shell process.
pub struct OkpKaraoke {
    karaoke: Mutex<SessionKaraoke>,
    settings: PathBuf,
    /// Why the shell shows no settings although there is a file.
    problem: Option<FileProblem>,
    cache: KaraokeCache,
}

impl OkpKaraoke {
    fn open(directory: &Path, cache: PathBuf, ffmpeg: Option<PathBuf>) -> Self {
        let settings = directory.join(SETTINGS);
        let saved = SettingsStore::open_at(settings.clone());
        let stems = KaraokeCache::new(&cache);
        stems.remove_unfinished();
        let mut karaoke = SessionKaraoke::new(
            // The shell polls while anything runs.
            Arc::new(|| {}),
            Some(cache),
            saved.karaoke_service_url(),
            saved.karaoke_service_token(),
            saved.karaoke_vocal_level(),
        );
        karaoke.set_ffmpeg(ffmpeg);
        Self {
            karaoke: Mutex::new(karaoke),
            settings,
            problem: saved.problem(),
            cache: stems,
        }
    }

    fn lock(&self) -> MutexGuard<'_, SessionKaraoke> {
        self.karaoke.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn perform(&self, request: Request, tracks: Option<&[EngineTrack]>) -> Reply {
        let mut cached = Vec::new();
        let mut done = Ok(None);
        // These two wait for the disk only, so nothing else has to wait for them.
        match &request {
            Request::Cached { paths } => {
                cached = paths
                    .iter()
                    .map(|path| self.cache.has(Path::new(path)))
                    .collect();
            }
            Request::ClearCache => {
                let (in_use, in_work) = {
                    let mut karaoke = self.lock();
                    karaoke.poll();
                    (karaoke.stems_in_use(), karaoke.song_in_work())
                };
                // Its download may end while the others are being removed.
                let in_work = in_work.and_then(|song| cache_key(&song).ok());
                done = self.clear(in_use, in_work.map(|key| self.cache.entry_dir(&key)));
            }
            _ => {}
        }
        let mut karaoke = self.lock();
        match request {
            Request::Cached { .. } | Request::ClearCache | Request::Poll => {}
            Request::Leave => {
                karaoke.begin_source();
            }
            Request::Observe {
                path,
                title,
                private,
            } => {
                let source = path.map(|path| {
                    if path.contains("://") {
                        MediaSource::url(path)
                    } else {
                        MediaSource::local(Path::new(&path))
                    }
                });
                karaoke.observe(source.as_ref(), source.is_some(), title.as_deref(), private);
            }
            Request::Private { private } => {
                karaoke.set_private(private);
            }
            Request::Start => done = act(&mut karaoke, &KaraokeAction::Start {}),
            Request::Cancel => done = act(&mut karaoke, &KaraokeAction::Cancel {}),
            Request::SetMode { mode } => {
                done = act(&mut karaoke, &KaraokeAction::SetMode { mode });
            }
            Request::SetVocalLevel { level } => {
                done = act(&mut karaoke, &KaraokeAction::SetVocalLevel { level });
                if done.is_ok() {
                    // It holds until the player closes even when it cannot be saved.
                    let _ = SettingsStore::edit_karaoke_vocal_level_at(self.settings_path(), level);
                }
            }
            Request::EngineLog { line } => {
                if is_audio_graph_failure(&line) {
                    karaoke.graph_failed(&line);
                }
            }
            Request::SaveService {
                service_url,
                token,
                remove_token,
            } => {
                let token = match token.filter(|token| !token.trim().is_empty()) {
                    _ if remove_token => KaraokeTokenEdit::Clear {},
                    Some(token) => KaraokeTokenEdit::Set { token },
                    None => KaraokeTokenEdit::Keep {},
                };
                done = self.save_service(&mut karaoke, service_url, token);
            }
            Request::TestConnection => {
                done = act(&mut karaoke, &KaraokeAction::TestConnection {});
            }
            Request::Close { limit_ms } => {
                karaoke.shutdown(Duration::from_millis(limit_ms));
            }
        }
        karaoke.poll();
        let commands = tracks
            .and_then(|tracks| karaoke.plan(tracks))
            .map(|step| step.command())
            .into_iter()
            .collect();
        let (view, service) = (karaoke.view(), karaoke.service_view());
        Reply {
            pending: view.can_cancel || !service.can_test || karaoke.engine_pending(),
            lyrics_file: karaoke.lyrics_file().map(Path::to_owned),
            view,
            service,
            commands,
            refused: done.is_err(),
            notice: done.unwrap_or_else(Some),
            cached,
        }
    }

    /// The settings file to edit. One that was damaged at the start is copied and replaced first.
    fn settings_path(&self) -> PathBuf {
        if self.problem == Some(FileProblem::Damaged) {
            return SettingsStore::open_at(self.settings.clone()).path_for_edit();
        }
        self.settings.clone()
    }

    fn save_service(
        &self,
        karaoke: &mut SessionKaraoke,
        service_url: String,
        token: KaraokeTokenEdit,
    ) -> Result<Option<String>, String> {
        if matches!(self.problem, Some(FileProblem::Unread | FileProblem::Newer)) {
            // The address in the file is not the one the viewer saw and edited.
            return Err(
                "The karaoke settings could not be read. Restart OK Player and try again"
                    .to_owned(),
            );
        }
        SettingsStore::edit_karaoke_service_at(self.settings_path(), &service_url, &token)
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::InvalidInput => error.to_string(),
                _ => format!("Could not save the karaoke service: {error}"),
            })?;
        act(karaoke, &KaraokeAction::SaveService { service_url, token })
    }

    fn clear(
        &self,
        in_use: Option<PathBuf>,
        in_work: Option<PathBuf>,
    ) -> Result<Option<String>, String> {
        let kept = in_use.is_some();
        let keep: Vec<_> = in_use.into_iter().chain(in_work).collect();
        let removed = self
            .cache
            .clear(&keep)
            .map_err(|error| format!("Some karaoke tracks could not be removed: {error}"))?;
        let removed = match removed {
            0 => "No karaoke tracks to remove".to_owned(),
            1 => "Karaoke of 1 song removed".to_owned(),
            count => format!("Karaoke of {count} songs removed"),
        };
        Ok(Some(if kept {
            format!("{removed}. The song that plays keeps its own.")
        } else {
            removed
        }))
    }
}

fn act(karaoke: &mut SessionKaraoke, action: &KaraokeAction) -> Result<Option<String>, String> {
    match karaoke.dispatch(action).0 {
        DispatchResult::Rejected { message, .. } => Err(message),
        _ => Ok(None),
    }
}

unsafe fn text<'a>(pointer: *const c_char) -> Option<&'a str> {
    if pointer.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(pointer) }.to_str().ok()
}

/// Open the coordinator. It keeps `karaoke.json`, with the service and its token, in
/// `directory`, and finished songs in `karaoke` in `cache_directory`. `ffmpeg` is the program
/// that makes large files smaller before they are sent; null looks for one on `PATH`. Waits
/// for the disk. Release it with `okp_karaoke_free`.
///
/// # Safety
/// Each argument must be null or a valid NUL-terminated path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_karaoke_new(
    directory: *const c_char,
    cache_directory: *const c_char,
    ffmpeg: *const c_char,
) -> *mut OkpKaraoke {
    let (directory, cache, ffmpeg) =
        unsafe { (text(directory), text(cache_directory), text(ffmpeg)) };
    match (directory, cache) {
        (Some(directory), Some(cache)) if !directory.is_empty() && !cache.is_empty() => {
            Box::into_raw(Box::new(OkpKaraoke::open(
                Path::new(directory),
                PathBuf::from(cache),
                ffmpeg.map(PathBuf::from),
            )))
        }
        _ => ptr::null_mut(),
    }
}

/// Perform one step. `request` is a JSON object with `op`:
///
/// - `leave`: another file is about to be opened, or this one closed. Call it before the
///   engine is told, so that no command meant for the old file reaches the new one.
/// - `observe` (`path`, `title`, `private`): the song that is loaded; a null `path` when it is
///   not a song. Repeat it as often as you like.
/// - `private` (`private`): the private session began or ended.
/// - `start`, `cancel`, `set_mode` (`mode`: `original` or `instrumental`), `set_vocal_level`
///   (`level` in percent): what the viewer asked for. Only `start` sends the file.
/// - `poll`: what happened since the last step.
/// - `engine_log` (`line`): a warning or an error of the engine, as `prefix: text`.
/// - `save_service` (`service_url`, `token` or null, `remove_token`), `test_connection`.
/// - `cached` (`paths`): which of these files have finished karaoke.
/// - `clear_cache`: remove finished songs, except the one that plays.
/// - `close` (`limit_ms`): the player exits. Cancels the job, and waits until the service
///   knows and the unfinished files are gone. The coordinator can be used afterwards.
///
/// `tracks` is mpv's `track-list` as JSON, read after the last `leave`, or null. Without it
/// the reply has no commands.
///
/// The reply is `{"view", "service", "commands", "pending", "lyrics_file", "notice",
/// "refused", "cached"}`: a `KaraokeView`, a `KaraokeServiceView`, the mpv commands to carry
/// out at once, whether to `poll` again soon, the lyrics that came with the song, and a text
/// for the viewer. Null for a request that is not valid. No step but `close` waits for the
/// network, but some wait for the disk. Never log a request: it may carry the token. Release a
/// reply with `okp_string_free`.
///
/// # Safety
/// `handle` must be null or a live handle, not freed during the call. `request` and `tracks`
/// must be null or valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_karaoke_request(
    handle: *const OkpKaraoke,
    request: *const c_char,
    tracks: *const c_char,
) -> *mut c_char {
    let (Some(handle), Some(request)) = (unsafe { handle.as_ref() }, unsafe { text(request) })
    else {
        return ptr::null_mut();
    };
    let Ok(request) = serde_json::from_str::<Request>(request) else {
        return ptr::null_mut();
    };
    let tracks = unsafe { text(tracks) }.and_then(audio_tracks);
    serde_json::to_string(&handle.perform(request, tracks.as_deref()))
        .ok()
        .and_then(|reply| CString::new(reply).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// Release the coordinator. Cancels a job that still runs, without waiting for it. A null
/// pointer is ignored.
///
/// # Safety
/// `handle` must be null or a handle from `okp_karaoke_new` that no call still uses.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_karaoke_free(handle: *mut OkpKaraoke) {
    if !handle.is_null() {
        let handle = unsafe { Box::from_raw(handle) };
        handle.lock().shutdown(Duration::ZERO);
    }
}

#[cfg(test)]
mod tests;
