//! Read only the embedded picture fields in common audio containers. Unsupported
//! tags, linked pictures and malformed lengths fall back to a sidecar. Never
//! ask a demuxer to open an audio track or resolve external references.
use super::MAX_THUMBNAIL_BYTES;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

const MAX_TAG: usize = 8 * 1024 * 1024;
const MAX_FIELDS: usize = 256;

pub(super) fn picture(mut file: File) -> Option<Vec<u8>> {
    let mut head = [0; 10];
    file.read_exact(&mut head).ok()?;
    if &head[..3] == b"ID3" && matches!(head[3], 3 | 4) && head[5] == 0 {
        let tag = read_block(&mut file, syncsafe(&head[6..])?)?;
        return cover_bytes(id3(&tag, head[3])?);
    }
    if &head[..4] == b"fLaC" {
        file.seek(SeekFrom::Start(4)).ok()?;
        return flac(&mut file);
    }
    if &head[4..8] == b"ftyp" {
        return mp4(&mut file);
    }
    None
}

fn cover_bytes(data: &[u8]) -> Option<Vec<u8>> {
    (data.len() as u64 <= MAX_THUMBNAIL_BYTES).then(|| data.to_vec())
}

fn read_block(file: &mut File, size: usize) -> Option<Vec<u8>> {
    if size == 0 || size > MAX_TAG {
        return None;
    }
    let mut bytes = vec![0; size];
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn number(bytes: &[u8]) -> Option<usize> {
    Some(u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize)
}

fn syncsafe(bytes: &[u8]) -> Option<usize> {
    bytes.get(..4)?.iter().try_fold(0, |size, &byte| {
        (byte < 128).then_some((size << 7) | usize::from(byte))
    })
}

fn id3(mut tag: &[u8], version: u8) -> Option<&[u8]> {
    let mut other = None;
    for _ in 0..MAX_FIELDS {
        if tag.len() < 10 || tag[0] == 0 {
            break;
        }
        let (header, rest) = tag.split_at(10);
        let size = if version == 4 {
            syncsafe(&header[4..])?
        } else {
            number(&header[4..])?
        };
        let (frame, next) = rest.split_at_checked(size)?;
        tag = next;
        if &header[..4] != b"APIC" || header[9] != 0 {
            continue;
        }
        let (&encoding, frame) = frame.split_first()?;
        let mime_end = frame.iter().position(|&b| b == 0)?;
        if &frame[..mime_end] == b"-->" {
            continue;
        }
        let (&kind, description) = frame[mime_end + 1..].split_first()?;
        let offset = match encoding {
            0 | 3 => description.iter().position(|&b| b == 0)? + 1,
            1 | 2 => {
                (description
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .position(|pair| *pair == [0, 0])?
                    + 1)
                    * 2
            }
            _ => continue,
        };
        let picture = &description[offset..];
        match kind {
            3 => return Some(picture),  // Front cover
            0 => other = Some(picture), // Unclassified, e.g. some encoders
            _ => {}
        }
    }
    other
}

fn flac(file: &mut File) -> Option<Vec<u8>> {
    let mut other = None;
    let mut remaining = MAX_TAG;
    for _ in 0..MAX_FIELDS {
        let mut header = [0; 4];
        file.read_exact(&mut header).ok()?;
        let size = number(&header)? & 0xff_ffff;
        remaining = remaining.checked_sub(size)?;
        if header[0] & 0x7f == 6 {
            let block = read_block(file, size)?;
            let kind = number(&block)?;
            let body = block.get(4..)?;
            let (mime, body) = body.get(4..)?.split_at_checked(number(body)?)?;
            let body = body.get(4..)?.get(number(body)?..)?; // Description
            let body = body.get(16..)?; // Declared dimensions, depth and palette
            let picture = body.get(4..)?.get(..number(body)?)?;
            if mime != b"-->" && picture.len() as u64 <= MAX_THUMBNAIL_BYTES {
                match kind {
                    3 => return Some(picture.to_vec()),
                    0 => other = Some(picture.to_vec()),
                    _ => {}
                }
            }
        } else {
            file.seek_relative(size as i64).ok()?;
        }
        if header[0] & 0x80 != 0 {
            break;
        }
    }
    other
}

fn mp4(file: &mut File) -> Option<Vec<u8>> {
    // The audio payload may precede the movie atom. Seek past it, never
    // allocate for it or search it for apparent image signatures.
    file.rewind().ok()?;
    for _ in 0..MAX_FIELDS {
        let mut header = [0; 8];
        file.read_exact(&mut header).ok()?;
        let size = number(&header)?.checked_sub(8)?;
        if &header[4..] == b"moov" {
            let movie = read_block(file, size)?;
            let user = atom(&movie, b"udta")?;
            let meta = atom(user, b"meta")?.get(4..)?;
            let items = atom(meta, b"ilst")?;
            let cover = atom(items, b"covr")?;
            let data = atom(cover, b"data")?.get(8..)?;
            return cover_bytes(data);
        }
        file.seek_relative(size as i64).ok()?;
    }
    None
}

fn atom<'a>(mut bytes: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    for _ in 0..MAX_FIELDS {
        let (current, next) = bytes.split_at_checked(number(bytes)?)?;
        if current.get(4..8)? == name {
            return Some(&current[8..]);
        }
        bytes = next;
    }
    None
}
