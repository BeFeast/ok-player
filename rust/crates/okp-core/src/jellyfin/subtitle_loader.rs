//! The subtitle files that lie beside an open film on the server, one after another.
//!
//! libmpv reads only the film. A shell calls [`SubtitleLoader::begin`] when the engine has loaded
//! one, looks at [`SubtitleLoader::arrived`] with each poll and adds what is there to the engine,
//! without choosing it. A file lives as long as its film is open: libmpv and the search in the
//! text read it again.

use super::subtitles;
use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

/// The title that the track gets in the engine: the labels know it by that.
pub const SUBTITLE_TITLE: &str = "Jellyfin";

/// One file of the server, readable for this user only. It is deleted with this.
#[derive(Debug)]
pub struct ServerSubtitle {
    index: i32,
    language: String,
    file: tempfile::TempPath,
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

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.file
    }

    fn write(index: i32, language: &str, srt: &str) -> std::io::Result<Self> {
        // Neither the name of the film nor that of the server gets into the file system.
        let mut file = tempfile::Builder::new()
            .prefix(".okp-server-subtitle-")
            .suffix(&format!(".{language}.srt"))
            .tempfile()?;
        file.write_all(srt.as_bytes())?;
        Ok(Self {
            index,
            language: language.to_owned(),
            file: file.into_temp_path(),
        })
    }
}

#[derive(Debug)]
struct Job {
    cancelled: Arc<AtomicBool>,
    arrivals: mpsc::Receiver<ServerSubtitle>,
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
}

impl SubtitleLoader {
    /// The engine has loaded `location`, maybe once more: it has none of the files now, and what
    /// is still on its way for the film before is dropped.
    pub fn begin(&mut self, location: &str) {
        let location = location.to_owned();
        self.begin_with(move |index| subtitles(&location, index));
    }

    fn begin_with(&mut self, read: impl Fn(Option<i32>) -> Option<Value> + Send + 'static) {
        self.clear();
        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, arrivals) = mpsc::channel();
        let stop = Arc::clone(&cancelled);
        let started = std::thread::Builder::new()
            .name("okp-server-subtitles".to_owned())
            .spawn(move || {
                let Some(listing) = read(None) else { return };
                // One at a time: the film and its seeks need the connection more.
                for track in listing["tracks"].as_array().into_iter().flatten() {
                    let index = track["index"]
                        .as_i64()
                        .and_then(|it| i32::try_from(it).ok());
                    let (Some(index), Some(language)) = (index, track["language"].as_str()) else {
                        continue;
                    };
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    // A file that cannot be read costs only itself.
                    let Some(reply) = read(Some(index)) else {
                        continue;
                    };
                    let srt = reply["srt"].as_str().filter(|srt| !srt.is_empty());
                    let Some(Ok(file)) = srt.map(|srt| ServerSubtitle::write(index, language, srt))
                    else {
                        continue;
                    };
                    if sender.send(file).is_err() {
                        return;
                    }
                }
            });
        self.job = started.is_ok().then_some(Job {
            cancelled,
            arrivals,
        });
    }

    /// The files that came since the last call, in the order of the server.
    pub fn arrived(&mut self) -> &[ServerSubtitle] {
        let known = self.files.len();
        if let Some(job) = &self.job {
            loop {
                match job.arrivals.try_recv() {
                    Ok(file) => self.files.push(file),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.job = None;
                        break;
                    }
                }
            }
        }
        &self.files[known..]
    }

    /// Whether more files may come.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.job.is_some()
    }

    /// Ask for no more. What is there stays, for the engine has it.
    pub fn stop(&mut self) {
        self.job = None;
    }

    /// The film is gone, and its files with it.
    pub fn clear(&mut self) {
        self.job = None;
        self.files.clear();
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
    use std::time::{Duration, Instant};

    const SRT: &str = "1\n00:00:01,000 --> 00:00:02,000\nשלום\n";

    fn listing() -> Value {
        json!({"tracks":[
            {"index":0,"language":"heb"},
            {"index":1,"language":"rus"},
            {"index":3,"language":"eng"},
        ]})
    }

    /// The numbers that come until the server is done.
    fn all(loader: &mut SubtitleLoader) -> Vec<i32> {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut came = Vec::new();
        while loader.is_loading() {
            assert!(Instant::now() < deadline, "the reader never ended");
            came.extend(loader.arrived().iter().map(ServerSubtitle::index));
            std::thread::sleep(Duration::from_millis(1));
        }
        came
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
        assert!(loader.arrived().is_empty(), "each comes once");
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
    fn what_comes_after_another_film_was_opened_is_dropped() {
        let (go, wait) = mpsc::channel::<()>();
        let (written, writes) = mpsc::channel();
        let mut loader = SubtitleLoader::default();
        loader.begin_with(move |index| match index {
            None => Some(listing()),
            Some(index) => {
                let _ = written.send(index);
                let _ = wait.recv();
                Some(json!({"srt":SRT}))
            }
        });
        assert_eq!(writes.recv(), Ok(0));
        loader.begin_with(|index| {
            Some(match index {
                None => json!({"tracks":[{"index":7,"language":"ukr"}]}),
                Some(_) => json!({"srt":SRT}),
            })
        });
        go.send(()).unwrap();
        // The first reader ends without asking for the next file.
        assert!(writes.recv().is_err());
        assert_eq!(all(&mut loader), [7]);
        assert_eq!(loader.files.len(), 1);
    }
}
