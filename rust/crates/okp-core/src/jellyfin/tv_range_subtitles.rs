//! Fast HTTP Range subtitle extraction from indexed Matroska (MKV/WebM) and ISO BMFF (MP4/MOV)
//! containers.
//!
//! When Jellyfin has not yet extracted an embedded subtitle track into its cache, requesting
//! `/Subtitles/.../Stream.srt` makes Jellyfin scan the entire media file sequentially (minutes on
//! large 4K MKVs). Reading only the container index (`SeekHead`/`Tracks`/`Cues` or `moov`) and
//! the few clusters or subtitle samples around the current playback position delivers the first
//! cues in well under a second while Jellyfin's full extraction runs in the background.

use super::Failure;
use crate::{srt, subtitle_format, subtitle_sidecars::Language, subtitle_text};
use flate2::read::ZlibDecoder;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;

/// Fetches `[from, to_exclusive)` from the already-opened media source.
pub(super) type RangeRead = Arc<dyn Fn(u64, u64) -> Result<Vec<u8>, Failure> + Send + Sync>;

const READ_AHEAD: u64 = 128 * 1024;
const MAX_METADATA: u64 = 4 * 1024 * 1024;
const MAX_CUES_BYTES: u64 = 16 * 1024 * 1024;
const MAX_INDEX_ENTRIES: usize = 250_000;
const CHUNK_BYTES: u64 = 2 * 1024 * 1024;
const MAX_TOTAL_WINDOW_BYTES: u64 = 160 * 1024 * 1024;
const MAX_DECOMPRESSED_BLOCK: u64 = 256 * 1024;
const MAX_MOOV: u64 = 32 * 1024 * 1024;
const MAX_MP4_SAMPLES: usize = 250_000;
const MAX_MP4_COALESCE_GAP: u64 = 64 * 1024;
const MAX_MKV_COALESCE_GAP: u64 = 64 * 1024;
const MAX_MKV_COALESCE_SPAN: u64 = 512 * 1024;
const MAX_MP4_SAMPLE_BYTES: u32 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ExpectedCodec {
    Utf8,
    Ass,
    WebVtt,
    Tx3g,
    Other,
}

impl ExpectedCodec {
    pub(super) fn of_jellyfin(codec: Option<&str>, is_picture: bool) -> Self {
        if is_picture || subtitle_format::is_image_subtitle(codec) {
            return Self::Other;
        }
        match codec.unwrap_or("").to_ascii_lowercase().as_str() {
            "subrip" | "srt" => Self::Utf8,
            "ass" | "ssa" => Self::Ass,
            "webvtt" | "vtt" => Self::WebVtt,
            "mov_text" | "tx3g" | "text" => Self::Tx3g,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExpectedEmbeddedTrack {
    pub(super) codec: ExpectedCodec,
    pub(super) language: Option<String>,
}

// Matroska EBML element IDs
const EBML: u64 = 0x1a45dfa3;
const SEGMENT: u64 = 0x18538067;
const SEEK_HEAD: u64 = 0x114d9b74;
const INFO: u64 = 0x1549a966;
const TRACKS: u64 = 0x1654ae6b;
const CUES: u64 = 0x1c53bb6b;
const CLUSTER: u64 = 0x1f43b675;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContainerKind {
    Mkv,
    Mp4,
}

impl ContainerKind {
    pub(super) fn of(source: &Value) -> Option<Self> {
        let names = source["Container"].as_str()?;
        for name in names.split(',').map(str::trim) {
            if name.eq_ignore_ascii_case("mkv")
                || name.eq_ignore_ascii_case("matroska")
                || name.eq_ignore_ascii_case("webm")
            {
                return Some(Self::Mkv);
            }
            if name.eq_ignore_ascii_case("mp4")
                || name.eq_ignore_ascii_case("m4v")
                || name.eq_ignore_ascii_case("mov")
            {
                return Some(Self::Mp4);
            }
        }
        None
    }
}

#[derive(Debug)]
pub(super) enum ContainerIndex {
    Mkv(MkvIndex),
    Mp4(Mp4Index),
}

/// Result of extracting one subtitle window from a container.
pub(super) struct ExtractedWindow {
    pub(super) cues: Vec<srt::SrtCue>,
    /// Extra `(embedded_sub_ordinal, cues)` extracted for free from the same clusters.
    pub(super) sibling_cues: Vec<(usize, Vec<srt::SrtCue>)>,
    /// When full MKV clusters were scanned, the exclusive end timestamp covered by those clusters
    /// so subsequent parts inside the same clusters can be cached without re-downloading.
    pub(super) covered_end_s: Option<f64>,
    pub(super) bytes_read: u64,
}

impl ContainerIndex {
    pub(super) fn load(
        kind: ContainerKind,
        file_size: u64,
        read: &RangeRead,
        wanted: &dyn Fn() -> bool,
    ) -> Result<Self, Failure> {
        if file_size == 0 || file_size > i64::MAX as u64 {
            return Err(Failure::InvalidReply);
        }
        let mut reader = BufferedRange::new(file_size, read, wanted);
        match kind {
            ContainerKind::Mkv => parse_mkv_index(&mut reader).map(Self::Mkv),
            ContainerKind::Mp4 => parse_mp4_index(&mut reader).map(Self::Mp4),
        }
    }

    pub(super) fn verify_tracks(&self, expected: &[ExpectedEmbeddedTrack]) -> bool {
        let lang_ok = |a: &Option<String>, b: &Option<String>| match (a, b) {
            (Some(la), Some(lb)) => la == lb,
            _ => true,
        };
        match self {
            Self::Mkv(idx) => {
                if idx.sub_tracks.len() != expected.len() {
                    return false;
                }
                idx.sub_tracks.iter().zip(expected).all(|(t, e)| {
                    let codec_ok = matches!(
                        (&t.codec, e.codec),
                        (MkvSubCodec::Utf8, ExpectedCodec::Utf8)
                            | (MkvSubCodec::Ass, ExpectedCodec::Ass)
                            | (MkvSubCodec::WebVtt, ExpectedCodec::WebVtt)
                            | (MkvSubCodec::Other, ExpectedCodec::Other)
                    );
                    codec_ok && lang_ok(&t.language, &e.language)
                })
            }
            Self::Mp4(idx) => {
                if idx.sub_tracks.len() != expected.len() {
                    return false;
                }
                idx.sub_tracks.iter().zip(expected).all(|(t, e)| {
                    let codec_ok = matches!(
                        (t.codec, e.codec),
                        (Mp4SubCodec::Tx3g, ExpectedCodec::Tx3g)
                            | (Mp4SubCodec::Wvtt, ExpectedCodec::WebVtt)
                            | (Mp4SubCodec::Other, ExpectedCodec::Other)
                    );
                    codec_ok && lang_ok(&t.language, &e.language)
                })
            }
        }
    }

    /// Returns `true` when this embedded track can be read directly via per-cue byte offsets
    /// (MKV `CueRelativePosition` or MP4 sample table), costing kilobytes instead of video clusters.
    pub(super) fn has_direct_cue_positions(&self, embedded_sub_ordinal: usize) -> bool {
        match self {
            Self::Mp4(_) => true,
            Self::Mkv(idx) => idx.sub_tracks.get(embedded_sub_ordinal).is_some_and(|t| {
                idx.sub_cue_positions
                    .get(&t.number)
                    .is_some_and(|e| !e.is_empty())
            }),
        }
    }

    /// Returns `(cues, bytes_read)` for one track.
    #[cfg(test)]
    pub(super) fn extract_window(
        &self,
        embedded_sub_ordinal: usize,
        from_s: f64,
        to_s: f64,
        lookback_s: f64,
        read: &RangeRead,
        wanted: &dyn Fn() -> bool,
    ) -> Result<(Vec<srt::SrtCue>, u64), Failure> {
        let w =
            self.extract_window_all(embedded_sub_ordinal, from_s, to_s, lookback_s, read, wanted)?;
        Ok((w.cues, w.bytes_read))
    }

    /// Extracts cues for `embedded_sub_ordinal`, and when scanning full MKV clusters also extracts
    /// all sibling text tracks from the same clusters in one pass so track switches cost 0 bytes.
    pub(super) fn extract_window_all(
        &self,
        embedded_sub_ordinal: usize,
        from_s: f64,
        to_s: f64,
        lookback_s: f64,
        read: &RangeRead,
        wanted: &dyn Fn() -> bool,
    ) -> Result<ExtractedWindow, Failure> {
        if !wanted() {
            return Err(Failure::Unavailable);
        }
        match self {
            Self::Mkv(idx) => extract_mkv_window(
                idx,
                embedded_sub_ordinal,
                from_s,
                to_s,
                lookback_s,
                read,
                wanted,
            ),
            Self::Mp4(idx) => {
                let (cues, bytes_read) =
                    extract_mp4_window(idx, embedded_sub_ordinal, from_s, to_s, read, wanted)?;
                Ok(ExtractedWindow {
                    cues,
                    sibling_cues: Vec::new(),
                    covered_end_s: None,
                    bytes_read,
                })
            }
        }
    }
}

/// Small read-ahead wrapper over [`RangeRead`] to coalesce metadata reads into 1–2 HTTP requests.
struct BufferedRange<'a> {
    length: u64,
    read: &'a RangeRead,
    wanted: &'a dyn Fn() -> bool,
    buf_off: u64,
    buf: Vec<u8>,
}

impl<'a> BufferedRange<'a> {
    fn new(length: u64, read: &'a RangeRead, wanted: &'a dyn Fn() -> bool) -> Self {
        Self {
            length,
            read,
            wanted,
            buf_off: 0,
            buf: Vec::new(),
        }
    }

    fn bytes(&mut self, from: u64, to: u64) -> Result<Vec<u8>, Failure> {
        if from > to || to > self.length {
            return Err(Failure::InvalidReply);
        }
        if from == to {
            return Ok(Vec::new());
        }
        let buf_end = self.buf_off.saturating_add(self.buf.len() as u64);
        if from >= self.buf_off && to <= buf_end {
            let start = (from - self.buf_off) as usize;
            let end = (to - self.buf_off) as usize;
            return Ok(self.buf[start..end].to_vec());
        }
        if !(self.wanted)() {
            return Err(Failure::Unavailable);
        }
        let need = to - from;
        let fetch_len = need.max(READ_AHEAD).min(self.length - from);
        let data = (self.read)(from, from + fetch_len)?;
        if (data.len() as u64) < need {
            return Err(Failure::InvalidReply);
        }
        let out = data[..need as usize].to_vec();
        self.buf_off = from;
        self.buf = data;
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Matroska (MKV / WebM)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum MkvSubCodec {
    Utf8,
    Ass,
    WebVtt,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MkvCompression {
    None,
    Zlib,
    HeaderStrip(Vec<u8>),
    Unsupported,
}

#[derive(Clone, Debug)]
struct MkvSubTrack {
    number: u64,
    codec: MkvSubCodec,
    language: Option<String>,
    default_duration_ns: Option<u64>,
    compression: MkvCompression,
}

#[derive(Clone, Copy, Debug)]
struct MkvSubCuePos {
    time_s: f64,
    cluster_offset: u64,
    rel_pos: u64,
}

#[derive(Debug)]
pub(super) struct MkvIndex {
    scale_ns: u64,
    seg_end: u64,
    sub_tracks: Vec<MkvSubTrack>,
    /// Sorted `(time_seconds, cluster_file_offset)`.
    points: Vec<(f64, u64)>,
    /// Direct subtitle block positions (`CueTrack` + `CueRelativePosition`) when indexed by the muxer.
    sub_cue_positions: HashMap<u64, Vec<MkvSubCuePos>>,
}

fn ebml_uint(bytes: &[u8]) -> Result<u64, Failure> {
    if bytes.len() > 8 {
        return Err(Failure::InvalidReply);
    }
    Ok(bytes.iter().fold(0_u64, |n, &b| (n << 8) | u64::from(b)))
}

fn ebml_vint(bytes: &mut &[u8], is_id: bool) -> Result<u64, Failure> {
    let first = *bytes.first().ok_or(Failure::InvalidReply)?;
    if first == 0 {
        return Err(Failure::InvalidReply);
    }
    let n = first.leading_zeros() as usize + 1;
    if n > (if is_id { 4 } else { 8 }) || n > bytes.len() {
        return Err(Failure::InvalidReply);
    }
    let value = ebml_uint(&bytes[..n])?;
    *bytes = &bytes[n..];
    if is_id {
        return Ok(value);
    }
    let mask = if n == 8 {
        (1_u64 << 56) - 1
    } else {
        (1_u64 << (7 * n)) - 1
    };
    Ok(if value & mask == mask {
        u64::MAX
    } else {
        value & mask
    })
}

#[derive(Clone, Copy)]
struct EbmlElem {
    id: u64,
    data: u64,
    end: u64,
}

fn ebml_header(bytes: &[u8], offset: u64, limit: u64) -> Result<EbmlElem, Failure> {
    let mut rest = bytes;
    let id = ebml_vint(&mut rest, true)?;
    let size = ebml_vint(&mut rest, false)?;
    let data = offset
        .checked_add((bytes.len() - rest.len()) as u64)
        .ok_or(Failure::InvalidReply)?;
    let end = if size == u64::MAX && (id == SEGMENT || id == CLUSTER) {
        limit
    } else {
        data.checked_add(size).ok_or(Failure::InvalidReply)?
    };
    if data > end || end > limit {
        return Err(Failure::InvalidReply);
    }
    Ok(EbmlElem { id, data, end })
}

fn ebml_children(mut bytes: &[u8]) -> impl Iterator<Item = Result<(u64, &[u8]), Failure>> {
    std::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        let source = std::mem::take(&mut bytes);
        Some(ebml_header(source, 0, source.len() as u64).map(|elem| {
            bytes = &source[elem.end as usize..];
            (elem.id, &source[elem.data as usize..elem.end as usize])
        }))
    })
}

fn ebml_field(bytes: &[u8], wanted: u64) -> Result<Option<&[u8]>, Failure> {
    for entry in ebml_children(bytes) {
        let (id, value) = entry?;
        if id == wanted {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn read_elem_at(reader: &mut BufferedRange<'_>, pos: u64, limit: u64) -> Result<EbmlElem, Failure> {
    let hdr = reader.bytes(pos, pos.saturating_add(16).min(limit))?;
    ebml_header(&hdr, pos, limit)
}

fn parse_mkv_tracks(bytes: &[u8]) -> Result<Vec<MkvSubTrack>, Failure> {
    let mut subs = Vec::new();
    for entry in ebml_children(bytes) {
        let (id, body) = entry?;
        if id != 0xae {
            continue;
        }
        let track_type = ebml_field(body, 0x83)?.map(ebml_uint).transpose()?;
        if track_type != Some(0x11) {
            continue;
        }
        let number = ebml_field(body, 0xd7)?
            .map(ebml_uint)
            .transpose()?
            .filter(|&n| n > 0)
            .ok_or(Failure::InvalidReply)?;
        let codec_id = ebml_field(body, 0x86)?
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("");
        let codec = match codec_id {
            "S_TEXT/UTF8" => MkvSubCodec::Utf8,
            "S_TEXT/ASS" | "S_TEXT/SSA" => MkvSubCodec::Ass,
            "S_TEXT/WEBVTT" => MkvSubCodec::WebVtt,
            _ => MkvSubCodec::Other,
        };
        let lang_code = ebml_field(body, 0x22b59d)?
            .or(ebml_field(body, 0x22b59c)?)
            .and_then(|b| std::str::from_utf8(b).ok())
            .map(|s| s.split('-').next().unwrap_or(s));
        let language = lang_code
            .and_then(Language::of_code)
            .map(|l| l.tag().to_owned());
        let default_duration_ns = ebml_field(body, 0x23e383)?.map(ebml_uint).transpose()?;
        let mut compression = MkvCompression::None;
        if let Some(encs) = ebml_field(body, 0x6d80)? {
            for enc in ebml_children(encs) {
                let (eid, ebody) = enc?;
                if eid != 0x6240 {
                    continue;
                }
                // ContentEncodingType: 0 = compression (default), 1 = encryption.
                let enc_type = ebml_field(ebody, 0x5033)?
                    .map(ebml_uint)
                    .transpose()?
                    .unwrap_or(0);
                if enc_type != 0 {
                    compression = MkvCompression::Unsupported;
                    break;
                }
                if let Some(comp) = ebml_field(ebody, 0x5034)? {
                    let algo = ebml_field(comp, 0x4254)?
                        .map(ebml_uint)
                        .transpose()?
                        .unwrap_or(0);
                    compression = match algo {
                        0 => MkvCompression::Zlib,
                        3 => {
                            let settings = ebml_field(comp, 0x4255)?.unwrap_or(&[]).to_vec();
                            MkvCompression::HeaderStrip(settings)
                        }
                        _ => MkvCompression::Unsupported,
                    };
                }
            }
        }
        subs.push(MkvSubTrack {
            number,
            codec,
            language,
            default_duration_ns,
            compression,
        });
    }
    Ok(subs)
}

type ParsedMkvCues = (Vec<(f64, u64)>, HashMap<u64, Vec<MkvSubCuePos>>);

fn parse_mkv_cues(
    bytes: &[u8],
    seg_data: u64,
    seg_end: u64,
    scale_ns: u64,
    sub_track_numbers: &HashSet<u64>,
) -> Result<ParsedMkvCues, Failure> {
    let mut points = Vec::new();
    let mut sub_cues: HashMap<u64, Vec<MkvSubCuePos>> = HashMap::new();
    let mut sub_cue_dur_count: HashMap<u64, usize> = HashMap::new();
    let scale_s = scale_ns as f64 / 1e9;
    for entry in ebml_children(bytes) {
        let (id, cue) = entry?;
        if id != 0xbb {
            continue;
        }
        let Some(time_bytes) = ebml_field(cue, 0xb3)? else {
            continue;
        };
        let time = ebml_uint(time_bytes)? as f64 * scale_s;
        let mut best_off: Option<u64> = None;
        for child in ebml_children(cue) {
            let (cid, pos_body) = child?;
            if cid != 0xb7 {
                continue;
            }
            if let Some(cpos_bytes) = ebml_field(pos_body, 0xf1)? {
                let offset = seg_data
                    .checked_add(ebml_uint(cpos_bytes)?)
                    .ok_or(Failure::InvalidReply)?;
                if offset < seg_end {
                    best_off = Some(best_off.map_or(offset, |prev| prev.min(offset)));
                    if let Some(ct_bytes) = ebml_field(pos_body, 0xf7)?
                        && let Some(rel_bytes) = ebml_field(pos_body, 0xf0)?
                    {
                        let ct = ebml_uint(ct_bytes)?;
                        let rel = ebml_uint(rel_bytes)?;
                        if sub_track_numbers.contains(&ct) {
                            let list = sub_cues.entry(ct).or_default();
                            if list.len() < MAX_INDEX_ENTRIES {
                                if ebml_field(pos_body, 0xb2)?.is_some() {
                                    *sub_cue_dur_count.entry(ct).or_default() += 1;
                                }
                                list.push(MkvSubCuePos {
                                    time_s: time,
                                    cluster_offset: offset,
                                    rel_pos: rel,
                                });
                            }
                        }
                    }
                }
            }
        }
        if let Some(offset) = best_off {
            if points.len() >= MAX_INDEX_ENTRIES {
                return Err(Failure::InvalidReply);
            }
            points.push((time, offset));
        }
    }
    points.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    points.dedup_by(|a, b| a.1 == b.1);
    // Only trust per-block CueRelativePosition when the muxer wrote CueDuration (0xb2) on
    // >= 90% of subtitle cues (mkvmerge's full-subtitle-cue signature). Sparse/keyframe-only
    // Cues omit CueDuration and fall back to cluster scanning so no lines are silently dropped.
    sub_cues.retain(|ct, list| {
        let with_dur = sub_cue_dur_count.get(ct).copied().unwrap_or(0);
        !list.is_empty() && with_dur * 10 >= list.len() * 9
    });
    for list in sub_cues.values_mut() {
        list.sort_by(|a, b| {
            a.time_s
                .total_cmp(&b.time_s)
                .then(a.cluster_offset.cmp(&b.cluster_offset))
                .then(a.rel_pos.cmp(&b.rel_pos))
        });
    }
    if points.is_empty() {
        return Err(Failure::InvalidReply);
    }
    Ok((points, sub_cues))
}

fn parse_mkv_index(reader: &mut BufferedRange<'_>) -> Result<MkvIndex, Failure> {
    let length = reader.length;
    let ebml = read_elem_at(reader, 0, length)?;
    if ebml.id != EBML || ebml.end > READ_AHEAD {
        return Err(Failure::InvalidReply);
    }
    let doc = reader.bytes(ebml.data, ebml.end)?;
    if let Some(doctype) = ebml_field(&doc, 0x4282)?
        && !matches!(doctype, b"matroska" | b"webm")
    {
        return Err(Failure::InvalidReply);
    }
    let segment = read_elem_at(reader, ebml.end, length)?;
    if segment.id != SEGMENT {
        return Err(Failure::InvalidReply);
    }

    let mut pending: BTreeMap<u64, u64> = BTreeMap::new();
    let mut visited: BTreeSet<u64> = BTreeSet::new();
    let mut pos = segment.data;
    let mut first_cluster: Option<u64> = None;
    let mut metadata_bytes: u64 = 0;
    let mut scale_ns: u64 = 1_000_000;
    let mut sub_tracks: Option<Vec<MkvSubTrack>> = None;
    let mut cues_bytes: Option<Vec<u8>> = None;

    loop {
        if first_cluster.is_some() {
            let Some((next_pos, _)) = pending.pop_first() else {
                break;
            };
            pos = next_pos;
        }
        if pos >= segment.end {
            if first_cluster.is_none() {
                break;
            }
            continue;
        }
        if !visited.insert(pos) {
            if first_cluster.is_none() {
                break;
            }
            continue;
        }
        if visited.len() > 128 {
            return Err(Failure::InvalidReply);
        }
        let elem = read_elem_at(reader, pos, segment.end)?;
        if elem.id == CLUSTER {
            first_cluster = Some(pos);
            continue;
        }
        let size = elem.end - elem.data;
        match elem.id {
            SEEK_HEAD => {
                metadata_bytes = metadata_bytes.saturating_add(size);
                if metadata_bytes > MAX_METADATA {
                    return Err(Failure::InvalidReply);
                }
                let body = reader.bytes(elem.data, elem.end)?;
                for entry in ebml_children(&body) {
                    let (id, seek) = entry?;
                    if id != 0x4dbb {
                        continue;
                    }
                    let Some(tid_bytes) = ebml_field(seek, 0x53ab)? else {
                        continue;
                    };
                    let Some(toff_bytes) = ebml_field(seek, 0x53ac)? else {
                        continue;
                    };
                    let target_id = ebml_uint(tid_bytes)?;
                    if matches!(target_id, SEEK_HEAD | INFO | TRACKS | CUES) {
                        let target_off = segment
                            .data
                            .checked_add(ebml_uint(toff_bytes)?)
                            .ok_or(Failure::InvalidReply)?;
                        if target_off < segment.end
                            && !visited.contains(&target_off)
                            && pending.len() < 64
                        {
                            pending.insert(target_off, target_id);
                        }
                    }
                }
            }
            INFO => {
                metadata_bytes = metadata_bytes.saturating_add(size);
                if metadata_bytes > MAX_METADATA {
                    return Err(Failure::InvalidReply);
                }
                let body = reader.bytes(elem.data, elem.end)?;
                if let Some(val) = ebml_field(&body, 0x2ad7b1)? {
                    let v = ebml_uint(val)?;
                    if v == 0 {
                        return Err(Failure::InvalidReply);
                    }
                    scale_ns = v;
                }
            }
            TRACKS if sub_tracks.is_none() => {
                metadata_bytes = metadata_bytes.saturating_add(size);
                if metadata_bytes > MAX_METADATA {
                    return Err(Failure::InvalidReply);
                }
                let body = reader.bytes(elem.data, elem.end)?;
                sub_tracks = Some(parse_mkv_tracks(&body)?);
            }
            CUES if cues_bytes.is_none() => {
                if size > MAX_CUES_BYTES {
                    return Err(Failure::InvalidReply);
                }
                cues_bytes = Some(reader.bytes(elem.data, elem.end)?);
            }
            _ => {}
        }
        pos = elem.end;
    }

    let sub_tracks = sub_tracks.ok_or(Failure::InvalidReply)?;
    let cues_bytes = cues_bytes.ok_or(Failure::InvalidReply)?;
    let sub_track_numbers: HashSet<u64> = sub_tracks.iter().map(|t| t.number).collect();
    let (points, sub_cue_positions) = parse_mkv_cues(
        &cues_bytes,
        segment.data,
        segment.end,
        scale_ns,
        &sub_track_numbers,
    )?;
    Ok(MkvIndex {
        scale_ns,
        seg_end: segment.end,
        sub_tracks,
        points,
        sub_cue_positions,
    })
}

fn decompress_mkv_payload(payload: &[u8], comp: &MkvCompression) -> Result<Vec<u8>, Failure> {
    match comp {
        MkvCompression::None => Ok(payload.to_vec()),
        MkvCompression::HeaderStrip(prefix) => {
            if prefix.len() + payload.len() > MAX_DECOMPRESSED_BLOCK as usize {
                return Err(Failure::InvalidReply);
            }
            let mut out = Vec::with_capacity(prefix.len() + payload.len());
            out.extend_from_slice(prefix);
            out.extend_from_slice(payload);
            Ok(out)
        }
        MkvCompression::Zlib => {
            let mut decoder = ZlibDecoder::new(payload).take(MAX_DECOMPRESSED_BLOCK + 1);
            let mut out = Vec::new();
            decoder
                .read_to_end(&mut out)
                .map_err(|_| Failure::InvalidReply)?;
            if out.len() as u64 > MAX_DECOMPRESSED_BLOCK {
                return Err(Failure::InvalidReply);
            }
            Ok(out)
        }
        MkvCompression::Unsupported => Err(Failure::InvalidReply),
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_mkv_by_rel_pos(
    idx: &MkvIndex,
    track: &MkvSubTrack,
    entries: &[MkvSubCuePos],
    from_s: f64,
    to_s: f64,
    lookback_s: f64,
    read: &RangeRead,
    wanted: &dyn Fn() -> bool,
) -> Result<(Vec<srt::SrtCue>, u64), Failure> {
    let search_from = (from_s - lookback_s.max(0.0)).max(0.0);
    let start_i = entries.partition_point(|e| e.time_s < search_from);
    let end_i = entries.partition_point(|e| e.time_s < to_s);
    if start_i >= end_i {
        return Ok((Vec::new(), 0));
    }
    let scale_s = idx.scale_ns as f64 / 1e9;
    let default_dur_s = track
        .default_duration_ns
        .map(|ns| ns as f64 / 1e9)
        .unwrap_or(3.0);
    let mut cluster_cache: HashMap<u64, (u64, i64)> = HashMap::new();
    let mut cues = Vec::new();
    let mut bytes_read: u64 = 0;

    // 1. Resolve cluster headers (usually 1–2 clusters per window) and collect `(block_off, cluster_ts)`.
    let mut blocks: Vec<(u64, i64)> = Vec::with_capacity(end_i - start_i);
    for e in &entries[start_i..end_i] {
        if !wanted() {
            return Err(Failure::Unavailable);
        }
        let (cluster_data_off, cluster_ts) =
            if let Some(&cached) = cluster_cache.get(&e.cluster_offset) {
                cached
            } else {
                let hdr_end = e.cluster_offset.saturating_add(64).min(idx.seg_end);
                let hdr = (read)(e.cluster_offset, hdr_end)?;
                bytes_read = bytes_read.saturating_add(hdr.len() as u64);
                let celem = ebml_header(&hdr, e.cluster_offset, idx.seg_end)?;
                if celem.id != CLUSTER {
                    return Err(Failure::InvalidReply);
                }
                let mut cur = (celem.data - e.cluster_offset) as usize;
                let mut found_ts: Option<i64> = None;
                while cur + 2 < hdr.len() {
                    let sub = ebml_header(&hdr[cur..], 0, (hdr.len() - cur) as u64)?;
                    match sub.id {
                        0xe7 => {
                            found_ts = Some(ebml_uint(
                                &hdr[cur + sub.data as usize..cur + sub.end as usize],
                            )? as i64);
                            break;
                        }
                        // Matroska places CRC-32 (0xbf) first in a Cluster (as ffmpeg writes);
                        // also skip Void (0xec), Position (0xa7) and PrevSize (0xab) before Timestamp.
                        0xbf | 0xec | 0xa7 | 0xab => {
                            cur = cur.saturating_add(sub.end as usize);
                        }
                        _ => break,
                    }
                }
                let ts = found_ts.ok_or(Failure::InvalidReply)?;
                cluster_cache.insert(e.cluster_offset, (celem.data, ts));
                (celem.data, ts)
            };

        let block_off = cluster_data_off
            .checked_add(e.rel_pos)
            .ok_or(Failure::InvalidReply)?;
        if block_off >= idx.seg_end {
            return Err(Failure::InvalidReply);
        }
        blocks.push((block_off, cluster_ts));
    }
    blocks.sort_by_key(|&(off, _)| off);
    blocks.dedup_by_key(|b| b.0);

    // 2. Coalesce nearby subtitle block offsets (within 64 KiB, up to 512 KiB per span) so dense
    // ASS openings with dozens of cues take 1–4 Range requests instead of 80+.
    let mut i = 0;
    while i < blocks.len() {
        if !wanted() {
            return Err(Failure::Unavailable);
        }
        let span_start = blocks[i].0;
        let mut span_end = span_start.saturating_add(4096).min(idx.seg_end);
        let mut j = i + 1;
        while j < blocks.len() {
            let next_off = blocks[j].0;
            let next_end = next_off.saturating_add(4096).min(idx.seg_end);
            if next_off <= span_end.saturating_add(MAX_MKV_COALESCE_GAP)
                && next_end.saturating_sub(span_start) <= MAX_MKV_COALESCE_SPAN
            {
                span_end = span_end.max(next_end);
                j += 1;
            } else {
                break;
            }
        }
        let span_buf = (read)(span_start, span_end)?;
        bytes_read = bytes_read.saturating_add(span_buf.len() as u64);

        for &(block_off, cluster_ts) in &blocks[i..j] {
            let rel = (block_off - span_start) as usize;
            if rel >= span_buf.len() {
                return Err(Failure::InvalidReply);
            }
            let slice = &span_buf[rel..];
            let elem = ebml_header(slice, block_off, idx.seg_end)?;
            if elem.id != 0xa0 && elem.id != 0xa3 {
                return Err(Failure::InvalidReply);
            }
            let owned_buf;
            let body = if elem.end <= span_end {
                &span_buf[(elem.data - span_start) as usize..(elem.end - span_start) as usize]
            } else {
                let total = elem.end - block_off;
                if total > MAX_DECOMPRESSED_BLOCK {
                    return Err(Failure::InvalidReply);
                }
                let mut full = slice.to_vec();
                let rest = (read)(span_end, elem.end)?;
                bytes_read = bytes_read.saturating_add(rest.len() as u64);
                full.extend_from_slice(&rest);
                owned_buf = full;
                &owned_buf[(elem.data - block_off) as usize..(elem.end - block_off) as usize]
            };
            let parsed = match elem.id {
                0xa3 => parse_mkv_block(body, track.number, cluster_ts, scale_s).and_then(
                    |(start_s, payload)| {
                        let raw = decompress_mkv_payload(payload, &track.compression).ok()?;
                        build_mkv_cue(&track.codec, &raw, start_s, start_s + default_dur_s)
                    },
                ),
                0xa0 => {
                    let mut blk: Option<&[u8]> = None;
                    let mut dur_units: Option<u64> = None;
                    for entry in ebml_children(body) {
                        let Ok((bid, bbody)) = entry else { break };
                        match bid {
                            0xa1 => blk = Some(bbody),
                            0x9b => dur_units = ebml_uint(bbody).ok(),
                            _ => {}
                        }
                    }
                    blk.and_then(|blk| parse_mkv_block(blk, track.number, cluster_ts, scale_s))
                        .and_then(|(start_s, payload)| {
                            let raw = decompress_mkv_payload(payload, &track.compression).ok()?;
                            let dur_s = dur_units
                                .map(|d| d as f64 * scale_s)
                                .unwrap_or(default_dur_s);
                            build_mkv_cue(&track.codec, &raw, start_s, start_s + dur_s)
                        })
                }
                _ => None,
            };
            if let Some(cue) = parsed {
                cues.push(cue);
            }
        }
        i = j;
    }
    finalize_cues(&mut cues, from_s, to_s);
    Ok((cues, bytes_read))
}

fn extract_mkv_window(
    idx: &MkvIndex,
    embedded_sub_ordinal: usize,
    from_s: f64,
    to_s: f64,
    lookback_s: f64,
    read: &RangeRead,
    wanted: &dyn Fn() -> bool,
) -> Result<ExtractedWindow, Failure> {
    let track = idx
        .sub_tracks
        .get(embedded_sub_ordinal)
        .ok_or(Failure::InvalidReply)?;
    if track.codec == MkvSubCodec::Other || track.compression == MkvCompression::Unsupported {
        return Err(Failure::InvalidReply);
    }
    // Fast path: when Cues index this subtitle track with CueRelativePosition (10/11 real MKVs),
    // read ONLY the subtitle blocks (kilobytes instead of tens of megabytes of video clusters).
    if let Some(entries) = idx.sub_cue_positions.get(&track.number)
        && !entries.is_empty()
        && let Ok((cues, bytes_read)) =
            extract_mkv_by_rel_pos(idx, track, entries, from_s, to_s, lookback_s, read, wanted)
    {
        return Ok(ExtractedWindow {
            cues,
            sibling_cues: Vec::new(),
            covered_end_s: None,
            bytes_read,
        });
    }
    let search_from = (from_s - lookback_s.max(0.0)).max(0.0);
    let lo_idx = idx
        .points
        .partition_point(|&(t, _)| t <= search_from)
        .saturating_sub(1);
    let hi_idx = idx.points.partition_point(|&(t, _)| t < to_s);
    let from_off = idx.points[lo_idx].1;
    let to_off = idx.points.get(hi_idx).map_or(idx.seg_end, |&(_, off)| off);
    if to_off <= from_off {
        return Ok(ExtractedWindow {
            cues: Vec::new(),
            sibling_cues: Vec::new(),
            covered_end_s: None,
            bytes_read: 0,
        });
    }
    let total_len = to_off - from_off;
    if total_len > MAX_TOTAL_WINDOW_BYTES {
        // Never silently truncate clusters; fall back to server Stream.srt instead.
        return Err(Failure::InvalidReply);
    }
    let mut buf = Vec::with_capacity(total_len as usize);
    let mut cursor = from_off;
    while cursor < to_off {
        if !wanted() {
            return Err(Failure::Unavailable);
        }
        let chunk_end = (cursor + CHUNK_BYTES).min(to_off);
        let chunk = (read)(cursor, chunk_end)?;
        if chunk.len() as u64 != chunk_end - cursor {
            return Err(Failure::InvalidReply);
        }
        buf.extend_from_slice(&chunk);
        cursor = chunk_end;
    }
    // Once the bytes are already downloaded, parse and return them (~1 ms) so a concurrent retry
    // for the same part hits `part_cache` instead of downloading the same clusters twice.

    let scale_s = idx.scale_ns as f64 / 1e9;
    // Extract ALL supported text tracks from these clusters in one pass so switching tracks
    // on the same spot hits cache with zero extra Range reads.
    let mut track_map: HashMap<u64, usize> = HashMap::new();
    let mut per_track: HashMap<usize, Vec<srt::SrtCue>> = HashMap::new();
    for (ord, t) in idx.sub_tracks.iter().enumerate() {
        if t.codec != MkvSubCodec::Other && t.compression != MkvCompression::Unsupported {
            track_map.insert(t.number, ord);
            per_track.insert(ord, Vec::new());
        }
    }

    let mut pos: usize = 0;
    while pos + 2 < buf.len() {
        let Ok(elem) = ebml_header(&buf[pos..], pos as u64, buf.len() as u64) else {
            break;
        };
        let cend = elem.end as usize;
        if elem.id == CLUSTER {
            let mut cluster_ts: i64 = 0;
            let mut cpos = elem.data as usize;
            while cpos + 2 < cend {
                let Ok(child) = ebml_header(&buf[cpos..cend], cpos as u64, cend as u64) else {
                    break;
                };
                let body = &buf[child.data as usize..child.end as usize];
                match child.id {
                    0xe7 => {
                        if let Ok(ts) = ebml_uint(body) {
                            cluster_ts = ts as i64;
                        }
                    }
                    0xa3 => {
                        // SimpleBlock
                        if let Some((tnum, start_s, payload)) =
                            parse_mkv_block_any(body, cluster_ts, scale_s)
                            && let Some(&ord) = track_map.get(&tnum)
                        {
                            let t = &idx.sub_tracks[ord];
                            let default_dur_s = t
                                .default_duration_ns
                                .map(|ns| ns as f64 / 1e9)
                                .unwrap_or(3.0);
                            if let Ok(raw) = decompress_mkv_payload(payload, &t.compression)
                                && let Some(cue) =
                                    build_mkv_cue(&t.codec, &raw, start_s, start_s + default_dur_s)
                                && let Some(list) = per_track.get_mut(&ord)
                            {
                                list.push(cue);
                            }
                        }
                    }
                    0xa0 => {
                        // BlockGroup
                        let mut blk: Option<&[u8]> = None;
                        let mut dur_units: Option<u64> = None;
                        for entry in ebml_children(body) {
                            let Ok((bid, bbody)) = entry else { break };
                            match bid {
                                0xa1 => blk = Some(bbody),
                                0x9b => dur_units = ebml_uint(bbody).ok(),
                                _ => {}
                            }
                        }
                        if let Some(blk) = blk
                            && let Some((tnum, start_s, payload)) =
                                parse_mkv_block_any(blk, cluster_ts, scale_s)
                            && let Some(&ord) = track_map.get(&tnum)
                        {
                            let t = &idx.sub_tracks[ord];
                            let default_dur_s = t
                                .default_duration_ns
                                .map(|ns| ns as f64 / 1e9)
                                .unwrap_or(3.0);
                            if let Ok(raw) = decompress_mkv_payload(payload, &t.compression) {
                                let dur_s = dur_units
                                    .map(|d| d as f64 * scale_s)
                                    .unwrap_or(default_dur_s);
                                if let Some(cue) =
                                    build_mkv_cue(&t.codec, &raw, start_s, start_s + dur_s)
                                    && let Some(list) = per_track.get_mut(&ord)
                                {
                                    list.push(cue);
                                }
                            }
                        }
                    }
                    _ => {}
                }
                cpos = child.end as usize;
            }
        }
        if cend <= pos {
            break;
        }
        pos = cend;
    }

    let covered_end_s = idx
        .points
        .get(hi_idx)
        .map(|&(t, _)| t)
        .filter(|&t| t > to_s);
    let keep_to = covered_end_s.unwrap_or(to_s);
    for list in per_track.values_mut() {
        finalize_cues(list, from_s, keep_to);
    }
    let cues = per_track.remove(&embedded_sub_ordinal).unwrap_or_default();
    let sibling_cues = per_track.into_iter().collect();
    Ok(ExtractedWindow {
        cues,
        sibling_cues,
        covered_end_s,
        bytes_read: total_len,
    })
}

fn parse_mkv_block_any(body: &[u8], cluster_ts: i64, scale_s: f64) -> Option<(u64, f64, &[u8])> {
    let mut rest = body;
    let tnum = ebml_vint(&mut rest, false).ok()?;
    if rest.len() < 3 {
        return None;
    }
    let rel = i16::from_be_bytes([rest[0], rest[1]]);
    let start_s = (cluster_ts + i64::from(rel)) as f64 * scale_s;
    Some((tnum, start_s.max(0.0), &rest[3..]))
}

fn parse_mkv_block(
    body: &[u8],
    target_track: u64,
    cluster_ts: i64,
    scale_s: f64,
) -> Option<(f64, &[u8])> {
    let (tnum, start_s, payload) = parse_mkv_block_any(body, cluster_ts, scale_s)?;
    if tnum != target_track {
        return None;
    }
    Some((start_s, payload))
}

fn build_mkv_cue(
    codec: &MkvSubCodec,
    raw: &[u8],
    start_seconds: f64,
    end_seconds: f64,
) -> Option<srt::SrtCue> {
    let decoded = subtitle_text::decode(raw);
    let body = match codec {
        MkvSubCodec::Utf8 | MkvSubCodec::WebVtt => decoded,
        MkvSubCodec::Ass => extract_ass_text(&decoded),
        MkvSubCodec::Other => return None,
    };
    build_cue_from_text(&body, start_seconds, end_seconds)
}

/// Matroska stores ASS blocks as `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`.
fn extract_ass_text(payload: &str) -> String {
    let text = payload.splitn(9, ',').nth(8).unwrap_or(payload);
    text.replace("\\N", "\n")
        .replace("\\n", "\n")
        .replace("\\h", " ")
}

fn build_cue_from_text(raw: &str, start_seconds: f64, end_seconds: f64) -> Option<srt::SrtCue> {
    let normalized = raw
        .replace('\0', "")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let stripped = srt::strip_markup(&normalized);
    let shown: Vec<String> = stripped
        .lines()
        .map(srt::normalize_spaces)
        .filter(|line| !line.is_empty())
        .collect();
    if shown.is_empty() {
        return None;
    }
    let cue = srt::SrtCue {
        index: 0,
        start_seconds,
        end_seconds,
        text: shown.join(" "),
        lines: shown.join("\n"),
    };
    cue.has_time().then_some(cue)
}

fn finalize_cues(cues: &mut Vec<srt::SrtCue>, from_s: f64, to_s: f64) {
    cues.retain(|c| c.start_seconds < to_s && c.end_seconds > from_s && c.has_time());
    cues.sort_by(|a, b| {
        a.start_seconds
            .total_cmp(&b.start_seconds)
            .then(a.end_seconds.total_cmp(&b.end_seconds))
            .then(a.lines.cmp(&b.lines))
    });
    cues.dedup_by(|a, b| {
        (a.start_seconds - b.start_seconds).abs() < 0.001
            && (a.end_seconds - b.end_seconds).abs() < 0.001
            && a.lines == b.lines
    });
}

// ---------------------------------------------------------------------------
// ISO BMFF (MP4 / M4V / MOV)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mp4SubCodec {
    Tx3g,
    Wvtt,
    Other,
}

#[derive(Clone, Copy, Debug)]
struct Mp4Sample {
    start_s: f64,
    end_s: f64,
    offset: u64,
    size: u32,
}

#[derive(Debug)]
struct Mp4SubTrack {
    codec: Mp4SubCodec,
    language: Option<String>,
    samples: Vec<Mp4Sample>,
}

#[derive(Debug)]
pub(super) struct Mp4Index {
    sub_tracks: Vec<Mp4SubTrack>,
}

fn be_u32(data: &[u8], at: usize) -> Result<u32, Failure> {
    let bytes: [u8; 4] = data
        .get(at..at + 4)
        .ok_or(Failure::InvalidReply)?
        .try_into()
        .map_err(|_| Failure::InvalidReply)?;
    Ok(u32::from_be_bytes(bytes))
}

fn be_u64(data: &[u8], at: usize) -> Result<u64, Failure> {
    let bytes: [u8; 8] = data
        .get(at..at + 8)
        .ok_or(Failure::InvalidReply)?
        .try_into()
        .map_err(|_| Failure::InvalidReply)?;
    Ok(u64::from_be_bytes(bytes))
}

fn iter_mp4_boxes(mut data: &[u8]) -> impl Iterator<Item = Result<([u8; 4], &[u8]), Failure>> {
    std::iter::from_fn(move || {
        if data.len() < 8 {
            return None;
        }
        let source = std::mem::take(&mut data);
        let size32 = u32::from_be_bytes(source[0..4].try_into().unwrap());
        let kind: [u8; 4] = source[4..8].try_into().unwrap();
        let (hdr, size) = match size32 {
            0 => (8_u64, source.len() as u64),
            1 => {
                let Ok(s64) = be_u64(source, 8) else {
                    return Some(Err(Failure::InvalidReply));
                };
                (16, s64)
            }
            n => (8, u64::from(n)),
        };
        if size < hdr || size > source.len() as u64 {
            return Some(Err(Failure::InvalidReply));
        }
        data = &source[size as usize..];
        Some(Ok((kind, &source[hdr as usize..size as usize])))
    })
}

fn find_mp4_box<'a>(data: &'a [u8], wanted: &[u8; 4]) -> Result<Option<&'a [u8]>, Failure> {
    for entry in iter_mp4_boxes(data) {
        let (kind, body) = entry?;
        if &kind == wanted {
            return Ok(Some(body));
        }
    }
    Ok(None)
}

fn mp4_timescale(header: &[u8]) -> Result<f64, Failure> {
    let scale = match header.first() {
        Some(0) => be_u32(header, 12)?,
        Some(1) => be_u32(header, 20)?,
        _ => return Err(Failure::InvalidReply),
    };
    if scale == 0 {
        return Err(Failure::InvalidReply);
    }
    Ok(f64::from(scale))
}

fn mp4_edit_offset(trak: &[u8], movie_scale: f64, track_scale: f64) -> f64 {
    let Ok(Some(edts)) = find_mp4_box(trak, b"edts") else {
        return 0.0;
    };
    let Ok(Some(elst)) = find_mp4_box(edts, b"elst") else {
        return 0.0;
    };
    let width = match elst.first() {
        Some(0) => 12_usize,
        Some(1) => 20_usize,
        _ => return 0.0,
    };
    let Ok(count) = be_u32(elst, 4) else {
        return 0.0;
    };
    let count = count as usize;
    if !(1..=2).contains(&count) || elst.len() < 8 + width * count {
        return 0.0;
    }
    let mut offset = 0.0;
    for (i, row) in elst[8..8 + width * count].chunks_exact(width).enumerate() {
        let (dur, media_time) = if width == 12 {
            let Ok(d) = be_u32(row, 0) else { return 0.0 };
            let Ok(m) = be_u32(row, 4) else { return 0.0 };
            (u64::from(d), i64::from(m as i32))
        } else {
            let Ok(d) = be_u64(row, 0) else { return 0.0 };
            let Ok(m) = be_u64(row, 8) else { return 0.0 };
            (d, m as i64)
        };
        if media_time == -1 && i == 0 && count == 2 {
            offset = dur as f64 / movie_scale;
        } else if media_time >= 0 && i + 1 == count {
            offset -= media_time as f64 / track_scale;
        }
    }
    offset
}

fn mp4_track_id(trak: &[u8]) -> Option<u32> {
    let tkhd = find_mp4_box(trak, b"tkhd").ok()??;
    match tkhd.first() {
        Some(0) => be_u32(tkhd, 12).ok(),
        Some(1) => be_u32(tkhd, 20).ok(),
        _ => None,
    }
}

fn mp4_chapter_track_ids(moov: &[u8]) -> HashSet<u32> {
    let mut chapters = HashSet::new();
    for entry in iter_mp4_boxes(moov) {
        let Ok((kind, trak)) = entry else { break };
        if &kind != b"trak" {
            continue;
        }
        let Ok(Some(tref)) = find_mp4_box(trak, b"tref") else {
            continue;
        };
        let Ok(Some(chap)) = find_mp4_box(tref, b"chap") else {
            continue;
        };
        for chunk in chap.chunks_exact(4) {
            chapters.insert(u32::from_be_bytes(chunk.try_into().unwrap()));
        }
    }
    chapters
}

fn mp4_mdhd_language(mdhd: &[u8]) -> Option<String> {
    let off = match mdhd.first() {
        Some(0) => 20,
        Some(1) => 32,
        _ => return None,
    };
    let raw = mdhd.get(off..off + 2)?;
    let packed = u16::from_be_bytes([raw[0], raw[1]]);
    let c1 = ((packed >> 10) & 0x1f) as u8;
    let c2 = ((packed >> 5) & 0x1f) as u8;
    let c3 = (packed & 0x1f) as u8;
    if c1 == 0 || c2 == 0 || c3 == 0 {
        return None;
    }
    let code = [c1 + 0x60, c2 + 0x60, c3 + 0x60];
    let code = std::str::from_utf8(&code).ok()?;
    Language::of_code(code).map(|l| l.tag().to_owned())
}

fn parse_mp4_index(reader: &mut BufferedRange<'_>) -> Result<Mp4Index, Failure> {
    let mut pos: u64 = 0;
    let mut moov: Option<Vec<u8>> = None;
    let mut boxes_seen = 0_usize;
    while pos + 8 <= reader.length {
        boxes_seen += 1;
        if boxes_seen > 128 {
            return Err(Failure::InvalidReply);
        }
        let hdr = reader.bytes(pos, pos.saturating_add(16).min(reader.length))?;
        let size32 = be_u32(&hdr, 0)?;
        let kind = &hdr[4..8];
        let (bhdr, size) = match size32 {
            0 => (8_u64, reader.length - pos),
            1 => (16, be_u64(&hdr, 8)?),
            n => (8, u64::from(n)),
        };
        if size < bhdr || pos.checked_add(size).is_none_or(|e| e > reader.length) {
            return Err(Failure::InvalidReply);
        }
        if kind == b"moov" {
            let body_size = size - bhdr;
            if body_size > MAX_MOOV {
                return Err(Failure::InvalidReply);
            }
            moov = Some(reader.bytes(pos + bhdr, pos + size)?);
            break;
        }
        pos += size;
    }
    let moov = moov.ok_or(Failure::InvalidReply)?;
    let mvhd = find_mp4_box(&moov, b"mvhd")?.ok_or(Failure::InvalidReply)?;
    let movie_scale = mp4_timescale(mvhd)?;

    let chapter_ids = mp4_chapter_track_ids(&moov);
    let mut sub_tracks = Vec::new();
    for entry in iter_mp4_boxes(&moov) {
        let (kind, trak) = entry?;
        if &kind != b"trak" {
            continue;
        }
        if mp4_track_id(trak).is_some_and(|tid| chapter_ids.contains(&tid)) {
            // MP4 chapter tracks use handler `text` and are not subtitles.
            continue;
        }
        let Some(mdia) = find_mp4_box(trak, b"mdia")? else {
            continue;
        };
        let Some(hdlr) = find_mp4_box(mdia, b"hdlr")? else {
            continue;
        };
        let handler = hdlr.get(8..12).ok_or(Failure::InvalidReply)?;
        if !matches!(handler, b"sbtl" | b"text" | b"subp" | b"clcp") {
            continue;
        }
        let mdhd = find_mp4_box(mdia, b"mdhd")?.ok_or(Failure::InvalidReply)?;
        let scale = mp4_timescale(mdhd)?;
        let language = mp4_mdhd_language(mdhd);
        let edit_off = mp4_edit_offset(trak, movie_scale, scale);
        let minf = find_mp4_box(mdia, b"minf")?.ok_or(Failure::InvalidReply)?;
        let stbl = find_mp4_box(minf, b"stbl")?.ok_or(Failure::InvalidReply)?;

        let stsd = find_mp4_box(stbl, b"stsd")?.ok_or(Failure::InvalidReply)?;
        let codec = if stsd.len() >= 16 {
            match &stsd[12..16] {
                b"tx3g" | b"text" => Mp4SubCodec::Tx3g,
                b"wvtt" => Mp4SubCodec::Wvtt,
                _ => Mp4SubCodec::Other,
            }
        } else {
            Mp4SubCodec::Other
        };

        let stts = find_mp4_box(stbl, b"stts")?.ok_or(Failure::InvalidReply)?;
        let n_stts = be_u32(stts, 4)? as usize;
        if stts.len() < 8 + n_stts.saturating_mul(8) {
            return Err(Failure::InvalidReply);
        }
        let mut durations = Vec::new();
        for i in 0..n_stts {
            let cnt = be_u32(stts, 8 + i * 8)? as usize;
            let delta = be_u32(stts, 12 + i * 8)?;
            if durations.len().saturating_add(cnt) > MAX_MP4_SAMPLES {
                return Err(Failure::InvalidReply);
            }
            durations.resize(durations.len() + cnt, delta);
        }

        let stsz = find_mp4_box(stbl, b"stsz")?.ok_or(Failure::InvalidReply)?;
        let fixed_size = be_u32(stsz, 4)?;
        let n_samples = be_u32(stsz, 8)? as usize;
        if n_samples > MAX_MP4_SAMPLES {
            return Err(Failure::InvalidReply);
        }
        let sizes: Vec<u32> = if fixed_size > 0 {
            vec![fixed_size; n_samples]
        } else {
            if stsz.len() < 12 + n_samples.saturating_mul(4) {
                return Err(Failure::InvalidReply);
            }
            (0..n_samples)
                .map(|i| be_u32(stsz, 12 + i * 4))
                .collect::<Result<_, _>>()?
        };

        let stsc = find_mp4_box(stbl, b"stsc")?.ok_or(Failure::InvalidReply)?;
        let n_stsc = be_u32(stsc, 4)? as usize;
        if n_stsc == 0 || stsc.len() < 8 + n_stsc.saturating_mul(12) {
            return Err(Failure::InvalidReply);
        }
        let mut stsc_rows = Vec::with_capacity(n_stsc);
        for i in 0..n_stsc {
            let first_chunk = be_u32(stsc, 8 + i * 12)?;
            let spc = be_u32(stsc, 12 + i * 12)?;
            stsc_rows.push((first_chunk, spc));
        }

        let chunk_offsets: Vec<u64> = if let Some(stco) = find_mp4_box(stbl, b"stco")? {
            let n = be_u32(stco, 4)? as usize;
            if n > MAX_MP4_SAMPLES || stco.len() < 8 + n.saturating_mul(4) {
                return Err(Failure::InvalidReply);
            }
            (0..n)
                .map(|i| be_u32(stco, 8 + i * 4).map(u64::from))
                .collect::<Result<_, _>>()?
        } else if let Some(co64) = find_mp4_box(stbl, b"co64")? {
            let n = be_u32(co64, 4)? as usize;
            if n > MAX_MP4_SAMPLES || co64.len() < 8 + n.saturating_mul(8) {
                return Err(Failure::InvalidReply);
            }
            (0..n)
                .map(|i| be_u64(co64, 8 + i * 8))
                .collect::<Result<_, _>>()?
        } else {
            return Err(Failure::InvalidReply);
        };

        let mut samples = Vec::with_capacity(n_samples);
        let mut si = 0_usize;
        let mut t: u64 = 0;
        let mut stsc_idx = 0_usize;
        for (ci, &coff) in chunk_offsets.iter().enumerate() {
            let chunk_num = (ci + 1) as u32;
            while stsc_idx + 1 < stsc_rows.len() && stsc_rows[stsc_idx + 1].0 <= chunk_num {
                stsc_idx += 1;
            }
            let spc = stsc_rows[stsc_idx].1;
            let mut off = coff;
            for _ in 0..spc {
                if si >= sizes.len() {
                    break;
                }
                let dur = u64::from(durations.get(si).copied().unwrap_or(0));
                let sz = sizes[si];
                let start_s = (t as f64 / scale + edit_off).max(0.0);
                let end_s = ((t + dur) as f64 / scale + edit_off).max(0.0);
                if sz <= MAX_MP4_SAMPLE_BYTES
                    && off
                        .checked_add(u64::from(sz))
                        .is_some_and(|e| e <= reader.length)
                {
                    samples.push(Mp4Sample {
                        start_s,
                        end_s,
                        offset: off,
                        size: sz,
                    });
                }
                off = off.saturating_add(u64::from(sz));
                t = t.saturating_add(dur);
                si += 1;
            }
        }
        sub_tracks.push(Mp4SubTrack {
            codec,
            language,
            samples,
        });
    }
    Ok(Mp4Index { sub_tracks })
}

fn extract_mp4_window(
    idx: &Mp4Index,
    embedded_sub_ordinal: usize,
    from_s: f64,
    to_s: f64,
    read: &RangeRead,
    wanted: &dyn Fn() -> bool,
) -> Result<(Vec<srt::SrtCue>, u64), Failure> {
    let track = idx
        .sub_tracks
        .get(embedded_sub_ordinal)
        .ok_or(Failure::InvalidReply)?;
    if track.codec == Mp4SubCodec::Other {
        return Err(Failure::InvalidReply);
    }
    let matching: Vec<Mp4Sample> = track
        .samples
        .iter()
        .copied()
        .filter(|s| s.start_s < to_s && s.end_s > from_s && s.size > 2)
        .collect();
    if matching.is_empty() {
        return Ok((Vec::new(), 0));
    }

    // Coalesce nearby samples into a minimal number of HTTP Range requests.
    let mut groups: Vec<(u64, u64, Vec<Mp4Sample>)> = Vec::new();
    for s in matching {
        let s_end = s.offset + u64::from(s.size);
        if let Some(last) = groups.last_mut()
            && s.offset >= last.0
            && s.offset <= last.1.saturating_add(MAX_MP4_COALESCE_GAP)
            && s_end.saturating_sub(last.0) <= 4 * 1024 * 1024
        {
            last.1 = last.1.max(s_end);
            last.2.push(s);
        } else {
            groups.push((s.offset, s_end, vec![s]));
        }
    }

    let mut cues = Vec::new();
    let mut bytes_read: u64 = 0;
    for (g_start, g_end, samples) in groups {
        if !wanted() {
            return Err(Failure::Unavailable);
        }
        let buf = (read)(g_start, g_end)?;
        bytes_read = bytes_read.saturating_add(buf.len() as u64);
        for s in samples {
            let rel = (s.offset - g_start) as usize;
            let end = rel + s.size as usize;
            let Some(payload) = buf.get(rel..end) else {
                continue;
            };
            let text = match track.codec {
                Mp4SubCodec::Tx3g => decode_tx3g(payload),
                Mp4SubCodec::Wvtt => decode_wvtt(payload),
                Mp4SubCodec::Other => None,
            };
            if let Some(text) = text
                && let Some(cue) = build_cue_from_text(&text, s.start_s, s.end_s)
            {
                cues.push(cue);
            }
        }
    }

    finalize_cues(&mut cues, from_s, to_s);
    Ok((cues, bytes_read))
}

fn decode_tx3g(payload: &[u8]) -> Option<String> {
    if payload.len() < 2 {
        return None;
    }
    let len = u16::from_be_bytes([payload[0], payload[1]]) as usize;
    if len == 0 || 2 + len > payload.len() {
        return None;
    }
    Some(subtitle_text::decode(&payload[2..2 + len]))
}

fn decode_wvtt(payload: &[u8]) -> Option<String> {
    let mut parts = Vec::new();
    for entry in iter_mp4_boxes(payload) {
        let Ok((kind, body)) = entry else { break };
        if &kind == b"vttc"
            && let Ok(Some(payl)) = find_mp4_box(body, b"payl")
        {
            parts.push(subtitle_text::decode(payl));
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    fn mkv_elem(id: u64, body: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|&b| b == 0)
            .collect();
        let len = body.len() as u64;
        // 4-byte VINT size
        out.extend_from_slice(&(0x1000_0000 | (len as u32)).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    fn mkv_block(track_num: u8, rel_ms: i16, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x80 | track_num];
        out.extend_from_slice(&rel_ms.to_be_bytes());
        out.push(0); // flags
        out.extend_from_slice(payload);
        out
    }

    pub(in crate::jellyfin) fn build_synthetic_mkv(codec_id: &str, compress_zlib: bool) -> Vec<u8> {
        let ebml = mkv_elem(EBML, &mkv_elem(0x4282, b"matroska"));
        let info = mkv_elem(INFO, &mkv_elem(0x2ad7b1, &1_000_000_u32.to_be_bytes()));

        let mut track_body = Vec::new();
        track_body.extend(mkv_elem(0xd7, &[2])); // TrackNumber = 2
        track_body.extend(mkv_elem(0x83, &[0x11])); // TrackType = subtitle
        track_body.extend(mkv_elem(0x86, codec_id.as_bytes()));
        if compress_zlib {
            let comp = mkv_elem(0x5034, &mkv_elem(0x4254, &[0]));
            let enc = mkv_elem(0x6240, &comp);
            track_body.extend(mkv_elem(0x6d80, &enc));
        }
        let tracks = mkv_elem(TRACKS, &mkv_elem(0xae, &track_body));

        let encode_payload = |raw: &[u8]| -> Vec<u8> {
            if compress_zlib {
                let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
                enc.write_all(raw).unwrap();
                enc.finish().unwrap()
            } else {
                raw.to_vec()
            }
        };

        // Cluster 0 at t=0ms with a cue from 4.5s to 7.5s (spans across 6s boundary!)
        let p1 = if codec_id == "S_TEXT/ASS" {
            b"1,0,Default,,0,0,0,,{\\an8}Line one\\NLine two".as_slice()
        } else {
            b"<i>Line one</i>\nLine two".as_slice()
        };
        let bg1 = mkv_elem(
            0xa0,
            &[
                mkv_elem(0xa1, &mkv_block(2, 4500, &encode_payload(p1))),
                mkv_elem(0x9b, &3000_u16.to_be_bytes()),
            ]
            .concat(),
        );
        let c0 = mkv_elem(
            CLUSTER,
            &[mkv_elem(0xe7, &0_u16.to_be_bytes()), bg1].concat(),
        );

        // Cluster 1 at t=60000ms with a cue at 61.250s..63.500s
        let p2 = if codec_id == "S_TEXT/ASS" {
            b"2,0,Default,,0,0,0,,Middle line".as_slice()
        } else {
            b"Middle line".as_slice()
        };
        let bg2 = mkv_elem(
            0xa0,
            &[
                mkv_elem(0xa1, &mkv_block(2, 1250, &encode_payload(p2))),
                mkv_elem(0x9b, &2250_u16.to_be_bytes()),
            ]
            .concat(),
        );
        let c1 = mkv_elem(
            CLUSTER,
            &[mkv_elem(0xe7, &60000_u16.to_be_bytes()), bg2].concat(),
        );

        let c0_pos = (info.len() + tracks.len()) as u64;
        let c1_pos = c0_pos + c0.len() as u64;
        let cues_pos = c1_pos + c1.len() as u64;

        let cue_pt = |t_ms: u32, pos: u64| {
            mkv_elem(
                0xbb,
                &[
                    mkv_elem(0xb3, &t_ms.to_be_bytes()),
                    mkv_elem(0xb7, &mkv_elem(0xf1, &pos.to_be_bytes())),
                ]
                .concat(),
            )
        };

        // Build SeekHead pointing to Cues at EOF
        let seek_entry = |id: u64, off: u64| {
            let id_bytes: Vec<u8> = id
                .to_be_bytes()
                .into_iter()
                .skip_while(|&b| b == 0)
                .collect();
            mkv_elem(
                0x4dbb,
                &[
                    mkv_elem(0x53ab, &id_bytes),
                    mkv_elem(0x53ac, &off.to_be_bytes()),
                ]
                .concat(),
            )
        };
        // Account for SeekHead length shifting c0/c1/cues
        let dummy_sh = mkv_elem(SEEK_HEAD, &seek_entry(CUES, 0));
        let sh_len = dummy_sh.len() as u64;
        let sh = mkv_elem(SEEK_HEAD, &seek_entry(CUES, cues_pos + sh_len));
        assert_eq!(sh.len() as u64, sh_len);

        let cues = mkv_elem(
            CUES,
            &[cue_pt(0, c0_pos + sh_len), cue_pt(60000, c1_pos + sh_len)].concat(),
        );
        let seg_body = [sh, info, tracks, c0, c1, cues].concat();
        let seg = mkv_elem(SEGMENT, &seg_body);
        [ebml, seg].concat()
    }

    fn reader_for(data: Vec<u8>) -> RangeRead {
        let data = Arc::new(data);
        Arc::new(move |from, to| {
            data.get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        })
    }

    #[test]
    fn mkv_utf8_ass_and_zlib_extract_exact_boundary_and_middle_cues() {
        for (codec, zlib) in [
            ("S_TEXT/UTF8", false),
            ("S_TEXT/UTF8", true),
            ("S_TEXT/ASS", false),
            ("S_TEXT/ASS", true),
        ] {
            let mkv = build_synthetic_mkv(codec, zlib);
            let rr = reader_for(mkv.clone());
            let idx = ContainerIndex::load(ContainerKind::Mkv, mkv.len() as u64, &rr, &|| true)
                .expect("valid mkv");

            // Window [0, 6) contains the boundary cue (4.5..7.5)
            let (p0, _) = idx.extract_window(0, 0.0, 6.0, 8.0, &rr, &|| true).unwrap();
            assert_eq!(p0.len(), 1, "{codec} zlib={zlib}");
            assert!((p0[0].start_seconds - 4.5).abs() < 0.001);
            assert!((p0[0].end_seconds - 7.5).abs() < 0.001);
            assert_eq!(p0[0].lines, "Line one\nLine two");

            // Window [6, 12) ALSO contains the boundary cue via lookback, with exact same timestamps
            let (p1, _) = idx
                .extract_window(0, 6.0, 12.0, 8.0, &rr, &|| true)
                .unwrap();
            assert_eq!(p1.len(), 1, "boundary cue must appear in next part too");
            assert_eq!(p1[0].lines, "Line one\nLine two");

            // Middle window [60, 66) contains the middle cue (61.250..63.500)
            let (mid, _) = idx
                .extract_window(0, 60.0, 66.0, 8.0, &rr, &|| true)
                .unwrap();
            assert_eq!(mid.len(), 1);
            assert!((mid[0].start_seconds - 61.25).abs() < 0.001);
            assert!((mid[0].end_seconds - 63.5).abs() < 0.001);
            assert_eq!(mid[0].lines, "Middle line");
        }
    }

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn mp4_tx3g_extracts_exact_cues_with_moov_at_eof() {
        let ftyp = mp4_box(b"ftyp", b"isom\0\0\x02\0");
        let s1 = b"\x00\x0bHello MP4!!"; // 11 bytes + 2 len = 13 bytes
        let s2 = b"\x00\x00"; // empty clearing sample
        let s3 = b"\x00\x0aSecond cue"; // 10 bytes + 2 len = 12 bytes
        let mdat_payload = [s1.as_slice(), s2.as_slice(), s3.as_slice()].concat();
        let mdat = mp4_box(b"mdat", &mdat_payload);
        let s1_off = (ftyp.len() + 8) as u32;

        let mut mvhd = vec![0_u8; 16];
        mvhd[12..16].copy_from_slice(&1000_u32.to_be_bytes());
        let mut mdhd = vec![0_u8; 16];
        mdhd[12..16].copy_from_slice(&1000_u32.to_be_bytes());
        let mut hdlr = vec![0_u8; 12];
        hdlr[8..12].copy_from_slice(b"sbtl");

        // stsd with 1 tx3g entry
        let mut stsd = vec![0_u8; 16];
        stsd[4..8].copy_from_slice(&1_u32.to_be_bytes());
        stsd[8..12].copy_from_slice(&8_u32.to_be_bytes());
        stsd[12..16].copy_from_slice(b"tx3g");

        // stts: 3 samples: 2000ms, 58000ms (empty), 3000ms
        let mut stts = vec![0_u8; 8 + 24];
        stts[4..8].copy_from_slice(&3_u32.to_be_bytes());
        stts[8..12].copy_from_slice(&1_u32.to_be_bytes());
        stts[12..16].copy_from_slice(&2000_u32.to_be_bytes());
        stts[16..20].copy_from_slice(&1_u32.to_be_bytes());
        stts[20..24].copy_from_slice(&58000_u32.to_be_bytes());
        stts[24..28].copy_from_slice(&1_u32.to_be_bytes());
        stts[28..32].copy_from_slice(&3000_u32.to_be_bytes());

        let mut stsz = vec![0_u8; 12 + 12];
        stsz[8..12].copy_from_slice(&3_u32.to_be_bytes());
        stsz[12..16].copy_from_slice(&(s1.len() as u32).to_be_bytes());
        stsz[16..20].copy_from_slice(&(s2.len() as u32).to_be_bytes());
        stsz[20..24].copy_from_slice(&(s3.len() as u32).to_be_bytes());

        let mut stsc = vec![0_u8; 8 + 12];
        stsc[4..8].copy_from_slice(&1_u32.to_be_bytes());
        stsc[8..12].copy_from_slice(&1_u32.to_be_bytes());
        stsc[12..16].copy_from_slice(&3_u32.to_be_bytes());
        stsc[16..20].copy_from_slice(&1_u32.to_be_bytes());

        let mut stco = vec![0_u8; 8 + 4];
        stco[4..8].copy_from_slice(&1_u32.to_be_bytes());
        stco[8..12].copy_from_slice(&s1_off.to_be_bytes());

        let stbl = mp4_box(
            b"stbl",
            &[
                mp4_box(b"stsd", &stsd),
                mp4_box(b"stts", &stts),
                mp4_box(b"stsz", &stsz),
                mp4_box(b"stsc", &stsc),
                mp4_box(b"stco", &stco),
            ]
            .concat(),
        );
        let minf = mp4_box(b"minf", &stbl);
        let mdia = mp4_box(
            b"mdia",
            &[mp4_box(b"mdhd", &mdhd), mp4_box(b"hdlr", &hdlr), minf].concat(),
        );
        let trak = mp4_box(b"trak", &mdia);
        let moov = mp4_box(b"moov", &[mp4_box(b"mvhd", &mvhd), trak].concat());
        let mp4 = [ftyp, mdat, moov].concat();

        let rr = reader_for(mp4.clone());
        let idx = ContainerIndex::load(ContainerKind::Mp4, mp4.len() as u64, &rr, &|| true)
            .expect("valid mp4");
        let (p0, _) = idx.extract_window(0, 0.0, 6.0, 8.0, &rr, &|| true).unwrap();
        assert_eq!(p0.len(), 1);
        assert_eq!(p0[0].lines, "Hello MP4!!");
        assert!((p0[0].start_seconds - 0.0).abs() < 0.001);
        assert!((p0[0].end_seconds - 2.0).abs() < 0.001);

        let (mid, _) = idx
            .extract_window(0, 60.0, 66.0, 8.0, &rr, &|| true)
            .unwrap();
        assert_eq!(mid.len(), 1);
        assert_eq!(mid[0].lines, "Second cue");
        assert!((mid[0].start_seconds - 60.0).abs() < 0.001);
        assert!((mid[0].end_seconds - 63.0).abs() < 0.001);
    }

    #[test]
    fn mp4_ignores_chapter_text_track_and_verifies_track_identity() {
        let ftyp = mp4_box(b"ftyp", b"isom\0\0\x02\0");
        let chap_sample = b"\x00\x09Chapter 1";
        let sub_sample = b"\x00\x0bReal sub!!!";
        let mdat_payload = [chap_sample.as_slice(), sub_sample.as_slice()].concat();
        let mdat = mp4_box(b"mdat", &mdat_payload);
        let chap_off = (ftyp.len() + 8) as u32;
        let sub_off = chap_off + chap_sample.len() as u32;

        let mut mvhd = vec![0_u8; 16];
        mvhd[12..16].copy_from_slice(&1000_u32.to_be_bytes());
        let make_tkhd = |id: u32| {
            let mut tkhd = vec![0_u8; 20];
            tkhd[12..16].copy_from_slice(&id.to_be_bytes());
            mp4_box(b"tkhd", &tkhd)
        };
        // Video track 1 references chapter track 2 via tref/chap.
        let video_trak = mp4_box(
            b"trak",
            &[
                make_tkhd(1),
                mp4_box(b"tref", &mp4_box(b"chap", &2_u32.to_be_bytes())),
            ]
            .concat(),
        );
        let make_text_trak = |id: u32, handler: &[u8; 4], off: u32, sz: u32| {
            let mut mdhd = vec![0_u8; 24];
            mdhd[12..16].copy_from_slice(&1000_u32.to_be_bytes());
            // Pack "eng" = (5 << 10) | (14 << 5) | 7
            let eng: u16 =
                ((b'e' - 0x60) as u16) << 10 | ((b'n' - 0x60) as u16) << 5 | ((b'g' - 0x60) as u16);
            mdhd[20..22].copy_from_slice(&eng.to_be_bytes());
            let mut hdlr = vec![0_u8; 12];
            hdlr[8..12].copy_from_slice(handler);
            let mut stsd = vec![0_u8; 16];
            stsd[4..8].copy_from_slice(&1_u32.to_be_bytes());
            stsd[8..12].copy_from_slice(&8_u32.to_be_bytes());
            stsd[12..16].copy_from_slice(b"tx3g");
            let mut stts = vec![0_u8; 16];
            stts[4..8].copy_from_slice(&1_u32.to_be_bytes());
            stts[8..12].copy_from_slice(&1_u32.to_be_bytes());
            stts[12..16].copy_from_slice(&3000_u32.to_be_bytes());
            let mut stsz = vec![0_u8; 16];
            stsz[8..12].copy_from_slice(&1_u32.to_be_bytes());
            stsz[12..16].copy_from_slice(&sz.to_be_bytes());
            let mut stsc = vec![0_u8; 20];
            stsc[4..8].copy_from_slice(&1_u32.to_be_bytes());
            stsc[8..12].copy_from_slice(&1_u32.to_be_bytes());
            stsc[12..16].copy_from_slice(&1_u32.to_be_bytes());
            stsc[16..20].copy_from_slice(&1_u32.to_be_bytes());
            let mut stco = vec![0_u8; 12];
            stco[4..8].copy_from_slice(&1_u32.to_be_bytes());
            stco[8..12].copy_from_slice(&off.to_be_bytes());
            let stbl = mp4_box(
                b"stbl",
                &[
                    mp4_box(b"stsd", &stsd),
                    mp4_box(b"stts", &stts),
                    mp4_box(b"stsz", &stsz),
                    mp4_box(b"stsc", &stsc),
                    mp4_box(b"stco", &stco),
                ]
                .concat(),
            );
            let mdia = mp4_box(
                b"mdia",
                &[
                    mp4_box(b"mdhd", &mdhd),
                    mp4_box(b"hdlr", &hdlr),
                    mp4_box(b"minf", &stbl),
                ]
                .concat(),
            );
            mp4_box(b"trak", &[make_tkhd(id), mdia].concat())
        };
        let chap_trak = make_text_trak(2, b"text", chap_off, chap_sample.len() as u32);
        let sub_trak = make_text_trak(3, b"sbtl", sub_off, sub_sample.len() as u32);
        let moov = mp4_box(
            b"moov",
            &[mp4_box(b"mvhd", &mvhd), video_trak, chap_trak, sub_trak].concat(),
        );
        let mp4 = [ftyp, mdat, moov].concat();
        let rr = reader_for(mp4.clone());
        let idx = ContainerIndex::load(ContainerKind::Mp4, mp4.len() as u64, &rr, &|| true)
            .expect("valid mp4 with chapters");
        assert!(idx.verify_tracks(&[ExpectedEmbeddedTrack {
            codec: ExpectedCodec::Tx3g,
            language: Some("en".to_owned()),
        }]));
        assert!(!idx.verify_tracks(&[ExpectedEmbeddedTrack {
            codec: ExpectedCodec::Tx3g,
            language: Some("ru".to_owned()),
        }]));
        let (cues, _) = idx.extract_window(0, 0.0, 6.0, 8.0, &rr, &|| true).unwrap();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].lines, "Real sub!!!");
    }

    #[test]
    fn mkv_with_pgs_between_two_text_tracks_verifies_ordinals_and_rejects_mismatch() {
        let ebml = mkv_elem(EBML, &mkv_elem(0x4282, b"matroska"));
        let info = mkv_elem(INFO, &mkv_elem(0x2ad7b1, &1_000_000_u32.to_be_bytes()));
        let make_track = |num: u8, codec: &str, lang: &str| {
            mkv_elem(
                0xae,
                &[
                    mkv_elem(0xd7, &[num]),
                    mkv_elem(0x83, &[0x11]),
                    mkv_elem(0x86, codec.as_bytes()),
                    mkv_elem(0x22b59c, lang.as_bytes()),
                ]
                .concat(),
            )
        };
        let tracks = mkv_elem(
            TRACKS,
            &[
                make_track(2, "S_TEXT/UTF8", "eng"),
                make_track(3, "S_HDMV/PGS", "eng"),
                make_track(4, "S_TEXT/ASS", "rus"),
            ]
            .concat(),
        );
        let bg_en = mkv_elem(
            0xa0,
            &[
                mkv_elem(0xa1, &mkv_block(2, 1000, b"Hello")),
                mkv_elem(0x9b, &2000_u16.to_be_bytes()),
            ]
            .concat(),
        );
        let bg_ru = mkv_elem(
            0xa0,
            &[
                mkv_elem(0xa1, &mkv_block(4, 1500, b"1,0,Default,,0,0,0,,Privet")),
                mkv_elem(0x9b, &2000_u16.to_be_bytes()),
            ]
            .concat(),
        );
        let c0 = mkv_elem(
            CLUSTER,
            &[mkv_elem(0xe7, &0_u16.to_be_bytes()), bg_en, bg_ru].concat(),
        );
        let dummy_cues = mkv_elem(
            CUES,
            &mkv_elem(
                0xbb,
                &[
                    mkv_elem(0xb3, &0_u32.to_be_bytes()),
                    mkv_elem(0xb7, &mkv_elem(0xf1, &0_u64.to_be_bytes())),
                ]
                .concat(),
            ),
        );
        let c0_pos = (info.len() + tracks.len() + dummy_cues.len()) as u64;
        let cues = mkv_elem(
            CUES,
            &mkv_elem(
                0xbb,
                &[
                    mkv_elem(0xb3, &0_u32.to_be_bytes()),
                    mkv_elem(0xb7, &mkv_elem(0xf1, &c0_pos.to_be_bytes())),
                ]
                .concat(),
            ),
        );
        let mkv = [ebml, mkv_elem(SEGMENT, &[info, tracks, cues, c0].concat())].concat();
        let rr = reader_for(mkv.clone());
        let idx = ContainerIndex::load(ContainerKind::Mkv, mkv.len() as u64, &rr, &|| true)
            .expect("valid mkv with pgs");
        let good = vec![
            ExpectedEmbeddedTrack {
                codec: ExpectedCodec::Utf8,
                language: Some("en".to_owned()),
            },
            ExpectedEmbeddedTrack {
                codec: ExpectedCodec::Other,
                language: Some("en".to_owned()),
            },
            ExpectedEmbeddedTrack {
                codec: ExpectedCodec::Ass,
                language: Some("ru".to_owned()),
            },
        ];
        assert!(idx.verify_tracks(&good));
        // Wrong language on track 2 must be rejected.
        let mut wrong_lang = good.clone();
        wrong_lang[2].language = Some("he".to_owned());
        assert!(!idx.verify_tracks(&wrong_lang));
        // Track 0 (eng SRT) and track 2 (rus ASS) extract independently across PGS track 1.
        let (en, _) = idx.extract_window(0, 0.0, 6.0, 8.0, &rr, &|| true).unwrap();
        let (ru, _) = idx.extract_window(2, 0.0, 6.0, 8.0, &rr, &|| true).unwrap();
        assert_eq!(en[0].lines, "Hello");
        assert_eq!(ru[0].lines, "Privet");
    }

    #[test]
    fn corrupt_ebml_and_moov_fail_safely_without_panicking_or_oom() {
        // 1. Corrupt EBML with absurd element size
        let bad_ebml = vec![
            0x1a, 0x45, 0xdf, 0xa3, 0x01, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        ];
        let rr = reader_for(bad_ebml.clone());
        assert!(
            ContainerIndex::load(ContainerKind::Mkv, bad_ebml.len() as u64, &rr, &|| true).is_err()
        );

        // 2. Corrupt MP4 moov with zero timescale
        let bad_moov = mp4_box(b"moov", &mp4_box(b"mvhd", &[0; 16]));
        let rr2 = reader_for(bad_moov.clone());
        assert!(
            ContainerIndex::load(ContainerKind::Mp4, bad_moov.len() as u64, &rr2, &|| true)
                .is_err()
        );

        // 3. Zip bomb in zlib decompression is rejected at MAX_DECOMPRESSED_BLOCK
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&vec![b'A'; (MAX_DECOMPRESSED_BLOCK as usize) + 1024])
            .unwrap();
        let bomb = enc.finish().unwrap();
        assert!(decompress_mkv_payload(&bomb, &MkvCompression::Zlib).is_err());
    }

    #[test]
    fn mkv_cue_relative_position_reads_only_subtitle_blocks_not_video_payload() {
        use std::sync::atomic::{AtomicU64, Ordering};

        let ebml = mkv_elem(EBML, &mkv_elem(0x4282, b"matroska"));
        let info = mkv_elem(INFO, &mkv_elem(0x2ad7b1, &1_000_000_u32.to_be_bytes()));
        let tracks = mkv_elem(
            TRACKS,
            &mkv_elem(
                0xae,
                &[
                    mkv_elem(0xd7, &[2]),
                    mkv_elem(0x83, &[0x11]),
                    mkv_elem(0x86, b"S_TEXT/UTF8"),
                ]
                .concat(),
            ),
        );
        // Put 256 KiB of fake video SimpleBlock between Cluster timestamp and subtitle BlockGroup.
        let ts = mkv_elem(0xe7, &0_u16.to_be_bytes());
        let big_video = mkv_elem(0xa3, &mkv_block(1, 0, &vec![0x55; 256 * 1024]));
        let bg = mkv_elem(
            0xa0,
            &[
                mkv_elem(0xa1, &mkv_block(2, 1000, b"Direct cue")),
                mkv_elem(0x9b, &2000_u16.to_be_bytes()),
            ]
            .concat(),
        );
        let rel_pos = (ts.len() + big_video.len()) as u64;
        let c0 = mkv_elem(CLUSTER, &[ts, big_video, bg].concat());

        let dummy_cues = mkv_elem(
            CUES,
            &mkv_elem(
                0xbb,
                &[
                    mkv_elem(0xb3, &1000_u32.to_be_bytes()),
                    mkv_elem(
                        0xb7,
                        &[
                            mkv_elem(0xf7, &[2]),
                            mkv_elem(0xf1, &0_u64.to_be_bytes()),
                            mkv_elem(0xf0, &rel_pos.to_be_bytes()),
                            mkv_elem(0xb2, &2000_u16.to_be_bytes()),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
            ),
        );
        let c0_pos = (info.len() + tracks.len() + dummy_cues.len()) as u64;
        let cues = mkv_elem(
            CUES,
            &mkv_elem(
                0xbb,
                &[
                    mkv_elem(0xb3, &1000_u32.to_be_bytes()),
                    mkv_elem(
                        0xb7,
                        &[
                            mkv_elem(0xf7, &[2]),
                            mkv_elem(0xf1, &c0_pos.to_be_bytes()),
                            mkv_elem(0xf0, &rel_pos.to_be_bytes()),
                            mkv_elem(0xb2, &2000_u16.to_be_bytes()),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
            ),
        );
        let mkv = Arc::new([ebml, mkv_elem(SEGMENT, &[info, tracks, cues, c0].concat())].concat());
        let bytes_read = Arc::new(AtomicU64::new(0));
        let mkv_ref = Arc::clone(&mkv);
        let bytes_ref = Arc::clone(&bytes_read);
        let rr: RangeRead = Arc::new(move |from, to| {
            let slice = mkv_ref
                .get(from as usize..to as usize)
                .ok_or(Failure::InvalidReply)?;
            bytes_ref.fetch_add(slice.len() as u64, Ordering::Relaxed);
            Ok(slice.to_vec())
        });
        let idx = ContainerIndex::load(ContainerKind::Mkv, mkv.len() as u64, &rr, &|| true)
            .expect("valid mkv");
        bytes_read.store(0, Ordering::Relaxed);
        let (out, reported_bytes) = idx.extract_window(0, 0.0, 6.0, 8.0, &rr, &|| true).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].lines, "Direct cue");
        // Must NOT have read the 256 KiB video payload!
        assert!(
            reported_bytes < 8192 && bytes_read.load(Ordering::Relaxed) < 8192,
            "expected kilobyte direct read, got {reported_bytes}"
        );
    }

    #[test]
    fn mkv_sparse_cues_without_cue_duration_falls_back_to_cluster_scan() {
        let ebml = mkv_elem(EBML, &mkv_elem(0x4282, b"matroska"));
        let info = mkv_elem(INFO, &mkv_elem(0x2ad7b1, &1_000_000_u32.to_be_bytes()));
        let tracks = mkv_elem(
            TRACKS,
            &mkv_elem(
                0xae,
                &[
                    mkv_elem(0xd7, &[2]),
                    mkv_elem(0x83, &[0x11]),
                    mkv_elem(0x86, b"S_TEXT/UTF8"),
                ]
                .concat(),
            ),
        );
        let ts = mkv_elem(0xe7, &0_u16.to_be_bytes());
        let bg1 = mkv_elem(
            0xa0,
            &[
                mkv_elem(0xa1, &mkv_block(2, 1000, b"First indexed")),
                mkv_elem(0x9b, &1500_u16.to_be_bytes()),
            ]
            .concat(),
        );
        let bg2 = mkv_elem(
            0xa0,
            &[
                mkv_elem(0xa1, &mkv_block(2, 3000, b"Second unindexed")),
                mkv_elem(0x9b, &1500_u16.to_be_bytes()),
            ]
            .concat(),
        );
        let rel_pos_1 = ts.len() as u64;
        let c0 = mkv_elem(CLUSTER, &[ts, bg1, bg2].concat());
        // Sparse Cues: only indexes bg1 and omits CueDuration (0xb2).
        let dummy_cues = mkv_elem(
            CUES,
            &mkv_elem(
                0xbb,
                &[
                    mkv_elem(0xb3, &1000_u32.to_be_bytes()),
                    mkv_elem(
                        0xb7,
                        &[
                            mkv_elem(0xf7, &[2]),
                            mkv_elem(0xf1, &0_u64.to_be_bytes()),
                            mkv_elem(0xf0, &rel_pos_1.to_be_bytes()),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
            ),
        );
        let c0_pos = (info.len() + tracks.len() + dummy_cues.len()) as u64;
        let cues = mkv_elem(
            CUES,
            &mkv_elem(
                0xbb,
                &[
                    mkv_elem(0xb3, &1000_u32.to_be_bytes()),
                    mkv_elem(
                        0xb7,
                        &[
                            mkv_elem(0xf7, &[2]),
                            mkv_elem(0xf1, &c0_pos.to_be_bytes()),
                            mkv_elem(0xf0, &rel_pos_1.to_be_bytes()),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
            ),
        );
        let mkv = [ebml, mkv_elem(SEGMENT, &[info, tracks, cues, c0].concat())].concat();
        let rr = reader_for(mkv.clone());
        let idx = ContainerIndex::load(ContainerKind::Mkv, mkv.len() as u64, &rr, &|| true)
            .expect("valid mkv");
        let (out, _) = idx.extract_window(0, 0.0, 6.0, 8.0, &rr, &|| true).unwrap();
        assert_eq!(
            out.len(),
            2,
            "must fall back to cluster scan and return BOTH cues"
        );
        assert_eq!(out[0].lines, "First indexed");
        assert_eq!(out[1].lines, "Second unindexed");
    }

    #[test]
    fn mkv_cue_relative_position_skips_crc32_before_timestamp() {
        let ebml = mkv_elem(EBML, &mkv_elem(0x4282, b"matroska"));
        let info = mkv_elem(INFO, &mkv_elem(0x2ad7b1, &1_000_000_u32.to_be_bytes()));
        let tracks = mkv_elem(
            TRACKS,
            &mkv_elem(
                0xae,
                &[
                    mkv_elem(0xd7, &[2]),
                    mkv_elem(0x83, &[0x11]),
                    mkv_elem(0x86, b"S_TEXT/UTF8"),
                ]
                .concat(),
            ),
        );
        // Cluster starts with CRC-32 (0xbf), then Timestamp (0xe7), then 200 KB of video padding,
        // then the subtitle BlockGroup — just like ffmpeg-muxed MKVs.
        let crc = mkv_elem(0xbf, &[0x11, 0x22, 0x33, 0x44]);
        let ts = mkv_elem(0xe7, &1000_u16.to_be_bytes());
        let video_pad = mkv_elem(0xa3, &vec![0u8; 200_000]);
        let bg = mkv_elem(
            0xa0,
            &[
                mkv_elem(0xa1, &mkv_block(2, 500, b"After CRC-32")),
                mkv_elem(0x9b, &2000_u16.to_be_bytes()),
            ]
            .concat(),
        );
        let rel_pos = (crc.len() + ts.len() + video_pad.len()) as u64;
        let c0 = mkv_elem(CLUSTER, &[crc, ts, video_pad, bg].concat());
        let mk_cues = |c0_pos: u64| {
            mkv_elem(
                CUES,
                &mkv_elem(
                    0xbb,
                    &[
                        mkv_elem(0xb3, &1500_u32.to_be_bytes()),
                        mkv_elem(
                            0xb7,
                            &[
                                mkv_elem(0xf7, &[2]),
                                mkv_elem(0xf1, &c0_pos.to_be_bytes()),
                                mkv_elem(0xf0, &rel_pos.to_be_bytes()),
                                mkv_elem(0xb2, &2000_u32.to_be_bytes()),
                            ]
                            .concat(),
                        ),
                    ]
                    .concat(),
                ),
            )
        };
        let dummy = mk_cues(0);
        let c0_pos = (info.len() + tracks.len() + dummy.len()) as u64;
        let cues = mk_cues(c0_pos);
        let mkv = [ebml, mkv_elem(SEGMENT, &[info, tracks, cues, c0].concat())].concat();
        let rr = reader_for(mkv.clone());
        let idx = ContainerIndex::load(ContainerKind::Mkv, mkv.len() as u64, &rr, &|| true)
            .expect("valid mkv");
        assert!(idx.has_direct_cue_positions(0));
        let (out, bytes_read) = idx.extract_window(0, 0.0, 6.0, 8.0, &rr, &|| true).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].lines, "After CRC-32");
        assert!((out[0].start_seconds - 1.5).abs() < 1e-6);
        assert!((out[0].end_seconds - 3.5).abs() < 1e-6);
        assert!(
            bytes_read < 8192,
            "direct CueRelativePosition must read kilobytes, not 200 KB cluster: {bytes_read}"
        );
    }

    pub(crate) fn build_two_track_mkv_no_rel_pos() -> Vec<u8> {
        let ebml = mkv_elem(EBML, &mkv_elem(0x4282, b"matroska"));
        let info = mkv_elem(INFO, &mkv_elem(0x2ad7b1, &1_000_000_u32.to_be_bytes()));
        let tracks = mkv_elem(
            TRACKS,
            &[
                mkv_elem(
                    0xae,
                    &[
                        mkv_elem(0xd7, &[2]),
                        mkv_elem(0x83, &[0x11]),
                        mkv_elem(0x86, b"S_TEXT/UTF8"),
                        mkv_elem(0x22b59c, b"eng"),
                    ]
                    .concat(),
                ),
                mkv_elem(
                    0xae,
                    &[
                        mkv_elem(0xd7, &[3]),
                        mkv_elem(0x83, &[0x11]),
                        mkv_elem(0x86, b"S_TEXT/UTF8"),
                        mkv_elem(0x22b59c, b"rus"),
                    ]
                    .concat(),
                ),
            ]
            .concat(),
        );
        let ts = mkv_elem(0xe7, &0_u16.to_be_bytes());
        let bg_en = mkv_elem(
            0xa0,
            &[
                mkv_elem(0xa1, &mkv_block(2, 1000, b"Hello")),
                mkv_elem(0x9b, &1500_u16.to_be_bytes()),
            ]
            .concat(),
        );
        let bg_ru = mkv_elem(
            0xa0,
            &[
                mkv_elem(0xa1, &mkv_block(3, 1200, "Привет".as_bytes())),
                mkv_elem(0x9b, &1500_u16.to_be_bytes()),
            ]
            .concat(),
        );
        let c0 = mkv_elem(CLUSTER, &[ts, bg_en, bg_ru].concat());
        let mk_cues = |c0_pos: u64| {
            mkv_elem(
                CUES,
                &mkv_elem(
                    0xbb,
                    &[
                        mkv_elem(0xb3, &0_u32.to_be_bytes()),
                        mkv_elem(
                            0xb7,
                            &[mkv_elem(0xf7, &[1]), mkv_elem(0xf1, &c0_pos.to_be_bytes())].concat(),
                        ),
                    ]
                    .concat(),
                ),
            )
        };
        let dummy = mk_cues(0);
        let c0_pos = (info.len() + tracks.len() + dummy.len()) as u64;
        let cues = mk_cues(c0_pos);
        [ebml, mkv_elem(SEGMENT, &[info, tracks, cues, c0].concat())].concat()
    }

    #[test]
    fn mkv_cluster_scan_extracts_all_sibling_text_tracks_in_one_pass() {
        let mkv = build_two_track_mkv_no_rel_pos();
        let rr = reader_for(mkv.clone());
        let idx = ContainerIndex::load(ContainerKind::Mkv, mkv.len() as u64, &rr, &|| true)
            .expect("valid mkv");
        let w = idx
            .extract_window_all(0, 0.0, 6.0, 8.0, &rr, &|| true)
            .unwrap();
        assert_eq!(w.cues.len(), 1);
        assert_eq!(w.cues[0].lines, "Hello");
        assert_eq!(w.sibling_cues.len(), 1);
        assert_eq!(w.sibling_cues[0].0, 1);
        assert_eq!(w.sibling_cues[0].1.len(), 1);
        assert_eq!(w.sibling_cues[0].1[0].lines, "Привет");
    }

    #[test]
    fn mkv_cue_relative_position_coalesces_dense_blocks_into_single_span() {
        let ebml = mkv_elem(EBML, &mkv_elem(0x4282, b"matroska"));
        let info = mkv_elem(INFO, &mkv_elem(0x2ad7b1, &1_000_000_u32.to_be_bytes()));
        let tracks = mkv_elem(
            TRACKS,
            &mkv_elem(
                0xae,
                &[
                    mkv_elem(0xd7, &[2]),
                    mkv_elem(0x83, &[0x11]),
                    mkv_elem(0x86, b"S_TEXT/UTF8"),
                ]
                .concat(),
            ),
        );
        let ts = mkv_elem(0xe7, &0_u16.to_be_bytes());
        let mut cluster_body = ts.clone();
        let mut rel_positions = Vec::new();
        for i in 0..10_u16 {
            let rel_pos = cluster_body.len() as u64;
            let text = format!("Dense cue {i}");
            let bg = mkv_elem(
                0xa0,
                &[
                    mkv_elem(0xa1, &mkv_block(2, (i * 400) as i16, text.as_bytes())),
                    mkv_elem(0x9b, &300_u16.to_be_bytes()),
                ]
                .concat(),
            );
            cluster_body.extend_from_slice(&bg);
            rel_positions.push((u32::from(i) * 400, rel_pos));
        }
        let c0 = mkv_elem(CLUSTER, &cluster_body);
        let mk_cues = |c0_pos: u64| {
            let mut body = Vec::new();
            for &(t_ms, rp) in &rel_positions {
                body.extend_from_slice(&mkv_elem(
                    0xbb,
                    &[
                        mkv_elem(0xb3, &t_ms.to_be_bytes()),
                        mkv_elem(
                            0xb7,
                            &[
                                mkv_elem(0xf7, &[2]),
                                mkv_elem(0xf1, &c0_pos.to_be_bytes()),
                                mkv_elem(0xf0, &rp.to_be_bytes()),
                                mkv_elem(0xb2, &300_u32.to_be_bytes()),
                            ]
                            .concat(),
                        ),
                    ]
                    .concat(),
                ));
            }
            mkv_elem(CUES, &body)
        };
        let dummy = mk_cues(0);
        let c0_pos = (info.len() + tracks.len() + dummy.len()) as u64;
        let cues = mk_cues(c0_pos);
        let mkv = [ebml, mkv_elem(SEGMENT, &[info, tracks, cues, c0].concat())].concat();
        let reads = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mkv_arc = Arc::new(mkv.clone());
        let reads_ref = Arc::clone(&reads);
        let rr: RangeRead = Arc::new(move |from, to| {
            reads_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            mkv_arc
                .get(from as usize..to as usize)
                .map(|s| s.to_vec())
                .ok_or(Failure::InvalidReply)
        });
        let idx = ContainerIndex::load(ContainerKind::Mkv, mkv.len() as u64, &rr, &|| true)
            .expect("valid mkv");
        let before = reads.load(std::sync::atomic::Ordering::Relaxed);
        let (out, _) = idx.extract_window(0, 0.0, 6.0, 8.0, &rr, &|| true).unwrap();
        let extract_reads = reads.load(std::sync::atomic::Ordering::Relaxed) - before;
        assert_eq!(out.len(), 10);
        assert_eq!(
            extract_reads, 2,
            "10 nearby cues must coalesce into 2 Range reads (1 cluster header + 1 span), got {extract_reads}"
        );
    }
}
