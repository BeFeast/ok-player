//! The same pages for a device that plays its own library: the iPhone app shows them on the
//! screens it has for a player in the network. Nothing listens, and nobody pairs.
use super::catalogue::{Node, RemoteCatalogue};
use super::http::ApiError;
use super::{
    Command, HostFeatures, HostState, PairingPrompt, PlayMedia, PlayRequest, PlayerInfo,
    RemoteHost, YoutubeAccount,
};
use crate::jellyfin::Jellyfin;
use crate::youtube_browse::YoutubeBrowseClient;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, Weak};
use uuid::Uuid;

/// The catalogue reads only the client from it. The rest belongs to a server, and there is none.
///
/// It never keeps the client alive: the shell that made the client ends it.
struct ThisDevice(Weak<Mutex<Jellyfin>>);

impl RemoteHost for ThisDevice {
    fn player(&self) -> PlayerInfo {
        PlayerInfo::default()
    }
    fn addresses(&self) -> Vec<Ipv4Addr> {
        Vec::new()
    }
    /// The client itself keeps a private session: it lists without places and writes none.
    fn private_session(&self) -> bool {
        false
    }
    fn state(&self) -> HostState {
        HostState::default()
    }
    fn command(&self, _: Command) {}
    fn play(&self, _: PlayRequest) {}
    fn show_pairing(&self, _: PairingPrompt) {}
    fn hide_pairing(&self, _: &str) {}
    fn jellyfin(&self) -> Option<Arc<Mutex<Jellyfin>>> {
        self.0.upgrade()
    }
    fn youtube_account(&self) -> YoutubeAccount {
        YoutubeAccount::SignedOut
    }
    fn features(&self) -> HostFeatures {
        HostFeatures {
            youtube: false,
            volume: false,
            fullscreen: false,
            tracks: false,
            users: false,
        }
    }
    fn is_this_device(&self) -> bool {
        true
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Question {
    Browse {
        node: Option<String>,
        cursor: Option<String>,
    },
    Search {
        text: String,
        cursor: Option<String>,
    },
    /// `path` as a list gave it in `artwork`.
    Artwork {
        path: String,
    },
    Backdrop {
        item: String,
    },
    /// Make a listed video known to `row` and `tvplay` of the client.
    Choose {
        item: String,
    },
}

pub struct LocalLibrary {
    catalogue: RemoteCatalogue,
    host: ThisDevice,
}

impl LocalLibrary {
    #[must_use]
    pub fn new(client: &Arc<Mutex<Jellyfin>>) -> Self {
        Self {
            catalogue: RemoteCatalogue::new(YoutubeBrowseClient::default()),
            host: ThisDevice(Arc::downgrade(client)),
        }
    }

    /// `browse` and `search` answer as `/v1/browse` and `/v1/search` of `docs/remote-protocol.md`
    /// do, `artwork` with a `jpeg` in Base64, and `choose` with the `item` and its `title`. A
    /// refusal is an `error` with a `code` and a sentence for the viewer. Waits for the client
    /// and for its server.
    #[must_use]
    pub fn answer(&self, question: &[u8]) -> Value {
        self.ask(question).unwrap_or_else(|error| error.document())
    }

    fn ask(&self, question: &[u8]) -> Result<Value, ApiError> {
        let question = serde_json::from_slice(question).map_err(|_| ApiError::bad_request())?;
        match question {
            Question::Browse { node, cursor } => {
                let node = Node::parse(node.as_deref()).ok_or_else(ApiError::bad_request)?;
                self.catalogue.browse(&self.host, node, cursor.as_deref())
            }
            Question::Search { text, cursor } => {
                let cursor = cursor.as_deref();
                self.catalogue.search(&self.host, "jellyfin", &text, cursor)
            }
            Question::Artwork { path } => {
                let item = path
                    .strip_prefix("/v1/artwork?id=jellyfin.")
                    .and_then(|item| Uuid::try_parse(item).ok())
                    .ok_or_else(ApiError::bad_request)?;
                let image = self.catalogue.artwork(&self.host, item)?;
                Ok(json!({"jpeg":STANDARD.encode(image)}))
            }
            Question::Backdrop { item } => {
                let id = Uuid::try_parse(&item).map_err(|_| ApiError::bad_request())?;
                let image = self.catalogue.picture(&self.host, id, true)?;
                Ok(json!({"jpeg":STANDARD.encode(image)}))
            }
            Question::Choose { item } => {
                let chosen = self.catalogue.choose(&self.host, &item)?;
                let PlayMedia::Jellyfin { item, .. } = chosen.media else {
                    return Err(ApiError::bad_request());
                };
                Ok(json!({"item":item,"title":chosen.title}))
            }
        }
    }
}
