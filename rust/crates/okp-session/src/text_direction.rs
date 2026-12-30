//! Whether libmpv takes the direction of the subtitle lines on the screen from their text.
//!
//! It has one setting for both subtitles. An ASS file keeps the direction of its own styles, and
//! text files typed for a layout from the left get that one. The answer can depend on the text of
//! a file, and a volume that does not respond holds its reader for minutes: the session never reads
//! here. Until an answer comes the layout of the tracks before stays.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use okp_mpv::SubtitleLayout;

use crate::subtitles::is_reordered_file;
use crate::tracks::ShownSubtitle;

type Waker = Arc<dyn Fn() + Send + Sync>;
type Answer = Arc<Mutex<Option<bool>>>;

/// Follows the subtitles on the screen for one engine.
pub struct TextDirection {
    /// The opening they are shown in: the file behind the same path may be another by the next.
    generation: u64,
    shown: Vec<ShownSubtitle>,
    /// What the engine has, which begins with following, and what it should have.
    layout: SubtitleLayout,
    wanted: SubtitleLayout,
    /// What the shown tracks need when none of their files turns out to be for the left.
    otherwise: SubtitleLayout,
    reading: Option<Answer>,
    wake: Waker,
    read: fn(&Path) -> bool,
}

impl TextDirection {
    /// `wake` is called from another thread when a file has been read.
    #[must_use]
    pub fn new(wake: Waker) -> Self {
        Self {
            generation: 0,
            shown: Vec::new(),
            layout: SubtitleLayout::FollowText,
            wanted: SubtitleLayout::FollowText,
            otherwise: SubtitleLayout::FollowText,
            reading: None,
            wake,
            read: is_reordered_file,
        }
    }

    /// Tell the engine through `set` when the subtitles on the screen need the other setting.
    pub fn update(
        &mut self,
        generation: u64,
        shown: Vec<ShownSubtitle>,
        set: impl FnOnce(SubtitleLayout) -> Result<(), String>,
    ) {
        if !shown.is_empty() && (generation, &shown) != (self.generation, &self.shown) {
            // An answer for other tracks finds nobody waiting.
            self.reading = None;
            let is_text = |track: &&ShownSubtitle| follows_by_format(track.codec.as_deref());
            self.otherwise = if shown.iter().all(|track| is_text(&track)) {
                SubtitleLayout::FollowText
            } else {
                SubtitleLayout::KeepAuthored
            };
            let text = shown.iter().filter(is_text);
            self.begin_reading(text.filter_map(|track| track.file.clone()).collect());
            // Each change builds the tracks anew, and after two of them libmpv shows nothing in a
            // pause. So a layout that does an ASS file no harm stays until the files have been
            // read, and there is at most one change for a choice.
            if self.reading.is_none() || self.layout == SubtitleLayout::FollowText {
                self.wanted = self.otherwise;
            }
            self.generation = generation;
            self.shown = shown;
        } else if let Some(reordered) = self
            .reading
            .as_ref()
            .and_then(|answer| *answer.lock().unwrap_or_else(PoisonError::into_inner))
        {
            self.reading = None;
            self.wanted = if reordered {
                SubtitleLayout::FromTheLeft
            } else {
                self.otherwise
            };
        }
        if self.wanted != self.layout && set(self.wanted).is_ok() {
            self.layout = self.wanted;
        }
    }

    fn begin_reading(&mut self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        let answer = Answer::default();
        self.reading = Some(Arc::clone(&answer));
        let (wake, read) = (Arc::clone(&self.wake), self.read);
        // One reader for each choice of tracks. A stuck one ends with its volume and holds nothing.
        let _ = std::thread::Builder::new()
            .name("okp-subtitle-direction".to_owned())
            .spawn(move || {
                let reordered = files.iter().any(|file| read(file));
                *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(reordered);
                wake();
            });
    }
}

/// Authored ASS/SSA has its own layout.
fn follows_by_format(codec: Option<&str>) -> bool {
    codec.is_some_and(|codec| {
        !["ass", "ssa"]
            .iter()
            .any(|own| codec.eq_ignore_ascii_case(own))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn track(id: i64, codec: &str, file: Option<&str>) -> ShownSubtitle {
        ShownSubtitle {
            id,
            codec: Some(codec.to_owned()),
            file: file.map(PathBuf::from),
        }
    }

    /// A volume that does not respond, for as long as the test runs.
    fn never(_: &Path) -> bool {
        loop {
            std::thread::park();
        }
    }

    #[test]
    fn a_volume_that_does_not_respond_holds_neither_the_session_nor_the_next_track() {
        let (woken, wakes) = mpsc::channel();
        let mut direction = TextDirection::new(Arc::new(move || woken.send(()).unwrap()));
        let mut sent = Vec::new();
        direction.read = never;
        let started = std::time::Instant::now();
        for _ in 0..3 {
            direction.update(1, vec![track(1, "subrip", Some("/stuck.srt"))], |follow| {
                sent.push(follow);
                Ok(())
            });
        }
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(sent.is_empty(), "a file is ordinary until it has been read");

        direction.read = |_| true;
        let other = || vec![track(2, "subrip", Some("/other.srt"))];
        direction.update(1, other(), |_| panic!("not read yet, or read too early"));
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        direction.update(1, other(), |follow| {
            sent.push(follow);
            Ok(())
        });
        assert_eq!(sent, [SubtitleLayout::FromTheLeft]);
    }

    #[test]
    fn an_answer_for_a_track_that_is_gone_changes_nothing() {
        let (woken, wakes) = mpsc::channel();
        let mut direction = TextDirection::new(Arc::new(move || woken.send(()).unwrap()));
        direction.read = |_| true;
        direction.update(1, vec![track(1, "subrip", Some("/a.srt"))], |_| Ok(()));
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        for _ in 0..2 {
            direction.update(1, vec![track(2, "subrip", None)], |_| {
                panic!("the answer was for track 1")
            });
        }
        assert_eq!(direction.layout, SubtitleLayout::FollowText);
    }

    #[test]
    fn a_file_is_read_once_for_each_opening() {
        static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let (woken, wakes) = mpsc::channel();
        let mut direction = TextDirection::new(Arc::new(move || woken.send(()).unwrap()));
        direction.read = |_| READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0;
        let mut open = |generation| {
            let mut sent = None;
            let shown = || vec![track(1, "subrip", Some("/a.srt"))];
            direction.update(generation, shown(), |_| Ok(()));
            wakes.recv_timeout(Duration::from_secs(5)).unwrap();
            for _ in 0..3 {
                direction.update(generation, shown(), |follow| {
                    sent = Some(follow);
                    Ok(())
                });
            }
            sent
        };
        assert_eq!(open(1), None);
        assert_eq!(
            open(2),
            Some(SubtitleLayout::FromTheLeft),
            "the same path with another text"
        );
        assert_eq!(READS.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn a_setting_the_engine_did_not_take_is_sent_again() {
        let mut direction = TextDirection::new(Arc::new(|| {}));
        let shown = || vec![track(1, "ass", None)];
        direction.update(1, shown(), |_| Err("busy".to_owned()));
        let mut sent = Vec::new();
        for _ in 0..2 {
            direction.update(1, shown(), |follow| {
                sent.push(follow);
                Ok(())
            });
        }
        assert_eq!(sent, [SubtitleLayout::KeepAuthored]);
    }

    #[test]
    fn a_choice_changes_the_layout_at_most_once() {
        let (woken, wakes) = mpsc::channel();
        let mut direction = TextDirection::new(Arc::new(move || woken.send(()).unwrap()));
        direction.read = |path| path.to_string_lossy().contains("typed");
        let mut choose = |generation, files: &[&str]| {
            let shown = || {
                let tracks = (1..).zip(files).map(|(id, file)| match *file {
                    "ass" => track(id, "ass", Some("/a.ass")),
                    "embedded" => track(id, "subrip", None),
                    file => track(id, "subrip", Some(file)),
                });
                tracks.collect::<Vec<_>>()
            };
            let mut sent = Vec::new();
            for _ in 0..3 {
                direction.update(generation, shown(), |layout| {
                    sent.push(layout);
                    Ok(())
                });
                if direction.reading.is_some() {
                    wakes.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            }
            sent
        };
        use SubtitleLayout::{FollowText, FromTheLeft, KeepAuthored};
        for (generation, files, sent) in [
            (1, &["/typed-1.srt"][..], &[FromTheLeft][..]),
            (1, &["/typed-2.srt"], &[]),
            (1, &["/typed-2.srt", "/plain.srt"], &[]),
            (1, &["/typed-2.srt", "ass"], &[]),
            (1, &["/typed-2.srt"], &[]),
            (2, &["/typed-1.srt"], &[]),
            (2, &["/plain.srt"], &[FollowText]),
            (2, &["/typed-1.srt"], &[FromTheLeft]),
            (2, &["/plain.srt", "ass"], &[KeepAuthored]),
            (2, &["/typed-1.srt"], &[FromTheLeft]),
            (2, &["embedded"], &[FollowText]),
        ] {
            assert_eq!(choose(generation, files), sent, "{generation} {files:?}");
        }
    }

    #[test]
    fn an_ass_file_is_never_read_and_a_reordered_file_beside_it_still_gets_its_layout() {
        let (woken, wakes) = mpsc::channel();
        let mut direction = TextDirection::new(Arc::new(move || woken.send(()).unwrap()));
        direction.read = |path| {
            assert_ne!(path, Path::new("/a.ass"));
            path == Path::new("/typed.srt")
        };
        let ass = || track(1, "ass", Some("/a.ass"));
        for (second, sent) in [
            (None, vec![SubtitleLayout::KeepAuthored]),
            (Some("/plain.srt"), vec![]),
            (Some("/typed.srt"), vec![SubtitleLayout::FromTheLeft]),
            (None, vec![SubtitleLayout::KeepAuthored]),
        ] {
            let shown = || {
                let second = second.map(|file| track(2, "subrip", Some(file)));
                std::iter::once(ass()).chain(second).collect::<Vec<_>>()
            };
            let mut got = Vec::new();
            // On the way to its layout the pair keeps the ASS file as it is.
            for _ in 0..2 {
                direction.update(1, shown(), |layout| {
                    got.push(layout);
                    Ok(())
                });
                if second.is_some() && direction.reading.is_some() {
                    wakes.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            }
            assert_eq!(got, sent, "{second:?}");
        }
    }
}
