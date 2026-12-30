//! Native TV bridge for the shared replay-library client.

use std::ffi::{CStr, CString, c_char};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, atomic::AtomicBool};

use okp_core::replay_library::{
    Client, Error, PlaybackStream, ProgressCursor, ProgressJournal, SavedProgress, VideoId,
    select_replay_start,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub struct OkpReplayLibrary {
    client: Client,
    stream: Option<PlaybackStream>,
    progress: Option<(VideoId, ProgressMode)>,
    journal: ProgressJournal,
}

enum ProgressMode {
    Legacy,
    Conditional(ProgressCursor),
    Superseded,
}

#[derive(Deserialize)]
struct Configuration {
    address: String,
    device_token: String,
    progress_path: Option<PathBuf>,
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
        progress: None,
        journal: ProgressJournal::open(configuration.progress_path, &configuration.address),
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
                let mut video = self.client.get(&id).ok()??;
                let stream = PlaybackStream::open(&self.client, &video).ok()?;
                let mut position_ms = select_replay_start(
                    Some(&video),
                    self.journal.get(&id),
                    Some(video.position_ms),
                    None,
                    true,
                )
                .position_ms
                .unwrap_or(0);
                if let Some(mut saved) = self.journal.get(&id).cloned() {
                    if !saved.cursor.reconcile(&video) || saved.position == video.position_ms {
                        self.journal.forget(&id);
                    } else {
                        let revision = saved.cursor.attempt(saved.position);
                        self.journal.remember(saved.clone());
                        match self
                            .client
                            .conditional_progress(&id, saved.position, revision)
                        {
                            Ok(updated) => {
                                self.journal.forget(&id);
                                video = updated;
                            }
                            Err(Error::Status(409)) => {
                                video = self.client.get(&id).ok()??;
                                if !saved.cursor.reconcile(&video) {
                                    position_ms = video.position_ms;
                                    self.journal.forget(&id);
                                }
                            }
                            Err(_) => {}
                        }
                    }
                }
                let position = okp_core::replay_library::resume_position(
                    position_ms,
                    video.metadata.duration_ms,
                );
                let reply = json!({
                    "url": stream.url(), "position_ms": position,
                    "duration_ms": video.metadata.duration_ms,
                    "progress_revision": video.progress_revision,
                });
                let mode = video
                    .progress_revision
                    .map_or(ProgressMode::Legacy, |revision| {
                        ProgressMode::Conditional(
                            self.journal
                                .get(&id)
                                .map_or(ProgressCursor::new(revision), |saved| saved.cursor),
                        )
                    });
                self.progress = Some((id, mode));
                self.stream = Some(stream);
                reply
            }
            Operation::Progress { id, position_ms } => {
                let (active, mode) = self.progress.as_mut()?;
                if *active != id {
                    return None;
                }
                match mode {
                    ProgressMode::Legacy => self.client.progress(&id, position_ms).ok()?,
                    ProgressMode::Conditional(cursor) => {
                        // A failed response can still mean that the service committed the write.
                        // Consult the stored position before reusing the previous revision.
                        self.journal.remember(SavedProgress {
                            id: id.clone(),
                            cursor: *cursor,
                            position: position_ms,
                        });
                        let current = self.client.get(&id).ok()??;
                        if !cursor.reconcile(&current) {
                            self.journal.forget(&id);
                            *mode = ProgressMode::Superseded;
                            return None;
                        }
                        if current.position_ms != position_ms {
                            let expected = cursor.attempt(position_ms);
                            self.journal.remember(SavedProgress {
                                id: id.clone(),
                                cursor: *cursor,
                                position: position_ms,
                            });
                            match self.client.conditional_progress(&id, position_ms, expected) {
                                Ok(video) => {
                                    self.journal.forget(&id);
                                    *cursor = ProgressCursor::new(video.progress_revision?)
                                }
                                Err(Error::Status(409)) => {
                                    let current = self.client.get(&id).ok()??;
                                    if !cursor.reconcile(&current) {
                                        self.journal.forget(&id);
                                        *mode = ProgressMode::Superseded;
                                        return None;
                                    }
                                    if current.position_ms != position_ms {
                                        return None;
                                    }
                                }
                                Err(_) => return None,
                            }
                        }
                        self.journal.forget(&id);
                    }
                    ProgressMode::Superseded => return None,
                }
                json!({})
            }
            Operation::Save { id } => json!({"video": self.client.save(&id).ok()?}),
            Operation::Delete { id } => {
                self.client.delete(&id).ok()?;
                self.journal.forget(&id);
                json!({})
            }
            Operation::Close => {
                self.stream = None;
                self.progress = None;
                json!({})
            }
        };
        Some(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    fn request(socket: &mut TcpStream) -> (String, Value) {
        socket
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut reader = BufReader::new(socket);
        let mut request = String::new();
        reader.read_line(&mut request).unwrap();
        let mut length = 0;
        loop {
            let mut header = String::new();
            assert!(reader.read_line(&mut header).unwrap() > 0);
            if header == "\r\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        (
            request,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn fixture() -> (TcpListener, OkpReplayLibrary, VideoId) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::for_loopback_fixture(
            &format!("http://{}", server.local_addr().unwrap()),
            "synthetic-token",
        )
        .unwrap();
        let id = VideoId::from_url("https://youtu.be/abcdefghijk").unwrap();
        (
            server,
            OkpReplayLibrary {
                client,
                stream: None,
                progress: None,
                journal: ProgressJournal::default(),
            },
            id,
        )
    }

    fn video(position: u64, revision: Option<u64>) -> Value {
        json!({
            "id": "abcdefghijk", "state": "ready", "position_ms": position,
            "file_url": "/v1/videos/abcdefghijk/file", "progress_revision": revision,
        })
    }

    fn reply(socket: &mut TcpStream, value: Value) {
        let body = value.to_string();
        write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    }

    #[test]
    fn tv_progress_still_uses_the_legacy_put_when_the_service_has_no_revision() {
        let (server, mut library, id) = fixture();
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = server.accept().unwrap();
            assert!(request(&mut socket).0.starts_with("GET "));
            reply(&mut socket, video(70_000, None));
            drop(socket);
            let (mut socket, _) = server.accept().unwrap();
            let (line, data) = request(&mut socket);
            assert!(line.starts_with("PUT "));
            assert_eq!(data, json!({"position_ms": 75_000}));
            socket
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .unwrap();
        });
        assert_eq!(
            library.operate(Operation::Open { id: id.clone() }).unwrap()["position_ms"],
            70_000
        );
        assert!(
            library
                .operate(Operation::Progress {
                    id,
                    position_ms: 75_000
                })
                .is_some()
        );
        worker.join().unwrap();
    }

    #[test]
    fn tv_accepts_its_lost_acknowledgement_and_can_keep_writing() {
        let (server, mut library, id) = fixture();
        let worker = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut socket, _) = server.accept().unwrap();
                assert!(request(&mut socket).0.starts_with("GET "));
                reply(&mut socket, video(70_000, Some(4)));
            }
            let (mut socket, _) = server.accept().unwrap();
            let (line, data) = request(&mut socket);
            assert!(line.starts_with("PUT "));
            assert_eq!(data, json!({"position_ms": 75_000, "expected_revision": 4}));
            drop(socket);
            let (mut socket, _) = server.accept().unwrap();
            assert!(request(&mut socket).0.starts_with("GET "));
            reply(&mut socket, video(75_000, Some(5)));
            drop(socket);
            let (mut socket, _) = server.accept().unwrap();
            let (line, data) = request(&mut socket);
            assert!(line.starts_with("PUT "));
            assert_eq!(data["expected_revision"], 5);
            reply(&mut socket, video(80_000, Some(6)));
        });
        assert!(
            library
                .operate(Operation::Open { id: id.clone() })
                .is_some()
        );
        assert!(
            library
                .operate(Operation::Progress {
                    id: id.clone(),
                    position_ms: 75_000
                })
                .is_none()
        );
        assert!(
            library
                .operate(Operation::Progress {
                    id,
                    position_ms: 80_000
                })
                .is_some()
        );
        worker.join().unwrap();
    }
}
