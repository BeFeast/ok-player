//! Read-only provider search. No POST, server-side downloads or URL handoffs.
use super::subtitles::{subtitle_source, valid_srt};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) fn imdb(location: &str) -> Option<String> {
    let (server, item) = subtitle_source(location)?;
    let data = server
        .get(
            "/Items",
            &[
                ("ids", &item.simple().to_string()),
                ("fields", "ProviderIds"),
                ("enableUserData", "false"),
                ("enableImages", "false"),
            ],
        )
        .ok()?;
    let row = data["Items"]
        .as_array()?
        .iter()
        .find(|r| r["Id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) == Some(item))?;
    let id = row["ProviderIds"]["Imdb"].as_str()?;
    let n = id.strip_prefix("tt")?;
    ((7..=12).contains(&n.len()) && n.bytes().all(|c| c.is_ascii_digit())).then(|| id.to_owned())
}

pub(crate) fn search(location: &str, language: &str) -> Result<Vec<(String, Value)>, &'static str> {
    let (server, item) = subtitle_source(location).ok_or("Playback changed.")?;
    if language.len() != 3 || !language.bytes().all(|b| b.is_ascii_lowercase()) || language == "all"
    {
        return Err("Select a language to check Jellyfin providers.");
    }
    let reply = server
        .get(
            &format!("/Items/{}/RemoteSearch/Subtitles/{language}", item.simple()),
            &[],
        )
        .map_err(|_| "Jellyfin providers unavailable. Check subtitle permissions.")?;
    let rows = reply
        .as_array()
        .ok_or("Jellyfin could not list subtitle releases.")?;
    let mut matches: Vec<_> = rows
        .iter()
        .filter_map(|r| candidate(r, language))
        .take(40)
        .collect();
    matches.sort_by_key(|(_, v)| v["matched"] != true);
    Ok(matches)
}
fn identifier(s: &str) -> bool {
    (1..=1024).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_=".contains(&b))
}
fn candidate(r: &Value, language: &str) -> Option<(String, Value)> {
    let id = r["Id"].as_str()?;
    if !identifier(id)
        || !matches!(
            r["Format"].as_str()?.to_ascii_lowercase().as_str(),
            "srt" | "subrip"
        )
    {
        return None;
    }
    let clean = |v: &Value, fallback: &str| {
        v.as_str()
            .map(str::trim)
            .filter(|s| {
                !s.is_empty() && !s.contains(['/', '\\']) && !s.chars().any(char::is_control)
            })
            .unwrap_or(fallback)
            .chars()
            .take(150)
            .collect::<String>()
    };
    let provider = clean(&r["ProviderName"], "Subtitle provider");
    Some((
        id.into(),
        json!({"provider":format!("Jellyfin · {provider}"),"title":clean(&r["Name"],"SRT subtitles"),
       "matched":r["IsHashMatch"]==true, "language":language}),
    ))
}

pub(crate) fn fetch(location: &str, id: &str) -> Result<String, &'static str> {
    let failed = "Jellyfin could not retrieve this release. Try another or use Scribe.";
    let (server, _) = subtitle_source(location).ok_or(failed)?;
    if !identifier(id) {
        return Err(failed);
    }
    let bytes = server
        .get_bytes(&format!("/Providers/Subtitles/Subtitles/{id}"), &[])
        .map_err(|_| failed)?;
    let s = String::from_utf8(bytes).map_err(|_| failed)?;
    if !valid_srt(&s) || subtitle_source(location).is_none() {
        return Err(failed);
    }
    Ok(crate::srt::without_reversed_cues(&s).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_releases_ignore_paths_and_reject_non_subrip_or_unsafe_ids() {
        let mut r = json!({"Format":"SRT","Name":"fixture","Id":"Ab2_41-2==","ProviderName":"Test","IsHashMatch":true,"Path":"server-only"});
        let (_, v) = candidate(&r, "rus").unwrap();
        assert_eq!(v["matched"], true);
        assert!(!v.to_string().contains("server-only"));
        for id in ["", "../", "a?b", "%2e", "url:443", "a/b"] {
            r["Id"] = id.into();
            assert!(candidate(&r, "eng").is_none());
        }
        r["Id"] = "abc".into();
        r["Format"] = "ass".into();
        assert!(candidate(&r, "eng").is_none());
    }
}
