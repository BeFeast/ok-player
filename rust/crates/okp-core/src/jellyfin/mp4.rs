//! Random access to self-contained, non-fragmented ISO BMFF movies.
//! Preserve absolute offsets, the original movie clock and sample descriptions.
//! Only stage the index and complete chunks for probing and the requested GOPs.

use super::excerpt::{BLOCK, Plan, Stage};
use std::io;
use std::ops::Range;

const MAX_MOOV: u64 = 32 * BLOCK;

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "A self-contained indexed MP4 or MOV is required.",
    )
}

fn word(data: &[u8], at: usize) -> io::Result<u32> {
    let bytes = data
        .get(at..)
        .and_then(<[u8]>::first_chunk)
        .ok_or_else(invalid)?;
    Ok(u32::from_be_bytes(*bytes))
}

fn long(data: &[u8], at: usize) -> io::Result<u64> {
    let bytes = data
        .get(at..)
        .and_then(<[u8]>::first_chunk)
        .ok_or_else(invalid)?;
    Ok(u64::from_be_bytes(*bytes))
}

fn atom(data: &[u8], available: u64) -> io::Result<(&[u8], u64, u64)> {
    let kind = data.get(4..8).ok_or_else(invalid)?;
    let (header, size) = match word(data, 0)? {
        0 if kind == b"mdat" => (8, available),
        1 => (16, long(data, 8)?),
        n => (8, u64::from(n)),
    };
    if size < header || size > available {
        return Err(invalid());
    }
    Ok((kind, header, size))
}

struct Boxes<'a>(Vec<(&'a [u8], &'a [u8])>);

impl<'a> Boxes<'a> {
    fn parse(mut data: &'a [u8]) -> io::Result<Self> {
        let mut entries = Vec::new();
        while !data.is_empty() {
            if entries.len() >= 256 {
                return Err(invalid());
            }
            let (kind, header, size) = atom(data, data.len() as u64)?;
            entries.push((kind, &data[header as usize..size as usize]));
            data = &data[size as usize..];
        }
        Ok(Self(entries))
    }

    fn get(&self, name: &[u8]) -> io::Result<Option<&'a [u8]>> {
        let mut found = self.0.iter().filter(|(kind, _)| *kind == name);
        let first = found.next().map(|(_, body)| *body);
        if found.next().is_some() {
            return Err(invalid());
        }
        Ok(first)
    }

    fn require(&self, name: &[u8]) -> io::Result<&'a [u8]> {
        self.get(name)?.ok_or_else(invalid)
    }
}

fn timescale(header: &[u8]) -> io::Result<f64> {
    let scale = match header.first() {
        Some(0) => word(header, 12)?,
        Some(1) => word(header, 20)?,
        _ => return Err(invalid()),
    };
    if scale == 0 {
        return Err(invalid());
    }
    Ok(f64::from(scale))
}

// Common encoders trim a small decoder delay with an edit list. A leading
// empty edit delays the track in movie ticks. The media edit uses track ticks.
fn edit_offset(track: &Boxes<'_>, movie: f64, scale: f64) -> io::Result<f64> {
    let Some(edits) = track.get(b"edts")? else {
        return Ok(0.0);
    };
    let list = Boxes::parse(edits)?.require(b"elst")?;
    let width = match list.first() {
        Some(0) => 12,
        Some(1) => 20,
        _ => return Err(invalid()),
    };
    let count = word(list, 4)? as usize;
    if !(1..=2).contains(&count) || list.len() != 8 + width * count {
        return Err(invalid());
    }
    let mut offset = 0.0;
    for (i, row) in list[8..].chunks_exact(width).enumerate() {
        if word(row, width - 4)? != 0x0001_0000 {
            return Err(invalid());
        }
        let (duration, start) = if width == 12 {
            (u64::from(word(row, 0)?), i64::from(word(row, 4)? as i32))
        } else {
            (long(row, 0)?, long(row, 8)? as i64)
        };
        if start == -1 && i == 0 && count == 2 {
            offset = duration as f64 / movie;
        } else if start >= 0 && i + 1 == count {
            offset -= start as f64 / scale;
        } else {
            return Err(invalid());
        }
    }
    Ok(offset)
}

// FullBox header, entry count, then fixed-width rows. Validate lengths
// before considering any sample or chunk count supplied by the movie.
fn table(data: &[u8], width: usize) -> io::Result<&[u8]> {
    let n = word(data, 4)? as usize;
    if n == 0 || n > (MAX_MOOV as usize / width) || 8 + n * width != data.len() {
        return Err(invalid());
    }
    Ok(&data[8..])
}

struct Track<'a> {
    video: bool,
    scale: f64,
    offset: f64,
    stts: &'a [u8],
    samples: usize,
    boxes: Boxes<'a>,
}

fn track(data: &[u8], movie: f64) -> io::Result<Option<Track<'_>>> {
    let trak = Boxes::parse(data)?;
    let media = Boxes::parse(trak.require(b"mdia")?)?;
    let handler = media.require(b"hdlr")?.get(8..12).ok_or_else(invalid)?;
    let minf = Boxes::parse(media.require(b"minf")?)?;
    let dref = Boxes::parse(minf.require(b"dinf")?)?.require(b"dref")?;
    if word(dref, 4)? != 1 {
        return Err(invalid());
    }
    let refs = Boxes::parse(&dref[8..])?;
    if refs.0.len() != 1
        || !matches!(refs.0[0].0, b"url " | b"alis")
        || refs.0[0].1 != 1_u32.to_be_bytes()
    {
        return Err(invalid());
    }
    if !matches!(handler, b"vide" | b"soun") {
        return Ok(None);
    }
    let scale = timescale(media.require(b"mdhd")?)?;
    let offset = edit_offset(&trak, movie, scale)?;
    let boxes = Boxes::parse(minf.require(b"stbl")?)?;
    let stsd = boxes.require(b"stsd")?;
    if word(stsd, 4)? != 1 || boxes.get(b"senc")?.is_some() {
        return Err(invalid());
    }
    let descriptions = Boxes::parse(&stsd[8..])?;
    if descriptions.0.len() != 1
        || matches!(descriptions.0[0].0, b"encv" | b"enca" | b"drmi" | b"drms")
        || descriptions.0[0].1.get(6..8) != Some(&[0, 1])
    {
        return Err(invalid());
    }
    let stts = table(boxes.require(b"stts")?, 8)?;
    let mut samples = 0_u32;
    for run in stts.as_chunks::<8>().0 {
        let n = word(run, 0)?;
        if n == 0 || word(run, 4)? == 0 {
            return Err(invalid());
        }
        samples = samples.checked_add(n).ok_or_else(invalid)?;
    }
    // Bound presentation reordering so a fixed decode-time margin covers
    // every composition offset, including signed version 1 ctts entries.
    if let Some(ctts) = boxes.get(b"ctts")? {
        let mut total = 0_u32;
        for run in table(ctts, 8)?.as_chunks::<8>().0 {
            total = total.checked_add(word(run, 0)?).ok_or_else(invalid)?;
            let shift = match ctts[0] {
                0 => word(run, 4)?,
                1 => (word(run, 4)? as i32).unsigned_abs(),
                _ => return Err(invalid()),
            };
            if f64::from(shift) > scale * 2.0 {
                return Err(invalid());
            }
        }
        if total != samples {
            return Err(invalid());
        }
    }
    Ok(Some(Track {
        video: handler == b"vide",
        scale,
        offset,
        stts,
        samples: samples as usize,
        boxes,
    }))
}

impl Track<'_> {
    // Decode sample numbers are zero-based here, one-based in stss.
    fn sample(&self, seconds: f64) -> io::Result<usize> {
        let mut ticks = ((seconds - self.offset) * self.scale).floor().max(0.0) as u64;
        let mut i = 0;
        for run in self.stts.as_chunks::<8>().0 {
            let count = u64::from(word(run, 0)?);
            let delta = u64::from(word(run, 4)?);
            if ticks < count * delta {
                return Ok(i + (ticks / delta) as usize);
            }
            ticks -= count * delta;
            i += count as usize;
        }
        Ok(i)
    }

    fn keyframe(&self, start: f64) -> io::Result<f64> {
        let target = self.sample(start - 3.0)?;
        let mut chosen = None;
        let mut last = 0;
        for entry in table(self.boxes.require(b"stss")?, 4)?.as_chunks::<4>().0 {
            let number = word(entry, 0)? as usize;
            if number <= last || number > self.samples {
                return Err(invalid());
            }
            if number - 1 <= target {
                chosen = Some(number - 1);
            }
            last = number;
        }
        let mut remaining = chosen.ok_or_else(invalid)?;
        let mut seconds = self.offset;
        for run in self.stts.as_chunks::<8>().0 {
            let count = word(run, 0)? as usize;
            seconds += remaining.min(count) as f64 * f64::from(word(run, 4)?) / self.scale;
            if remaining < count {
                return Ok(seconds);
            }
            remaining -= count;
        }
        Err(invalid())
    }

    /// When each key frame is shown, in seconds of the film.
    fn keyframes(&self) -> io::Result<Vec<f64>> {
        let mut decode = self.stts.as_chunks::<8>().0.iter();
        let (mut count, mut delta, mut before, mut ticks) = (0_usize, 0_u64, 0_usize, 0_u64);
        let shifts = match self.boxes.get(b"ctts")? {
            Some(rows) => table(rows, 8)?,
            None => &[],
        };
        let mut shifts = shifts.as_chunks::<8>().0.iter();
        let (mut shift, mut shifted) = (0_i32, 0_usize);
        let (mut times, mut last) = (Vec::new(), 0);
        for entry in table(self.boxes.require(b"stss")?, 4)?.as_chunks::<4>().0 {
            let number = word(entry, 0)? as usize;
            if number <= last || number > self.samples {
                return Err(invalid());
            }
            last = number;
            while before + count < number {
                ticks += count as u64 * delta;
                before += count;
                let run = decode.next().ok_or_else(invalid)?;
                (count, delta) = (word(run, 0)? as usize, u64::from(word(run, 4)?));
            }
            while shifted < number
                && let Some(run) = shifts.next()
            {
                shifted += word(run, 0)? as usize;
                // An unsigned one is at most two seconds, see `track`.
                shift = word(run, 4)? as i32;
            }
            let shown = ticks + (number - 1 - before) as u64 * delta;
            times.push(self.offset + (shown as f64 + f64::from(shift)) / self.scale);
        }
        Ok(times)
    }

    fn select(
        &self,
        start: f64,
        end: f64,
        media: &[Range<u64>],
        wanted: &mut Plan,
    ) -> io::Result<()> {
        let first = self.sample(start)?;
        let last = self.sample(end + 3.0)?;
        let probe = self.sample(6.0)?;
        // A commentary or alternate audio track can finish before the video.
        // Keep its available packets and the initial probe. Only the picture
        // track must cover the complete selection.
        if self.video && (first >= last || self.sample(end - 0.25)? >= self.samples) {
            return Err(invalid());
        }
        let (offsets, width) = match (self.boxes.get(b"stco")?, self.boxes.get(b"co64")?) {
            (Some(rows), None) => (table(rows, 4)?, 4),
            (None, Some(rows)) => (table(rows, 8)?, 8),
            _ => return Err(invalid()),
        };
        let sizes = self.boxes.require(b"stsz")?;
        let fixed = u64::from(word(sizes, 4)?);
        if word(sizes, 8)? as usize != self.samples
            || (fixed != 0 && sizes.len() != 12)
            || (fixed == 0 && (sizes.len() - 12) / 4 != self.samples)
            || !sizes.len().is_multiple_of(4)
        {
            return Err(invalid());
        }
        let mut runs = table(self.boxes.require(b"stsc")?, 12)?
            .as_chunks::<12>()
            .0
            .iter()
            .peekable();
        let mut count = 0;
        let mut sample = 0_usize;
        let mut prior_end = 0;
        for (i, row) in offsets.chunks_exact(width).enumerate() {
            if let Some(&run) = runs.peek()
                && word(run, 0)? as usize == i + 1
            {
                count = word(run, 4)? as usize;
                if count == 0 || word(run, 8)? != 1 {
                    return Err(invalid());
                }
                runs.next();
            }
            let next = sample.checked_add(count).ok_or_else(invalid)?;
            if count == 0 || next > self.samples {
                return Err(invalid());
            }
            let offset = if width == 4 {
                u64::from(word(row, 0)?)
            } else {
                long(row, 0)?
            };
            let size = if fixed != 0 {
                fixed * count as u64
            } else {
                sizes[12 + sample * 4..12 + next * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .try_fold(0_u64, |sum, n| {
                        Ok::<_, io::Error>(sum + u64::from(word(n, 0)?))
                    })?
            };
            let limit = offset.checked_add(size).ok_or_else(invalid)?;
            let mdat = media
                .get(media.partition_point(|m| m.end <= offset))
                .ok_or_else(invalid)?;
            if size == 0 || offset < prior_end || offset < mdat.start || limit > mdat.end {
                return Err(invalid());
            }
            if sample <= probe || (sample <= last && next > first) {
                wanted.include(offset, limit, sample <= probe)?;
            }
            prior_end = limit;
            sample = next;
        }
        if runs.next().is_some() || sample != self.samples {
            return Err(invalid());
        }
        Ok(())
    }
}

fn select_movie(data: &[u8], media: &[Range<u64>], start: f64, end: f64) -> io::Result<Plan> {
    let boxes = Boxes::parse(data)?;
    for name in [b"mvex", b"cmov", b"rmra", b"pssh"] {
        if boxes.get(name)?.is_some() {
            return Err(invalid());
        }
    }
    let movie = timescale(boxes.require(b"mvhd")?)?;
    let mut tracks = Vec::new();
    let mut keyframe = None;
    for (kind, body) in boxes.0 {
        if kind == b"trak"
            && let Some(t) = track(body, movie)?
        {
            if t.video && keyframe.replace(t.keyframe(start)?).is_some() {
                return Err(invalid());
            }
            tracks.push(t);
        }
    }
    let mut blocks = Plan::default();
    let from = keyframe.ok_or_else(invalid)? - 1.0;
    for t in tracks {
        t.select(from, end, media, &mut blocks)?;
    }
    Ok(blocks)
}

/// When the key frames of a film are shown. Reads its index alone: `read` gives the bytes from the
/// first position to the one before the second.
pub(super) fn keyframes(
    length: u64,
    mut read: impl FnMut(u64, u64) -> io::Result<Vec<u8>>,
) -> io::Result<Vec<f64>> {
    let mut pos = 0;
    for _ in 0..64 {
        if pos + 16 > length {
            break;
        }
        let head = read(pos, pos + 16)?;
        let (kind, header, size) = atom(&head, length - pos)?;
        if kind != b"moov" {
            pos += size;
            continue;
        }
        if size - header > MAX_MOOV {
            break;
        }
        let index = read(pos + header, pos + size)?;
        let boxes = Boxes::parse(&index)?;
        if boxes.get(b"mvex")?.is_some() {
            break;
        }
        let movie = timescale(boxes.require(b"mvhd")?)?;
        // The others, such as text, do not matter here, and need not be readable.
        let mut pictures = boxes
            .0
            .iter()
            .filter(|(kind, _)| *kind == b"trak")
            .filter_map(|(_, body)| track(body, movie).ok().flatten())
            .filter(|track| track.video);
        let film = pictures.next().ok_or_else(invalid)?;
        if pictures.next().is_some() {
            break;
        }
        return film.keyframes();
    }
    Err(invalid())
}

pub(super) fn plan_mp4(file: &mut Stage<'_>, start: f64, end: f64) -> io::Result<Plan> {
    let length = file.length;
    if length > i64::MAX as u64 || !(0.0 <= start && start < end && end.is_finite()) {
        return Err(invalid());
    }
    let mut pos = 0;
    let mut count = 0;
    let mut movie = None;
    let mut media = Vec::new();
    while pos < length {
        count += 1;
        if count > 128 {
            return Err(invalid());
        }
        let head = file.bytes(pos, (pos + 16).min(length))?;
        let (kind, header, size) = atom(&head, length - pos)?;
        match kind {
            b"moov" if movie.is_none() && size - header <= MAX_MOOV => {
                movie = Some(file.bytes(pos + header, pos + size)?)
            }
            b"mdat" => media.push(pos + header..pos + size),
            b"ftyp" if size <= 4096 => {
                file.bytes(pos + header, pos + size)?;
            }
            b"free" | b"skip" | b"wide" => {}
            _ => return Err(invalid()),
        }
        pos += size;
    }
    select_movie(&movie.ok_or_else(invalid)?, &media, start, end)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom};

    fn stage_mp4(
        length: u64,
        start: f64,
        end: f64,
        mut read: impl FnMut(u64, usize) -> io::Result<Vec<u8>>,
        out: &mut std::fs::File,
    ) -> io::Result<u64> {
        let mut read = |offset, size, _| read(offset, size);
        let mut file = Stage::new(length, &mut read, out);
        let plan = plan_mp4(&mut file, start, end)?;
        file.transfer(plan, || Ok(()))
    }

    fn words(data: &[u32]) -> Vec<u8> {
        data.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    fn boxed(kind: &[u8; 4], body: Vec<u8>) -> Vec<u8> {
        [words(&[8 + body.len() as u32]), kind.to_vec(), body].concat()
    }

    fn movie_track(video: bool, base: u64, flags: u32, sync: &[u32]) -> Vec<u8> {
        let description = boxed(if video { b"avc1" } else { b"mp4a" }, words(&[0, 1]));
        let mut tables = boxed(b"stsd", [words(&[0, 1]), description].concat());
        // One sample per second. After 19 chunks of four there are 8 of three.
        tables.extend(boxed(b"stts", words(&[0, 1, 100, 1000])));
        tables.extend(boxed(b"stsc", words(&[0, 2, 1, 4, 1, 20, 3, 1])));
        let offsets = (0..27).map(|i| base + i * BLOCK);
        let mut locations = words(&[0, 27]);
        if video {
            locations.extend(offsets.flat_map(|n| (n as u32).to_be_bytes()));
            tables.extend(boxed(b"stco", locations));
            tables.extend(boxed(b"ctts", words(&[0, 1, 100, 100])));
            let mut stss = words(&[0, sync.len() as u32]);
            stss.extend(words(sync));
            tables.extend(boxed(b"stss", stss));
            let mut sizes = words(&[0, 0, 100]);
            sizes.extend(words(&[1024; 100]));
            tables.extend(boxed(b"stsz", sizes));
        } else {
            locations.extend(offsets.flat_map(u64::to_be_bytes));
            tables.extend(boxed(b"co64", locations));
            tables.extend(boxed(b"stsz", words(&[0, 512, 100])));
        }
        let dref = boxed(
            b"dref",
            [words(&[0, 1]), boxed(b"url ", words(&[flags]))].concat(),
        );
        let minf = boxed(
            b"minf",
            [boxed(b"dinf", dref), boxed(b"stbl", tables)].concat(),
        );
        let mut hdlr = words(&[0, 0]);
        hdlr.extend_from_slice(if video { b"vide" } else { b"soun" });
        let body = [
            boxed(b"mdhd", words(&[0, 0, 0, 1000])),
            boxed(b"hdlr", hdlr),
            minf,
        ]
        .concat();
        let edit = boxed(b"elst", words(&[0, 1, 100_000, 100, 0x10000]));
        boxed(
            b"trak",
            [boxed(b"edts", edit), boxed(b"mdia", body)].concat(),
        )
    }

    /// The index of a film of 100 s, a frame each second. `sync`: its key frames, from 1 on.
    pub(crate) fn index(sync: &[u32]) -> Vec<u8> {
        let track = movie_track(true, BLOCK, 1, sync);
        boxed(
            b"moov",
            [boxed(b"mvhd", words(&[0, 0, 0, 1000])), track].concat(),
        )
    }

    #[test]
    fn key_frames_have_the_time_at_which_they_are_shown() {
        let index = |track: Vec<u8>| {
            boxed(
                b"moov",
                [boxed(b"mvhd", words(&[0, 0, 0, 1000])), track].concat(),
            )
        };
        let read = |file: Vec<u8>| {
            keyframes(file.len() as u64, |from, to| {
                file.get(from as usize..to as usize)
                    .map(<[u8]>::to_vec)
                    .ok_or_else(invalid)
            })
        };
        let rounded = |times: io::Result<Vec<f64>>| -> Vec<f64> {
            let millis = |time: f64| (time * 1000.0).round() / 1000.0 + 0.0;
            times.unwrap().into_iter().map(millis).collect()
        };
        // The picture comes 0.1 s after it is decoded, and the edit list takes that off again.
        let picture = || movie_track(true, BLOCK, 1, &[1, 11, 41, 100]);
        let film = [
            boxed(b"ftyp", b"isom".to_vec()),
            boxed(b"mdat", vec![7; 500]),
            index(picture()),
        ]
        .concat();
        assert_eq!(rounded(read(film)), [0.0, 10.0, 40.0, 99.0]);

        // Runs of another length, and another delay for the key frame at 40 s.
        let mut uneven = picture();
        let at = |body: &[u8], tag: &[u8]| body.windows(4).position(|t| t == tag).unwrap();
        let from = at(&uneven, b"stts");
        uneven.splice(
            from - 4..from + 20,
            boxed(b"stts", words(&[0, 2, 40, 1000, 60, 500])),
        );
        let from = at(&uneven, b"ctts");
        uneven.splice(
            from - 4..from + 20,
            boxed(b"ctts", words(&[0, 3, 40, 100, 1, 600, 59, 100])),
        );
        // The boxes around them have grown by 24 bytes: 8 for the times, 16 for the delays.
        for tag in [b"stbl", b"minf", b"mdia", b"trak"] {
            let from = at(&uneven, tag) - 4;
            let size = word(&uneven, from).unwrap() + 24;
            uneven[from..from + 4].copy_from_slice(&size.to_be_bytes());
        }
        assert_eq!(rounded(read(index(uneven))), [0.0, 10.0, 40.5, 69.5]);

        for broken in [
            index(movie_track(false, BLOCK, 1, &[])),
            index([picture(), picture()].concat()),
            index([picture(), boxed(b"mvex", vec![])].concat()),
            index(movie_track(true, BLOCK, 1, &[1, 101])),
            boxed(b"mdat", vec![7; 500]),
        ] {
            assert!(read(broken).is_err());
        }
    }

    #[test]
    fn stages_probe_and_both_tracks_from_previous_keyframe_for_front_or_tail_index() {
        let movie = boxed(
            b"moov",
            [
                boxed(b"mvhd", words(&[0, 0, 0, 1000])),
                movie_track(true, BLOCK, 1, &[1, 11, 21, 31, 41, 51, 61, 71, 81, 91]),
                movie_track(false, 40 * BLOCK, 1, &[]),
            ]
            .concat(),
        );
        for front in [true, false] {
            let mut prefix = boxed(b"ftyp", b"isom".to_vec());
            if front {
                prefix.extend(&movie);
            }
            let tail = 70 * BLOCK;
            let size = tail - prefix.len() as u64;
            prefix.extend(words(&[1]));
            prefix.extend_from_slice(b"mdat");
            prefix.extend(size.to_be_bytes());
            let length = tail + if front { 0 } else { movie.len() as u64 };
            let mut fetched = 0;
            let source = |pos: u64, n: usize| {
                fetched += n as u64;
                let data = if pos < prefix.len() as u64 {
                    let mut block = vec![0; n];
                    block[..prefix.len()].copy_from_slice(&prefix);
                    block
                } else if pos >= tail {
                    let i = (pos - tail) as usize;
                    movie[i..i + n].to_vec()
                } else {
                    vec![0x7b; n]
                };
                Ok(data)
            };
            let mut file = tempfile::tempfile().unwrap();
            stage_mp4(length, 56., 58., source, &mut file).unwrap();
            assert!(fetched < 16 * BLOCK);
            assert_eq!(file.metadata().unwrap().len(), length);
            for (block, expected) in [
                (1, 0x7b),
                (40, 0x7b),
                (9, 0),
                (49, 0),
                (13, 0x7b),
                (52, 0x7b),
                (16, 0x7b),
                (55, 0x7b),
                (22, 0),
            ] {
                file.seek(SeekFrom::Start(block * BLOCK)).unwrap();
                let mut marker = [0];
                file.read_exact(&mut marker).unwrap();
                assert_eq!(marker, [expected], "block {block}, front {front}");
            }
            let mut index = vec![0; movie.len()];
            file.seek(SeekFrom::Start(if front { 12 } else { tail }))
                .unwrap();
            file.read_exact(&mut index).unwrap();
            assert_eq!(index, movie);
        }
    }

    #[test]
    fn audio_ending_before_the_clip_does_not_shorten_the_picture() {
        let media = vec![0..35 * BLOCK, 40 * BLOCK..70 * BLOCK];
        let mut sound = movie_track(false, 40 * BLOCK, 1, &[]);
        let at = sound.windows(4).position(|tag| tag == b"stts").unwrap() + 16;
        sound[at..at + 4].copy_from_slice(&200_u32.to_be_bytes());
        let movie = [
            boxed(b"mvhd", words(&[0, 0, 0, 1000])),
            movie_track(true, BLOCK, 1, &[1, 11, 21, 31, 41, 51]),
            sound,
        ]
        .concat();
        let selected = select_movie(&movie, &media, 56., 58.).unwrap();
        assert!(selected.media.contains(&(14 * BLOCK)));
        assert!(selected.probe.contains(&(40 * BLOCK)));
        assert!(!selected.media.contains(&(65 * BLOCK)));
        assert!(select_movie(&movie, &media, 98., 103.).is_err());
    }

    #[test]
    fn rejects_fragmented_external_unindexed_and_out_of_bounds_sources() {
        let media = vec![0..35 * BLOCK, 40 * BLOCK..70 * BLOCK];
        let mvhd = boxed(b"mvhd", words(&[0, 0, 0, 1000]));
        let valid = movie_track(true, BLOCK, 1, &[1, 31]);
        for body in [
            [valid, boxed(b"mvex", vec![])].concat(),
            movie_track(true, BLOCK, 0, &[1, 31]),
            movie_track(true, BLOCK, 1, &[]),
            movie_track(true, BLOCK, 1, &[1, 101]),
            movie_track(true, 15 * BLOCK, 1, &[1, 31]),
        ] {
            assert!(select_movie(&[mvhd.clone(), body].concat(), &media, 56., 58.).is_err());
        }
    }

    #[test]
    fn rejects_truncated_or_overflowing_boxes_without_allocating_their_declared_size() {
        assert!(atom(&[0; 4], 4).is_err());
        assert!(atom(&[0, 0, 0, 1, b'm', b'o', b'o', b'v'], 16).is_err());
        assert!(table(&words(&[0, u32::MAX]), 12).is_err());
        let mut dest = tempfile::tempfile().unwrap();
        let mut reads = 0;
        let source = |_, size| {
            reads += 1;
            assert_eq!(size, BLOCK as usize);
            let mut body = [
                words(&[1]),
                b"moov".to_vec(),
                (MAX_MOOV * 2).to_be_bytes().to_vec(),
            ]
            .concat();
            body.resize(size, 0);
            Ok(body)
        };
        assert!(stage_mp4(MAX_MOOV * 3, 2., 4., source, &mut dest).is_err());
        assert_eq!(reads, 1);
    }
}
