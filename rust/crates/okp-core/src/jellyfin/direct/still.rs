//! A video the server has no picture for: its bytes go once to a decoder that
//! takes one frame. This is not a playback: it touches no queue, no place and no handoff.
use super::*;

type Stills = HashMap<String, (Original, Instant)>;

fn stills() -> MutexGuard<'static, Stills> {
    static STILLS: LazyLock<Mutex<Stills>> = LazyLock::new(Mutex::default);
    STILLS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An address that opens once, within a minute.
pub(in crate::jellyfin) fn still(server: &Arc<Server>, id: &str) -> Result<String, Failure> {
    let item = Uuid::parse_str(id).map_err(|_| Failure::InvalidRequest)?;
    let info = server.playback_info(item)?;
    let sources = info["MediaSources"]
        .as_array()
        .ok_or(Failure::InvalidReply)?;
    let version = sources
        .iter()
        .find_map(version)
        .ok_or_else(|| refusal(sources))?;
    let probe = server.video(item, version.id, 0, 0, None)?;
    let length = content_length(&probe, 0, 0)?;
    let validator = probe.headers().get("ETag").cloned();
    read_body(probe, 1)?;
    let source = Original {
        grant: Grant::Video,
        server: Arc::downgrade(server),
        item,
        version: version.id.to_owned(),
        item_chapters: false,
        embedded_audio: false,
        length,
        validator,
    };
    let location = format!(
        "{PREFIX}{}/Still.{}",
        Uuid::new_v4().simple(),
        version.container
    );
    let mut stills = stills();
    stills.retain(|_, (_, created)| created.elapsed() <= LIFETIME);
    stills.insert(location.clone(), (source, Instant::now()));
    Ok(location)
}

pub(super) fn take(location: &str) -> Option<Original> {
    let (source, created) = stills().remove(location)?;
    (created.elapsed() <= LIFETIME && !source.server.upgrade()?.stopped()).then_some(source)
}
