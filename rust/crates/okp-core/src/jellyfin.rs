//! Jellyfin catalogue, Direct Play and opt-in playback reporting. A client represents one window's
//! session. Only an explicit credential request can return a secure-store
//! grant. Secrets stay out of normal replies, history and persistent settings.

mod copies;
mod credential;
mod direct;
mod discover;
mod excerpt;
#[cfg(feature = "faces")]
mod faces;
mod facts;
mod films;
mod focus;
mod fresh;
mod hidden_folders;
mod identity;
mod intro;
pub(crate) mod lan;
mod libraries;
mod matroska;
mod mp4;
pub mod mpv_stream;
mod news;
mod picture;
mod posters;
mod queue;
pub(crate) mod remote;
mod scenes;
pub use news::News;
pub use scenes::{local_scene_movie, scene_at};
pub use sign_out::SignOut;
#[cfg(feature = "faces")]
mod scout;
#[cfg(not(feature = "faces"))]
#[path = "jellyfin/no_scout.rs"]
mod scout;
pub use scout::people_on_screen;
mod server;
mod sign_out;
mod stored_subtitles;
mod subtitle_audio;
mod subtitle_choices;
pub use stored_subtitles::{OpenSubtitleEdition, StoredSubtitle, SubtitleEdition, SubtitleOrigin};
mod subtitle_loader;
pub(crate) mod subtitle_lookup;
mod subtitle_memory;
mod subtitles;
#[cfg(test)]
pub(crate) mod tests;
mod transport;
mod trickplay;
mod tv_format;
mod tv_parts;
mod tv_proxy;
mod tv_resume;
mod tv_sounds;
mod tv_subtitles;
mod viewers;
mod viewing;
mod visibility;

use crate::playing_tracks::TrackId;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;
pub use visibility::MAX_ROOTS as MAX_PRIVATE_LIBRARIES;
use visibility::Visibility;

pub use direct::saved::{
    RowTracks, add_row, added_film, added_row_lives, choose_row_tracks, hold_added_rows,
    is_saved_playlist_stream, is_unavailable_playlist_stream, names_tracks, release_added_row,
    row_changes, row_tracks, saved_account_closed, saved_open_failure, server_unavailable,
    unavailable_reason, unavailable_title, watch_rows,
};
#[cfg(any(test, feature = "loopback-fixtures"))]
#[doc(hidden)]
pub use direct::stream_read;
pub use direct::{
    AudioChoice, ClipSource, DirectStream, StagedClip, audio_choices, awaits_opening, broke_off,
    chosen_in_private, direct_play_title, discard_music_stream, goes_on, hold_break,
    initial_tracks, is_direct_play, is_resume_placeholder, is_sidecar_choice, is_song,
    is_withdrawn_song, load_options, named_audio, names_subtitles, opens_again, outlives_policy,
    played, private_session_over, queued_music_album, queued_music_track, resume_pin, starts_over,
};
pub(crate) use direct::{resume_placeholder, valid_media_source_id};
use discover::{Catalogue, Shelf};
pub use films::{
    film_begins, film_event, film_in_private, film_in_public, keeps_place, places_cleared,
};
pub use focus::{ScenePermission, chapter_picture, focus, focus_portrait};
use hidden_folders::Progress;
pub use intro::skip_intro;
use server::end_turn;
use server::{Failure, Server};
pub(crate) use server::{in_turn, turn_is_over, turn_left};
pub use viewers::{
    add_viewers, forget_viewers, is_row_of_another_viewer, learn_viewers, save_viewers,
};
pub use viewing::{Places, place_kept, place_left};

/// What the listener reads when the server went away in the middle of a song.
pub const SONG_BROKE_OFF: &str = "The connection was lost before the end of the song.";
/// What the viewer reads when the place in the open film is not kept any more.
pub const NOT_KEPT: &str = "Your place in this film is not kept from here on.";
pub use subtitle_audio::subtitle_audio;
pub use subtitle_choices::{Choice as SubtitleChoice, Pick as SubtitlePick, SubtitleChoices};
pub(crate) use subtitle_loader::SubtitleFile;
#[cfg(unix)]
pub use subtitle_loader::remove_left_behind as remove_left_behind_subtitles;
pub use subtitle_loader::{
    SUBTITLE_TITLE, ServerSubtitle, SubtitleLoader, server_subtitle_name, server_subtitle_title,
};
pub use subtitle_memory::{
    Action as SubtitleAction, Film as SubtitleFilm, Listing as SubtitleListing,
    Loads as SubtitleLoads, OpenTrack, Playing, Request as SubtitleRequest, SubtitleMemory,
    SubtitlePlayback,
};
pub use subtitles::{
    has_subtitle_audio, inside_subtitle_labels, page_subtitle_language, page_subtitle_title,
    subtitle_as_written, subtitles,
};
pub use trickplay::{chapter_frame, has_trickplay_source, trickplay_preview, trickplay_time};

const PAGE_SIZE: usize = 36;
const ARTWORK_BATCH: usize = 6;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Connect {
        server: String,
        #[serde(default)]
        allow_lan_http: bool,
        hint: Option<String>,
        #[serde(default, deserialize_with = "lan::optional_route")]
        route: Option<lan::PreferredRoute>,
    },
    Poll,
    Credential,
    Restore {
        server: String,
        credential: String,
        hint: Option<String>,
        #[serde(default, deserialize_with = "lan::optional_route")]
        route: Option<lan::PreferredRoute>,
        /// The viewer who leaves does not wait for this server: see [`SignOut`].
        #[serde(default)]
        gives_way: bool,
    },
    Disconnect,
    Login {
        server: String,
        username: String,
        password: String,
        hint: Option<String>,
        #[serde(default, deserialize_with = "lan::optional_route")]
        route: Option<lan::PreferredRoute>,
    },
    Resume {
        #[serde(default)]
        browse: bool,
    },
    /// With `films` the reply's `home` also has `films`: the films that were added last, the newest
    /// first, without what can be continued. A season that was just added leaves none of them in
    /// `recent`. When the server did not list them, those of before stay and the reply has
    /// `filmsMissing`: ask again later.
    Recent {
        #[serde(default)]
        browse: bool,
        #[serde(default)]
        films: bool,
    },
    /// What came to each library in the last weeks: see [`fresh`]. The reply has `fresh`.
    Fresh,
    Movies {
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        browse: bool,
    },
    Search {
        query: String,
        #[serde(default)]
        browse: bool,
    },
    /// Videos with that name at any depth inside a folder that is open.
    Find {
        root: Uuid,
        parent: Uuid,
        query: String,
    },
    Visibility {
        show_adult: bool,
        private_libraries: Vec<String>,
        /// Show these libraries only. The reply then has `choices`, every library to choose from
        /// and whether it is `shown`. One that nobody was asked about is not.
        allowed_libraries: Option<Vec<String>>,
        #[serde(default)]
        private_session: bool,
        viewing: Option<viewing::Config>,
        #[serde(default)]
        libraries: bool,
        /// Start the folder check alongside the first shelf request.
        #[serde(default)]
        check_folders: bool,
        /// Listen for what changes on the server: see [`News`]. Not on a phone or a TV, which sleep,
        /// and not in a private session.
        #[serde(default)]
        live: bool,
    },
    /// What changed since the lists of the shell were read. It is here already, so this waits for no
    /// server. `folders` are those whose rows the shell has.
    News {
        #[serde(default)]
        folders: Vec<OpenFolder>,
    },
    Children(libraries::Page),
    /// Recheck a title after replacement of the app, before its shelves are loaded.
    TvRestore {
        id: Uuid,
    },
    QueueMusic {
        root: Uuid,
        parent: Uuid,
        ids: Vec<Uuid>,
    },
    /// `tv`: what this TV plays. An Apple TV names only `hdr`, whether its screen shows
    /// HDR, and an iPhone also says that it is one. `safe`: copying this video has failed.
    /// A shell that named a directory in `viewing` gets a `place` in the reply, to be given
    /// as the `stream` of `observe`. With `resume` its video opens where that place was kept,
    /// and `start` in the reply says where. `picture`: the number of a track from
    /// `pictureTracks`, for the server to draw into the film.
    TvPlay {
        id: String,
        #[serde(default)]
        start: f64,
        #[serde(default)]
        hdr: bool,
        #[serde(default)]
        safe: bool,
        picture: Option<u32>,
        /// A sound from `tracks` of an earlier reply. One that this film does not have changes nothing.
        audio: Option<String>,
        tv: Option<tv_format::Tv>,
        #[serde(default)]
        iphone: bool,
        #[serde(default)]
        resume: bool,
        /// The first open on an Apple TV of a film that goes on, from a phone or from its own
        /// lists: the place there. The server is asked for a newer one, and with a directory in
        /// `viewing` the last of that and the one kept here counts. The reply has `start`.
        #[serde(rename = "phoneResume")]
        phone_resume: Option<tv_resume::PhoneResume>,
    },
    /// How long the server took for each part of the open TV stream.
    TvTimes,
    /// The viewer has chosen a subtitle track.
    TvText,
    TvStop,
    PlayMusic {
        root: Uuid,
        parent: Uuid,
        id: Uuid,
    },
    Home,
    /// Learn which folders are hidden, without waiting for the server. To be sent once a policy is
    /// applied, and again for as long as `folders` is `loading`, or after `again` seconds. With another
    /// `hiddenSet` than before, all that is shown is to be asked for again. `home` is already here.
    /// After `refill` Recently Added is to be read once more: it has gaps.
    Folders {
        #[serde(default)]
        retry: bool,
    },
    /// The page of this title is open.
    Opened {
        id: String,
    },
    History,
    Following {
        id: String,
    },
    Lookup {
        query: String,
    },
    Verify {
        id: String,
        version: String,
        revision: String,
        path: std::path::PathBuf,
        confirmed: bool,
        #[serde(default)]
        report: bool,
    },
    Compare {
        ticket: String,
    },
    CancelCompare,
    Enqueue {
        id: String,
        version: Option<String>,
        selection: Option<direct::options::Selection>,
    },
    /// Play Next: a row for the queue of the session (#1827).
    QueueRow {
        id: String,
        version: Option<String>,
        selection: Option<direct::options::Selection>,
    },
    Unqueue {
        id: String,
    },
    PlayQueued {
        id: String,
        /// See `Play`.
        #[serde(default)]
        private: bool,
    },
    CapturePlaylist {
        streams: Vec<String>,
        album: Option<direct::saved::Album>,
        /// Videos the viewer picked in a list, in the order to keep.
        videos: Option<Vec<Uuid>>,
    },
    PreparePlaylist {
        sources: Vec<crate::playlist_library::PlaylistSource>,
    },
    /// The rows of the last start. No request names it: only the session of this process asks.
    #[serde(skip)]
    AuthorizeRows {
        sources: Vec<crate::playlist_library::PlaylistSource>,
    },
    ActivatePlaylist {
        batch: Uuid,
    },
    PlaylistThumbnail {
        stream: String,
    },
    Consent {
        enabled: bool,
    },
    Observe(viewing::Sample),
    /// The private session that the policy was asked for in is over, and the policy goes on: the
    /// places are kept again, as after `visibility`. Nothing that is open or queued ends.
    KeepViewing {
        viewing: viewing::Config,
    },
    ClearViewing,
    RetainViewing {
        days: u16,
    },
    Discover(discover::Options),
    Backdrop {
        id: String,
    },
    /// The picture of a listed title, show, album or folder for a large part of the window. `whole`
    /// says that it is the cover and not a wide frame.
    Wide {
        id: String,
    },
    VideoThumbnail {
        id: String,
    },
    Artwork {
        id: String,
    },
    Artworks {
        ids: Vec<String>,
    },
    /// A picture for a video that the server has none for: the one made before,
    /// or an address from which the shell decodes a frame.
    Still {
        id: String,
    },
    /// The frame the shell has made, a JPEG in Base64.
    KeepStill {
        id: String,
        image: String,
    },
    Details {
        id: String,
    },
    Similar {
        id: String,
    },
    /// The listed row behind an id, for a shell that was given only the id.
    /// It asks nobody and grants nothing new.
    Row {
        id: String,
    },
    /// Name the people in an open film. `library` also prepares the other
    /// films ahead of time. A shell clears it on battery power. Neither works
    /// without `scene_permission`.
    Scout {
        #[serde(default)]
        library: bool,
    },
    Play {
        #[serde(default)]
        allow_copy: bool,
        selection: Option<direct::options::Selection>,
        id: String,
        version: Option<String>,
        /// The `edition` of the listed row, to go on where its place was kept.
        edition: Option<String>,
        /// Ask the server for a title that is not listed, as after a new content policy. The
        /// policy decides about it as about every listed one. Without `version` and `edition` the
        /// edition its place was kept in opens. An empty `edition` asks for none.
        #[serde(default)]
        lookup: bool,
        /// Chosen in a private session that the policy knows nothing of. It opens again only in it.
        #[serde(default)]
        private: bool,
        /// The videos of the folder it was opened from, in their order. The reply then also has
        /// `playlistStreams` for them, `playlistIndex` of this one and the `playlistBatch` to
        /// activate. Without these the title opens alone.
        #[serde(default)]
        folder: Vec<Uuid>,
    },
    Logout,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenFolder {
    root: Uuid,
    parent: Uuid,
    /// The `news` of the last reply that the shell took for this folder.
    since: u64,
}

#[derive(Default)]
enum Session {
    #[default]
    SignedOut,
    Pairing {
        server: Box<Server>,
        secret: String,
        code: PairingCode,
        missed_polls: u8,
    },
    Ready(Arc<Server>),
}

impl Action {
    /// A request, and the number [`Places::ahead`] gave it, if it did.
    /// And the last sign-out before it was made, as [`SignOut::now`] has numbered it.
    fn read(request: &[u8]) -> Result<(Self, Option<u64>, Option<u64>), Failure> {
        let mut request: Value =
            serde_json::from_slice(request).map_err(|_| Failure::InvalidRequest)?;
        let mut number = |name: &str| {
            let number = request.as_object_mut().and_then(|all| all.remove(name));
            number
                .map(|number| number.as_u64().ok_or(Failure::InvalidRequest))
                .transpose()
        };
        let (ask, after) = (number("ask")?, number("after")?);
        let action = serde_json::from_value(request).map_err(|_| Failure::InvalidRequest)?;
        Ok((action, ask, after))
    }

    /// No place may be written ahead of a request that decides whose it is, whether it is kept,
    /// or which of the earlier ones go.
    fn changes_what_is_kept(&self) -> bool {
        matches!(
            self,
            Self::Visibility { .. }
                | Self::Connect { .. }
                | Self::Login { .. }
                | Self::Disconnect
                | Self::Logout
                | Self::ClearViewing
                | Self::RetainViewing { .. }
        )
    }

    /// Of these, what decides whose the places are.
    fn changes_the_account(&self) -> bool {
        matches!(
            self,
            Self::Connect { .. } | Self::Login { .. } | Self::Disconnect | Self::Logout
        )
    }
}

/// How a shell is told of a failure. Never the server's own words.
fn refusal(error: &Failure) -> Value {
    let mut reply = json!({"error": error.message(), "expired": error.expired()});
    if matches!(
        error,
        Failure::AccountClosed | Failure::NotListed | Failure::Denied
    ) {
        reply["policyRefusal"] = true.into();
    }
    reply
}

struct PairingCode {
    digits: String,
    web_url: String,
}

impl PairingCode {
    fn new(server: &Server, digits: &str) -> Result<Self, Failure> {
        if !(4..=12).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Failure::InvalidReply);
        }
        // Jellyfin Web reads the fragment once when the form mounts. Give a
        // replacement code a fresh document even if the browser reuses a tab.
        // Only an independent random value goes in the HTTP query.
        let web_url = format!(
            "{}/web/index.html?okp={}#/quickconnect?code={digits}",
            server.origin(),
            Uuid::new_v4().simple()
        );
        Ok(Self {
            digits: digits.to_owned(),
            web_url,
        })
    }

    fn reply(&self) -> Value {
        json!({"code": self.digits, "quickConnectURL": self.web_url})
    }
}

/// A shell can invalidate current playback grants without waiting for the
/// worker to finish its network reads. This never grants consent.
#[derive(Clone, Default)]
pub struct ReportCancellation(Arc<AtomicU64>);

impl ReportCancellation {
    pub fn cancel(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }

    fn generation(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

// Older clients can sign in without supplying a visibility configuration.
// A restored session must always pass a fresh policy check before browsing.
#[derive(Default)]
enum Scope {
    #[default]
    Legacy,
    AwaitingPolicy,
    Closed,
    Configured,
}

/// What an Apple TV or an Android TV plays, and where it comes from.
struct TvStream {
    proxy: tv_proxy::Proxy,
    _intro: Option<intro::IntroLease>,
    id: String,
    source: discover::Source,
}

/// Nobody waits for the server here. `tvtimes` tells when it is done.
fn close_stream(stream: &mut Option<TvStream>, ending: &mut Vec<tv_proxy::Proxy>) {
    ending.retain(|proxy| !proxy.is_over());
    if let Some(TvStream { proxy, .. }) = stream.take() {
        proxy.end();
        ending.push(proxy);
    }
}

/// Dispatch requests serially on a worker thread. Logout revokes the remote
/// session when reachable. Dropping this client only discards local state.
#[derive(Default)]
pub struct Jellyfin {
    session: Session,
    handoff: Option<direct::Handoff>,
    tv_stream: Option<TvStream>,
    /// Films that were closed and that the server may still copy.
    tv_ending: Vec<tv_proxy::Proxy>,
    /// What the place of the last one is kept under, on a device that keeps places. A new content
    /// policy or a refused folder ends the stream, but the player has its last word after that.
    tv_place: Option<String>,
    music: direct::Music,
    catalogue: Catalogue,
    scope: Scope,
    credential: Option<credential::Credential>,
    libraries: libraries::Libraries,
    viewing: viewing::Viewing,
    queue: queue::Queue,
    // Unreachable until a successful policy rechecks every pin.
    held_queue: Option<queue::Queue>,
    policy_refused: bool,
    saved: direct::saved::Playlists,
    /// Films of the library open again from their rows as long as this is the same one.
    rows: direct::again::Term,
    comparison: Option<identity::Comparison>,
    page_focus: Option<focus::FocusLease>,
    page_preview: Option<trickplay::PreviewLease>,
    scout: Option<scout::Scout>,
    scenes: focus::ScenePermission,
    /// That of the request that is being answered.
    term: sign_out::Term,
    remote: remote::Remote,
    news: News,
    /// Whether the shell wants to be told, and the connection for that.
    live: bool,
    connection: Option<news::Connection>,
    /// News that did not fit were asked for once more.
    refitted: bool,
    /// The stream for which the server said last that the account is outside its hours.
    out_of_hours: Option<(String, Instant)>,
}

/// A film goes on playing outside the hours of the account, and its place is reported every second.
/// The server is asked as seldom as this whether the account is let in again. A film whose server was
/// away for less than a minute is still reported to it, so there are two questions in that time.
const ASK_FOR_HOURS: Duration = Duration::from_secs(20);

impl Jellyfin {
    /// The handle remains valid across logins for the lifetime of this client.
    pub fn report_cancellation(&self) -> ReportCancellation {
        self.viewing.places.reports()
    }

    /// How a shell learns of new titles. It stays valid across sign-ins and needs no turn.
    pub fn news(&self) -> News {
        self.news.clone()
    }

    /// How a shell ends what an account has given out without waiting for its turn.
    pub fn sign_out(&self) -> SignOut {
        self.viewing.places.sign_out()
    }

    /// Stays valid across sign-ins too, and needs no turn among the requests.
    pub fn places(&self) -> Places {
        self.viewing.places.clone()
    }

    /// The viewer's switch for naming who is on screen. It needs no turn among the requests either.
    pub fn scene_permission(&self) -> ScenePermission {
        self.scenes.clone()
    }

    /// Re-authorize persisted Jellyfin queue references against the active
    /// viewing profile. Returns one fresh `okpjellyfin://` stream URI per
    /// reference (matching order, with unavailable rows marked unavailable)
    /// and activates the batch, or `None` if signed out, private, or the
    /// server says nothing. A row that is not this viewer's gets a stand-in.
    pub fn authorize_resume_pins(
        &mut self,
        refs: &[crate::queue_resume::JellyfinRef],
    ) -> Option<Vec<String>> {
        if refs.is_empty() {
            return Some(Vec::new());
        }
        // Rows of another viewer do not keep the ones of this viewer from opening. The same viewer may
        // have chosen something else to be shown since: then the rows are asked for under that.
        let Session::Ready(server) = &self.session else {
            return None;
        };
        let profile = self
            .viewing
            .playlist_profile(server.visibility().ok()?.as_ref())?;
        let viewer = self.viewing.preference_profile()?;
        let whose: Vec<_> = refs
            .iter()
            .map(|film| {
                if film.profile == profile {
                    Some(true)
                } else {
                    viewers::viewer_of(&film.profile).map(|it| it == viewer)
                }
            })
            .collect();
        let sources: Vec<_> = refs
            .iter()
            .zip(&whose)
            .filter(|(_, own)| **own == Some(true))
            .map(|(film, _)| {
                let mut film = film.clone();
                film.profile.clone_from(&profile);
                film.to_playlist_source()
            })
            .collect();
        let mut own = self.authorize_own(sources)?.into_iter();
        let row = |(film, own_row): (&crate::queue_resume::JellyfinRef, &Option<bool>)| {
            if *own_row == Some(true) {
                return own.next();
            }
            let row = film.unavailable_row();
            if *own_row == Some(false) {
                viewers::note_row_of_another(&row);
            }
            Some(row)
        };
        refs.iter().zip(&whose).map(row).collect()
    }

    fn authorize_own(
        &mut self,
        sources: Vec<crate::playlist_library::PlaylistSource>,
    ) -> Option<Vec<String>> {
        let asked = sources.len();
        if asked == 0 {
            return Some(Vec::new());
        }
        let reply = self
            .dispatch(Action::AuthorizeRows { sources }, None)
            .ok()?;
        let streams = reply["playlistStreams"]
            .as_array()?
            .iter()
            .map(|value| value.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?;
        if streams.len() != asked {
            return None;
        }
        self.saved.activate_beside();
        Some(streams)
    }

    /// The small JSON envelope is shared by every shell. Never forward raw
    /// server errors, which can contain the request URL or credentials.
    pub fn request(&mut self, request: &[u8]) -> Value {
        self.answer_request(Action::read(request))
    }

    fn answer_request(
        &mut self,
        parsed: Result<(Action, Option<u64>, Option<u64>), Failure>,
    ) -> Value {
        let (action, ask, after) = match parsed {
            Ok((action, ask, after)) => (Ok(action), ask, after),
            Err(error) => (Err(error), None, None),
        };
        self.term = self.viewing.places.term(ask, after);
        let polling = matches!(action, Ok(Action::Poll));
        let reply = match action.and_then(|action| self.dispatch(action, ask)) {
            Ok(response) => response,
            // The viewer has signed out, and that is why. The account stays until `logout`, which tells
            // the server, and saves what it has to save before that.
            Err(error) if error.expired() && self.is_left() => refusal(&Failure::Unavailable),
            Err(error) => {
                // Retryable polls return the current code. A terminal failure
                // must discard the secret and link together, even before expiry.
                if error.expired() || (polling && matches!(self.session, Session::Pairing { .. })) {
                    self.clear_playback();
                    self.session = Session::SignedOut;
                }
                let mut reply = refusal(&error);
                if matches!(error, Failure::SavedServerChanged) {
                    reply["serverChanged"] = Value::Bool(true);
                }
                if matches!(error, Failure::OtherProfile) {
                    reply["otherProfile"] = Value::Bool(true);
                }
                reply
            }
        };
        if let Some(number) = ask {
            self.viewing.places.settle(number);
        }
        reply
    }

    fn dispatch(&mut self, action: Action, ask: Option<u64>) -> Result<Value, Failure> {
        match action {
            Action::Connect {
                server,
                allow_lan_http,
                hint,
                route,
            } => {
                self.logout();
                let mut server = Server::for_pairing(&server, allow_lan_http)?.with_route(route);
                server.term = self.term.clone();
                server.lan.restore(hint.as_deref());
                let reply = server.post("/QuickConnect/Initiate", None)?;
                let code = PairingCode::new(&server, field(&reply, "Code")?)?;
                let pairing = code.reply();
                self.session = Session::Pairing {
                    server: Box::new(server),
                    secret: field(&reply, "Secret")?.to_owned(),
                    code,
                    missed_polls: 0,
                };
                Ok(pairing)
            }
            Action::Poll => {
                let Session::Pairing {
                    server,
                    secret,
                    code,
                    missed_polls,
                } = &mut self.session
                else {
                    return Err(Failure::InvalidRequest);
                };
                // Keep the code alive across brief transport failures. Retry only
                // the idempotent status read on the normal five-second cadence.
                let reply = match server.get("/QuickConnect/Connect", &[("secret", secret)]) {
                    Err(Failure::Unavailable) if *missed_polls < 2 => {
                        *missed_polls += 1;
                        return Ok(code.reply());
                    }
                    Err(Failure::Unavailable) => return Err(Failure::PairingUnavailable),
                    result => result?,
                };
                *missed_polls = 0;
                match reply["Authenticated"].as_bool() {
                    Some(false) => {
                        if reply.get("Code").is_some() {
                            let digits = field(&reply, "Code")?;
                            if digits != code.digits {
                                *code = PairingCode::new(server, digits)?;
                            }
                        }
                        return Ok(code.reply());
                    }
                    Some(true) => {}
                    None => return Err(Failure::InvalidReply),
                }
                let login = server.post(
                    "/Users/AuthenticateWithQuickConnect",
                    Some(json!({"Secret":secret})),
                )?;
                let Session::Pairing { server, .. } = std::mem::take(&mut self.session) else {
                    return Err(Failure::InvalidRequest);
                };
                self.authorize(*server, login, true)
            }
            Action::Login {
                server,
                username,
                password,
                hint,
                route,
            } => {
                self.logout();
                let mut server = Server::new(&server)?.with_route(route);
                server.term = self.term.clone();
                server.lan.restore(hint.as_deref());
                if username.trim().is_empty() {
                    return Err(Failure::InvalidRequest);
                }
                let reply = server.post(
                    "/Users/AuthenticateByName",
                    Some(json!({
                        "Username":username.trim(), "Pw":password,
                    })),
                )?;
                self.authorize(server, reply, false)
            }
            Action::Restore {
                server,
                credential,
                hint,
                route,
                gives_way,
            } => {
                if !matches!(self.session, Session::SignedOut) {
                    return Err(Failure::InvalidRequest);
                }
                let restore = move || {
                    credential::Credential::restore(&server, &credential, route, hint.as_deref())
                };
                let (mut server, grant, login) = if gives_way {
                    self.term
                        .unless_left(restore)
                        .ok_or(Failure::Unavailable)??
                } else {
                    restore()?
                };
                server.term = self.term.clone();
                self.activate(server, &login, Some(grant), Scope::AwaitingPolicy)
            }
            Action::Disconnect => {
                self.clear_playback();
                self.session = Session::SignedOut;
                Ok(json!({}))
            }
            Action::Logout => {
                self.logout();
                Ok(json!({}))
            }
            action => {
                let Session::Ready(server) = &self.session else {
                    return Err(Failure::Expired);
                };
                if (self.held_queue.is_some() || self.policy_refused)
                    && !matches!(action, Action::Visibility { .. } | Action::Observe(_))
                {
                    return Err(if self.policy_refused {
                        Failure::AccountClosed
                    } else {
                        Failure::Unavailable
                    });
                }
                if matches!(self.scope, Scope::AwaitingPolicy)
                    && !matches!(action, Action::Visibility { .. })
                {
                    return Err(Failure::InvalidRequest);
                }
                self.viewing.forget_cleared();
                let visibility = &server.visibility()?;
                let (shelf, browse, mut page, identities) = match action {
                    Action::Visibility {
                        show_adult,
                        private_libraries,
                        allowed_libraries,
                        private_session,
                        viewing,
                        libraries,
                        check_folders,
                        live,
                    } => {
                        self.connection = None;
                        self.live = live
                            && !cfg!(any(
                                target_os = "ios",
                                target_os = "tvos",
                                target_os = "android"
                            ));
                        self.policy_refused = false;
                        self.out_of_hours = None;
                        if self.viewing.private != private_session {
                            self.held_queue = None;
                            self.queue = queue::Queue::default();
                            self.saved = direct::saved::Playlists::default();
                        }
                        self.viewing.hold(private_session);
                        let prior = std::mem::take(&mut self.queue);
                        self.saved.hold_added();
                        self.rows = Default::default();
                        self.comparison = None;
                        self.catalogue = Catalogue::default();
                        self.libraries = libraries::Libraries::telling(&self.news, self.live);
                        self.remote = remote::Remote::default();
                        self.page_preview = None;
                        self.page_focus = None;
                        self.scout = None;
                        self.handoff = None;
                        close_stream(&mut self.tv_stream, &mut self.tv_ending);
                        self.music = direct::Music::default();
                        if !matches!(self.scope, Scope::AwaitingPolicy) {
                            self.scope = Scope::Closed;
                        }
                        server.set_visibility(Visibility::closed())?;
                        let policy = match Visibility::load(
                            server,
                            show_adult,
                            private_libraries,
                            allowed_libraries,
                            libraries,
                        ) {
                            Err(Failure::AccountClosed) => {
                                self.policy_refused = true;
                                self.held_queue.get_or_insert(prior);
                                return Err(Failure::AccountClosed);
                            }
                            other => other?,
                        };
                        let mut reply = self.viewing.configure(viewing, private_session);
                        if let Some(profile) = self.viewing.playlist_profile(&policy) {
                            if let Some(viewer) = self.viewing.preference_profile() {
                                viewers::note(&profile, &viewer);
                            }
                            reply["playlistProfile"] = profile.into();
                        }
                        if let Some(profile) = self.viewing.preference_profile() {
                            reply["preferenceProfile"] = profile.into();
                        }
                        if libraries {
                            reply["libraries"] = self.libraries.load(&policy);
                        }
                        if let Some(choices) = policy.choices() {
                            reply["choices"] = choices.into();
                        }
                        self.catalogue = Catalogue::within(policy.folders());
                        self.remote.catalogue = Catalogue::within(policy.folders());
                        let profile = self.viewing.playlist_profile(&policy);
                        server.set_visibility(policy)?;
                        if let Err(error) = self.saved.recheck(server, profile.as_deref()) {
                            self.policy_refused = matches!(error, Failure::AccountClosed);
                            self.held_queue.get_or_insert(prior);
                            server.set_visibility(Visibility::closed())?;
                            return Err(error);
                        }
                        if let Some(mut held) = self.held_queue.take() {
                            if let Err(error) = held.recheck(server) {
                                self.policy_refused = matches!(error, Failure::AccountClosed);
                                self.held_queue = Some(held);
                                server.set_visibility(Visibility::closed())?;
                                return Err(error);
                            }
                            self.queue = held;
                            reply["queued"] = self.queue.rows();
                        }
                        self.scope = Scope::Configured;
                        if check_folders {
                            server.visibility()?.folders().start(server);
                        }
                        if self.live && !private_session {
                            self.connection =
                                self.news.follow(server, false, &self.libraries.lists);
                        }
                        direct::saved::rows_changed();
                        return Ok(reply);
                    }
                    Action::Fresh => {
                        let (page, identities) = fresh::read(server, visibility, &self.viewing)?;
                        let partial = page["partial"] == true;
                        self.catalogue.update_with_identities(
                            Shelf::Fresh,
                            page,
                            identities,
                            &self.viewing,
                        )?;
                        let mut reply = json!({"fresh":self.catalogue.fresh()});
                        if partial {
                            reply["partial"] = true.into();
                        }
                        return Ok(reply);
                    }
                    Action::Children(page) => {
                        let folder = page.key();
                        // A phone met the refusal, and the window still shows what that closed. Only
                        // a folder that is open is read again, and only from its start.
                        let anew = page.begins() && self.libraries.is_open(&folder);
                        if !anew && self.remote.untold.contains(&folder) {
                            let mut reply = libraries::refusal();
                            self.tell_refused(&mut reply);
                            return Ok(reply);
                        }
                        let mut reply = self.libraries.children(
                            server,
                            visibility,
                            &self.viewing,
                            &mut self.catalogue,
                            page,
                        )?;
                        if reply["accessDenied"] == true {
                            self.tell_refused(&mut reply);
                        } else {
                            self.opens_again(folder);
                        }
                        return Ok(reply);
                    }
                    Action::News { folders } => {
                        // What comes from now on has a later number.
                        let number = self.news.number();
                        let mut reply = json!({"news":number});
                        let before = self.catalogue.home(&self.viewing);
                        let ready = self.libraries.lists.take();
                        // `before` was looked at when these folders were hidden already.
                        let hides_shown = ready.hides_others && self.catalogue.hides_on_home();
                        for item in &ready.gone {
                            let id = item.simple().to_string();
                            self.catalogue.withdraw_title(&id);
                            self.remote.catalogue.withdraw_title(&id);
                        }
                        let mut fits = true;
                        if let Some((browse, tape)) = ready.begun {
                            let begun = server::replay(tape, || {
                                catalogue(
                                    server,
                                    visibility,
                                    None,
                                    true,
                                    None,
                                    browse,
                                    &self.viewing,
                                )
                            });
                            match begun {
                                Ok((page, identities)) => {
                                    self.catalogue.update_with_identities(
                                        Shelf::Resume,
                                        page,
                                        identities,
                                        &self.viewing,
                                    )?;
                                }
                                Err(_) => fits = false,
                            }
                        }
                        if let Some(((browse, films), tape)) = ready.home {
                            let newest = server::replay(tape, || {
                                recent(server, visibility, browse, films, &self.viewing)
                            });
                            match newest {
                                Ok(newest) => {
                                    let (page, identities) =
                                        newest.shelve(&mut self.catalogue, &self.viewing)?;
                                    self.catalogue.update_with_identities(
                                        Shelf::Recent,
                                        page,
                                        identities,
                                        &self.viewing,
                                    )?;
                                    self.catalogue.fills_recent(visibility.folders().set());
                                }
                                Err(_) => fits = false,
                            }
                        }
                        let home = self.catalogue.home(&self.viewing);
                        if home != before || hides_shown {
                            reply["home"] = home;
                        }
                        if ready.hides_others {
                            let set = visibility.folders().set();
                            reply["hiddenSet"] = set.into();
                            self.libraries.lists.told_hidden(set);
                        }
                        if let Some((browse, films)) = ready.movies {
                            let took = match films {
                                news::ListNews::Again => Err(Failure::InvalidRequest),
                                news::ListNews::Patch(patch) => server::replay(patch.tape, || {
                                    let mut rows = Vec::new();
                                    let mut identities = std::collections::HashMap::new();
                                    for ids in patch.fresh.chunks(PAGE_SIZE) {
                                        let page = movies_by_ids(server, ids, browse)?;
                                        let page = page["Items"]
                                            .as_array()
                                            .ok_or(Failure::InvalidReply)?;
                                        visibility.prepare(server, page)?;
                                        rows.extend(films_of(
                                            page,
                                            browse,
                                            visibility,
                                            &mut identities,
                                        ));
                                    }
                                    self.catalogue.reorder_movies(
                                        &patch.order,
                                        &patch.fresh,
                                        rows,
                                        identities,
                                    )
                                }),
                            };
                            reply["movies"] = true.into();
                            if took.is_err() {
                                reply["moviesFrom"] = 0.into();
                            }
                        }
                        let (mut changed, mut again) = (Vec::new(), Vec::new());
                        for folder in folders {
                            let key = (folder.root, folder.parent);
                            match self.libraries.news(
                                (server, visibility),
                                &self.viewing,
                                &mut self.catalogue,
                                key,
                                (folder.since, number),
                            ) {
                                Some(Value::Null) => {}
                                Some(patch) => changed.push(patch),
                                None => again.push(json!({
                                    "root":key.0.simple().to_string(),
                                    "parent":key.1.simple().to_string(),
                                })),
                            }
                        }
                        reply["folders"] = changed.into();
                        reply["reread"] = again.into();
                        if !fits && !std::mem::replace(&mut self.refitted, true) {
                            self.news.network_changed(); // which compares everything
                        } else if fits {
                            self.refitted = false;
                        }
                        // A phone has met a refusal.
                        if !self.remote.untold.is_empty() {
                            self.tell_refused(&mut reply);
                        }
                        return Ok(reply);
                    }
                    Action::QueueMusic { root, parent, ids } => {
                        let tracks = self.catalogue.music_tracks(root, parent)?;
                        return self.music.queue(server, parent, tracks, ids);
                    }
                    Action::TvPlay {
                        id,
                        start,
                        hdr,
                        safe,
                        picture,
                        audio,
                        tv,
                        iphone,
                        resume,
                        phone_resume,
                    } => {
                        self.catalogue.title(&id)?;
                        let row = self.catalogue.row(&id)?;
                        let item = Uuid::parse_str(&id).map_err(|_| Failure::InvalidRequest)?;
                        close_stream(&mut self.tv_stream, &mut self.tv_ending);
                        self.viewing.forget_streams(self.tv_place.take());
                        let info = server.playback_info(item)?;
                        // A TV names no directory for places, and a private session has none.
                        let keeps = self.viewing.settled();
                        let edition = keeps.then(|| self.viewing.kept_edition(item)).flatten();
                        let (source, multiple, edition) = server::tv_source(&info, edition)?;
                        // Another file of the film has tracks of its own.
                        let film = format!("{} {}", item.simple(), source["Id"]);
                        let audio = audio.as_deref().and_then(TrackId::parse);
                        let sounds = tv_sounds::Sounds::of(&film, source, audio);
                        let phone_resume = phone_resume.filter(|_| !iphone);
                        let mut row = std::borrow::Cow::Borrowed(row);
                        let (mut start, mut named) = (start, false);
                        if let Some(phone) = &phone_resume {
                            let multiple = multiple || row["multiple"] == true;
                            let place = match self.viewing.private {
                                true => tv_resume::Place::default(),
                                false => phone.resolve(server, item, source, multiple)?,
                            };
                            (start, named) = (place.position, place.named);
                            // A place kept here is weighed against what the server says now, and
                            // not against the list.
                            let row = row.to_mut();
                            row["position"] = start.into();
                            if let (Some(when), Some(fields)) = (place.when, row.as_object_mut()) {
                                fields.insert("lastPlayed".into(), when.into());
                                fields.remove("device");
                            }
                        }
                        let mut place = None;
                        if keeps {
                            // The loopback address is another one each time and ends with it.
                            let key = format!("okptv://{}", Uuid::new_v4().simple());
                            // No server is told of this place, whatever the viewer has agreed to
                            // for Direct Play.
                            let mut kept = json!({"stream":key, "canReport":false});
                            let original = viewing::Original {
                                item,
                                row: &row,
                                source,
                                multiple,
                                length: 0,
                            };
                            let own = viewing::Own { edition, named };
                            self.viewing
                                .open_for(Some(own), server, original, &mut kept)?;
                            if resume || phone_resume.is_some() {
                                // Without a document there is only what the server said.
                                let otherwise = if resume { 0.0 } else { start };
                                start = kept["resumeAt"].as_f64().unwrap_or(otherwise);
                            }
                            place = Some(key);
                        }
                        let tv = tv.unwrap_or_else(|| match iphone {
                            true => tv_format::Tv::iphone(hdr),
                            false => tv_format::Tv::apple(hdr),
                        });
                        let opened = server.tv_stream(
                            item,
                            source,
                            start,
                            &tv,
                            safe,
                            picture,
                            sounds.chosen(),
                        );
                        if opened.is_err() {
                            self.viewing.forget_streams(place.take());
                        }
                        let (stream, copied) = opened?;
                        let mut reply = json!({"stream":stream.url(),"copied":copied,
                            "fileRevision": direct::options::revision(source, multiple),
                            "tracks": {"audio":sounds.tracks,"audioOn":sounds.on(),
                                "subtitles":stream.rows(&film),"note":stream.note()}});
                        if let Some(place) = &place {
                            reply["place"] = place.as_str().into();
                        }
                        if place.is_some() || phone_resume.is_some() {
                            reply["start"] = start.into();
                        }
                        if iphone {
                            // It plays the first sound and no pictures as subtitles, and says so.
                            let streams = source["MediaStreams"].as_array();
                            let streams = streams.into_iter().flatten();
                            let sounds = streams.filter(|stream| stream["Type"] == "Audio");
                            reply["sounds"] = sounds.count().into();
                            reply["captions"] = json!(stream.subtitles());
                        }
                        // Another edition is a title of its own, with marks on its own clock.
                        let edition = source["Id"].as_str();
                        let edition = edition.and_then(|id| Uuid::parse_str(id).ok());
                        let of_file = if multiple { edition } else { Some(item) };
                        let intro = of_file.map(|item| {
                            let server = Arc::downgrade(server);
                            intro::IntroLease::register(stream.url(), server, item)
                        });
                        self.tv_stream = Some(TvStream {
                            proxy: stream,
                            _intro: intro,
                            source: self.catalogue.source(&id),
                            id,
                        });
                        self.tv_place = place;
                        return Ok(reply);
                    }
                    Action::TvTimes => {
                        return Ok(json!({
                            "times":self.tv_stream.as_ref().map(|s| s.proxy.times()),
                            "captions":self.tv_stream.as_ref().map(|s| s.proxy.subtitles()),
                            // An app that goes to sleep before cuts off the word to the server.
                            "ending":self.tv_ending.iter().any(|proxy| !proxy.is_over()),
                        }));
                    }
                    Action::TvText => {
                        if let Some(stream) = &self.tv_stream {
                            stream.proxy.ask_again_for_subtitles();
                        }
                        return Ok(json!({}));
                    }
                    Action::TvStop => {
                        close_stream(&mut self.tv_stream, &mut self.tv_ending);
                        self.viewing.forget_streams(self.tv_place.take());
                        return Ok(json!({}));
                    }
                    Action::PlayMusic { root, parent, id } => {
                        let key = id.simple().to_string();
                        let row = self
                            .catalogue
                            .music_tracks(root, parent)?
                            .into_iter()
                            .find(|row| row["id"] == key)
                            .ok_or(Failure::InvalidRequest)?;
                        return self.music.prepare(server, parent, id, row, None);
                    }
                    Action::Credential => {
                        if self.viewing.private || !matches!(self.scope, Scope::Configured) {
                            return Err(Failure::InvalidRequest);
                        }
                        return self
                            .credential
                            .as_ref()
                            .ok_or(Failure::InvalidReply)?
                            .export();
                    }
                    Action::Home => {
                        return Ok(json!({"home":self.catalogue.home(&self.viewing)}));
                    }
                    Action::Folders { retry } => {
                        let folders = visibility.folders();
                        if matches!(self.scope, Scope::Configured) {
                            if retry {
                                folders.retry();
                            }
                            folders.start(server);
                        }
                        let mut reply = match folders.progress() {
                            Progress::Loading => json!({"folders":"loading"}),
                            Progress::Ready => json!({"folders":"ready"}),
                            Progress::Later(wait) => {
                                json!({"folders":"later","again":wait.as_secs() + 1})
                            }
                        };
                        let set = folders.set();
                        reply["hiddenSet"] = set.into();
                        self.libraries.lists.told_hidden(set);
                        if self.catalogue.recent_has_gaps(set) {
                            reply["refill"] = true.into();
                        }
                        if folders.needs_proof() {
                            let locations = self.catalogue.home_locations();
                            if !locations.is_empty() {
                                visibility.prove_short(server, &locations)?;
                                reply["home"] = self.catalogue.home(&self.viewing);
                            }
                        } else if set > 0 {
                            reply["home"] = self.catalogue.home(&self.viewing);
                        }
                        return Ok(reply);
                    }
                    Action::Opened { id } => {
                        self.catalogue.open_page(&id, &self.viewing)?;
                        return Ok(json!({}));
                    }
                    Action::History => (
                        Shelf::History,
                        true,
                        self.viewing.history(server, visibility, |item| {
                            let id = item.simple().to_string();
                            self.catalogue.withdraw_title(&id);
                            self.remote.catalogue.withdraw_title(&id);
                        })?,
                        std::collections::HashMap::new(),
                    ),
                    Action::Following { id } => (
                        Shelf::Following,
                        true,
                        self.viewing.following(server, visibility, &id)?,
                        std::collections::HashMap::new(),
                    ),
                    Action::Lookup { query } => {
                        let (page, identities) = catalogue(
                            server,
                            visibility,
                            None,
                            false,
                            Some(query.trim()),
                            true,
                            &self.viewing,
                        )?;
                        (Shelf::Lookup, true, page, identities)
                    }
                    Action::Verify {
                        id,
                        version,
                        revision,
                        path,
                        confirmed,
                        report,
                    } => {
                        self.comparison = None;
                        if !confirmed || !self.viewing.writable() {
                            return Err(Failure::InvalidRequest);
                        }
                        let row = self.catalogue.row(&id)?;
                        let job = identity::Comparison::start(
                            server, row, &id, &version, &revision, &path, report,
                        )?;
                        let result = job.status();
                        if result["ticket"].is_string() {
                            self.comparison = Some(job);
                        }
                        return Ok(result);
                    }
                    Action::Compare { ticket } => {
                        return identity::advance(
                            server,
                            &mut self.comparison,
                            &ticket,
                            &mut self.viewing,
                        );
                    }
                    Action::CancelCompare => {
                        self.comparison = None;
                        return Ok(json!({}));
                    }
                    Action::Enqueue {
                        id,
                        version,
                        selection,
                    } => {
                        return self
                            .queue
                            .insert(server, &self.catalogue, id, version, selection);
                    }
                    Action::QueueRow {
                        id,
                        version,
                        selection,
                    } => {
                        self.catalogue.row(&id)?;
                        let item = Uuid::parse_str(&id).map_err(|_| Failure::InvalidRequest)?;
                        let profile = self.viewing.playlist_profile(visibility);
                        let account = self.viewing.account().unwrap_or_default().to_owned();
                        return self.saved.add(
                            server,
                            &self.viewing.places,
                            &account,
                            profile.as_deref(),
                            item,
                            (version, selection),
                        );
                    }
                    Action::Unqueue { id } => return Ok(json!({"queued":self.queue.remove(&id)})),
                    Action::CapturePlaylist {
                        streams,
                        album,
                        videos,
                    } => {
                        return match videos {
                            Some(videos) if streams.is_empty() && album.is_none() => {
                                direct::saved::capture_videos(self, server, videos)
                            }
                            Some(_) => Err(Failure::InvalidRequest),
                            None => direct::saved::capture(self, server, streams, album),
                        };
                    }
                    action @ (Action::PreparePlaylist { .. } | Action::AuthorizeRows { .. }) => {
                        let one_by_one = matches!(action, Action::AuthorizeRows { .. });
                        let (Action::PreparePlaylist { sources }
                        | Action::AuthorizeRows { sources }) = action
                        else {
                            return Err(Failure::InvalidRequest);
                        };
                        let profile = self
                            .viewing
                            .playlist_profile(visibility)
                            .ok_or(Failure::InvalidRequest)?;
                        let account = self.viewing.account().unwrap_or_default().to_owned();
                        return self.saved.prepare(
                            server,
                            &self.viewing.places,
                            &account,
                            &profile,
                            sources,
                            one_by_one,
                        );
                    }
                    Action::ActivatePlaylist { batch } => {
                        return self.saved.activate(batch);
                    }
                    Action::PlaylistThumbnail { stream } => {
                        if self.viewing.playlist_profile(visibility).is_none() {
                            return Ok(json!({"images":{}}));
                        }
                        let image =
                            self.saved
                                .thumbnail(server, &stream, self.viewing.posters.as_ref())?;
                        return Ok(match image {
                            Some(image) => json!({"images":{"current":image}}),
                            None => json!({"images":{}}),
                        });
                    }
                    Action::PlayQueued { id, private } => {
                        let entry = self.queue.next(&id)?;
                        let mut result = direct::prepare(
                            server,
                            &id,
                            &entry.row,
                            direct::Wanted::Version(&entry.version),
                            Some(&entry.selection),
                            &mut self.handoff,
                            &mut self.viewing,
                        )?;
                        let private = private || self.viewing.private;
                        let leave = self.rows.leave(private, entry.row["multiple"] == true);
                        if let Some(stream) = result["stream"].as_str() {
                            direct::again::allow(stream, leave);
                        }
                        result["queued"] = self.queue.remove(&id);
                        return Ok(result);
                    }
                    Action::Consent { enabled } => {
                        return self.viewing.configure_sync(enabled, ask);
                    }
                    Action::Observe(sample) => {
                        // A shell cannot tell a song from a film that was unavailable before.
                        if direct::saved::is_music(sample.stream()) {
                            return Ok(json!({}));
                        }
                        if let Some(reply) = self.viewing.report_owed(server, &sample, ask) {
                            return reply;
                        }
                        let follows = self.viewing.may_follow(&sample);
                        let arrival = self.viewing.arrival(ask);
                        if !films::keeps_place(sample.stream())
                            || (follows
                                && !direct::saved::can_follow(server, sample.stream())
                                && !direct::again::can_follow(server, sample.stream()))
                        {
                            return Ok(viewing::unknown());
                        }
                        let unproven = self.viewing.unproven(sample.stream());
                        let unseen = follows
                            && (sample.plays() || self.viewing.played_unseen(sample.stream()));
                        let closed = self.out_of_hours.as_ref().is_some_and(|(stream, at)| {
                            stream == sample.stream() && at.elapsed() < ASK_FOR_HOURS
                        });
                        if closed && !sample.stopped() && (unproven.is_some() || unseen) {
                            if unseen {
                                self.viewing.plays_unseen(sample.stream(), arrival);
                            }
                            return Ok(json!({"error":Failure::AccountClosed.message(),
                                "expired":false, "watching":true}));
                        }
                        if let Some(item) = unproven {
                            // The policy changed over the film. Nothing is written before the new
                            // one is known to allow it.
                            let answer = if self.viewing.settled() {
                                direct::saved::allows(server, item)
                            } else if self.policy_refused {
                                Err(Failure::AccountClosed)
                            } else {
                                Err(Failure::Unavailable) // it did not get through yet
                            };
                            match answer {
                                Ok(allowed) => {
                                    self.viewing.prove(sample.stream(), allowed);
                                    if !allowed && sample.stopped() {
                                        // It is closed already: there is nothing left to say.
                                        return Ok(json!({"error":Failure::NotKept.message(),
                                            "expired":false, "unknown":true}));
                                    }
                                    if !allowed {
                                        return Err(Failure::NotKept);
                                    }
                                }
                                Err(error) if later(&error) && !sample.stopped() => {
                                    self.out_of_hours = refused_at(&error, sample.stream());
                                    return Ok(
                                        json!({"error":error.message(), "expired":false, "watching":true}),
                                    );
                                }
                                Err(error) => {
                                    self.viewing.prove(sample.stream(), false);
                                    return Err(error);
                                }
                            }
                        }
                        if follows {
                            if !sample.plays() && !self.viewing.played_unseen(sample.stream()) {
                                // Nothing to keep yet, and no mistake: a film may begin with
                                // buffering. It is followed from the first sample that plays.
                                return Ok(json!({"watching": !sample.stopped()}));
                            }
                            let followed =
                                direct::saved::follow(server, &mut self.viewing, sample.stream())
                                    .and_then(|()| {
                                        let viewing = &mut self.viewing;
                                        direct::again::follow(server, viewing, sample.stream())
                                    });
                            if let Err(error) = followed {
                                // The next sample asks again. An expired sign-in ends it.
                                if sample.stopped() || !later(&error) {
                                    self.viewing.seen(sample.stream(), sample.stopped());
                                    return Err(error);
                                }
                                self.viewing.plays_unseen(sample.stream(), arrival);
                                self.out_of_hours = refused_at(&error, sample.stream());
                                return Ok(
                                    json!({"error":error.message(), "expired":false, "watching":true}),
                                );
                            }
                            self.viewing.seen(sample.stream(), sample.stopped());
                        }
                        return self.viewing.observe(server, &sample, arrival);
                    }
                    Action::KeepViewing { viewing } => {
                        if !matches!(self.scope, Scope::Configured) {
                            return Err(Failure::InvalidRequest);
                        }
                        // A private session is over.
                        self.rows = Default::default();
                        self.viewing.hold(false);
                        if self.live && self.connection.is_none() {
                            self.connection = self.news.follow(server, true, &self.libraries.lists);
                        }
                        return Ok(self.viewing.configure(Some(viewing), false));
                    }
                    Action::ClearViewing => {
                        self.comparison = None;
                        self.catalogue.forget_history();
                        let mut reply = self.viewing.clear()?;
                        self.catalogue.refresh_search(&mut reply);
                        reply["home"] = self.catalogue.home(&self.viewing);
                        return Ok(reply);
                    }
                    Action::RetainViewing { days } => {
                        self.catalogue.forget_history();
                        let mut reply = self.viewing.retain(days)?;
                        reply["home"] = self.catalogue.home(&self.viewing);
                        return Ok(reply);
                    }
                    Action::Resume { browse } if self.viewing.private => (
                        Shelf::Resume,
                        browse,
                        json!({"items":[]}),
                        std::collections::HashMap::new(),
                    ),
                    Action::Resume { browse } => {
                        let (page, identities) =
                            catalogue(server, visibility, None, true, None, browse, &self.viewing)?;
                        self.libraries.lists.read_begun(browse, &page);
                        (Shelf::Resume, browse, page, identities)
                    }
                    Action::Recent { browse, films } => {
                        let set = visibility.folders().set();
                        let newest = recent(server, visibility, browse, films, &self.viewing)?;
                        let rows = newest.ids();
                        let (page, identities) =
                            newest.shelve(&mut self.catalogue, &self.viewing)?;
                        let whole = page["filmsMissing"] != true;
                        let lists = &self.libraries.lists;
                        lists.read_recent((browse, films), rows, whole);
                        self.catalogue.fills_recent(set);
                        (Shelf::Recent, browse, page, identities)
                    }
                    Action::Movies { offset, browse } => {
                        if visibility.folders().needs_proof() {
                            return Ok(
                                json!({"items":[], "missing":Failure::FoldersUnavailable.message()}),
                            );
                        }
                        let (mut page, identities) = movies(
                            server,
                            visibility,
                            None,
                            offset,
                            browse,
                            self.viewing.private,
                        )?;
                        let rows = page.as_object_mut().and_then(|page| page.remove("rows"));
                        let rows: Vec<news::Row> = rows
                            .and_then(|rows| serde_json::from_value(rows).ok())
                            .unwrap_or_default();
                        self.libraries.lists.read_movies(browse, &page, &rows);
                        (Shelf::Movies(offset), browse, page, identities)
                    }
                    Action::Search { query, browse } => {
                        let (page, identities) = catalogue(
                            server,
                            visibility,
                            None,
                            false,
                            Some(query.trim()),
                            browse,
                            &self.viewing,
                        )?;
                        (Shelf::Search, browse, page, identities)
                    }
                    Action::Find {
                        root,
                        parent,
                        query,
                    } => {
                        if !self.libraries.is_open(&(root, parent))
                            || !visibility.not_denied(parent)
                        {
                            return Err(Failure::InvalidRequest);
                        }
                        // Some folders the server cannot search. Their page lists the titles itself.
                        let searched = self.libraries.is_searched(&(root, parent));
                        let query = if searched { query.trim() } else { "" };
                        let (page, identities) = catalogue(
                            server,
                            visibility,
                            Some(parent),
                            false,
                            Some(query),
                            true,
                            &self.viewing,
                        )?;
                        (Shelf::Found(root, parent), true, page, identities)
                    }
                    Action::Discover(options) => {
                        if visibility.folders().needs_proof() {
                            return Ok(
                                json!({"items":[], "missing":Failure::FoldersUnavailable.message()}),
                            );
                        }
                        return Ok(self.catalogue.discover(options));
                    }
                    Action::VideoThumbnail { id } => {
                        if self.viewing.private {
                            return Ok(json!({"images":{}}));
                        }
                        self.catalogue.title(&id)?;
                        let row = self
                            .catalogue
                            .artwork_row(&id)
                            .ok_or(Failure::InvalidRequest)?;
                        let image = posters::video_thumbnail(
                            server,
                            &id,
                            row,
                            self.viewing.posters.as_ref(),
                        )?;
                        return Ok(match image {
                            Some(image) => json!({"images":{(id):image}}),
                            None => json!({"images":{}}),
                        });
                    }
                    Action::Backdrop { id } => {
                        self.catalogue.title(&id)?;
                        if !matches!(self.scope, Scope::Legacy)
                            && !self.catalogue.allows_artwork(&id)
                        {
                            return Ok(json!({"images":{}}));
                        }
                        return match artwork(server, &id, true) {
                            Ok(image) => Ok(json!({"images":{(id):image}})),
                            Err(Failure::Expired) => Err(Failure::Expired),
                            Err(_) => Ok(json!({"images":{}})),
                        };
                    }
                    Action::Wide { id } => {
                        if !matches!(self.scope, Scope::Legacy)
                            && !self.catalogue.allows_artwork(&id)
                        {
                            return Ok(json!({"images":{}}));
                        }
                        for (kind, whole) in [("Backdrop/0", false), ("Primary", true)] {
                            match download_artwork(server, &id, kind, true) {
                                Ok(image) => {
                                    let image = STANDARD.encode(image);
                                    return Ok(json!({"images":{(id):image},"whole":whole}));
                                }
                                Err(Failure::Expired) => return Err(Failure::Expired),
                                Err(_) => {}
                            }
                        }
                        return Ok(json!({"images":{}}));
                    }
                    Action::Artwork { id } => {
                        if !matches!(self.scope, Scope::Legacy)
                            && !self.catalogue.allows_artwork(&id)
                        {
                            return Err(Failure::InvalidRequest);
                        }
                        let image = posters::get(
                            server,
                            &id,
                            &self.catalogue,
                            self.viewing.posters.as_ref(),
                        )?;
                        return Ok(json!({"image": image}));
                    }
                    Action::Artworks { mut ids } => {
                        if !matches!(self.scope, Scope::Legacy) {
                            ids.retain(|id| self.catalogue.allows_artwork(id));
                        }
                        return artworks(
                            server,
                            &ids,
                            &self.catalogue,
                            self.viewing.posters.as_ref(),
                        );
                    }
                    Action::Still { id } => {
                        let row = self.catalogue.row(&id)?;
                        if row["artwork"] == true
                            || !matches!(self.scope, Scope::Legacy)
                                && !self.catalogue.allows_artwork(&id)
                        {
                            return Err(Failure::InvalidRequest);
                        }
                        let kept = posters::kept_still(self.viewing.posters.as_ref(), &id, row);
                        return Ok(match kept {
                            Some(image) => json!({"images":{(id):image}}),
                            None => json!({"stream":direct::still(server, &id)?}),
                        });
                    }
                    Action::KeepStill { id, image } => {
                        // The access may have ended while the frame was decoded.
                        let row = self.catalogue.row(&id)?;
                        if !matches!(self.scope, Scope::Legacy)
                            && !self.catalogue.allows_artwork(&id)
                        {
                            return Err(Failure::InvalidRequest);
                        }
                        posters::keep_still(self.viewing.posters.as_ref(), &id, row, &image)?;
                        return Ok(json!({"images":{(id):image}}));
                    }
                    Action::Details { id } => {
                        self.catalogue.title(&id)?;
                        let item = Uuid::parse_str(&id).map_err(|_| Failure::InvalidRequest)?;
                        let (versions, multiple) = {
                            let place = self.viewing.kept_edition(item);
                            direct::options::details(server, item, place.as_deref())?
                        };
                        let (lease, mut result) = focus::page(server, item, !multiple)?;
                        self.page_preview = if !multiple && versions.len() == 1 {
                            let key = result["details"]["key"]
                                .as_str()
                                .ok_or(Failure::InvalidReply)?;
                            versions[0]["id"]
                                .as_str()
                                .and_then(|id| Uuid::parse_str(id).ok())
                                .map(|id| {
                                    trickplay::PreviewLease::register(
                                        key,
                                        Arc::downgrade(server),
                                        item,
                                        id,
                                    )
                                })
                        } else {
                            None
                        };
                        self.page_focus = Some(lease);
                        result["versions"] = json!(versions);
                        result["multiple"] = json!(multiple);
                        return Ok(result);
                    }
                    Action::Similar { id } => {
                        self.catalogue.title(&id)?;
                        let found = similar(server, visibility, &id, self.viewing.private)?;
                        return self.catalogue.relate(&id, found, &self.viewing);
                    }
                    Action::TvRestore { id } => {
                        if self.viewing.private || !matches!(self.scope, Scope::Configured) {
                            return Err(Failure::InvalidRequest);
                        }
                        let row =
                            match title(server, visibility, id, &self.viewing, TitleUse::Restore) {
                                Err(Failure::Hidden) => return Err(Failure::NotListed),
                                result => result?,
                            };
                        return self.catalogue.update(
                            Shelf::Lookup,
                            json!({"items":[row]}),
                            &self.viewing,
                        );
                    }
                    Action::Row { id } => {
                        let mut page = json!({"items":[self.catalogue.row(&id)?]});
                        self.viewing.redact(&mut page);
                        return Ok(page);
                    }
                    Action::Scout { library } => {
                        if self.scout.is_none()
                            && let Some(cache) = &self.viewing.posters
                        {
                            let (root, account) = cache.location();
                            self.scout = scout::Scout::start(server, root, account, &self.scenes);
                        }
                        if let Some(scout) = &self.scout {
                            scout.prepare_library(library);
                        }
                        return Ok(json!({}));
                    }
                    Action::Play {
                        id,
                        version,
                        edition,
                        selection,
                        allow_copy,
                        lookup,
                        folder,
                        private,
                    } => {
                        let found;
                        let mut edition = edition;
                        let row = match self.catalogue.row(&id) {
                            Err(_) if lookup => {
                                match self.scope {
                                    Scope::Configured => {}
                                    // The policy did not get through.
                                    Scope::Closed => return Err(Failure::Unavailable),
                                    _ => return Err(Failure::InvalidRequest),
                                }
                                let item =
                                    Uuid::parse_str(&id).map_err(|_| Failure::InvalidRequest)?;
                                found =
                                    title(server, visibility, item, &self.viewing, TitleUse::Play)?;
                                &found
                            }
                            listed => listed?,
                        };
                        // A shelf names the edition only once the history is there.
                        if lookup
                            && row["multiple"] == true
                            && version.is_none()
                            && edition.is_none()
                            && let Ok(item) = Uuid::parse_str(&id)
                        {
                            edition = self.viewing.kept_edition(item);
                        }
                        let wanted = match (&version, &edition) {
                            (Some(version), _) => direct::Wanted::Version(version),
                            (None, Some(edition)) => direct::Wanted::Kept(edition),
                            (None, None) => direct::Wanted::Any,
                        };
                        let mut result = direct::prepare(
                            server,
                            &id,
                            row,
                            wanted,
                            selection.as_ref(),
                            &mut self.handoff,
                            &mut self.viewing,
                        );
                        let private = private || self.viewing.private;
                        let leave = self.rows.leave(private, row["multiple"] == true);
                        if let Ok(reply) = &result
                            && let Some(stream) = reply["stream"].as_str()
                        {
                            direct::again::allow(stream, leave);
                        }
                        if allow_copy
                            && version.is_none()
                            && matches!(&result, Err(Failure::Unavailable))
                            && let Some(copy) = self.viewing.copy_fallback(row)
                        {
                            return Ok(copy);
                        }
                        if let Ok(reply) = &mut result
                            && let Some(opened) = reply["stream"].as_str().and_then(resume_pin)
                            && let Some(profile) = self.viewing.playlist_profile(visibility)
                        {
                            let account = self.viewing.account().unwrap_or_default().to_owned();
                            // The title that was chosen opens also when its folder does not.
                            if let Ok(queue) = self.saved.prepare_folder(
                                server,
                                &self.viewing.places,
                                &account,
                                &profile,
                                &folder,
                                opened,
                            ) {
                                for key in ["playlistBatch", "playlistStreams", "playlistIndex"] {
                                    reply[key] = queue[key].clone();
                                }
                            }
                        }
                        return result;
                    }
                    _ => return Err(Failure::InvalidRequest),
                };
                self.viewing.redact(&mut page);
                self.catalogue.update_with_identities(
                    if browse { shelf } else { Shelf::Single },
                    page,
                    identities,
                    &self.viewing,
                )
            }
        }
    }

    fn authorize(
        &mut self,
        mut server: Server,
        login: Value,
        quick_connect: bool,
    ) -> Result<Value, Failure> {
        server.authorize(field(&login, "AccessToken")?)?;
        if login["User"]["Policy"]["IsDisabled"] == true {
            let _ = server.post("/Sessions/Logout", None);
            return Err(Failure::AccountClosed);
        }
        // Quick Connect may issue a token even to a disabled account.
        if quick_connect {
            server.user = login["User"]["Id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok());
            if matches!(
                server.account(),
                Err(Failure::Expired | Failure::AccountClosed)
            ) {
                let _ = server.post("/Sessions/Logout", None);
                return Err(Failure::AccountClosed);
            }
        }
        let credential = credential::Credential::from_login(&server, &login);
        self.activate(server, &login, credential, Scope::Legacy)
    }

    fn activate(
        &mut self,
        mut server: Server,
        login: &Value,
        credential: Option<credential::Credential>,
        scope: Scope,
    ) -> Result<Value, Failure> {
        let name = field(&login["User"], "Name")?;
        let mut reply = json!({"user":name});
        if server.lan.preferred() {
            reply["verifiedLAN"] = true.into();
        } else if let Some(hint) = server.lan.authenticated() {
            reply["hint"] = hint.into();
        }
        self.viewing.authenticate(server.origin(), login);
        let user = login["User"]["Id"].as_str();
        server.user = user.and_then(|id| Uuid::parse_str(id).ok());
        self.credential = credential;
        self.scope = scope;
        self.session = Session::Ready(Arc::new(server));
        Ok(reply)
    }

    /// The viewer has signed out, and `logout` has not had its turn.
    fn is_left(&self) -> bool {
        matches!(&self.session, Session::Ready(server) if server.term.is_over())
    }

    fn logout(&mut self) {
        self.clear_playback();
        if let Session::Ready(server) = std::mem::take(&mut self.session) {
            let _ = server.post("/Sessions/Logout", None);
        }
    }

    fn clear_playback(&mut self) {
        self.connection = None;
        self.live = false;
        self.scope = Scope::Legacy;
        self.credential = None;
        self.viewing.reset();
        self.queue = queue::Queue::default();
        self.held_queue = None;
        self.policy_refused = false;
        self.saved = direct::saved::Playlists::default();
        self.rows = Default::default();
        self.comparison = None;
        self.page_preview = None;
        self.page_focus = None;
        self.scout = None;
        self.handoff = None;
        close_stream(&mut self.tv_stream, &mut self.tv_ending);
        self.tv_place = None;
        self.music = direct::Music::default();
        self.catalogue = Catalogue::default();
        self.libraries = libraries::Libraries::default();
        self.remote = remote::Remote::default();
        if let Session::Ready(server) = &self.session {
            server.stop_streams();
        }
    }
}

impl Drop for Jellyfin {
    fn drop(&mut self) {
        self.clear_playback();
    }
}

impl Jellyfin {
    /// The server refused a folder. What that closed is closed for the window and for phones alike,
    /// whoever has asked. Saved rows were proven one by one, not through a folder.
    fn close_refused(&mut self) -> HashSet<(Uuid, Uuid)> {
        let closed = self.libraries.take_refused();
        if closed.is_empty() {
            return closed;
        }
        let mut titles = self.catalogue.titles_in(&closed);
        titles.extend(self.remote.catalogue.titles_in(&closed));
        titles.extend(self.queue.titles_in(&closed));
        let stream = self.tv_stream.as_ref();
        let stream = stream.filter(|stream| stream.source.touches(&closed));
        titles.extend(stream.map(|stream| stream.id.clone()));
        self.catalogue.forget_folders(&closed, &titles);
        if closed.iter().any(|(root, folder)| root == folder) {
            self.catalogue.doubt_shelves();
            if self.libraries.lists.forget_shelves() {
                self.news.grow();
            }
        }
        self.remote.catalogue.forget_folders(&closed, &titles);
        if let Some(stream) = &mut self.tv_stream {
            let TvStream { id, source, .. } = stream;
            if titles.contains(id) && !source.survives(&closed, &self.catalogue, id) {
                close_stream(&mut self.tv_stream, &mut self.tv_ending);
            }
        }
        self.music.close(&self.libraries.gone(&closed));
        self.queue.revoke_folders(&closed, &titles, &self.catalogue);
        self.remote.refused = true;
        self.remote.withdraw_answers();
        closed
    }

    /// Say in the window's reply what is closed, also by the refusals that phones have met.
    fn tell_refused(&mut self, reply: &mut Value) {
        let mut closed = self.close_refused();
        closed.extend(self.remote.untold.drain());
        let folders = closed.iter().map(|(root, folder)| {
            json!({"root":root.simple().to_string(), "id":folder.simple().to_string()})
        });
        reply["closed"] = folders.collect();
        if closed.iter().any(|(root, folder)| root == folder) {
            reply["home"] = self.catalogue.home(&self.viewing);
        }
        reply["queued"] = self.queue.rows();
    }

    /// The window has read `folder`, so nothing of an earlier refusal is left to tell about it, nor
    /// about what it lists.
    fn opens_again(&mut self, folder: (Uuid, Uuid)) {
        let libraries = &self.libraries;
        self.remote
            .untold
            .retain(|key| *key != folder && !libraries.lists(folder, *key));
    }
}

fn field<'a>(object: &'a Value, key: &str) -> Result<&'a str, Failure> {
    object[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Failure::InvalidReply)
}

fn fields(browse: bool) -> &'static str {
    if browse {
        "CustomRating,Genres,MediaSourceCount,Overview,ParentId,ProviderIds,Tags"
    } else {
        "Overview,Genres,Tags,CustomRating,ParentId"
    }
}

fn refused_at(error: &Failure, stream: &str) -> Option<(String, Instant)> {
    matches!(error, Failure::AccountClosed).then(|| (stream.to_owned(), Instant::now()))
}

/// The next request may do better.
fn later(error: &Failure) -> bool {
    matches!(
        error,
        Failure::Unavailable | Failure::RateLimited | Failure::Redirect | Failure::AccountClosed
    )
}

enum TitleUse {
    Play,
    Restore,
}

/// The row of one title, as a shelf would list it, when the content policy allows it.
fn title(
    server: &Server,
    visibility: &Visibility,
    item: Uuid,
    viewing: &viewing::Viewing,
    usage: TitleUse,
) -> Result<Value, Failure> {
    visibility.retry_absent();
    let reply = server.get(
        "/Items",
        &[
            ("ids", &item.simple().to_string()),
            (
                "enableUserData",
                if viewing.private { "false" } else { "true" },
            ),
            ("fields", fields(true)),
            ("collapseBoxSetItems", "false"),
            ("limit", "1"),
        ],
    )?;
    let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
    match rows.as_slice() {
        [] => Err(Failure::NotListed),
        [row] => {
            let title = allowed(server, visibility, item, row)?;
            let folders = visibility.folders();
            let restoring = matches!(usage, TitleUse::Restore);
            if restoring || !viewing.is_playing(item) {
                if folders.waiting() || folders.hides_some() {
                    visibility.prepare_found(server, rows)?;
                    if !visibility.permits_found(row) {
                        if restoring
                            && visibility
                                .cached_ancestry(item, row, folders.set())
                                .is_none()
                        {
                            folders.require_list_or_fallback()?;
                        }
                        return Err(Failure::Hidden);
                    }
                    // Restore goes through the Lookup shelf and then tvplay. Both must
                    // see this proof until the complete folder list replaces it.
                    if restoring {
                        folders.prove(item);
                    }
                }
                // The complete list may have arrived while the ancestry was in flight.
                if !folders.waiting()
                    && (folders.hides_row(row) || folders.hides(&item.simple().to_string()))
                {
                    return Err(Failure::Hidden);
                }
            }
            Ok(title)
        }
        _ => Err(Failure::InvalidReply),
    }
}

/// `row`, which the server gave for `item`, as a shelf would list it, when the content policy allows
/// it.
fn allowed(
    server: &Server,
    visibility: &Visibility,
    item: Uuid,
    row: &Value,
) -> Result<Value, Failure> {
    if row["Id"].as_str().and_then(|id| Uuid::parse_str(id).ok()) != Some(item) {
        return Err(Failure::InvalidReply);
    }
    visibility.prepare(server, std::slice::from_ref(row))?;
    let film = matches!(
        row["Type"].as_str(),
        Some("Movie" | "Episode" | "Video" | "MusicVideo")
    );
    if !film || row["IsFolder"] == true || !visibility.permits(row) {
        return Err(Failure::NotListed);
    }
    discover::project(row, true, visibility).ok_or(Failure::NotListed)
}

/// `within` limits the search to the contents of one library or folder.
fn catalogue(
    server: &Server,
    visibility: &Visibility,
    within: Option<Uuid>,
    resume: bool,
    query: Option<&str>,
    browse: bool,
    viewing: &viewing::Viewing,
) -> Result<
    (
        Value,
        std::collections::HashMap<String, discover::MovieIdentity>,
    ),
    Failure,
> {
    let kinds = "Movie,Episode,Video";
    catalogue_of(
        kinds,
        server,
        visibility,
        (within, resume),
        query,
        browse,
        viewing,
    )
}

/// The same for these kinds of titles.
fn catalogue_of(
    kinds: &str,
    server: &Server,
    visibility: &Visibility,
    (within, resume): (Option<Uuid>, bool),
    query: Option<&str>,
    browse: bool,
    viewing: &viewing::Viewing,
) -> Result<
    (
        Value,
        std::collections::HashMap<String, discover::MovieIdentity>,
    ),
    Failure,
> {
    visibility.retry_absent();
    let limit = PAGE_SIZE.to_string();
    let mut params = vec![
        ("limit", limit.as_str()),
        (
            "enableUserData",
            if viewing.private { "false" } else { "true" },
        ),
        ("fields", fields(browse)),
    ];
    let within = within.map(|root| root.simple().to_string());
    if let Some(root) = &within {
        params.push(("parentId", root));
    }
    let path = if resume {
        params.push(("mediaTypes", "Video"));
        "/UserItems/Resume"
    } else {
        params.extend([
            ("recursive", "true"),
            ("collapseBoxSetItems", "false"),
            ("includeItemTypes", kinds),
        ]);
        match query {
            Some("") => return Ok((json!({"items":[]}), std::collections::HashMap::new())),
            Some(term) => params.push(("searchTerm", term)),
            None => params.extend([("sortBy", "DateCreated"), ("sortOrder", "Descending")]),
        }
        "/Items"
    };
    let mut items = Vec::new();
    let mut identities = std::collections::HashMap::new();
    // What a folder hides stays on the shelf, and is listed again when the folder does not hide it.
    let mut shown = 0;
    // Fill gaps left by hidden entries without an unbounded scan of the server.
    for page in 0..8 {
        let start = page * PAGE_SIZE;
        let offset = start.to_string();
        let mut page_params = params.clone();
        if start > 0 {
            page_params.push(("startIndex", &offset));
        }
        let reply = server.get(path, &page_params)?;
        let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
        let listed = &rows[..rows.len().min(PAGE_SIZE)];
        if visibility.folders().needs_proof() {
            visibility.prove_short(server, listed)?;
        } else if query.is_some() {
            visibility.prepare_found(server, listed)?;
        } else {
            visibility.prepare(server, listed)?;
        }
        let permitted = |row: &&Value| match query {
            Some(_) => visibility.permits_found(row),
            None => visibility.permits(row),
        };
        for row in listed.iter().filter(permitted) {
            if shown == PAGE_SIZE {
                break;
            }
            let Some((mut item, identity)) =
                discover::project_with_identity(row, browse, visibility)
            else {
                continue;
            };
            if browse && query.is_none() {
                viewing.identify_home_item(&mut item, row);
            }
            if let Some(identity) = identity
                && let Some(id) = item["id"].as_str()
            {
                identities.entry(id.to_owned()).or_insert(identity);
            }
            // Keep one page for the first answer. Unknown folders must not make Home scan ahead.
            shown +=
                usize::from(visibility.folders().waiting() || !visibility.folders().hides_row(row));
            items.push(item);
        }
        if shown == PAGE_SIZE
            || rows.len() < PAGE_SIZE
            || reply["TotalRecordCount"]
                .as_u64()
                .is_none_or(|total| total <= (start + rows.len()) as u64)
        {
            break;
        }
    }
    Ok((json!({"items":items}), identities))
}

type Listed = (
    Value,
    std::collections::HashMap<String, discover::MovieIdentity>,
);

/// What was added last.
struct Newest {
    titles: Result<Listed, Failure>,
    films: Option<Result<Listed, Failure>>,
}

impl Newest {
    /// The titles and the films. A film can be on its shelf alone.
    fn ids(&self) -> std::collections::HashSet<Uuid> {
        let pages = self.titles.iter().chain(self.films.iter().flatten());
        pages
            .flat_map(|(page, _)| page["items"].as_array().into_iter().flatten())
            .filter_map(|row| Uuid::parse_str(row["id"].as_str()?).ok())
            .collect()
    }

    /// Keep the films, and give back the titles for a shelf of their own. Without an answer for the
    /// films those that were listed before stay, and the page says so.
    fn shelve(
        self,
        catalogue: &mut Catalogue,
        viewing: &viewing::Viewing,
    ) -> Result<Listed, Failure> {
        let (mut page, identities) = match self.titles {
            Ok(titles) => titles,
            // The films came all the same. The titles that were listed before stay.
            Err(_) if matches!(self.films, Some(Ok(_))) => {
                let (mut page, identities) = catalogue.as_read(Shelf::Recent);
                page["filmsMissing"] = true.into();
                (page, identities)
            }
            Err(error) => return Err(error),
        };
        match self.films {
            None => {}
            Some(Ok((mut films, who))) => {
                viewing.redact(&mut films); // the titles are, where their page is answered
                catalogue.update_with_identities(Shelf::NewFilms, films, who, viewing)?;
            }
            Some(Err(error @ (Failure::Expired | Failure::AccountClosed))) => return Err(error),
            Some(Err(_)) => page["filmsMissing"] = true.into(),
        }
        Ok((page, identities))
    }
}

/// The newest films and episodes. With `films` also the newest films, whatever else came since.
fn recent(
    server: &Server,
    visibility: &Visibility,
    browse: bool,
    films: bool,
    viewing: &viewing::Viewing,
) -> Result<Newest, Failure> {
    let titles = match catalogue(server, visibility, None, false, None, browse, viewing) {
        Err(error @ (Failure::Expired | Failure::AccountClosed)) => return Err(error),
        titles => titles,
    };
    let films = films.then(|| {
        catalogue_of(
            "Movie",
            server,
            visibility,
            (None, false),
            None,
            browse,
            viewing,
        )
    });
    Ok(Newest { titles, films })
}

/// These titles, as far as they are films, as the pages of all films list them.
fn movies_by_ids(server: &Server, ids: &[Uuid], browse: bool) -> Result<Value, Failure> {
    let ids: Vec<_> = ids.iter().map(|id| id.simple().to_string()).collect();
    let limit = PAGE_SIZE.to_string();
    server.get(
        "/Items",
        &[
            ("ids", ids.join(",").as_str()),
            ("recursive", "true"),
            ("includeItemTypes", "Movie"),
            ("collapseBoxSetItems", "false"),
            ("enableUserData", "true"),
            ("fields", fields(browse)),
            ("limit", limit.as_str()),
        ],
    )
}

/// All films in their order.
fn movie_order(
    server: &Server,
    start: usize,
    count: usize,
) -> Result<(Vec<news::Row>, usize), Failure> {
    let query = [
        ("recursive", "true"),
        ("includeItemTypes", "Movie"),
        ("collapseBoxSetItems", "false"),
        ("sortBy", "SortName"),
        ("sortOrder", "Ascending"),
    ];
    order(server, &query, start, count)
}

/// Which titles a list has, in its order, how each of them looks, and how many there are.
fn order(
    server: &Server,
    query: &[(&str, &str)],
    start: usize,
    count: usize,
) -> Result<(Vec<news::Row>, usize), Failure> {
    let (start, count) = (start.to_string(), count.to_string());
    let mut query = query.to_vec();
    query.extend([
        ("startIndex", start.as_str()),
        ("limit", count.as_str()),
        ("enableTotalRecordCount", "true"),
        ("enableUserData", "false"),
        ("enableImages", "true"),
        ("enableImageTypes", "Primary,Thumb,Backdrop"),
        ("imageTypeLimit", "1"),
    ]);
    let reply = server.get("/Items", &query)?;
    let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
    let total = reply["TotalRecordCount"]
        .as_u64()
        .and_then(|total| usize::try_from(total).ok())
        .ok_or(Failure::InvalidReply)?;
    let rows: Option<Vec<_>> = rows.iter().map(news::row).collect();
    Ok((rows.ok_or(Failure::InvalidReply)?, total))
}

/// What a shell may show of these films of the server.
fn films_of(
    rows: &[Value],
    browse: bool,
    visibility: &Visibility,
    identities: &mut std::collections::HashMap<String, discover::MovieIdentity>,
) -> Vec<Value> {
    let mut items = Vec::new();
    for row in rows
        .iter()
        .filter(|row| row["Type"] == "Movie" && visibility.permits(row))
    {
        let Some((item, identity)) = discover::project_with_identity(row, browse, visibility)
        else {
            continue;
        };
        if let Some(identity) = identity
            && let Some(id) = item["id"].as_str()
        {
            identities.entry(id.to_owned()).or_insert(identity);
        }
        items.push(item);
    }
    items
}

fn movies(
    server: &Server,
    visibility: &Visibility,
    within: Option<Uuid>,
    offset: u32,
    browse: bool,
    private: bool,
) -> Result<
    (
        Value,
        std::collections::HashMap<String, discover::MovieIdentity>,
    ),
    Failure,
> {
    visibility.retry_absent();
    let limit = PAGE_SIZE as u32;
    if !offset.is_multiple_of(limit)
        || offset > i32::MAX as u32 - limit
        || (browse && offset as usize >= discover::MAX_MOVIES)
    {
        return Err(Failure::InvalidRequest);
    }
    let (start, count) = (offset.to_string(), limit.to_string());
    let within = within.map(|root| root.simple().to_string());
    let mut params = vec![
        ("recursive", "true"),
        ("includeItemTypes", "Movie"),
        ("collapseBoxSetItems", "false"),
        ("sortBy", "SortName"),
        ("sortOrder", "Ascending"),
        ("enableUserData", if private { "false" } else { "true" }),
        ("enableTotalRecordCount", "true"),
        ("fields", fields(browse)),
        ("startIndex", start.as_str()),
        ("limit", count.as_str()),
    ];
    if let Some(root) = &within {
        params.push(("parentId", root));
    }
    let reply = server.get("/Items", &params)?;
    let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
    let total = reply["TotalRecordCount"]
        .as_u64()
        .filter(|total| *total <= i32::MAX as u64)
        .ok_or(Failure::InvalidReply)? as u32;
    if reply["StartIndex"]
        .as_u64()
        .is_some_and(|start| start != u64::from(offset))
    {
        return Err(Failure::InvalidReply);
    }
    let end = if browse {
        total.min(discover::MAX_MOVIES as u32)
    } else {
        total
    };
    let count = rows.len().min(PAGE_SIZE) as u32;
    if count > 0 && offset + count > total {
        return Err(Failure::InvalidReply);
    }
    // Preserve the server total so the UI can disclose a truncated collection.
    let count = count.min(end.saturating_sub(offset));
    visibility.prepare(server, &rows[..count as usize])?;
    let mut identities = std::collections::HashMap::new();
    let listed = &rows[..count as usize];
    let items = films_of(listed, browse, visibility, &mut identities);
    let listed: Option<Vec<_>> = listed.iter().map(news::row).collect();
    // Offsets count server rows, so an invalid row cannot shift subsequent pages.
    let first = if count == 0 { 0 } else { offset + 1 };
    let last = if count == 0 { 0 } else { offset + count };
    let previous = offset.checked_sub(limit);
    let next = (offset + limit < end).then_some(offset + limit);
    Ok((
        json!({"items":items,"rows":listed,"page":{
            "offset":offset,"first":first,"last":last,"total":total,"previous":previous,"next":next
        }}),
        identities,
    ))
}

/// Films the server considers close to this one, from the same library.
fn similar(
    server: &Server,
    visibility: &Visibility,
    id: &str,
    private: bool,
) -> Result<Vec<(Value, Option<discover::MovieIdentity>)>, Failure> {
    let item = Uuid::parse_str(id).map_err(|_| Failure::InvalidRequest)?;
    let reply = server.get(
        &format!("/Items/{}/Similar", item.simple()),
        &[
            ("limit", "16"),
            ("fields", fields(true)),
            ("enableUserData", if private { "false" } else { "true" }),
        ],
    )?;
    let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
    let rows = &rows[..rows.len().min(16)];
    visibility.prepare_shelf(server, rows)?;
    Ok(rows
        .iter()
        .filter(|row| row["Type"] == "Movie" && visibility.permits(row))
        .filter_map(|row| discover::project_with_identity(row, true, visibility))
        .collect())
}

fn item(row: &Value) -> Option<Value> {
    let id = field(row, "Id").ok()?;
    Uuid::parse_str(id).ok()?;
    let title = field(row, "Name").ok()?;
    let kind = field(row, "Type").ok()?;
    if !matches!(kind, "Movie" | "Episode" | "Video" | "MusicVideo") || row["IsFolder"] == true {
        return None;
    }
    let data = &row["UserData"];
    let seconds = |ticks: &Value| ticks.as_u64().unwrap_or(0) as f64 / 10_000_000.0;
    let duration = seconds(&row["RunTimeTicks"]);
    let position = seconds(&data["PlaybackPositionTicks"]);
    let progress = if duration > 0.0 && position > 0.0 {
        position / duration
    } else {
        data["PlayedPercentage"].as_f64().unwrap_or_default() / 100.0
    };
    let mut item = json!({
        "id":id, "title":title, "kind":kind, "year":row["ProductionYear"].as_u64(),
        "series":row["SeriesName"].as_str(), "overview":row["Overview"].as_str(),
        "duration":duration, "position":position, "progress":progress.clamp(0.0,1.0),
        "artwork":field(&row["ImageTags"],"Primary").is_ok(),
    });
    if kind == "Episode" {
        item["season"] = row["ParentIndexNumber"].as_u64().into();
        item["episode"] = row["IndexNumber"].as_u64().into();
    }
    Some(item)
}

fn artwork(server: &Server, id: &str, backdrop: bool) -> Result<String, Failure> {
    let kind = if backdrop { "Backdrop/0" } else { "Primary" };
    Ok(STANDARD.encode(download_artwork(server, id, kind, backdrop)?))
}

fn download_artwork(
    server: &Server,
    id: &str,
    kind: &'static str,
    backdrop: bool,
) -> Result<Vec<u8>, Failure> {
    let id = Uuid::parse_str(id).map_err(|_| Failure::InvalidRequest)?;
    let bytes = server.image(&format!("/Items/{}/Images/{kind}", id.simple()), backdrop)?;
    validate_artwork(&bytes, backdrop)?;
    Ok(bytes)
}

fn validate_artwork(bytes: &[u8], backdrop: bool) -> Result<(), Failure> {
    // Bound the decoded surface as well as the download before handing an
    // image off to native codecs. Jellyfin was asked for a JPEG thumbnail.
    let (width, height) =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg)
            .into_dimensions()
            .map_err(|_| Failure::InvalidReply)?;
    let (max_width, max_height) = if backdrop { (1920, 1080) } else { (1024, 1024) };
    if !(1..=max_width).contains(&width) || !(1..=max_height).contains(&height) {
        return Err(Failure::InvalidReply);
    }
    Ok(())
}

fn artworks(
    server: &Server,
    ids: &[String],
    catalogue: &Catalogue,
    cache: Option<&posters::Cache>,
) -> Result<Value, Failure> {
    if ids.len() > ARTWORK_BATCH || ids.iter().any(|id| Uuid::parse_str(id).is_err()) {
        return Err(Failure::InvalidRequest);
    }
    // A missing or invalid poster leaves one placeholder. A revoked session
    // invalidates the whole batch, even when some posters arrived first.
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for id in ids {
            let handle = std::thread::Builder::new()
                .spawn_scoped(scope, move || posters::get(server, id, catalogue, cache))
                .map_err(|_| Failure::Unavailable)?;
            workers.push((id, handle));
        }
        let mut images = serde_json::Map::new();
        for (id, handle) in workers {
            match handle.join() {
                Ok(Ok(image)) => {
                    images.insert(id.clone(), image.into());
                }
                Ok(Err(Failure::Expired)) => return Err(Failure::Expired),
                _ => {}
            }
        }
        Ok(json!({"images":images}))
    })
}
