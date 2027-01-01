//! A plain web address whose server goes away in the middle (#1762).
//!
//! libmpv reads such an address by itself and takes a lost connection for the end of the file. It
//! says in its log that a read failed, but also when it has reconnected by then, and a server that
//! names a wrong size makes a whole file look the same. The length in a file can be a guess. So no
//! single sign is enough, and those of [`LastSeen::end`] have to agree.
//!
//! A server that is gone for new connections only leaves no such line: the one that was open is well,
//! and a seek opens another. libmpv puts its clock at the target, calls that arrived, and ends the file
//! there. Nothing of the file came after that seek, and libmpv then has no place in the stream. That is
//! seen only while the file is still open, so the player holds it at its end for that one look. A look
//! at how much was read would not do: the last picture of a file can be large, and play for long.
//!
//! A server can also refuse the next part of a file that nobody has sought in: the demuxer opens a
//! connection of its own for what lies further on. The log then has the status alone, which could as well
//! be that of a cover or of a subtitle. So it needs the same signs as a lost connection: both bytes and
//! time of the file are left. The demuxer reads ahead, and what it has still plays after the refusal.
//!
//! A server that does not name a size leaves nothing to compare with: that break stays an end.

/// What is left of a file at its honest end: indexes, tags and padding, and what one read holds.
const TAIL_BYTES: i64 = 64 * 1024;
/// The same as a share of the file: one part in so many.
const TAIL_SHARE: i64 = 50;
/// The clock and the length of a file rarely agree to the second.
const TAIL_SECONDS: f64 = 5.0;

/// Whether libmpv reads `location` from a web server by itself.
#[must_use]
pub fn is_web_address(location: &str) -> bool {
    let scheme = location.split_once("://").map(|(scheme, _)| scheme);
    scheme.is_some_and(|it| it.eq_ignore_ascii_case("http") || it.eq_ignore_ascii_case("https"))
}

/// A bare HTTP status describes a request but does not identify its URL.
#[must_use]
pub fn is_http_refusal(line: &str) -> bool {
    http_error_status(&line.to_ascii_lowercase()).is_some_and(is_refusal_status)
}

fn is_refusal_status(status: u16) -> bool {
    // A range probe beyond the end of a complete file may return 416.
    (400..600).contains(&status) && status != 416
}

fn http_error_status(line: &str) -> Option<u16> {
    let (_, response) = line.split_once("http error ")?;
    response
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// Whether the original HTTP stream supplies the title, rather than a library or page resolver.
pub fn uses_direct_title(url: &str) -> bool {
    is_web_address(url)
        && !crate::youtube_open::is_youtube_url(url)
        && !crate::jellyfin::is_direct_play(url)
}

fn displayable_title(title: &str) -> Option<&str> {
    let title = title.trim();
    (!title.is_empty()
        && title != "Untitled media"
        && !title.contains("://")
        && !title.starts_with('/'))
    .then_some(title)
}

/// Ignore libmpv placeholders and titles that echo the end of the URL.
pub fn named_title<'a>(url: &str, title: &'a str) -> Option<&'a str> {
    let title = displayable_title(title)?;
    if let Some(segment) = crate::media_formats::url_last_segment(url) {
        let path_end = url.find(['?', '#']).unwrap_or(url.len());
        let tail = &url[path_end - segment.len()..];
        if title == tail.trim()
            || title
                == String::from_utf8_lossy(&crate::media_formats::percent_decode_lenient(tail))
                    .trim()
        {
            return None;
        }
    }
    Some(title)
}

/// Choose a display title without exposing the URL, including credentials and query parameters.
pub fn direct_title(url: &str, playlist_title: Option<&str>, media_title: Option<&str>) -> String {
    if let Some(title) = playlist_title
        .and_then(|title| named_title(url, title))
        .or_else(|| media_title.and_then(|title| named_title(url, title)))
    {
        return title.to_owned();
    }
    let Some(segment) = crate::media_formats::url_last_segment(url) else {
        return "Network media".to_owned();
    };
    let decoded = String::from_utf8(crate::media_formats::percent_decode_lenient(segment));
    decoded
        .ok()
        .filter(|name| !name.chars().any(char::is_control))
        .as_deref()
        .and_then(displayable_title)
        .or_else(|| displayable_title(segment))
        .unwrap_or("Network media")
        .to_owned()
}

/// Whether this line of the log says that a read from the server failed. ffmpeg writes it up to
/// mpv 0.41, and curl since. A server that answers after that with an error leaves only the first line
/// of a try behind.
#[must_use]
pub fn is_lost_connection(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    if let Some(status) = http_error_status(&line) {
        return is_refusal_status(status);
    }
    (line.contains("http") || line.contains("curl"))
        && [
            "ends prematurely",
            "will reconnect",
            "transfer failed",
            ", retrying (#",
        ]
        .iter()
        .any(|sign| line.contains(sign))
}

/// Whether anything has played since the last seek. It counts at the end of the file alone.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Landing {
    /// Nothing has played since a seek.
    waits: bool,
    /// The clock since then, where it was least.
    from: Option<f64>,
    /// The place before the first seek of those that led nowhere.
    before: Option<f64>,
    /// Where the player asked to go, when it knows.
    target: Option<f64>,
    /// It has asked, and libmpv has not begun yet.
    asked: bool,
}

impl Landing {
    /// The player asks for a seek to `target`, by the clock of the file.
    pub fn asks(&mut self, target: Option<f64>) {
        self.target = target;
        self.asked = true;
    }

    /// Where a seek was to go that nothing has played after. None when nobody knows, and without one.
    #[must_use]
    pub fn target(&self) -> Option<f64> {
        self.target.filter(|_| self.waits)
    }

    /// The player has asked for a seek, and libmpv has not begun yet.
    #[must_use]
    pub fn is_asked(&self) -> bool {
        self.asked
    }

    /// Where a seek by so many seconds starts: `at`, the clock, or where the one before it was to go.
    /// None when nobody knows that.
    #[must_use]
    pub fn heads_from(&self, at: Option<f64>) -> Option<f64> {
        match self.wanted() {
            Wanted::Nothing => at,
            Wanted::Unknown => None,
            Wanted::Place(target) => Some(target),
        }
    }

    /// What the player has asked for and nothing has played after, whether libmpv has begun or not.
    fn wanted(&self) -> Wanted {
        match self.target {
            _ if !self.asked && !self.waits => Wanted::Nothing,
            Some(target) => Wanted::Place(target),
            None => Wanted::Unknown,
        }
    }

    /// libmpv begins to seek. The file was at `place`. Returns whether the player asked for it: libmpv
    /// also seeks by itself, for a loop, a step back, and for a last picture at the end.
    pub fn seeks(&mut self, place: Option<f64>) -> bool {
        if !std::mem::take(&mut self.asked) {
            return false;
        }
        if !self.waits {
            self.before = place;
        }
        self.waits = true;
        self.from = None;
        true
    }

    /// The clock says `at`, and the file is neither on its way nor at its end.
    pub fn is_at(&mut self, at: f64) {
        if !self.waits {
            return;
        }
        match self.from {
            Some(from) if at > from => {
                *self = Self {
                    asked: self.asked,
                    ..Self::default()
                }
            }
            _ => self.from = Some(at),
        }
    }

    /// A decoded landing supersedes the rollback point even before the clock advances again.
    pub fn confirm(&mut self) {
        self.waits = false;
        self.from = None;
        self.before = None;
        if !self.asked {
            self.target = None;
        }
    }

    /// Where the file was played before such a seek.
    #[must_use]
    pub fn before(&self) -> Option<f64> {
        self.before.filter(|_| self.waits)
    }
}

/// A seek that nothing has played after.
enum Wanted {
    Nothing,
    Unknown,
    Place(f64),
}

/// How a web address came to its end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WebEnd {
    /// It was played to its end, or nothing says otherwise.
    #[default]
    Whole,
    /// The connection was lost before that.
    Lost,
    /// Nothing came after a seek that was to go to well before the end. The server refused it, or the
    /// file there is not whole.
    Stopped,
}

/// What was last seen of a file before it was unloaded.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LastSeen {
    /// A read has failed at any time.
    pub lost: bool,
    /// The clock, also at the target of a seek.
    pub position: Option<f64>,
    pub duration: Option<f64>,
    /// How far the file was read, and how long the server says it is, in bytes.
    pub read: Option<i64>,
    pub size: Option<i64>,
    /// Whether the last seek led anywhere.
    pub landing: Landing,
    /// The file was held at its end, and nothing of it had come since the last seek.
    pub nothing_came: bool,
    /// The server has answered a request with an error at any time. The log does not say which one, so
    /// unlike [`Self::lost`] it says nothing of a file that still plays.
    pub refused: bool,
}

impl LastSeen {
    /// The file is held at its end, and this is the one look at it. `read`: where libmpv is in the
    /// stream, which it does not know before the first packet after a seek. `size`: None when it is not
    /// known, or not any more.
    /// `searched`: libmpv has looked for a last picture before, so that place is not where the viewer was.
    pub fn held(
        &mut self,
        read: Option<i64>,
        size: Option<i64>,
        duration: Option<f64>,
        searched: bool,
    ) {
        // A playlist of parts never has a place, and a file without a size may have been closed.
        let none = read.is_none() && size.is_some();
        // One that has searched is open. When it has lost its size, the server did not take a new
        // connection, and what was read are last pictures that had come long before.
        let lost = searched && size.is_none() && self.size.is_some();
        self.nothing_came = self.read.is_some() && (none || lost);
        self.read = read.filter(|_| !searched).or(self.read);
        self.size = size.or(self.size);
        self.duration = duration.or(self.duration);
    }

    /// Whether the clock, which says `at` now, went by itself from well before the end to the end: libmpv
    /// looks for a last picture. The event of such a seek can come after the clock has gone there.
    #[must_use]
    pub fn searches(&self, at: Option<f64>, duration: Option<f64>) -> bool {
        let left = |at: Option<f64>| duration.zip(at).map(|(length, at)| length - at);
        let near = left(at).is_some_and(|left| left <= 1.0);
        let far = |at| left(at).is_some_and(|left| left > TAIL_SECONDS);
        near && match self.landing.wanted() {
            // One look after the other finds a film that plays far less further on.
            Wanted::Nothing => far(self.position),
            Wanted::Unknown => false,
            Wanted::Place(target) => far(Some(target)),
        }
    }

    /// Whether `at` is in the last seconds. After a refused seek libmpv can play those from what it has.
    #[must_use]
    pub fn is_tail(&self, at: Option<f64>, duration: Option<f64>) -> bool {
        let left = duration.or(self.duration).zip(at);
        left.is_some_and(|(length, at)| length - at <= TAIL_SECONDS)
    }

    /// Whether the last seconds play although the viewer asked for a place far before them, and nothing has
    /// played there. The end that libmpv came to first can be over before anybody has seen it.
    #[must_use]
    pub fn is_led_to_tail(&self, at: Option<f64>, duration: Option<f64>) -> bool {
        self.is_tail(at, duration)
            && match self.landing.wanted() {
                Wanted::Place(target) => at.is_some_and(|at| {
                    at - self.landing.from.unwrap_or(target).max(target) > TAIL_SECONDS
                }),
                _ => false,
            }
    }

    /// Whether the end was reached. In doubt it was: a card at an honest end is worse than none.
    ///
    /// A read failure during an unfinished seek before the tail takes precedence
    /// over the old clock and byte count. Otherwise, a failed read needs evidence
    /// of both missing data and playback time. A seek that produced no data can
    /// also be recognized without a log message.
    #[must_use]
    pub fn end(&self) -> WebEnd {
        let unread = self.size.zip(self.read).is_some_and(|(size, read)| {
            size > 0 && size.saturating_sub(read) > TAIL_BYTES.max(size / TAIL_SHARE)
        });
        let far = |at: Option<f64>| {
            let left = self.duration.zip(at);
            left.is_some_and(|(length, at)| length - at > TAIL_SECONDS)
        };
        // After an unlanded seek, the clock and byte count can still describe
        // the data from before the seek, including a previously cached tail.
        let unlanded = far(self.landing.target());
        let cut_short = unread && far(self.position);
        if self.lost && unlanded || (self.lost || self.refused) && cut_short {
            WebEnd::Lost
        } else if self.nothing_came && unlanded {
            WebEnd::Stopped
        } else {
            WebEnd::Whole
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_http_title_falls_back_when_mpv_echoes_the_url_tail() {
        for (url, title, expected) in [
            (
                "https://example.test/film.mp4?abcdef",
                "film.mp4?abcdef",
                "film.mp4",
            ),
            (
                "https://example.test/Film%20One.mp4?abc%2Fdef",
                "Film%20One.mp4?abc%2Fdef",
                "Film One.mp4",
            ),
            (
                "https://example.test/Film%20One.mp4?abc%2Fdef",
                "Film One.mp4?abc/def",
                "Film One.mp4",
            ),
        ] {
            assert_eq!(
                direct_title(url, None, Some(title)),
                expected,
                "{url}, {title}"
            );
        }
    }

    #[test]
    fn direct_http_title_preserves_real_question_marks() {
        let url = "https://example.test/film.mp4?abcdef";
        assert_eq!(
            direct_title(url, None, Some("What happened?")),
            "What happened?"
        );
    }

    const MIB: i64 = 1024 * 1024;

    /// A film of ten minutes and 100 MiB whose server went away after four.
    const BROKEN: LastSeen = LastSeen {
        lost: true,
        position: Some(240.0),
        duration: Some(600.0),
        read: Some(41 * MIB),
        size: Some(100 * MIB),
        landing: Landing {
            waits: false,
            from: None,
            before: None,
            target: None,
            asked: false,
        },
        nothing_came: false,
        refused: false,
    };

    /// A seek to 240 seconds from 60, and what the clock showed since.
    fn sought(looks: &[f64]) -> Landing {
        let mut landing = Landing::default();
        landing.asks(Some(240.0));
        landing.seeks(Some(60.0));
        for at in looks {
            landing.is_at(*at);
        }
        landing
    }

    const SIZE: Option<i64> = Some(100 * MIB);

    /// The server refused that seek.
    fn refused() -> LastSeen {
        let mut seen = LastSeen {
            lost: false,
            landing: sought(&[240.0]),
            ..BROKEN
        };
        seen.held(None, SIZE, Some(600.0), false);
        seen
    }

    #[test]
    fn nothing_after_a_seek_needs_no_line_in_the_log() {
        assert_eq!(refused().end(), WebEnd::Stopped);
        // The log tells more, and the card says it.
        let lost = true;
        assert_eq!(LastSeen { lost, ..refused() }.end(), WebEnd::Lost);
    }

    #[test]
    fn each_sign_of_a_refused_seek_is_needed() {
        // Something came, however little of the file that is: the last picture is large and stands long.
        let mut seen = refused();
        seen.held(Some(83 * MIB), SIZE, Some(600.0), false);
        assert_eq!(seen.end(), WebEnd::Whole, "a packet came");
        // The file has been closed, and says nothing any more.
        let mut seen = refused();
        seen.held(None, None, Some(600.0), false);
        assert_eq!(seen.end(), WebEnd::Whole, "no size");
        // A playlist of parts has no place in a stream at any time.
        let mut seen = LastSeen {
            read: None,
            ..refused()
        };
        seen.held(None, SIZE, Some(600.0), false);
        assert_eq!(seen.end(), WebEnd::Whole, "no place ever");
        // The last pictures came from what had been read before, and the connection is there.
        let mut seen = refused();
        seen.held(Some(99 * MIB), SIZE, Some(600.0), true);
        assert_eq!(seen.end(), WebEnd::Whole, "it searched");
        // It is gone, and nobody searched: that was read for the viewer.
        let mut seen = refused();
        seen.held(Some(99 * MIB), None, Some(600.0), false);
        assert_eq!(seen.end(), WebEnd::Whole, "it read on");
        // Something has played since.
        let landing = sought(&[240.0, 240.04]);
        let seen = LastSeen {
            landing,
            ..refused()
        };
        assert_eq!(seen.end(), WebEnd::Whole, "it played");
        // The viewer went to the end, or nobody knows where to.
        for target in [Some(595.5), Some(600.0), Some(950.0), None] {
            let mut landing = Landing::default();
            landing.asks(target);
            landing.seeks(Some(60.0));
            let seen = LastSeen {
                landing,
                ..refused()
            };
            assert_eq!(seen.end(), WebEnd::Whole, "{target:?}");
        }
        // It was asked for, and libmpv had come to the end by then.
        let mut landing = Landing::default();
        landing.asks(Some(240.0));
        let seen = LastSeen {
            landing,
            ..refused()
        };
        assert_eq!(seen.end(), WebEnd::Whole, "it never began");
        // And without the look at the held end there is no verdict of this kind.
        let nothing_came = false;
        let seen = LastSeen {
            nothing_came,
            ..refused()
        };
        assert_eq!(seen.end(), WebEnd::Whole, "never held");
    }

    #[test]
    fn the_smallest_step_of_the_clock_after_a_seek_is_enough() {
        // The next picture is far off, the speed is low, or it was paused for long.
        for looks in [&[60.0, 75.0][..], &[240.0, 240.01], &[240.0, 238.5, 238.6]] {
            let landing = sought(looks);
            assert_eq!(
                (landing.target(), landing.before()),
                (None, None),
                "{looks:?}"
            );
        }
        // The target first, and then the key frame before it.
        for looks in [&[][..], &[240.0], &[240.0, 238.5], &[240.0, 238.5, 238.5]] {
            let landing = sought(looks);
            let places = (landing.target(), landing.before());
            assert_eq!(places, (Some(240.0), Some(60.0)), "{looks:?}");
        }
    }

    /// The viewer goes back from the end, which is still in memory, and the server refuses that.
    #[test]
    fn the_last_pictures_from_memory_are_not_what_a_seek_brought() {
        let mut seen = LastSeen {
            position: Some(599.9),
            read: SIZE,
            ..refused()
        };
        assert!(seen.searches(Some(600.0), Some(600.0)));
        // They have been read by then, or not yet.
        for read in [Some(99 * MIB), None] {
            let mut never = LastSeen { size: None, ..seen };
            let mut seen = seen;
            seen.held(read, None, Some(600.0), true);
            assert_eq!(seen.end(), WebEnd::Stopped, "{read:?}");
            // A broadcast, or a server that has never named a size: none was lost.
            never.held(read, None, Some(600.0), true);
            assert_eq!(never.end(), WebEnd::Whole, "{read:?}");
        }
        for (at, tail) in [
            (Some(595.0), true),
            (Some(594.9), false),
            (Some(600.1), true),
            (None, false),
        ] {
            assert_eq!(seen.is_tail(at, None), tail, "{at:?}");
            assert_eq!(seen.is_led_to_tail(at, None), tail, "{at:?}");
        }
        // The film plays into them from where the viewer went, with a picture now and then.
        for (target, from) in [(594.5, None), (594.5, Some(594.6)), (580.0, Some(591.0))] {
            let mut seen = seen;
            seen.landing = Landing::default();
            seen.landing.asks(Some(target));
            seen.landing.seeks(Some(60.0));
            from.into_iter().for_each(|at| seen.landing.is_at(at));
            assert!(!seen.is_led_to_tail(Some(595.5), None), "{target}");
        }
        seen.landing = Landing::default();
        assert!(!seen.is_led_to_tail(Some(598.0), None), "nobody asked");
    }

    #[test]
    fn libmpv_looks_for_a_last_picture_by_itself() {
        // Nobody asked for that seek, so it is none of the viewer's.
        let mut landing = Landing::default();
        assert!(!landing.seeks(Some(240.0)));
        assert_eq!(landing, Landing::default());
        let length = Some(600.0);
        assert!(BROKEN.searches(Some(599.9), length));
        // A loop goes back, a step stays, and one near the end already is at its end.
        assert!(!BROKEN.searches(Some(120.0), length) && !BROKEN.searches(Some(239.9), length));
        let position = Some(597.0);
        let near = LastSeen { position, ..BROKEN };
        assert!(!near.searches(Some(599.9), length));
        // The viewer went there, whether libmpv has begun or not. Not to another place.
        for (target, searches) in [(Some(599.0), false), (None, false), (Some(300.0), true)] {
            let mut seen = BROKEN;
            seen.landing.asks(target);
            assert_eq!(seen.searches(Some(599.9), length), searches, "{target:?}");
            assert!(seen.landing.seeks(Some(240.0)));
            assert_eq!(seen.searches(Some(599.9), length), searches, "{target:?}");
        }
        // What it read there tells nothing of where the connection was lost.
        for (searched, end) in [(true, WebEnd::Lost), (false, WebEnd::Whole)] {
            let mut seen = BROKEN;
            seen.held(SIZE, SIZE, length, searched);
            assert_eq!(seen.end(), end, "searched {searched}");
        }
    }

    #[test]
    fn the_next_seek_starts_where_the_last_one_was_to_go() {
        let mut landing = Landing::default();
        assert_eq!(landing.heads_from(Some(60.0)), Some(60.0));
        landing.asks(Some(240.0));
        assert!(landing.is_asked());
        assert_eq!(landing.heads_from(Some(60.0)), Some(240.0));
        landing.seeks(Some(60.0));
        assert!(!landing.is_asked());
        assert_eq!(landing.heads_from(Some(238.5)), Some(240.0));
        landing.asks(None);
        assert_eq!(landing.heads_from(Some(60.0)), None);
        assert_eq!(sought(&[240.0, 240.1]).heads_from(Some(240.1)), Some(240.1));
    }

    #[test]
    fn seeks_in_a_row_leave_from_where_the_film_was_played() {
        let mut landing = sought(&[240.0]);
        landing.asks(None);
        landing.seeks(Some(240.0));
        landing.is_at(300.0);
        assert_eq!(landing.before(), Some(60.0));
        // One of them arrives, and nothing is left of those before it.
        landing.is_at(300.1);
        assert_eq!(landing.before(), None);
        landing.asks(None);
        assert!(landing.seeks(Some(310.0)));
        assert_eq!(landing.before(), Some(310.0));
    }

    #[test]
    fn a_break_needs_all_three_signs() {
        assert_eq!(BROKEN.end(), WebEnd::Lost);
        for (what, seen) in [
            (
                "nothing failed",
                LastSeen {
                    lost: false,
                    ..BROKEN
                },
            ),
            // It has reconnected, and everything came.
            (
                "all of it came",
                LastSeen {
                    read: BROKEN.size,
                    ..BROKEN
                },
            ),
            (
                "only the tail is left",
                LastSeen {
                    read: Some(98 * MIB + 1),
                    ..BROKEN
                },
            ),
            (
                "more came than was named",
                LastSeen {
                    read: Some(300 * MIB),
                    ..BROKEN
                },
            ),
            (
                "played to its end",
                LastSeen {
                    position: Some(595.5),
                    ..BROKEN
                },
            ),
            (
                "longer than its header says",
                LastSeen {
                    position: Some(700.0),
                    ..BROKEN
                },
            ),
            (
                "no size",
                LastSeen {
                    size: None,
                    ..BROKEN
                },
            ),
            (
                "a size of nothing",
                LastSeen {
                    size: Some(0),
                    ..BROKEN
                },
            ),
            (
                "no length",
                LastSeen {
                    duration: None,
                    ..BROKEN
                },
            ),
            (
                "it never played",
                LastSeen {
                    position: None,
                    ..BROKEN
                },
            ),
        ] {
            assert_eq!(seen.end(), WebEnd::Whole, "{what}");
        }
    }

    /// BROKEN, and the log has nothing but an HTTP status.
    const REFUSED: LastSeen = LastSeen {
        lost: false,
        refused: true,
        ..BROKEN
    };

    #[test]
    fn a_refusal_is_a_break_when_time_and_bytes_are_left() {
        assert_eq!(REFUSED.end(), WebEnd::Lost);
        let mut seen = REFUSED;
        seen.held(None, None, None, false);
        assert_eq!(seen.end(), WebEnd::Lost, "after the look at the end");
    }

    /// A cover or a subtitle was refused, and nothing says that the film is not whole.
    #[test]
    fn a_refusal_of_something_else_is_no_break() {
        for (what, seen) in [
            (
                "all of it came",
                LastSeen {
                    read: BROKEN.size,
                    ..REFUSED
                },
            ),
            (
                "played to its end",
                LastSeen {
                    position: Some(599.0),
                    ..REFUSED
                },
            ),
            (
                "no size",
                LastSeen {
                    size: None,
                    ..REFUSED
                },
            ),
            (
                "no length",
                LastSeen {
                    duration: None,
                    ..REFUSED
                },
            ),
        ] {
            assert_eq!(seen.end(), WebEnd::Whole, "{what}");
        }
    }

    #[test]
    fn a_small_file_has_a_tail_too() {
        let song = LastSeen {
            read: Some(MIB - 65_536),
            size: Some(MIB),
            ..BROKEN
        };
        assert_eq!(song.end(), WebEnd::Whole);
        let more = LastSeen {
            read: Some(MIB - 65_537),
            ..song
        };
        assert_eq!(more.end(), WebEnd::Lost);
    }

    #[test]
    fn the_log_tells_a_lost_connection() {
        for line in [
            "ffmpeg: http: Stream ends prematurely at 84363, should be 166064",
            "ffmpeg: http: Will reconnect at 84363 in 1 second(s), error=End of file.",
            "[ffmpeg] http: HTTP error 404 Not Found",
            "curl: HTTP error 502",
            "ffmpeg: http: HTTP error 503 Busy",
            "curl: transfer failed: Failure when receiving data from the peer",
            "curl: Failure when receiving data from the peer, retrying (#1) from 84363",
        ] {
            assert!(is_lost_connection(line), "{line}");
        }
        for line in [
            "ffmpeg/audio: flac: invalid residual",
            "curl: HTTP error 416",
            "ffmpeg/demuxer: matroska,webm: File ended prematurely at pos. 1000",
        ] {
            assert!(!is_lost_connection(line), "{line}");
        }
    }

    #[test]
    fn only_a_web_server_is_one() {
        for location in ["http://a/b.mp4", "HTTPS://a/b.mp4"] {
            assert!(is_web_address(location), "{location}");
        }
        for location in [
            "/tmp/http://a.mp4",
            "okpjellyfin://a/Music.flac",
            "edl://http://a",
            "smb://a/b",
            "a.mp4",
        ] {
            assert!(!is_web_address(location), "{location}");
        }
    }
}
