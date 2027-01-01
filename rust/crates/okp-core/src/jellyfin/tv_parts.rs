//! The parts of a copied MP4 film, by its key frames.
//!
//! Jellyfin lists a copied film in parts of equal length unless it has read the key frames,
//! which it does for Matroska alone. ffmpeg can only cut at a key frame, so the parts of an MP4
//! are longer than the list says, and after a seek the clock and the picture are apart, by
//! minutes later in the film. The server begins a part where its address says. So the list is
//! made here, and the film needs no encoder.
//!
//! The list of a Matroska film is right from its beginning. After a seek ffmpeg counts anew from
//! where it is, so there too the parts are cut at each key frame, and one that ffmpeg would count
//! wrong is reached from an earlier one.

/// Seconds of a part, as the server is asked for them. The least there is: ffmpeg then cuts at
/// each key frame, and the list does not depend on where it began.
pub(super) const LENGTH: &str = "SegmentLength=1";
/// For a film whose key frames nobody knows. Its parts are longer than the list says, and the
/// least so if they are asked for as long as key frames usually are apart.
pub(super) const LONG: &str = "SegmentLength=6";
// At twice playback speed this lead-in already consumes the seek timeout.
const LONG_LEAD_IN: f64 = 90.0;
const CUT_EPSILON: f64 = 1e-6;
const TICKS: f64 = 1e7;
/// Seconds before a key frame in which a film may as well open at it: about one picture. To show the
/// last picture of a part the player reads the whole part and the one before it.
const NEAR: f64 = 0.05;

/// Who knows the key frames of the film that is copied.
pub(super) enum Cuts {
    /// Nobody, or an encoder cuts wherever it is told to.
    Unknown,
    /// The server, and its list has them.
    Listed,
    Here(Parts),
}

pub(super) struct Parts {
    /// Seconds from the start of the film. The first one is its beginning.
    starts: Vec<f64>,
    seconds: f64,
    /// Whether ffmpeg, begun at this part, cuts at every key frame after it. It counts whole
    /// seconds from where it began, and passes over a key frame that comes before its count.
    steady: Vec<bool>,
    /// The last skipped key before each advertised cut, including end of file.
    /// Present when cuts are spaced locally and a running copy may need to be rotated.
    preceding_keys: Option<Vec<f64>>,
}

/// The number of the part that `path` names. None for the header and the lists.
pub(super) fn number(path: &str) -> Option<usize> {
    let (_, rest) = path.split_once("hls1/main/")?;
    rest.split_once('.')?.0.parse().ok()
}

fn lengths(list: &str) -> impl Iterator<Item = f64> {
    list.lines().filter_map(|line| {
        let length = line.trim().strip_prefix("#EXTINF:")?;
        length.split(',').next()?.trim().parse::<f64>().ok()
    })
}

/// Whether the parts are just as long as they were asked for with [`LENGTH`]: the server could not
/// read the key frames. So it is with a Matroska film that has its tracks described at the end. A
/// film that does have a key frame each second loses nothing by longer parts.
pub(super) fn made_up(list: &str) -> bool {
    let lengths: Vec<_> = lengths(list).collect();
    let Some((_, rest)) = lengths.split_last() else {
        return false;
    };
    !rest.is_empty() && rest.iter().all(|length| (length - 1.0).abs() < 1e-6)
}

impl Parts {
    /// `keys`: the times of the key frames, in order.
    pub(super) fn of(mut keys: Vec<f64>, seconds: f64) -> Option<Self> {
        let first = *keys.first()?;
        // Another beginning would move every part, and what the server does with it is not known.
        if first.abs() > 0.2 || !seconds.is_finite() {
            return None;
        }
        keys[0] = 0.0;
        keys.retain(|key| *key < seconds);
        if keys.len() < 2 || keys.windows(2).any(|pair| pair[1] <= pair[0]) {
            return None;
        }
        Self::from_keys(keys, seconds, true)
    }

    fn from_keys(keys: Vec<f64>, seconds: f64, can_rotate: bool) -> Option<Self> {
        let mut steady = vec![true; keys.len()];
        let mut least = f64::INFINITY;
        for (at, key) in keys.iter().enumerate().rev() {
            let ahead = key - at as f64;
            // A key frame each second is as good as it gets. The times are rounded.
            steady[at] = least >= ahead - CUT_EPSILON;
            least = least.min(ahead);
        }
        let mut anchor = keys[0];
        let long_seek = keys.iter().zip(&steady).any(|(&key, &steady)| {
            if steady {
                anchor = key;
            }
            key - anchor > LONG_LEAD_IN
        });
        if can_rotate && long_seek {
            let mut starts = vec![0.0];
            let mut preceding_keys = vec![f64::NEG_INFINITY];
            let mut skipped = f64::NEG_INFINITY;
            for &key in &keys[1..] {
                if key - starts.last().unwrap() >= 1.0 - CUT_EPSILON {
                    starts.push(key);
                    preceding_keys.push(skipped);
                    skipped = f64::NEG_INFINITY;
                } else {
                    skipped = key;
                }
            }
            preceding_keys.push(skipped);
            return Some(Self {
                steady: vec![true; starts.len()],
                starts,
                seconds,
                preceding_keys: Some(preceding_keys),
            });
        }
        steady[0].then_some(Self {
            starts: keys,
            seconds,
            steady,
            preceding_keys: None,
        })
    }

    /// The parts of a list that the server has made from the key frames.
    pub(super) fn listed(server: &str) -> Option<Self> {
        let (mut starts, mut end) = (Vec::new(), 0.0);
        for length in lengths(server) {
            starts.push(end);
            end += length;
        }
        if !end.is_finite() || starts.windows(2).any(|pair| pair[1] <= pair[0]) {
            return None;
        }
        starts.retain(|start| *start < end);
        if starts.len() < 2 {
            return None;
        }
        Self::from_keys(starts, end, false)
    }

    /// The first segment whose end would differ if ffmpeg kept counting from `from`.
    pub(super) fn copy_limit(&self, from: usize) -> Option<usize> {
        let preceding = self.preceding_keys.as_ref()?;
        let start = *self.starts.get(from)?;
        (from + 1..=self.starts.len()).find_map(|next| {
            let threshold = start + (next - from) as f64 - CUT_EPSILON;
            let misses = self.starts.get(next).is_some_and(|key| *key < threshold);
            (misses || preceding[next] >= threshold).then_some(next - 1)
        })
    }

    pub(super) fn rotates(&self) -> bool {
        self.preceding_keys.is_some()
    }

    /// Where a film opens that is to go on at `start`. A place right before a part becomes the
    /// beginning of that part, in whole milliseconds, as the player is told, and never before it.
    pub(super) fn opening(&self, start: f64) -> f64 {
        let next = self.starts.iter().find(|at| **at > start);
        match next {
            Some(at) if start > 0.0 && at - start <= NEAR => (at * 1000.0 - 1e-6).ceil() / 1000.0,
            _ => start,
        }
    }

    fn length(&self, part: usize) -> f64 {
        self.starts.get(part + 1).unwrap_or(&self.seconds) - self.starts[part]
    }

    /// The server's playlist with the real parts. Nothing if it does not look like one.
    pub(super) fn list(&self, server: &str) -> Option<String> {
        let mut head = String::new();
        let mut address = None;
        for line in server.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if line.starts_with("#EXTINF:") || line == "#EXT-X-ENDLIST" {
                continue;
            } else if line.starts_with("#EXT-X-TARGETDURATION:") {
                let longest = (0..self.starts.len()).map(|part| self.length(part));
                // To the nearest second, as RFC 8216 compares them. The player goes back by this
                // much, so a second too many costs a part that nobody sees.
                let longest = longest.fold(1.0, f64::max).round();
                head.push_str(&format!("#EXT-X-TARGETDURATION:{longest}\n"));
            } else if line.starts_with('#') {
                head.push_str(line);
                head.push('\n');
            } else {
                address = address.or(Some(line));
            }
        }
        let address = address?;
        let mut list = head;
        for part in 0..self.starts.len() {
            let path = self.address(address, part)?;
            list.push_str(&format!("#EXTINF:{:.6},\n{path}\n", self.length(part)));
        }
        list.push_str("#EXT-X-ENDLIST\n");
        Some(list)
    }

    /// The address of another part than the one that `path` names.
    pub(super) fn address(&self, path: &str, part: usize) -> Option<String> {
        let (before, rest) = path.split_once("hls1/main/")?;
        let (_, rest) = rest.split_once('.')?;
        let (kind, query) = rest.split_once('?').unwrap_or((rest, ""));
        let ticks = |seconds: f64| (seconds * TICKS).round() as u64;
        let mut query: Vec<String> = query
            .split('&')
            .filter(|param| {
                let name = param.split('=').next().unwrap_or("");
                !name.is_empty()
                    && !name.eq_ignore_ascii_case("runtimeTicks")
                    && !name.eq_ignore_ascii_case("actualSegmentLengthTicks")
            })
            .map(str::to_owned)
            .collect();
        query.push(format!("runtimeTicks={}", ticks(self.starts[part])));
        query.push(format!(
            "actualSegmentLengthTicks={}",
            ticks(self.length(part))
        ));
        Some(format!(
            "{before}hls1/main/{part}.{kind}?{}",
            query.join("&")
        ))
    }

    /// What to ask the server for before the part at `path`, if ffmpeg would count wrong from
    /// there. It goes on from this one, and then the numbers fit.
    pub(super) fn before(&self, path: &str) -> Option<String> {
        let part = number(path)?;
        if *self.steady.get(part)? {
            return None;
        }
        let earlier = self.steady[..part].iter().rposition(|steady| *steady)?;
        self.address(path, earlier)
    }
}

/// Whether the key frames of this film are to be read: a container that Jellyfin does not look
/// into, and that [`super::mp4::keyframes`] reads.
pub(super) fn wanted(source: &serde_json::Value) -> bool {
    is_one_of(source, &["mp4", "m4v", "mov"])
}

/// Whether Jellyfin reads the key frames, as it does unless its settings say otherwise.
pub(super) fn is_listed(source: &serde_json::Value) -> bool {
    is_one_of(source, &["mkv", "matroska"])
}

fn is_one_of(source: &serde_json::Value, containers: &[&str]) -> bool {
    source["Container"].as_str().is_some_and(|names| {
        let mut names = names.split(',').map(str::trim);
        names.any(|name| containers.iter().any(|n| name.eq_ignore_ascii_case(n)))
    })
}

/// What ffmpeg does, begun at the key frame `from`: the starts of its parts.
#[cfg(test)]
pub(super) fn cuts(keys: &[f64], from: usize) -> Vec<f64> {
    let mut parts = vec![keys[from]];
    for key in &keys[from + 1..] {
        if key - keys[from] >= parts.len() as f64 - 1e-6 {
            parts.push(*key);
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "#EXTM3U\r\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:6\n\
        #EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-MAP:URI=\"hls1/main/-1.mp4?a=1&runtimeTicks=0\"\n\
        #EXTINF:6.000000, nodesc\nhls1/main/0.mp4?a=1&runtimeTicks=0&actualSegmentLengthTicks=60000000\n\
        #EXTINF:6.000000, nodesc\nhls1/main/1.mp4?a=1&runtimeTicks=60000000&actualSegmentLengthTicks=60000000\n\
        #EXT-X-ENDLIST\n";

    #[test]
    fn the_list_has_the_parts_that_the_server_can_cut() {
        let parts = Parts::of(vec![0.0, 10.427083, 20.854167, 30.5305], 35.0).unwrap();
        let list = parts.list(SERVER).unwrap();
        assert!(list.starts_with("#EXTM3U\n"), "{list}");
        assert!(
            list.contains("#EXT-X-TARGETDURATION:10\n")
                && list.contains("#EXT-X-MAP:URI=\"hls1/main/-1.mp4?a=1&runtimeTicks=0\"\n")
        );
        assert!(list.ends_with(
            "#EXTINF:10.427084,\nhls1/main/1.mp4?a=1&runtimeTicks=104270830&actualSegmentLengthTicks=104270840\n\
             #EXTINF:9.676333,\nhls1/main/2.mp4?a=1&runtimeTicks=208541670&actualSegmentLengthTicks=96763330\n\
             #EXTINF:4.469500,\nhls1/main/3.mp4?a=1&runtimeTicks=305305000&actualSegmentLengthTicks=44695000\n\
             #EXT-X-ENDLIST\n"
        ), "{list}");
        assert_eq!(list.matches("#EXTINF:").count(), 4);
        assert!(parts.list("#EXTM3U\n#EXT-X-ENDLIST\n").is_none());
    }

    #[test]
    fn the_longest_part_is_told_to_the_nearest_second() {
        for (second, seconds, told) in [
            (5.005, 10.005, 5),
            (5.4, 10.4, 5),
            (5.5, 10.5, 6),
            (0.4 + 5.0, 11.0, 6),
        ] {
            let list = Parts::of(vec![0.0, second], seconds)
                .unwrap()
                .list(SERVER)
                .unwrap();
            let line = format!("#EXT-X-TARGETDURATION:{told}\n");
            assert!(list.contains(&line), "{second} of {seconds}: {list}");
        }
    }

    #[test]
    fn a_film_opens_at_a_part_that_is_one_picture_away() {
        let parts = Parts::of(vec![0.0, 10.427083, 20.005, 30.0], 35.0).unwrap();
        for (start, opens) in [
            (20.0, 20.005),
            (19.96, 20.005),
            (19.9, 19.9),
            (20.005, 20.005),
            (20.1, 20.1),
            // Not at 10.427, which is before it.
            (10.42, 10.428),
            (0.0, 0.0),
            // Nothing begins there.
            (34.99, 34.99),
        ] {
            assert!((parts.opening(start) - opens).abs() < 1e-9, "{start}");
        }
    }

    #[test]
    fn a_part_from_which_ffmpeg_would_count_wrong_is_reached_from_an_earlier_one() {
        // Two key frames within a second, as in films with quick cuts.
        let keys = vec![0.0, 5.0, 9.0, 9.4, 14.0, 14.3, 14.6, 20.0, 26.0];
        let parts = Parts::of(keys.clone(), 30.0).unwrap();
        for part in 0..keys.len() {
            let fits = cuts(&keys, part) == keys[part..];
            assert_eq!(parts.steady[part], fits, "{part}");
            let path = format!("/Videos/x/hls1/main/{part}.mp4?a=1&runtimeTicks=5");
            let Some(earlier) = parts.before(&path) else {
                assert!(fits, "{part}");
                continue;
            };
            assert!(!fits, "{part}");
            let from: usize = earlier["/Videos/x/hls1/main/".len()..]
                .split('.')
                .next()
                .unwrap()
                .parse()
                .unwrap();
            assert!(from < part);
            assert_eq!(cuts(&keys, from), keys[from..], "{part} from {from}");
            let begins = format!("runtimeTicks={}&", (keys[from] * TICKS) as u64);
            assert!(earlier.contains(&begins), "{earlier}");
        }
        assert!(!parts.steady[2] && !parts.steady[5]);
        for path in [
            "/Videos/x/hls1/main/-1.mp4?a=1",
            "/Videos/x/main.m3u8",
            "/Videos/x/hls1/main/99.mp4",
        ] {
            assert!(parts.before(path).is_none(), "{path}");
        }
        // A key frame each second is no trouble.
        let even = Parts::of((0..50).map(f64::from).collect(), 50.0).unwrap();
        assert!(even.steady.iter().all(|steady| *steady));
    }

    #[test]
    fn the_parts_of_a_list_from_the_server_are_known_too() {
        let list = "#EXTM3U\n#EXTINF:5.000000, nodesc\na\n#EXTINF:4.000000, nodesc\nb\n\
            #EXTINF:0.400000, nodesc\nc\n#EXTINF:6.000000, nodesc\nd\n#EXT-X-ENDLIST\n";
        let parts = Parts::listed(list).unwrap();
        assert_eq!(parts.steady, [true, true, false, true]);
        assert!(Parts::listed("#EXTM3U\n").is_none());
    }

    #[test]
    fn a_film_whose_parts_cannot_be_told_keeps_the_list_of_the_server() {
        for (keys, seconds) in [
            (vec![], 30.0),
            (vec![0.0], 30.0),
            (vec![2.0, 10.0], 30.0),
            (vec![0.0, 10.0, 10.0], 30.0),
            (vec![0.0, 10.0], f64::NAN),
            (vec![0.0, 10.0], 5.0),
            // From the beginning on the server cuts otherwise than the list.
            (vec![0.0, 0.4, 10.0], 30.0),
        ] {
            assert!(Parts::of(keys.clone(), seconds).is_none(), "{keys:?}");
        }
        for (container, reads) in [
            ("mov,mp4,m4a,3gp,3g2,mj2", true),
            ("MP4", true),
            ("mkv", false),
            ("avi", false),
        ] {
            let source = serde_json::json!({"Container":container});
            assert_eq!(
                (wanted(&source), is_listed(&source)),
                (reads, container == "mkv")
            );
        }
        assert!(!wanted(&serde_json::json!({})));
    }
}
