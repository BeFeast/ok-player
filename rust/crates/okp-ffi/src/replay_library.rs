//! Native TV bridge for the shared replay-library client.

use std::ffi::{CStr, CString, c_char};
use std::ptr;
use std::sync::{Arc, atomic::AtomicBool};

use okp_core::replay_library::{Client, PlaybackStream, VideoId};
use serde::Deserialize;
use serde_json::{Value, json};

pub struct OkpReplayLibrary {
    client: Client,
    stream: Option<PlaybackStream>,
}

#[derive(Deserialize)]
struct Configuration {
    address: String,
    device_token: String,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Operation {
    List,
    Open { id: VideoId },
    Progress { id: VideoId, position_ms: u64 },
    Save { id: VideoId },
    Delete { id: VideoId },
    Close,
}

/// # Safety
/// `configuration` must be a live, NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_replay_library_new(
    configuration: *const c_char,
) -> *mut OkpReplayLibrary {
    if configuration.is_null() {
        return ptr::null_mut();
    }
    let input = unsafe { CStr::from_ptr(configuration) };
    let Ok(configuration) = serde_json::from_slice::<Configuration>(input.to_bytes()) else {
        return ptr::null_mut();
    };
    let Ok(client) = Client::new(
        &configuration.address,
        &configuration.device_token,
        Arc::new(AtomicBool::new(false)),
    ) else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(OkpReplayLibrary {
        client,
        stream: None,
    }))
}

/// # Safety
/// `handle` must be live and exclusively owned for the call. `request` is a live NUL-terminated
/// UTF-8 string. Free the returned string with `okp_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_replay_library_request(
    handle: *mut OkpReplayLibrary,
    request: *const c_char,
) -> *mut c_char {
    let Some(handle) = (unsafe { handle.as_mut() }) else {
        return ptr::null_mut();
    };
    if request.is_null() {
        return ptr::null_mut();
    }
    let input = unsafe { CStr::from_ptr(request) };
    serde_json::from_slice(input.to_bytes())
        .ok()
        .and_then(|operation| handle.operate(operation))
        .and_then(|reply| CString::new(reply.to_string()).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `handle` must be null or a live handle from `okp_replay_library_new`, with no requests in flight.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_replay_library_free(handle: *mut OkpReplayLibrary) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle) });
    }
}

impl OkpReplayLibrary {
    fn operate(&mut self, operation: Operation) -> Option<Value> {
        let reply = match operation {
            Operation::List => json!({"videos": self.client.list().ok()?}),
            Operation::Open { id } => {
                let video = self.client.get(&id).ok()??;
                let stream = PlaybackStream::open(&self.client, &video).ok()?;
                let reply = json!({"url": stream.url(), "position_ms": video.position_ms});
                self.stream = Some(stream);
                reply
            }
            Operation::Progress { id, position_ms } => {
                self.client.progress(&id, position_ms).ok()?;
                json!({})
            }
            Operation::Save { id } => json!({"video": self.client.save(&id).ok()?}),
            Operation::Delete { id } => {
                self.client.delete(&id).ok()?;
                json!({})
            }
            Operation::Close => {
                self.stream = None;
                json!({})
            }
        };
        Some(reply)
    }
}
