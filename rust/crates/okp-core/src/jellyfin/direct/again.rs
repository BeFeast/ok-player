//! A film of the library that opens once more from its row in Up Next: Retry, Previous, a click on
//! the row, or the queue that comes round (#1760).
//!
//! The first opening uses up the address that Play gave out. From then on the item and the edition
//! are remembered here for as long as the sign-in and the content policy last. Each further opening
//! asks the server again whether the account may see the film, and gets access of its own: the
//! address alone opens nothing. This is no saved row. It is not in a queue on the disk, and nobody
//! who asks about saved rows hears of it.
use super::*;
use crate::jellyfin::subtitle_loader::SubtitleFile;
use crate::player::{EngineTrack, TrackKind};
use std::path::Path;

/// The oldest is forgotten first. Its card then asks for the library.
const MAX_FILMS: usize = 64;

/// One sign-in under one content policy. With it goes all that is remembered of its films.
pub(in crate::jellyfin) struct Term(Option<Arc<()>>);

impl Default for Term {
    fn default() -> Self {
        Self(Some(Arc::default()))
    }
}

impl Term {
    pub(in crate::jellyfin) fn leave(&self, private: bool, multiple: bool) -> Leave {
        Leave {
            scope: self.0.as_ref().map(Arc::downgrade).unwrap_or_default(),
            private,
            multiple,
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        // First, so that a film that opens just now does not come in after this.
        self.0 = None;
        films().retain(|film| film.leave.scope.strong_count() > 0);
    }
}

/// Under what a film was given out.
#[derive(Clone)]
pub(in crate::jellyfin) struct Leave {
    scope: Weak<()>,
    /// Chosen in a private session, and only for as long as that lasts.
    private: bool,
    /// Whether the list had more than one edition: the server is not told of such a film.
    multiple: bool,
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
    /// What was chosen on the page of the film.
    options: Vec<(&'static str, String)>,
    chosen: Option<subtitles::Chosen>,
    /// The text, and not the file: nothing in here is dropped when the player quits.
    page: Option<options::PageSubtitle>,
    /// Where the engine looks for it at the next opening. That stream writes it.
    page_file: Option<String>,
    /// The addresses of the sounds stay the same ones.
    audio: Vec<AudioChoice>,
    /// What was on when it was last played, whatever was open since.
    tracks: Option<Tracks>,
    opened: u32,
    refusal: Option<&'static str>,
}

fn films() -> MutexGuard<'static, VecDeque<Film>> {
    static FILMS: LazyLock<Mutex<VecDeque<Film>>> = LazyLock::new(Mutex::default);
    FILMS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Film {
    fn is_live(&self) -> bool {
        self.is_known() && self.server.upgrade().is_some_and(|s| !s.stopped())
    }

    /// Its place may be saved, a little longer than it opens.
    fn is_known(&self) -> bool {
        self.leave.scope.strong_count() > 0 && self.server.upgrade().is_some_and(|s| !s.closed())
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
    if let Some(last) = playhead().as_mut().filter(|it| it.location == location) {
        last.open = true;
    }
    let mut films = films();
    if let Some(film) = films.iter_mut().find(|it| it.location == location) {
        film.opened += 1;
        film.refusal = None;
        return;
    }
    let Some(leave) = entry.leave.clone() else {
        return;
    };
    films.retain(Film::is_known);
    if leave.scope.strong_count() == 0 {
        return;
    }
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
        options: entry.initial.options.clone(),
        chosen: entry.initial.chosen.clone(),
        page: entry.initial.page.clone(),
        page_file: None,
        audio: entry.audio.clone(),
        tracks: None,
        opened: 1,
        refusal: None,
    });
}

/// Whether `location` is a film of the library that has been open and can be asked for again.
pub fn opens_again(location: &str) -> bool {
    is_direct_play(location) && film(location).is_some()
}

/// `location` was asked for before the private session in which it opens now.
pub fn chosen_in_private(location: &str) {
    if let Some(leave) = pending().get_mut(location).and_then(|it| it.leave.as_mut()) {
        leave.private = true;
    }
    if let Some(film) = films().iter_mut().find(|it| it.location == location) {
        film.leave.private = true;
    }
}

/// Whether anything of it is still in the memory, open or not.
#[cfg(test)]
pub(in crate::jellyfin) fn remembers(location: &str) -> bool {
    films().iter().any(|film| film.location == location)
}

/// No private session is on: what was chosen in one opens no more, on the screen or not.
pub fn private_session_over() {
    for entry in pending().values_mut() {
        entry.leave.take_if(|leave| leave.private);
    }
    films().retain(|film| !film.leave.private);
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
        let Some(page) = &self.page else {
            if self.subtitle_stands() {
                entry.initial.chosen.clone_from(&self.chosen);
            }
            return;
        };
        // Without the file the film opens all the same, and has it as one of the others.
        if let Some(path) = &self.page_file
            && let Ok(file) = SubtitleFile::write(Path::new(path), &page.text)
        {
            entry.initial.file = Some(file);
            entry.initial.chosen = Some(page.at(path.clone()));
            entry.subtitles.beside.retain(|it| it.index != page.index);
        }
    }

    fn of_page(&self, option: &str) -> Option<&str> {
        let mut options = self.options.iter();
        let (_, value) = options.find(|(name, _)| *name == option)?;
        Some(value)
    }

    fn subtitle_stands(&self) -> bool {
        let Some(sid) = self.of_page("sid") else {
            return false; // nothing was chosen there
        };
        let Some(tracks) = &self.tracks else {
            return true; // it never came to play
        };
        match &tracks.subtitle {
            Selected::OfPage => self.page.is_some(),
            Selected::Nothing => sid == "no",
            Selected::Inside(id) => self.page.is_none() && sid == id.to_string(),
            Selected::File { .. } => false,
        }
    }
}

/// Whether [`options`] has a subtitle for it, or none.
pub(super) fn names_subtitles(location: &str) -> bool {
    film(location).is_some_and(|film| {
        let on = film.tracks.as_ref().map(|it| &it.subtitle);
        film.subtitle_stands() || matches!(on, Some(Selected::Inside(_) | Selected::Nothing))
    })
}

/// What the engine opens `location` with, when it has been open before.
pub(super) fn options(location: &str) -> Vec<(&'static str, String)> {
    let mut films = films();
    let film = films.iter_mut().find(|it| it.location == location);
    let Some(film) = film.filter(|it| it.is_live()) else {
        return Vec::new();
    };
    let stands = film.subtitle_stands();
    // Every opening has a file of its own: the stream before this one still has the last.
    let page = film.page.as_ref().filter(|_| stands);
    film.page_file = page.and_then(|page| subtitles::page_file(&page.language, page.format));

    let mut options = vec![("force-media-title", film.title.clone())];
    let of_page = |name: &'static str| film.of_page(name).map(|value| (name, value.to_owned()));
    match film.tracks.as_ref().map(|it| &it.audio) {
        Some(Selected::Inside(id)) => options.push(("aid", id.to_string())),
        Some(Selected::File { name, id }) if film.audio.iter().any(|it| it.uri == *name) => {
            options.extend([("audio-file", name.clone()), ("aid", id.to_string())]);
        }
        _ => options.extend(["audio-file", "aid"].into_iter().filter_map(of_page)),
    }
    if stands {
        options.extend(film.page_file.clone().map(|path| ("sub-file", path)));
        options.extend(of_page("sid"));
        return options;
    }
    match film.tracks.as_ref().map(|it| &it.subtitle) {
        Some(Selected::Inside(id)) => options.push(("sid", id.to_string())),
        // Or the engine puts on the one that the film has by default.
        Some(Selected::Nothing) => options.push(("sid", "no".to_owned())),
        _ => {}
    }
    options
}

/// One track of the engine that is on.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Selected {
    Nothing,
    Inside(i64),
    /// The file that was chosen on the page, whatever it is called this time.
    OfPage,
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
            Some(track) => {
                let name = track.external_filename.clone().unwrap_or_default();
                if subtitles::page_subtitle_language(&name).is_some() {
                    return Self::OfPage;
                }
                let id = inside + 1;
                Self::File { name, id }
            }
        }
    }
}

#[derive(Clone)]
struct Tracks {
    audio: Selected,
    subtitle: Selected,
}

/// Where the film that the player opened last is played. One is enough: the next film that opens
/// takes its place, and this one begins anew after that.
struct Playhead {
    location: String,
    at: f64,
    /// Not while the engine still shows the end of the opening before this one.
    open: bool,
}

fn playhead() -> MutexGuard<'static, Option<Playhead>> {
    static LAST: LazyLock<Mutex<Option<Playhead>>> = LazyLock::new(Mutex::default);
    LAST.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The engine has its playhead at a real place in `location`. In memory only, also in a private
/// session. Only the film that was opened with [`load_options`] is heard: another engine of the
/// player takes pictures of other films meanwhile.
pub fn played(location: &str, at: f64, tracks: &[EngineTrack], second_subtitle: Option<i64>) {
    match playhead().as_mut() {
        Some(last) if last.open && last.location == location => last.at = at,
        _ => return,
    }
    // Between two files, and while one loads, nothing is selected and nothing is known.
    if !tracks.iter().any(|track| track.selected) {
        return;
    }
    if let Some(film) = films().iter_mut().find(|it| it.location == location) {
        film.tracks = Some(Tracks {
            audio: Selected::of(tracks, TrackKind::Audio, None),
            subtitle: Selected::of(tracks, TrackKind::Subtitle, second_subtitle),
        });
    }
}

/// The engine sends the open film back to its beginning. If it breaks off on the way, it begins
/// there.
pub fn starts_over(location: &str) {
    if let Some(last) = playhead().as_mut().filter(|it| it.location == location) {
        last.at = 0.0;
    }
}

/// The history was cleared. A film that still has to open begins at its beginning.
pub(in crate::jellyfin) fn forget_start() {
    if let Some(last) = playhead().as_mut().filter(|it| !it.open) {
        last.at = 0.0;
    }
}

/// `location` opens at `start`, or where its stream had broken off, or where it was to open the last
/// time and did not. After an honest end, and when
/// another film was open since, it begins at its beginning.
pub(super) fn start(location: &str, start: Option<f64>) -> Option<f64> {
    let mut last = playhead();
    let before = last.take().filter(|it| it.location == location);
    // A place that it was to open at, and did not: the server was away. Retry goes there.
    let goes_on = before
        .filter(|it| !it.open || broke_off(location))
        .map(|it| it.at)
        .filter(|at| start.is_none() && *at > 0.0);
    *last = Some(Playhead {
        location: location.to_owned(),
        at: start.or(goes_on).unwrap_or(0.0),
        open: false,
    });
    goes_on
}

/// Whether the places of `stream` are to be followed anew: it is open for the second time at least.
fn followed(server: &Arc<Server>, stream: &str) -> Option<Film> {
    let film = films().iter().find(|it| it.location == stream).cloned()?;
    let known = film.is_known() && film.opened > 1;
    (known && film.server.ptr_eq(&Arc::downgrade(server))).then_some(film)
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
    let info = server.playback_info(film.item)?;
    let edition = (film.item, film.edition.as_str());
    saved::follow_edition(server, viewing, stream, &info, edition, &row)?;
    viewing.begins_again(stream);
    Ok(())
}
