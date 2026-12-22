//! Prepare who is on screen in each film ahead of time. A quiet worker walks
//! the signed-in library, compares cast portraits with the seek previews that
//! Jellyfin already made, and keeps the answer as a small file on this
//! computer. Playback only reads that answer. Nothing is sent anywhere, and
//! the film itself is never opened.

use super::faces::{Engine, Signature, closest};
use super::focus::{self, OnScreen};
use super::server::{Failure, Server};
use super::trickplay::Grid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};
use tract_onnx::prelude::TractResult;
use uuid::Uuid;

/// Raise when the matching changes, so old answers are prepared again.
const SCHEMA: u8 = 1;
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

pub(super) struct Scout {
    stop: Arc<AtomicBool>,
    library: Arc<AtomicBool>,
}

impl Drop for Scout {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        wake();
    }
}

impl Scout {
    pub(super) fn start(server: &Arc<Server>, root: &Path, account: &str) -> Option<Self> {
        // Owns the flag first: a failed second start then stops the first.
        let scout = Self {
            stop: Arc::new(AtomicBool::new(false)),
            library: Arc::new(AtomicBool::new(false)),
        };
        // A film on screen must never wait for its turn behind the library.
        for (name, library) in [("open-film", false), ("film-scenes", true)] {
            let mut job = Job {
                server: Arc::downgrade(server),
                directory: root.join("jellyfin-scenes-v1"),
                account: account.to_owned(),
                stop: scout.stop.clone(),
                engine: None,
                done: HashSet::new(),
                library: library.then(|| scout.library.clone()),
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

    /// Off by default and on battery power. An open film is always answered.
    pub(super) fn prepare_library(&self, allowed: bool) {
        if self.library.swap(allowed, Ordering::AcqRel) != allowed {
            wake();
        }
    }
}

/// Playback and the interface always win over these workers. The library has
/// all day, so macOS keeps it on the efficient cores.
fn yield_to_playback(library: bool) {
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
        let _ = library;
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 19);
    }
}

struct Job {
    server: Weak<Server>,
    directory: PathBuf,
    account: String,
    stop: Arc<AtomicBool>,
    engine: Option<Engine>,
    /// Looked at in this session, including films without previews.
    done: HashSet<(Uuid, Uuid)>,
    /// Set for the library walk: whether it may work now.
    library: Option<Arc<AtomicBool>>,
}

impl Job {
    /// Answer for each film as it opens.
    fn follow(&mut self) {
        loop {
            let seen = wakes();
            let Some(server) = self.server() else { return };
            if let Some(wanted) = focus::wanted(&server) {
                match self.film(&server, wanted.item, wanted.version) {
                    // Try again while the film is open: the network may return.
                    Err(Failure::Unavailable) if self.engine.is_none() => {
                        focus::offline(&wanted);
                        drop((wanted, server));
                        sleep(seen, Duration::from_secs(30));
                    }
                    ready => focus::prepared(&wanted, ready.unwrap_or(None).map(Arc::new)),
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
                Err(Failure::Expired) => return,
                Err(_) => Duration::from_secs(300),
            };
            self.engine = None;
            drop(server);
            self.pause(time);
        }
    }

    /// Wait the full time, unless the session ends.
    fn pause(&self, time: Duration) {
        let end = Instant::now() + time;
        loop {
            let seen = wakes();
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || self.server().is_none() {
                return;
            }
            sleep(seen, left);
        }
    }

    /// Leave the network and the processor to a film that is playing, and the
    /// battery to its owner.
    fn make_way(&self) {
        let Some(allowed) = &self.library else { return };
        loop {
            let seen = wakes();
            let free = allowed.load(Ordering::Acquire) && !focus::watching();
            if free || self.server().is_none() {
                return;
            }
            sleep(seen, Duration::from_secs(600));
        }
    }

    fn server(&self) -> Option<Arc<Server>> {
        self.server
            .upgrade()
            .filter(|server| !server.stopped() && !self.stop.load(Ordering::Acquire))
    }

    /// Prepare one page of films, the recently watched first.
    fn sweep(&mut self, server: &Server, offset: usize) -> Result<Option<usize>, Failure> {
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
        let visibility = server.visibility()?;
        visibility.prepare(server, &rows[..rows.len().min(PAGE)])?;
        for row in rows.iter().take(PAGE).filter(|row| visibility.permits(row)) {
            let Some(item) = focus::id(row) else { continue };
            for version in Grid::versions(row) {
                if self.server().is_none() {
                    return Err(Failure::Expired);
                }
                self.make_way();
                if !self.done.contains(&(item, version)) {
                    if self.saved(item, version).is_none() {
                        let started = Instant::now();
                        match self.scan(server, row, item, version) {
                            Err(Failure::Expired) => return Err(Failure::Expired),
                            // Without the models no other film can succeed either.
                            Err(error) if self.engine.is_none() => return Err(error),
                            // Try this film again in the next session.
                            _ => {}
                        }
                        // There is no hurry: an open film is answered within
                        // seconds anyway. Work a fifth of the time.
                        self.pause((started.elapsed() * 4).min(Duration::from_secs(600)));
                    }
                    self.done.insert((item, version));
                }
            }
        }
        Ok((rows.len() >= PAGE).then_some(offset + PAGE))
    }

    fn film(
        &mut self,
        server: &Server,
        item: Uuid,
        version: Uuid,
    ) -> Result<Option<Scenes>, Failure> {
        if let Some(scenes) = self.saved(item, version) {
            return Ok(Some(scenes));
        }
        if self.done.contains(&(item, version)) {
            return Ok(None);
        }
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
    ) -> Result<Option<Scenes>, Failure> {
        let Some(grid) = Grid::of(row, version) else {
            return Ok(None);
        };
        let people = focus::actors(row);
        if people.is_empty() {
            return Ok(None);
        }
        if self.engine.is_none() {
            let bytes = model(&self.directory).ok_or(Failure::Unavailable)?;
            self.engine = Some(Engine::new(&bytes).map_err(broken)?);
        }
        let mut engine = self.engine.take().ok_or(Failure::Unavailable)?;
        let scenes = self.compare(server, item, version, &grid, people, &mut engine);
        self.engine = Some(engine);
        let scenes = scenes?;
        // A full disk only means the same film is prepared again later.
        let _ = serde_json::to_vec(&scenes).map(|bytes| save(&self.path(item, version), &bytes));
        Ok(Some(scenes))
    }

    fn compare(
        &self,
        server: &Server,
        item: Uuid,
        version: Uuid,
        grid: &Grid,
        people: Vec<Uuid>,
        engine: &mut Engine,
    ) -> Result<Scenes, Failure> {
        let stopped = || server.stopped() || self.stop.load(Ordering::Acquire);
        let mut cast: Vec<Option<Signature>> = Vec::new();
        for person in &people {
            if stopped() {
                return Err(Failure::Expired);
            }
            cast.push(match portrait(server, *person) {
                Ok(image) => signature(engine, &image).map_err(broken)?,
                Err(Failure::Expired) => return Err(Failure::Expired),
                Err(_) => None,
            });
        }
        let mut frames = Vec::new();
        if cast.iter().any(Option::is_some) {
            for index in 0..grid.sheets() {
                if stopped() {
                    return Err(Failure::Expired);
                }
                // One slow reply must not cost the whole film.
                let sheet = match grid.sheet(server, item, version, index) {
                    Err(Failure::Expired) => return Err(Failure::Expired),
                    Err(_) => grid.sheet(server, item, version, index)?,
                    Ok(sheet) => sheet,
                };
                for (frame, image) in grid.cells(&sheet, index) {
                    self.make_way();
                    if stopped() {
                        return Err(Failure::Expired);
                    }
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
fn broken<E>(_: E) -> Failure {
    Failure::Unavailable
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

fn model(directory: &Path) -> Option<Vec<u8>> {
    let path = directory.join("sface_2021dec.onnx");
    let genuine = |bytes: &Vec<u8>| crate::sha256sums::sha256_hex(bytes) == MODEL_SHA256;
    if let Some(bytes) = read(&path, MODEL_SIZE).filter(genuine) {
        return Some(bytes);
    }
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(600)))
            .build(),
    );
    let mut bytes = Vec::new();
    agent
        .get(MODEL_URL)
        .call()
        .ok()?
        .into_body()
        .into_reader()
        .take(MODEL_SIZE + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if !genuine(&bytes) {
        return None;
    }
    let _ = save(&path, &bytes);
    Some(bytes)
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
    use super::*;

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
