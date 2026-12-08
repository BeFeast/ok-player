//! The GTK shell's watch history: the `okp-session` [`HistoryStore`] in the Linux XDG
//! state directory.
//!
//! The store, its file format and every history rule live in `okp_session::history`,
//! the same store the macOS session keeps; this module only says where the file is on
//! Linux. The newtype exists so `PlayerState::default()` opens that file, as it always
//! has; it dereferences to the session store for everything else.

use std::ffi::OsString;
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;

pub use okp_core::history::Preferences as PlaybackPreferences;

/// The session history store over `$XDG_STATE_HOME/ok-player/history.json`.
#[derive(Debug)]
pub struct HistoryStore(okp_session::history::HistoryStore);

impl Default for HistoryStore {
    fn default() -> Self {
        Self::open()
    }
}

impl HistoryStore {
    /// Open the history file in the XDG state directory.
    pub fn open() -> Self {
        Self(okp_session::history::HistoryStore::open_path(history_path()))
    }

    /// Open the history document at `path`.
    #[cfg(test)]
    pub(crate) fn open_test(path: PathBuf) -> Self {
        Self(okp_session::history::HistoryStore::open_path(path))
    }
}

impl Deref for HistoryStore {
    type Target = okp_session::history::HistoryStore;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for HistoryStore {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

fn history_path() -> PathBuf {
    history_path_from(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
}

/// `$XDG_STATE_HOME/ok-player/history.json`, else `~/.local/state/ok-player/history.json`,
/// else a file in the working directory.
fn history_path_from(state_home: Option<OsString>, home: Option<OsString>) -> PathBuf {
    let identity = okp_core::AppIdentity::linux();
    if let Some(state_home) = state_home.filter(|value| !value.is_empty()) {
        return identity
            .dir_under(&PathBuf::from(state_home))
            .join(okp_session::history::HISTORY_FILE_NAME);
    }
    if let Some(home) = home.filter(|value| !value.is_empty()) {
        return identity
            .dir_under(&PathBuf::from(home).join(".local/state"))
            .join(okp_session::history::HISTORY_FILE_NAME);
    }
    PathBuf::from("ok-player-history.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::history::{History, HistoryWriteResult};
    use okp_core::nfo_metadata::HistoryTitleUpdate;
    use okp_core::playlist::PlaylistItem;
    use std::fs;

    /// A `history.json` as the Linux build wrote it before the store moved to
    /// okp-session: media under `/home/example/Videos`, plus the fields other builds
    /// put in the shared schema (bookmark labels, per-file volume, chapters, posters).
    fn history_before_the_session_store() -> String {
        fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/history-before-session-store.json"
        ))
        .expect("the pre-change Linux history fixture")
    }

    #[test]
    fn a_history_file_from_before_the_session_store_loads_and_round_trips_byte_for_byte() {
        let fixture = history_before_the_session_store();
        let parsed = History::load(&fixture).expect("the pre-change document loads");
        assert_eq!(
            String::from_utf8(serde_json::to_vec_pretty(&parsed).expect("serialise")).unwrap(),
            fixture,
            "the fixture is exactly what the Linux build wrote, and the shared schema writes it back"
        );

        let root = tempfile::tempdir().expect("temporary state directory");
        let media = root.path().join("Videos");
        let episode = media.join("Severance/Season 02/Severance S02E03.mkv");
        let chapters = media.join("chapters.mkv");
        let gone = media.join("gone.mkv");
        fs::create_dir_all(episode.parent().expect("episode folder")).expect("media folders");
        for path in [
            &episode,
            &chapters,
            &media.join("barely.webm"),
            &media.join("finished.mp4"),
        ] {
            fs::write(path, b"media").expect("media fixture");
        }
        let text = fixture.replace("/home/example/Videos", &media.to_string_lossy());
        let path = history_path_from(Some(root.path().join("state").into()), None);
        fs::create_dir_all(path.parent().expect("state dir")).expect("state dir");
        fs::write(&path, &text).expect("history file");
        let episode = PlaylistItem::Local(episode);
        let chapters = PlaylistItem::Local(chapters);
        let original = History::load(&text).expect("relocated document loads");

        let mut history = HistoryStore::open_test(path.clone());

        // Everything the Linux build remembered reads back.
        assert!(!history.read_failed());
        assert_eq!(history.entry_count(), 8);
        assert_eq!(history.resume_position_for_source(&episode), Some(1325.5));
        assert_eq!(history.bookmarks(&episode), vec![600.0, 1200.25]);
        assert_eq!(
            history.named_bookmarks(&episode),
            vec![(600.0, Some("Cold open".to_owned())), (1200.25, None)]
        );
        assert_eq!(
            history.playback_preferences_for_source(&episode),
            Some(original.files[&episode.history_key()].preferences.clone())
        );
        assert_eq!(
            history
                .playback_preferences_for_source(&episode)
                .and_then(|preferences| preferences.volume),
            Some(80.0),
            "a per-file volume another build recorded survives on Linux"
        );
        let listed: Vec<_> = history
            .search("")
            .iter()
            .map(|row| row.path.clone())
            .collect();
        assert_eq!(listed.len(), 7);
        assert!(!listed.contains(&gone.to_string_lossy().into_owned()));
        assert_eq!(history.search_including_missing("").len(), 8);

        // The shell's writes touch only what they change; every other byte stays.
        history.record_source_with_title(
            &episode,
            1400.0,
            3120.0,
            false,
            false,
            HistoryTitleUpdate::Preserve,
        );
        history.save().expect("progress save");
        assert_eq!(
            history
                .add_bookmark_persisted(&chapters, 90.0, None, false)
                .expect("bookmark save"),
            HistoryWriteResult::Changed
        );
        assert!(
            history
                .remove_bookmark_persisted(&episode, 1200.25)
                .expect("bookmark removal save")
        );

        let written = fs::read_to_string(&path).expect("written history");
        let reloaded = History::load(&written).expect("the written document loads");
        let mut expected = original;
        {
            let entry = expected
                .files
                .get_mut(&episode.history_key())
                .expect("episode");
            entry.position = 1400.0;
            entry.updated_at_unix = reloaded.files[&episode.history_key()].updated_at_unix;
            entry.bookmarks = vec![600.0];
        }
        {
            let entry = expected
                .files
                .get_mut(&chapters.history_key())
                .expect("chapters entry");
            entry.bookmarks = vec![90.0];
            entry.updated_at_unix = reloaded.files[&chapters.history_key()].updated_at_unix;
        }
        assert_eq!(
            String::from_utf8(serde_json::to_vec_pretty(&expected).expect("serialise")).unwrap(),
            written,
            "only the changed fields differ from the file the Linux build wrote"
        );
        assert!(
            !path.with_extension("json.tmp").exists(),
            "the atomic write leaves no temporary file"
        );
    }

    #[test]
    fn the_history_file_stays_where_the_linux_build_has_always_kept_it() {
        assert_eq!(
            history_path_from(Some("/state".into()), Some("/home/user".into())),
            PathBuf::from("/state/ok-player/history.json")
        );
        assert_eq!(
            history_path_from(Some("".into()), Some("/home/user".into())),
            PathBuf::from("/home/user/.local/state/ok-player/history.json")
        );
        assert_eq!(
            history_path_from(None, Some("/home/user".into())),
            PathBuf::from("/home/user/.local/state/ok-player/history.json")
        );
        assert_eq!(
            history_path_from(None, None),
            PathBuf::from("ok-player-history.json")
        );
    }
}
