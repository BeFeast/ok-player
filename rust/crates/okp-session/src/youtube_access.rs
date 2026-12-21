//! The `youtube_access` command and event documents (#1117): how a shell with
//! a player-owned web view supplies the material of the later recovery steps
//! of [`okp_core::youtube_access`], when the session asks for it.
//!
//! The session decides when each step runs; the shell only mints a PO token,
//! exports its own web view store's cookies, or writes rotated cookies back.

use okp_core::youtube_access::WebCookie;
use serde::{Deserialize, Serialize};

/// What the shell tells the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum YoutubeAccessAction {
    /// What this shell can do: `web_view` when it owns a web view that mints
    /// PO tokens and holds a YouTube sign-in; `managed_yt_dlp` when the session
    /// keeps its own `yt-dlp` copy, and the Deno it needs, in the data directory.
    Configure {
        web_view: bool,
        managed_yt_dlp: bool,
    },
    /// Explicit consent to use this sign-in for every eligible playback.
    Account { connected: bool },
    /// A reply only applies to the open which requested it.
    AccountCookies {
        generation: u64,
        cookies: Vec<WebCookie>,
    },
    /// The token the shell minted after [`YoutubeAccessEvent::MintPoToken`].
    PoToken {
        video_id: String,
        #[serde(default)]
        visitor_data: Option<String>,
        content_token: String,
        #[serde(default)]
        session_token: Option<String>,
        /// How long the shell holds the token valid; the session keeps it at
        /// most six hours and only in memory.
        lifetime_seconds: u64,
    },
    /// The shell could not mint a token for `video_id`.
    PoTokenUnavailable { video_id: String },
    /// The player-owned web view store's cookies, after
    /// [`YoutubeAccessEvent::ExportCookies`]; empty when not signed in.
    Cookies { cookies: Vec<WebCookie> },
}

/// What the session asks of the shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum YoutubeAccessEvent {
    /// Read the existing sign-in without presenting a login window.
    AccountCookies { generation: u64 },
    /// Mint a PO token for `video_id` in a guest web view, then answer with
    /// [`YoutubeAccessAction::PoToken`] or `po_token_unavailable`.
    MintPoToken { video_id: String },
    /// Answer with [`YoutubeAccessAction::Cookies`] from the player-owned
    /// sign-in store.
    ExportCookies {},
    /// YouTube rotated these sign-in cookies while `yt-dlp` used them: write
    /// them back to the player-owned store, which stays the source of truth.
    CookiesRotated { cookies: Vec<WebCookie> },
}
