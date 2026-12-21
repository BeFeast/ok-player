//! Direct Play MPEG-TS and Blu-ray M2TS have no general-purpose time index.
//! Sample the original video PES clock at a few byte positions, then stage a
//! contiguous interval. Keep the original PTS so output trimming is independent
//! of the first decodable keyframe in the excerpt.
use super::excerpt::{BLOCK, BUDGET, MAX_RANGE, ReadRange};
use std::io::{self, Seek, Write};

const CLOCK: f64 = 90_000.;
const SAMPLE: u64 = BLOCK / 2;
const SYNC_ERROR: &str = "Could not locate this selection on a continuous TS video timeline.";

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, SYNC_ERROR)
}

#[derive(Clone, Copy)]
struct Layout {
    stride: u64,
    prefix: usize,
}

impl Layout {
    fn detect(bytes: &[u8]) -> io::Result<Self> {
        for (stride, prefix) in [(188, 0), (192, 4)] {
            if (0..8).all(|i| bytes.get(i * stride + prefix) == Some(&0x47)) {
                return Ok(Self {
                    stride: stride as u64,
                    prefix,
                });
            }
        }
        Err(invalid())
    }

    fn align(self, pos: u64) -> u64 {
        pos - pos % self.stride
    }

    fn is_audio(self, pid: u16, kind: u8) -> bool {
        // Blu-ray private PES also carry presentation graphics (PID 0x1200
        // and above). Their timestamps are unrelated to the playback origin.
        matches!(kind, 0xc0..=0xdf)
            || (matches!(kind, 0xbd | 0xfd)
                && self.stride == 192
                && (0x1100..=0x111f).contains(&pid))
    }

    fn timestamps(self, bytes: &[u8]) -> impl Iterator<Item = (u16, u8, f64)> {
        bytes
            .chunks_exact(self.stride as usize)
            .filter_map(move |packet| {
                let ts = &packet[self.prefix..];
                // Payload unit start, no transmission error or scrambling.
                if ts[0] != 0x47 || ts[1] & 0xc0 != 0x40 || ts[3] & 0xd0 != 0x10 {
                    return None;
                }
                let pid = u16::from_be_bytes([ts[1] & 31, ts[2]]);
                let offset = if ts[3] & 0x20 != 0 {
                    5 + usize::from(ts[4])
                } else {
                    4
                };
                let pes = ts.get(offset..offset + 14)?;
                if pes[..3] != [0, 0, 1]
                    || pes[6] & 0xc0 != 0x80
                    || pes[7] & 0x80 == 0
                    || pes[8] < 5
                    || pes[9] >> 4 != pes[7] >> 6
                    || pes[9] & pes[11] & pes[13] & 1 == 0
                {
                    return None;
                }
                let pts = (u64::from(pes[9] & 14) << 29)
                    | (u64::from(pes[10]) << 22)
                    | (u64::from(pes[11] & 0xfe) << 14)
                    | (u64::from(pes[12]) << 7)
                    | u64::from(pes[13] >> 1);
                Some((pid, pes[3], pts as f64 / CLOCK))
            })
    }
}

#[derive(Clone, Copy)]
struct Point {
    offset: u64,
    time: f64,
}

struct Timeline<'a, 'b> {
    layout: Layout,
    video: u16,
    first: Point,
    last: Point,
    length: u64,
    fetched: u64,
    read: &'a mut ReadRange<'b>,
}

impl Timeline<'_, '_> {
    fn sample(&mut self, pos: u64) -> io::Result<Point> {
        let offset = self.layout.align(pos);
        for limit in [SAMPLE, 4 * SAMPLE] {
            let count = (self.length - offset).min(limit);
            self.fetched += count;
            if self.fetched > BUDGET {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            let bytes = (self.read)(offset, count as usize, None)?;
            if let Some((_, _, time)) = self
                .layout
                .timestamps(&bytes)
                .find(|&(pid, kind, _)| pid == self.video && (0xe0..=0xef).contains(&kind))
            {
                return Ok(Point { offset, time });
            }
            if count < limit {
                break;
            }
        }
        Err(invalid())
    }

    // Interpolation is fast on constant-rate streams. Bound each step away
    // from either endpoint to keep converging on variable-rate movies.
    fn boundary(&mut self, target: f64, before: bool) -> io::Result<u64> {
        let mut lo = self.first;
        let mut hi = self.last;
        if target <= lo.time {
            return Ok(0);
        }
        if target >= hi.time {
            return Ok(self.length);
        }
        for _ in 0..28 {
            let span = hi.offset - lo.offset;
            if span <= SAMPLE || hi.time - lo.time <= 0.5 {
                break;
            }
            let fraction = ((target - lo.time) / (hi.time - lo.time)).clamp(0.15, 0.85);
            let mid = self.sample(lo.offset + (fraction * span as f64) as u64)?;
            if mid.time < lo.time - 0.5 || mid.time > hi.time + 0.5 {
                return Err(invalid());
            }
            if mid.time <= target {
                lo = mid;
                if before && target - lo.time < 0.5 {
                    break;
                }
            } else {
                hi = mid;
                if !before && hi.time - target < 0.5 {
                    break;
                }
            }
        }
        Ok(if before { lo.offset } else { hi.offset })
    }
}

pub(super) fn stage(
    length: u64,
    start: f64,
    end: f64,
    read: &mut ReadRange<'_>,
    out: &mut std::fs::File,
) -> io::Result<(u64, f64)> {
    if length > 1 << 40 {
        return Err(invalid());
    }
    let count = length.min(2 * BLOCK);
    let head = read(0, count as usize, None)?;
    let layout = Layout::detect(&head)?;
    let (video, _, first) = layout
        .timestamps(&head)
        .find(|&(_, kind, _)| (0xe0..=0xef).contains(&kind))
        .ok_or_else(invalid)?;
    // Audio priming can precede the first picture. mpv and FFmpeg both use
    // the earliest A/V presentation timestamp as their zero for this file.
    let origin = layout
        .timestamps(&head)
        .filter(|&(pid, kind, _)| pid == video || layout.is_audio(pid, kind))
        .map(|(_, _, time)| time)
        .fold(first, f64::min);
    let tail_offset = layout.align(length - count);
    let tail = if tail_offset == 0 {
        None
    } else {
        Some(read(tail_offset, (length - tail_offset) as usize, None)?)
    };
    let tail_bytes = tail.as_deref().unwrap_or(&head);
    let last = layout
        .timestamps(tail_bytes)
        .filter(|&(pid, kind, _)| pid == video && (0xe0..=0xef).contains(&kind))
        .map(|(_, _, time)| time)
        .reduce(f64::max)
        .ok_or_else(invalid)?;
    if first - origin > 2. || last <= first || origin + end > last + 1. {
        return Err(invalid());
    }
    let mut timeline = Timeline {
        layout,
        video,
        length,
        read,
        fetched: count + tail.as_ref().map_or(0, |v| v.len() as u64),
        first: Point {
            offset: 0,
            time: first,
        },
        last: Point {
            offset: length,
            time: last,
        },
    };
    // Decode from well before A so repeated PAT/PMT and a complete GOP
    // precede the selected frame. Leave room for reorder and audio at B.
    let from = timeline.boundary(origin + start - 10., true)?;
    let to = timeline.boundary(origin + end + 3., false)?;
    if to <= from {
        return Err(invalid());
    }
    let total = timeline.fetched + to - from;
    if total > BUDGET {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    out.rewind()?;
    out.set_len(0)?;
    let mut pos = from;
    while pos < to {
        let size = MAX_RANGE.min(to - pos);
        out.write_all(&(timeline.read)(pos, size as usize, Some(total))?)?;
        pos += size;
    }
    Ok((total, origin))
}
