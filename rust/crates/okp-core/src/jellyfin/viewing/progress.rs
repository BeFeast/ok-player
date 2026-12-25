//! Arm reporting only for a fresh, single-original Direct Play. A sample
//! supplies playback facts and a one-use stream reference, never a target
//! user, item or edition. There is no replay queue for stale network writes.
use super::{
    Failure, ReportCancellation, Server, Viewing,
    store::{self, Mark},
    timestamp, uuid,
};
use crate::jellyfin::direct::options::revision;
use crate::local_catalog::identity::VerifiedFile;
use crate::watch_activity::PreviewGuard;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Nobody goes on with the film on another device while it plays here for so long.
const SHORT_OUTAGE: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::jellyfin) struct Sample {
    stream: String,
    position: f64,
    duration: f64,
    playing: bool,
    finished: bool,
    stopped: bool,
}

impl Sample {
    pub(in crate::jellyfin) fn stream(&self) -> &str {
        &self.stream
    }

    /// The film moves. One that is paused, still buffering or stopped is not being watched.
    pub(in crate::jellyfin) fn plays(&self) -> bool {
        self.playing && !self.stopped
    }

    pub(in crate::jellyfin) fn stopped(&self) -> bool {
        self.stopped
    }
}

pub(super) struct CopyProof {
    file: VerifiedFile,
    revision: String,
}

pub(super) struct Playback {
    stream: String,
    item: Uuid,
    source: String,
    revision: String,
    ticks: Option<u64>,
    baseline: Option<Value>,
    local: Option<VerifiedFile>,
    pub(super) sync: bool,
    pub(super) report_generation: u64,
    guard: PreviewGuard,
    main: f64,
    last_save: Option<Instant>,
    was_playing: bool,
    observed_playing: bool,
    /// Its address is that of a saved row, which ends with the content policy.
    pub(super) saved_row: bool,
    /// The content policy changed since this film was opened, and has not been asked about it.
    pub(super) unproven: bool,
    /// How often the places had been cleared when `main` was read.
    pub(super) read_at: u64,
}

pub(in crate::jellyfin) struct Original<'a> {
    pub(in crate::jellyfin) item: Uuid,
    pub(in crate::jellyfin) row: &'a Value,
    pub(in crate::jellyfin) source: &'a Value,
    pub(in crate::jellyfin) multiple: bool,
    pub(in crate::jellyfin) length: u64,
}

fn stamp(server: &Server, item: Uuid) -> Result<Value, Failure> {
    let data = server.get(&format!("/UserItems/{}/UserData", item.simple()), &[])?;
    if uuid(&data, "ItemId") != Some(item)
        || !data["PlaybackPositionTicks"].is_u64()
        || !data["Played"].is_boolean()
        || (!data["LastPlayedDate"].is_null() && timestamp(&data["LastPlayedDate"]).is_none())
    {
        return Err(Failure::InvalidReply);
    }
    Ok(json!({
        "position":data["PlaybackPositionTicks"],
        "played":data["Played"],
        "date":data["LastPlayedDate"],
        "count":data["PlayCount"],
    }))
}

impl Viewing {
    /// Whether places are kept and nobody follows the stream of this sample yet.
    pub(in crate::jellyfin) fn may_follow(&self, sample: &Sample) -> bool {
        self.writable() && self.active.iter().all(|open| open.stream != sample.stream)
    }

    /// The film behind `stream`, when it was opened under an earlier content policy and the one
    /// in force has not allowed it yet.
    pub(in crate::jellyfin) fn unproven(&self, stream: &str) -> Option<Uuid> {
        let mut open = self.active.iter();
        open.find(|open| open.unproven && open.stream == stream)
            .map(|open| open.item)
    }

    /// Whether the content policy in force allows the film behind `stream`. One that it does not
    /// allow is not followed any more.
    pub(in crate::jellyfin) fn prove(&mut self, stream: &str, allowed: bool) {
        self.active.retain(|open| allowed || open.stream != stream);
        for open in &mut self.active {
            open.unproven &= open.stream != stream;
        }
    }

    /// The edition the place in `item` was kept in, unless it was seen to the end.
    pub(in crate::jellyfin) fn kept_edition(&self, item: Uuid) -> Option<String> {
        let mark = self.profile.as_ref()?.latest(item)?;
        (!mark.finished).then(|| mark.revision.clone())
    }

    /// `stream` plays, but the server could not say anything about it.
    pub(in crate::jellyfin) fn plays_unseen(&mut self, stream: &str) {
        self.unseen
            .entry(stream.to_owned())
            .or_insert_with(Instant::now);
    }

    pub(in crate::jellyfin) fn played_unseen(&self, stream: &str) -> bool {
        self.unseen.contains_key(stream)
    }

    /// No more questions about `stream`. If it is followed now, what it played before that
    /// counts too.
    pub(in crate::jellyfin) fn seen(&mut self, stream: &str, stopped: bool) {
        if let Some(since) = self.unseen.remove(stream)
            && let Some(playback) = self.active.iter_mut().find(|open| open.stream == stream)
        {
            playback.observed_playing = true;
            // What the server says of the film by now may be newer than what was watched here:
            // another device can have gone on with it. A short failure does not matter.
            if stopped || since.elapsed() > SHORT_OUTAGE {
                playback.sync = false;
            }
        }
    }

    pub(in crate::jellyfin) fn open(
        &mut self,
        server: &Server,
        original: Original<'_>,
        reply: &mut Value,
    ) -> Result<(), Failure> {
        // Also in a private session: what is reached in it is not kept after it.
        if let (Some(account), Some(stream)) = (&self.identity, reply["stream"].as_str()) {
            crate::jellyfin::films::given_out(stream, account, original.item);
        }
        if self.private {
            reply["canResume"] = false.into();
            return Ok(());
        }
        let Some(profile) = self.profile.as_ref() else {
            return Ok(());
        };
        let Original {
            item,
            row,
            source,
            multiple,
            length,
        } = original;
        let revision = revision(source, multiple);
        let report_generation = self.reports.generation();
        let ticks = source["RunTimeTicks"].as_u64().filter(|n| *n > 0);
        let baseline = if profile.sync_enabled()
            && (reply["canReport"].is_null() || reply["canReport"] == true)
            && !multiple
            && ticks.is_some()
            && source["Size"].as_u64() == Some(length)
        {
            match stamp(server, item) {
                Ok(data) => Some(data),
                Err(Failure::Expired) => return Err(Failure::Expired),
                Err(_) => None,
            }
        } else {
            None
        };
        let local = profile.edition(item, &revision);
        // UserData belongs to the item. After an edition change it cannot
        // establish a point or authorise a report for the new timeline.
        let same_original = !multiple
            && row["multiple"] != true
            && profile
                .latest(item)
                .is_none_or(|mark| mark.revision == revision)
            && (!row["device"].is_string() || local.is_some());
        let baseline = baseline.filter(|_| same_original);
        let raw_date = baseline
            .as_ref()
            .and_then(|d| timestamp(&d["date"]))
            .or_else(|| row["lastPlayed"].as_u64())
            .unwrap_or(0);
        // The device describes the cached row. A TV may have advanced this
        // same original since History was opened on the Mac.
        let mut main = if let Some(stamp) = &baseline {
            stamp["position"].as_u64().unwrap_or(0) as f64 / 10_000_000.0
        } else if same_original && !row["device"].is_string() {
            row["position"].as_f64().unwrap_or(0.0)
        } else {
            0.0
        };
        if let Some(mark) = local.filter(|mark| !same_original || mark.when >= raw_date) {
            main = if mark.finished { 0.0 } else { mark.position };
            reply["previewFrom"] = mark.preview.into();
        }
        if ticks.is_some_and(|n| main >= n as f64 / 10_000_000.0) {
            main = 0.0;
        }
        reply["resumeAt"] = main.into();
        self.active.push(Playback {
            stream: super::field(reply, "stream")?.to_owned(),
            item,
            source: super::field(source, "Id")?.to_owned(),
            revision,
            ticks,
            sync: baseline.is_some(),
            report_generation,
            local: None,
            baseline,
            guard: PreviewGuard::new((main > 0.0).then_some(main)),
            main,
            last_save: None,
            was_playing: false,
            observed_playing: false,
            saved_row: reply["stream"]
                .as_str()
                .is_some_and(crate::jellyfin::is_saved_playlist_stream),
            unproven: false,
            read_at: profile.read_at(),
        });
        // Keep an existing reader until the new handoff is actually consumed.
        if self.active.len() > 3 {
            self.active.remove(0);
        }
        Ok(())
    }

    pub(in crate::jellyfin) fn bind_local(
        &mut self,
        stream: &str,
        proof: VerifiedFile,
        report: bool,
    ) -> Result<(), Failure> {
        let playback = self
            .active
            .iter_mut()
            .find(|p| p.stream == stream && p.stream.starts_with("okpverified://"))
            .ok_or(Failure::InvalidRequest)?;
        self.copies.insert(
            playback.item,
            CopyProof {
                file: proof.clone(),
                revision: playback.revision.clone(),
            },
        );
        playback.local = Some(proof);
        playback.sync &= report;
        Ok(())
    }

    /// A matching title or an old item-level server bookmark never licenses
    /// fallback. Only the specific local mark bound to this comparison does.
    pub(in crate::jellyfin) fn copy_fallback(&self, row: &Value) -> Option<Value> {
        let id = uuid(row, "id")?;
        let profile = self.profile.as_ref()?;
        let mark = profile.latest(id)?;
        let proof = self.copies.get(&id)?;
        if self.private
            || row["multiple"] == true
            || mark.revision != proof.revision
            || row["lastPlayed"].as_u64() != Some(mark.when)
            || row["device"] != "Mac"
            || !proof.file.unchanged()
        {
            return None;
        }
        Some(
            json!({"verifiedPath": proof.file.path().to_str()?, "resumeAt":mark.position,"previewFrom":mark.preview}),
        )
    }

    pub(in crate::jellyfin) fn observe(
        &mut self,
        server: &Server,
        sample: Sample,
    ) -> Result<Value, Failure> {
        let profile = self.profile.as_mut().ok_or(Failure::InvalidRequest)?;
        let index = self
            .active
            .iter()
            .position(|p| p.stream == sample.stream)
            .ok_or(Failure::InvalidRequest)?;
        if !(sample.duration > 0.0
            && sample.position >= 0.0
            && sample.position <= sample.duration + 1.0)
            || (sample.finished && !sample.stopped)
        {
            return Err(Failure::InvalidRequest);
        }
        let mut playback = self.active.remove(index);
        if playback
            .local
            .as_ref()
            .is_some_and(|file| !file.unchanged())
            || (playback.stream.starts_with("okpverified://") && playback.local.is_none())
        {
            return Err(Failure::InvalidRequest);
        }
        let now = Instant::now();
        playback.guard.observe(now, sample.position, sample.playing);
        let paused = playback.was_playing && !sample.playing;
        playback.was_playing = sample.playing;
        playback.observed_playing |= sample.playing;
        let save = playback.observed_playing
            && (sample.stopped
                || paused
                || (playback.main == 0.0 && sample.position > 0.0)
                || playback
                    .last_save
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(15)));
        let mut reply = json!({});
        if save {
            let protected = !sample.finished && playback.guard.protects(sample.position);
            let position = if sample.finished {
                0.0
            } else if protected {
                playback.main
            } else {
                sample.position.min(sample.duration)
            };
            if position > sample.duration {
                return self.missed(playback, &sample, Failure::InvalidRequest);
            }
            if !protected {
                playback.guard = PreviewGuard::new(Some(position));
            }
            playback.main = position;
            playback.last_save = Some(now);
            let mark = Mark {
                item: playback.item,
                revision: playback.revision.clone(),
                when: store::now(),
                position,
                duration: sample.duration,
                finished: sample.finished,
                preview: protected.then_some(sample.position),
            };
            if profile.cleared_since(self.sampled) {
                // The viewer cleared the history while the server was being asked.
                return Ok(json!({}));
            }
            if let Err(error) = profile.record(mark) {
                return self.missed(playback, &sample, error);
            }
            reply["saved"] = true.into();
            if sample.stopped
                && playback.sync
                && profile.sync_enabled()
                && !protected
                && (position > 0.0 || sample.finished)
                && playback.report_generation == self.reports.generation()
                && let Some(reported) = playback.report(server, &sample, &self.reports)?
            {
                reply["reported"] = reported.into();
            }
        }
        if !sample.stopped {
            self.active.push(playback);
        }
        Ok(reply)
    }

    /// A checkpoint that failed says nothing about the film. Follow it further,
    /// so that the next one can save the place, and let the shell do the same.
    fn missed(
        &mut self,
        playback: Playback,
        sample: &Sample,
        error: Failure,
    ) -> Result<Value, Failure> {
        if sample.stopped {
            return Err(error);
        }
        self.active.push(playback);
        Ok(json!({"error": error.message(), "expired": error.expired(), "watching": true}))
    }
}

impl Playback {
    pub(super) fn stream(&self) -> &str {
        &self.stream
    }

    pub(super) fn was_watched(&self) -> bool {
        self.observed_playing
    }

    /// The places were cleared. Returns whether this film goes on being followed.
    pub(super) fn starts_over(&mut self, read_at: Option<u64>) -> bool {
        self.read_at = read_at.unwrap_or(self.read_at);
        self.main = 0.0;
        self.guard = PreviewGuard::new(None);
        !self.observed_playing
    }

    fn report(
        &self,
        server: &Server,
        sample: &Sample,
        reports: &ReportCancellation,
    ) -> Result<Option<bool>, Failure> {
        let Some(duration) = self.ticks else {
            return Ok(Some(false));
        };
        if (duration as f64 / 10_000_000.0 - sample.duration).abs() > 2.0 {
            return Ok(Some(false));
        }
        let info = server.get(&format!("/Items/{}/PlaybackInfo", self.item.simple()), &[])?;
        if self.report_generation != reports.generation() {
            return Ok(None);
        }
        let Some([current]) = info["MediaSources"].as_array().map(Vec::as_slice) else {
            return Ok(Some(false));
        };
        if revision(current, false) != self.revision
            || self.baseline.as_ref() != Some(&stamp(server, self.item)?)
            || self.local.as_ref().is_some_and(|file| !file.unchanged())
        {
            return Ok(Some(false));
        }
        let position = if sample.finished {
            duration
        } else {
            (sample.position * 10_000_000.0) as u64
        };
        let payload = json!({
            "ItemId":self.item.simple().to_string(), "MediaSourceId":self.source,
            "PositionTicks":position.min(duration), "Failed":false,
        });
        // Revocation can arrive during either blocking read. A cancelled
        // report is silent, unlike a conflicting edition or remote point.
        if self.report_generation != reports.generation() {
            return Ok(None);
        }
        server.post("/Sessions/Playing/Stopped", Some(payload))?;
        Ok(Some(true))
    }
}
