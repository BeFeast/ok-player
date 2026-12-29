//! A revocable, independent cursor for the open movie. Only the Rust worker
//! sees this grant. FFmpeg receives a private local file, never a network URL.
use super::*;
use crate::jellyfin::{
    excerpt::{Plan, Stage},
    matroska, mp4, transport,
};
use std::cell::Cell;

const SMALL: u64 = 64 << 20;
const CLOSED: &str = "Playback changed. Reopen Export Clip.";
const LIMIT: &str = "This clip needs over 1 GiB of data. Select a shorter range.";
const UNSUPPORTED: &str = "The Jellyfin file is too large to index for export.";

struct Grant {
    original: Original,
    demuxer: &'static str,
}

fn grants() -> MutexGuard<'static, HashMap<String, Arc<Grant>>> {
    static ITEMS: LazyLock<Mutex<HashMap<String, Arc<Grant>>>> = LazyLock::new(Mutex::default);
    ITEMS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn demuxer_for(location: &str) -> Option<&'static str> {
    match location.rsplit_once('.')?.1 {
        "mkv" | "webm" => Some("matroska"),
        "mov" | "mp4" | "m4v" => Some("mov"),
        "ts" | "m2ts" => Some("mpegts"),
        _ => None,
    }
}

pub(super) struct ClipLease {
    location: String,
    grant: Arc<Grant>,
}
impl ClipLease {
    pub(super) fn register(location: &str, original: &Original) -> Option<Self> {
        // Download is scoped to the main item. Don't authorize a different cut.
        if !original.item_chapters {
            return None;
        }
        let demuxer = demuxer_for(location)?;
        let grant = Arc::new(Grant {
            original: original.clone(),
            demuxer,
        });
        grants().insert(location.to_owned(), grant.clone());
        Some(Self {
            location: location.to_owned(),
            grant,
        })
    }
}
impl Drop for ClipLease {
    fn drop(&mut self) {
        // The row can be open again already.
        let mut grants = grants();
        let own = |it: &Arc<Grant>| Arc::ptr_eq(it, &self.grant);
        if grants.get(&self.location).is_some_and(own) {
            grants.remove(&self.location);
        }
    }
}

pub struct ClipSource {
    location: String,
    grant: Arc<Grant>,
}

#[derive(Debug)]
pub struct StagedClip {
    pub bytes: u64,
    /// A contiguous TS excerpt retains the original timestamps. Its first
    /// packet is *not* time zero on the player's timeline.
    pub transport_origin: Option<f64>,
}

impl ClipSource {
    pub fn unavailable_reason(location: &str) -> &'static str {
        if pending().contains_key(location) {
            "Wait for playback to start before selecting a clip."
        } else if demuxer_for(location).is_none() {
            "This Jellyfin format cannot be clipped yet. Choose MKV, WebM, MP4, MOV or TS."
        } else if subtitles::subtitle_source(location).is_some() {
            "Jellyfin export needs the main edition. Choose it in the library."
        } else {
            "This Jellyfin playback session ended. Reopen the video to export a clip."
        }
    }

    /// No network access. The worker rechecks authorization before reading.
    pub fn current(location: &str) -> Option<Self> {
        if !is_direct_play(location) {
            return None;
        }
        let grant = grants().get(location)?.clone();
        let source = Self {
            location: location.to_owned(),
            grant,
        };
        source.is_current().then_some(source)
    }

    pub fn is_current(&self) -> bool {
        self.grant
            .original
            .server
            .upgrade()
            .is_some_and(|s| !s.stopped())
            && grants()
                .get(&self.location)
                .is_some_and(|v| Arc::ptr_eq(&self.grant, v))
    }

    pub fn demuxer(&self) -> &'static str {
        self.grant.demuxer
    }

    pub fn has_embedded_audio(&self) -> bool {
        self.grant.original.embedded_audio
    }

    /// Stage the selected GOPs and the container index. The caller owns and
    /// deletes the private scratch file on all exits, including cancellation.
    pub fn stage(
        &self,
        out: &mut std::fs::File,
        start: f64,
        end: f64,
        cancelled: impl Fn() -> bool,
    ) -> Result<u64, &'static str> {
        self.stage_with_progress(out, start, end, cancelled, || Ok(()), |_, _| {})
            .map(|clip| clip.bytes)
    }

    /// Preflight sees the header and index of a seekable movie, the entire
    /// file for small originals, or the selected contiguous transport excerpt.
    /// Progress includes all staged bytes, excluding the authorization check.
    pub fn stage_with_progress(
        &self,
        out: &mut std::fs::File,
        start: f64,
        end: f64,
        cancelled: impl Fn() -> bool,
        preflight: impl FnOnce() -> Result<(), &'static str>,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<StagedClip, &'static str> {
        if !start.is_finite()
            || !end.is_finite()
            || start < 0.0
            || end <= start
            || end - start > 301.0
        {
            return Err("Choose a valid clip range.");
        }
        if cancelled() || !self.is_current() {
            return Err(CLOSED);
        }
        let mut original = self.grant.original.clone();
        let server = original.server.upgrade().ok_or(CLOSED)?;
        let length = original.length;
        check_download(&server, original.item, length)?;
        if !self.is_current() || cancelled() {
            return Err(CLOSED);
        }
        let reason = Cell::new("Could not locate this interval in the Jellyfin file index.");
        let fail = |message: &'static str| {
            reason.set(message);
            io::Error::other(message)
        };
        let check = || {
            if cancelled() || !self.is_current() {
                Err(fail(CLOSED))
            } else {
                Ok(())
            }
        };
        let mut received = 0_u64;
        let mut last_progress = Instant::now();
        let mut read = |pos: u64, size: usize, total: Option<u64>| -> io::Result<Vec<u8>> {
            let mut bytes = vec![0; size];
            read_range(
                &mut bytes,
                |offset| {
                    check()?;
                    original
                        .range(&server, pos + offset as u64, pos + size as u64 - 1)
                        .map(|reply| reply.into_body().into_reader())
                        .map_err(|e| fail(e.message()))
                },
                |count| {
                    check()?;
                    received += count as u64;
                    if let Some(total) = total
                        && (received == total
                            || last_progress.elapsed() >= Duration::from_millis(150))
                    {
                        progress(received, total);
                        last_progress = Instant::now();
                    }
                    Ok(())
                },
            )
            .map_err(|e| match e.kind() {
                io::ErrorKind::UnexpectedEof => fail(Failure::Unavailable.message()),
                io::ErrorKind::InvalidData => fail(Failure::InvalidRange.message()),
                _ => e,
            })?;
            Ok(bytes)
        };
        if self.demuxer() == "mpegts" {
            let result = transport::stage(length, start, end, &mut read, out);
            check().map_err(|_| CLOSED)?;
            let (bytes, origin) = result.map_err(|e| match e.kind() {
                io::ErrorKind::FileTooLarge => LIMIT,
                io::ErrorKind::StorageFull => "Not enough space to prepare the clip.",
                io::ErrorKind::InvalidData => {
                    "Could not locate the clip on a continuous TS video timeline."
                }
                _ => reason.get(),
            })?;
            preflight()?;
            return Ok(StagedClip {
                bytes,
                transport_origin: Some(origin),
            });
        }
        let mut file = Stage::new(length, &mut read, out);
        let plan = if length <= SMALL {
            let mut plan = Plan::default();
            plan.include(0, length, true).map(|()| plan)
        } else if self.demuxer() == "matroska" && length <= 1 << 40 {
            matroska::plan_mkv(&mut file, start, end)
        } else if self.demuxer() == "mov" && length <= 1 << 40 {
            mp4::plan_mp4(&mut file, start, end)
        } else {
            return Err(UNSUPPORTED);
        };
        let result = plan.and_then(|plan| {
            file.transfer(plan, || {
                check()?;
                preflight().map_err(fail)
            })
        });
        if !self.is_current() || cancelled() {
            return Err(CLOSED);
        }
        result
            .map(|bytes| StagedClip {
                bytes,
                transport_origin: None,
            })
            .map_err(|e| match e.kind() {
                io::ErrorKind::FileTooLarge => LIMIT,
                io::ErrorKind::StorageFull => "Not enough space to prepare the clip.",
                _ => reason.get(),
            })
    }
}

// The HTTP timeout covers the entire response. On a slow connection resume
// at the first unread byte, revalidating the exact subrange and ETag. Require
// at least one block of progress per retry to bound requests on broken peers.
fn read_range<R: Read>(
    bytes: &mut [u8],
    mut open: impl FnMut(usize) -> io::Result<R>,
    mut consume: impl FnMut(usize) -> io::Result<()>,
) -> io::Result<()> {
    let mut offset = 0;
    while offset < bytes.len() {
        let start = offset;
        let mut body = open(offset)?;
        while offset < bytes.len() {
            let end = (offset + 256 * 1024).min(bytes.len());
            match body.read(&mut bytes[offset..end]) {
                Ok(0) | Err(_) if offset - start >= BLOCK as usize => break,
                Ok(0) | Err(_) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => {
                    consume(n)?;
                    offset += n;
                }
            }
        }
        if offset == bytes.len()
            && body
                .read(&mut [0])
                .map_err(|_| io::ErrorKind::UnexpectedEof)?
                != 0
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_range_resumes_without_recounting_or_replaying_bytes() {
        let block = BLOCK as usize;
        let mut out = vec![0; 2 * block];
        let mut opened = Vec::new();
        let mut received = 0;
        let mut first = true;
        read_range(
            &mut out,
            |start| {
                opened.push(start);
                let count = if first { block + 17 } else { 2 * block - start };
                let byte = if first { 7 } else { 9 };
                first = false;
                Ok(io::Cursor::new(vec![byte; count]))
            },
            |n| {
                received += n;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(opened, [0, block + 17]);
        assert_eq!(received, 2 * block);
        assert!(out[..block + 17].iter().all(|&b| b == 7));
        assert!(out[block + 17..].iter().all(|&b| b == 9));
    }

    #[test]
    fn missing_or_extra_bytes_fail_and_cancellation_stops_inside_a_range() {
        for (length, kind) in [
            (3, io::ErrorKind::UnexpectedEof),
            (5, io::ErrorKind::InvalidData),
        ] {
            let err = read_range(
                &mut [0; 4],
                |_| Ok(io::Cursor::new(vec![0; length])),
                |_| Ok(()),
            )
            .unwrap_err();
            assert_eq!(err.kind(), kind);
        }
        let mut consumed = 0;
        let mut output = vec![0; BLOCK as usize];
        let err = read_range(
            &mut output,
            |_| Ok(io::repeat(0)),
            |n| {
                consumed += n;
                Err(io::ErrorKind::Interrupted.into())
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(consumed > 0 && consumed < output.len());
    }
}
