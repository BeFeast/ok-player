//! Add sidecars, and set the layout of the subtitles, while mpv has the demuxer open and before it
//! selects tracks.

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};

use okp_core::subtitle_sidecars;

use crate::ffi;
use crate::player::{RawReader, Track, TrackKind, path_to_cstring};
use crate::subtitle_layout::{self, LayoutRecord};

// Keep the user overrides independent in the hook's reply userdata.
const SUBTITLES: u64 = 1;
const AUDIO: u64 = 2;
const LAYOUT: u64 = 4;

pub(crate) fn register(
    handle: NonNull<ffi::mpv_handle>,
    subtitles: bool,
    audio: bool,
    layout: bool,
) -> bool {
    let kinds = [(subtitles, SUBTITLES), (audio, AUDIO), (layout, LAYOUT)]
        .iter()
        .fold(
            0,
            |kinds, (on, kind)| if *on { kinds | kind } else { kinds },
        );
    if kinds == 0 {
        return false;
    }
    let result = unsafe { ffi::mpv_hook_add(handle.as_ptr(), kinds, c"on_preloaded".as_ptr(), 0) };
    if result < 0 {
        eprintln!("[okp-mpv] could not register sidecar hook ({result})");
    }
    result >= 0
}

/// mpv holds the film until its hook continues, so that happens on every way out, a panic included.
struct Held<'a>(&'a RawReader, u64);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        unsafe { ffi::mpv_hook_continue(self.0.handle().as_ptr(), self.1) };
    }
}

pub(crate) fn handle_hook(
    reader: &RawReader,
    event: &ffi::mpv_event,
    auto_load_subtitles: bool,
    record: &LayoutRecord,
) {
    if let Some(hook) = unsafe { event.data.cast::<ffi::mpv_event_hook>().as_ref() } {
        let _held = Held(reader, hook.id);
        if event.reply_userdata == crate::player::jellyfin::LOAD_HOOK {
            crate::player::jellyfin::prepare_load(reader);
            return;
        }
        let subtitles = event.reply_userdata & SUBTITLES != 0 && auto_load_subtitles;
        let audio = event.reply_userdata & AUDIO != 0;
        let offered = if subtitles || audio {
            load(reader, subtitles, audio)
        } else {
            Vec::new()
        };
        // After the files beside the film: libmpv prefers those.
        if event.reply_userdata & LAYOUT != 0 {
            subtitle_layout::prepare(reader, record, &offered);
        }
    }
}

/// Returns the subtitles that are only offered: libmpv does not turn them on for being files.
fn load(reader: &RawReader, subtitles: bool, audio: bool) -> Vec<PathBuf> {
    let mut offered = Vec::new();
    let Some(path) = reader.path() else {
        return offered;
    };
    if path.contains("://")
        || reader.get_flag("options/autoload-files").ok().flatten() == Some(false)
    {
        return offered;
    }
    let native_off = |option| reader.get_string(option).ok().flatten().as_deref() == Some("no");
    let subtitles = subtitles && native_off("options/sub-auto");
    let audio = audio
        && native_off("options/audio-file-auto")
        && reader
            .get_flag("option-info/audio-file-auto/set-locally")
            .ok()
            .flatten()
            != Some(true);
    let sidecars = subtitle_sidecars::discover_tracks(Path::new(&path), subtitles, audio);
    if sidecars.subtitles.is_empty() && sidecars.audio.is_empty() {
        return offered;
    }
    // File-local sub-files/audio-files may already have loaded a path.
    let existing = reader.tracks().unwrap_or_default();
    if !sidecars.audio.is_empty() {
        add(
            reader,
            &existing,
            sidecars.audio,
            TrackKind::Audio,
            &mut offered,
        );
    }
    if !sidecars.subtitles.is_empty()
        && let Some(sid) = reader.get_string("options/sid").ok().flatten()
    {
        let subtitles = sidecars.subtitles;
        add(
            reader,
            &existing,
            subtitles,
            TrackKind::Subtitle,
            &mut offered,
        );
        // Restore auto/Off/the requested ID before mpv selects tracks using slang.
        if let Err(error) = reader.set_string_property("options/sid", &sid) {
            eprintln!("[okp-mpv] could not restore subtitle selection: {error}");
        }
    }
    offered
}

fn add(
    reader: &RawReader,
    existing: &[Track],
    mut sidecars: Vec<subtitle_sidecars::Sidecar>,
    kind: TrackKind,
    offered: &mut Vec<PathBuf>,
) {
    let (command, flag, languages, untagged) = match kind {
        // "auto" removes mpv's external-track priority. Keep the embedded
        // audio by default while still honoring a requested aid or alang.
        TrackKind::Audio => (c"audio-add", c"auto", "options/alang", ""),
        // "select" retains the subtitle fallback and only updates sid here.
        TrackKind::Subtitle => (c"sub-add", c"select", "options/slang", "und"),
    };
    let preferred = reader
        .get_string(languages)
        .ok()
        .flatten()
        .unwrap_or_default();
    // A subtitle that the viewer opened with the film stays on.
    if kind == TrackKind::Subtitle && !existing.iter().any(|it| it.kind == kind && it.external) {
        subtitle_sidecars::prefer_language(&mut sidecars, &preferred);
    }
    for sidecar in sidecars {
        if existing.iter().any(|track| {
            track.kind == kind
                && track.external_filename.as_deref().map(Path::new) == Some(sidecar.path.as_path())
        }) {
            continue;
        }
        let language = sidecar
            .language
            .map_or(untagged, |language| language.code(&preferred));
        let (Ok(path), Ok(title), Ok(language)) = (
            path_to_cstring(&sidecar.path),
            CString::new(sidecar.title),
            CString::new(language),
        ) else {
            continue;
        };
        // As for audio: such a track does not come on for being external. A file beside the film
        // does, whatever its language; `prefer_language` has seen to that above.
        let flag = if sidecar.offered_only { c"auto" } else { flag };
        if sidecar.offered_only && kind == TrackKind::Subtitle {
            offered.push(sidecar.path.clone());
        }
        let args = [
            command.as_ptr(),
            path.as_ptr(),
            flag.as_ptr(),
            title.as_ptr(),
            language.as_ptr(),
            ptr::null(),
        ];
        let load = || unsafe { ffi::mpv_command(reader.handle().as_ptr(), args.as_ptr()) };
        match kind {
            TrackKind::Subtitle => crate::subtitle_charset::adding(reader, &sidecar.path, load),
            TrackKind::Audio => load(),
        };
    }
    if kind == TrackKind::Audio && preferred.is_empty() {
        preserve_main_audio(reader, existing);
    }
}

// An M4A can carry a default disposition even when the movie's audio has
// none. "auto" cancels the external-track priority, but not that disposition.
// Resolve this tie only for this file and never override an explicit selection.
fn preserve_main_audio(reader: &RawReader, existing: &[Track]) {
    let mut audio = existing
        .iter()
        .filter(|track| track.kind == TrackKind::Audio);
    let Some(main) = audio.clone().next() else {
        return;
    };
    if audio.any(|track| track.external || track.default)
        || reader.get_string("options/aid").ok().flatten().as_deref() != Some("auto")
    {
        return;
    }
    let external_default = reader.tracks().is_ok_and(|tracks| {
        tracks
            .iter()
            .any(|track| track.kind == TrackKind::Audio && track.external && track.default)
    });
    if external_default
        && let Err(error) =
            reader.set_string_property("file-local-options/aid", &main.id.to_string())
    {
        eprintln!("[okp-mpv] could not keep the movie's audio track: {error}");
    }
}
