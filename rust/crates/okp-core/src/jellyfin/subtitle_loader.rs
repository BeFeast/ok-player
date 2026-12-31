//! The subtitle files that lie beside an open film on the server, one after another.
//!
//! libmpv reads only the film. A shell calls [`SubtitleLoader::begin`] when the engine has loaded
//! one, asks for [`SubtitleLoader::next_file`] with each poll and adds that file to the engine, without
//! choosing it. A file lives as long as its film is open: libmpv and the search in the
//! text read it again.

use super::subtitles;
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long the engine may take for one file before the next is given to it all the same.
const ENGINE_WAIT: Duration = Duration::from_secs(2);

/// The title that the track gets in the engine begins with this: the labels know it by that.
pub const SUBTITLE_TITLE: &str = "Jellyfin";

/// The title for the engine. It carries the name that the film lists the file under.
#[must_use]
pub fn server_subtitle_title(name: Option<&str>) -> String {
    match name.map(str::trim) {
        Some(name) if !name.is_empty() => format!("{SUBTITLE_TITLE} · {name}"),
        _ => SUBTITLE_TITLE.to_owned(),
    }
}

/// The name in such a title, empty when it has none. None for a track that is not the server's.
#[must_use]
pub fn server_subtitle_name(title: &str) -> Option<&str> {
    let rest = title.strip_prefix(SUBTITLE_TITLE)?;
    if rest.is_empty() {
        return Some(rest);
    }
    rest.strip_prefix(" · ")
}

const FILE_PREFIX: &str = ".okp-server-subtitle-";

/// A subtitle of the server on the disk, readable for this user only. It is deleted with this.
#[derive(Debug)]
pub(crate) struct SubtitleFile {
    path: tempfile::TempPath,
    /// Locked for as long as the player has the file: see [`remove_left_behind`].
    #[cfg(unix)]
    _lock: std::fs::File,
}

impl SubtitleFile {
    /// Where the next one is to be. Neither the name of the film nor that of the server gets into
    /// the file system.
    pub(crate) fn place(prefix: &str, language: &str, format: &str) -> PathBuf {
        let name = uuid::Uuid::new_v4().simple();
        std::env::temp_dir().join(format!("{prefix}{name}.{language}.{format}"))
    }

    /// Nothing may be at `path` yet.
    pub(crate) fn write(path: &Path, text: &str) -> std::io::Result<Self> {
        let mut file = tempfile::Builder::new()
            .prefix(path.file_name().unwrap_or_default())
            .rand_bytes(0)
            .tempfile_in(path.parent().unwrap_or(Path::new("")))?;
        #[cfg(unix)]
        {
            // Where the folder knows no locks, nobody can take the file for one left behind.
            let _ = file.as_file().lock();
            if !file.path().exists() {
                // Another player was at its start and came before the lock.
                drop(file);
                return Self::write(path, text);
            }
        }
        file.write_all(text.as_bytes())?;
        #[cfg(unix)]
        let (_lock, path) = file.into_parts();
        #[cfg(not(unix))]
        let path = file.into_temp_path();
        Ok(Self {
            path,
            #[cfg(unix)]
            _lock,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// One file of the server. It is deleted with this.
#[derive(Debug)]
pub struct ServerSubtitle {
    index: i32,
    language: String,
    name: Option<String>,
    file: SubtitleFile,
}

impl ServerSubtitle {
    /// The server's own number of the track, the same however often the film opens.
    #[must_use]
    pub fn index(&self) -> i32 {
        self.index
    }

    /// Two or three small letters, `und` when the server does not know.
    #[must_use]
    pub fn language(&self) -> &str {
        &self.language
    }

    /// The title for the engine.
    #[must_use]
    pub fn title(&self) -> String {
        server_subtitle_title(self.name.as_deref())
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.file.path
    }

    fn write(
        index: i32,
        language: &str,
        name: Option<&str>,
        format: &str,
        text: &str,
    ) -> std::io::Result<Self> {
        let path = SubtitleFile::place(FILE_PREFIX, language, format);
        Ok(Self {
            index,
            language: language.to_owned(),
            name: name.map(str::to_owned),
            file: SubtitleFile::write(&path, text)?,
        })
    }
}

/// Delete the files of a player that was killed or crashed. Those of one that still runs are
/// locked, and the lock ends with its process, however that ends.
#[cfg(unix)]
pub fn remove_left_behind() {
    remove_left_behind_in(&std::env::temp_dir());
}

#[cfg(unix)]
fn remove_left_behind_in(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = [
            FILE_PREFIX,
            subtitles::PAGE_FILE,
            crate::youtube_captions::FILE_PREFIX,
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
            && entry.file_type().is_ok_and(|it| it.is_file());
        if ours
            && let Ok(file) = std::fs::File::open(entry.path())
            && file.try_lock().is_ok()
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Asks for the list, or for one file. It is told whether the reader still goes on.
trait Read: Fn(Option<i32>, &dyn Fn() -> bool) -> Option<Value> + Send + 'static {}

impl<T: Fn(Option<i32>, &dyn Fn() -> bool) -> Option<Value> + Send + 'static> Read for T {}

#[derive(Debug)]
struct Job {
    cancelled: Arc<AtomicBool>,
    /// An error is the number of a file that could not be read.
    arrivals: mpsc::Receiver<Result<ServerSubtitle, i32>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[derive(Debug, Default)]
pub struct SubtitleLoader {
    job: Option<Job>,
    files: Vec<ServerSubtitle>,
    failed: Vec<i32>,
    /// So many of them were given to the engine, the last one at this time.
    given: usize,
    given_at: Option<Instant>,
    /// The reader came to its end: there is nothing more to ask for.
    complete: bool,
    /// The film has loaded again, and nobody has compared the files with what it lists now.
    unchecked: bool,
}

impl SubtitleLoader {
    /// The engine has loaded `location`, maybe once more: it has none of the files now, and what
    /// is still on its way for the film before is dropped.
    pub fn begin(&mut self, location: &str) {
        let location = location.to_owned();
        self.clear();
        self.read_with(move |index, goes_on| {
            subtitles::subtitle_as_written_while(&location, index, goes_on)
        });
    }

    #[cfg(test)]
    fn begin_with(&mut self, read: impl Fn(Option<i32>) -> Option<Value> + Send + 'static) {
        self.clear();
        self.read_with(move |index, _| read(index));
    }

    /// Ask for what [`Self::stop`] left out of the film at `location`, or for all of it when
    /// nothing was asked for. What is there stays and does not come again.
    pub fn resume(&mut self, location: &str) {
        let location = location.to_owned();
        self.resume_with(move |index, goes_on| {
            subtitles::subtitle_as_written_while(&location, index, goes_on)
        });
    }

    fn resume_with(&mut self, read: impl Read) {
        if self.job.is_none() && !self.complete {
            self.read_with(read);
        }
    }

    fn read_with(&mut self, read: impl Read) {
        self.failed.clear();
        let here: Vec<i32> = self.files.iter().map(ServerSubtitle::index).collect();
        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, arrivals) = mpsc::channel();
        let stop = Arc::clone(&cancelled);
        let started = std::thread::Builder::new()
            .name("okp-server-subtitles".to_owned())
            .spawn(move || {
                let goes_on = || !stop.load(Ordering::Acquire);
                let Some(listing) = read(None, &goes_on) else {
                    return;
                };
                // One at a time: the film and its seeks need the connection more.
                for track in listing["tracks"].as_array().into_iter().flatten() {
                    let index = track["index"]
                        .as_i64()
                        .and_then(|it| i32::try_from(it).ok());
                    let (Some(index), Some(language)) = (index, track["language"].as_str()) else {
                        continue;
                    };
                    if here.contains(&index) {
                        continue;
                    }
                    if !goes_on() {
                        return;
                    }
                    // A file that cannot be read costs only itself.
                    let reply = read(Some(index), &goes_on).unwrap_or_default();
                    // Nothing comes to the disk after a stop: a private session can have begun.
                    if !goes_on() {
                        return;
                    }
                    let file = ["ass", "srt"].iter().find_map(|format| {
                        let text = reply[*format].as_str().filter(|text| !text.is_empty())?;
                        Some(ServerSubtitle::write(
                            index,
                            language,
                            track["name"].as_str(),
                            format,
                            text,
                        ))
                    });
                    if sender.send(file.and_then(Result::ok).ok_or(index)).is_err() {
                        return;
                    }
                }
            });
        self.job = started.is_ok().then_some(Job {
            cancelled,
            arrivals,
        });
    }

    /// The next file for the engine, once that `has` the one before. It would add several at once in
    /// any order, and they are in that of the server.
    pub fn next_file(&mut self, has: impl FnOnce(&Path) -> bool) -> Option<&ServerSubtitle> {
        self.take_in();
        if self.unchecked {
            return None;
        }
        let next = self.files.get(self.given)?;
        if let (Some(at), Some(last)) = (self.given_at, self.given.checked_sub(1))
            && at.elapsed() < ENGINE_WAIT
            && !has(self.files[last].path())
        {
            return None;
        }
        self.given += 1;
        self.given_at = Some(Instant::now());
        Some(next)
    }

    fn take_in(&mut self) {
        while let Some(job) = &self.job {
            match job.arrivals.try_recv() {
                Ok(Ok(file)) => self.files.push(file),
                Ok(Err(index)) => self.failed.push(index),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job = None;
                    self.complete = true;
                }
            }
        }
    }

    /// Whether the engine may still get a file.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.is_loading() || self.given < self.files.len()
    }

    fn is_loading(&self) -> bool {
        self.job.is_some()
    }

    /// Ask for no more. What is there stays, for the engine has it.
    pub fn stop(&mut self) {
        self.job = None;
    }

    /// The same film loads once more, and the engine has none of the files then. They stay, and are
    /// given to it again. Nothing is asked for: that is for [`Self::begin`] or [`Self::resume`], which
    /// ask once more for a file that could not be read.
    pub fn loads_again(&mut self) {
        self.stop();
        self.complete &= self.failed.is_empty();
        (self.given, self.given_at) = (0, None);
        self.unchecked = true;
    }

    /// Whether the files wait for [`Self::keep_only`].
    #[must_use]
    pub fn is_unchecked(&self) -> bool {
        self.unchecked
    }

    /// The film that has loaded again lists these files now, by number and language. The server can
    /// have counted anew: a file that is not among them is not what its number says, and goes. None
    /// when the film does not tell.
    pub fn keep_only(&mut self, listed: Option<&[(i32, &str)]>) {
        self.unchecked = false;
        let Some(listed) = listed else { return };
        let is_listed = |file: &ServerSubtitle| listed.contains(&(file.index, &file.language));
        self.files.retain(is_listed);
        self.failed
            .retain(|failed| listed.iter().any(|(index, _)| index == failed));
        self.complete &= listed
            .iter()
            .all(|(index, _)| self.files.iter().any(|file| file.index == *index));
    }

    /// The film is gone, and its files with it.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The files that the engine was given, by the numbers of the server.
    pub fn given(&self) -> impl Iterator<Item = &ServerSubtitle> {
        self.files.iter().take(self.given)
    }

    /// The numbers of the files that are here and that the engine still gets.
    pub fn waiting(&self) -> impl Iterator<Item = i32> {
        self.files
            .iter()
            .skip(self.given)
            .map(ServerSubtitle::index)
    }

    /// Those that could not be read.
    #[must_use]
    pub fn failed(&self) -> &[i32] {
        &self.failed
    }

    /// The file that the engine has under `path`.
    #[must_use]
    pub fn index_of(&self, path: &str) -> Option<i32> {
        let file = self.files.iter().find(|it| it.path() == Path::new(path));
        file.map(ServerSubtitle::index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    const SRT: &str = "1\n00:00:01,000 --> 00:00:02,000\nשלום\n";

    fn listing() -> Value {
        json!({"tracks":[
            {"index":0,"language":"heb"},
            {"index":1,"language":"rus"},
            {"index":3,"language":"eng"},
        ]})
    }

    /// The numbers that come until the server is done. The engine has each file at once.
    fn all(loader: &mut SubtitleLoader) -> Vec<i32> {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut came = Vec::new();
        loop {
            let loading = loader.is_loading();
            while let Some(file) = loader.next_file(|_| true) {
                came.push(file.index());
            }
            if !loading {
                return came;
            }
            assert!(Instant::now() < deadline, "the reader never ended");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_styled_file_keeps_its_format_for_the_engine() {
        let mut loader = SubtitleLoader::default();
        let script = "[Script Info]\n[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,,,0,0,0,,Hi\n";
        loader.begin_with(move |index| {
            Some(match index {
                None => json!({"tracks":[{"index":4,"language":"jpn"}]}),
                Some(_) => json!({"ass":script}),
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let path = loop {
            if let Some(file) = loader.next_file(|_| true) {
                break file.path().to_owned();
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(path.to_string_lossy().ends_with(".jpn.ass"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), script);
    }

    #[test]
    fn a_file_that_cannot_be_read_costs_only_itself_and_all_go_with_the_film() {
        let mut loader = SubtitleLoader::default();
        loader.begin_with(|index| match index {
            None => Some(listing()),
            Some(1) => None,
            Some(_) => Some(json!({"srt":SRT})),
        });
        assert_eq!(all(&mut loader), [0, 3]);
        assert_eq!(loader.failed(), [1]);
        assert_eq!(loader.given().count(), 2);
        assert!(loader.next_file(|_| true).is_none(), "each comes once");
        let paths: Vec<PathBuf> = loader.files.iter().map(|it| it.path().into()).collect();
        for path in &paths {
            assert_eq!(std::fs::read_to_string(path).unwrap(), SRT);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
        }
        assert_eq!(loader.index_of(paths[1].to_str().unwrap()), Some(3));
        assert_eq!(loader.index_of("/films/Film.eng.srt"), None);
        loader.stop();
        assert!(paths.iter().all(|path| path.exists()));
        loader.clear();
        assert!(!paths.iter().any(|path| path.exists()));
    }

    #[test]
    fn the_engine_gets_a_file_when_it_has_the_one_before() {
        let mut loader = SubtitleLoader::default();
        loader.begin_with(|index| Some(index.map_or_else(listing, |_| json!({"srt":SRT}))));
        while loader.is_loading() {
            loader.take_in();
        }
        let first = loader.next_file(|_| false).unwrap().path().to_owned();
        assert!(loader.next_file(|_| false).is_none(), "it is still busy");
        let next = loader
            .next_file(|path| path == first)
            .map(ServerSubtitle::index);
        assert_eq!(next, Some(1));
        // One that the engine never takes does not hold up the others for ever.
        loader.given_at = Instant::now().checked_sub(ENGINE_WAIT);
        let next = loader.next_file(|_| false).map(ServerSubtitle::index);
        assert_eq!(next, Some(3));
    }

    #[test]
    fn what_a_stop_left_out_comes_later_and_nothing_twice() {
        let (go, wait) = mpsc::channel::<()>();
        let mut loader = SubtitleLoader::default();
        loader.begin_with(move |index| {
            if index == Some(1) {
                let _ = wait.recv();
            }
            Some(index.map_or_else(listing, |_| json!({"srt":SRT})))
        });
        while loader.next_file(|_| true).is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        loader.stop();
        let _ = go.send(());
        assert!(!loader.is_busy());

        let (asked, log) = mpsc::channel();
        let read = move |index: Option<i32>, _: &dyn Fn() -> bool| {
            let _ = asked.send(index);
            Some(index.map_or_else(listing, |_| json!({"srt":SRT})))
        };
        loader.resume_with(read.clone());
        assert_eq!(all(&mut loader), [1, 3]);
        assert_eq!(log.try_iter().collect::<Vec<_>>(), [None, Some(1), Some(3)]);
        // With all of them here the server is not asked again.
        loader.stop();
        loader.resume_with(read);
        assert!(!loader.is_busy());
        assert_eq!(log.try_iter().count(), 0);
    }

    #[test]
    fn a_film_that_loads_again_gives_its_files_again_and_asks_for_nothing() {
        let (asked, log) = mpsc::channel();
        let read = move |index: Option<i32>| {
            let _ = asked.send(index);
            Some(index.map_or_else(listing, |_| json!({"srt":SRT})))
        };
        let mut loader = SubtitleLoader::default();
        loader.begin_with(read);
        assert_eq!(all(&mut loader), [0, 1, 3]);
        let paths: Vec<PathBuf> = loader.given().map(|it| it.path().into()).collect();
        assert_eq!(log.try_iter().count(), 4);
        loader.loads_again();
        assert_eq!(loader.given().count(), 0, "the engine has none of them");
        assert!(loader.next_file(|_| true).is_none(), "nobody has looked");
        assert!(loader.is_unchecked());
        loader.keep_only(Some(&[(0, "heb"), (1, "rus"), (3, "eng")]));
        assert_eq!(loader.waiting().collect::<Vec<_>>(), [0, 1, 3]);
        assert_eq!(all(&mut loader), [0, 1, 3]);
        assert!(loader.given().map(ServerSubtitle::path).eq(&paths));
        assert_eq!(log.try_iter().count(), 0);
        assert!(loader.complete);
        loader.loads_again();
        loader.keep_only(None);
        assert_eq!(all(&mut loader), [0, 1, 3], "the film does not tell");
    }

    #[test]
    fn a_file_whose_number_is_that_of_another_now_goes_and_the_new_one_is_asked_for() {
        let mut loader = SubtitleLoader::default();
        loader.begin_with(|index| Some(index.map_or_else(listing, |_| json!({"srt":SRT}))));
        assert_eq!(all(&mut loader), [0, 1, 3]);
        let hebrew = loader.files[0].path().to_owned();
        loader.loads_again();
        loader.keep_only(Some(&[(0, "ukr"), (1, "rus"), (3, "eng")]));
        assert!(!hebrew.exists());
        assert_eq!(all(&mut loader), [1, 3]);
        let (asked, log) = mpsc::channel();
        loader.resume_with(move |index: Option<i32>, _: &dyn Fn() -> bool| {
            let _ = asked.send(index);
            Some(index.map_or_else(
                || json!({"tracks":[{"index":0,"language":"ukr"},{"index":1,"language":"rus"}]}),
                |_| json!({"srt":SRT}),
            ))
        });
        assert_eq!(all(&mut loader), [0]);
        assert_eq!(log.try_iter().collect::<Vec<_>>(), [None, Some(0)]);
    }

    #[test]
    fn a_file_that_could_not_be_read_is_asked_for_when_the_film_has_loaded_again() {
        for listed in [Some([(0, "heb"), (1, "rus"), (3, "eng")]), None] {
            let mut loader = SubtitleLoader::default();
            loader.begin_with(|index| match index {
                None => Some(listing()),
                Some(1) => None,
                Some(_) => Some(json!({"srt":SRT})),
            });
            assert_eq!(all(&mut loader), [0, 3]);
            assert_eq!(loader.failed(), [1]);
            loader.loads_again();
            loader.keep_only(listed.as_ref().map(|it| &it[..]));
            assert_eq!(all(&mut loader), [0, 3]);
            let (asked, log) = mpsc::channel();
            loader.resume_with(move |index: Option<i32>, _: &dyn Fn() -> bool| {
                let _ = asked.send(index);
                Some(index.map_or_else(listing, |_| json!({"srt":SRT})))
            });
            assert_eq!(all(&mut loader), [1], "{listed:?}");
            assert_eq!(log.try_iter().collect::<Vec<_>>(), [None, Some(1)]);
        }
    }

    /// A styled file can take two requests, and the second is not made after a stop.
    #[test]
    fn a_reader_hears_of_the_stop_within_a_file() {
        let (told, heard) = mpsc::channel();
        let (go, wait) = mpsc::channel::<()>();
        let mut loader = SubtitleLoader::default();
        loader.read_with(move |index: Option<i32>, goes_on: &dyn Fn() -> bool| {
            if index.is_some() {
                let _ = told.send(goes_on());
                let _ = wait.recv();
                let _ = told.send(goes_on());
            }
            Some(listing())
        });
        assert_eq!(heard.recv(), Ok(true));
        loader.stop();
        go.send(()).unwrap();
        assert_eq!(heard.recv(), Ok(false));
        assert!(heard.recv().is_err(), "and it ends");
    }

    #[cfg(unix)]
    #[test]
    fn a_start_removes_what_a_killed_player_left_and_nothing_of_one_that_runs() {
        let folder = tempfile::tempdir().unwrap();
        let of_running = ServerSubtitle::write(0, "heb", None, "srt", SRT).unwrap();
        let running = folder.path().join(format!("{FILE_PREFIX}running.srt"));
        let left = folder.path().join(format!("{FILE_PREFIX}left.srt"));
        let of_page = folder.path().join(".okp-jellyfin-left.rus.srt");
        let other = folder.path().join("Film.srt");
        for path in [&running, &left, &of_page, &other] {
            std::fs::write(path, SRT).unwrap();
        }
        let lock = std::fs::File::open(&running).unwrap();
        lock.lock().unwrap();
        remove_left_behind_in(folder.path());
        assert!(running.exists() && other.exists() && !left.exists() && !of_page.exists());
        // The end of the process ends its lock.
        drop(lock);
        remove_left_behind_in(folder.path());
        assert!(!running.exists() && other.exists());

        remove_left_behind_in(of_running.path().parent().unwrap());
        assert!(of_running.path().exists());
    }

    #[test]
    fn what_comes_after_another_film_was_opened_is_dropped() {
        for late in [Some(json!({"srt":SRT})), None] {
            let (go, wait) = mpsc::channel::<()>();
            let (written, asked) = mpsc::channel();
            let mut loader = SubtitleLoader::default();
            loader.begin_with(move |index| match index {
                None => Some(listing()),
                Some(index) => {
                    let _ = written.send(index);
                    let _ = wait.recv();
                    late.clone()
                }
            });
            assert_eq!(asked.recv(), Ok(0));
            loader.begin_with(|index| {
                Some(match index {
                    None => json!({"tracks":[{"index":7,"language":"ukr"}]}),
                    Some(_) => json!({"srt":SRT}),
                })
            });
            go.send(()).unwrap();
            // The first reader ends without asking for the next file.
            assert!(asked.recv().is_err());
            assert_eq!(all(&mut loader), [7]);
            assert_eq!(loader.files.len(), 1);
        }
    }
}
