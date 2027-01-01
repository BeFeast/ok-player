//! The accounts of a player that a household shares. The one of the household is open to every paired
//! phone. Any other is seen and used only by phones whose owner has signed in with it: such a phone has
//! brought it here by approving a code.
use super::http::{ApiError, Reply};
use super::server::Shared;
use super::{
    Command, HostFeatures, HostState, HostUser, JoinedUser, PairingPrompt, PlayRequest, PlayerInfo,
    RemoteHost, UseUser, YoutubeAccount,
};
use crate::jellyfin::Jellyfin;
use crate::jellyfin::approval::Visitor;
use crate::jellyfin::remote::RemoteFailure;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Phones that bring an account at the same time.
const JOINING: usize = 4;
/// A code of Jellyfin lives as long.
const PATIENCE: Duration = Duration::from_secs(600);

#[derive(Default)]
pub(super) struct Joining(Mutex<HashMap<String, (Visitor, Duration)>>);

impl Joining {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, (Visitor, Duration)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl HostUser {
    fn is_open_to(&self, phone: &str) -> bool {
        self.household || self.phones.iter().any(|known| known == phone)
    }
}

/// Whether somebody watches now who is none of this phone's business.
fn is_strange(state: &HostState, phone: &str) -> bool {
    let current = state.users.iter().find(|user| user.current);
    current.is_some_and(|user| !user.is_open_to(phone))
}

pub(super) fn busy() -> ApiError {
    ApiError::new(
        503,
        "unavailable",
        "Somebody else is using this player. Their library is not shown.",
    )
}

/// The player as one phone may use it. What the shell says about the accounts can be older than the
/// client, which changes on a thread of its own, so the client is asked as well.
pub(super) struct ForPhone {
    host: Arc<dyn RemoteHost>,
    phone: String,
}

impl ForPhone {
    /// Nothing while somebody watches whose library this phone may not see.
    pub(super) fn new(shared: &Shared, phone: &str) -> Result<Self, ApiError> {
        if is_strange(&shared.host.state(), phone) {
            return Err(busy());
        }
        let (host, phone) = (Arc::clone(&shared.host), phone.to_owned());
        Ok(Self { host, phone })
    }
}

impl RemoteHost for ForPhone {
    fn may_see(&self, account: Option<&str>) -> bool {
        let users = self.host.state().users;
        let Some(account) = account.filter(|_| !users.is_empty()) else {
            return true;
        };
        // One that the shell does not name has just come, and is nobody's yet.
        let user = users.iter().find(|user| user.id == account);
        user.is_some_and(|user| user.is_open_to(&self.phone))
    }
    fn player(&self) -> PlayerInfo {
        self.host.player()
    }
    fn addresses(&self) -> Vec<Ipv4Addr> {
        self.host.addresses()
    }
    fn private_session(&self) -> bool {
        self.host.private_session()
    }
    fn state(&self) -> HostState {
        self.host.state()
    }
    fn command(&self, command: Command) {
        self.host.command(command);
    }
    fn play(&self, request: PlayRequest) {
        self.host.play(request);
    }
    fn show_pairing(&self, prompt: PairingPrompt) {
        self.host.show_pairing(prompt);
    }
    fn hide_pairing(&self, pairing_id: &str) {
        self.host.hide_pairing(pairing_id);
    }
    fn jellyfin(&self) -> Option<Arc<Mutex<Jellyfin>>> {
        self.host.jellyfin()
    }
    fn youtube_account(&self) -> YoutubeAccount {
        self.host.youtube_account()
    }
    fn features(&self) -> HostFeatures {
        self.host.features()
    }
    fn is_this_device(&self) -> bool {
        self.host.is_this_device()
    }
}

/// The neighbours come from the library, and with them a phone would choose in it.
fn host_steps(shared: &Shared) -> bool {
    shared.host.features().episodes
}

/// The state without what it says about a library that this phone may not see. `user` tells the phone
/// whose lists it gets now.
pub(super) fn state(shared: &Shared, phone: &str) -> Value {
    let mut view = shared.state();
    let host = shared.host.state();
    if host.users.is_empty() {
        return view;
    }
    let current = host.users.iter().find(|user| user.current);
    let current = current.filter(|user| user.is_open_to(phone));
    view["user"] = current.map(|user| user.id.clone()).into();
    if is_strange(&host, phone) {
        if !view["item"].is_null() {
            view["item"] = json!({"title":"OK Player","subtitle":null,"artwork":null});
        }
        view["message"] = Value::Null;
        if host_steps(shared) {
            view["can"]["next"] = false.into();
            view["can"]["previous"] = false.into();
        }
        if let Some(view) = view.as_object_mut() {
            view.remove("tracks");
            view.remove("episodes");
        }
    }
    view
}

/// The server is named so that the phone can sign in there itself.
pub(super) fn list(shared: &Shared, phone: &str) -> Value {
    let state = shared.host.state();
    let users: Vec<_> = state
        .users
        .iter()
        .filter(|user| user.is_open_to(phone))
        .map(|user| {
            json!({"id":user.id,"name":user.name,"household":user.household,"current":user.current})
        })
        .collect();
    let server = shared.host.jellyfin().and_then(|client| {
        let client = client.lock().ok()?;
        Some(client.account()?.server)
    });
    json!({"server":server,"users":users,"busy":is_strange(&state, phone)})
}

#[derive(Deserialize)]
pub(super) struct CodeBody {
    code: String,
}

/// The phone shows a code of its own, and the account of the household lets it in.
pub(super) fn approve(shared: &Shared, body: &CodeBody) -> Result<Reply, ApiError> {
    let state = shared.host.state();
    // Only that one is offered. The client has one account open at a time.
    if !state
        .users
        .iter()
        .any(|user| user.household && user.current)
    {
        return Err(busy());
    }
    let household = |id: &str| {
        state
            .users
            .iter()
            .any(|user| user.household && user.id == id)
    };
    shared.catalogue.jellyfin(shared.host.as_ref(), |client| {
        // Somebody else may have come since the shell has said who it is.
        match client.account() {
            Some(account) if household(&account.id) => client.approve(&body.code),
            _ => Err(RemoteFailure::SignedOut),
        }
    })?;
    Ok(Reply::Json(200, json!({})))
}

/// The player shows a code of its own to this phone, whose owner approves it.
pub(super) fn join(shared: &Shared, phone: &str) -> Result<Reply, ApiError> {
    let now = shared.now();
    {
        let mut joining = shared.joining.lock();
        joining.retain(|known, (_, since)| known != phone && now.saturating_sub(*since) < PATIENCE);
        if joining.len() >= JOINING {
            return Err(ApiError::new(503, "busy", "Try again in a minute."));
        }
    }
    let client = shared.host.jellyfin();
    let account = client.and_then(|client| client.lock().ok()?.account());
    let account = account
        .ok_or_else(|| ApiError::new(503, "unavailable", "Sign in to Jellyfin on the player."))?;
    let (visitor, code) =
        Visitor::ask(&account).map_err(|why| ApiError::new(503, "unavailable", &why))?;
    shared
        .joining
        .lock()
        .insert(phone.to_owned(), (visitor, now));
    Ok(Reply::Json(200, json!({"code":code})))
}

/// After the approval. The player keeps the sign-in, and the phone learns only whose it is.
pub(super) fn finish(shared: &Shared, phone: &str) -> Result<Reply, ApiError> {
    let gone = || {
        ApiError::new(
            410,
            "code_expired",
            "This code is no longer valid. Try again.",
        )
    };
    let (mut visitor, since) = shared.joining.lock().remove(phone).ok_or_else(gone)?;
    if shared.now().saturating_sub(since) >= PATIENCE {
        return Err(gone());
    }
    match visitor.arrive() {
        Err(why) => Err(ApiError::new(503, "unavailable", &why)),
        Ok(None) => {
            shared
                .joining
                .lock()
                .insert(phone.to_owned(), (visitor, since));
            Err(ApiError::new(
                409,
                "not_approved",
                "The code is not approved yet.",
            ))
        }
        Ok(Some(who)) => {
            let reply = json!({"user":{"id":who.id,"name":who.name}});
            shared.host.join_user(JoinedUser {
                phone: phone.to_owned(),
                id: who.id,
                name: who.name,
                server: who.server,
                credential: who.credential,
            });
            Ok(Reply::Json(200, reply))
        }
    }
}

#[derive(Deserialize)]
pub(super) struct UseBody {
    user: String,
}

/// The phone asks for `users` afterwards, which says when that one is there.
pub(super) fn change(shared: &Shared, phone: &str, body: &UseBody) -> Result<Reply, ApiError> {
    let state = shared.host.state();
    let user = state
        .users
        .iter()
        .find(|user| user.id == body.user && user.is_open_to(phone))
        .ok_or_else(|| ApiError::new(404, "not_found", "This player does not know that user."))?;
    if !user.current {
        // Nobody ends the film of somebody else whose library they may not even see.
        if is_strange(&state, phone) && state.status != super::PlaybackStatus::Idle {
            return Err(busy());
        }
        shared.host.use_user(UseUser {
            phone: phone.to_owned(),
            user: user.id.clone(),
        });
    }
    Ok(Reply::Json(202, json!({})))
}
