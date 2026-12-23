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
    if !has_media || state.private_session {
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
