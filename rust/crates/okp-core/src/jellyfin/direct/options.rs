//! Translate a server stream index to a file-local mpv track ID only after
//! re-reading PlaybackInfo. External streams never count as embedded tracks.
use super::same_file::SameFile;
use super::*;
use crate::jellyfin::subtitle_loader::SubtitleFile;
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::jellyfin) struct Selection {
    revision: String,
    audio: Option<i32>,
    subtitle: Option<i32>,
}

impl Selection {
    pub(in crate::jellyfin) fn pin(revision: String) -> Self {
        Self {
            revision,
            audio: None,
            subtitle: None,
        }
    }

    /// Whether it names a sound, and whether it names subtitles or none of them.
    pub(super) fn names(&self) -> (bool, bool) {
        (self.audio.is_some(), self.subtitle.is_some())
    }
}

/// A subtitle file of the server that was chosen on the page of the film.
#[derive(Clone)]
pub(super) struct PageSubtitle {
    pub(super) index: i32,
    pub(super) language: String,
    name: String,
    pub(super) text: Arc<str>,
    pub(super) format: &'static str,
}

impl PageSubtitle {
    pub(super) fn at(&self, path: String) -> subtitles::Chosen {
        subtitles::Chosen::File {
            path,
            index: self.index,
            language: self.language.clone(),
            name: self.name.clone(),
        }
    }
}

#[derive(Default)]
pub(super) struct Initial {
    pub(super) options: Vec<(&'static str, String)>,
    pub(super) page: Option<PageSubtitle>,
    /// `page` on the disk, for one opening: the stream has it, and it goes with the stream.
    pub(super) file: Option<SubtitleFile>,
    pub(super) chosen: Option<subtitles::Chosen>,
}

fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row[key].as_str().map(str::trim).filter(|s| {
        !s.is_empty()
            && s.len() <= 80
            && !s.contains(['/', '\\', '?', ':'])
            && !s.chars().any(char::is_control)
    })
}

fn choices(source: &Value, kind: &str) -> Vec<Value> {
    let streams = &source["MediaStreams"];
    let audio = audio::choices(streams);
    let subs = subtitles::tracks(streams);
    let names = subtitles::names(streams);
    let mut result = vec![];
    for row in streams
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["Type"] == kind)
    {
        let Some(index) = row["Index"].as_u64().and_then(|i| i32::try_from(i).ok()) else {
            continue;
        };
        let external = row["IsExternal"] == true;
        if external
            && !(if kind == "Audio" {
                Uuid::parse_str(source["Id"].as_str().unwrap_or_default()).is_ok()
                    && audio.iter().any(|a| a.index == index as u32)
            } else {
                subs.iter().any(|s| s.index == index)
            })
        {
            continue;
        }
        if kind == "Subtitle"
            && let Some(name) = names.get(&index)
        {
            // The words of the menus of the player.
            let label = subtitles::label(name);
            result.push(json!({"index":index,"label":label,"external":external}));
            continue;
        }
        let mut parts = vec![
            text(row, "Language")
                .map(|s| crate::track_label::language_name(s).unwrap_or(s).to_owned())
                .unwrap_or_else(|| format!("Track {index}")),
        ];
        if let Some(codec) = text(row, "Codec") {
            parts.push(codec.to_ascii_uppercase());
        }
        if let Some(n) = row["Channels"].as_u64() {
            parts.push(format!("{n} ch"));
        }
        // A film can have ten sounds of one language, and only their names tell them apart.
        if kind == "Audio"
            && let Some(title) = text(row, "Title")
        {
            parts.insert(1, title.to_owned());
        }
        for (key, label) in [
            ("IsForced", "Forced"),
            ("IsDefault", "Default"),
            ("IsExternal", "External"),
        ] {
            if row[key] == true {
                parts.push(label.into());
            }
        }
        let mut choice = json!({"index":index,"label":parts.join(" · "),"external":external});
        if kind == "Audio"
            && let Some(sound) = crate::jellyfin::facts::sound(row)
        {
            choice["sound"] = sound.into();
        }
        result.push(choice);
    }
    result.sort_by_key(|r| r["index"].as_i64());
    result
}

pub(in crate::jellyfin) fn revision(source: &Value, multiple: bool) -> String {
    // Delivery URLs and per-request access parameters can rotate even
    // when the file and its streams have not changed.
    let streams: Vec<_> = source["MediaStreams"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            json!([
                s["Index"],
                s["Type"],
                s["IsExternal"],
                s["Codec"],
                s["Language"],
                s["Title"],
                s["Channels"],
                s["IsForced"],
                s["IsDefault"],
                s["Path"]
            ])
        })
        .collect();
    let projection = json!([
        source["Id"],
        source["ETag"],
        source["Size"],
        source["RunTimeTicks"],
        streams,
        multiple
    ]);
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(Sha256::digest(projection.to_string()))
}

/// `place`: the name of the last place kept in the title. The version it is in says so.
pub(in crate::jellyfin) fn details(
    server: &Server,
    item: Uuid,
    place: Option<&str>,
) -> Result<(Vec<Value>, bool), Failure> {
    let sources = media_sources(server, item)?;
    let (mut versions, multiple) = describe(&sources)?;
    if let Some(place) = place {
        for version in &mut versions {
            let mut same = sources
                .iter()
                .filter(|source| source["Id"] == version["id"]);
            if same.any(|source| SameFile::of(source, multiple).has(place)) {
                version["kept"] = true.into();
            }
        }
    }
    Ok((versions, multiple))
}

/// The edition that plays when nobody chose one.
pub(in crate::jellyfin) fn only_edition(server: &Server, item: Uuid) -> Result<Value, Failure> {
    let sources = media_sources(server, item)?;
    let (mut versions, _) = describe(&sources)?;
    if versions.is_empty() {
        return Err(refusal(&sources));
    }
    if !one_file(&sources) {
        return Err(Failure::NoDirectPlay);
    }
    versions.pop().ok_or(Failure::NoDirectPlay)
}

fn media_sources(server: &Server, item: Uuid) -> Result<Vec<Value>, Failure> {
    let mut reply = server.playback_info(item)?;
    match reply.get_mut("MediaSources").map(Value::take) {
        Some(Value::Array(sources)) => Ok(sources),
        _ => Err(Failure::InvalidReply),
    }
}

fn describe(sources: &[Value]) -> Result<(Vec<Value>, bool), Failure> {
    let multiple = sources.len() > 1;
    let mut versions = Vec::new();
    for source in sources {
        let Some(v) = version(source) else { continue };
        if sources.iter().filter(|s| s["Id"] == v.id).count() != 1 {
            return Err(Failure::InvalidReply);
        }
        let mut label = v.description;
        if let Some(codec) = v
            .streams
            .as_array()
            .and_then(|rows| rows.iter().find(|s| s["Type"] == "Video"))
            .and_then(|v| text(v, "Codec"))
        {
            label.push_str(&format!(" · {}", codec.to_ascii_uppercase()));
        }
        if let Some(rate) = source["Bitrate"].as_u64() {
            label.push_str(&format!(" · {:.1} Mbps", rate as f64 / 1e6));
        }
        versions.push(json!({
            "id":v.id,"label":label,"name":text(source,"Name"),
            "revision":revision(source,multiple),
            "audio":choices(source,"Audio"),"subtitles":choices(source,"Subtitle"),
            "facts":crate::jellyfin::facts::video(source,&v.container)
        }));
    }
    Ok((versions, multiple))
}

/// What `selection` means for this edition, asked before the film is opened.
pub(super) fn chosen(
    server: &Server,
    item: Uuid,
    edition: &str,
    selection: &Selection,
) -> Result<(Initial, Vec<AudioChoice>), Failure> {
    let sources = media_sources(server, item)?;
    let mut found = sources.iter().filter(|source| source["Id"] == edition);
    let source = found.next().ok_or(Failure::NoDirectPlay)?;
    let streams = version(source).ok_or(Failure::NoDirectPlay)?.streams;
    let audio = audio::choices(streams);
    let multiple = sources.len() > 1;
    let initial = resolve(server, item, source, multiple, selection, &audio)?;
    Ok((initial, audio))
}

pub(super) fn resolve(
    server: &Server,
    item: Uuid,
    source: &Value,
    multiple: bool,
    selection: &Selection,
    audio: &[AudioChoice],
) -> Result<Initial, Failure> {
    if revision(source, multiple) != selection.revision {
        return Err(Failure::NoDirectPlay);
    }
    let mut initial = Initial::default();
    for (kind, option, index) in [
        ("Audio", "aid", selection.audio),
        ("Subtitle", "sid", selection.subtitle),
    ] {
        let Some(index) = index else { continue };
        if option == "sid" && index == -1 {
            initial.options.push(("sid", "no".into()));
            initial.chosen = Some(subtitles::Chosen::Off {});
            continue;
        }
        let tracks = choices(source, kind);
        let rows = source["MediaStreams"]
            .as_array()
            .ok_or(Failure::InvalidReply)?;
        if rows.iter().filter(|s| s["Type"] == kind).any(|s| {
            s["Index"]
                .as_i64()
                .is_none_or(|n| n < 0 || n > i32::MAX as i64)
        }) || tracks.windows(2).any(|w| w[0]["index"] == w[1]["index"])
        {
            return Err(Failure::InvalidRequest);
        }
        let track = tracks
            .iter()
            .find(|t| t["index"] == index)
            .ok_or(Failure::InvalidRequest)?;
        let count = tracks
            .iter()
            .filter(|t| {
                t["external"] == false && t["index"].as_i64().is_some_and(|n| n < i64::from(index))
            })
            .count();
        if track["external"] == false {
            initial.options.push((option, (count + 1).to_string()));
            if option == "sid" {
                let id = i64::try_from(count + 1).map_err(|_| Failure::InvalidRequest)?;
                initial.chosen = Some(subtitles::Chosen::Track { id });
            }
        } else if option == "aid" {
            let a = audio
                .iter()
                .find(|a| a.index == index as u32)
                .ok_or(Failure::InvalidRequest)?;
            initial.options.push(("audio-file", a.uri.clone()));
            initial.options.push((
                "aid",
                (1 + tracks.iter().filter(|t| t["external"] == false).count()).to_string(),
            ));
        } else {
            let track = subtitles::tracks(&source["MediaStreams"])
                .into_iter()
                .find(|track| track.index == index)
                .ok_or(Failure::InvalidRequest)?;
            let version = source["Id"].as_str().ok_or(Failure::InvalidRequest)?;
            let result = track.read(server, item, version, Some(&|| !server.stopped()));
            let language = track.language;
            let (format, text) = match result {
                Ok(file) => file,
                Err(error @ (Failure::Expired | Failure::Denied | Failure::AccountClosed)) => {
                    return Err(error);
                }
                // The film is worth more than its subtitle.
                Err(_) => {
                    initial.chosen = Some(subtitles::Chosen::Missing { index, language });
                    continue;
                }
            };
            let page = PageSubtitle {
                index,
                language,
                name: track.name,
                text: text.into(),
                format,
            };
            let path = subtitles::page_file(&page.language, format).ok_or(Failure::Unavailable)?;
            let file = SubtitleFile::write(Path::new(&path), &page.text);
            initial.file = Some(file.map_err(|_| Failure::Unavailable)?);
            initial.options.push(("sub-file", path.clone()));
            initial.options.push((
                "sid",
                (1 + tracks.iter().filter(|t| t["external"] == false).count()).to_string(),
            ));
            initial.chosen = Some(page.at(path));
            initial.page = Some(page);
        }
    }
    Ok(initial)
}
