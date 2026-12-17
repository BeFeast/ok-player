//! Stage a seekable Matroska excerpt. All offsets remain those of the original
//! file so the normal FFmpeg input seek and timestamp handling still apply.

use super::excerpt::{BLOCK, Plan, Stage};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

const EBML: u64 = 0x1a45dfa3;
const SEGMENT: u64 = 0x18538067;
const SEEK_HEAD: u64 = 0x114d9b74;
const INFO: u64 = 0x1549a966;
const TRACKS: u64 = 0x1654ae6b;
const CUES: u64 = 0x1c53bb6b;
const CLUSTER: u64 = 0x1f43b675;
const VOID: u64 = 0xec;
const CRC: u64 = 0xbf;
const MAX_METADATA: u64 = 64 * BLOCK;
const MAX_INDEX_ENTRIES: usize = 250_000;

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "A valid indexed Matroska file is required.",
    )
}

fn uint(bytes: &[u8]) -> io::Result<u64> {
    // A zero-length EBML unsigned integer has value zero (e.g. CueTime).
    if bytes.len() > 8 {
        return Err(invalid());
    }
    Ok(bytes.iter().fold(0, |n, &b| (n << 8) | u64::from(b)))
}

// EBML IDs retain the leading length bit. Sizes strip it and reserve the
// all-ones value for an unknown length.
fn vint(bytes: &mut &[u8], id: bool) -> io::Result<u64> {
    let n = bytes.first().ok_or_else(invalid)?.leading_zeros() as usize + 1;
    if n > (if id { 4 } else { 8 }) || n > bytes.len() {
        return Err(invalid());
    }
    let value = uint(&bytes[..n])?;
    *bytes = &bytes[n..];
    if id {
        return Ok(value);
    }
    let mask = (1 << (7 * n)) - 1;
    Ok(if value & mask == mask {
        u64::MAX
    } else {
        value & mask
    })
}

#[derive(Clone, Copy)]
struct Element {
    id: u64,
    data: u64,
    end: u64,
}

fn header(bytes: &[u8], offset: u64, limit: u64) -> io::Result<Element> {
    let mut rest = bytes;
    let id = vint(&mut rest, true)?;
    let size = vint(&mut rest, false)?;
    let data = offset
        .checked_add((bytes.len() - rest.len()) as u64)
        .ok_or_else(invalid)?;
    let end = if size == u64::MAX && id == SEGMENT {
        limit
    } else {
        data.checked_add(size).ok_or_else(invalid)?
    };
    if data > end || end > limit {
        return Err(invalid());
    }
    Ok(Element { id, data, end })
}

fn children(mut bytes: &[u8]) -> impl Iterator<Item = io::Result<(u64, &[u8])>> {
    std::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        let source = std::mem::take(&mut bytes);
        Some(header(source, 0, source.len() as u64).map(|element| {
            bytes = &source[element.end as usize..];
            (
                element.id,
                &source[element.data as usize..element.end as usize],
            )
        }))
    })
}

fn field(bytes: &[u8], wanted: u64) -> io::Result<Option<&[u8]>> {
    let mut found = None;
    for entry in children(bytes) {
        let (id, value) = entry?;
        if id == wanted && found.replace(value).is_some() {
            return Err(invalid());
        }
    }
    Ok(found)
}

fn number(bytes: &[u8], id: u64) -> io::Result<u64> {
    uint(field(bytes, id)?.ok_or_else(invalid)?)
}

fn video_track(bytes: &[u8]) -> io::Result<u64> {
    for entry in children(bytes) {
        let (id, track) = entry?;
        if id == 0xae && number(track, 0x83)? == 1 {
            // Use the same first video stream that the clip exporter maps.
            let n = number(track, 0xd7)?;
            if n == 0 {
                return Err(invalid());
            }
            return Ok(n);
        }
    }
    Err(invalid())
}

fn index(bytes: &[u8], segment: Element, track: u64) -> io::Result<Vec<(u64, u64)>> {
    let mut points = Vec::new();
    for entry in children(bytes) {
        let (id, cue) = entry?;
        if id != 0xbb {
            continue;
        }
        let time = number(cue, 0xb3)?;
        for position in children(cue) {
            let (id, pos) = position?;
            if id == 0xb7 && number(pos, 0xf7)? == track {
                let offset = segment
                    .data
                    .checked_add(number(pos, 0xf1)?)
                    .ok_or_else(invalid)?;
                if offset >= segment.end || points.len() >= MAX_INDEX_ENTRIES {
                    return Err(invalid());
                }
                points.push((time, offset));
            }
        }
    }
    points.sort_unstable();
    points.dedup();
    if points.len() < 2
        || points
            .windows(2)
            .any(|w| w[0].0 == w[1].0 || w[0].1 > w[1].1)
    {
        return Err(invalid());
    }
    Ok(points)
}

impl Stage<'_> {
    fn at(&mut self, pos: u64, limit: u64) -> io::Result<Element> {
        header(
            &self.bytes(pos, pos.saturating_add(12).min(limit))?,
            pos,
            limit,
        )
    }
}

pub(super) fn plan_mkv(file: &mut Stage<'_>, start: f64, end: f64) -> io::Result<Plan> {
    let length = file.length;
    if length > i64::MAX as u64 || !(0.0 <= start && start < end && end.is_finite()) {
        return Err(invalid());
    }
    let mut plan = Plan::default();
    let ebml = file.at(0, length)?;
    if ebml.id != EBML || ebml.end > BLOCK {
        return Err(invalid());
    }
    let doc = file.bytes(ebml.data, ebml.end)?;
    if !matches!(field(&doc, 0x4282)?, Some(b"matroska" | b"webm")) {
        return Err(invalid());
    }
    let segment = file.at(ebml.end, length)?;
    if segment.id != SEGMENT {
        return Err(invalid());
    }

    // FFmpeg processes the seek heads before it defers reading Cues until
    // the first seek. Include referenced metadata even when stored at EOF.
    let mut pending = BTreeMap::new();
    let mut pos = segment.data;
    let mut visited = BTreeSet::new();
    let mut metadata = 0;
    let mut scale = None;
    let mut track = None;
    let mut cues = None;
    let mut first_cluster = None;
    loop {
        let expected = if first_cluster.is_none() {
            None
        } else if let Some((offset, id)) = pending.pop_first() {
            pos = offset;
            Some(id)
        } else {
            break;
        };
        let item = file.at(pos, segment.end)?;
        if expected.is_some_and(|id| item.id != id) {
            return Err(invalid());
        }
        if item.id == CLUSTER {
            first_cluster = Some(pos);
            continue;
        }
        if !visited.insert(pos) {
            continue;
        }
        metadata += item.end - pos;
        if visited.len() > 64 || metadata > MAX_METADATA {
            return Err(invalid());
        }
        match item.id {
            SEEK_HEAD => {
                let head = file.bytes(item.data, item.end)?;
                for entry in children(&head) {
                    let (id, seek) = entry?;
                    if id == 0x4dbb {
                        let target = number(seek, 0x53ab)?;
                        if target != CLUSTER {
                            let offset = segment
                                .data
                                .checked_add(number(seek, 0x53ac)?)
                                .ok_or_else(invalid)?;
                            pending.insert(offset, target);
                            if pending.len() > 64 {
                                return Err(invalid());
                            }
                        }
                    }
                }
            }
            INFO => {
                let info = file.bytes(item.data, item.end)?;
                let value = field(&info, 0x2ad7b1)?
                    .map(uint)
                    .transpose()?
                    .unwrap_or(1_000_000);
                if value == 0 || scale.replace(value).is_some() {
                    return Err(invalid());
                }
            }
            TRACKS if track.is_none() => {
                track = Some(video_track(&file.bytes(item.data, item.end)?)?)
            }
            CUES if cues.is_none() => cues = Some(file.bytes(item.data, item.end)?),
            VOID | CRC | 0x1043a770 | 0x1254c367 | 0x1941a469 => {
                plan.include(pos, item.end, true)?
            }
            _ => return Err(invalid()),
        }
        pos = item.end;
    }

    let first = first_cluster.ok_or_else(invalid)?;
    let points = index(
        &cues.ok_or_else(invalid)?,
        segment,
        track.ok_or_else(invalid)?,
    )?;
    let seconds = scale.ok_or_else(invalid)? as f64 / 1e9;
    if points[0].1 < first {
        return Err(invalid());
    }
    // Keep the preceding keyframe for decoder/audio preroll. Include the
    // cluster after B too, covering delayed packets and cues within a cluster.
    let before = points.partition_point(|&(t, _)| t as f64 * seconds <= start - 2.0);
    let from = before.checked_sub(1).map_or(first, |i| points[i].1);
    let after = points.partition_point(|&(t, _)| t as f64 * seconds <= end + 2.0);
    let until = if let Some(&(_, offset)) = points.get(after) {
        let last = file.at(offset, segment.end)?;
        if last.id != CLUSTER {
            return Err(invalid());
        }
        last.end
    } else {
        segment.end
    };
    if file.at(from, segment.end)?.id != CLUSTER {
        return Err(invalid());
    }
    // Cover the initial stream probe independently from the selected range.
    plan.include(0, (first + 8 * BLOCK).min(segment.end), true)?;
    plan.include(from, until, false)?;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom};

    fn stage_mkv(
        length: u64,
        start: f64,
        end: f64,
        mut read: impl FnMut(u64, usize) -> io::Result<Vec<u8>>,
        out: &mut std::fs::File,
    ) -> io::Result<u64> {
        let mut read = |offset, size, _| read(offset, size);
        let mut file = Stage::new(length, &mut read, out);
        let plan = plan_mkv(&mut file, start, end)?;
        file.transfer(plan, || Ok(()))
    }

    fn prefix(id: u64, size: u64) -> Vec<u8> {
        let mut bytes: Vec<_> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        bytes.extend_from_slice(&(0x1000_0000 | u32::try_from(size).unwrap()).to_be_bytes());
        bytes
    }

    fn element(id: u64, body: &[u8]) -> Vec<u8> {
        [prefix(id, body.len() as u64), body.to_owned()].concat()
    }

    fn position(track: u8, pos: u64) -> Vec<u8> {
        element(
            0xb7,
            &[element(0xf7, &[track]), element(0xf1, &pos.to_be_bytes())].concat(),
        )
    }

    fn cue(time: u64, pos: u64) -> Vec<u8> {
        // An unrelated track points elsewhere in the same cue.
        element(
            0xbb,
            &[
                element(0xb3, &time.to_be_bytes()),
                position(1, 0),
                position(2, pos),
            ]
            .concat(),
        )
    }

    #[test]
    fn sparse_excerpt_preserves_original_offsets_and_skips_unrelated_clusters() {
        let mut front = element(EBML, &element(0x4282, b"matroska"));
        front.extend([0x18, 0x53, 0x80, 0x67, 0xff]);
        let base = front.len() as u64;
        let index_pos = 40 * BLOCK;
        let seek = [
            element(0x53ab, &(CUES as u32).to_be_bytes()),
            element(0x53ac, &(index_pos - base).to_be_bytes()),
        ]
        .concat();
        front.extend(element(SEEK_HEAD, &element(0x4dbb, &seek)));
        front.extend(element(
            INFO,
            &element(0x2ad7b1, &2_000_000_u32.to_be_bytes()),
        ));
        front.extend(element(
            TRACKS,
            &element(0xae, &[element(0xd7, &[2]), element(0x83, &[1])].concat()),
        ));
        let first = front.len() as u64;
        let offsets = [
            first,
            12 * BLOCK,
            20 * BLOCK,
            23 * BLOCK,
            26 * BLOCK,
            index_pos,
        ];
        let mut pieces = vec![(0, front)];
        let mut cues = Vec::new();
        for (i, pair) in offsets.windows(2).enumerate() {
            pieces.push((pair[0], prefix(CLUSTER, pair[1] - pair[0] - 8)));
            cues.extend(cue(i as u64 * 5000, pair[0] - base));
        }
        let index = element(CUES, &cues);
        let len = index_pos + index.len() as u64;
        pieces.push((index_pos, index.clone()));
        let mut requests = Vec::new();
        let read = |pos: u64, size: usize| {
            requests.push((pos, size as u64));
            assert!(size <= 16 * BLOCK as usize);
            let mut bytes = vec![0x5a; size];
            for (offset, data) in &pieces {
                if (pos..pos + size as u64).contains(offset) {
                    let relative = (offset - pos) as usize;
                    bytes[relative..relative + data.len()].copy_from_slice(data);
                }
            }
            Ok(bytes)
        };
        let mut out = tempfile::tempfile().unwrap();
        stage_mkv(len, 24.0, 26.0, read, &mut out).unwrap();
        assert_eq!(out.metadata().unwrap().len(), len);
        assert_eq!(requests.len(), 7);
        assert!(requests.contains(&(BLOCK, 8 * BLOCK)));
        for block in [15, 32] {
            assert!(
                !requests
                    .iter()
                    .any(|&(pos, n)| (pos..pos + n).contains(&(block * BLOCK)))
            );
        }
        for (block, expected) in [(2, 0x5a), (15, 0), (21, 0x5a), (25, 0x5a), (32, 0)] {
            out.seek(SeekFrom::Start(block * BLOCK)).unwrap();
            let mut value = [0];
            out.read_exact(&mut value).unwrap();
            assert_eq!(value, [expected]);
        }
        let mut tail = Vec::new();
        out.seek(SeekFrom::Start(index_pos)).unwrap();
        out.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, index);
    }

    #[test]
    fn rejects_truncated_headers_and_cues_outside_the_segment() {
        assert!(header(&[0, 0x80], 0, 100).is_err());
        assert!(header(&[0x1f, 0x43], 0, 100).is_err());
        assert!(header(&[0xec, 0xff], 0, 100).is_err());
        assert!(header(&[0xec, 0x84], 10, 15).is_err());
        let segment = Element {
            id: SEGMENT,
            data: 12,
            end: 100,
        };
        for bad in [9, 88, u64::MAX] {
            assert!(index(&[cue(0, 10), cue(10, bad)].concat(), segment, 2).is_err());
        }
        assert!(index(&cue(0, 10), segment, 2).is_err());
    }

    #[test]
    fn rejects_short_reads_and_propagates_cancellation() {
        let mut out = tempfile::tempfile().unwrap();
        let short = stage_mkv(100, 0.0, 1.0, |_, _| Ok(vec![]), &mut out).unwrap_err();
        assert_eq!(short.kind(), io::ErrorKind::InvalidData);
        let cancelled = stage_mkv(
            100,
            0.0,
            1.0,
            |_, _| Err(io::ErrorKind::Interrupted.into()),
            &mut out,
        )
        .unwrap_err();
        assert_eq!(cancelled.kind(), io::ErrorKind::Interrupted);
    }
}
