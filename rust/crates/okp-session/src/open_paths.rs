//! What a shell opens: the file types its open panel offers, and what a set of
//! local paths does when they arrive from an open panel, a drop onto the window
//! or the system's open events (Finder's Open With, a drop on the Dock icon).
//!
//! Both answers use okp-core's rules (`media_formats`) and the playlist's, so a
//! shell keeps no extension lists of its own. Neither touches the filesystem:
//! which paths are folders is the shell's to say (it has the file URLs), and a
//! folder goes to the playlist, which reads it on a scan thread
//! (`playlist::scan`), so a sleeping network mount never holds a query.
//!
//! A shell that drives its own engine (Linux GTK, #993) asks [`plan_local`] with
//! exact paths; the session's `open_paths` query is the same plan as JSON.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use okp_core::media_formats;
use serde::{Deserialize, Serialize};

use crate::playlist::scan::{PLAYLIST_EXTENSIONS, is_playlist_file};
use crate::protocol::{MediaSource, Status};

/// The file types an open panel offers, by kind: lowercase extensions without
/// the leading dot, in okp-core's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFormats {
    pub video: Vec<String>,
    pub audio: Vec<String>,
    pub subtitle: Vec<String>,
    /// Playlist files: M3U and M3U8.
    pub playlist: Vec<String>,
}

impl OpenFormats {
    /// The types of `media_formats` and the playlist files the playlist reads.
    #[must_use]
    pub fn current() -> Self {
        fn bare(extensions: &[&str]) -> Vec<String> {
            extensions
                .iter()
                .map(|extension| extension.trim_start_matches('.').to_owned())
                .collect()
        }
        Self {
            video: bare(media_formats::VIDEO_EXTENSIONS),
            audio: bare(media_formats::AUDIO_EXTENSIONS),
            subtitle: bare(media_formats::SUBTITLE_EXTENSIONS),
            playlist: bare(&PLAYLIST_EXTENSIONS),
        }
    }
}

/// What opening a set of local paths does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OpenPlan {
    /// Replace the playlist with these sources, in the given order, through the
    /// playlist's `open`: media files, folders and M3U files. Subtitle files
    /// are retained for loading after the first media; other files are left out.
    Open {
        sources: Vec<MediaSource>,
        /// External subtitles to load once the first opened media has loaded.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        subtitles: Vec<String>,
    },
    /// Only subtitle files, while media is loaded: load them onto that media.
    AddSubtitles { paths: Vec<String> },
    /// Nothing to open: no media file, folder or M3U file, and no subtitle file
    /// to load onto playing media.
    Nothing {},
}

/// What a shell knows about folders among the paths it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folders<'a> {
    /// These paths are folders, whatever their names look like, and no other is.
    Known(&'a [PathBuf]),
    /// Nobody has looked: asking the disk could hold the shell's window on a
    /// sleeping network mount (#1031). A path whose name says nothing stays a
    /// source, because it may be a folder;
    /// [`SessionPlaylist::open`](crate::playlist::SessionPlaylist::open) reads it
    /// off the shell's thread and leaves it out when it is not one.
    Unread,
}

/// [`OpenPlan`] in exact local paths, which need not be UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalOpenPlan {
    /// Replace the playlist with these sources and load the subtitles once the
    /// first opened media has loaded.
    Open {
        sources: Vec<PathBuf>,
        subtitles: Vec<PathBuf>,
    },
    /// Load these subtitle files onto the loaded media.
    AddSubtitles { paths: Vec<PathBuf> },
    /// Nothing to open.
    Nothing,
}

/// What opening `paths` does. A path opens when okp-core's rules name it a media
/// file, when it is an M3U file, or when it is, or may be, a folder (`folders`).
/// Anything else, such as a document or an archive, is left out, so a drop of
/// only such files opens nothing and the media that plays goes on. Subtitle files
/// alone are loaded when media is there to take them (`media_loaded`). The given
/// order is kept and repeated paths count once.
#[must_use]
pub fn plan_local(paths: &[PathBuf], folders: Folders<'_>, media_loaded: bool) -> LocalOpenPlan {
    // Sets, because a selection can hold thousands of files.
    let known: HashSet<&Path> = match folders {
        Folders::Known(folders) => folders.iter().map(PathBuf::as_path).collect(),
        Folders::Unread => HashSet::new(),
    };
    let mut seen = HashSet::with_capacity(paths.len());
    let mut sources = Vec::new();
    let mut subtitles = Vec::new();
    for path in paths {
        if path.as_os_str().is_empty() || !seen.insert(path.as_path()) {
            continue;
        }
        if known.contains(path.as_path()) {
            sources.push(path.clone());
        } else if media_formats::is_subtitle(path) {
            subtitles.push(path.clone());
        } else if media_formats::is_media(path)
            || is_playlist_file(path)
            || folders == Folders::Unread
        {
            sources.push(path.clone());
        }
    }
    if !sources.is_empty() {
        LocalOpenPlan::Open { sources, subtitles }
    } else if !subtitles.is_empty() && media_loaded {
        LocalOpenPlan::AddSubtitles { paths: subtitles }
    } else {
        LocalOpenPlan::Nothing
    }
}

/// [`plan_local`] for the `open_paths` query, while the session is in `status`:
/// media takes subtitles while it is playing or paused.
#[must_use]
pub fn plan(paths: &[String], folders: &[String], status: Status) -> OpenPlan {
    fn exact(paths: &[String]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }
    // The paths came in as strings, so nothing is lost on the way back.
    fn text(paths: Vec<PathBuf>) -> Vec<String> {
        paths
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }
    let media_loaded = matches!(status, Status::Playing | Status::Paused);
    match plan_local(&exact(paths), Folders::Known(&exact(folders)), media_loaded) {
        LocalOpenPlan::Open { sources, subtitles } => OpenPlan::Open {
            sources: sources
                .iter()
                .map(|path| MediaSource::local(path))
                .collect(),
            subtitles: text(subtitles),
        },
        LocalOpenPlan::AddSubtitles { paths } => OpenPlan::AddSubtitles { paths: text(paths) },
        LocalOpenPlan::Nothing => OpenPlan::Nothing {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SourceKind;

    fn paths(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn local(location: &str) -> MediaSource {
        MediaSource {
            kind: SourceKind::Local,
            location: location.to_owned(),
            path_bytes: None,
        }
    }

    #[test]
    fn several_files_open_as_one_playlist_in_the_given_order() {
        let plan = plan(
            &paths(&["/m/b.mkv", "/m/a.mp3", "/m/b.mkv"]),
            &[],
            Status::Idle,
        );
        assert_eq!(
            plan,
            OpenPlan::Open {
                subtitles: Vec::new(),
                sources: vec![local("/m/b.mkv"), local("/m/a.mp3")]
            }
        );
    }

    #[test]
    fn a_folder_and_a_playlist_file_go_to_the_playlist_unread() {
        // Neither is read here: the playlist lists the folder and reads the
        // M3U file on its scan thread.
        assert_eq!(
            plan(&paths(&["/m/Show"]), &paths(&["/m/Show"]), Status::Playing),
            OpenPlan::Open {
                subtitles: Vec::new(),
                sources: vec![local("/m/Show")]
            }
        );
        assert_eq!(
            plan(&paths(&["/m/queue.M3U8"]), &[], Status::Idle),
            OpenPlan::Open {
                subtitles: Vec::new(),
                sources: vec![local("/m/queue.M3U8")]
            }
        );
        // The shell's word decides a folder, whatever its name looks like.
        assert_eq!(
            plan(
                &paths(&["/m/Extras.srt"]),
                &paths(&["/m/Extras.srt"]),
                Status::Idle
            ),
            OpenPlan::Open {
                subtitles: Vec::new(),
                sources: vec![local("/m/Extras.srt")]
            }
        );
    }

    #[test]
    fn files_that_are_neither_media_nor_playlists_open_nothing() {
        // A document, an archive or a path the shell does not know as a folder
        // would replace what plays with an open that finds nothing.
        for status in [Status::Idle, Status::Playing] {
            assert_eq!(
                plan(&paths(&["/m/doc.pdf"]), &[], status),
                OpenPlan::Nothing {},
                "{status:?}"
            );
            assert_eq!(
                plan(
                    &paths(&["/m/doc.pdf", "/m/notes.zip", "/m/Show"]),
                    &[],
                    status
                ),
                OpenPlan::Nothing {},
                "{status:?}"
            );
        }
        // Next to media they are left out.
        assert_eq!(
            plan(&paths(&["/m/doc.pdf", "/m/film.mkv"]), &[], Status::Playing),
            OpenPlan::Open {
                subtitles: Vec::new(),
                sources: vec![local("/m/film.mkv")]
            }
        );
        // A subtitle next to them still loads onto playing media.
        assert_eq!(
            plan(&paths(&["/m/doc.pdf", "/m/film.srt"]), &[], Status::Playing),
            OpenPlan::AddSubtitles {
                paths: paths(&["/m/film.srt"])
            }
        );
    }

    #[test]
    fn subtitles_alone_load_onto_media_that_plays_or_is_paused() {
        let dropped = paths(&["/m/film.en.srt", "/m/film.ASS", "/m/film.en.srt"]);
        let expected = OpenPlan::AddSubtitles {
            paths: paths(&["/m/film.en.srt", "/m/film.ASS"]),
        };
        assert_eq!(plan(&dropped, &[], Status::Playing), expected);
        assert_eq!(plan(&dropped, &[], Status::Paused), expected);
    }

    #[test]
    fn subtitles_alone_do_nothing_without_loaded_media() {
        for status in [Status::Idle, Status::Opening, Status::Ended] {
            assert_eq!(
                plan(&paths(&["/m/film.srt"]), &[], status),
                OpenPlan::Nothing {},
                "{status:?}"
            );
        }
    }

    #[test]
    fn mixed_selections_retain_each_subtitle_in_order() {
        assert_eq!(
            plan(
                &paths(&[
                    "/m/film.srt",
                    "/m/film.mkv",
                    "/m/film.srt",
                    "/m/film.de.ass"
                ]),
                &[],
                Status::Playing
            ),
            OpenPlan::Open {
                subtitles: paths(&["/m/film.srt", "/m/film.de.ass"]),
                sources: vec![local("/m/film.mkv")]
            }
        );
    }

    #[test]
    fn no_paths_do_nothing() {
        assert_eq!(plan(&[], &[], Status::Playing), OpenPlan::Nothing {});
        assert_eq!(
            plan(&paths(&[""]), &paths(&[""]), Status::Playing),
            OpenPlan::Nothing {}
        );
    }

    fn exact(items: &[&str]) -> Vec<PathBuf> {
        items.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn a_name_that_says_nothing_may_be_a_folder_nobody_has_read() {
        let picked = exact(&["/m/Show", "/m/film.srt", "/m/doc.pdf", "/m/Show"]);
        for media_loaded in [false, true] {
            assert_eq!(
                plan_local(&picked, Folders::Unread, media_loaded),
                LocalOpenPlan::Open {
                    sources: exact(&["/m/Show", "/m/doc.pdf"]),
                    subtitles: exact(&["/m/film.srt"]),
                }
            );
        }
        // Once the shell knows its folders, neither name is one.
        assert_eq!(
            plan_local(&picked, Folders::Known(&[]), true),
            LocalOpenPlan::AddSubtitles {
                paths: exact(&["/m/film.srt"])
            }
        );
        assert_eq!(
            plan_local(&picked, Folders::Known(&[]), false),
            LocalOpenPlan::Nothing
        );
    }

    #[test]
    fn subtitles_alone_need_loaded_media_in_a_shell_with_unread_folders() {
        let subtitles = exact(&["/m/film.srt"]);
        assert_eq!(
            plan_local(&subtitles, Folders::Unread, true),
            LocalOpenPlan::AddSubtitles {
                paths: subtitles.clone()
            }
        );
        assert_eq!(
            plan_local(&subtitles, Folders::Unread, false),
            LocalOpenPlan::Nothing
        );
        for nothing in [exact(&[]), exact(&[""])] {
            assert_eq!(
                plan_local(&nothing, Folders::Unread, true),
                LocalOpenPlan::Nothing
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn paths_that_are_not_utf8_stay_exact_and_apart() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let path = |bytes: &[u8]| PathBuf::from(OsStr::from_bytes(bytes));
        // Both films read the same once their names are made text.
        let films = vec![path(b"/m/caf\xe9.mkv"), path(b"/m/caf\xe8.mkv")];
        let subtitle = path(b"/m/caf\xe9.srt");
        let mut picked = films.clone();
        picked.push(subtitle.clone());
        assert_eq!(
            plan_local(&picked, Folders::Unread, false),
            LocalOpenPlan::Open {
                sources: films,
                subtitles: vec![subtitle],
            }
        );
    }

    #[test]
    fn the_formats_are_the_core_lists_without_dots() {
        let formats = OpenFormats::current();
        assert_eq!(formats.video.len(), media_formats::VIDEO_EXTENSIONS.len());
        assert_eq!(formats.audio.len(), media_formats::AUDIO_EXTENSIONS.len());
        assert_eq!(
            formats.subtitle.len(),
            media_formats::SUBTITLE_EXTENSIONS.len()
        );
        for extension in ["mkv", "webm", "mp4"] {
            assert!(formats.video.iter().any(|known| known == extension));
        }
        for extension in ["mp3", "flac"] {
            assert!(formats.audio.iter().any(|known| known == extension));
        }
        assert!(formats.subtitle.iter().any(|known| known == "srt"));
        assert_eq!(formats.playlist, ["m3u", "m3u8"]);
        for (kind, list) in [
            ("video", &formats.video),
            ("audio", &formats.audio),
            ("subtitle", &formats.subtitle),
        ] {
            for extension in list {
                assert!(
                    !extension.starts_with('.') && *extension == extension.to_ascii_lowercase(),
                    "{kind} .{extension}"
                );
                // Each listed type is what the core rule recognises.
                let path = format!("/m/file.{extension}");
                let recognised = match kind {
                    "subtitle" => media_formats::is_subtitle(&path),
                    _ => media_formats::is_media(&path),
                };
                assert!(recognised, "{kind} .{extension}");
            }
        }
        for extension in &formats.playlist {
            assert!(is_playlist_file(Path::new(&format!("/m/list.{extension}"))));
        }
    }
}
