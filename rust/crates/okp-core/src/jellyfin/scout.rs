//! Prepare who is on screen in each film ahead of time. One quiet worker walks
//! the signed-in library, compares cast portraits with the seek previews that
//! Jellyfin already made, and keeps the answer as a small file on this
//! computer. Playback only reads that answer. Nothing is sent anywhere, and
//! the film itself is never opened.

use super::faces::{Engine, Signature, closest};
use super::focus;
use super::server::{Failure, Server};
use super::trickplay::Grid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::Duration;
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

static WAKE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// A film has been opened. It goes ahead of the rest of the library.
pub(super) fn wake() {
    WAKE.1.notify_all();
}

pub(super) struct Scout {
    stop: Arc<AtomicBool>,
}

impl Drop for Scout {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        wake();
    }
}

impl Scout {
    pub(super) fn start(server: &Arc<Server>, root: &Path, account: &str) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut job = Job {
            server: Arc::downgrade(server),
            directory: root.join("jellyfin-scenes-v1"),
            account: account.to_owned(),
            stop: stop.clone(),
            engine: None,
            done: HashSet::new(),
        };
        std::thread::Builder::new()
            .name("film-scenes".into())
            .spawn(move || {
                job.run();
            })
            .ok()?;
        Some(Self { stop })
    }
}

/// Playback and the interface always win over this worker. The library can
/// take hours, so it stays in the background and off the fast cores. A film
/// that someone has just opened is worth more.
fn yield_to_playback(opened: bool) {
    #[cfg(target_os = "macos")]
    // SAFETY: changes only the calling thread, which this module just started.
    unsafe {
        let class = if opened {
            libc::qos_class_t::QOS_CLASS_UTILITY
        } else {
            libc::qos_class_t::QOS_CLASS_BACKGROUND
        };
        libc::pthread_set_qos_class_self_np(class, 0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: on Linux a zero id means the calling thread only. An ordinary
    // process may not raise its priority again, so both cases share one.
    unsafe {
        let _ = opened;
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 19);
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = opened;
}

struct Job {
    server: Weak<Server>,
    directory: PathBuf,
    account: String,
    stop: Arc<AtomicBool>,
    engine: Option<Engine>,
    /// Looked at in this session, including films without previews.
    done: HashSet<(Uuid, Uuid)>,
}

impl Job {
    fn run(&mut self) {
        let mut next = 0;
        while let Some(server) = self.server() {
            if let Some(wanted) = focus::wanted(&server) {
                yield_to_playback(true);
                let ready = self.film(&server, wanted.item, wanted.version);
                focus::prepared(&wanted, ready.unwrap_or(None).map(Arc::new));
                continue;
            }
            // Leave the network and the processor to a film that is playing.
            if focus::watching() {
                self.rest(server, Duration::from_secs(30));
                continue;
            }
            yield_to_playback(false);
            match self.sweep(&server, next) {
                Ok(Some(offset)) => next = offset,
                Ok(None) => {
                    next = 0;
                    self.rest(server, Duration::from_secs(3600));
                }
                Err(Failure::Expired) => return,
                Err(_) => self.rest(server, Duration::from_secs(300)),
            }
        }
    }

    fn server(&self) -> Option<Arc<Server>> {
        self.server
            .upgrade()
            .filter(|server| !server.stopped() && !self.stop.load(Ordering::Acquire))
    }

    /// Wait without keeping a signed-out session alive.
    fn rest(&self, server: Arc<Server>, time: Duration) {
        drop(server);
        let guard = WAKE.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.stop.load(Ordering::Acquire) {
            let _ = WAKE.1.wait_timeout(guard, time);
        }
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
                if focus::watching() {
                    return Ok(Some(offset));
                }
                if !self.done.contains(&(item, version)) {
                    if self.saved(item, version).is_none() {
                        match self.scan(server, row, item, version) {
                            Err(Failure::Expired) => return Err(Failure::Expired),
                            // Without the models no other film can succeed either.
                            Err(error) if self.engine.is_none() => return Err(error),
                            // Try this film again in the next session.
                            _ => {}
                        }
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
        let stop = self.stop.clone();
        let stopped = || server.stopped() || stop.load(Ordering::Acquire);
        let engine = self.engine.as_mut().ok_or(Failure::Unavailable)?;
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
                let sheet = grid.sheet(server, item, version, index)?;
                for (frame, image) in grid.cells(&sheet, index) {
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
        let scenes = Scenes {
            schema: SCHEMA,
            interval: grid.seconds(),
            people,
            frames,
        };
        // A full disk only means the same film is prepared again later.
        let _ = serde_json::to_vec(&scenes).map(|bytes| save(&self.path(item, version), &bytes));
        Ok(Some(scenes))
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
    for face in engine.faces(&image, 0.7)? {
        if let Some(face) = engine.signature(&image, &face)?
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
    let (visible, preparing) = focus::on_screen(location, seconds)?;
    Some(json!({"visible": visible, "preparing": preparing}))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let started = std::time::Instant::now();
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
