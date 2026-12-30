//! A plain web address whose server goes away in the middle (#1762).
//!
//! libmpv reads such an address by itself and takes a lost connection for the end of the file. It
//! says in its log that a read failed, but also when it has reconnected by then, and a server that
//! names a wrong size makes a whole file look the same. The length in a file can be a guess. So no
//! single sign is enough, and the three of [`LastSeen::cut_short`] have to agree.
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

/// Whether this line of the log says that a read from the server failed. ffmpeg writes it up to
/// mpv 0.41, and curl since. A server that answers after that with an error leaves only the first line
/// of a try behind.
#[must_use]
pub fn is_lost_connection(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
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
}

impl LastSeen {
    /// Whether the connection was lost, and not the end reached: a read failed, a real part of the
    /// file never came, and more than the last seconds were left to play.
    #[must_use]
    pub fn cut_short(&self) -> bool {
        let unread = self.size.zip(self.read).is_some_and(|(size, read)| {
            size > 0 && size.saturating_sub(read) > TAIL_BYTES.max(size / TAIL_SHARE)
        });
        let left = self.duration.zip(self.position);
        self.lost && unread && left.is_some_and(|(length, at)| length - at > TAIL_SECONDS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: i64 = 1024 * 1024;

    /// A film of ten minutes and 100 MiB whose server went away after four.
    const BROKEN: LastSeen = LastSeen {
        lost: true,
        position: Some(240.0),
        duration: Some(600.0),
        read: Some(41 * MIB),
        size: Some(100 * MIB),
    };

    #[test]
    fn a_break_needs_all_three_signs() {
        assert!(BROKEN.cut_short());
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
            assert!(!seen.cut_short(), "{what}");
        }
    }

    #[test]
    fn a_small_file_has_a_tail_too() {
        let song = LastSeen {
            read: Some(MIB - 65_536),
            size: Some(MIB),
            ..BROKEN
        };
        assert!(!song.cut_short());
        assert!(
            LastSeen {
                read: Some(MIB - 65_537),
                ..song
            }
            .cut_short()
        );
    }

    #[test]
    fn the_log_tells_a_lost_connection() {
        for line in [
            "ffmpeg: http: Stream ends prematurely at 84363, should be 166064",
            "ffmpeg: http: Will reconnect at 84363 in 1 second(s), error=End of file.",
            "curl: transfer failed: Failure when receiving data from the peer",
            "curl: Failure when receiving data from the peer, retrying (#1) from 84363",
        ] {
            assert!(is_lost_connection(line), "{line}");
        }
        for line in [
            "ffmpeg/audio: flac: invalid residual",
            "curl: HTTP error 416",
            "curl: HTTP error 502",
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
