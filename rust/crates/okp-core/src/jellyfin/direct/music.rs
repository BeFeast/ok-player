//! Music is a read-only grant for one original recording. It has no video
//! history, subtitle, export or preview capabilities. Keep the active song and
//! one look-ahead independent of which album the listener is inspecting.
use super::*;
use std::collections::VecDeque;

#[derive(Default)]
pub(in crate::jellyfin) struct Music {
    scope: Arc<()>,
    handoffs: VecDeque<Handoff>,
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
    pub(in crate::jellyfin) fn prepare(
        &mut self,
        server: &Arc<Server>,
        item: Uuid,
        row: &Value,
        edition: Option<&str>,
    ) -> Result<Value, Failure> {
        let title = super::super::field(row, "title")?;
        let info = server.get(&format!("/Items/{}/PlaybackInfo", item.simple()), &[])?;
        let sources = info["MediaSources"]
            .as_array()
            .ok_or(Failure::InvalidReply)?;
        // Do not silently substitute a different edition or play a transcode.
        let [original] = sources.as_slice() else {
            return Err(Failure::NoDirectPlay);
        };
        let version = direct_source_id(original).ok_or(Failure::NoDirectPlay)?;
        if edition.is_some_and(|expected| expected != version) {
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
            grant: Grant::Music(Arc::downgrade(&self.scope)),
            server: Arc::downgrade(server),
            item,
            version: version.into(),
            item_chapters: false,
            embedded_audio: true,
            length,
            validator,
        };
        let location = format!("{PREFIX}{}/Music.{extension}", Uuid::new_v4().simple());
        pending().insert(
            location.clone(),
            Pending {
                verified_scenes: false,
                source,
                subtitles: Vec::new(),
                audio: Vec::new(),
                initial: options::Initial {
                    // Embedded album art must not turn a song into a video window.
                    options: vec![("vid", "no".into())],
                    ..Default::default()
                },
                title: title
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(300)
                    .collect(),
                created: Instant::now(),
            },
        );
        self.handoffs.push_back(Handoff(location.clone(), None));
        if self.handoffs.len() > 2 {
            self.handoffs.pop_front();
        }
        Ok(json!({"stream":location, "canResume":false}))
    }
}
