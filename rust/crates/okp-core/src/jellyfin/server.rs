//! Transport for the Jellyfin REST API. All paths are chosen by the client.
//! No redirect or server-provided URL may move an authenticated request to
//! another origin.

use super::copies::FilmCopy;
use super::tv_subtitles::Subtitles;
use super::visibility::Visibility;
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io::Read,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};
use ureq::http::{HeaderValue, Response, Uri};
use uuid::Uuid;

const MAX_BODY: u64 = 2 * 1024 * 1024;
const MAX_PREVIEW_BODY: u64 = 4 * 1024 * 1024;

pub(super) type Wanted = Arc<dyn Fn() -> bool + Send + Sync>;

thread_local! {
    /// Whether anybody still waits for what this thread asks.
    static WANTED: RefCell<Option<Wanted>> = const { RefCell::new(None) };
    /// When the turn of this thread is over.
    static TURN: Cell<Option<Instant>> = const { Cell::new(None) };
    static LISTS: RefCell<Lists> = const { RefCell::new(Lists::FromServer) };
}

/// The lists that a server gave, by what it was asked.
#[derive(Default)]
pub(super) struct Tape(HashMap<String, Value>);

enum Lists {
    FromServer,
    /// From the server, and kept.
    Kept(Tape),
    /// Only those that were kept. The server is not asked for anything.
    FromTape(Tape),
}

fn question(path: &str, params: &[(&str, &str)]) -> String {
    use std::fmt::Write;
    let mut question = path.to_owned();
    for (name, value) in params {
        let _ = write!(question, "\n{name}={value}");
    }
    question
}

fn with_lists<T>(lists: Lists, work: impl FnOnce() -> T) -> (T, Lists) {
    struct Restore(Option<Lists>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(before) = self.0.take() {
                LISTS.set(before);
            }
        }
    }
    let mut before = Restore(Some(LISTS.replace(lists)));
    let result = work();
    let used = LISTS.replace(before.0.take().unwrap_or(Lists::FromServer));
    (result, used)
}

/// Do `work` and keep the lists that the server gives.
pub(super) fn record<T>(work: impl FnOnce() -> T) -> (T, Tape) {
    match with_lists(Lists::Kept(Tape::default()), work) {
        (result, Lists::Kept(tape)) => (result, tape),
        (result, _) => (result, Tape::default()),
    }
}

/// Do `work` with the lists of `tape` and without the server: another question fails at once.
pub(super) fn replay<T>(tape: Tape, work: impl FnOnce() -> T) -> T {
    in_turn(Duration::ZERO, || with_lists(Lists::FromTape(tape), work).0)
}

/// Do `work`, and ask the server for nothing more once nobody wants the answer.
pub(super) fn while_wanted<T>(wanted: Wanted, work: impl FnOnce() -> T) -> T {
    let before = WANTED.replace(Some(wanted));
    let result = work();
    WANTED.set(before);
    result
}

/// What [`while_wanted`] was told, for the threads that help with the work.
pub(super) fn wanted() -> Option<Wanted> {
    WANTED.with_borrow(Clone::clone)
}

pub(super) fn is_wanted() -> bool {
    WANTED.with_borrow(|wanted| wanted.as_ref().is_none_or(|wanted| wanted()))
}

pub(super) fn is_replay() -> bool {
    LISTS.with_borrow(|lists| matches!(lists, Lists::FromTape(_)))
}

/// Do `work`, whose lists and titles take no longer than `limit` together. Somebody waits for all of
/// it at once. When one of them does not come in time, no other one is asked for: a server that hangs
/// would hang again.
pub(crate) fn in_turn<T>(limit: Duration, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Instant>);
    impl Drop for Restore {
        fn drop(&mut self) {
            // What used up its time in a part of the turn would do it in the next part too.
            let over = self.0.is_some() && turn_is_over();
            TURN.set(if over { Some(Instant::now()) } else { self.0 });
        }
    }
    let outer = Restore(TURN.get());
    let end = Instant::now() + limit;
    TURN.set(Some(outer.0.map_or(end, |outer| outer.min(end))));
    work()
}

/// What is left of the turn, when this thread is in one.
pub(crate) fn turn_left() -> Option<Duration> {
    TURN.get()
        .map(|end| end.saturating_duration_since(Instant::now()))
}

/// Whether a turn has used up its time, or something in it has.
pub(crate) fn turn_is_over() -> bool {
    turn_left().is_some_and(|left| left.is_zero())
}

pub(super) fn end_turn() {
    if TURN.get().is_some() {
        TURN.set(Some(Instant::now()));
    }
}

#[derive(Debug)]
pub(super) enum Failure {
    InvalidRequest,
    OtherProfile,
    InvalidServer,
    SavedServerChanged,
    Unavailable,
    InvalidReply,
    QuickConnectDisabled,
    PairingUnavailable,
    CodeExpired,
    LoginFailed,
    Expired,
    /// The account may not open this folder or title.
    Denied,
    /// The server lets the account do nothing now, as outside the hours that are set for it.
    AccountClosed,
    RateLimited,
    Redirect,
    NoDirectPlay,
    DiscImage,
    InvalidRange,
    HistoryStore,
    /// The content policy in force does not allow the film that plays, or the server has it no more.
    NotKept,
    /// A title asked for by its id is not there, or it is in a library that is closed to the account, or
    /// the content policy hides it. Which one is not said.
    NotListed,
    Hidden,
    /// A 500 for one title's ancestry. That title is not shown now, and is
    /// asked again on the next request; it is never cached as hidden.
    AncestryRefused,
    FoldersUnavailable,
    FoldersLoading,
    CollectionsUnavailable,
}

impl Failure {
    pub(super) fn expired(&self) -> bool {
        matches!(self, Self::Expired | Self::CodeExpired)
    }

    pub(super) fn message(&self) -> &'static str {
        match self {
            Self::InvalidRequest => "Check the Jellyfin request and try again.",
            Self::OtherProfile => {
                "A title in the queue is from another Jellyfin account or other library settings. Switch back or remove it, then save again."
            }
            Self::SavedServerChanged => {
                "The server identity changed. Check the address and sign in again."
            }
            Self::InvalidServer => {
                "Use HTTPS. For HTTP outside this computer, use Quick Connect with a private IPv4 address and explicitly allow unencrypted access."
            }
            Self::Unavailable => {
                "Could not reach Jellyfin. Check the address, connection and TLS certificate."
            }
            Self::InvalidReply => {
                "Jellyfin returned an unexpected response. Check the server address."
            }
            Self::PairingUnavailable => {
                "Jellyfin did not complete Quick Connect. Check the server address and port, then request a new code."
            }
            Self::QuickConnectDisabled => {
                "Quick Connect is unavailable. Use HTTPS to sign in with a username and password."
            }
            Self::CodeExpired => "This Quick Connect code has expired. Request a new code.",
            Self::LoginFailed => {
                "Jellyfin rejected this sign-in. Check your credentials or ask the administrator whether the account is enabled and within its allowed hours."
            }
            Self::Expired => "Sign in to Jellyfin again.",
            Self::Denied => "This Jellyfin account cannot access that resource.",
            Self::AccountClosed => {
                "Jellyfin does not let this account in now. Its hours may be limited."
            }
            Self::RateLimited => "Too many Jellyfin requests. Wait a moment and try again.",
            Self::Redirect => "Enter the final Jellyfin server address. Redirects are disabled.",
            Self::NoDirectPlay => "Jellyfin did not offer a compatible original for Direct Play.",
            Self::DiscImage => "OK Player cannot play disc images from Jellyfin yet.",
            Self::NotKept => super::NOT_KEPT,
            Self::CollectionsUnavailable => "Some items could not be checked. Try again.",
            Self::FoldersLoading => "Jellyfin folders are still loading. Try again shortly.",
            Self::FoldersUnavailable => {
                "Jellyfin could not list the folders. Try again to load all movies."
            }
            Self::Hidden => "This title is hidden by your Jellyfin folder settings.",
            Self::AncestryRefused => "Jellyfin could not check this title. Try again.",
            Self::NotListed => "This title is not in your Jellyfin library now.",
            Self::HistoryStore => "Could not save this profile’s Jellyfin history or preference.",
            Self::InvalidRange => {
                "The server did not return the requested media bytes. Direct Play requires HTTP range support."
            }
        }
    }
}

/// Answers every signed-in account, whatever libraries it may open.
const ACCOUNT: &str = "/Users/Me";

#[derive(Clone, Copy)]
pub(super) enum MediaRoute {
    Video,
    Music,
    Sidecar(u32),
}

/// Longest wait for headers or for the next bytes of a long range body.
pub(super) const SEQUENTIAL_IDLE: Duration = Duration::from_secs(8);

pub(super) enum RangeBudget {
    Standard,
    Sequential,
}

pub(super) struct Server {
    base: String,
    pub(super) lan: super::lan::LanResolver,
    agent: ureq::Agent,
    auth: HeaderValue,
    device_id: Uuid,
    /// Who signed in, when the server said it.
    pub(super) user: Option<Uuid>,
    /// How long a request for a list may take.
    pub(super) patience: Duration,
    stopped: AtomicBool,
    /// Seconds by which the clock of this device is ahead of the server's, by its last answer.
    ahead: AtomicI64,
    /// The sign-in that this is of.
    pub(super) term: super::sign_out::Term,
    visibility: RwLock<Arc<Visibility>>,
    // Record calls before network scheduling can reorder them across a deadline.
    #[cfg(test)]
    pub(super) ancestry_requests: std::sync::Mutex<Vec<Uuid>>,
}

fn unix_now() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.unwrap_or_default().as_secs()
}

/// `Fri, 01 Jan 2027 15:04:05 GMT` in seconds since 1970.
fn http_date(text: &str) -> Option<u64> {
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let mut parts = text.split_once(", ")?.1.split(' ');
    let (day, month, year) = (parts.next()?, parts.next()?, parts.next()?);
    let time = parts.next().filter(|_| parts.next() == Some("GMT"))?;
    let month = MONTHS
        .find(month)
        .filter(|at| month.len() == 3 && at % 3 == 0)?
        / 3
        + 1;
    crate::project_health::parse_utc_timestamp(&format!("{year}-{month:02}-{day}T{time}Z"))
}

/// The file of a title that the server can turn into a stream, and whether the title has others.
/// `edition` is the one a place was kept in: that place is worth nothing in another file. It is
/// given back when it is the file that was found.
pub(super) fn tv_source(
    info: &Value,
    edition: Option<String>,
) -> Result<(&Value, bool, Option<String>), Failure> {
    let sources = info["MediaSources"]
        .as_array()
        .ok_or(Failure::InvalidReply)?;
    let multiple = sources.len() > 1;
    let playable: Vec<_> = sources
        .iter()
        .filter(|s| s["SupportsTranscoding"] == true || s["SupportsDirectStream"] == true)
        .filter(|s| super::direct::file_source_id(s).is_some())
        .collect();
    let first = *playable.first().ok_or(Failure::NoDirectPlay)?;
    // An edition also says whether the file was the only one. It is the same file when another one
    // has come or gone since.
    let kept = edition.and_then(|edition| {
        let is_it = |s: &&Value| {
            let file = super::direct::same_file::SameFile::of(s, multiple);
            let known = file.has(&edition);
            known
                || [false, true]
                    .into_iter()
                    .any(|others| super::direct::options::revision(s, others) == edition)
        };
        let source = playable.iter().copied().find(is_it)?;
        Some((source, edition))
    });
    Ok(match kept {
        Some((source, edition)) => (source, multiple, Some(edition)),
        None => (first, multiple, None),
    })
}

impl Server {
    pub(super) fn new(address: &str) -> Result<Self, Failure> {
        Self::for_pairing(address, false)
    }

    // Only Quick Connect accepts a LAN HTTP opt-in. Never resolve an arbitrary
    // hostname to decide that an unencrypted destination is private.
    pub(super) fn for_pairing(address: &str, allow_lan_http: bool) -> Result<Self, Failure> {
        // A bare host may include a port or a reverse-proxy path. Only an
        // explicit scheme can request HTTP, even if LAN access was allowed.
        let address = address.trim().trim_end_matches('/');
        let base = if address.contains("://") {
            address.to_owned()
        } else {
            format!("https://{address}")
        };
        let uri = base.parse::<Uri>().map_err(|_| Failure::InvalidServer)?;
        let authority = uri.authority().ok_or(Failure::InvalidServer)?;
        if authority.as_str().contains('@') {
            return Err(Failure::InvalidServer);
        }
        let host = authority.host();
        let local = host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "[::1]");
        let private_http = allow_lan_http
            && uri.scheme_str() == Some("http")
            && host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_private());
        if host.is_empty()
            || (authority.as_str() != host && authority.port_u16().is_none_or(|port| port == 0))
            || base.contains(['?', '#', '\\'])
            || uri.path().split('/').any(|part| {
                matches!(part, "." | "..")
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
            })
            || !(uri.scheme_str() == Some("https")
                || private_http
                || (local && uri.scheme_str() == Some("http")))
        {
            return Err(Failure::InvalidServer);
        }

        let mut config = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(12)))
            .timeout_connect(Some(Duration::from_secs(5)));
        if local || private_http {
            config = config.proxy(None);
        }
        let device_id = Uuid::new_v4();
        let lan = super::lan::LanResolver::new(&uri);
        let agent = ureq::Agent::with_parts(
            config.timeout_resolve(Some(Duration::from_secs(3))).build(),
            ureq::unversioned::transport::DefaultConnector::default(),
            lan.clone(),
        );
        Ok(Self {
            base,
            agent,
            lan,
            auth: Self::client_header(device_id)?,
            device_id,
            user: None,
            patience: Duration::from_secs(12),
            stopped: AtomicBool::new(false),
            ahead: AtomicI64::new(0),
            term: Default::default(),
            visibility: RwLock::default(),
            #[cfg(test)]
            ancestry_requests: Default::default(),
        })
    }

    /// Try a configured LAN socket without credentials. A failed probe must
    /// discard the entire agent (including its connection pool) before login.
    pub(super) fn with_route(self, route: Option<super::lan::PreferredRoute>) -> Self {
        let Some(route) = route.filter(|r| r.matches(&self.base)) else {
            return self;
        };
        if self.agent.config().proxy().is_some() {
            return self;
        }
        let Ok(local) = Self::new(&self.base) else {
            return self;
        };
        local.lan.prefer(route.ip);
        const PATH: &str = "/System/Info/Public";
        let response = local
            .agent()
            .get(format!("{}{PATH}", local.base))
            .config()
            .timeout_global(Some(Duration::from_millis(1500)))
            .timeout_connect(Some(Duration::from_millis(800)))
            .build()
            .call();
        let verified = Self::read_bounded(PATH, response, 64 * 1024)
            .ok()
            .and_then(|body| serde_json::from_slice(&body).ok())
            .is_some_and(|public| route.accepts(&public));
        if verified { local } else { self }
    }

    /// Every question to a server goes through here.
    fn agent(&self) -> &ureq::Agent {
        super::viewing::assert_free();
        &self.agent
    }

    pub(super) fn origin(&self) -> &str {
        &self.base
    }

    /// The question for the connection that tells what changed, and where it goes. Nothing when a proxy
    /// is set: that one is for requests.
    pub(super) fn socket(
        &self,
    ) -> Option<(
        tungstenite::handshake::client::Request,
        Vec<std::net::SocketAddr>,
    )> {
        use tungstenite::client::IntoClientRequest;
        if self.agent.config().proxy().is_some() {
            return None;
        }
        let uri = self.base.parse::<Uri>().ok()?;
        // `https` becomes `wss`, `http` becomes `ws`.
        let (_, place) = self.base.split_once("://")?; // the viewer can have typed it in capitals
        let scheme = if uri.scheme_str()? == "https" {
            "wss"
        } else {
            "ws"
        };
        let address = format!("{scheme}://{place}/socket");
        let mut request = address.into_client_request().ok()?;
        request
            .headers_mut()
            .insert("Authorization", self.auth.clone());
        Some((request, self.lan.addresses(&uri)?))
    }

    fn client_header(device_id: Uuid) -> Result<HeaderValue, Failure> {
        let device = if cfg!(target_os = "tvos") {
            "Apple TV"
        } else if cfg!(target_os = "ios") {
            "iPhone"
        } else if cfg!(target_os = "android") {
            "Android TV"
        } else {
            "Desktop"
        };
        let auth = format!(
            r#"MediaBrowser Client="OK Player", Device="{device}", DeviceId="{device_id}", Version="{}""#,
            env!("CARGO_PKG_VERSION")
        );
        HeaderValue::from_str(&auth).map_err(|_| Failure::InvalidRequest)
    }

    pub(super) fn device_id(&self) -> Uuid {
        self.device_id
    }

    pub(super) fn resume_authorization(
        &mut self,
        device_id: Uuid,
        token: &str,
    ) -> Result<(), Failure> {
        self.auth = Self::client_header(device_id)?;
        self.device_id = device_id;
        self.authorize(token).map_err(|_| Failure::Expired)
    }

    pub(super) fn public_info(&self) -> Result<Value, Failure> {
        const PATH: &str = "/System/Info/Public";
        let response = self.agent().get(format!("{}{PATH}", self.base)).call();
        let bytes = Self::read_bounded(PATH, response, 64 * 1024).map_err(|error| match error {
            // This probe sent no credential. A gateway's 401 cannot
            // establish revocation of the stored session.
            Failure::Expired => Failure::Denied,
            other => other,
        })?;
        serde_json::from_slice(&bytes).map_err(|_| Failure::InvalidReply)
    }

    pub(super) fn authorize(&mut self, token: &str) -> Result<(), Failure> {
        if token.is_empty()
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(Failure::InvalidReply);
        }
        let client = self.auth.to_str().map_err(|_| Failure::InvalidReply)?;
        self.auth = HeaderValue::from_str(&format!(r#"{client}, Token="{token}""#))
            .map_err(|_| Failure::InvalidReply)?;
        self.auth.set_sensitive(true);
        Ok(())
    }

    pub(super) fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<Value, Failure> {
        if is_replay() {
            return LISTS
                .with_borrow(|lists| match lists {
                    Lists::FromTape(Tape(kept)) => kept.get(&question(path, params)).cloned(),
                    _ => None,
                })
                .ok_or(Failure::Unavailable);
        }
        let reply = self.get_from_server(path, params)?;
        LISTS.with_borrow_mut(|lists| {
            if let Lists::Kept(Tape(kept)) = lists {
                kept.insert(question(path, params), reply.clone());
            }
        });
        Ok(reply)
    }

    fn get_from_server(&self, path: &str, params: &[(&str, &str)]) -> Result<Value, Failure> {
        let bytes = match self.get_bytes(path, params) {
            Err(refusal @ (Failure::Expired | Failure::Denied))
                if params.iter().any(|(name, _)| *name == "parentId") && !self.closed() =>
            {
                self.refused_folder(&refusal, || self.get_bytes(path, params))?
            }
            // Nothing but the hours of the account, or a gateway, answers so here.
            Err(Failure::Denied) => return Err(Failure::AccountClosed),
            answer => answer?,
        };
        serde_json::from_slice(&bytes).map_err(|_| Failure::InvalidReply)
    }

    /// The server did not list a folder. It closes a library to the account with the same 401 that ends
    /// a sign-in, so the account is asked for first. For one library it never says 403. That comes
    /// from the hours of the account, or from a gateway, and may be over by now.
    fn refused_folder(
        &self,
        refusal: &Failure,
        again: impl FnOnce() -> Result<Vec<u8>, Failure>,
    ) -> Result<Vec<u8>, Failure> {
        self.account()?;
        if matches!(refusal, Failure::Expired) {
            return Err(Failure::Denied);
        }
        again().map_err(|error| match error {
            Failure::Expired => Failure::Denied,
            other => other,
        })
    }

    /// The title `item`, when the account may open it now. A list by ids does not tell: the server
    /// does not look at the libraries of the account then.
    pub(super) fn item(&self, item: Uuid) -> Result<Value, Failure> {
        self.of_title(&format!("/Items/{}", item.simple()), false)
    }

    /// A 500 or a refusal of this set does not end the checks of the other sets.
    pub(super) fn collection_members(&self, params: &[(&str, &str)]) -> Result<Value, Failure> {
        let path = "/Items";
        let request = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone())
            .query_pairs(params.iter().copied());
        let response = self.ask(request, self.patience);
        match response.as_ref().ok().map(|r| r.status().as_u16()) {
            Some(500) => return Err(Failure::InvalidReply),
            Some(404) => return Err(Failure::NotListed),
            Some(401) => {
                self.account()?;
                return Err(Failure::Denied);
            }
            Some(201..=299) => return Err(Failure::InvalidReply),
            _ => {}
        }
        let body = Self::read(path, response)?;
        serde_json::from_slice(&body).map_err(|_| Failure::InvalidReply)
    }

    /// What is above `item`. A 500 concerns that one title, as with a title
    /// itself and with a set's members: the others can still be checked. A
    /// 503, a timeout and no connection are a server that is away.
    pub(super) fn ancestors(&self, item: Uuid) -> Result<Value, Failure> {
        #[cfg(test)]
        self.ancestry_requests.lock().unwrap().push(item);
        let path = format!("/Items/{}/Ancestors", item.simple());
        let request = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone());
        let response = self.ask(request, self.patience);
        if response
            .as_ref()
            .is_ok_and(|reply| reply.status().as_u16() == 500)
        {
            return Err(Failure::AncestryRefused);
        }
        // As in `get`: a 403 here is the hours of the account, or a gateway.
        let body = Self::read(&path, response).map_err(|error| match error {
            Failure::Denied => Failure::AccountClosed,
            other => other,
        })?;
        serde_json::from_slice(&body).map_err(|_| Failure::InvalidReply)
    }

    /// An HTTP 5xx answers this probe, so the other items can still be checked.
    pub(super) fn probe_item(&self, item: Uuid) -> Result<Value, Failure> {
        self.of_title(&format!("/Items/{}", item.simple()), true)
    }

    /// The files of `item`. Every way to a stream begins here, and must: a server gives the bytes of
    /// any title to anybody, also of a library that is closed to the account. Only this answer tells.
    pub(super) fn playback_info(&self, item: Uuid) -> Result<Value, Failure> {
        self.of_title(&format!("/Items/{}/PlaybackInfo", item.simple()), false)
    }

    fn of_title(&self, path: &str, probe: bool) -> Result<Value, Failure> {
        let reply = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone());
        let reply = self.ask(reply, self.patience);
        if probe
            && reply
                .as_ref()
                .is_ok_and(|reply| reply.status().is_server_error())
        {
            return Err(Failure::InvalidReply);
        }
        if reply.as_ref().is_ok_and(|reply| reply.status() == 404) {
            return Err(Failure::NotListed);
        }
        let bytes = Self::read(path, reply).map_err(|error| match error {
            Failure::Denied => Failure::AccountClosed, // for one title it is 404
            other => other,
        })?;
        serde_json::from_slice(&bytes).map_err(|_| Failure::InvalidReply)
    }

    pub(super) fn get_bytes(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Vec<u8>, Failure> {
        self.get_short(path, params)?.ok_or(Failure::InvalidReply)
    }

    /// The same, or nothing when the reply is longer than this client reads.
    pub(super) fn get_short(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Option<Vec<u8>>, Failure> {
        let reply = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone())
            .query_pairs(params.iter().copied());
        let response = Self::checked(path, self.ask(reply, self.patience))?;
        if response.status() != 200 {
            return Err(Failure::InvalidReply);
        }
        Self::read_short(response, MAX_BODY)
    }

    pub(super) fn post(&self, path: &str, payload: Option<Value>) -> Result<Value, Failure> {
        let request = self
            .agent()
            .post(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone());
        let response = if let Some(payload) = payload {
            request
                .header("Content-Type", "application/json")
                .send(payload.to_string())
        } else {
            request.send_empty()
        };
        let bytes = Self::read(path, response).map_err(|error| match (path, error) {
            (
                "/QuickConnect/Initiate" | "/Users/AuthenticateWithQuickConnect",
                Failure::Unavailable,
            ) => Failure::PairingUnavailable,
            (_, error) => error,
        })?;
        if matches!(path, "/Sessions/Logout" | "/Sessions/Playing/Stopped") {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|_| Failure::InvalidReply)
    }

    pub(super) fn image(&self, path: &str, backdrop: bool) -> Result<Vec<u8>, Failure> {
        // A backdrop fills the Home band of a 2x display: 1920 wide is the band's own pixels.
        let (width, height) = if backdrop {
            ("1920", "1080")
        } else {
            ("380", "570")
        };
        let response = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone())
            .query("format", "Jpg")
            .query("maxWidth", width)
            .query("maxHeight", height);
        Self::read(path, self.ask(response, self.patience)).map_err(|error| match error {
            // An image may come through a separate gateway. It cannot revoke a login.
            Failure::Expired => Failure::Denied,
            other => other,
        })
    }

    pub(super) fn stop_streams(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    /// Nothing opens or goes on: the viewer has signed out, or the client has left this server.
    pub(super) fn stopped(&self) -> bool {
        self.closed() || self.term.is_over()
    }

    /// The client has left it. Before that it still saves what the account has to save.
    pub(super) fn closed(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    // A worker snapshots the policy without holding its lock during I/O.
    // Replacing it also invalidates in-flight and cached metadata replies.
    pub(super) fn visibility(&self) -> Result<Arc<Visibility>, Failure> {
        self.visibility
            .read()
            .map(|v| Arc::clone(&v))
            .map_err(|_| Failure::Expired)
    }

    pub(super) fn set_visibility(&self, visibility: Visibility) -> Result<(), Failure> {
        *self.visibility.write().map_err(|_| Failure::Expired)? = Arc::new(visibility);
        Ok(())
    }

    /// Fetch `/Items/{item}/Ancestors` for a batch check: HTTP 500 concerns only
    /// that title, while 502..=599, 429, timeouts and connection errors report an outage.
    pub(super) fn probe_ancestors(&self, item: Uuid) -> Result<Value, Failure> {
        let path = format!("/Items/{}/Ancestors", item.simple());
        let request = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone());
        let response = self.ask(request, self.patience);
        if response
            .as_ref()
            .is_ok_and(|reply| reply.status().as_u16() == 500)
        {
            return Err(Failure::InvalidReply);
        }
        let body = Self::read(&path, response).map_err(|error| match error {
            Failure::Denied => Failure::AccountClosed,
            other => other,
        })?;
        serde_json::from_slice(&body).map_err(|_| Failure::InvalidReply)
    }

    /// Trickplay uses the signed-in origin and a short timeout. Fetch the JPEG
    /// directly: Jellyfin's image playlist puts the credential in each URL.
    pub(super) fn preview_bytes(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Vec<u8>, Failure> {
        if self.stopped() {
            return Err(Failure::Expired);
        }
        let response = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone())
            .query_pairs(params.iter().copied())
            .config()
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .call();
        let bytes = Self::read_bounded(path, response, MAX_PREVIEW_BODY)?;
        if self.stopped() {
            return Err(Failure::Expired);
        }
        Ok(bytes)
    }

    // Verify the logged-in user's download rights on this exact item.
    // Playback permission alone must never authorize exporting a clip.
    pub(super) fn download_probe(&self, item: Uuid) -> Result<Response<ureq::Body>, Failure> {
        if self.stopped() {
            return Err(Failure::Expired);
        }
        let path = format!("/Items/{}/Download", item.simple());
        let request = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone())
            .header("Accept-Encoding", "identity")
            .header("Range", "bytes=0-0");
        let response = Self::checked(&path, request.call())?;
        if response.status() != 206
            || response
                .headers()
                .get("Content-Encoding")
                .is_some_and(|v| v != "identity")
        {
            return Err(Failure::InvalidRange);
        }
        Ok(response)
    }

    /// Ask the signed-in origin for progressive, audio-only ADTS. The server
    /// selects its default audio for this edition. There is no end-time query,
    /// so the caller stops reading after the requested number of AAC frames.
    pub(super) fn audio_stream(
        &self,
        item: Uuid,
        source: &str,
        start_ticks: u64,
    ) -> Result<ureq::BodyReader<'static>, Failure> {
        if self.stopped() {
            return Err(Failure::Expired);
        }
        let path = format!("/Audio/{}/stream.aac", item.simple());
        let response = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone())
            .header("Accept-Encoding", "identity")
            .query("static", "false")
            .query("mediaSourceId", source)
            // Jellyfin's progressive transcode cache keys include the play
            // session but omit startTimeTicks. Isolate each extraction.
            .query("playSessionId", Uuid::new_v4().simple().to_string())
            .query("audioCodec", "aac")
            .query("audioBitRate", "64000")
            .query("audioSampleRate", "24000")
            .query("maxAudioChannels", "1")
            .query("enableAutoStreamCopy", "false")
            .query("allowAudioStreamCopy", "false")
            .query("startTimeTicks", start_ticks.to_string())
            .config()
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_global(Some(Duration::from_secs(900)))
            .build()
            .call();
        let response = Self::checked(&path, response)?;
        if response.status() != 200
            || response
                .headers()
                .get("Content-Encoding")
                .is_some_and(|v| v != "identity")
            || !response
                .headers()
                .get("Content-Type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|mime| {
                    mime.starts_with("audio/") || mime == "application/octet-stream"
                })
        {
            return Err(Failure::InvalidReply);
        }
        Ok(response.into_body().into_reader())
    }

    /// Request a finite HLS presentation, and tell whether the picture should
    /// come as it is. The server has the last word and encodes if it must.
    /// `source` is one that [`tv_source`] found. `drawn`: the track of pictures that the server
    /// is to draw into the film. `sound`: the number of the one that the viewer chose.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tv_stream(
        self: &Arc<Self>,
        item: Uuid,
        source: &Value,
        start: f64,
        tv: &super::tv_format::Tv,
        safe: bool,
        drawn: Option<u32>,
        sound: Option<i64>,
    ) -> Result<(super::tv_proxy::Proxy, bool), Failure> {
        let id = super::direct::file_source_id(source).ok_or(Failure::NoDirectPlay)?;
        let drawn = super::tv_subtitles::drawable(source, drawn);
        // What can be copied depends on the sound as well.
        let heard = sound.map(|index| super::tv_sounds::only(source, index));
        let heard = heard.as_ref().unwrap_or(source);
        let mut format = match drawn {
            Some(track) => super::tv_format::draw(heard, tv, track),
            None => super::tv_format::choose(heard, tv, safe),
        };
        if let Some(index) = sound {
            format.query.push_str(&format!("&AudioStreamIndex={index}"));
        }
        // Only a copy is cut where the film allows it. An encoder can cut anywhere.
        let copied = format.copies_video && tv.is_avplayer();
        let cuts = if copied && super::tv_parts::is_listed(source) {
            super::tv_parts::Cuts::Listed
        } else if copied && super::tv_parts::wanted(source) {
            self.tv_parts(item, source, id)
        } else {
            super::tv_parts::Cuts::Unknown
        };
        if !matches!(cuts, super::tv_parts::Cuts::Unknown) {
            format.cut_at_every_key_frame();
        }
        // Media3 has a menu of its own to build first, so only AVPlayer is offered them.
        let subtitles = if tv.is_avplayer() {
            let range_owner = Arc::clone(self);
            let range_source_id = id.to_owned();
            let range_read: super::tv_range_subtitles::RangeRead =
                Arc::new(move |from: u64, to: u64| {
                    if to <= from {
                        return Ok(Vec::new());
                    }
                    let end = to - 1;
                    let once = || {
                        let reply = range_owner.media_range(
                            item,
                            &range_source_id,
                            MediaRoute::Video,
                            from,
                            end,
                            None,
                        )?;
                        // Strict HTTP 206 + Content-Range check so a 200 full-file reply never
                        // corrupts offset-based container parsing.
                        if reply.status() != 206 {
                            return Err(Failure::InvalidReply);
                        }
                        let expected_prefix = format!("bytes {from}-{end}/");
                        let content_range = reply
                            .headers()
                            .get("Content-Range")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if !content_range.starts_with(&expected_prefix) {
                            return Err(Failure::InvalidReply);
                        }
                        let want = to - from;
                        let mut bytes = Vec::with_capacity(want.min(1024 * 1024) as usize);
                        let mut body = reply.into_body().into_reader().take(want + 1);
                        body.read_to_end(&mut bytes)
                            .map_err(|_| Failure::Unavailable)?;
                        if bytes.len() as u64 != want {
                            return Err(Failure::InvalidReply);
                        }
                        Ok(bytes)
                    };
                    // Retry once immediately on transient transport/pool errors (e.g. stale keep-alive).
                    let asked = Instant::now();
                    once().or_else(|err| {
                        if matches!(err, Failure::Unavailable)
                            && asked.elapsed() < Duration::from_secs(3)
                        {
                            once()
                        } else {
                            Err(err)
                        }
                    })
                });
            Subtitles::of(source, id, format.clock(), drawn.is_some())
                .with_range_reader(source, range_read)
        } else {
            Subtitles::default()
        };
        let session = Uuid::new_v4().simple().to_string();
        let device = self.device_id;
        let master = format!(
            "/Videos/{}/master.m3u8?MediaSourceId={id}&DeviceId={device}&PlaySessionId={session}&{}",
            item.simple(),
            format.query
        );
        let (reader, first) = (Arc::clone(self), session.clone());
        // Another copy of the film is another session with files of its own. The server deletes those
        // of a session a while after its end, also what the same one has written since.
        let asks = move |copy: &Arc<FilmCopy>| {
            let (reader, copy) = (Arc::clone(&reader), Arc::clone(copy));
            let session = session.clone();
            move |path: &str, range: Option<&str>| {
                let path = path.replace(&session, &copy.session);
                // The header too: the server begins a copy for it as well.
                if !path.contains("/hls1/main/") {
                    return reader.tv_resource(&path, range);
                }
                let answer = copy.ask(|| reader.tv_resource(&path, range));
                answer.unwrap_or(Err(Failure::Unavailable))
            }
        };
        let first = Arc::new(FilmCopy::new(first));
        let get = asks(&first);
        let current = Arc::new(Mutex::new(first));
        let end = {
            let owner = Arc::clone(self);
            // Scope cancellation to this player even when a new session on the same device has
            // already started.
            move |copy: &FilmCopy| {
                copy.end(|| {
                    let answer = owner
                        .agent()
                        .delete(format!("{}/Videos/ActiveEncodings", owner.base))
                        .header("Authorization", owner.auth.clone())
                        .query("deviceId", device.to_string())
                        .query("playSessionId", &copy.session)
                        .call();
                    match answer {
                        Ok(_) => true,
                        // Something in between can answer for a server that is away.
                        Err(ureq::Error::StatusCode(status)) => status < 500,
                        Err(_) => false,
                    }
                });
            }
        };
        let (stopped, ended) = (Arc::clone(&current), end.clone());
        let anew: super::tv_proxy::Anew = Box::new(move || {
            let next = Arc::new(FilmCopy::new(Uuid::new_v4().simple().to_string()));
            let get: Arc<super::tv_proxy::Get> = Arc::new(asks(&next));
            let before = std::mem::replace(&mut *current.lock().unwrap(), next);
            before.close(); // what waits for it is decided again, and not sent there
            let ended = ended.clone();
            // The part that is waited for does not wait for this as well.
            let end = std::thread::Builder::new()
                .name("tv-hls-end".into())
                .spawn(move || ended(&before));
            (get, end.ok())
        });
        super::tv_proxy::Proxy::start(
            self.origin(),
            item,
            &master,
            super::tv_proxy::Opening {
                start,
                cuts,
                anew: format.copies_video.then_some(anew),
            },
            subtitles,
            get,
            move || {
                let session = Arc::clone(&stopped.lock().unwrap());
                end(&session);
            },
        )
        .map(|stream| (stream, format.copies_video))
    }

    /// Unknown if the index of the film cannot be read. Then it plays by the list of the server.
    fn tv_parts(&self, item: Uuid, source: &Value, id: &str) -> super::tv_parts::Cuts {
        let length = source["Size"].as_u64().unwrap_or(0);
        let seconds = source["RunTimeTicks"].as_u64().unwrap_or(0) as f64 / 1e7;
        let once = |from: u64, to: u64| {
            let wrong = || std::io::Error::from(std::io::ErrorKind::InvalidData);
            let route = MediaRoute::Video;
            let reply = self
                .media_range(item, id, route, from, to - 1, None)
                .map_err(|_| wrong())?;
            let mut bytes = Vec::new();
            let mut body = reply.into_body().into_reader().take(to - from + 1);
            body.read_to_end(&mut bytes)?;
            if bytes.len() as u64 == to - from {
                Ok(bytes)
            } else {
                Err(wrong())
            }
        };
        // Without the index the clock of the whole film is wrong, so one lost answer is asked for again.
        // Not one that took long: the viewer waits.
        let read = |from, to| {
            let asked = Instant::now();
            once(from, to).or_else(|lost| {
                let is_quick = asked.elapsed() < Duration::from_secs(3);
                if is_quick { once(from, to) } else { Err(lost) }
            })
        };
        super::mp4::keyframes(length, read)
            .ok()
            .and_then(|keys| super::tv_parts::Parts::of(keys, seconds))
            .map_or(super::tv_parts::Cuts::Unknown, super::tv_parts::Cuts::Here)
    }

    fn tv_resource(
        &self,
        path: &str,
        range: Option<&str>,
    ) -> Result<Response<ureq::Body>, Failure> {
        if self.stopped() {
            return Err(Failure::Expired);
        }
        // Taking the text out of a large film reads all of it.
        let text = path.contains("/Subtitles/");
        let mut get = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone())
            .header("Accept-Encoding", "identity");
        if let Some(value) = range {
            get = get.header("Range", value);
        }
        let response = get
            .config()
            .timeout_global(Some(Duration::from_secs(if text { 900 } else { 42 })))
            .build()
            .call();
        Self::checked(path, response)
    }

    /// Fetch only one closed range of the original file from the signed-in origin.
    /// Do not forward server-supplied paths, transcoding URLs or headers to libmpv.
    pub(super) fn video(
        &self,
        item: Uuid,
        source: &str,
        start: u64,
        end: u64,
        validator: Option<&HeaderValue>,
    ) -> Result<Response<ureq::Body>, Failure> {
        self.media_range(item, source, MediaRoute::Video, start, end, validator)
    }

    pub(super) fn media_range(
        &self,
        item: Uuid,
        source: &str,
        route: MediaRoute,
        start: u64,
        end: u64,
        validator: Option<&HeaderValue>,
    ) -> Result<Response<ureq::Body>, Failure> {
        self.fetch_range(
            item,
            source,
            route,
            start..=end,
            validator,
            RangeBudget::Standard,
        )
    }

    pub(super) fn fetch_range(
        &self,
        item: Uuid,
        source: &str,
        route: MediaRoute,
        bytes: std::ops::RangeInclusive<u64>,
        validator: Option<&HeaderValue>,
        budget: RangeBudget,
    ) -> Result<Response<ureq::Body>, Failure> {
        if self.stopped() {
            return Err(Failure::Expired);
        }
        let (start, end) = bytes.into_inner();
        let path = match route {
            MediaRoute::Sidecar(index) => {
                format!("/OKPlayer/Audio/{}/{source}/{index}", item.simple())
            }
            MediaRoute::Video => format!("/Videos/{}/stream", item.simple()),
            MediaRoute::Music => format!("/Audio/{}/stream", item.simple()),
        };
        let mut request = self
            .agent()
            .get(format!("{}{path}", self.base))
            .header("Authorization", self.auth.clone())
            .header("Accept-Encoding", "identity")
            .header("Range", format!("bytes={start}-{end}"));
        if !matches!(route, MediaRoute::Sidecar(_)) {
            request = request
                .query("static", "true")
                .query("mediaSourceId", source);
        }
        if let Some(validator) = validator {
            request = request.header("If-Range", validator.clone());
        }
        if matches!(budget, RangeBudget::Sequential) {
            // 16 MiB takes about 45 s at 3 Mbit/s. A steadily advancing body
            // has no total deadline; only time without progress ends it.
            // ureq 3.3 restarts the RecvBody limit on every socket read, so
            // it bounds idle time, not the transfer. It also checks the
            // preceding stage: SendRequest bounds the time to headers, while
            // RecvResponse would cap the whole body and stays unset. The
            // connect and resolve limits of the agent still apply. The
            // reader checks revocation before handing out every chunk.
            request = request
                .config()
                .timeout_send_request(Some(SEQUENTIAL_IDLE))
                .timeout_recv_body(Some(SEQUENTIAL_IDLE))
                .timeout_global(None)
                .build();
        }
        let response = Self::checked(&path, request.call()).map_err(|error| match error {
            // The schedule can close between PlaybackInfo and the first range.
            Failure::Denied => Failure::AccountClosed,
            other => other,
        })?;
        if matches!(route, MediaRoute::Sidecar(_))
            && (response
                .headers()
                .get("Content-Type")
                .and_then(|v| v.to_str().ok())
                .is_none_or(|m| m.split(';').next() != Some("audio/mp4"))
                || !response.headers().contains_key("ETag"))
        {
            return Err(Failure::InvalidReply);
        }
        if response.status() != 206
            || response
                .headers()
                .get("Content-Encoding")
                .is_some_and(|v| v != "identity")
        {
            return Err(Failure::InvalidRange);
        }
        Ok(response)
    }

    fn checked(
        path: &str,
        response: Result<Response<ureq::Body>, ureq::Error>,
    ) -> Result<Response<ureq::Body>, Failure> {
        let response = response.map_err(|_| Failure::Unavailable)?;
        match response.status().as_u16() {
            200..=299 => {}
            300..=399 => return Err(Failure::Redirect),
            429 => return Err(Failure::RateLimited),
            403 if matches!(
                path,
                "/Users/AuthenticateByName" | "/Users/AuthenticateWithQuickConnect"
            ) =>
            {
                return Err(Failure::AccountClosed);
            }
            404 if path.ends_with("/Ancestors") => return Err(Failure::NotListed),
            400..=499 if path == "/QuickConnect/Initiate" => {
                return Err(Failure::QuickConnectDisabled);
            }
            400..=499
                if matches!(
                    path,
                    "/QuickConnect/Connect" | "/Users/AuthenticateWithQuickConnect"
                ) =>
            {
                return Err(Failure::CodeExpired);
            }
            400..=499 if path == "/Users/AuthenticateByName" => return Err(Failure::LoginFailed),
            401 => return Err(Failure::Expired),
            403 => return Err(Failure::Denied),
            500..=599 => return Err(Failure::Unavailable),
            _ => return Err(Failure::InvalidReply),
        }
        Ok(response)
    }

    /// Send `request`, which may take `usual`, or what is left of the turn.
    fn ask(
        &self,
        request: ureq::RequestBuilder<ureq::typestate::WithoutBody>,
        usual: Duration,
    ) -> Result<Response<ureq::Body>, ureq::Error> {
        let left = turn_left().map_or(usual, |left| left.min(usual));
        if left.is_zero() || !is_wanted() {
            return Err(ureq::Error::Timeout(ureq::Timeout::Global));
        }
        let config = request.config().timeout_global(Some(left));
        let asked = Instant::now();
        let reply = config.build().call();
        let date = reply.as_ref().ok().and_then(|it| it.headers().get("Date"));
        if let Some(date) = date.and_then(|it| http_date(it.to_str().ok()?)) {
            let ahead = unix_now() as i64 - date as i64;
            self.ahead.store(ahead, Ordering::Relaxed);
        }
        // A host that is switched off can end as a refused connection, and only after a while.
        let waited = asked.elapsed() > Duration::from_secs(2);
        if reply.is_err() && waited || matches!(reply, Err(ureq::Error::Timeout(_))) {
            end_turn();
        }
        reply
    }

    /// The time as the server has it, in seconds since 1970.
    pub(super) fn now(&self) -> u64 {
        let ahead = self.ahead.load(Ordering::Relaxed);
        unix_now().saturating_add_signed(-ahead)
    }

    /// Ask for the account, which needs the sign-in and nothing else.
    pub(super) fn account(&self) -> Result<(), Failure> {
        self.account_details().map(drop)
    }

    pub(super) fn account_details(&self) -> Result<Value, Failure> {
        let response = self
            .agent()
            .get(format!("{}{ACCOUNT}", self.base))
            .header("Authorization", self.auth.clone());
        let response = self.ask(response, self.patience.min(Duration::from_secs(5)));
        let body = Self::read(ACCOUNT, response).map_err(|error| match error {
            Failure::Denied => Failure::AccountClosed,
            other => other,
        })?;
        // A gateway can answer anything with a page of its own.
        serde_json::from_slice::<Value>(&body)
            .ok()
            .filter(|user| {
                user["Id"]
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok())
                    .is_some_and(|id| self.user.is_none_or(|signed_in| signed_in == id))
            })
            .ok_or(Failure::InvalidReply)
    }

    fn read(
        path: &str,
        response: Result<Response<ureq::Body>, ureq::Error>,
    ) -> Result<Vec<u8>, Failure> {
        Self::read_bounded(path, response, MAX_BODY)
    }

    fn read_bounded(
        path: &str,
        response: Result<Response<ureq::Body>, ureq::Error>,
        limit: u64,
    ) -> Result<Vec<u8>, Failure> {
        let response = Self::checked(path, response)?;
        Self::read_body(response, limit)
    }

    fn read_body(response: Response<ureq::Body>, limit: u64) -> Result<Vec<u8>, Failure> {
        Self::read_short(response, limit)?.ok_or(Failure::InvalidReply)
    }

    /// Nothing when it is longer than `limit`.
    fn read_short(response: Response<ureq::Body>, limit: u64) -> Result<Option<Vec<u8>>, Failure> {
        let mut bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| {
                let cause = error.get_ref().and_then(|it| it.downcast_ref());
                if matches!(cause, Some(ureq::Error::Timeout(_))) {
                    end_turn();
                }
                Failure::Unavailable
            })?;
        Ok((bytes.len() as u64 <= limit).then_some(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn the_date_of_an_answer_is_read() {
        let date = http_date("Fri, 01 Jan 2027 15:04:05 GMT");
        assert_eq!(date, Some(1_798_815_845));
        for other in [
            "",
            "Fri, 01 anF 2027 15:04:05 GMT",
            "Fri, 01 Jan 2027 15:04:05 CET",
        ] {
            assert_eq!(http_date(other), None, "{other}");
        }
    }

    /// The connection breaks in the middle of an answer. That is quick, and the next one may do.
    #[test]
    fn an_answer_that_breaks_off_does_not_end_the_turn() {
        use std::io::{Read, Write};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let answers = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
                .unwrap();
        });
        let server = Server::new(&address).unwrap();
        in_turn(Duration::from_secs(3600), || {
            assert!(server.get("/Items", &[]).is_err());
            assert!(!turn_is_over());
        });
        answers.join().unwrap();
    }

    /// The server accepts every connection and answers none.
    #[test]
    fn after_one_request_that_got_no_answer_in_time_a_turn_asks_for_nothing() {
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", silent.local_addr().unwrap());
        let mut server = Server::new(&address).unwrap();
        server.patience = Duration::from_secs(1);
        let asked = || {
            silent.set_nonblocking(true).unwrap();
            std::iter::from_fn(|| silent.accept().ok()).count()
        };
        // On a busy host the time of a request can be over before it has reached the server. Then it
        // is tried again. One that went out twice is wrong at once.
        let reached = |requests: usize| {
            assert!(requests <= 1, "{requests} requests");
            requests == 1
        };
        let one_turn = || {
            let list = in_turn(Duration::from_secs(3600), || server.get("/Items", &[]));
            assert!(matches!(list, Err(Failure::Unavailable)));
            let first = asked();
            assert!(matches!(server.account(), Err(Failure::Unavailable)));
            assert!(server.item(Uuid::from_u128(1)).is_err());
            assert!(server.image("/Items/1/Images/Primary", false).is_err());
            in_turn(Duration::from_secs(3600), || {
                assert!(
                    server.account().is_err(),
                    "a part of it has no time of its own"
                );
            });
            assert_eq!(asked(), 0, "it would hang again");
            reached(first)
        };
        assert!((0..30).any(|_| in_turn(Duration::from_secs(3600), one_turn)));
        // Whoever asks alone has the usual time.
        assert!((0..30).any(|_| {
            assert!(server.account().is_err());
            reached(asked())
        }));
        server.patience = Duration::from_secs(3600);
        assert!((0..30).any(|_| {
            in_turn(Duration::from_secs(1), || {
                assert!(server.get("/Items", &[]).is_err(), "the turn is short");
            });
            reached(asked())
        }));
        assert_eq!(turn_left(), None);
    }

    #[test]
    fn bare_addresses_use_https_for_password_and_quick_connect() {
        for (input, expected) in [
            ("media.example.org", "https://media.example.org"),
            (
                "  media.example.org:8920/jellyfin/  ",
                "https://media.example.org:8920/jellyfin",
            ),
            ("192.0.2.1:8920", "https://192.0.2.1:8920"),
            ("[2001:db8::1]:8920", "https://[2001:db8::1]:8920"),
            ("localhost:8096", "https://localhost:8096"),
            ("[::1]:8096", "https://[::1]:8096"),
            ("https://media.example.org/", "https://media.example.org"),
            ("http://localhost:8096", "http://localhost:8096"),
        ] {
            assert_eq!(Server::new(input).unwrap().base, expected);
            for allow_http in [false, true] {
                assert_eq!(
                    Server::for_pairing(input, allow_http).unwrap().base,
                    expected
                );
            }
        }
        let private = std::net::Ipv4Addr::new(192, 168, 0, 1);
        assert_eq!(
            Server::for_pairing(&private.to_string(), true)
                .unwrap()
                .base,
            format!("https://{private}")
        );
    }

    #[test]
    fn default_scheme_cannot_bypass_origin_checks() {
        for input in [
            "  ",
            "//example.org",
            "https://",
            "example.org:",
            "example.org:abc",
            "https:/example.org",
            "ftp://example.org",
            "user@example.org",
            "example.org:0",
            "example.org:70000",
            "example.org/path?api_key=secret",
            "example.org/#fragment",
            "example.org/../admin",
            "example.org/%2e%2e",
            "http://example.org",
        ] {
            assert!(Server::new(input).is_err(), "accepted {input}");
            assert!(
                Server::for_pairing(input, true).is_err(),
                "accepted {input}"
            );
        }
    }
}
