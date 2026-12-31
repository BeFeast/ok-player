//! Prepare who is on screen in each film ahead of time. A quiet worker walks
//! the signed-in library, compares cast portraits with the seek previews that
//! Jellyfin already made, and keeps the answer as a small file on this
//! computer. Playback only reads that answer. Nothing is sent anywhere, and
//! the film itself is never opened.

use super::faces::{Engine, Signature, closest};
use super::focus::{self, OnScreen, ScenePermission};
use super::server::{Failure, Server};
use super::trickplay::Grid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};
use tract_onnx::prelude::TractResult;
use uuid::Uuid;

/// Raise when the matching changes, so old answers are prepared again.
/// 2: version 1 could store an outage as a cast without portraits.
const SCHEMA: u8 = 2;
const PAGE: usize = 36;
/// OpenCV Zoo SFace, Apache-2.0. Too large to carry in every download of the
/// player, so it is fetched once and accepted only with this exact content.
const MODEL_URL: &str = "https://media.githubusercontent.com/media/opencv/opencv_zoo/ba91a3b91d00d76e86540d4013f944bd6b514e39/models/face_recognition_sface/face_recognition_sface_2021dec.onnx";
const MODEL_SHA256: &str = "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79";
const MODEL_SIZE: u64 = 38_696_353;

/// The people found in one exact version of a film.
#[derive(Deserialize, Serialize)]
pub(super) struct Scenes {
    schema: u8,
    interval: f64,
    people: Vec<Uuid>,
    /// Sorted preview index and the people recognized in it.
    frames: Vec<(u32, Vec<usize>)>,
}

impl Scenes {
    /// People seen now or in the two samples before. Never look ahead: the
    /// next sample can show someone the viewer has not met yet.
    pub(super) fn at(&self, seconds: f64) -> Vec<Uuid> {
        if !seconds.is_finite() || seconds < 0. {
            return Vec::new();
        }
        let now = (seconds / self.interval).floor() as u32;
        let first = self.frames.partition_point(|(frame, _)| *frame + 2 < now);
        let mut seen = Vec::new();
        for (_, people) in self.frames[first..]
            .iter()
            .take_while(|(frame, _)| *frame <= now)
        {
            for person in people.iter().filter_map(|index| self.people.get(*index)) {
                if !seen.contains(person) {
                    seen.push(*person);
                }
            }
        }
        seen
    }
}

/// Counts opened films and sign-outs, so none is missed between a look at the
/// open films and the wait that follows it.
static WAKE: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

/// A film has been opened or a session has ended.
pub(super) fn wake() {
    *WAKE.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
    WAKE.1.notify_all();
}

fn wakes() -> u64 {
    *WAKE.0.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sleep until something happens after `seen`, or for the given time.
fn sleep(seen: u64, time: Duration) {
    let guard = WAKE.0.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = WAKE.1.wait_timeout_while(guard, time, |now| *now == seen);
}

/// Why a film has no answer yet.
#[derive(Debug)]
enum Unready {
    /// The film was closed or the session ended.
    Closed,
    /// The viewer has switched this off.
    Off,
    /// The recognizer is not on this computer yet.
    Model,
    /// The server or the network failed. Another attempt can succeed.
    Later,
    /// This film cannot be prepared in this session.
    Never,
}

impl From<Failure> for Unready {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Expired => Self::Closed,
            // A redirect to a sign-in page of the network is an outage too.
            Failure::Unavailable
            | Failure::RateLimited
            | Failure::Redirect
            | Failure::AccountClosed => Self::Later,
            _ => Self::Never,
        }
    }
}

/// Wait before asking a server that just failed again.
const RETRY: Duration = Duration::from_secs(30);

/// Whether the shell lets the library be walked now. It holds until the viewer
/// switches the whole thing off. Meanwhile the shell says nothing, so after «on»
/// only its next word counts: something may play by then, or the power is out.
#[derive(Clone)]
struct Turn(Arc<AtomicU64>);

impl Turn {
    const NONE: u64 = u64::MAX;

    fn none() -> Self {
        Self(Arc::new(AtomicU64::new(Self::NONE)))
    }

    /// Returns whether this changes anything.
    fn give(&self, permission: &ScenePermission, allowed: bool) -> bool {
        let turn = if allowed {
            permission.switches()
        } else {
            Self::NONE
        };
        self.0.swap(turn, Ordering::AcqRel) != turn
    }

    fn holds(&self, permission: &ScenePermission) -> bool {
        permission.is_given() && self.0.load(Ordering::Acquire) == permission.switches()
    }

    /// It was given, and the viewer has switched since.
    fn is_over(&self, permission: &ScenePermission) -> bool {
        let turn = self.0.load(Ordering::Acquire);
        turn != Self::NONE && turn != permission.switches()
    }
}

pub(super) struct Scout {
    stop: Arc<AtomicBool>,
    permission: ScenePermission,
    library: Turn,
}

impl Drop for Scout {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        wake();
    }
}

impl Scout {
    pub(super) fn start(
        server: &Arc<Server>,
        root: &Path,
        account: &str,
        permission: &ScenePermission,
    ) -> Option<Self> {
        // Owns the flag first: a failed second start then stops the first.
        let scout = Self {
            stop: Arc::new(AtomicBool::new(false)),
            permission: permission.clone(),
            library: Turn::none(),
        };
        // A film on screen must never wait for its turn behind the library.
        for (name, library) in [("open-film", false), ("film-scenes", true)] {
            let mut job = Job {
                server: Arc::downgrade(server),
                directory: root.join("jellyfin-scenes-v1"),
                account: account.to_owned(),
                stop: scout.stop.clone(),
                permission: permission.clone(),
                model_url: MODEL_URL.to_owned(),
                engine: None,
                done: HashSet::new(),
                library: library.then(|| scout.library.clone()),
                film: None,
            };
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    yield_to_playback(library);
                    if library { job.walk() } else { job.follow() }
                })
                .ok()?;
        }
        Some(scout)
    }

    /// Off by default and on battery power. An open film is answered all the
    /// same, unless the viewer has switched the whole thing off.
    pub(super) fn prepare_library(&self, allowed: bool) {
        if self.library.give(&self.permission, allowed) {
            wake();
        }
    }
}

/// Playback and the interface always win over these workers. The library has
/// all day, so macOS keeps it on the efficient cores.
fn yield_to_playback(library: bool) {
    #[cfg(not(target_os = "macos"))]
    let _ = library;
    #[cfg(target_os = "macos")]
    // SAFETY: changes only the calling thread, which this module just started.
    unsafe {
        let class = if library {
            libc::qos_class_t::QOS_CLASS_BACKGROUND
        } else {
            libc::qos_class_t::QOS_CLASS_UTILITY
        };
        libc::pthread_set_qos_class_self_np(class, 0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: on Linux a zero id means the calling thread only.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 19);
    }
}

struct Job {
    server: Weak<Server>,
    directory: PathBuf,
    account: String,
    stop: Arc<AtomicBool>,
    permission: ScenePermission,
    model_url: String,
    engine: Option<Engine>,
    /// Looked at in this session, including films without previews.
    done: HashSet<(Uuid, Uuid)>,
    /// Set for the library walk: whether it may work now.
    library: Option<Turn>,
    /// The open film this work is for. Without it the library is walked.
    film: Option<focus::Wanted>,
}

impl Job {
    /// Answer for each film as it opens.
    fn follow(&mut self) {
        loop {
            let seen = wakes();
            let switches = self.permission.switches();
            let Some(server) = self.server() else { return };
            let wanted = self
                .permission
                .is_given()
                .then(|| focus::wanted(&server))
                .flatten();
            if let Some(wanted) = wanted {
                let (item, version) = (wanted.item, wanted.version);
                focus::trying(&wanted);
                self.film = Some(wanted);
                let started = Instant::now();
                let answer = self.film(&server, item, version);
                drop(server);
                // A server that fails late costs the most work. Rest longer then.
                let rest = RETRY.max(started.elapsed() * 4);
                let Some(wanted) = self.film.take() else {
                    return;
                };
                match answer {
                    _ if !wanted.open() => {}
                    Ok(scenes) => focus::prepared(&wanted, scenes.map(Arc::new)),
                    // No word about the film. It is asked about again when the
                    // viewer switches this on while it is still open.
                    // The models do not stay in memory for that.
                    Err(Unready::Off) => self.engine = None,
                    // Try again while the film is open: the network may return.
                    Err(Unready::Model) => {
                        focus::offline(&wanted);
                        self.retry(&wanted, rest, switches);
                    }
                    Err(Unready::Later) => self.retry(&wanted, rest, switches),
                    Err(Unready::Closed | Unready::Never) => focus::prepared(&wanted, None),
                }
                continue;
            }
            // Do not keep the models in memory between films.
            self.engine = None;
            drop(server);
            sleep(seen, Duration::from_secs(3600));
        }
    }

    fn walk(&mut self) {
        let mut next = 0;
        loop {
            if !self.permission.is_given() {
                // Off may have come after the last film of a page, with no word from `sweep`.
                self.engine = None;
                self.pause_while(Duration::from_secs(3600), || !self.permission.is_given());
            }
            self.make_way();
            let Some(server) = self.server() else { return };
            let time = match self.sweep(&server, next) {
                Ok(Some(offset)) => {
                    next = offset;
                    continue;
                }
                Ok(None) => {
                    next = 0;
                    Duration::from_secs(3600)
                }
                Err(Unready::Closed) => return,
                Err(Unready::Off) => {
                    self.engine = None;
                    continue;
                }
                Err(_) => Duration::from_secs(300),
            };
            self.engine = None;
            drop(server);
            self.pause(time);
        }
    }

    /// Wait the full time, unless the session ends or the viewer switches. That
    /// may have happened before the wait, during a request or the last frame.
    fn pause(&self, time: Duration) {
        let switches = self.permission.switches();
        self.pause_while(time, || {
            !self.switched_off() && self.permission.switches() == switches
        });
    }

    /// Someone who switches off and on again wants another try now.
    fn retry(&self, wanted: &focus::Wanted, rest: Duration, switches: u64) {
        self.pause_while(rest, || {
            wanted.open() && self.permission.switches() == switches
        });
    }

    fn pause_while(&self, time: Duration, needed: impl Fn() -> bool) {
        let end = Instant::now() + time;
        loop {
            let seen = wakes();
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || !needed() || self.server().is_none() {
                return;
            }
            sleep(seen, left);
        }
    }

    /// Leave the network and the processor to a film that is playing, and the
    /// battery to its owner.
    fn make_way(&self) {
        loop {
            let seen = wakes();
            if self.free() || self.server().is_none() || !self.permission.is_given() {
                return;
            }
            sleep(seen, Duration::from_secs(600));
        }
    }

    fn free(&self) -> bool {
        self.library
            .as_ref()
            .is_none_or(|turn| turn.holds(&self.permission) && !focus::watching())
    }

    fn switched_off(&self) -> bool {
        !self.permission.is_given()
            || self
                .library
                .as_ref()
                .is_some_and(|turn| turn.is_over(&self.permission))
    }

    /// Called before every request and every frame: wait for playback to end,
    /// and give up when nobody needs the answer any more.
    fn proceed(&self) -> Result<(), Unready> {
        self.make_way();
        let closed = self.film.as_ref().is_some_and(|film| !film.open());
        if closed || self.server().is_none() {
            return Err(Unready::Closed);
        }
        if !self.permission.is_given() {
            return Err(Unready::Off);
        }
        Ok(())
    }

    fn server(&self) -> Option<Arc<Server>> {
        self.server
            .upgrade()
            .filter(|server| !server.stopped() && !self.stop.load(Ordering::Acquire))
    }

    /// Prepare one page of films, the recently watched first.
    fn sweep(&mut self, server: &Server, offset: usize) -> Result<Option<usize>, Unready> {
        let switches = self.permission.switches();
        self.proceed()?;
        let reply = server.get(
            "/Items",
            &[
                ("recursive", "true"),
                ("includeItemTypes", "Movie"),
                ("collapseBoxSetItems", "false"),
                ("sortBy", "DatePlayed,DateCreated"),
                ("sortOrder", "Descending"),
                ("fields", FIELDS),
                ("enableImages", "false"),
                ("enableUserData", "false"),
                ("startIndex", &offset.to_string()),
                ("limit", &PAGE.to_string()),
            ],
        )?;
        let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
        // The next step may ask the server about every title of the page.
        self.proceed()?;
        let visibility = server.visibility()?;
        let permission = &self.permission;
        let wanted = || switches.is_multiple_of(2) && permission.switches() == switches;
        let prepared = visibility.prepare_while(server, rows.iter().take(PAGE), wanted);
        if !wanted() {
            return Err(Unready::Off);
        }
        prepared?;
        for row in rows.iter().take(PAGE).filter(|row| visibility.permits(row)) {
            let Some(item) = focus::id(row) else { continue };
            for version in Grid::versions(row) {
                self.proceed()?;
                if self.done.contains(&(item, version)) {
                    continue;
                }
                if self.saved(item, version).is_none() {
                    let started = Instant::now();
                    match self.scan(server, row, item, version) {
                        // Without the models no other film can succeed either.
                        Err(error @ (Unready::Closed | Unready::Off | Unready::Model)) => {
                            return Err(error);
                        }
                        // Leave the server alone, then go on. The next walk
                        // comes back to this film.
                        Err(Unready::Later) => {
                            self.pause(Duration::from_secs(300));
                            continue;
                        }
                        // Try this film again in the next session.
                        Ok(_) | Err(Unready::Never) => {}
                    }
                    // There is no hurry: an open film is answered within
                    // seconds anyway. Work a fifth of the time.
                    self.pause((started.elapsed() * 4).min(Duration::from_secs(600)));
                }
                self.done.insert((item, version));
            }
        }
        Ok((rows.len() >= PAGE).then_some(offset + PAGE))
    }

    fn film(
        &mut self,
        server: &Server,
        item: Uuid,
        version: Uuid,
    ) -> Result<Option<Scenes>, Unready> {
        if let Some(scenes) = self.saved(item, version) {
            return Ok(Some(scenes));
        }
        if self.done.contains(&(item, version)) {
            return Ok(None);
        }
        self.proceed()?;
        let reply = server.get(
            "/Items",
            &[
                ("ids", &item.simple().to_string()),
                ("fields", FIELDS),
                ("enableImages", "false"),
                ("enableUserData", "false"),
            ],
        )?;
        let row = reply["Items"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| focus::id(row) == Some(item)))
            .ok_or(Failure::InvalidReply)?;
        let scenes = self.scan(server, row, item, version)?;
        self.done.insert((item, version));
        Ok(scenes)
    }

    fn scan(
        &mut self,
        server: &Server,
        row: &Value,
        item: Uuid,
        version: Uuid,
    ) -> Result<Option<Scenes>, Unready> {
        let Some(grid) = Grid::of(row, version) else {
            return Ok(None);
        };
        let people = focus::actors(row);
        if people.is_empty() {
            return Ok(None);
        }
        if self.engine.is_none() {
            let bytes = self.fetch(|wanted| model(&self.directory, &self.model_url, wanted))?;
            self.engine = Some(Engine::new(&bytes).map_err(broken)?);
        }
        let mut engine = self.engine.take().ok_or(Unready::Never)?;
        let scenes = self.compare(server, item, version, &grid, people, &mut engine);
        self.engine = Some(engine);
        let scenes = scenes?;
        // A full disk only means the same film is prepared again later.
        let _ = serde_json::to_vec(&scenes).map(|bytes| save(&self.path(item, version), &bytes));
        Ok(Some(scenes))
    }

    /// Get the model with `load`, which asks now and then whether it is still wanted.
    fn fetch(
        &self,
        load: impl FnOnce(&dyn Fn() -> bool) -> Option<Vec<u8>>,
    ) -> Result<Vec<u8>, Unready> {
        // Kept from the moment that ended it: by now it may be on again.
        let off = Cell::new(false);
        let wanted = || {
            off.set(off.get() || self.switched_off());
            !off.get() && self.free() && self.server().is_some()
        };
        load(&wanted).ok_or(if off.get() {
            Unready::Off
        } else {
            Unready::Model
        })
    }

    fn compare(
        &self,
        server: &Server,
        item: Uuid,
        version: Uuid,
        grid: &Grid,
        people: Vec<Uuid>,
        engine: &mut Engine,
    ) -> Result<Scenes, Unready> {
        let mut cast: Vec<Option<Signature>> = Vec::new();
        for person in &people {
            self.proceed()?;
            cast.push(match portrait(server, *person).map_err(Unready::from) {
                Ok(image) => signature(engine, &image).map_err(broken)?,
                // Many people simply have no portrait.
                Err(Unready::Never) => None,
                // An outage must not be stored as a cast without portraits.
                Err(error) => return Err(error),
            });
        }
        let mut frames = Vec::new();
        if cast.iter().any(Option::is_some) {
            for index in 0..grid.sheets() {
                let sheet = self.preview(server, item, version, grid, index)?;
                for (frame, image) in grid.cells(&sheet, index) {
                    self.proceed()?;
                    let mut seen = recognize(engine, &image, &cast).map_err(broken)?;
                    seen.sort_unstable();
                    seen.dedup();
                    if !seen.is_empty() {
                        frames.push((frame, seen));
                    }
                }
            }
        }
        Ok(Scenes {
            schema: SCHEMA,
            interval: grid.seconds(),
            people,
            frames,
        })
    }

    fn preview(
        &self,
        server: &Server,
        item: Uuid,
        version: Uuid,
        grid: &Grid,
        index: u32,
    ) -> Result<image::DynamicImage, Unready> {
        // One slow reply must not cost the whole film.
        let switches = self.permission.switches();
        self.proceed()?;
        match grid.sheet(server, item, version, index) {
            Err(Failure::Expired) => Err(Unready::Closed),
            Err(_) => {
                if switches != self.permission.switches() {
                    return Err(Unready::Off);
                }
                self.proceed()?;
                Ok(grid.sheet(server, item, version, index)?)
            }
            Ok(sheet) => Ok(sheet),
        }
    }

    fn path(&self, item: Uuid, version: Uuid) -> PathBuf {
        let key = crate::sha256sums::sha256_hex(
            format!("{}:{}:{}", self.account, item.simple(), version.simple()).as_bytes(),
        );
        self.directory.join(format!("{key}.json"))
    }

    fn saved(&self, item: Uuid, version: Uuid) -> Option<Scenes> {
        let bytes = read(&self.path(item, version), 4 * 1024 * 1024)?;
        serde_json::from_slice::<Scenes>(&bytes)
            .ok()
            .filter(|scenes| {
                scenes.schema == SCHEMA && scenes.interval.is_finite() && scenes.interval > 0.
            })
    }
}

const FIELDS: &str = "People,Trickplay,Tags,Genres,CustomRating,ProviderIds";

fn portrait(server: &Server, person: Uuid) -> Result<image::RgbImage, Failure> {
    let bytes = super::download_artwork(server, &person.simple().to_string(), "Primary", false)?;
    image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)
        .map(|image| image.to_rgb8())
        .map_err(|_| Failure::InvalidReply)
}

fn signature(engine: &mut Engine, image: &image::RgbImage) -> TractResult<Option<Signature>> {
    let faces = engine.faces(image, 0.6)?;
    match faces.iter().max_by(|a, b| a.area().total_cmp(&b.area())) {
        Some(face) => engine.signature(image, face),
        None => Ok(None),
    }
}

/// A model that cannot run knows nothing about the film. Never store that as
/// an empty answer.
fn broken<E>(_: E) -> Unready {
    Unready::Never
}

/// The previews are small. Enlarging them first lets the detector see faces
/// further from the camera.
fn recognize(
    engine: &mut Engine,
    frame: &image::RgbImage,
    cast: &[Option<Signature>],
) -> TractResult<Vec<usize>> {
    let zoom = (960 / frame.width().max(1)).clamp(1, 3);
    let image = image::imageops::resize(
        frame,
        frame.width() * zoom,
        frame.height() * zoom,
        image::imageops::FilterType::CatmullRom,
    );
    let mut seen = Vec::new();
    // Below 24 pixels in the preview almost no face can be named, and a crowd
    // has many of them. Each comparison costs as much as finding all faces.
    let smallest = (24 * zoom) as f32;
    let faces = engine.faces(&image, 0.7)?;
    for face in faces.iter().filter(|face| face.height() >= smallest) {
        if let Some(face) = engine.signature(&image, face)?
            && let Some(person) = closest(&face, cast)
        {
            seen.push(person);
        }
    }
    Ok(seen)
}

/// Stops between two reads as soon as `wanted` says no.
fn model(directory: &Path, address: &str, wanted: impl Fn() -> bool) -> Option<Vec<u8>> {
    let path = directory.join("sface_2021dec.onnx");
    let genuine = |bytes: &Vec<u8>| crate::sha256sums::sha256_hex(bytes) == MODEL_SHA256;
    if let Some(bytes) = read(&path, MODEL_SIZE).filter(genuine) {
        return Some(bytes);
    }
    if !wanted() {
        return None;
    }
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(600)))
            .build(),
    );
    let body = agent.get(address).call().ok()?.into_body();
    let mut reader = body.into_reader().take(MODEL_SIZE + 1);
    let bytes = read_while(&mut reader, wanted)?;
    if !genuine(&bytes) {
        return None;
    }
    let _ = save(&path, &bytes);
    Some(bytes)
}

fn read_while(reader: &mut impl Read, wanted: impl Fn() -> bool) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    while wanted() {
        match reader.read(&mut chunk).ok()? {
            0 => return Some(bytes),
            count => bytes.extend_from_slice(&chunk[..count]),
        }
    }
    None
}

fn read(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let meta = path.symlink_metadata().ok()?;
    (meta.is_file() && meta.len() <= limit)
        .then(|| std::fs::read(path).ok())
        .flatten()
}

fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let directory = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(directory)?;
    let mut staging = tempfile::NamedTempFile::new_in(directory)?;
    staging.write_all(bytes)?;
    staging.persist(path)?;
    Ok(())
}

/// Memory only, so a shell may ask on every tick. The people are positions in
/// the cast that `focus` returned for the same stream.
pub fn people_on_screen(location: &str, seconds: f64) -> Option<Value> {
    let (visible, state) = match focus::on_screen(location, seconds)? {
        OnScreen::Cast(visible) => (visible, "ready"),
        OnScreen::Preparing => (Vec::new(), "preparing"),
        OnScreen::Offline => (Vec::new(), "offline"),
    };
    Some(json!({"visible": visible, "state": state}))
}

#[cfg(test)]
mod tests {
    use super::super::tests::serve_with_hook;
    use super::*;
    use std::sync::atomic::AtomicUsize;

    type Reply = (u16, Vec<u8>, &'static str);

    #[test]
    fn a_film_opened_before_the_wait_still_ends_it() {
        let seen = wakes();
        wake();
        let started = Instant::now();
        sleep(seen, Duration::from_secs(30));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn people_stay_for_a_moment_and_never_arrive_early() {
        let (ada, ben) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let scenes = Scenes {
            schema: SCHEMA,
            interval: 10.,
            people: vec![ada, ben],
            frames: vec![(3, vec![0]), (5, vec![0, 1]), (9, vec![1])],
        };
        assert!(scenes.at(29.9).is_empty());
        assert_eq!(scenes.at(30.), [ada]);
        assert_eq!(scenes.at(49.9), [ada]);
        assert_eq!(scenes.at(50.), [ada, ben]);
        assert_eq!(scenes.at(79.9), [ada, ben]);
        assert!(scenes.at(80.).is_empty());
        assert_eq!(scenes.at(90.), [ben]);
        assert!(scenes.at(f64::NAN).is_empty());
        assert!(scenes.at(-1.).is_empty());
    }

    fn film(id: u128, actors: &[u128]) -> Value {
        let actor = |id: &u128| json!({"Type":"Actor","Name":"Ada","Id":Uuid::from_u128(*id)});
        json!({"Id":Uuid::from_u128(id), "Type":"Movie", "Name":"Sky",
            "People":actors.iter().map(actor).collect::<Vec<_>>(),
            "Trickplay":{Uuid::from_u128(id).to_string():{"64":{"Width":64,"Height":32,
                "TileWidth":2,"TileHeight":2,"ThumbnailCount":4,"Interval":10000}}}})
    }

    fn page(film: Value) -> Reply {
        let body = json!({"Items":[film]}).to_string();
        (200, body.into_bytes(), "")
    }

    fn picture(width: u32, height: u32) -> Reply {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&image::RgbImage::new(width, height))
            .unwrap();
        (200, jpeg, "Content-Type: image/jpeg\r\n")
    }

    /// A worker whose models are ready. The pictures here have no faces.
    fn job(server: &Arc<Server>, directory: &Path) -> Job {
        Job {
            server: Arc::downgrade(server),
            directory: directory.to_owned(),
            account: "reader".to_owned(),
            stop: Arc::default(),
            permission: ScenePermission::default(),
            // Nobody answers here. No test may fetch the real one.
            model_url: "http://127.0.0.1:9/".to_owned(),
            engine: Some(Engine::detector_only()),
            done: HashSet::new(),
            library: None,
            film: None,
        }
    }

    fn open(server: &Arc<Server>, location: &str, id: u128) -> focus::FocusLease {
        let id = Uuid::from_u128(id);
        focus::FocusLease::register(location, Arc::downgrade(server), id, false, false, Some(id))
    }

    fn wait(what: &str, ready: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !ready() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_film_closed_midway_gives_way_to_the_next_one() {
        let folder = tempfile::tempdir().unwrap();
        let (opened, orders) = std::sync::mpsc::channel();
        let (address, calls) = serve_with_hook(
            vec![page(film(1, &[8, 9])), picture(16, 24), page(film(2, &[]))],
            move |request| {
                if request.line.contains("/Images/") {
                    opened.send(()).unwrap();
                    // Do not answer before the viewer has moved on.
                    wait("next film", || focus::on_screen("scout:next", 0.).is_some());
                }
            },
        );
        let server = Arc::new(Server::new(&address).unwrap());
        let first = open(&server, "scout:first", 1);
        let mut job = job(&server, folder.path());
        let stop = job.stop.clone();
        let worker = std::thread::spawn(move || {
            job.follow();
            job
        });
        orders.recv_timeout(Duration::from_secs(30)).unwrap();
        drop(first);
        let _second = open(&server, "scout:next", 2);
        wait("the next film is answered", || {
            focus::wanted(&server).is_none()
        });
        stop.store(true, Ordering::Release);
        wake();
        let job = worker.join().unwrap();
        let (one, two) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert!(!job.done.contains(&(one, one)));
        assert!(job.saved(one, one).is_none());
        assert!(job.done.contains(&(two, two)));
        assert_eq!(calls.join().unwrap().len(), 3);
    }

    #[test]
    fn an_outage_is_not_stored_as_a_cast_without_portraits() {
        let folder = tempfile::tempdir().unwrap();
        let id = Uuid::from_u128(1);
        let (address, calls) = serve_with_hook(
            vec![
                page(film(1, &[8, 9])),
                picture(16, 24),
                (503, vec![], ""),
                page(film(1, &[8, 9])),
                (404, vec![], ""),
                (200, b"<html>".to_vec(), "Content-Type: text/html\r\n"),
            ],
            |_| {},
        );
        let server = Arc::new(Server::new(&address).unwrap());
        let mut job = job(&server, folder.path());
        assert!(matches!(job.film(&server, id, id), Err(Unready::Later)));
        assert!(job.saved(id, id).is_none());
        assert!(job.done.is_empty());
        // Nobody in this cast has a portrait. That is an answer worth keeping.
        assert!(job.film(&server, id, id).unwrap().is_some());
        assert!(job.saved(id, id).is_some());
        calls.join().unwrap();
    }

    #[test]
    fn switching_off_stops_the_ancestry_checks_for_the_rest_of_the_page() {
        use super::super::visibility::Visibility;

        let folder = tempfile::tempdir().unwrap();
        let public = Uuid::from_u128(101);
        let private = Uuid::from_u128(102);
        let body = |value: Value| (200, value.to_string().into_bytes(), "");
        let views = body(json!({"Items":[
            {"Id":public,"Name":"Movies","Type":"CollectionFolder","CollectionType":"movies"}
        ]}));
        let rows = (1..=PAGE)
            .map(|id| film(id as u128, &[]))
            .collect::<Vec<_>>();
        let list = body(json!({"Items":rows}));
        let ancestor = body(json!([{"Id":public,"Type":"CollectionFolder"}]));
        let replies = [views, list]
            .into_iter()
            .chain(std::iter::repeat_n(ancestor, PAGE))
            .collect();
        let permission = ScenePermission::default();
        let switch = permission.clone();
        let checked = Arc::new(AtomicUsize::new(0));
        let count = checked.clone();
        let (address, _calls) = serve_with_hook(replies, move |request| {
            if request.line.contains("/Ancestors") {
                count.fetch_add(1, Ordering::AcqRel);
                switch.allow(false);
            }
        });
        let server = Arc::new(Server::new(&address).unwrap());
        let policy =
            Visibility::load(&server, false, vec![private.to_string()], None, true).unwrap();
        assert!(server.set_visibility(policy).is_ok());
        let mut job = job(&server, folder.path());
        job.permission = permission;
        let result = job.sweep(&server, 0);
        let checked = checked.load(Ordering::Acquire);
        assert!((1..=4).contains(&checked), "{checked} ancestry requests");
        assert!(matches!(result, Err(Unready::Off)), "{result:?}");
    }

    #[test]
    fn switching_off_during_a_failed_preview_prevents_its_retry() {
        let folder = tempfile::tempdir().unwrap();
        let item = Uuid::from_u128(1);
        let grid = Grid::of(&film(1, &[]), item).unwrap();
        let permission = ScenePermission::default();
        let switch = permission.clone();
        let previews = Arc::new(AtomicUsize::new(0));
        let count = previews.clone();
        let (address, _calls) =
            serve_with_hook(vec![(503, vec![], ""), picture(128, 64)], move |request| {
                assert!(request.line.contains("/Trickplay/"));
                count.fetch_add(1, Ordering::AcqRel);
                switch.allow(false);
            });
        let server = Arc::new(Server::new(&address).unwrap());
        let mut job = job(&server, folder.path());
        job.permission = permission;
        let result = job.preview(&server, item, item, &grid, 0);
        assert_eq!(previews.load(Ordering::Acquire), 1);
        assert!(matches!(result, Err(Unready::Off)));
    }

    #[test]
    fn an_open_film_rests_before_it_asks_a_failing_server_again() {
        let folder = tempfile::tempdir().unwrap();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        let outage = (503, vec![], "");
        // The second answer waits for a request that must not come.
        let (address, _calls) = serve_with_hook(vec![outage.clone(), outage], move |_| {
            count.fetch_add(1, Ordering::AcqRel);
        });
        let server = Arc::new(Server::new(&address).unwrap());
        let film = open(&server, "scout:outage", 1);
        let mut job = job(&server, folder.path());
        let stop = job.stop.clone();
        let worker = std::thread::spawn(move || job.follow());
        wait("first request", || asked.load(Ordering::Acquire) > 0);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(asked.load(Ordering::Acquire), 1);
        // Not given up either.
        assert!(focus::wanted(&server).is_some());
        drop(film);
        let closed = Instant::now();
        stop.store(true, Ordering::Release);
        wake();
        worker.join().unwrap();
        assert!(closed.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_library_asks_for_nothing_while_something_plays() {
        let folder = tempfile::tempdir().unwrap();
        let id = Uuid::from_u128(1);
        let permission = ScenePermission::default();
        let allowed = Turn::none();
        allowed.give(&permission, true);
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (playing, given, count) = (allowed.clone(), permission.clone(), asked.clone());
        let (address, calls) = serve_with_hook(
            // Without a portrait the next request follows within milliseconds.
            vec![(404, vec![], ""), (404, vec![], "")],
            move |_| {
                // Playback starts while the first portrait is on its way.
                if count.fetch_add(1, Ordering::AcqRel) == 0 {
                    playing.give(&given, false);
                }
            },
        );
        let server = Arc::new(Server::new(&address).unwrap());
        let mut job = job(&server, folder.path());
        job.permission = permission.clone();
        job.library = Some(allowed.clone());
        let row = film(1, &[8, 9]);
        let host = server.clone();
        let worker = std::thread::spawn(move || job.scan(&host, &row, id, id).unwrap().is_some());
        wait("first portrait", || asked.load(Ordering::Acquire) > 0);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(asked.load(Ordering::Acquire), 1);
        allowed.give(&permission, true);
        wake();
        assert!(worker.join().unwrap());
        assert_eq!(calls.join().unwrap().len(), 2);
    }

    /// The worker holds the server only while it works on something.
    fn wait_until_it_rests(server: &Arc<Server>) {
        wait("the worker rests", || Arc::strong_count(server) == 1);
    }

    fn turn(permission: &ScenePermission) -> Turn {
        let turn = Turn::none();
        turn.give(permission, true);
        turn
    }

    #[test]
    fn switched_off_and_on_the_library_waits_for_the_next_word_of_the_shell() {
        let folder = tempfile::tempdir().unwrap();
        let server = Arc::new(Server::new("http://127.0.0.1:9/").unwrap());
        let mut job = job(&server, folder.path());
        let turn = turn(&job.permission);
        job.library = Some(turn.clone());
        assert!(turn.holds(&job.permission) && !job.switched_off());
        job.permission.allow(false);
        job.permission.allow(true);
        // Something may play by now, which the shell had no reason to say.
        assert!(!turn.holds(&job.permission) && !job.free());
        assert!(job.switched_off());
        turn.give(&job.permission, false);
        assert!(!job.free() && !job.switched_off());
        turn.give(&job.permission, true);
        assert!(turn.holds(&job.permission));
    }

    #[test]
    fn switched_off_and_on_as_the_download_stops_is_not_an_outage() {
        let folder = tempfile::tempdir().unwrap();
        let server = Arc::new(Server::new("http://127.0.0.1:9/").unwrap());
        let mut job = job(&server, folder.path());
        for library in [false, true] {
            job.library = library.then(|| turn(&job.permission));
            let answer = job.fetch(|wanted| {
                job.permission.allow(false);
                assert!(!wanted());
                job.permission.allow(true);
                None
            });
            assert!(matches!(answer, Err(Unready::Off)), "library: {library}");
        }
        job.library = None;
        // An outage is still one, also after an earlier off and on.
        assert!(matches!(job.fetch(|_| None), Err(Unready::Model)));
    }

    #[test]
    fn switched_off_the_models_leave_the_memory() {
        for library in [false, true] {
            let folder = tempfile::tempdir().unwrap();
            let permission = ScenePermission::default();
            let (switch, mut asked) = (permission.clone(), 0);
            let (address, calls) =
                serve_with_hook(vec![page(film(1, &[8, 9])), (404, vec![], "")], move |_| {
                    asked += 1;
                    if asked == 2 {
                        switch.allow(false);
                    }
                });
            let server = Arc::new(Server::new(&address).unwrap());
            let _film = (!library).then(|| open(&server, "scout:memory", 1));
            let mut job = job(&server, folder.path());
            job.permission = permission.clone();
            job.library = library.then(|| turn(&permission));
            assert!(job.engine.is_some());
            let stop = job.stop.clone();
            let worker = std::thread::spawn(move || {
                if library {
                    job.walk()
                } else {
                    job.follow()
                }
                job
            });
            wait("switched off", || !permission.is_given());
            wait_until_it_rests(&server);
            stop.store(true, Ordering::Release);
            wake();
            assert!(
                worker.join().unwrap().engine.is_none(),
                "library: {library}"
            );
            assert_eq!(calls.join().unwrap().len(), 2);
        }
    }

    /// The walk is over the film when it notices, so no request and no frame tells it.
    #[test]
    fn switched_off_at_the_end_of_a_film_the_library_walk_rests_without_the_models() {
        let mut full: Vec<_> = (2..=PAGE as u128)
            .map(|id| json!({"Id":Uuid::from_u128(id), "Type":"Movie", "Name":"Sky"}))
            .collect();
        full.push(film(1, &[8]));
        for (what, films, status) in [
            ("the server fails", vec![film(1, &[8])], 503),
            ("the last film of a full page", full, 404),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let permission = ScenePermission::default();
            let (switch, mut asked) = (permission.clone(), 0);
            let list = json!({"Items":films}).to_string().into_bytes();
            let (address, calls) =
                serve_with_hook(vec![(200, list, ""), (status, vec![], "")], move |_| {
                    asked += 1;
                    if asked == 2 {
                        switch.allow(false);
                    }
                });
            let server = Arc::new(Server::new(&address).unwrap());
            let mut job = job(&server, folder.path());
            job.permission = permission.clone();
            job.library = Some(turn(&permission));
            let stop = job.stop.clone();
            let worker = std::thread::spawn(move || {
                job.walk();
                job
            });
            wait("switched off", || !permission.is_given());
            wait_until_it_rests(&server);
            stop.store(true, Ordering::Release);
            wake();
            assert!(worker.join().unwrap().engine.is_none(), "{what}");
            assert_eq!(calls.join().unwrap().len(), 2, "{what}");
        }
    }

    #[test]
    fn switched_off_and_on_a_new_try_begins_at_once_and_is_no_longer_offline() {
        let folder = tempfile::tempdir().unwrap();
        let (sent, states) = std::sync::mpsc::channel();
        let (address, calls) =
            serve_with_hook(vec![page(film(1, &[8])), page(film(1, &[]))], move |_| {
                let state = focus::on_screen("scout:again", 0.);
                sent.send(matches!(state, Some(OnScreen::Preparing)))
                    .unwrap();
            });
        let server = Arc::new(Server::new(&address).unwrap());
        let _film = open(&server, "scout:again", 1);
        let mut job = job(&server, folder.path());
        // Nobody has the model.
        job.engine = None;
        let (stop, permission) = (job.stop.clone(), job.permission.clone());
        let worker = std::thread::spawn(move || job.follow());
        assert!(states.recv_timeout(Duration::from_secs(30)).unwrap());
        wait("offline", || {
            matches!(focus::on_screen("scout:again", 0.), Some(OnScreen::Offline))
        });
        permission.allow(false);
        permission.allow(true);
        // Well before the rest after a failure is over.
        assert!(
            states.recv_timeout(RETRY / 3).expect("it goes on resting"),
            "still said to be offline"
        );
        wait("answered", || focus::wanted(&server).is_none());
        stop.store(true, Ordering::Release);
        wake();
        worker.join().unwrap();
        assert_eq!(calls.join().unwrap().len(), 2);
    }

    #[test]
    fn switched_off_nothing_is_asked_for() {
        let folder = tempfile::tempdir().unwrap();
        let (address, _calls) = serve_with_hook(vec![(503, vec![], "")], |request| {
            panic!("asked for {}", request.line)
        });
        let server = Arc::new(Server::new(&address).unwrap());
        let mut job = job(&server, folder.path());
        job.permission.allow(false);
        let id = Uuid::from_u128(1);
        assert!(matches!(job.film(&server, id, id), Err(Unready::Off)));
        job.library = Some(turn(&job.permission));
        assert!(matches!(job.sweep(&server, 0), Err(Unready::Off)));
    }

    #[test]
    fn switched_off_an_open_film_is_left_alone_and_goes_on_when_it_is_on_again() {
        let folder = tempfile::tempdir().unwrap();
        let permission = ScenePermission::default();
        let (switch, mut asked) = (permission.clone(), 0);
        let (address, calls) = serve_with_hook(
            vec![
                page(film(1, &[8, 9])),
                picture(16, 24),
                // The models have left the memory. Without a cast none is needed.
                page(film(1, &[])),
            ],
            move |_| {
                asked += 1;
                // The viewer switches it off while the first portrait is on its way.
                if asked == 2 {
                    switch.allow(false);
                }
            },
        );
        let server = Arc::new(Server::new(&address).unwrap());
        let _film = open(&server, "scout:switch", 1);
        let mut job = job(&server, folder.path());
        job.permission = permission.clone();
        let stop = job.stop.clone();
        let worker = std::thread::spawn(move || job.follow());
        wait("switched off", || !permission.is_given());
        wait_until_it_rests(&server);
        // Neither answered nor given up.
        assert!(focus::wanted(&server).is_some());
        permission.allow(true);
        wait("the open film is answered", || {
            focus::wanted(&server).is_none()
        });
        assert_eq!(calls.join().unwrap().len(), 3);
        stop.store(true, Ordering::Release);
        wake();
        worker.join().unwrap();
    }

    #[test]
    fn switched_off_the_library_walk_rests_and_takes_up_the_same_film_later() {
        let folder = tempfile::tempdir().unwrap();
        let permission = ScenePermission::default();
        let (switch, mut asked) = (permission.clone(), 0);
        let (address, calls) = serve_with_hook(
            vec![
                page(film(1, &[8, 9])),
                (404, vec![], ""),
                // The models have left the memory. Without a cast none is needed.
                page(film(1, &[])),
            ],
            move |_| {
                asked += 1;
                if asked == 2 {
                    switch.allow(false);
                }
            },
        );
        let server = Arc::new(Server::new(&address).unwrap());
        let mut job = job(&server, folder.path());
        let turn = turn(&permission);
        job.library = Some(turn.clone());
        job.permission = permission.clone();
        let stop = job.stop.clone();
        let worker = std::thread::spawn(move || job.walk());
        wait("switched off", || !permission.is_given());
        wait_until_it_rests(&server);
        assert!(std::fs::read_dir(folder.path()).unwrap().next().is_none());
        permission.allow(true);
        // The shell lets it go on.
        turn.give(&permission, true);
        wake();
        assert_eq!(calls.join().unwrap().len(), 3);
        stop.store(true, Ordering::Release);
        wake();
        worker.join().unwrap();
    }

    /// Stands in for GitHub: as long as the real recognizer. The first part goes out at once,
    /// the rest when `go` says so, until the reader leaves.
    fn recognizer(
        sent: std::sync::mpsc::Sender<bool>,
        go: std::sync::mpsc::Receiver<()>,
    ) -> String {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = format!("http://{}/model", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {MODEL_SIZE}\r\n\r\n");
                let part = vec![7; 64 * 1024];
                let mut ends = stream.write_all(head.as_bytes()).is_err();
                let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                let mut left = MODEL_SIZE as usize;
                while !ends && left > 0 {
                    let count = left.min(part.len());
                    ends = stream.write_all(&part[..count]).is_err();
                    if left == MODEL_SIZE as usize
                        && (sent.send(false).is_err() || go.recv().is_err())
                    {
                        return;
                    }
                    left -= count;
                }
                // Whether the reader left before the end.
                if sent.send(ends).is_err() {
                    return;
                }
            }
        });
        address
    }

    #[test]
    fn switched_off_a_download_stops_and_starts_again_later() {
        let folder = tempfile::tempdir().unwrap();
        let row = page(film(1, &[8]));
        let (address, calls) = serve_with_hook(vec![row.clone(), row], |_| {});
        let server = Arc::new(Server::new(&address).unwrap());
        let _film = open(&server, "scout:download", 1);
        let (sent, news) = std::sync::mpsc::channel();
        let (more, go) = std::sync::mpsc::channel();
        let mut job = job(&server, folder.path());
        job.engine = None;
        job.model_url = recognizer(sent, go);
        let (stop, permission) = (job.stop.clone(), job.permission.clone());
        let worker = std::thread::spawn(move || job.follow());
        let next = || news.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(!next(), "the download has begun");
        permission.allow(false);
        more.send(()).unwrap();
        assert!(next(), "the download went on to its end");
        wait_until_it_rests(&server);
        // Not «offline»: the network is not what is missing.
        assert!(matches!(
            focus::on_screen("scout:download", 0.),
            Some(OnScreen::Preparing)
        ));
        permission.allow(true);
        assert!(!next(), "it begins again for the film that is still open");
        stop.store(true, Ordering::Release);
        wake();
        drop(more);
        worker.join().unwrap();
        calls.join().unwrap();
    }

    #[test]
    fn a_download_stops_when_nobody_waits_for_it() {
        let reads = std::cell::Cell::new(0);
        let mut endless = std::io::repeat(7);
        let answer = read_while(&mut endless, || {
            reads.set(reads.get() + 1);
            reads.get() < 4
        });
        assert!(answer.is_none());
        assert_eq!(read_while(&mut &b"model"[..], || true).unwrap(), b"model");
    }

    /// Run by hand with the same folder: how long signing out and quitting
    /// wait for the workers, and when the workers themselves are gone.
    #[test]
    fn leaving_when_provided() {
        let Ok(folder) = std::env::var("OKP_FACE_SAMPLE") else {
            return;
        };
        let folder = Path::new(&folder);
        let sheet = std::fs::read(folder.join("sheets/0.jpg")).unwrap();
        let portrait = std::fs::read(folder.join("portraits/0.jpg")).unwrap();
        let mut row = film(1, &[8]);
        let mut grid: Value =
            serde_json::from_slice(&std::fs::read(folder.join("grid.json")).unwrap()).unwrap();
        grid["ThumbnailCount"] = json!(100);
        row["Trickplay"] = json!({Uuid::from_u128(1).to_string():{"320":grid}});
        for downloading in [true, false] {
            for delay in [50, 300, 1500, 3000] {
                let root = tempfile::tempdir().unwrap();
                let mut replies = vec![page(row.clone())];
                if !downloading {
                    let cache = root.path().join("jellyfin-scenes-v1");
                    std::fs::create_dir_all(&cache).unwrap();
                    std::fs::copy(folder.join("sface.onnx"), cache.join("sface_2021dec.onnx"))
                        .unwrap();
                    replies.push((200, portrait.clone(), "Content-Type: image/jpeg\r\n"));
                    replies.push((200, sheet.clone(), "Content-Type: image/jpeg\r\n"));
                }
                let (sent, ready) = std::sync::mpsc::channel();
                let last = replies.len();
                let mut count = 0;
                let (address, calls) = serve_with_hook(replies, move |_| {
                    count += 1;
                    if count == last {
                        sent.send(()).unwrap();
                    }
                });
                let server = Arc::new(Server::new(&address).unwrap());
                let lease = open(&server, "scout:leaving", 1);
                let scout =
                    Scout::start(&server, root.path(), "reader", &ScenePermission::default())
                        .unwrap();
                ready.recv_timeout(Duration::from_secs(60)).unwrap();
                std::thread::sleep(Duration::from_millis(delay));
                let stop = scout.stop.clone();
                let busy = Arc::strong_count(&stop) - 2;
                let left = Instant::now();
                drop(scout);
                let waited = left.elapsed();
                drop(lease);
                wait("workers end", || Arc::strong_count(&stop) == 1);
                println!(
                    "downloading={downloading} after {delay} ms, workers {busy}: left in {:.3} ms, workers gone in {:.0} ms",
                    waited.as_secs_f64() * 1e3,
                    left.elapsed().as_secs_f64() * 1e3
                );
                calls.join().unwrap();
            }
        }
    }

    /// Run by hand on real previews: `portraits/N.jpg`, `sheets/N.jpg`,
    /// `grid.json` and the recognizer in one folder.
    #[test]
    fn sample_when_provided() {
        let Ok(folder) = std::env::var("OKP_FACE_SAMPLE") else {
            return;
        };
        let folder = Path::new(&folder);
        let open = |path: PathBuf| image::open(path).map(|image| image.to_rgb8());
        let grid: Grid =
            serde_json::from_slice(&std::fs::read(folder.join("grid.json")).unwrap()).unwrap();
        let mut engine = Engine::new(&std::fs::read(folder.join("sface.onnx")).unwrap()).unwrap();
        let cast: Vec<_> = (0..)
            .map_while(|n| open(folder.join(format!("portraits/{n}.jpg"))).ok())
            .map(|image| signature(&mut engine, &image).unwrap())
            .collect();
        assert!(cast.iter().all(Option::is_some));
        let started = Instant::now();
        let mut count = 0;
        for index in 0..grid.sheets() {
            let Ok(sheet) = image::open(folder.join(format!("sheets/{index}.jpg"))) else {
                break;
            };
            for (frame, image) in grid.cells(&sheet, index) {
                count += 1;
                println!(
                    "frame {frame} {:?}",
                    recognize(&mut engine, &image, &cast).unwrap()
                );
            }
        }
        println!("{count} frames in {:.1} s", started.elapsed().as_secs_f32());
    }
}
