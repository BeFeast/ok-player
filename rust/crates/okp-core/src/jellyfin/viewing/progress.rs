//! Arm reporting only for a fresh, single-original Direct Play. A sample
//! supplies playback facts and a one-use stream reference, never a target
//! user, item or edition. There is no replay queue for stale network writes; what an Apple TV
//! says again is in [`super::share`].
use super::{
    Failure, ReportCancellation, Server, Viewing,
    kept::{Arrival, CopyProof, Playback, Sample},
    store::Mark,
    timestamp, uuid,
};
use crate::jellyfin::direct::options::revision;
use crate::jellyfin::direct::same_file::SameFile;
use crate::local_catalog::identity::VerifiedFile;
use crate::watch_activity::PreviewGuard;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

/// Nobody goes on with the film on another device while it plays here for so long.
const SHORT_OUTAGE: Duration = Duration::from_secs(60);

pub(in crate::jellyfin) struct Original<'a> {
    pub(in crate::jellyfin) item: Uuid,
    pub(in crate::jellyfin) row: &'a Value,
    pub(in crate::jellyfin) source: &'a Value,
    pub(in crate::jellyfin) multiple: bool,
    pub(in crate::jellyfin) length: u64,
}

/// For a device that lists its own places. A title has one there, the last one.
pub(in crate::jellyfin) struct Own {
    /// What the file was called when its place was kept, if it has one.
    pub(in crate::jellyfin) edition: Option<String>,
    /// The server has said that the place in the row is of the file that will play.
    pub(in crate::jellyfin) named: bool,
}

pub(super) fn stamp(server: &Server, item: Uuid) -> Result<Value, Failure> {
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
        self.writable()
            && self
                .places
                .with(|kept| kept.active.iter().all(|open| open.stream != sample.stream))
    }

    /// The film behind `stream`, when it was opened under an earlier content policy and the one
    /// in force has not allowed it yet.
    pub(in crate::jellyfin) fn unproven(&self, stream: &str) -> Option<Uuid> {
        self.places.with(|kept| {
            let mut open = kept.active.iter();
            open.find(|open| open.unproven && open.stream == stream)
                .map(|open| open.item)
        })
    }

    /// Whether the content policy in force allows the film behind `stream`. One that it does not
    /// allow is not followed any more.
    pub(in crate::jellyfin) fn prove(&mut self, stream: &str, allowed: bool) {
        self.places.with(|kept| {
            kept.active.retain(|open| allowed || open.stream != stream);
            for open in &mut kept.active {
                open.unproven &= open.stream != stream;
            }
        });
    }

    /// The edition the place in `item` was kept in, unless it was seen to the end.
    pub(in crate::jellyfin) fn kept_edition(&self, item: Uuid) -> Option<String> {
        self.places.with(|kept| {
            let mark = kept.profile.as_ref()?.latest(item)?;
            (!mark.finished).then(|| mark.revision.clone())
        })
    }

    /// The film behind `stream` was open before, and has just begun to be followed anew. When it was
    /// seen to its end it stays so until it is really watched again, as with a repeat.
    pub(in crate::jellyfin) fn begins_again(&mut self, stream: &str) {
        self.places.with(|kept| {
            let Some(profile) = &kept.profile else { return };
            for open in kept.active.iter_mut().filter(|it| it.stream == stream) {
                let mark = profile.place_in(open.item, &open.file);
                if mark.is_some_and(|mark| mark.finished) {
                    open.guard = PreviewGuard::after_the_end();
                }
            }
        });
    }

    /// `stream` plays, but the server could not say anything about it.
    pub(in crate::jellyfin) fn plays_unseen(&mut self, stream: &str, arrival: Arrival) {
        self.places.with(|kept| kept.plays_unseen(stream, arrival));
    }

    pub(in crate::jellyfin) fn played_unseen(&self, stream: &str) -> bool {
        self.places.with(|kept| kept.unseen.contains_key(stream))
    }

    /// No more questions about `stream`. If it is followed now, what it played before that
    /// counts too.
    pub(in crate::jellyfin) fn seen(&mut self, stream: &str, stopped: bool) {
        self.places.with(|kept| {
            if let Some(since) = kept.unseen.remove(stream)
                && let Some(playback) = kept.active.iter_mut().find(|open| open.stream == stream)
            {
                playback.observed_playing = true;
                // What the server says of the film by now may be newer than what was watched
                // here: another device can have gone on with it. A short failure does not matter.
                if stopped || since.elapsed() > SHORT_OUTAGE {
                    playback.sync = false;
                }
            }
        });
    }

    pub(in crate::jellyfin) fn open(
        &mut self,
        server: &Server,
        original: Original<'_>,
        reply: &mut Value,
    ) -> Result<(), Failure> {
        self.open_for(None, server, original, reply)
    }

    pub(in crate::jellyfin) fn open_for(
        &mut self,
        own: Option<Own>,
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
        let before = self.places.with(|kept| {
            let profile = kept.profile.as_ref()?;
            Some((profile.sync_enabled(), profile.read_at()))
        });
        let Some((shares, read_at)) = before else {
            return Ok(());
        };
        let Original {
            item,
            row,
            source,
            multiple,
            length,
        } = original;
        let lists_its_own = own.is_some();
        let named = own.as_ref().is_some_and(|own| own.named);
        let edition = own.and_then(|own| own.edition);
        let mut file = SameFile::of(source, multiple);
        if let Some(edition) = edition {
            file.also(edition);
        }
        if let Some(stream) = reply["stream"].as_str() {
            self.places.opened(stream, item, file.clone());
        }
        let revision = revision(source, multiple);
        let report_generation = self.places.reports.generation();
        let ticks = source["RunTimeTicks"].as_u64().filter(|n| *n > 0);
        let baseline = if shares
            && (reply["canReport"].is_null() || reply["canReport"] == true)
            && !multiple
            && ticks.is_some()
            && (lists_its_own || source["Size"].as_u64() == Some(length))
        {
            match stamp(server, item) {
                Ok(data) => Some(data),
                Err(Failure::Expired) => return Err(Failure::Expired),
                Err(_) => None,
            }
        } else {
            None
        };
        self.places.with(|kept| {
            let Some(profile) = kept.profile.as_ref() else {
                return Ok(());
            };
            let last = profile.latest(item);
            // The viewer went back to an older version for a while and saw the film to its end
            // there. That has a name of the older kind, which nobody may be able to make out any
            // more. A name of the new kind tells that it was another file.
            let over = |place: &&Mark| {
                let end = last.filter(|mark| mark.finished && !file.has(&mark.revision));
                !multiple
                    && row["multiple"] != true
                    && !SameFile::is_former(&place.revision)
                    && end.is_some_and(|mark| SameFile::is_former(&mark.revision))
            };
            let local = profile.place_in(item, &file).filter(|place| !over(place));
            // UserData belongs to the item. After an edition change it cannot
            // establish a point or authorise a report for the new timeline. Nor after another
            // edition went: the server may have the place of that one.
            let same_original = !multiple
                && row["multiple"] != true
                && last.is_none_or(|mark| file.is_the_title(&mark.revision))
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
            if lists_its_own {
                // The last place kept here counts, whatever file it was in, unless the server knows
                // a later one. That one is of the title and says nothing among several files, nor
                // after one of them went.
                let alone = !multiple && row["multiple"] != true && !row["device"].is_string();
                let older =
                    |mark: &Mark| mark.when < raw_date && !file.was_among_others(&mark.revision);
                let named = named && last.is_none_or(|mark| mark.when < raw_date);
                main = if named || alone && last.is_none_or(older) {
                    match &baseline {
                        // Asked just now, and the row can be from a list of before.
                        Some(data) if !named && data["played"] == true => 0.0,
                        Some(data) if !named => {
                            data["position"].as_u64().unwrap_or(0) as f64 / 10_000_000.0
                        }
                        _ => row["position"].as_f64().unwrap_or(0.0),
                    }
                } else {
                    let here = last.filter(|mark| !mark.finished && file.has(&mark.revision));
                    here.map_or(0.0, |mark| mark.position)
                };
            }
            if ticks.is_some_and(|n| main >= n as f64 / 10_000_000.0) {
                main = 0.0;
            }
            reply["resumeAt"] = main.into();
            let mut playback = Playback {
                stream: super::field(reply, "stream")?.to_owned(),
                item,
                source: super::field(source, "Id")?.to_owned(),
                file,
                revision,
                ticks,
                sync: baseline.is_some(),
                report_generation,
                local: None,
                baseline,
                guard: PreviewGuard::new((main > 0.0).then_some(main)),
                main,
                last_save: None,
                saved_at: 0,
                at_pauses: lists_its_own,
                was_playing: false,
                observed_playing: false,
                saved_row: reply["stream"]
                    .as_str()
                    .is_some_and(crate::jellyfin::is_saved_playlist_stream),
                unproven: false,
                read_at,
            };
            if profile.read_at() != read_at {
                // Cleared while the server was asked. It begins without that place.
                playback.starts_over(Some(profile.read_at()));
                reply["resumeAt"] = 0.0.into();
            }
            if playback.at_pauses {
                kept.begins_to_share(&mut playback);
            }
            kept.active.push(playback);
            // Keep an existing reader until the new handoff is actually consumed.
            if kept.active.len() > 3 {
                kept.active.remove(0);
            }
            Ok(())
        })
    }

    pub(in crate::jellyfin) fn bind_local(
        &mut self,
        stream: &str,
        proof: VerifiedFile,
        report: bool,
    ) -> Result<(), Failure> {
        self.places.with(|kept| {
            let playback = kept
                .active
                .iter_mut()
                .find(|p| p.stream == stream && p.stream.starts_with("okpverified://"))
                .ok_or(Failure::InvalidRequest)?;
            kept.copies.insert(
                playback.item,
                CopyProof {
                    file: proof.clone(),
                    original: playback.file.clone(),
                },
            );
            playback.local = Some(proof);
            playback.sync &= report;
            Ok(())
        })
    }

    /// A matching title or an old item-level server bookmark never licenses
    /// fallback. Only the specific local mark bound to this comparison does.
    pub(in crate::jellyfin) fn copy_fallback(&self, row: &Value) -> Option<Value> {
        let id = uuid(row, "id")?;
        let (mark, proof) = self.places.with(|kept| {
            let mark = kept.profile.as_ref()?.latest(id)?.clone();
            Some((mark, kept.copies.get(&id)?.clone()))
        })?;
        if self.private
            || row["multiple"] == true
            || !proof.original.has(&mark.revision)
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

    /// A sample whose turn in the queue has come. The place first, then the server.
    pub(in crate::jellyfin) fn observe(
        &mut self,
        server: &Server,
        sample: &Sample,
        arrival: Arrival,
    ) -> Result<Value, Failure> {
        // A drive that is gone can take its time to say so.
        let copy = self.places.with(|kept| {
            let mut open = kept.active.iter();
            open.find(|open| open.stream == sample.stream)?
                .local
                .clone()
        });
        let same_file = copy.is_none_or(|file| file.unchanged());
        let (mut reply, due) = self
            .places
            .with(|kept| kept.observe(sample, arrival, same_file))?;
        if let Some(playback) = due {
            self.tell_and_go_on(server, &playback, sample, &mut reply)?;
        }
        Ok(reply)
    }

    /// The place of this sample is on disk since it arrived. What is left is the server.
    pub(in crate::jellyfin) fn report_owed(
        &mut self,
        server: &Server,
        sample: &Sample,
        ask: Option<u64>,
    ) -> Option<Result<Value, Failure>> {
        let playback = self.places.with(|kept| kept.take_owed(ask))?;
        let mut reply = json!({"saved":true});
        if !playback.sync {
            return Some(Ok(reply));
        }
        let told = self.tell_and_go_on(server, &playback, sample, &mut reply);
        Some(told.map(|()| reply))
    }

    pub(in crate::jellyfin) fn arrival(&self, ask: Option<u64>) -> Arrival {
        self.places.with(|kept| kept.arrival(ask))
    }

    /// [`Self::tell`]. A film that goes on is followed further when the server did not take the
    /// report: its place is on disk, and the next round is told anew.
    fn tell_and_go_on(
        &self,
        server: &Server,
        playback: &Playback,
        sample: &Sample,
        reply: &mut Value,
    ) -> Result<(), Failure> {
        match self.tell(server, playback, sample, reply) {
            Err(error) if !sample.stopped && !matches!(error, Failure::Expired) => {
                *reply = crate::jellyfin::refusal(&error);
                reply["saved"] = true.into();
                reply["watching"] = true.into();
                Ok(())
            }
            told => told,
        }
    }

    fn tell(
        &self,
        server: &Server,
        playback: &Playback,
        sample: &Sample,
        reply: &mut Value,
    ) -> Result<(), Failure> {
        if playback.at_pauses {
            return self.share(server, playback, sample.finished, reply);
        }
        let reports = &self.places.reports;
        if playback.report_generation == reports.generation()
            && let Some(reported) = playback.report(server, sample, reports)?
        {
            reply["reported"] = reported.into();
            if reported && !sample.stopped {
                // The film goes on, and the next report is compared with what this one left. That
                // can be waiting already.
                let left = stamp(server, playback.item).ok();
                self.places.with(|kept| {
                    for open in kept.followed_at(&sample.stream) {
                        open.sync &= left.is_some();
                        open.baseline.clone_from(&left);
                    }
                });
            }
        }
        Ok(())
    }
}

impl Playback {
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
        let info = server.playback_info(self.item)?;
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
