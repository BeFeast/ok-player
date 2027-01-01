//! Music is a read-only grant for one original recording. It has no video
//! history, subtitle, export or preview capabilities. Keep the active song and
//! one look-ahead independent of which album the listener is inspecting.
use super::*;
use std::collections::{HashSet, VecDeque};

#[derive(Default)]
pub(in crate::jellyfin) struct Music {
    /// What was started from an album, or another folder of songs, lives as long as its scope.
    scopes: HashMap<Uuid, Arc<()>>,
    handoffs: VecDeque<(Uuid, Handoff)>,
    /// By the album and the song: the same song of another album is another row.
    // A private request for the same song must never overwrite a public grant or inherit its pin.
    queued: HashMap<(Uuid, Uuid, bool), String>,
}

// A playlist can outlive a view and revisit a song. Only retain a lookup key,
// never a range response or a strong reference to the account.
#[derive(Clone)]
pub(super) struct Song {
    pub(super) account_closed: bool,
    edition: Option<String>,
    profile: Option<String>,
    scope: Weak<()>,
    server: Weak<Server>,
    pub(super) item: Uuid,
    pub(super) title: String,
    pub(super) album: Uuid,
}

impl Song {
    /// The viewer has signed out. The row keeps its title until `logout` has its turn.
    pub(super) fn is_left(&self) -> bool {
        self.server.upgrade().is_none_or(|it| it.stopped())
    }
}

static SONGS: LazyLock<Mutex<HashMap<String, Song>>> = LazyLock::new(Default::default);

pub(super) fn song(location: &str) -> Option<Song> {
    SONGS.lock().ok()?.get(location).cloned()
}

pub(super) fn resume_pin(location: &str) -> Option<ResumeRef> {
    let song = song(location)?;
    if song.account_closed || song.scope.upgrade().is_none() || song.server.upgrade()?.stopped() {
        return None;
    }
    let edition = song.edition.map_or_else(
        || ALBUM_ORIGINAL.to_owned(),
        |id| format!("{ALBUM_FILE}{id}"),
    );
    Some((song.profile?, song.item, edition))
}

impl Drop for Music {
    fn drop(&mut self) {
        let mut songs = SONGS.lock().unwrap_or_else(PoisonError::into_inner);
        for location in self.queued.values() {
            songs.remove(location);
        }
    }
}

pub(super) fn open(location: &str) -> Option<Pending> {
    let song = song(location)?;
    let server = song.server.upgrade().filter(|_| !song.is_left())?;
    let result = original(&server, song.item, song.edition.as_deref(), song.scope);
    let closed = matches!(result, Err(Failure::AccountClosed));
    let mut songs = SONGS.lock().ok()?;
    let queued = songs.get_mut(location)?;
    queued.account_closed = closed;
    let (source, _) = result.ok()?;
    queued.edition = Some(source.version.clone());
    Some(recording(source, &song.title))
}

pub(super) fn container(raw: &str) -> Option<String> {
    if raw.len() > 128 {
        return None;
    }
    let name = raw.trim().to_ascii_lowercase();
    match name.as_str() {
        "flac" | "mp3" | "m4a" | "aac" | "wav" | "ogg" | "opus" | "wv" | "aiff" | "ape" | "wma"
        | "mka" => Some(name),
        "wavpack" => Some("wv".into()),
        _ if canonical_container(&name).as_deref() == Some("mp4") => Some("m4a".into()),
        _ => None,
    }
}

impl Music {
    /// The account may not open these folders any more: the songs that were started from them end.
    pub(in crate::jellyfin) fn close(&mut self, closed: &HashSet<Uuid>) {
        self.scopes.retain(|album, _| !closed.contains(album));
        self.handoffs.retain(|(album, _)| !closed.contains(album));
        let mut songs = SONGS.lock().unwrap_or_else(PoisonError::into_inner);
        self.queued.retain(|_, location| {
            let ends = songs
                .get(location)
                .is_none_or(|song| closed.contains(&song.album));
            if ends {
                songs.remove(location);
            }
            !ends
        });
    }

    pub(in crate::jellyfin) fn queue(
        &mut self,
        server: &Arc<Server>,
        album: Uuid,
        tracks: Vec<&Value>,
        ids: Vec<Uuid>,
        profile: Option<String>,
    ) -> Result<Value, Failure> {
        let titles = tracks
            .into_iter()
            .filter_map(|row| {
                Some((
                    Uuid::parse_str(row["id"].as_str()?).ok()?,
                    row["title"].as_str()?,
                ))
            })
            .collect::<HashMap<_, _>>();
        if ids.is_empty()
            || ids.len() > titles.len()
            || ids.iter().any(|id| !titles.contains_key(id))
            || self.queued.len()
                + ids
                    .iter()
                    .filter(|id| !self.queued.contains_key(&(album, **id, profile.is_some())))
                    .count()
                > 16384
        {
            return Err(Failure::InvalidRequest);
        }
        let scope = Arc::downgrade(self.scopes.entry(album).or_default());
        let mut songs = SONGS.lock().unwrap_or_else(PoisonError::into_inner);
        let mut streams = Vec::with_capacity(ids.len());
        for item in ids {
            let key = self
                .queued
                .entry((album, item, profile.is_some()))
                .or_insert_with(|| format!("{PREFIX}{}/Music.audio", Uuid::new_v4().simple()));
            let edition = songs.get(key).and_then(|song| song.edition.clone());
            songs.insert(
                key.clone(),
                Song {
                    account_closed: false,
                    edition,
                    profile: profile.clone(),
                    scope: scope.clone(),
                    server: Arc::downgrade(server),
                    item,
                    album,
                    title: clean_title(titles[&item]),
                },
            );
            streams.push(key.clone());
        }
        Ok(json!({"streams":streams}))
    }

    pub(in crate::jellyfin) fn prepare(
        &mut self,
        server: &Arc<Server>,
        album: Uuid,
        item: Uuid,
        row: &Value,
        edition: Option<&str>,
    ) -> Result<Value, Failure> {
        let title = super::super::field(row, "title")?;
        let scope = Arc::downgrade(self.scopes.entry(album).or_default());
        let (source, extension) = original(server, item, edition, scope)?;
        let location = format!("{PREFIX}{}/Music.{extension}", Uuid::new_v4().simple());
        pending().insert(location.clone(), recording(source, title));
        self.handoffs
            .push_back((album, Handoff(location.clone(), None)));
        if self.handoffs.len() > 2 {
            self.handoffs.pop_front();
        }
        Ok(json!({"stream":location, "canResume":false}))
    }
}

fn original(
    server: &Arc<Server>,
    item: Uuid,
    edition: Option<&str>,
    scope: Weak<()>,
) -> Result<(Original, String), Failure> {
    let info = server.playback_info(item)?;
    let sources = info["MediaSources"]
        .as_array()
        .ok_or(Failure::InvalidReply)?;
    // Do not silently substitute a different edition or play a transcode.
    let version = edition
        .or_else(|| sources.iter().find_map(direct_source_id))
        .ok_or(Failure::NoDirectPlay)?;
    let mut matching = sources.iter().filter(|source| source["Id"] == version);
    let original = matching.next().ok_or(Failure::NoDirectPlay)?;
    if matching.next().is_some() || direct_source_id(original).is_none() {
        return Err(Failure::NoDirectPlay);
    }
    let extension = original["Container"]
        .as_str()
        .and_then(container)
        .ok_or(Failure::NoDirectPlay)?;
    if !original["MediaStreams"].as_array().is_some_and(|streams| {
        streams
            .iter()
            .any(|s| s["Type"] == "Audio" && s["IsExternal"] != true)
    }) {
        return Err(Failure::NoDirectPlay);
    }

    let probe = server.media_range(item, version, MediaRoute::Music, 0, 0, None)?;
    let length = content_length(&probe, 0, 0)?;
    let validator = probe.headers().get("ETag").cloned();
    read_body(probe, 1)?;
    let source = Original {
        grant: Grant::Music(scope),
        server: Arc::downgrade(server),
        item,
        version: version.into(),
        item_chapters: false,
        embedded_audio: true,
        length,
        validator,
    };
    Ok((source, extension))
}

fn clean_title(title: &str) -> String {
    title
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect()
}

fn recording(source: Original, title: &str) -> Pending {
    Pending {
        leave: None,
        verified_scenes: false,
        first_range: None,
        source,
        subtitles: Default::default(),
        audio: Vec::new(),
        initial: options::Initial {
            // Embedded album art must not turn a song into a video window.
            options: vec![("vid", "no".into())],
            ..Default::default()
        },
        title: clean_title(title),
        created: Instant::now(),
    }
}
