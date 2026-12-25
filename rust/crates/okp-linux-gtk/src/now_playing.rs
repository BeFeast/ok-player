//! What the desktop's media controls (MPRIS: the GNOME media card, KDE, Omarchy's bar) show
//! beside the title: who made the open item, its album and its picture.

use super::*;
use crate::music_view::MusicChip;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Details {
    /// The performer, the YouTube channel, or an episode's series and number.
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
    pub(crate) art_url: Option<String>,
}

#[derive(Default)]
pub(crate) struct NowPlaying {
    pub(crate) details: Details,
    source_generation: u64,
    /// The found poster of the open link, kept so it is looked up once.
    link_poster: Option<PathBuf>,
    cover: CoverFile,
}

/// Called from the state poll. `song` is the track the Music lane plays, `poster` the picture
/// the transport shows for the open item.
pub(crate) fn refresh(
    state: &Rc<RefCell<PlayerState>>,
    has_media: bool,
    song: Option<&MusicChip>,
    poster: Option<&str>,
) {
    let mut state = state.borrow_mut();
    let generation = state.source_generation;
    if state.now_playing.source_generation != generation {
        state.now_playing.source_generation = generation;
        state.now_playing.link_poster = None;
    }
    if !has_media || names_nothing(&state) {
        state.now_playing.details = Details::default();
        return;
    }
    let tags = state
        .mpv
        .as_ref()
        .and_then(|mpv| mpv.observed_audio_metadata());
    let (tag_artist, tag_album) = tags.map_or((None, None), |tags| {
        (text(tags.artist.as_deref()), text(tags.album.as_deref()))
    });
    let url = state.current_url.clone();
    let video = url
        .as_deref()
        .filter(|_| song.is_none())
        .and_then(|url| state.library.upgrade()?.now_playing(url));
    let channel = state
        .resolved_youtube
        .as_ref()
        .and_then(|page| text(page.details.channel.as_deref()));
    let (credit, texture) = match (song, video) {
        (Some(song), _) => (text(Some(&song.artist)), song.texture.clone()),
        (None, Some((credit, texture))) => (credit, texture),
        (None, None) => (None, None),
    };
    if state.now_playing.link_poster.is_none()
        && let Some(url) = url.as_deref()
        && !okp_core::jellyfin::is_direct_play(url)
    {
        state.now_playing.link_poster =
            okp_core::url_poster::cached_url_poster(&thumbnails::poster_cache_dir(), url);
    }
    let art_url = match texture {
        Some(texture) => state.now_playing.cover.uri(&texture),
        None => state
            .now_playing
            .link_poster
            .as_deref()
            .or(poster.map(Path::new))
            .map(local_file_uri),
    };
    state.now_playing.details = Details {
        // A song's own performer before its album's.
        artist: channel.or(tag_artist).or(credit),
        album: song.and_then(|song| text(Some(&song.album))).or(tag_album),
        art_url,
    };
}

fn text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The library keeps covers in memory; the desktop reads a file. One file at a time, under a
/// new name for each cover so that nothing shows a cached earlier one.
#[derive(Default)]
struct CoverFile {
    texture: Option<gdk::Texture>,
    path: PathBuf,
    written: Arc<OnceLock<()>>,
    serial: u64,
}

const COVER_PREFIX: &str = "library-";

impl CoverFile {
    /// The file's address, once it is written.
    fn uri(&mut self, texture: &gdk::Texture) -> Option<String> {
        if self.texture.as_ref() != Some(texture) {
            self.write(texture);
        }
        self.written
            .get()
            .is_some()
            .then(|| local_file_uri(&self.path))
    }

    fn write(&mut self, texture: &gdk::Texture) {
        let dir = mpris_embedded_art_cache_dir();
        self.serial += 1;
        self.path = dir.join(format!(
            "{COVER_PREFIX}{}-{}.png",
            std::process::id(),
            self.serial
        ));
        self.texture = Some(texture.clone());
        self.written = Arc::default();
        let (texture, path, written) = (
            texture.clone(),
            self.path.clone(),
            Arc::clone(&self.written),
        );
        let spawned = thread::Builder::new()
            .name("okp-mpris-cover".to_owned())
            .spawn(move || {
                let _ = fs::create_dir_all(&dir);
                for old in fs::read_dir(&dir).into_iter().flatten().flatten() {
                    if old.file_name().to_string_lossy().starts_with(COVER_PREFIX) {
                        let _ = fs::remove_file(old.path());
                    }
                }
                if texture.save_to_png(&path).is_ok() {
                    let _ = written.set(());
                }
            });
        if let Err(error) = spawned {
            eprintln!("Failed to start the MPRIS cover thread: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";

    fn playing(url: &str) -> (tempfile::TempDir, Rc<RefCell<PlayerState>>) {
        let dir = tempfile::tempdir().unwrap();
        let mut video = okp_core::youtube_access::YoutubeVideo::from_page(PAGE, None, None)
            .expect("a public page");
        video.details.channel = Some(" The Channel ".to_owned());
        let state = PlayerState {
            history: history::HistoryStore::open_test(dir.path().join("history.json")),
            current_url: Some(url.to_owned()),
            resolved_url_title: Some("The Title".to_owned()),
            resolved_youtube: (url == PAGE).then_some(video),
            ..PlayerState::default()
        };
        (dir, Rc::new(RefCell::new(state)))
    }

    fn published(state: &Rc<RefCell<PlayerState>>) -> HashMap<String, OwnedValue> {
        mpris_metadata(&mpris_snapshot_from_state(&state.borrow(), None))
    }

    fn string(metadata: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
        metadata
            .get(key)
            .map(|value| String::try_from(value.clone()).expect("a string"))
    }

    #[test]
    fn a_youtube_video_is_published_by_title_channel_and_picture() {
        let (dir, state) = playing(PAGE);
        let poster = dir.path().join("poster.jpg");
        refresh(&state, true, None, poster.to_str());
        // The user's own cache may hold a picture of this page; the test's one is the fallback.
        state.borrow_mut().now_playing.details.art_url = Some(local_file_uri(&poster));

        let metadata = published(&state);

        assert_eq!(string(&metadata, "xesam:title").unwrap(), "The Title");
        assert_eq!(string(&metadata, "xesam:url").unwrap(), PAGE);
        assert_eq!(
            string(&metadata, "mpris:artUrl"),
            Some(local_file_uri(&poster))
        );
        let artists = metadata.get("xesam:artist").expect("an artist").clone();
        assert_eq!(
            Vec::<String>::try_from(artists).expect("MPRIS wants a list"),
            ["The Channel"]
        );
    }

    #[test]
    fn a_library_song_is_published_with_its_album_and_without_its_private_address() {
        let (_dir, state) = playing("okpjellyfin://fixture/Music.audio");
        let song = MusicChip {
            title: "Song".into(),
            artist: "Performer".into(),
            album: "Album".into(),
            position: 0.0,
            duration: 60.0,
            paused: false,
            texture: None,
            key: "remote:fixture".into(),
        };
        refresh(&state, true, Some(&song), None);

        let snapshot = mpris_snapshot_from_state(&state.borrow(), None);

        assert_eq!(snapshot.artist.as_deref(), Some("Performer"));
        assert_eq!(snapshot.album.as_deref(), Some("Album"));
        assert_eq!(snapshot.uri, None);
        assert!(snapshot.tracklist.iter().all(|track| track.uri.is_none()));
        assert_eq!(
            string(&mpris_metadata(&snapshot), "xesam:album").as_deref(),
            Some("Album")
        );
    }

    #[test]
    fn a_private_session_names_nothing_even_when_it_starts_mid_video() {
        let (_dir, state) = playing(PAGE);
        refresh(&state, true, None, None);
        state.borrow_mut().private_session = true;

        // Before the next refresh too: the snapshot itself must not use the earlier details.
        for _ in 0..2 {
            let snapshot = mpris_snapshot_from_state(&state.borrow(), None);
            assert!(snapshot.has_media);
            assert_eq!(snapshot.title, "OK Player");
            assert_eq!((snapshot.artist, snapshot.album), (None, None));
            assert_eq!(snapshot.uri, None);
            assert_eq!(snapshot.art_url, mpris_app_icon_art_url());
            assert!(snapshot.tracklist.is_empty());
            refresh(&state, true, None, None);
        }
        assert_eq!(state.borrow().now_playing.details, Details::default());
    }

    #[test]
    fn a_resume_jump_is_announced_when_title_and_duration_arrive_with_it() {
        let loading = MprisSnapshot {
            has_media: true,
            source_generation: 3,
            title: PAGE.to_owned(),
            ..MprisSnapshot::default()
        };
        let resumed = MprisSnapshot {
            position_us: 1_973_000_000,
            duration_us: Some(5_130_000_000),
            title: "The Title".to_owned(),
            ..loading.clone()
        };
        assert_eq!(
            mpris_seeked_position(&loading, &resumed),
            Some(1_973_000_000)
        );
        let other_source = MprisSnapshot {
            source_generation: 4,
            ..resumed
        };
        assert_eq!(mpris_seeked_position(&loading, &other_source), None);
    }
}
