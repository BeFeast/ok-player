//! OK Player Remote: the small server every player embeds so that a paired
//! phone can browse and control it. The contract is `docs/remote-protocol.md`.
//!
//! The shell implements [`RemoteHost`] and owns nothing else: pairing, the
//! catalogue, command de-duplication and the wire format live here. Every type
//! that crosses the trait is plain JSON, so a C ABI can carry it as text.
//! All trait calls come from server threads and must return promptly; a shell
//! hands commands to its UI thread and returns.

mod api;
mod catalogue;
mod episodes;
mod http;
mod local;
mod net;
mod pairing;
mod player;
mod profile;
mod server;
mod signed;
#[cfg(test)]
mod tests;
mod tls;
mod users;
mod web_video;

pub use local::LocalLibrary;
pub use web_video::answer_web_video;
pub use net::{AddressKind, address_kind};
pub use profile::{PairedPhone, ProfileError, RemoteProfile};
pub use server::{RemoteOptions, RemoteServer};
#[doc(hidden)]
pub use signed::phone_authorization;

use crate::jellyfin::Jellyfin;
use crate::playing_tracks::{PlayingTracks, TrackId};
use crate::youtube_access::WebCookie;
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// What a phone gets without TLS, and what the advertisement says: a phone that
/// knows only version 1 looks for it there.
pub const PROTOCOL_VERSION: u32 = 1;
/// What a phone gets over TLS on the same port.
pub const SECURE_PROTOCOL_VERSION: u32 = 2;
pub const DEFAULT_PORT: u16 = 44650;
/// The DNS-SD service type a shell advertises through its system's responder.
pub const SERVICE_TYPE: &str = "_okplayer._tcp";

/// The TXT records of the advertisement, as `key=value`.
pub fn service_txt(player_id: &str, platform: &str) -> Vec<String> {
    vec![
        format!("v={PROTOCOL_VERSION}"),
        format!("id={player_id}"),
        format!("platform={platform}"),
    ]
}

/// What the shell provides. Implementations are called from several threads.
pub trait RemoteHost: Send + Sync + 'static {
    fn player(&self) -> PlayerInfo;
    /// Addresses of this machine. The server keeps only the ones a phone may use.
    fn addresses(&self) -> Vec<Ipv4Addr>;
    /// While this is true every request is dropped, even if the shell has not
    /// stopped the server yet.
    fn private_session(&self) -> bool;
    fn state(&self) -> HostState;
    fn command(&self, command: Command);
    fn play(&self, request: PlayRequest);
    fn show_pairing(&self, prompt: PairingPrompt);
    /// Called on success, on too many wrong codes and when another request
    /// replaces the code. The shell also closes the prompt when it expires.
    fn hide_pairing(&self, pairing_id: &str);
    /// The client the player's own library uses, if the shell has one.
    fn jellyfin(&self) -> Option<Arc<Mutex<Jellyfin>>>;
    /// The sign-in for account feeds. Search never asks for it.
    fn youtube_account(&self) -> YoutubeAccount;
    /// Whether the one who asks may see the library of `account`, the one that the client has open now.
    fn may_see(&self, _account: Option<&str>) -> bool {
        true
    }
    /// A phone has brought the account of its owner. The shell keeps the sign-in in its secure store.
    fn join_user(&self, _: JoinedUser) {}
    /// A phone wants this account to be open now.
    fn use_user(&self, _: UseUser) {}
    /// What this player can do beyond its library and transport.
    fn features(&self) -> HostFeatures {
        HostFeatures::default()
    }
    /// Whether this device browses for itself. Its lists then show the places kept on it.
    fn is_this_device(&self) -> bool {
        false
    }
}

/// A computer has the first three. A phone neither sees nor reaches what is false.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostFeatures {
    pub youtube: bool,
    /// The player's own level, which `mute` belongs to as well.
    pub volume: bool,
    pub fullscreen: bool,
    /// It names its tracks in [`HostState::tracks`] and changes them.
    pub tracks: bool,
    /// It names its accounts in [`HostState::users`] and changes between them.
    pub users: bool,
    /// It says in [`HostState::skip_intro`] when it shows that button, and takes a press of it.
    pub skip_intro: bool,
    /// It plays one thing at a time and knows no neighbours of it. The server finds the other episodes
    /// of a show by [`HostState::item`], and a step to one reaches the shell as a [`PlayRequest`].
    pub episodes: bool,
}

impl Default for HostFeatures {
    fn default() -> Self {
        Self {
            youtube: true,
            volume: true,
            fullscreen: true,
            tracks: false,
            users: false,
            skip_intro: false,
            episodes: false,
        }
    }
}

impl HostFeatures {
    /// Whether the player acts on this command at all.
    fn allow(self, command: Command) -> bool {
        match command {
            Command::Volume(_) | Command::Mute(_) => self.volume,
            Command::Fullscreen(_) => self.fullscreen,
            Command::Track(_) => self.tracks,
            Command::SkipIntro(_) => self.skip_intro,
            _ => true,
        }
    }

    fn capabilities(self) -> Vec<&'static str> {
        let mut list = vec!["browse", "search", "play", "transport"];
        list.extend(self.volume.then_some("volume"));
        list.extend(self.fullscreen.then_some("fullscreen"));
        list.extend(self.tracks.then_some("tracks"));
        list.extend(self.users.then_some("users"));
        list.extend(self.skip_intro.then_some("skip_intro"));
        list.extend(self.episodes.then_some("episodes"));
        list
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerInfo {
    pub name: String,
    /// `linux`, `macos`, `windows`, `tvos` or `androidtv`.
    pub platform: String,
    pub version: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackStatus {
    #[default]
    Idle,
    Opening,
    Playing,
    Paused,
    Ended,
    Error,
}

/// What the player does now. `media` and `artwork` never leave this machine:
/// the server turns them into a title and a picture link.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostState {
    pub status: PlaybackStatus,
    pub title: Option<String>,
    /// The URL or path that plays, used to find the item in the catalogue.
    pub media: Option<String>,
    /// The Jellyfin item that plays, if the shell knows it. Needed only where
    /// `media` alone does not lead to it.
    pub item: Option<String>,
    /// A picture file for the current item.
    pub artwork: Option<PathBuf>,
    /// Changes whenever another source is opened or the source is closed.
    pub source: u64,
    pub position: f64,
    pub duration: Option<f64>,
    /// 0 to 100. While muted, the level that comes back.
    pub volume: f64,
    pub muted: bool,
    pub fullscreen: bool,
    pub can_seek: bool,
    pub can_next: bool,
    pub can_previous: bool,
    /// Of what plays, if the shell names them.
    pub tracks: Option<PlayingTracks>,
    /// "Skip intro" is on the screen now. Another id each time it comes.
    pub skip_intro: Option<TrackId>,
    /// One plain sentence for `Error`.
    pub message: Option<String>,
    /// The last [`PlayRequest`] that failed before anything was opened.
    pub failed_play: Option<FailedPlay>,
    /// The accounts of a player that several people share. A phone is told only of its own ones.
    pub users: Vec<HostUser>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostUser {
    /// The server and the user, as [`JoinedUser::id`] has them.
    pub id: String,
    pub name: String,
    /// Open to every paired phone.
    pub household: bool,
    pub current: bool,
    /// Those that have brought it.
    pub phones: Vec<String>,
}

/// Holds a sign-in: never log it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinedUser {
    pub phone: String,
    pub id: String,
    pub name: String,
    pub server: String,
    pub credential: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UseUser {
    pub phone: String,
    pub user: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedPlay {
    pub id: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", content = "value", rename_all = "snake_case")]
pub enum Command {
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Previous,
    /// Seconds from the start.
    Seek(f64),
    /// Seconds, negative goes back.
    Skip(f64),
    /// 0 to 100.
    Volume(f64),
    Mute(bool),
    Fullscreen(bool),
    /// A sound or subtitles from [`HostState::tracks`], "Off" among them.
    Track(TrackId),
    /// Press the button of [`HostState::skip_intro`], if it is still that one.
    SkipIntro(TrackId),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayRequest {
    pub id: String,
    pub title: String,
    pub media: PlayMedia,
    /// False starts from the beginning.
    pub resume: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum PlayMedia {
    /// An item id the shared Jellyfin client accepts in `play`, with the resume
    /// point the list showed.
    Jellyfin {
        item: String,
        position: f64,
        /// Source of this position, when the list identified it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edition: Option<String>,
    },
    Youtube {
        url: String,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingPrompt {
    pub pairing_id: String,
    pub client_name: String,
    /// Six letters, which a shell only shows.
    pub code: String,
    /// Seconds.
    pub expires_in: u64,
}

/// Without the code, so that a shell which logs its events does not log it.
impl std::fmt::Debug for PairingPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingPrompt")
            .field("pairing_id", &self.pairing_id)
            .field("client_name", &self.client_name)
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(tag = "kind", content = "cookies", rename_all = "snake_case")]
pub enum YoutubeAccount {
    Private,
    #[default]
    SignedOut,
    Cookies(Vec<WebCookie>),
}
