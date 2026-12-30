//! Whether libmpv takes the direction of the subtitle lines on the screen from their text.
//!
//! It has one setting for both subtitles. An ASS file keeps the direction of its own styles, and
//! text files typed for a layout from the left get that one. The answer can depend on the text of
//! a file, and a volume that does not respond holds its reader for minutes: the session never reads
//! here. Until an answer comes the layout of the tracks before stays.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use okp_mpv::SubtitleLayout;

use crate::subtitles::is_reordered_file;
use crate::tracks::ShownSubtitle;

type Waker = Arc<dyn Fn() + Send + Sync>;
type Answer = Arc<Mutex<Option<bool>>>;

/// How long the engine may take to show a track that was asked for.
const TAKES: Duration = Duration::from_secs(2);

/// A track that the engine is asked to show.
#[derive(Clone, Debug)]
pub enum Choice {
    Track { id: i64, codec: Option<String> },
    File(PathBuf),
}

impl Choice {
    fn format(&self) -> Option<&str> {
        match self {
            Self::Track { codec, .. } => codec.as_deref(),
            Self::File(path) => path.extension().and_then(|it| it.to_str()),
        }
    }

    fn is_styled(&self) -> bool {
        self.format().is_some() && !self.is_text()
    }

    fn is_text(&self) -> bool {
        follows_by_format(self.format())
    }

    fn is(&self, shown: &ShownSubtitle) -> bool {
        match self {
            Self::Track { id, .. } => *id == shown.id,
            Self::File(path) => shown.file.as_ref() == Some(path),
        }
    }
}

/// Follows the subtitles on the screen for one engine.
pub struct TextDirection {
    /// The opening they are shown in: the file behind the same path may be another by the next.
    generation: u64,
    shown: Vec<ShownSubtitle>,
    /// What the engine had when it was last looked at, see [`Self::engine_has`], and what it should
    /// have.
    layout: SubtitleLayout,
    wanted: SubtitleLayout,
    /// What the shown tracks need when none of their files turns out to be for the left.
    otherwise: SubtitleLayout,
    reading: Option<Answer>,
    /// The engine has the layout for this choice already, and does not show it yet.
    coming: Option<(Choice, Instant)>,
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
            coming: None,
            wake,
            read: is_reordered_file,
        }
    }

    /// To be called with the layout of the engine before [`Self::before`] and [`Self::update`]. The
    /// engine changes it by itself when a film loads (#1809), by a guess about its tracks. So the
    /// next look compares the tracks with it, also when they are the same as the ones before.
    pub fn engine_has(&mut self, layout: SubtitleLayout) {
        if layout != self.layout {
            (self.layout, self.wanted) = (layout, layout);
            self.reading = None;
            self.shown.clear();
        }
    }

    /// To be called before the engine gets `choice`; None for Off. `beside`: another subtitle stays
    /// on the screen.
    ///
    /// A change of the layout builds the track on the screen anew. On the Mac, with libmpv 0.36 and a
    /// film of a server, an ASS file then lost lines: of those that begin at the time 0 together,
    /// only the last was left (#1806). So the layout for such a file is there before the file. A text
    /// loses its lines in the same way, so it does not come on with the layout of an ASS file.
    pub fn before(
        &mut self,
        generation: u64,
        choice: Option<Choice>,
        beside: bool,
        set: impl FnOnce(SubtitleLayout) -> Result<(), String>,
    ) {
        if self.coming.take().is_some() || generation != self.generation {
            self.shown.clear(); // what is shown is looked at anew
        }
        self.generation = generation;
        let Some(choice) = choice else {
            return;
        };
        let fitting = if choice.is_styled() {
            SubtitleLayout::KeepAuthored
        } else if !choice.is_text() || beside {
            return;
        } else if self.layout == SubtitleLayout::KeepAuthored {
            SubtitleLayout::FollowText
        } else {
            // It is there, and an ASS file that is still on the screen must not change it.
            self.layout
        };
        // A text file beside it may need its layout from the left, which does ASS no harm.
        let is_ready =
            self.layout == fitting || (beside && self.layout == SubtitleLayout::FromTheLeft);
        if is_ready || set(fitting).is_ok() {
            if !is_ready {
                self.layout = fitting;
            }
            self.wanted = self.layout;
            self.reading = None;
            self.coming = Some((choice, Instant::now()));
        }
    }

    /// [`Self::before`] for a film that gets back what the viewer had chosen: the first and the
    /// second subtitle as they will be, with one change for both.
    pub fn before_both(
        &mut self,
        generation: u64,
        choices: [Option<Choice>; 2],
        set: impl FnOnce(SubtitleLayout) -> Result<(), String>,
    ) {
        let both = choices.iter().all(Option::is_some);
        let mut choices: Vec<_> = choices.into_iter().flatten().collect();
        let styled = choices.iter().position(Choice::is_styled);
        let deciding = (!choices.is_empty()).then(|| choices.swap_remove(styled.unwrap_or(0)));
        self.before(generation, deciding, both && styled.is_some(), set);
    }

    /// Tell the engine through `set` when the subtitles on the screen need the other setting. Not to
    /// be called while an item opens: `shown` is of the one before then, and the engine has the
    /// layout of the next already.
    pub fn update(
        &mut self,
        generation: u64,
        shown: Vec<ShownSubtitle>,
        set: impl FnOnce(SubtitleLayout) -> Result<(), String>,
    ) {
        if let Some((choice, since)) = &self.coming {
            let here = shown.iter().any(|track| choice.is(track));
            if !here && generation == self.generation && since.elapsed() < TAKES {
                return; // the track before is still there, and needs nothing any more
            }
            self.coming = None;
            self.shown.clear();
        }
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
    fn an_ass_file_finds_its_layout_there_and_nothing_changes_once_it_is_shown() {
        use SubtitleLayout::{FollowText, KeepAuthored};
        let (woken, wakes) = mpsc::channel();
        let mut direction = TextDirection::new(Arc::new(move || woken.send(()).unwrap()));
        direction.read = |_| false;
        let sent = std::cell::RefCell::new(Vec::new());
        let set = |layout| {
            sent.borrow_mut().push(layout);
            Ok(())
        };
        let srt = || vec![track(1, "subrip", Some("/a.srt"))];
        let ass = || vec![track(2, "ass", Some("/b.ass"))];
        let styled = || {
            let (id, codec) = (2, Some("ass".to_owned()));
            Some(Choice::Track { id, codec })
        };
        direction.update(1, srt(), set);
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        direction.update(1, srt(), set);
        assert!(sent.borrow().is_empty());

        direction.before(1, styled(), false, set);
        assert_eq!(*sent.borrow(), [KeepAuthored], "before the engine has it");
        // The engine still shows the text file for a moment.
        for shown in [srt(), srt(), ass(), ass()] {
            direction.update(1, shown, set);
        }
        assert_eq!(*sent.borrow(), [KeepAuthored], "and nothing after that");

        // The viewer goes back to the text before the engine has shown another ASS file.
        direction.before(1, None, false, set);
        direction.update(1, srt(), set);
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        direction.update(1, srt(), set);
        assert_eq!(*sent.borrow(), [KeepAuthored, FollowText]);
        let file = Choice::File(PathBuf::from("/c.ass"));
        direction.before(1, Some(file), false, set);
        direction.before(1, Some(Choice::File(PathBuf::from("/a.srt"))), false, set);
        direction.update(1, srt(), set);
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        direction.update(1, srt(), set);
        assert_eq!(
            *sent.borrow(),
            [KeepAuthored, FollowText, KeepAuthored, FollowText],
            "the text file has its own layout again"
        );
    }

    #[test]
    fn a_guess_of_the_engine_is_compared_with_the_track_also_when_that_is_the_same_as_before() {
        use SubtitleLayout::{FollowText, KeepAuthored};
        for (codec, right, wrong) in [
            ("ass", KeepAuthored, FollowText),
            ("subrip", FollowText, KeepAuthored),
        ] {
            let mut direction = TextDirection::new(Arc::new(|| {}));
            let shown = || vec![track(2, codec, None)];
            let refuse = |layout| panic!("{layout:?} is not needed");
            direction.engine_has(right);
            direction.update(1, shown(), refuse);
            direction.engine_has(right);
            direction.update(1, shown(), refuse);
            // Asked again after a refusal, and only once after that.
            let mut sent = Vec::new();
            for answer in [Err("refused".to_owned()), Ok(())] {
                direction.engine_has(wrong);
                direction.update(1, shown(), |layout| {
                    sent.push(layout);
                    answer.clone()
                });
            }
            direction.engine_has(right);
            direction.update(1, shown(), refuse);
            assert_eq!(sent, [right, right], "{codec}");
        }
    }

    #[test]
    fn a_choice_on_its_way_outlives_a_look_at_the_engine() {
        use SubtitleLayout::{FollowText, KeepAuthored};
        let mut direction = TextDirection::new(Arc::new(|| {}));
        direction.engine_has(KeepAuthored);
        direction.update(1, vec![track(2, "ass", None)], |_| Ok(()));
        let (id, codec) = (1, Some("subrip".to_owned()));
        let mut sent = Vec::new();
        direction.before(1, Some(Choice::Track { id, codec }), false, |layout| {
            sent.push(layout);
            Ok(())
        });
        assert_eq!(sent, [FollowText]);
        for shown in [track(2, "ass", None), track(1, "subrip", None)] {
            direction.engine_has(FollowText);
            direction.update(1, vec![shown], |layout| panic!("{layout:?} is not needed"));
        }
    }

    #[test]
    fn what_a_film_gets_back_changes_the_layout_once_for_both_subtitles() {
        use SubtitleLayout::{FollowText, KeepAuthored};
        let of = |codec: &str, id| {
            let codec = Some(codec.to_owned());
            Some(Choice::Track { id, codec })
        };
        let (srt, ass) = (|| of("subrip", 1), || of("ass", 2));
        for (now, choices, expected) in [
            (KeepAuthored, [srt(), None], vec![FollowText]),
            (KeepAuthored, [srt(), ass()], vec![]),
            (KeepAuthored, [ass(), srt()], vec![]),
            (KeepAuthored, [srt(), of("webvtt", 3)], vec![FollowText]),
            (KeepAuthored, [None, None], vec![]),
            (FollowText, [srt(), ass()], vec![KeepAuthored]),
            (FollowText, [srt(), None], vec![]),
            (SubtitleLayout::FromTheLeft, [srt(), ass()], vec![]),
        ] {
            let mut direction = TextDirection::new(Arc::new(|| {}));
            direction.engine_has(now);
            let mut sent = Vec::new();
            direction.before_both(1, choices.clone(), |layout| {
                sent.push(layout);
                Ok(())
            });
            assert_eq!(sent, expected, "{now:?} {choices:?}");
        }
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
