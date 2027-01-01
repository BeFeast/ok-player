//! UserData describes the latest observation per item, not a session log.
//! Only the signed-in server may map our stored IDs back to visible titles.
mod kept;
mod progress;
mod share;
mod store;

use super::{Failure, ReportCancellation, Server, Visibility, discover, field};
use crate::project_health;
use crate::watch_activity::RemoteDismissals;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, path::PathBuf};
use uuid::Uuid;

use kept::Kept;
pub(super) use kept::PlaceOf;
pub use kept::{Places, place_kept, place_left};
pub(super) use kept::{Sample, assert_free, unknown};
pub(super) use progress::{Original, Own};
pub(super) use store::clear_all;

const PAGE: usize = 72;
const LIMIT: usize = PAGE * 4;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    directory: PathBuf,
    data_directory: Option<PathBuf>,
    cache_directory: Option<PathBuf>,
    #[serde(default)]
    retention_days: u16,
}

#[derive(Default)]
pub(super) struct Viewing {
    pub(super) places: Places,
    identity: Option<String>,
    import_account: Option<(Uuid, Uuid)>,
    pub(super) private: bool,
    pub(super) posters: Option<super::posters::Cache>,
    data_directory: Option<PathBuf>,
}

pub(super) fn digest(text: &str) -> String {
    crate::sha256sums::sha256_hex(text.as_bytes())
}

pub(super) fn uuid(row: &Value, key: &str) -> Option<Uuid> {
    Uuid::parse_str(row[key].as_str()?)
        .ok()
        .filter(|id| !id.is_nil())
}

pub(super) fn timestamp(date: &Value) -> Option<u64> {
    let value = date.as_str()?;
    let utc = value
        .strip_suffix('Z')
        .or_else(|| value.strip_suffix("+00:00"))?;
    let whole = match utc.split_once('.') {
        Some((whole, fraction))
            if !fraction.is_empty() && fraction.bytes().all(|c| c.is_ascii_digit()) =>
        {
            whole
        }
        Some(_) => return None,
        None => utc,
    };
    project_health::parse_utc_timestamp(&format!("{whole}Z"))
}

// Also used by ordinary catalogue requests. They may carry UserData even
// when a server ignores enableUserData=false.
pub(super) fn add_date(projected: &mut Value, row: &Value) {
    if let Some(date) = timestamp(&row["UserData"]["LastPlayedDate"]) {
        projected["lastPlayed"] = date.into();
    }
}

/// A title with a place on this device, as a row of a catalogue.
pub(super) struct Marked {
    pub(super) item: Uuid,
    pub(super) show: Option<Uuid>,
    pub(super) row: Value,
}

impl Viewing {
    /// Only playback actually observed under this policy can continue through a folder refresh.
    pub(super) fn is_playing(&self, item: Uuid) -> bool {
        self.places.with(|kept| {
            kept.active
                .iter()
                .any(|open| open.item == item && open.observed_playing && !open.unproven)
        })
    }

    pub(super) fn account(&self) -> Option<&str> {
        self.identity.as_deref()
    }

    /// The viewer cleared the places on disk since this client read them.
    pub(super) fn forget_cleared(&self) {
        self.places.with(Kept::forget_cleared);
    }

    /// A new content policy is on its way, and nothing is known under it yet. A film that the
    /// decoder goes on reading is still followed, but no place of it is written before the new
    /// policy is known to allow it ([`Self::is_unproven`]). A private session follows nothing. The
    /// address of a saved row ends with the old policy, and its film with it.
    pub(super) fn hold(&mut self, private: bool) {
        // The app stops every report with the old policy, and a film that is still followed may
        // report again under the new one. Only here, before the server is asked: what the viewer
        // cancels while the policy is on its way stays cancelled.
        let reports = self.places.reports.generation();
        self.places.with(|kept| {
            if private {
                kept.active.clear();
                kept.shares.clear();
            }
            kept.active.retain_mut(|open| {
                open.unproven = true;
                open.report_generation = reports;
                !open.saved_row
            });
            kept.unseen.clear();
            kept.copies.clear();
            if let Some(profile) = kept.profile.take() {
                kept.held_for = Some(profile.document_path().to_owned());
            }
        });
        self.private = private;
        self.posters = None;
        self.data_directory = None;
    }

    /// `profile` has the places from now on. What is still followed belongs to this account in
    /// this folder, and begins anew when the places were cleared meanwhile. Returns what the
    /// shell is told of it.
    fn go_on(&self, mut profile: store::Profile) -> Value {
        self.places.with(|kept| {
            let file = profile.document_path().to_owned();
            // Never rearm a failed opt-out by reloading the old preference.
            // Retry only for this same authenticated account.
            if kept.revocations.contains(&file) && profile.consent(false).is_ok() {
                kept.revocations.remove(&file);
            }
            let mut result = json!({"viewing":true, "sync":profile.sync_enabled(), "writable":profile.writable()});
            if kept.revocations.contains(&file) {
                result["revokePending"] = true.into();
            }
            if kept.held_for.take() != Some(file) {
                kept.active.clear();
            }
            let read_at = profile.read_at();
            kept.active
                .retain_mut(|open| open.read_at == read_at || open.starts_over(Some(read_at)));
            kept.folder = Some(profile.folder().to_owned());
            kept.profile = Some(profile);
            result
        })
    }

    pub(super) fn playlist_profile(&self, visibility: &Visibility) -> Option<String> {
        if !self.settled() {
            return None;
        }
        visibility.playlist_scope(self.identity.as_deref().filter(|_| !self.private)?)
    }

    /// An opaque key for this account's display preferences, such as a
    /// library's order. A private session has none, so it persists nothing.
    pub(super) fn preference_profile(&self) -> Option<String> {
        let identity = self.identity.as_deref().filter(|_| !self.private)?;
        Some(digest(&format!("display-preferences\0{identity}")))
    }

    /// The file of this account in the folder for the places. A device with several accounts removes one
    /// of them by it.
    pub(super) fn document(&self) -> Option<String> {
        let document = |kept: &mut Kept| kept.profile.as_ref().map(store::Profile::name);
        self.places.with(document)
    }

    pub(super) fn reset(&mut self) {
        // Keep the handle of the shells, with the cancellation of reports, and failed opt-outs
        // across a sign-out. Every playback grant and all viewing data are discarded.
        self.places.with(Kept::leave);
        *self = Self {
            places: self.places.clone(),
            ..Self::default()
        };
    }

    pub(super) fn authenticate(&mut self, origin: &str, login: &Value) {
        let account = uuid(login, "ServerId").zip(uuid(&login["User"], "Id"));
        self.import_account = account.filter(|_| origin.starts_with("https://"));
        self.identity =
            account.map(|(server, user)| digest(&format!("{origin}\0{server}\0{user}")));
    }

    /// The new policy is here. [`Self::hold`] ran before the server was asked for it.
    pub(super) fn configure(&mut self, config: Option<Config>, private: bool) -> Value {
        if !private && let (Some(identity), Some(config)) = (&self.identity, config) {
            let mut profile =
                store::Profile::load(identity, config.directory, config.retention_days);
            self.data_directory = config.data_directory;
            if let Some((server, user)) = self.import_account {
                profile
                    .import_previous(server, user, || self.home_dismissals().unwrap_or_default());
            }
            self.posters = config
                .cache_directory
                .and_then(|dir| super::posters::Cache::new(dir, identity));
            return self.go_on(profile);
        }
        self.places.with(|kept| kept.active.clear());
        json!({})
    }

    // Resume and Recent can arrive before History. Use the same scoped keys
    // on all three pages, including when the server has no LastPlayedDate.
    pub(super) fn identify_home_item(&self, item: &mut Value, row: &Value) {
        if let Some(id) = uuid(row, "Id") {
            self.places.with(|kept| {
                if let Some(profile) = &kept.profile {
                    profile.identify(item, id, uuid(row, "SeriesId"));
                }
            });
        }
    }

    // The native History editor writes independently of this client. Reload
    // just its opaque dismissals when projecting Home, including after Undo.
    pub(super) fn home_dismissals(&self) -> Option<RemoteDismissals> {
        #[derive(Deserialize)]
        struct NativeHistory {
            version: u32,
            remote_dismissals: RemoteDismissals,
        }
        let dir = self.data_directory.as_ref()?;
        if !dir.is_absolute() || !dir.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        let path = dir.join("history.json");
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 32 * 1024 * 1024 {
            return None;
        }
        let history: NativeHistory = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        (1..=crate::history::HISTORY_VERSION)
            .contains(&history.version)
            .then_some(history.remote_dismissals)
    }

    /// The places as they are now, for a request that asks the server too.
    fn pages(&self) -> Option<store::Pages> {
        self.places
            .with(|kept| kept.profile.as_ref().map(store::Profile::pages))
    }

    pub(super) fn history(
        &self,
        server: &Server,
        visibility: &Visibility,
        mut withdrawn: impl FnMut(Uuid),
    ) -> Result<Value, Failure> {
        visibility.retry_absent();
        let profile = self.pages().ok_or(Failure::InvalidRequest)?;
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        for offset in (0..LIMIT).step_by(PAGE) {
            let reply = server.get(
                "/Items",
                &[
                    ("recursive", "true"),
                    ("includeItemTypes", "Movie,Episode,Video,MusicVideo"),
                    ("collapseBoxSetItems", "false"),
                    ("sortBy", "DatePlayed"),
                    ("sortOrder", "Descending"),
                    ("enableUserData", "true"),
                    ("fields", super::fields(true)),
                    ("startIndex", &offset.to_string()),
                    ("limit", &PAGE.to_string()),
                ],
            )?;
            let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
            // DatePlayed pages can end with a full shelf of unwatched items.
            // These rows cannot enter History and need no membership lookup.
            visibility.prepare_shelf(
                server,
                rows.iter().take(PAGE).filter(|row| {
                    uuid(row, "Id").is_some_and(|id| {
                        !seen.contains(&id)
                            && (profile.latest(id).is_some()
                                || timestamp(&row["UserData"]["LastPlayedDate"])
                                    .is_some_and(|date| profile.kept(date)))
                    })
                }),
            )?;
            for row in rows.iter().take(PAGE) {
                if let Some(id) = uuid(row, "Id")
                    && seen.insert(id)
                    && let Some(item) = profile.project(row, visibility, id)
                {
                    result.push(item);
                }
            }
            if rows.len() < PAGE
                || reply["TotalRecordCount"]
                    .as_u64()
                    .is_some_and(|n| n <= (offset + rows.len()) as u64)
                || rows
                    .last()
                    .is_some_and(|row| row["UserData"]["LastPlayedDate"].is_null())
            {
                break;
            }
        }
        // A local Direct Play without sync is absent from DatePlayed. Recheck
        // membership and permissions instead of caching artwork or metadata.
        let missing = profile.missing(&seen);
        let mut candidates = Vec::new();
        for chunk in missing.chunks(PAGE) {
            let ids = chunk
                .iter()
                .map(|id| id.simple().to_string())
                .collect::<Vec<_>>()
                .join(",");
            let reply = server.get(
                "/Items",
                &[
                    ("ids", &ids),
                    ("enableUserData", "true"),
                    ("fields", super::fields(true)),
                    ("collapseBoxSetItems", "false"),
                    ("limit", &PAGE.to_string()),
                ],
            )?;
            let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
            visibility.prepare_shelf(
                server,
                rows.iter().take(PAGE).filter(|row| {
                    uuid(row, "Id").is_some_and(|id| chunk.contains(&id) && !seen.contains(&id))
                }),
            )?;
            for row in rows.iter().take(PAGE) {
                if let Some(id) = uuid(row, "Id")
                    && chunk.contains(&id)
                    && seen.insert(id)
                {
                    if !visibility.permits(row) {
                        withdrawn(id);
                        continue;
                    }
                    candidates.push((id, row.clone()));
                }
            }
        }
        let missing = visibility.confirm_titles(server, candidates.iter().map(|(id, _)| *id))?;
        for (id, row) in candidates {
            if missing.contains(&id) {
                withdrawn(id);
            } else {
                result.extend(profile.project(&row, visibility, id));
            }
        }
        for row in &mut result {
            if let Some(copy) = self.copy_fallback(row) {
                row["verifiedPath"] = copy["verifiedPath"].clone();
            }
        }
        result.sort_by_key(|r| std::cmp::Reverse(r["lastPlayed"].as_u64()));
        if result
            .iter()
            .any(|r| r["kind"] == "Episode" && r["played"] == true)
        {
            match profile.next_up(server, visibility, &result, &seen) {
                Ok(next) => result.extend(next),
                Err(Failure::Expired) => return Err(Failure::Expired),
                Err(_) => {} // A missing NextUp shelf must not hide playback history.
            }
        }
        Ok(json!({"items":result}))
    }

    /// The shell gave this stream back or opens another one. A player that is late with its last
    /// word finds nothing to write to: the same film may be open again by then.
    pub(super) fn forget_streams(&self, stream: Option<String>) {
        if let Some(stream) = stream {
            self.places.with(|kept| kept.forget_stream(&stream));
        }
    }

    /// Show the places kept here in rows of a catalogue, for a device that lists its own.
    pub(super) fn show_places<'a>(&self, rows: impl IntoIterator<Item = &'a mut Value>) {
        let Some(pages) = self.pages() else {
            return;
        };
        for row in rows {
            if let Some(id) = uuid(row, "id") {
                pages.show_place(row, id);
            }
        }
    }

    /// Every title that has a place here, also one that was seen to its end.
    pub(super) fn seen_here(&self) -> HashSet<Uuid> {
        let pages = self.pages();
        let ids = pages.map(|pages| pages.missing(&HashSet::new()));
        ids.into_iter().flatten().collect()
    }

    /// Titles that were watched here, the last one first.
    pub(super) fn watched_here(
        &self,
        server: &Server,
        visibility: &Visibility,
    ) -> Result<Vec<Marked>, Failure> {
        self.marked_here(server, visibility, &HashSet::new(), |_| true)
    }

    /// Titles that were begun here and that `listed` does not have, as rows of a catalogue. The
    /// server hears of no place that is kept here, so it does not list them to go on with.
    pub(super) fn begun_here(
        &self,
        server: &Server,
        visibility: &Visibility,
        listed: &HashSet<Uuid>,
    ) -> Result<Vec<Value>, Failure> {
        let begun = |mark: &store::Mark| !mark.finished && mark.position > 0.0;
        let titles = self.marked_here(server, visibility, listed, begun)?;
        Ok(titles.into_iter().map(|title| title.row).collect())
    }

    fn marked_here(
        &self,
        server: &Server,
        visibility: &Visibility,
        listed: &HashSet<Uuid>,
        wanted: impl Fn(&store::Mark) -> bool,
    ) -> Result<Vec<Marked>, Failure> {
        let Some(pages) = self.pages() else {
            return Ok(Vec::new());
        };
        let mut begun: Vec<_> = pages
            .missing(listed)
            .into_iter()
            .filter_map(|id| pages.latest(id))
            .filter(|mark| wanted(mark) && pages.kept(mark.when))
            .collect();
        begun.sort_by_key(|mark| std::cmp::Reverse(mark.when));
        begun.truncate(PAGE);
        if begun.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<_> = begun
            .iter()
            .map(|mark| mark.item.simple().to_string())
            .collect();
        let reply = server.get(
            "/Items",
            &[
                ("ids", &ids.join(",")),
                ("enableUserData", "true"),
                ("fields", super::fields(true)),
                ("collapseBoxSetItems", "false"),
                ("limit", &PAGE.to_string()),
            ],
        )?;
        let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
        visibility.prepare_shelf(server, rows.iter().take(PAGE))?;
        let mut titles: Vec<_> = begun
            .iter()
            .filter_map(|mark| {
                // The server answers in an order of its own.
                let item = mark.item;
                let listed = |row: &&Value| uuid(row, "Id") == Some(item);
                let title = rows.iter().take(PAGE).find(listed)?;
                let row = pages.project(title, visibility, item)?;
                let show = uuid(title, "SeriesId");
                Some(Marked { item, show, row })
            })
            .collect();
        titles.sort_by_key(|title| std::cmp::Reverse(title.row["lastPlayed"].as_u64()));
        Ok(titles)
    }

    /// Whether the content policy got through and named where the places are.
    pub(super) fn settled(&self) -> bool {
        self.places.with(|kept| kept.profile.is_some())
    }

    pub(super) fn writable(&self) -> bool {
        !self.private
            && self
                .places
                .with(|kept| kept.profile.as_ref().is_some_and(store::Profile::writable))
    }

    pub(super) fn configure_sync(
        &mut self,
        enabled: bool,
        ask: Option<u64>,
    ) -> Result<Value, Failure> {
        self.places.with(|kept| kept.configure_sync(enabled, ask))
    }

    pub(super) fn clear(&mut self) -> Result<Value, Failure> {
        self.places.with(|kept| {
            let watched = kept.active.iter().filter(|open| open.observed_playing);
            let watched = watched.map(|open| open.stream.as_str());
            super::films::keep_out(watched.chain(kept.unseen.keys().map(String::as_str)));
            kept.start_over();
            kept.profile
                .as_mut()
                .ok_or(Failure::InvalidRequest)?
                .clear()?;
            Ok(json!({}))
        })
    }

    pub(super) fn retain(&mut self, days: u16) -> Result<Value, Failure> {
        self.places.with(|kept| {
            kept.profile
                .as_mut()
                .ok_or(Failure::InvalidRequest)?
                .retain(days)?;
            Ok(json!({}))
        })
    }

    pub(super) fn redact(&self, reply: &mut Value) {
        if !self.private {
            return;
        }
        for item in reply["items"].as_array_mut().into_iter().flatten() {
            item["position"] = 0.0.into();
            item["progress"] = 0.0.into();
            if let Some(fields) = item.as_object_mut() {
                for key in ["lastPlayed", "played", "favorite", "positionEdition"] {
                    fields.remove(key);
                }
            }
        }
    }
}

impl store::Pages {
    fn project(&self, row: &Value, visibility: &Visibility, id: Uuid) -> Option<Value> {
        if !visibility.permits(row) {
            return None;
        }
        let mut item = discover::project(row, true, visibility)?;
        self.show_place(&mut item, id);
        if !self.kept(item["lastPlayed"].as_u64()?) {
            return None;
        }
        self.identify(&mut item, id, uuid(row, "SeriesId"));
        Some(item)
    }

    /// The place kept here, when the server knows no later one.
    fn show_place(&self, item: &mut Value, id: Uuid) {
        let remote = item["lastPlayed"].as_u64().unwrap_or(0);
        if let Some(local) = self.latest(id).filter(|m| m.when >= remote) {
            item["lastPlayed"] = local.when.into();
            item["played"] = local.finished.into();
            item["position"] = local.position.into();
            if let Some(fields) = item.as_object_mut() {
                fields.remove("positionEdition");
            }
            item["duration"] = local.duration.into();
            item["progress"] = (local.position / local.duration).clamp(0.0, 1.0).into();
            item["previewFrom"] = local.preview.into();
            item["device"] = "Mac".into();
            if item["multiple"] == true && !local.finished {
                item["edition"] = local.revision.as_str().into();
            }
        } else if item["multiple"] == true {
            // UserData cannot identify the edition to which this point belongs.
            item["position"] = 0.0.into();
            item["progress"] = 0.0.into();
        }
    }

    fn identify(&self, item: &mut Value, id: Uuid, series: Option<Uuid>) {
        item["remoteID"] = self.key(id).into();
        if let Some(series) = series {
            item["seriesID"] = self.key(series).into();
        }
    }

    fn next_up(
        &self,
        server: &Server,
        visibility: &Visibility,
        history: &[Value],
        seen: &HashSet<Uuid>,
    ) -> Result<Vec<Value>, Failure> {
        let reply = server.get(
            "/Shows/NextUp",
            &[
                ("enableUserData", "true"),
                ("enableResumable", "false"),
                ("enableRewatching", "false"),
                ("fields", super::fields(true)),
                ("limit", &PAGE.to_string()),
            ],
        )?;
        let mut result = Vec::new();
        let mut series = HashSet::new();
        let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
        let watched: HashSet<_> = history
            .iter()
            .filter(|item| item["played"] == true)
            .filter_map(|item| item["seriesID"].as_str())
            .collect();
        visibility.prepare_shelf(
            server,
            rows.iter().take(PAGE).filter(|row| {
                row["Type"] == "Episode"
                    && row["UserData"]["LastPlayedDate"].is_null()
                    && uuid(row, "SeriesId")
                        .is_some_and(|parent| watched.contains(self.key(parent).as_str()))
            }),
        )?;
        for row in rows.iter().take(PAGE) {
            let (Some(id), Some(parent)) = (uuid(row, "Id"), uuid(row, "SeriesId")) else {
                continue;
            };
            if row["Type"] != "Episode"
                || !visibility.permits(row)
                || seen.contains(&id) && !row["UserData"]["LastPlayedDate"].is_null()
            {
                continue;
            }
            let Some(mut next) = discover::project(row, true, visibility) else {
                continue;
            };
            self.identify(&mut next, id, Some(parent));
            let Some(latest) = history
                .iter()
                .find(|item| item["seriesID"] == next["seriesID"])
            else {
                continue;
            };
            if latest["played"] == true
                && next["played"] != true
                && next["position"] == 0.0
                && next["lastPlayed"].is_null()
                && field(&next, "id")? != field(latest, "id")?
                && series.insert(parent)
            {
                // Ranking only. This row must never be presented as a viewing.
                next["nextEpisode"] = true.into();
                next["lastPlayed"] = latest["lastPlayed"].clone();
                result.push(next);
            }
        }
        Ok(result)
    }
}

impl Viewing {
    // NextUp can still point at the just-completed episode when sharing is
    // off. Ask Jellyfin for precisely the current episode and its successor.
    pub(super) fn following(
        &self,
        server: &Server,
        visibility: &Visibility,
        id: &str,
    ) -> Result<Value, Failure> {
        let item = Uuid::parse_str(id).map_err(|_| Failure::InvalidRequest)?;
        let profile = self.pages().ok_or(Failure::InvalidRequest)?;
        let mark = profile
            .latest(item)
            .filter(|mark| mark.finished)
            .ok_or(Failure::InvalidRequest)?;
        let info = server.get(
            "/Items",
            &[
                ("ids", &item.simple().to_string()),
                ("fields", super::fields(true)),
                ("limit", "1"),
            ],
        )?;
        let current = &info["Items"][0];
        if uuid(current, "Id") != Some(item) || current["Type"] != "Episode" {
            return Err(Failure::InvalidReply);
        }
        visibility.prepare(server, std::slice::from_ref(current))?;
        if !visibility.permits(current) {
            return Err(Failure::InvalidReply);
        }
        let series = uuid(current, "SeriesId").ok_or(Failure::InvalidReply)?;
        let episodes = server.get(
            &format!("/Shows/{}/Episodes", series.simple()),
            &[
                ("startItemId", &item.simple().to_string()),
                ("limit", "2"),
                ("enableUserData", "true"),
                ("isMissing", "false"),
                ("fields", super::fields(true)),
            ],
        )?;
        let rows = episodes["Items"].as_array().ok_or(Failure::InvalidReply)?;
        let [anchor, next] = rows.as_slice() else {
            return Ok(json!({"items":[]}));
        };
        let Some(next_id) = uuid(next, "Id") else {
            return Ok(json!({"items":[]}));
        };
        if uuid(anchor, "Id") != Some(item)
            || next_id == item
            || uuid(next, "SeriesId") != Some(series)
            || next["Type"] != "Episode"
            || next["UserData"]["Played"] == true
            || next["UserData"]["PlaybackPositionTicks"]
                .as_u64()
                .unwrap_or(0)
                > 0
            || profile.latest(next_id).is_some()
        {
            return Ok(json!({"items":[]}));
        }
        visibility.prepare_shelf(server, [next])?;
        if !visibility.permits(next) {
            return Ok(json!({"items":[]}));
        }
        let mut projected =
            discover::project(next, true, visibility).ok_or(Failure::InvalidReply)?;
        profile.identify(&mut projected, next_id, Some(series));
        projected["nextEpisode"] = true.into();
        projected["lastPlayed"] = mark.when.into();
        Ok(json!({"items":[projected]}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The document was read for the new policy, and is not in use yet.
    #[test]
    fn a_consent_that_is_taken_back_beside_the_reading_of_the_document_stays_back() {
        let dir = tempfile::tempdir().unwrap();
        let read = || store::Profile::load("account", dir.path().to_owned(), 0);
        let mut viewing = Viewing::default();
        viewing.go_on(read());
        assert_eq!(viewing.configure_sync(true, None).unwrap()["sync"], true);
        viewing.hold(false);
        let from_before = read();
        assert!(from_before.sync_enabled());
        let reply = viewing
            .places
            .ahead(br#"{"action":"consent","enabled":false}"#);
        assert_eq!(reply, Some(json!({"sync":false})));
        assert_eq!(viewing.go_on(from_before)["sync"], false);
        assert!(!read().sync_enabled());
    }
}
