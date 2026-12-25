//! What a file starts with, set while mpv has its tracks and before it selects any of them, so
//! that nothing of it is played with others first.

use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::ffi;
use crate::player::{RawReader, Track};

/// The hook's reply userdata. The one of the sidecars uses 1 and 2, and runs before this one.
pub(crate) const HOOK: u64 = 4;

/// How long a file waits for a shell that has said its choices are coming. They follow the load
/// within the same call, so this ends only the wait for a shell that failed in between.
const LIMIT: Duration = Duration::from_secs(1);

/// The options for a file with these tracks, and their values.
pub type StartChoices = dyn Fn(&[Track]) -> Vec<(&'static str, String)> + Send + Sync;

#[derive(Default)]
struct Slot {
    awaited: bool,
    choices: Option<Arc<StartChoices>>,
}

#[derive(Default)]
pub(crate) struct StartSlot {
    slot: Mutex<Slot>,
    known: Condvar,
}

impl StartSlot {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn wait_for_them(&self) {
        self.lock().awaited = true;
    }

    /// `None` leaves the ones from before.
    pub(crate) fn known(&self, choices: Option<Arc<StartChoices>>) {
        let mut slot = self.lock();
        slot.awaited = false;
        if choices.is_some() {
            slot.choices = choices;
        }
        self.known.notify_all();
    }

    fn take_when_known(&self) -> Option<Arc<StartChoices>> {
        let wait = self
            .known
            .wait_timeout_while(self.lock(), LIMIT, |slot| slot.awaited);
        let (mut slot, late) = wait.unwrap_or_else(PoisonError::into_inner);
        if late.timed_out() {
            slot.awaited = false;
            eprintln!("[okp-mpv] a file starts before its choices are known");
        }
        slot.choices.clone()
    }
}

pub(crate) fn register(handle: NonNull<ffi::mpv_handle>) {
    let result = unsafe { ffi::mpv_hook_add(handle.as_ptr(), HOOK, c"on_preloaded".as_ptr(), 1) };
    if result < 0 {
        eprintln!("[okp-mpv] could not register the hook for the first choices ({result})");
    }
}

pub(crate) fn handle_hook(reader: &RawReader, event: &ffi::mpv_event, starts: &StartSlot) {
    if let Some(hook) = unsafe { event.data.cast::<ffi::mpv_event_hook>().as_ref() } {
        if let Some(choices) = starts.take_when_known() {
            for (option, value) in choices(&reader.tracks().unwrap_or_default()) {
                if let Err(error) = reader.set_string_property(&format!("options/{option}"), &value)
                {
                    eprintln!("[okp-mpv] {option} could not be set to {value}: {error}");
                }
            }
        }
        // mpv waits for every hook to continue.
        unsafe { ffi::mpv_hook_continue(reader.handle().as_ptr(), hook.id) };
    }
}
