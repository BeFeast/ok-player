//! Explicitly selected private recordings. Never put the source path in a draft or upload.
use super::*;
use sha2::{Digest, Sha256};
use std::io::Seek;

const MAX_BYTES: u64 = oklabs_feedback_wire::MAX_VIDEO;
const INVALID: &str = "Choose a local MP4, MOV or WebM recording up to 90 MB.";
const CHANGED: &str =
    "The recording is missing or changed. Remove it or choose the original again.";
const STORAGE: &str =
    "Cannot save the private recording. Check available space or remove the video.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Mp4,
    Mov,
    Webm,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Video {
    kind: Kind,
    pub size: u64,
    digest: [u8; 32],
    /// Only supplied by an explicit local picker. Never restored from disk.
    #[serde(skip_serializing, default)]
    pub(super) source: Option<PathBuf>,
}

impl Video {
    pub fn select(path: &Path) -> Result<Self, &'static str> {
        let kind = match path
            .extension()
            .and_then(|v| v.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("mp4") => Kind::Mp4,
            Some("mov") => Kind::Mov,
            Some("webm") => Kind::Webm,
            _ => return Err(INVALID),
        };
        let (size, digest) = inspect(path, kind, &mut std::io::sink())?;
        Ok(Self {
            kind,
            size,
            digest,
            source: Some(path.to_owned()),
        })
    }

    pub fn label(&self) -> &'static str {
        match self.kind {
            Kind::Mp4 => "MP4",
            Kind::Mov => "MOV",
            Kind::Webm => "WebM",
        }
    }

    pub(super) fn part(&self) -> (&'static str, &'static str) {
        match self.kind {
            Kind::Mp4 => ("video.mp4", "video/mp4"),
            Kind::Mov => ("video.mov", "video/quicktime"),
            Kind::Webm => ("video.webm", "video/webm"),
        }
    }

    fn matches(&self, other: &Self) -> bool {
        self.kind == other.kind && self.size == other.size && self.digest == other.digest
    }
}

fn inspect(
    path: &Path,
    kind: Kind,
    dest: &mut impl Write,
) -> Result<(u64, [u8; 32]), &'static str> {
    if !path.is_absolute()
        || !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= MAX_BYTES)
    {
        return Err(INVALID);
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| INVALID)?;
    let meta = file.metadata().map_err(|_| INVALID)?;
    if !meta.is_file() || !(12..=MAX_BYTES).contains(&meta.len()) {
        return Err(INVALID);
    }
    let mut reader = file.take(MAX_BYTES + 1);
    let mut head = [0; 12];
    reader.read_exact(&mut head).map_err(|_| INVALID)?;
    let valid = match kind {
        Kind::Webm => head.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        Kind::Mp4 | Kind::Mov => &head[4..8] == b"ftyp",
    };
    if !valid {
        return Err(INVALID);
    }
    let mut hash = Sha256::new();
    hash.update(head);
    dest.write_all(&head).map_err(|_| STORAGE)?;
    let mut size = head.len() as u64;
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|_| CHANGED)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > MAX_BYTES {
            return Err(INVALID);
        }
        hash.update(&buf[..n]);
        dest.write_all(&buf[..n]).map_err(|_| STORAGE)?;
    }
    if size != meta.len() {
        return Err(CHANGED);
    }
    Ok((size, hash.finalize().into()))
}

impl Outbox {
    pub(super) fn recording(&self, id: Uuid) -> PathBuf {
        self.path.with_extension(format!("video-{id}"))
    }

    /// Only the outbox lock holder can replace the private snapshot. Verify all bytes
    /// before opening a connection, even on retries after the source disappears.
    pub(super) fn stage_video(
        &self,
        state: &State,
        report: &Report,
    ) -> Result<Option<(Uuid, File)>, &'static str> {
        let Some(video) = report.video.as_ref() else {
            return Ok(None);
        };
        let saved = state
            .draft
            .as_ref()
            .and_then(|d| d.report.video.as_ref())
            .filter(|old| video.matches(old))
            .and(state.video_id)
            .map(|id| self.recording(id));
        let source = saved.as_ref().or(video.source.as_ref()).ok_or(CHANGED)?;
        let id = Uuid::new_v4();
        let path = self.recording(id);
        let mut temp = tempfile::Builder::new()
            .prefix(path.file_name().ok_or(STORAGE)?)
            .rand_bytes(0)
            .tempfile_in(path.parent().ok_or(STORAGE)?)
            .map_err(|_| STORAGE)?;
        let measured = inspect(source, video.kind, &mut temp)
            .map_err(|error| if error == STORAGE { STORAGE } else { CHANGED })?;
        if measured != (video.size, video.digest) {
            return Err(CHANGED);
        }
        temp.as_file().sync_all().map_err(|_| STORAGE)?;
        temp.rewind().map_err(|_| STORAGE)?;
        let (file, _) = temp.keep().map_err(|_| STORAGE)?;
        Ok(Some((id, file)))
    }

    /// A crash can happen between committing the recording and committing JSON.
    /// Sweep only this queue's UUID-named copies while holding its exclusive lock.
    pub(super) fn recover_videos(&self, state: &State) -> Result<(), &'static str> {
        let directory = self.path.parent().ok_or(LOCAL_ERROR)?;
        let prefix = format!(
            "{}.video-",
            self.path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or(LOCAL_ERROR)?
        );
        for entry in fs::read_dir(directory).map_err(|_| LOCAL_ERROR)?.flatten() {
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_prefix(&prefix))
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            if id.get_version_num() == 4
                && Some(id) != state.video_id
                && self.recording(id) == entry.path()
            {
                self.remove_video(Some(id));
            }
        }
        Ok(())
    }

    /// Remove a queued video immediately, keeping the other fields and private retry key.
    pub fn detach_video(&self, token: Uuid) -> Result<Uuid, &'static str> {
        let _lock = self.lock()?;
        let mut state = self.read()?;
        let draft = state
            .draft
            .as_mut()
            .filter(|d| d.token == token)
            .ok_or(STALE)?;
        if draft.report.video.take().is_none() {
            return Ok(token);
        }
        let id = state.video_id.take();
        let next = Uuid::new_v4();
        draft.token = next;
        self.save(&state)?;
        self.remove_video(id);
        Ok(next)
    }

    pub(super) fn remove_video(&self, id: Option<Uuid>) {
        if let Some(id) = id {
            let _ = fs::remove_file(self.recording(id));
        }
    }
}
