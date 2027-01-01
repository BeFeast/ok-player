//! Stateful bridge for shells that deliver subtitle observations as events.

use okp_core::jellyfin::{
    OpenSubtitleEdition, Playing, SubtitleAction, SubtitleChoices, SubtitleEdition, SubtitleFilm,
    SubtitleListing, SubtitleLoads, SubtitleMemory, SubtitleOrigin, SubtitlePlayback,
    SubtitleRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::{CStr, CString, c_char};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub struct OkpJellyfinSubtitleMemory {
    state: Mutex<MemoryState>,
    store: SubtitleChoices,
    opening: Mutex<Option<StorageOpening>>,
}

struct StorageOpening {
    opening: u64,
    film: String,
    cancelled: Arc<AtomicBool>,
    lease: Option<Arc<OpenSubtitleEdition>>,
}

impl Drop for StorageOpening {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

struct MemoryState {
    memory: SubtitleMemory,
    last: Option<Playing>,
    declined: Vec<BridgeAction>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum BridgeAction {
    Select { id: Option<i64> },
    Restore { id: Option<i64> },
    Second { id: Option<i64> },
    Delay { seconds: f64 },
}

impl From<SubtitleAction> for BridgeAction {
    fn from(action: SubtitleAction) -> Self {
        match action {
            SubtitleAction::Select(id) => Self::Select { id },
            SubtitleAction::Restore(id) => Self::Restore { id },
            SubtitleAction::Second(id) => Self::Second { id },
            SubtitleAction::Delay(seconds) => Self::Delay { seconds },
        }
    }
}

impl BridgeAction {
    fn slot(&self) -> u8 {
        match self {
            Self::Select { .. } | Self::Restore { .. } => 0,
            Self::Second { .. } => 1,
            Self::Delay { .. } => 2,
        }
    }

    fn still_fits(&self, before: &Playing, now: &Playing) -> bool {
        let (id, other) = match self {
            Self::Select { id } | Self::Restore { id } => (*id, now.other),
            Self::Second { id } => (*id, now.selected),
            Self::Delay { .. } => return true,
        };
        id.is_none_or(|id| {
            Some(id) != other
                && now
                    .tracks
                    .iter()
                    .any(|track| track.id == id && before.tracks.contains(track))
        })
    }
}

#[derive(Deserialize)]
struct Observation {
    playback: SubtitlePlayback,
    film: SubtitleFilm,
    loads: SubtitleLoads,
    served: Vec<(i32, String)>,
    waiting: Vec<i32>,
    #[serde(default)]
    stored_pending: bool,
    failed: Vec<i32>,
    listing: Option<Value>,
}

impl Observation {
    fn playing(self) -> (u64, Playing) {
        let engine = self.playback;
        (
            engine.run,
            Playing {
                location: engine.location,
                opening: engine.opening,
                again: engine.again,
                tracks: engine.tracks,
                selected: engine.selected,
                other: engine.other,
                served: self.served,
                waiting: self.waiting,
                stored_pending: self.stored_pending,
                listing: self.listing.as_ref().map(SubtitleListing::from_reply),
                loads: self.loads,
                failed: self.failed,
                carried: engine.carried,
                carried_second: engine.carried_second.then_some(engine.carried_second_id),
                delay: engine.delay,
                asked_delay: engine.asked_delay,
                film: if engine.private_session {
                    SubtitleFilm::Nobody
                } else {
                    self.film
                },
                preferred: engine.preferred,
            },
        )
    }
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request {
    Observe {
        now: Observation,
        request: Option<SubtitleRequest>,
        #[serde(default)]
        timed: bool,
    },
    Settle {
        now: Option<Observation>,
    },
    AskedAway {
        location: String,
        opening: u64,
        again: bool,
        private_session: bool,
        request: SubtitleRequest,
    },
    Declined {
        action: BridgeAction,
    },
    Follow {
        location: String,
    },
    Clear,
    ReconcileStored {
        private_session: bool,
    },
    OpenStored {
        film: SubtitleEdition,
        opening: u64,
        private_session: bool,
    },
    StoreExternal {
        opening: u64,
        path: PathBuf,
        origin: SubtitleOrigin,
        language: String,
        private_session: bool,
    },
    CloseStored {
        opening: u64,
    },
    RemoveStored {
        account: String,
        item: Option<String>,
    },
    Choice {
        key: String,
    },
    FilmKey {
        account: String,
        item: String,
        edition: String,
    },
}

impl OkpJellyfinSubtitleMemory {
    fn request(&self, request: Request) -> Value {
        match request {
            Request::OpenStored {
                film,
                opening,
                private_session,
            } => {
                let cancelled = Arc::new(AtomicBool::new(false));
                {
                    let mut active = self.opening.lock().unwrap();
                    *active = (!private_session).then(|| StorageOpening {
                        opening,
                        film: film.key(),
                        cancelled: cancelled.clone(),
                        lease: None,
                    });
                }
                let current = || !private_session && !cancelled.load(Ordering::Acquire);
                match self.store.open_subtitle_edition_while(&film, current) {
                    Ok(Some((open, files))) => {
                        let mut active = self.opening.lock().unwrap();
                        if let Some(active) = active
                            .as_mut()
                            .filter(|active| Arc::ptr_eq(&active.cancelled, &cancelled))
                        {
                            active.lease = Some(Arc::new(open));
                            json!({"files": files})
                        } else {
                            json!({"files": []})
                        }
                    }
                    Ok(None) => json!({"files": []}),
                    Err(error) => json!({"error": error.to_string()}),
                }
            }
            Request::StoreExternal {
                opening,
                path,
                origin,
                language,
                private_session,
            } => {
                let active = self
                    .opening
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|active| active.opening == opening && !private_session)
                    .and_then(|active| {
                        Some((active.lease.as_ref()?.clone(), active.cancelled.clone()))
                    });
                let Some((open, cancelled)) = active else {
                    return json!({"file": null});
                };
                match self
                    .store
                    .store_subtitle_while(&open, &path, origin, &language, || {
                        !cancelled.load(Ordering::Acquire)
                    }) {
                    Ok(file) => json!({"file": file}),
                    Err(error) => json!({"error": error.to_string()}),
                }
            }
            Request::CloseStored { opening } => {
                let mut active = self.opening.lock().unwrap();
                if active
                    .as_ref()
                    .is_some_and(|active| active.opening == opening)
                {
                    *active = None;
                }
                json!(true)
            }
            Request::RemoveStored { account, item } => {
                match self
                    .store
                    .remove_subtitle_editions_soon(&account, item.as_deref())
                {
                    Ok(()) => json!(true),
                    Err(error) => json!({"error": error.to_string()}),
                }
            }
            Request::ReconcileStored { private_session } => {
                match self.store.reconcile_stored_subtitles(private_session) {
                    Ok(()) => json!(true),
                    Err(error) => json!({"error": error.to_string()}),
                }
            }
            request => {
                match &request {
                    Request::Observe { now, .. } => {
                        let mut active = self.opening.lock().unwrap();
                        if active.as_ref().is_some_and(|active| {
                            now.playback.private_session
                                || now.playback.opening != active.opening
                                || matches!(&now.film, SubtitleFilm::Known(key) if *key != active.film)
                        }) {
                            *active = None;
                        }
                    }
                    Request::Clear => *self.opening.lock().unwrap() = None,
                    _ => {}
                }
                self.state.lock().unwrap().request(request)
            }
        }
    }
}

impl MemoryState {
    fn request(&mut self, request: Request) -> Value {
        let memory = &mut self.memory;
        match request {
            Request::Observe {
                now,
                request,
                timed,
            } => {
                let (run, now) = now.playing();
                memory.enters_run(run, &now);
                let still_current = self.last.as_ref().filter(|last| {
                    last.location == now.location
                        && last.opening == now.opening
                        && last.film == now.film
                });
                let retry = std::mem::take(&mut self.declined);
                let allows_retry = request.is_none();
                let actions = match request {
                    Some(request) => memory.asked_event(request, &now),
                    None if timed => memory.observe(&now),
                    None => memory.observe_event(&now),
                };
                let actions: Vec<_> = actions.into_iter().map(BridgeAction::from).collect();
                let mut commands: Vec<_> = actions.iter().map(|action| json!(action)).collect();
                if let Some(before) = still_current.filter(|_| allows_retry) {
                    commands.extend(
                        retry
                            .into_iter()
                            .filter(|action| {
                                actions.iter().all(|next| next.slot() != action.slot())
                                    && action.still_fits(before, &now)
                            })
                            .map(|action| {
                                let mut action = json!(action);
                                action["retry"] = json!(true);
                                action
                            }),
                    );
                }
                self.last = Some(now);
                json!({"actions": commands, "delay_pending": memory.delay_pending(), "waits": memory.waits()})
            }
            Request::Settle { now } => {
                if memory.waits() {
                    memory.settle(now.map(|now| now.playing().1).as_ref());
                }
                json!(true)
            }
            Request::Follow { location } => {
                memory.follow(&location);
                json!(true)
            }
            Request::AskedAway {
                location,
                opening,
                again,
                private_session,
                request,
            } => {
                if let Some(last) = self
                    .last
                    .as_mut()
                    .filter(|last| last.location == location && (again || last.opening == opening))
                {
                    if private_session {
                        last.film = SubtitleFilm::Nobody;
                    }
                    memory.asked_away(&request, last);
                }
                json!(memory.waits())
            }
            Request::Declined { action } => {
                self.declined
                    .retain(|before| before.slot() != action.slot());
                self.declined.push(action);
                json!(true)
            }
            Request::Clear => {
                self.declined.clear();
                json!(memory.clear_now().is_ok())
            }
            Request::ReconcileStored { .. }
            | Request::OpenStored { .. }
            | Request::StoreExternal { .. }
            | Request::CloseStored { .. }
            | Request::RemoveStored { .. } => unreachable!("storage requests bypass playback"),
            Request::Choice { key } => memory
                .remembered(&SubtitleFilm::Known(key))
                .map_or(Value::Null, |choice| choice.to_json()),
            Request::FilmKey {
                account,
                item,
                edition,
            } => match SubtitleFilm::of(&account, &item, &edition) {
                SubtitleFilm::Known(key) => json!(key),
                _ => Value::Null,
            },
        }
    }
}

/// Create a memory handle. A null path keeps choices in memory only. With `legacy`, read
/// the old macOS file as the seed for a separate store protected from the old writer.
///
/// # Safety
/// A non-null `path` must be a valid NUL-terminated UTF-8 string for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_subtitle_memory_new(
    path: *const c_char,
    legacy: bool,
) -> *mut OkpJellyfinSubtitleMemory {
    let mut choices = if path.is_null() {
        SubtitleChoices::default()
    } else {
        let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
            return ptr::null_mut();
        };
        let path = PathBuf::from(path);
        if legacy {
            SubtitleChoices::isolated_from_legacy(path)
        } else {
            SubtitleChoices::at(path)
        }
    };
    let store = choices.storage_handle();
    choices.avoid_waiting_for_index();
    Box::into_raw(Box::new(OkpJellyfinSubtitleMemory {
        state: Mutex::new(MemoryState {
            memory: SubtitleMemory::new(choices),
            last: None,
            declined: Vec::new(),
        }),
        store,
        opening: Mutex::new(None),
    }))
}

/// Release the memory handle.
///
/// # Safety
/// A non-null handle must be live and no other call may be using it. Free it only once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_subtitle_memory_free(handle: *mut OkpJellyfinSubtitleMemory) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle) });
    }
}

/// Return an owned JSON response. Null means the request could not be decoded. Release any
/// returned string with `okp_string_free`.
///
/// `open_stored` and `store_external` wait for disk I/O. Call them off the main
/// thread. They release the opening mutex before waiting and never take the
/// playback mutex. `observe` can run concurrently on the same handle.
///
/// # Safety
/// `handle` must be null or remain live until all calls complete. `request` must be null
/// or a valid NUL-terminated string for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_jellyfin_subtitle_memory_request(
    handle: *mut OkpJellyfinSubtitleMemory,
    request: *const c_char,
) -> *mut c_char {
    let Some(handle) = (unsafe { handle.as_ref() }) else {
        return ptr::null_mut();
    };
    if request.is_null() {
        return ptr::null_mut();
    }
    let Ok(request) = serde_json::from_slice(unsafe { CStr::from_ptr(request) }.to_bytes()) else {
        return ptr::null_mut();
    };
    CString::new(handle.request(request).to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Memory(*mut OkpJellyfinSubtitleMemory);

    impl Drop for Memory {
        fn drop(&mut self) {
            unsafe { okp_jellyfin_subtitle_memory_free(self.0) };
        }
    }

    impl Memory {
        fn ask(&self, request: &Value) -> Value {
            let request = CString::new(request.to_string()).unwrap();
            unsafe {
                let reply = okp_jellyfin_subtitle_memory_request(self.0, request.as_ptr());
                assert!(!reply.is_null());
                let value = serde_json::from_slice(CStr::from_ptr(reply).to_bytes());
                crate::okp_string_free(reply);
                value.unwrap()
            }
        }
    }

    #[test]
    fn the_shell_can_reopen_stored_subtitles_and_cannot_write_for_an_old_or_private_opening() {
        let folder = tempfile::tempdir().unwrap();
        let index = CString::new(folder.path().join("index.json").to_str().unwrap()).unwrap();
        let source = folder.path().join("found.srt");
        std::fs::write(&source, "found subtitle").unwrap();
        let memory = Memory(unsafe { okp_jellyfin_subtitle_memory_new(index.as_ptr(), false) });
        let open = |opening, private_session| {
            json!({
                "operation": "open_stored", "film": {"account":"a", "item":"i", "edition":"e"},
                "opening": opening, "private_session": private_session,
            })
        };
        let store = |opening, private_session| {
            json!({
                "operation":"store_external", "opening":opening, "path":source,
                "private_session":private_session, "origin":"found", "language":"eng",
            })
        };
        assert_eq!(memory.ask(&open(1, false))["files"], json!([]));
        assert!(memory.ask(&store(0, false))["file"].is_null());
        assert!(memory.ask(&store(1, true))["file"].is_null());
        let saved = memory.ask(&store(1, false))["file"].clone();
        assert_eq!(saved["label"], "English · Found");
        assert_eq!(memory.ask(&open(2, true))["files"], json!([]));
        assert!(memory.ask(&store(1, false))["file"].is_null());
        assert_eq!(memory.ask(&open(3, false))["files"], json!([saved]));
        assert_eq!(
            memory.ask(&json!({"operation":"remove_stored","account":"a","item":"i"})),
            true
        );
        assert!(memory.ask(&store(3, false))["file"].is_null());
        assert_eq!(memory.ask(&open(4, false))["files"], json!([]));
    }

    fn observe() -> Value {
        json!({
            "operation": "observe",
            "now": {
                "playback": {
                    "location": "okpjellyfin://fixture/movie.mkv", "opening": 1, "again": false, "active": true,
                    "run": 1, "private_session": false, "tracks": [], "selected": null, "other": null,
                    "carried": false, "carried_second": false, "carried_second_id": null,
                    "delay": 0.0, "asked_delay": 0.0, "preferred": "ru,rus",
                },
                "film": {"known": "film"}, "loads": "yes",
                "served": [], "waiting": [], "failed": [],
                "listing": {"tracks":[{"index":7,"language":"rus"}]},
            }
        })
    }

    #[test]
    fn observe_on_the_same_handle_does_not_wait_for_a_storage_operation() {
        let folder = tempfile::tempdir().unwrap();
        let index_path = folder.path().join("index.json");
        let index = CString::new(index_path.to_str().unwrap()).unwrap();
        let memory = Memory(unsafe { okp_jellyfin_subtitle_memory_new(index.as_ptr(), false) });
        let locked = std::fs::File::create(index_path.with_extension("json.lock")).unwrap();
        locked.try_lock().unwrap();
        let request = CString::new(
            json!({
                "operation":"open_stored", "opening":1, "private_session":false,
                "film":{"account":"a", "item":"i", "edition":"e"},
            })
            .to_string(),
        )
        .unwrap();

        std::thread::scope(|threads| {
            // Keep Memory alive on this stack while the other thread calls the shared handle.
            let address = memory.0.expose_provenance();
            let work = threads.spawn(move || unsafe {
                let reply = okp_jellyfin_subtitle_memory_request(
                    std::ptr::with_exposed_provenance_mut(address),
                    request.as_ptr(),
                );
                assert!(!reply.is_null());
                crate::okp_string_free(reply);
            });
            let handle = unsafe { &*memory.0 };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while handle.opening.lock().unwrap().is_none() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the worker never opened"
                );
                std::thread::yield_now();
            }
            // The same film goes on: nothing but the store itself can end the call.
            let mut wire = observe();
            wire["now"]["film"] = json!({"known": memory.ask(&json!({
                "operation":"film_key", "account":"a", "item":"i", "edition":"e",
            }))});
            assert!(memory.ask(&wire)["actions"].is_array());
            assert!(
                !work.is_finished(),
                "observation waited for the storage call"
            );
            assert!(handle.opening.lock().unwrap().is_some());
            // A private session ends the call, and the store is still busy.
            wire["now"]["playback"]["private_session"] = json!(true);
            assert!(memory.ask(&wire)["actions"].is_array());
            assert!(handle.opening.lock().unwrap().is_none());
            work.join().unwrap();
            drop(locked);
        });
    }

    #[test]
    fn the_bridge_selects_an_unselected_server_file_and_confirms_a_viewer_pick() {
        let memory = Memory(unsafe { okp_jellyfin_subtitle_memory_new(ptr::null(), false) });
        let mut wire = observe();
        assert_eq!(memory.ask(&wire)["actions"], json!([]));
        wire["now"]["served"] = json!([[7, "/movie.rus.srt"]]);
        assert_eq!(
            memory.ask(&wire)["actions"],
            json!([]),
            "the engine still has to load it"
        );
        wire["now"]["playback"]["tracks"] = json!([
            {"id": 4, "language": "rus", "rank": 0, "file": "/movie.rus.srt"}
        ]);
        assert_eq!(
            memory.ask(&wire)["actions"],
            json!([{"kind":"select","id":4}])
        );
        memory.ask(&json!({"operation":"declined","action":{"kind":"select","id":4}}));
        assert_eq!(
            memory.ask(&wire)["actions"],
            json!([{"kind":"select","id":4,"retry":true}])
        );
        assert_eq!(memory.ask(&wire)["actions"], json!([]));
        wire["request"] = json!({"track": 4});
        assert_eq!(memory.ask(&wire)["waits"], true);
        let choice = json!({"operation":"choice","key":"film"});
        assert!(
            memory.ask(&choice).is_null(),
            "the viewer's request has not been confirmed"
        );
        wire.as_object_mut().unwrap().remove("request");
        wire["now"]["playback"]["selected"] = json!(4);
        memory.ask(&wire);
        assert_eq!(
            memory.ask(&choice)["pick"],
            json!({"sidecar":{"index":7,"language":"rus"}})
        );
    }

    #[test]
    fn the_delay_timer_can_persist_a_paused_film_without_new_events() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("choices.json");
        let path = CString::new(file.to_str().unwrap()).unwrap();
        let memory = Memory(unsafe { okp_jellyfin_subtitle_memory_new(path.as_ptr(), false) });
        let mut wire = observe();
        wire["now"]["playback"]["delay"] = json!(-2.0);
        wire["now"]["playback"]["asked_delay"] = json!(-2.0);
        wire["request"] = json!("delay");
        assert_eq!(memory.ask(&wire)["delay_pending"], true);
        wire.as_object_mut().unwrap().remove("request");
        for _ in 0..5 {
            memory.ask(&wire);
        }
        assert!(!file.exists());
        wire["timed"] = json!(true);
        for _ in 0..3 {
            memory.ask(&wire);
        }
        assert_eq!(
            memory.ask(&json!({"operation":"choice","key":"film"}))["delay"],
            -2.0
        );
        assert_eq!(memory.ask(&json!({"operation":"clear"})), true);
        assert!(!file.exists());
    }

    #[test]
    fn a_step_along_the_queue_takes_over_the_language_or_off_and_never_the_delay() {
        for first in [Some(4), None] {
            let memory = Memory(unsafe { okp_jellyfin_subtitle_memory_new(ptr::null(), false) });
            let mut wire = observe();
            wire["now"]["listing"]["tracks"] = json!([
                {"index":4,"language":"heb"}, {"index":7,"language":"rus"}
            ]);
            wire["now"]["served"] = json!([[4, "/first.heb.srt"]]);
            wire["now"]["playback"]["tracks"] = json!([
                {"id":4,"language":"heb","rank":0,"file":"/first.heb.srt"}
            ]);
            wire["now"]["playback"]["selected"] = json!(first);
            wire["request"] = json!({"track":first});
            memory.ask(&wire);
            wire["now"]["playback"]["delay"] = json!(-2.0);
            wire["now"]["playback"]["asked_delay"] = json!(-2.0);
            wire["request"] = json!("delay");
            memory.ask(&wire);
            memory.ask(&json!({"operation":"settle","now":wire["now"]}));

            wire.as_object_mut().unwrap().remove("request");
            wire["now"]["film"] = json!({"known":"next"});
            wire["now"]["playback"]["opening"] = json!(2);
            wire["now"]["playback"]["location"] = json!("okpjellyfin://next/movie.mkv");
            wire["now"]["playback"]["delay"] = json!(0.0);
            wire["now"]["playback"]["asked_delay"] = json!(0.0);
            wire["now"]["playback"]["selected"] = json!(1);
            wire["now"]["served"] = json!([[7, "/next.rus.srt"]]);
            wire["now"]["playback"]["tracks"] = json!([
                {"id":1,"language":"eng","rank":0},
                {"id":7,"language":"rus","rank":0,"file":"/next.rus.srt"}
            ]);
            let before = memory.ask(&wire);
            if first.is_none() {
                assert_eq!(before["actions"], json!([{"kind":"restore","id":null}]));
                wire["now"]["playback"]["selected"] = Value::Null;
            } else {
                assert_eq!(before["actions"], json!([]), "wait for Hebrew");
            }
            wire["now"]["served"]
                .as_array_mut()
                .unwrap()
                .push(json!([4, "/next.heb.srt"]));
            wire["now"]["playback"]["tracks"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":9,"language":"heb","rank":0,"file":"/next.heb.srt"}));
            let actions = memory.ask(&wire);
            assert_eq!(
                actions["actions"],
                if first.is_some() {
                    json!([{"kind":"select","id":9}])
                } else {
                    json!([])
                }
            );
            assert!(
                memory
                    .ask(&json!({"operation":"choice","key":"next"}))
                    .is_null()
            );

            if first.is_some() {
                wire["now"]["film"] = json!({"known":"film"});
                wire["now"]["playback"]["opening"] = json!(3);
                wire["now"]["playback"]["location"] = json!("okpjellyfin://return/movie.mkv");
                wire["now"]["playback"]["carried"] = json!(true);
                wire["now"]["playback"]["selected"] = Value::Null;
                assert_eq!(
                    memory.ask(&wire)["actions"],
                    json!([{"kind":"select","id":9}]),
                    "the film's own remembered subtitle takes precedence over carried Off"
                );
                // The delay is that of this subtitle, so it comes once the subtitle is on.
                wire["now"]["playback"]["selected"] = json!(9);
                assert_eq!(
                    memory.ask(&wire)["actions"],
                    json!([{"kind":"delay","seconds":-2.0}])
                );
                wire["now"]["playback"]["delay"] = json!(-2.0);
                wire["now"]["playback"]["asked_delay"] = json!(-2.0);
                assert_eq!(memory.ask(&wire)["actions"], json!([]));
                wire["now"]["playback"]["delay"] = json!(0.0);
                wire["now"]["playback"]["asked_delay"] = json!(0.0);
            }

            // A newly opened queue uses the language of Settings again.
            wire["now"]["film"] = json!({"known":"fresh"});
            wire["now"]["playback"]["opening"] = json!(4);
            wire["now"]["playback"]["run"] = json!(2);
            wire["now"]["playback"]["carried"] = json!(false);
            wire["now"]["playback"]["selected"] = json!(1);
            assert_eq!(
                memory.ask(&wire)["actions"],
                json!([{"kind":"select","id":7}])
            );
        }
    }

    #[test]
    fn a_server_file_added_from_get_subtitles_is_kept_after_the_engine_selects_it() {
        let memory = Memory(unsafe { okp_jellyfin_subtitle_memory_new(ptr::null(), false) });
        let mut wire = observe();
        let choice = json!({"operation":"choice","key":"film"});
        wire["now"]["served"] = json!([[7, "/chosen.rus.srt"]]);
        wire["request"] = json!({"file":"/chosen.rus.srt"});
        memory.ask(&wire);
        assert!(memory.ask(&choice).is_null());
        wire.as_object_mut().unwrap().remove("request");
        wire["now"]["playback"]["tracks"] = json!([
            {"id":14,"language":"rus","rank":0,"file":"/chosen.rus.srt"}
        ]);
        wire["now"]["playback"]["selected"] = json!(14);
        memory.ask(&wire);
        assert_eq!(
            memory.ask(&choice)["pick"],
            json!({"sidecar":{"index":7,"language":"rus"}})
        );
    }

    #[test]
    fn the_bridge_uses_the_session_wish_for_off_and_for_the_last_language() {
        use okp_core::hand_picked_tracks::{HandPickedTracks, SubtitleWish};

        let cases = [
            (Some("off"), Some("rus"), None, None),
            (Some("heb"), Some("rus"), None, Some(4)),
            (Some("heb"), Some("rus"), Some(4), None),
            (Some("rus"), None, None, Some(7)),
        ];
        for (last, settings, selected, wanted) in cases {
            let mut picks = HandPickedTracks::default();
            picks.set_wish(SubtitleWish::new(last, settings));
            let memory = Memory(unsafe { okp_jellyfin_subtitle_memory_new(ptr::null(), false) });
            let mut wire = observe();
            wire["now"]["playback"]["preferred"] = json!(picks.languages());
            wire["now"]["playback"]["selected"] = json!(selected);
            wire["now"]["listing"]["tracks"] = json!([
                {"index":4,"language":"heb"}, {"index":7,"language":"rus"}
            ]);
            wire["now"]["served"] = json!([[4, "/movie.heb.srt"], [7, "/movie.rus.srt"]]);
            wire["now"]["playback"]["tracks"] = json!([
                {"id":4,"language":"heb","rank":0,"file":"/movie.heb.srt"},
                {"id":7,"language":"rus","rank":0,"file":"/movie.rus.srt"}
            ]);
            if selected == Some(4) {
                wire["now"]["playback"]["tracks"][0]["file"] = Value::Null;
                wire["now"]["served"] = json!([[7, "/movie.rus.srt"]]);
            }
            let expected = wanted.map_or(json!([]), |id| json!([{"kind":"select","id":id}]));
            assert_eq!(
                memory.ask(&wire)["actions"],
                expected,
                "{last:?}, {settings:?}, {selected:?}"
            );
        }
    }

    #[test]
    fn an_ended_film_can_keep_a_manual_second_choice_without_an_engine_reply() {
        let memory = Memory(unsafe { okp_jellyfin_subtitle_memory_new(ptr::null(), false) });
        let mut wire = observe();
        wire["now"]["playback"]["tracks"] = json!([
            {"id": 4, "language": "rus", "rank": 0, "file": null}
        ]);
        memory.ask(&wire);
        memory.ask(&json!({
            "operation": "asked_away", "location": "okpjellyfin://fixture/movie.mkv",
            "opening": 1, "again": false, "private_session": false,
            "request": {"second": 4},
        }));
        let choice = memory.ask(&json!({"operation":"choice","key":"film"}));
        assert_eq!(
            choice["second"],
            json!({"embedded":{"id":4,"language":"rus"}})
        );
        assert!(choice["pick"].is_null());
    }
}
