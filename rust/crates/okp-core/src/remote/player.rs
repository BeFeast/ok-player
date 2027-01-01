//! The state a phone sees, and commands that run once however often they are sent.
use super::catalogue::{
    Known, RemoteCatalogue, jellyfin_video_id, library_artwork, youtube_video_id,
};
use super::episodes::Around;
use super::{Command, FailedPlay, HostState, PlaybackStatus, RemoteHost};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const REMEMBERED: usize = 512;
/// How long a chosen item reads as opening when the shell reports nothing.
const OPENING: Duration = Duration::from_secs(45);
const FAILURE_SHOWN: Duration = Duration::from_secs(30);

struct Opening {
    request: String,
    known: Known,
    source: u64,
    since: Duration,
}

struct Failure {
    message: String,
    source: u64,
    since: Duration,
}

#[derive(Default)]
struct Tracked {
    revision: u64,
    last: Value,
    opening: Option<Opening>,
    failure: Option<Failure>,
    /// The failure already taken from the shell, which keeps reporting it.
    seen_failure: Option<FailedPlay>,
    done: VecDeque<String>,
}

/// Times come from the server's clock.
#[derive(Default)]
pub(super) struct Player(Mutex<Tracked>);

impl Player {
    fn lock(&self) -> MutexGuard<'_, Tracked> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// False when this phone already sent this id.
    pub(super) fn begin(&self, phone: &str, id: &str) -> bool {
        let key = format!("{phone}/{id}");
        let mut tracked = self.lock();
        if tracked.done.contains(&key) {
            return false;
        }
        if tracked.done.len() == REMEMBERED {
            tracked.done.pop_front();
        }
        tracked.done.push_back(key);
        true
    }

    /// The request was refused, so sending it again must try again.
    pub(super) fn forget(&self, phone: &str, id: &str) {
        let key = format!("{phone}/{id}");
        self.lock().done.retain(|done| *done != key);
    }

    pub(super) fn opening(&self, request: &str, known: Known, source: u64, now: Duration) {
        let mut tracked = self.lock();
        tracked.failure = None;
        tracked.opening = Some(Opening {
            request: request.to_owned(),
            known,
            source,
            since: now,
        });
    }

    /// The user moved on from what was opening or had failed.
    pub(super) fn settle(&self) {
        let mut tracked = self.lock();
        tracked.opening = None;
        tracked.failure = None;
    }

    pub(super) fn state(
        &self,
        state: &HostState,
        around: Option<&Around>,
        catalogue: &RemoteCatalogue,
        now: Duration,
    ) -> Value {
        let mut tracked = self.lock();
        let tracked = &mut *tracked;
        if state.failed_play != tracked.seen_failure {
            tracked.seen_failure.clone_from(&state.failed_play);
            if let Some(failed) = &state.failed_play
                && tracked
                    .opening
                    .as_ref()
                    .is_some_and(|opening| opening.request == failed.id)
            {
                tracked.opening = None;
                tracked.failure = Some(Failure {
                    message: failed.message.clone(),
                    source: state.source,
                    since: now,
                });
            }
        }
        if tracked.opening.as_ref().is_some_and(|opening| {
            opening.source != state.source || now.saturating_sub(opening.since) > OPENING
        }) {
            tracked.opening = None;
        }
        if tracked.failure.as_ref().is_some_and(|failure| {
            failure.source != state.source || now.saturating_sub(failure.since) > FAILURE_SHOWN
        }) {
            tracked.failure = None;
        }

        let mut view = describe(state, catalogue);
        if let Some(around) = around {
            // One step at a time: the next one counts from an episode that is there.
            let stands = state.status != PlaybackStatus::Opening;
            view["can"]["next"] = (stands && around.next.is_some()).into();
            view["can"]["previous"] = (stands && around.previous.is_some()).into();
            if let Some(node) = around.node.as_ref().filter(|_| !view["item"].is_null()) {
                view["episodes"] = json!({"node":node,"current":around.current});
            }
        }
        if let Some(opening) = &tracked.opening {
            view["status"] = json!(PlaybackStatus::Opening);
            view["item"] = item(&opening.known);
            view["position"] = 0.0.into();
            view["duration"] = Value::Null;
            view["can"]["seek"] = false.into();
            if around.is_some() {
                view["can"] = json!({"seek":false,"next":false,"previous":false});
            }
            if let Some(view) = view.as_object_mut() {
                for of_before in ["tracks", "skip_intro", "episodes"] {
                    view.remove(of_before);
                }
            }
        } else if let Some(failure) = &tracked.failure {
            // Whatever still plays keeps playing. Only an idle player shows
            // the failure as its state.
            view["message"] = failure.message.clone().into();
            if state.status == PlaybackStatus::Idle {
                view["status"] = json!(PlaybackStatus::Error);
            }
        }
        // Time passing is not a change: the phone moves the position itself.
        let mut fixed = view.clone();
        fixed["position"] = Value::Null;
        if fixed != tracked.last {
            tracked.revision += 1;
            tracked.last = fixed;
        }
        view["revision"] = tracked.revision.into();
        view
    }
}

fn item(known: &Known) -> Value {
    json!({"title":known.title,"subtitle":known.subtitle,"artwork":known.artwork})
}

fn describe(state: &HostState, catalogue: &RemoteCatalogue) -> Value {
    let seconds = |value: f64| {
        if value.is_finite() {
            value.max(0.0)
        } else {
            0.0
        }
    };
    let duration = state
        .duration
        .filter(|value| value.is_finite() && *value > 0.0);
    let volume = seconds(state.volume).min(100.0).round() as u64;
    let shown = if state.status == PlaybackStatus::Idle {
        Value::Null
    } else {
        item(&current(state, catalogue))
    };
    let mut view = json!({
        "status": state.status,
        "item": shown,
        "position": seconds(state.position),
        "duration": duration,
        "volume": volume,
        "muted": state.muted,
        "fullscreen": state.fullscreen,
        "can": {"seek":state.can_seek,"next":state.can_next,"previous":state.can_previous},
        "message": state.message.as_deref().filter(|_| state.status == PlaybackStatus::Error),
    });
    if let Some(tracks) = state.tracks.as_ref().filter(|_| !shown_nothing(state)) {
        view["tracks"] = json!(tracks);
    }
    if let Some(button) = state.skip_intro.filter(|_| is_loaded(state)) {
        view["skip_intro"] = json!(button);
    }
    view
}

fn is_loaded(state: &HostState) -> bool {
    matches!(
        state.status,
        PlaybackStatus::Playing | PlaybackStatus::Paused
    )
}

fn shown_nothing(state: &HostState) -> bool {
    matches!(state.status, PlaybackStatus::Idle | PlaybackStatus::Error)
}

fn current(state: &HostState, catalogue: &RemoteCatalogue) -> Known {
    let (id, artwork) = state
        .item
        .as_deref()
        .and_then(|item| uuid::Uuid::try_parse(item).ok())
        .map(|item| (jellyfin_video_id(item), Some(library_artwork(item))))
        .or_else(|| state.media.as_deref().and_then(identify))
        .unwrap_or_default();
    let mut known = catalogue.known(&id).unwrap_or_default();
    known.artwork = known.artwork.or(artwork).or_else(|| {
        state
            .artwork
            .as_ref()
            .map(|path| format!("/v1/artwork?id={}", picture_id(path)))
    });
    // The player's own title is current even when another track plays. For a
    // stream without a name it is the end of the link, which names nothing and
    // can hold a token.
    let video = id.starts_with(&youtube_video_id(""));
    let link = state.media.as_deref().filter(|media| media.contains("://"));
    if let Some(title) = state
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty() && !title.contains("://"))
        .filter(|title| {
            link.is_none_or(|link| {
                crate::youtube_access::is_video_title(title)
                    && !(title.contains(['?', '#']) && link.contains(title))
            })
        })
    {
        known.title = title.to_owned();
    } else if known.title.is_empty() {
        known.title = if video {
            "YouTube video"
        } else {
            "Network stream"
        }
        .to_owned();
    }
    known
}

/// The catalogue id of what plays, whoever started it, and its picture.
fn identify(media: &str) -> Option<(String, Option<String>)> {
    if let Some((_, item, _)) = crate::jellyfin::resume_pin(media) {
        return Some((jellyfin_video_id(item), Some(library_artwork(item))));
    }
    let video = crate::url_poster::poster_video_id(media)?;
    let picture = format!("https://i.ytimg.com/vi/{video}/hqdefault.jpg");
    Some((youtube_video_id(&video), Some(picture)))
}

/// Names a local picture without its path.
fn picture_id(path: &std::path::Path) -> String {
    let digest = crate::sha256sums::sha256_hex(path.as_os_str().as_encoded_bytes());
    format!("now.{}", &digest[..32])
}

/// The picture file of the current item, if `id` still names it.
pub(super) fn current_picture(state: &HostState, id: &str) -> Option<PathBuf> {
    state.artwork.clone().filter(|path| picture_id(path) == id)
}

/// Give the shell a moment to apply a command, so that the reply already
/// shows it. The phone would otherwise jump back until its next question.
pub(super) fn wait_for(
    host: &dyn RemoteHost,
    command: Command,
    before: &HostState,
    stopping: impl Fn() -> bool,
) {
    if !can_apply(command, before) {
        return;
    }
    for _ in 0..20 {
        if stopping() || applied(command, before, &host.state()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

pub(super) fn can_apply(command: Command, state: &HostState) -> bool {
    let loaded = is_loaded(state);
    match command {
        Command::Play | Command::Pause | Command::Toggle => loaded,
        Command::Seek(_) | Command::Skip(_) => loaded && state.can_seek,
        Command::Stop => state.status != PlaybackStatus::Idle,
        Command::Next => state.can_next,
        Command::Previous => state.can_previous,
        Command::Track(id) => state.tracks.as_ref().is_some_and(|tracks| tracks.has(id)),
        Command::SkipIntro(button) => loaded && state.skip_intro == Some(button),
        Command::Volume(_) | Command::Mute(_) | Command::Fullscreen(_) => true,
    }
}

fn applied(command: Command, before: &HostState, now: &HostState) -> bool {
    let near = |target: f64| {
        let target = target.clamp(0.0, before.duration.unwrap_or(f64::MAX));
        (now.position - target).abs() < 3.0 || now.source != before.source
    };
    match command {
        Command::Play => now.status != PlaybackStatus::Paused,
        Command::Pause => now.status != PlaybackStatus::Playing,
        Command::Toggle => now.status != before.status,
        Command::Stop => now.status == PlaybackStatus::Idle,
        Command::Next | Command::Previous => now.source != before.source,
        Command::Seek(seconds) => near(seconds),
        Command::Skip(seconds) => near(before.position + seconds),
        Command::Volume(level) => (now.volume - level).abs() < 1.0 || (level == 0.0 && now.muted),
        Command::Mute(muted) => now.muted == muted,
        Command::Fullscreen(fullscreen) => now.fullscreen == fullscreen,
        Command::Track(id) => now.tracks.as_ref().is_none_or(|tracks| tracks.answers(id)),
        Command::SkipIntro(button) => now.skip_intro != Some(button),
    }
}
