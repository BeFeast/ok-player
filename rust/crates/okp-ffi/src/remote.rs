//! OK Player Remote for a shell that cannot implement
//! `okp_core::remote::RemoteHost` itself. The shell publishes what the server
//! threads may read and drains what a phone asked for, so no foreign thread
//! ever runs shell code apart from the wakeup. Documents are UTF-8 JSON with
//! the types of `okp_core::remote`. They can hold a pairing code, account
//! cookies or a media address: never log them.
//!
//! Every call but [`okp_remote_free`] may come from any thread.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use okp_core::jellyfin::Jellyfin;
use okp_core::remote::{
    self, Command, HostFeatures, HostState, JoinedUser, PairingPrompt, PlayRequest, PlayerInfo,
    RemoteHost, RemoteOptions, RemoteProfile, RemoteServer, UseUser, YoutubeAccount,
};
use okp_core::settings_store::SettingsStore;
use okp_core::youtube_access::WebCookie;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::c_text::copy_text;
use crate::jellyfin::OkpJellyfin;

/// Called from a server thread when events are ready to drain. `ctx` is the
/// pointer given to [`okp_remote_set_wakeup`].
pub type OkpRemoteWakeup = Option<unsafe extern "C" fn(ctx: *mut c_void)>;

#[derive(Deserialize)]
struct Config {
    /// Where the player's identity and its paired phones are kept.
    directory: PathBuf,
    name: String,
    platform: String,
    version: String,
    #[serde(default = "every_interface")]
    address: Ipv4Addr,
    #[serde(default = "default_port")]
    port: u16,
    #[serde(default)]
    features: HostFeatures,
}

fn every_interface() -> Ipv4Addr {
    Ipv4Addr::UNSPECIFIED
}

fn default_port() -> u16 {
    remote::DEFAULT_PORT
}

#[derive(Deserialize)]
struct Presence {
    name: Option<String>,
    addresses: Option<Vec<Ipv4Addr>>,
}

#[derive(Deserialize)]
struct SettingsEdit {
    enabled: Option<bool>,
    name: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    Command(Command),
    Play(PlayRequest),
    ShowPairing(PairingPrompt),
    HidePairing { pairing_id: String },
    JoinUser(JoinedUser),
    UseUser(UseUser),
}

struct Wakeup {
    callback: unsafe extern "C" fn(*mut c_void),
    ctx: *mut c_void,
}

// SAFETY: the caller of `okp_remote_set_wakeup` guarantees that `ctx` may be
// used from another thread for as long as the wakeup is installed.
unsafe impl Send for Wakeup {}

/// What the shell published last, and the events it has not drained yet.
struct Shell {
    player: Mutex<PlayerInfo>,
    addresses: Mutex<Vec<Ipv4Addr>>,
    state: Mutex<HostState>,
    jellyfin: Mutex<Weak<Mutex<Jellyfin>>>,
    cookies: Mutex<Option<Vec<WebCookie>>>,
    private: AtomicBool,
    events: Mutex<Vec<Event>>,
    wakeup: Mutex<Option<Wakeup>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shell {
    /// Holds the wakeup lock during the call: a replaced wakeup is then not
    /// running any more when `okp_remote_set_wakeup` returns.
    fn wake(&self) {
        if let Some(wakeup) = &*lock(&self.wakeup) {
            unsafe { (wakeup.callback)(wakeup.ctx) };
        }
    }
}

/// One run of the server. Requests that outlive it reach nobody.
struct Host {
    shell: Arc<Shell>,
    features: HostFeatures,
    stopped: AtomicBool,
}

impl Host {
    fn send(&self, event: Event) {
        let first = {
            let mut events = lock(&self.shell.events);
            if self.stopped.load(Ordering::Acquire) {
                return;
            }
            events.push(event);
            events.len() == 1
        };
        if first {
            self.shell.wake();
        }
    }
}

impl RemoteHost for Host {
    fn player(&self) -> PlayerInfo {
        lock(&self.shell.player).clone()
    }

    fn addresses(&self) -> Vec<Ipv4Addr> {
        lock(&self.shell.addresses).clone()
    }

    fn private_session(&self) -> bool {
        self.shell.private.load(Ordering::Acquire)
    }

    fn state(&self) -> HostState {
        lock(&self.shell.state).clone()
    }

    fn command(&self, command: Command) {
        self.send(Event::Command(command));
    }

    fn play(&self, request: PlayRequest) {
        self.send(Event::Play(request));
    }

    fn show_pairing(&self, prompt: PairingPrompt) {
        self.send(Event::ShowPairing(prompt));
    }

    fn hide_pairing(&self, pairing_id: &str) {
        self.send(Event::HidePairing {
            pairing_id: pairing_id.to_owned(),
        });
    }

    fn jellyfin(&self) -> Option<Arc<Mutex<Jellyfin>>> {
        lock(&self.shell.jellyfin).upgrade()
    }

    fn youtube_account(&self) -> YoutubeAccount {
        if self.private_session() {
            return YoutubeAccount::Private;
        }
        lock(&self.shell.cookies)
            .clone()
            .map_or(YoutubeAccount::SignedOut, YoutubeAccount::Cookies)
    }

    fn join_user(&self, user: JoinedUser) {
        self.send(Event::JoinUser(user));
    }

    fn use_user(&self, wanted: UseUser) {
        self.send(Event::UseUser(wanted));
    }

    fn features(&self) -> HostFeatures {
        self.features
    }
}

struct Running {
    server: RemoteServer,
    host: Arc<Host>,
}

/// Opaque handle. Create with [`okp_remote_new`], release with [`okp_remote_free`].
pub struct OkpRemote {
    config: Config,
    shell: Arc<Shell>,
    /// Opened once and kept: its lock tells other processes who serves phones.
    profile: Mutex<Option<Arc<RemoteProfile>>>,
    running: Mutex<Option<Running>>,
}

impl OkpRemote {
    fn new(config: Config) -> Self {
        let player = PlayerInfo {
            name: config.name.clone(),
            platform: config.platform.clone(),
            version: config.version.clone(),
        };
        Self {
            config,
            shell: Arc::new(Shell {
                player: Mutex::new(player),
                addresses: Mutex::default(),
                state: Mutex::default(),
                jellyfin: Mutex::default(),
                cookies: Mutex::default(),
                private: AtomicBool::new(false),
                events: Mutex::default(),
                wakeup: Mutex::default(),
            }),
            profile: Mutex::default(),
            running: Mutex::default(),
        }
    }

    fn profile(&self) -> Result<Arc<RemoteProfile>, String> {
        let mut profile = lock(&self.profile);
        if let Some(profile) = &*profile {
            return Ok(Arc::clone(profile));
        }
        let opened = RemoteProfile::open(&self.config.directory)
            .map(Arc::new)
            .map_err(|error| error.to_string())?;
        *profile = Some(Arc::clone(&opened));
        Ok(opened)
    }

    fn start(&self) -> Result<(), String> {
        let mut running = lock(&self.running);
        if running.is_some() {
            return Ok(());
        }
        let profile = self.profile()?;
        let host = Arc::new(Host {
            shell: Arc::clone(&self.shell),
            features: self.config.features,
            stopped: AtomicBool::new(false),
        });
        let server = RemoteServer::start(
            Arc::clone(&host) as Arc<dyn RemoteHost>,
            profile,
            RemoteOptions {
                address: self.config.address,
                port: self.config.port,
                ..RemoteOptions::default()
            },
        )
        .map_err(|error| format!("Could not listen on the network: {error}"))?;
        *running = Some(Running { server, host });
        Ok(())
    }

    fn stop(&self) {
        let Some(mut running) = lock(&self.running).take() else {
            return;
        };
        {
            let mut events = lock(&self.shell.events);
            running.host.stopped.store(true, Ordering::Release);
            events.clear();
        }
        running.server.close();
        // A request that still waits for a media server ends on its own
        // thread, never on the caller's.
        std::thread::spawn(move || drop(running));
    }

    fn status(&self) -> String {
        let port = lock(&self.running)
            .as_ref()
            .map(|running| running.server.port());
        let player = lock(&self.profile)
            .as_ref()
            .map(|profile| profile.player_id());
        let addresses: Vec<_> = lock(&self.shell.addresses)
            .iter()
            .filter(|address| remote::address_kind(**address).is_some())
            .map(Ipv4Addr::to_string)
            .collect();
        json!({
            "port": port,
            "addresses": addresses,
            "service": player.as_deref().map(|id| json!({
                "type": remote::SERVICE_TYPE,
                "txt": remote::service_txt(id, &self.config.platform),
            })),
        })
        .to_string()
    }
}

/// Prepare remote control from a config document: `directory` (this profile's
/// own, created on the first start), `name`, `platform`, `version`, and
/// optionally `address` (every IPv4 interface by default) and `port` (if it is
/// taken the system picks a free one) and `features` (`youtube`, `volume`,
/// `fullscreen`, each true unless it says false, and `tracks`, `users`, `skip_intro` and
/// `episodes`, which are false). Nothing listens and nothing is written until [`okp_remote_start`]. Null when the document is refused.
///
/// # Safety
/// `config_json` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_new(config_json: *const c_char) -> *mut OkpRemote {
    unsafe { decode(config_json) }.map_or(ptr::null_mut(), |config| {
        Box::into_raw(Box::new(OkpRemote::new(config)))
    })
}

/// Stop listening, remove the wakeup and release the handle. When this
/// returns, the wakeup is not running and will not be called again. Must not
/// be called concurrently with any other call on the same handle.
///
/// # Safety
/// `remote` must be null or a pointer returned by [`okp_remote_new`] that has
/// not been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_free(remote: *mut OkpRemote) {
    if !remote.is_null() {
        let remote = unsafe { Box::from_raw(remote) };
        remote.stop();
        *lock(&remote.shell.wakeup) = None;
    }
}

/// Start listening. Publish the state first, because a phone may ask at once.
/// Does nothing while it already listens. On failure returns false and, when
/// `error_buffer` is non-null and `error_capacity` nonzero, copies one
/// nul-terminated sentence for the user into it.
///
/// # Safety
/// `remote` must be null or live. `error_buffer`, when non-null, must identify
/// writable storage of at least `error_capacity` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_start(
    remote: *const OkpRemote,
    error_buffer: *mut c_char,
    error_capacity: usize,
) -> bool {
    let result = match unsafe { remote.as_ref() } {
        Some(remote) => remote.start(),
        None => Err("Remote control is unavailable.".to_owned()),
    };
    match result {
        Ok(()) => true,
        Err(message) => {
            unsafe { copy_text(&message, error_buffer, error_capacity) };
            false
        }
    }
}

/// Stop listening and cut every connection. Events that were not drained are
/// void, so the shell also closes a pairing code it still shows.
///
/// # Safety
/// `remote` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_stop(remote: *const OkpRemote) {
    if let Some(remote) = unsafe { remote.as_ref() } {
        remote.stop();
    }
}

/// `port` (null while stopped), the `addresses` a phone may use, and `service`
/// with the DNS-SD `type` and `txt` entries to advertise (null before the first
/// start). Free the document with `okp_string_free`. Null for a null handle.
///
/// # Safety
/// `remote` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_status(remote: *const OkpRemote) -> *mut c_char {
    unsafe { remote.as_ref() }.map_or(ptr::null_mut(), |remote| owned(remote.status()))
}

/// Replace the `HostState` document the phones see. False when it is refused;
/// the previous state then stays.
///
/// # Safety
/// `remote` must be null or live. `state_json` must be null or a valid
/// nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_publish(
    remote: *const OkpRemote,
    state_json: *const c_char,
) -> bool {
    let (Some(remote), Some(state)) = (unsafe { remote.as_ref() }, unsafe { decode(state_json) })
    else {
        return false;
    };
    *lock(&remote.shell.state) = state;
    true
}

/// Change the player's `name`, this machine's IPv4 `addresses`, or both.
///
/// # Safety
/// `remote` must be null or live. `presence_json` must be null or a valid
/// nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_set_presence(
    remote: *const OkpRemote,
    presence_json: *const c_char,
) -> bool {
    let (Some(remote), Some(presence)) = (unsafe { remote.as_ref() }, unsafe {
        decode::<Presence>(presence_json)
    }) else {
        return false;
    };
    if let Some(name) = presence.name {
        lock(&remote.shell.player).name = name;
    }
    if let Some(addresses) = presence.addresses {
        *lock(&remote.shell.addresses) = addresses;
    }
    true
}

/// While `private_session` is true every request is dropped, also one that is
/// being answered. It takes effect before this returns; stop the server next.
///
/// # Safety
/// `remote` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_set_private(remote: *const OkpRemote, private_session: bool) {
    if let Some(remote) = unsafe { remote.as_ref() } {
        remote
            .shell
            .private
            .store(private_session, Ordering::Release);
    }
}

/// Let phones browse with the library's own `client`. A freed client is not
/// kept alive. A null `client` removes the previous one.
///
/// # Safety
/// `remote` and `client` must each be null or live. May overlap
/// `okp_jellyfin_request`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_set_jellyfin(
    remote: *const OkpRemote,
    client: *const OkpJellyfin,
) {
    if let Some(remote) = unsafe { remote.as_ref() } {
        *lock(&remote.shell.jellyfin) = unsafe { client.as_ref() }
            .map(|client| Arc::downgrade(&client.client))
            .unwrap_or_default();
    }
}

/// The cookies of the shell's YouTube sign-in as a list of `WebCookie`
/// documents. Null signs out, and so does a document that is refused.
///
/// # Safety
/// `remote` must be null or live. `cookies_json` must be null or a valid
/// nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_set_youtube_cookies(
    remote: *const OkpRemote,
    cookies_json: *const c_char,
) {
    if let Some(remote) = unsafe { remote.as_ref() } {
        *lock(&remote.shell.cookies) = unsafe { decode(cookies_json) };
    }
}

/// The user closed the code on the player.
///
/// # Safety
/// `remote` must be null or live. `pairing_id` must be null or a valid
/// nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_cancel_pairing(
    remote: *const OkpRemote,
    pairing_id: *const c_char,
) {
    if let (Some(remote), Some(id)) = (unsafe { remote.as_ref() }, unsafe { utf8(pairing_id) })
        && let Some(running) = &*lock(&remote.running)
    {
        running.server.cancel_pairing(id);
    }
}

/// The paired phones in the order they were paired, also while stopped: a list
/// with `id`, `name`, `created` and `last_seen` in Unix seconds. Asking creates
/// nothing. Free it with `okp_string_free`. Null for a null handle.
///
/// # Safety
/// `remote` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_phones(remote: *const OkpRemote) -> *mut c_char {
    let Some(remote) = (unsafe { remote.as_ref() }) else {
        return ptr::null_mut();
    };
    let known = lock(&remote.profile).is_some() || RemoteProfile::exists(&remote.config.directory);
    let phones = known
        .then(|| remote.profile().ok())
        .flatten()
        .map(|profile| profile.phones())
        .unwrap_or_default();
    owned(json!(phones).to_string())
}

/// Take a phone's access away at once. Returns null when it is done, or one
/// sentence for the user to free with `okp_string_free`.
///
/// # Safety
/// `remote` must be null or live. `phone_id` must be null or a valid
/// nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_remove_phone(
    remote: *const OkpRemote,
    phone_id: *const c_char,
) -> *mut c_char {
    let (Some(remote), Some(id)) = (unsafe { remote.as_ref() }, unsafe { utf8(phone_id) }) else {
        return owned("Remote control is unavailable.".to_owned());
    };
    let removed = remote.profile().and_then(|profile| {
        profile
            .remove(id)
            .map_err(|error| format!("Could not save the list of phones: {error}"))
    });
    removed.map_or_else(owned, |_| ptr::null_mut())
}

/// Install (or, with a null `callback`, remove) the wakeup. It is called from
/// a server thread, or from this call when events already wait, once until
/// [`okp_remote_drain_events`] has taken them. When this returns, a replaced
/// wakeup is not running and will not be called again. The wakeup must only
/// schedule a drain: it must not call any `okp_remote_*` function itself.
///
/// # Safety
/// `remote` must be null or live. `ctx` must stay valid for use from another
/// thread until the wakeup is replaced or the handle is freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_set_wakeup(
    remote: *const OkpRemote,
    callback: OkpRemoteWakeup,
    ctx: *mut c_void,
) {
    let Some(remote) = (unsafe { remote.as_ref() }) else {
        return;
    };
    *lock(&remote.shell.wakeup) = callback.map(|callback| Wakeup { callback, ctx });
    let waiting = !lock(&remote.shell.events).is_empty();
    if waiting {
        remote.shell.wake();
    }
}

/// Take every queued event in order, as a list of `{"command":{...}}`,
/// `{"play":{...}}`, `{"show_pairing":{...}}` and
/// `{"hide_pairing":{"pairing_id":"..."}}`. Free it with `okp_string_free`.
/// Never returns null.
///
/// # Safety
/// `remote` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_drain_events(remote: *const OkpRemote) -> *mut c_char {
    let events = unsafe { remote.as_ref() }
        .map(|remote| std::mem::take(&mut *lock(&remote.shell.events)))
        .unwrap_or_default();
    owned(json!(events).to_string())
}

/// The settings documents by path, as of the first look at each. Only so can a file that was
/// damaged at the start be told from one that is damaged later, when the session still has
/// what was in it: the first is copied and replaced, the second stays.
static SETTINGS: Mutex<BTreeMap<PathBuf, SettingsStore>> = Mutex::new(BTreeMap::new());

fn with_settings<T>(path: &str, act: impl FnOnce(&mut SettingsStore) -> T) -> T {
    let mut documents = lock(&SETTINGS);
    let store = documents
        .entry(PathBuf::from(path))
        .or_insert_with_key(|path| SettingsStore::open_at(path.clone()));
    // Others write this file too. When it cannot be read, what was read last holds.
    let _ = store.refresh();
    act(store)
}

/// `enabled` and `name` (null for the computer's own) of the shared settings
/// document at `settings_path`. Free it with `okp_string_free`. Null for a
/// path that cannot be read as text.
///
/// # Safety
/// `settings_path` must be null or a valid nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_settings(settings_path: *const c_char) -> *mut c_char {
    let Some(path) = (unsafe { utf8(settings_path) }) else {
        return ptr::null_mut();
    };
    with_settings(path, |store| {
        owned(
            json!({
                "enabled": store.remote_control_enabled(),
                "name": store.remote_control_name(),
            })
            .to_string(),
        )
    })
}

/// Save `enabled`, `name` or both to the shared settings document and leave
/// everything else in it alone. An empty name goes back to the computer's own.
/// Call it from the thread that dispatches the session's settings commands:
/// both rewrite the same file. Returns null when it is saved, or one sentence
/// for the user to free with `okp_string_free`.
///
/// # Safety
/// Both arguments must be null or valid nul-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_remote_edit_settings(
    settings_path: *const c_char,
    edit_json: *const c_char,
) -> *mut c_char {
    let (Some(path), Some(edit)) = (unsafe { utf8(settings_path) }, unsafe {
        decode::<SettingsEdit>(edit_json)
    }) else {
        return owned("Could not save the remote control settings.".to_owned());
    };
    let saved = with_settings(path, |store| {
        let path = store.path_for_edit();
        SettingsStore::edit_remote_control_at(path, edit.enabled, edit.name.as_deref())
            .map(|(updated, _)| store.adopt(updated))
    });
    saved.map_or_else(
        |error| {
            owned(format!(
                "Could not save the remote control settings: {error}"
            ))
        },
        |()| ptr::null_mut(),
    )
}

/// # Safety
/// `text` must be null or a valid nul-terminated string.
unsafe fn utf8<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(text) }.to_str().ok()
}

/// # Safety
/// `text` must be null or a valid nul-terminated string.
unsafe fn decode<T: for<'a> Deserialize<'a>>(text: *const c_char) -> Option<T> {
    serde_json::from_str(unsafe { utf8(text) }?).ok()
}

fn owned(text: String) -> *mut c_char {
    CString::new(text.replace('\0', "")).map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests;
