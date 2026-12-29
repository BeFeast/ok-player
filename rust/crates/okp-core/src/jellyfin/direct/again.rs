//! A film of the library that opens once more from its row in Up Next: Retry, Previous, a click on
//! the row, or the queue that comes round (#1760).
//!
//! The first opening uses up the address that Play gave out. From then on the item and the edition
//! are remembered here for as long as the sign-in and the content policy last. Each further opening
//! asks the server again whether the account may see the film, and gets access of its own: the
//! address alone opens nothing. This is no saved row. It is not in a queue on the disk, and nobody
//! who asks about saved rows hears of it.
use super::*;
use crate::player::{EngineTrack, TrackKind};

/// The oldest is forgotten first. Its card then asks for the library.
const MAX_FILMS: usize = 64;

/// Under what a film was given out.
#[derive(Clone)]
pub(in crate::jellyfin) struct Leave {
    /// Ends with the sign-in, with the content policy and with the private session.
    pub(in crate::jellyfin) scope: Weak<()>,
    pub(in crate::jellyfin) private: bool,
    /// Whether the list had more than one edition: the server is not told of such a film.
    pub(in crate::jellyfin) multiple: bool,
}

#[derive(Clone)]
struct Film {
    location: String,
    leave: Leave,
    server: Weak<Server>,
    item: Uuid,
    edition: String,
    title: String,
    length: u64,
    /// What was chosen on the page of the film. The addresses in it stay the same ones.
    initial: options::Initial,
    audio: Vec<AudioChoice>,
    opened: u32,
    refusal: Option<&'static str>,
}

fn films() -> MutexGuard<'static, VecDeque<Film>> {
    static FILMS: LazyLock<Mutex<VecDeque<Film>>> = LazyLock::new(Mutex::default);
    FILMS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Film {
    fn is_live(&self) -> bool {
        self.leave.scope.strong_count() > 0 && self.server.upgrade().is_some_and(|s| !s.stopped())
    }
}

fn film(location: &str) -> Option<Film> {
    let film = films().iter().find(|it| it.location == location).cloned()?;
    film.is_live().then_some(film)
}

/// The film that Play has just prepared may open again.
pub(in crate::jellyfin) fn allow(location: &str, leave: Leave) {
    if let Some(entry) = pending().get_mut(location) {
        entry.leave = Some(leave);
    }
}

/// The first opening has begun.
pub(super) fn opened(location: &str, entry: &Pending) {
    let mut films = films();
    if let Some(film) = films.iter_mut().find(|it| it.location == location) {
        film.opened += 1;
        film.refusal = None;
        return;
    }
    let Some(leave) = entry.leave.clone() else {
        return;
    };
    films.retain(Film::is_live);
    if films.len() == MAX_FILMS {
        films.pop_front();
    }
    films.push_back(Film {
        location: location.to_owned(),
        leave,
        server: entry.source.server.clone(),
        item: entry.source.item,
        edition: entry.source.version.clone(),
        title: entry.title.clone(),
        length: entry.source.length,
        initial: entry.initial.clone(),
        audio: entry.audio.clone(),
        opened: 1,
        refusal: None,
    });
}

/// Whether `location` is a film of the library that has been open and can be asked for again.
pub fn opens_again(location: &str) -> bool {
    is_direct_play(location) && film(location).is_some()
}

/// The private session is over, and `location` is still on the card or on the screen.
pub(in crate::jellyfin) fn leaves_private(location: &str) {
    films().retain(|film| !(film.leave.private && film.location == location));
}

/// Why the server or the content policy refused it the last time.
pub(super) fn refusal(location: &str) -> Option<&'static str> {
    film(location)?.refusal
}

/// Runs on the decoder worker, and asks the server.
pub(super) fn open(location: &str) -> Option<Pending> {
    let film = film(location)?;
    match film.reopen() {
        Ok(entry) => Some(entry),
        Err(error) => {
            let refusal = match error {
                Failure::Denied | Failure::NotListed => Some(Failure::NotListed.message()),
                Failure::AccountClosed => Some(Failure::AccountClosed.message()),
                // It may be back at the next Retry.
                _ => None,
            };
            if let Some(film) = films().iter_mut().find(|it| it.location == location) {
                film.refusal = refusal;
            }
            None
        }
    }
}

impl Film {
    fn reopen(&self) -> Result<Pending, Failure> {
        let server = self.server.upgrade().ok_or(Failure::Expired)?;
        let rows = saved::visible_rows(&server, &[self.item])?;
        if !rows.contains_key(&self.item) {
            return Err(Failure::NotListed);
        }
        let mut handoff = None;
        let reply = prepare(
            &server,
            &self.item.simple().to_string(),
            &json!({"title": self.title}),
            Wanted::Version(&self.edition),
            None,
            &mut handoff,
            // It keeps no place and tells the server nothing: the shell asks for that.
            &mut Default::default(),
        )?;
        let mut entry = pending()
            .remove(reply["stream"].as_str().ok_or(Failure::InvalidReply)?)
            .ok_or(Failure::InvalidRequest)?;
        // The policy can have changed while the server was asked.
        if !self.is_live() {
            return Err(Failure::InvalidRequest);
        }
        if entry.source.length == self.length {
            self.keep_choices(&mut entry);
        }
        Ok(entry)
    }

    /// What the page chose holds as long as the viewer has not changed it.
    fn keep_choices(&self, entry: &mut Pending) {
        if self.audio.len() == entry.audio.len() {
            // The menus and the engine know them by these addresses.
            entry.audio.clone_from(&self.audio);
        }
        if self.subtitle_stands() {
            entry.initial.clone_from(&self.initial);
            let page = self.initial.subtitle;
            entry.subtitles.retain(|it| Some(it.index) != page);
        }
    }

    fn page(&self, option: &str) -> Option<&str> {
        let mut options = self.initial.options.iter();
        let (_, value) = options.find(|(name, _)| *name == option)?;
        Some(value)
    }

    fn subtitle_stands(&self) -> bool {
        let last = playhead();
        let last = last.as_ref().filter(|it| it.location == self.location);
        let Some(page) = self.page("sid") else {
            return false; // nothing was chosen there
        };
        let Some(tracks) = last.and_then(|it| it.tracks.as_ref()) else {
            return true; // it never came to play
        };
        match (&tracks.subtitle, self.page("sub-file")) {
            (Selected::Nothing, None) => page == "no",
            (Selected::Inside(id), None) => page == id.to_string(),
            (Selected::File { name, .. }, Some(file)) => name == file,
            _ => false,
        }
    }
}

/// What the engine opens `location` with, when it has been open before.
pub(super) fn options(location: &str) -> Vec<(&'static str, String)> {
    let Some(film) = film(location) else {
        return Vec::new();
    };
    let mut options = vec![("force-media-title", film.title.clone())];
    let of_page = |names: &[&str]| {
        let options = film.initial.options.iter();
        let options = options.filter(|(name, _)| names.contains(name));
        options.cloned().collect::<Vec<_>>()
    };
    let stands = film.subtitle_stands();
    let tracks = {
        let last = playhead();
        let last = last.as_ref().filter(|it| it.location == location);
        last.and_then(|it| it.tracks.clone())
    };
    let sound = tracks.as_ref().map(|it| it.audio.clone());
    match sound {
        Some(Selected::Inside(id)) => options.push(("aid", id.to_string())),
        Some(Selected::File { name, id }) if film.audio.iter().any(|it| it.uri == name) => {
            options.extend([("audio-file", name), ("aid", id.to_string())]);
        }
        _ => options.extend(of_page(&["audio-file", "aid"])),
    }
    if stands {
        options.extend(of_page(&["sub-file", "sid"]));
    } else if let Some(Selected::Inside(id)) = tracks.map(|it| it.subtitle) {
        options.push(("sid", id.to_string()));
    }
    options
}

/// One track of the engine that is on.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Selected {
    Nothing,
    Inside(i64),
    /// `id`: the one that it gets when no other file of its kind is there.
    File {
        name: String,
        id: i64,
    },
}

impl Selected {
    fn of(tracks: &[EngineTrack], kind: TrackKind, not: Option<i64>) -> Self {
        let mut of_kind = tracks.iter().filter(|track| track.kind == kind);
        let inside = of_kind.clone().filter(|track| !track.external).count() as i64;
        let on = of_kind.find(|track| track.selected && Some(track.id) != not);
        match on {
            None => Self::Nothing,
            Some(track) if !track.external => Self::Inside(track.id),
            Some(track) => Self::File {
                name: track.external_filename.clone().unwrap_or_default(),
                id: inside + 1,
            },
        }
    }
}

#[derive(Clone)]
struct Tracks {
    audio: Selected,
    subtitle: Selected,
}

/// Where the film that the player opened last is played, and with what. One is enough: the next
/// film that opens takes its place, and this one begins anew after that.
struct Playhead {
    location: String,
    at: f64,
    tracks: Option<Tracks>,
}

fn playhead() -> MutexGuard<'static, Option<Playhead>> {
    static LAST: LazyLock<Mutex<Option<Playhead>>> = LazyLock::new(Mutex::default);
    LAST.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The engine has its playhead at a real place in `location`. In memory only, also in a private
/// session. Only the film that was opened with [`load_options`] is heard: another engine of the
/// player takes pictures of other films meanwhile.
pub fn played(location: &str, at: f64, tracks: &[EngineTrack], second_subtitle: Option<i64>) {
    let mut last = playhead();
    let Some(last) = last.as_mut().filter(|it| it.location == location) else {
        return;
    };
    last.at = at;
    // Between two files, and while one loads, nothing is selected and nothing is known.
    if tracks.iter().any(|track| track.selected) {
        last.tracks = Some(Tracks {
            audio: Selected::of(tracks, TrackKind::Audio, None),
            subtitle: Selected::of(tracks, TrackKind::Subtitle, second_subtitle),
        });
    }
}

/// `location` opens at `start`, or where its stream had broken off. After an honest end, and when
/// another film was open since, it begins at its beginning.
pub(super) fn start(location: &str, start: Option<f64>) -> Option<f64> {
    let mut last = playhead();
    let before = last.take().filter(|it| it.location == location);
    let last = last.insert(before.unwrap_or_else(|| Playhead {
        location: location.to_owned(),
        at: 0.0,
        tracks: None,
    }));
    if let Some(at) = start {
        last.at = at;
        return None;
    }
    (last.at > 0.0 && broke_off(location)).then_some(last.at)
}

/// Whether the places of `stream` are to be followed anew: it is open for the second time at least.
fn followed(server: &Arc<Server>, stream: &str) -> Option<Film> {
    film(stream).filter(|it| it.opened > 1 && it.server.ptr_eq(&Arc::downgrade(server)))
}

pub(in crate::jellyfin) fn can_follow(server: &Arc<Server>, stream: &str) -> bool {
    followed(server, stream).is_some()
}

/// A shell says where the playhead of `stream` is. This is a new viewing, under the same consent
/// as the first one.
pub(in crate::jellyfin) fn follow(
    server: &Arc<Server>,
    viewing: &mut crate::jellyfin::viewing::Viewing,
    stream: &str,
) -> Result<(), Failure> {
    let Some(film) = followed(server, stream) else {
        return Ok(());
    };
    let row = json!({"multiple": film.leave.multiple});
    saved::follow_edition(server, viewing, stream, film.item, &film.edition, &row)?;
    viewing.begins_again(stream);
    Ok(())
}
