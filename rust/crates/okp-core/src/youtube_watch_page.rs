//! What a public `/youtubei/v1/next` reply says about the video itself: the
//! description, the channel, the date and the counts.
//!
//! The signed-in player reply names none of them (#1407), and a video played
//! from the replay cache has no player reply at all.

use serde_json::Value;

use crate::media_formats::percent_decode_lenient;
use crate::youtube_access::{YoutubeVideo, YoutubeVideoDetails};

/// The page `page_url` with everything `next` tells about it.
pub(crate) fn from_next_reply(
    page_url: &str,
    video_id: &str,
    next: &Value,
) -> Option<YoutubeVideo> {
    let sections = next
        .pointer("/contents/twoColumnWatchNextResults/results/results/contents")?
        .as_array()?;
    let section = |name: &str| sections.iter().find_map(|item| item.get(name));
    let primary = section("videoPrimaryInfoRenderer");
    let secondary = section("videoSecondaryInfoRenderer")?;
    let description = secondary.get("attributedDescription").and_then(full_text);
    let details = YoutubeVideoDetails {
        channel: secondary
            .pointer("/owner/videoOwnerRenderer")
            .and_then(|owner| {
                owner.get("title").and_then(plain_text).or_else(|| {
                    let names = owner.pointer("/attributedTitle/content")?.as_str()?;
                    Some(names.to_owned())
                })
            }),
        published: primary
            .and_then(|primary| plain_text(primary.get("dateText")?))
            .and_then(|text| date(&text)),
        view_count: primary
            .and_then(|primary| {
                plain_text(primary.pointer("/viewCount/videoViewCountRenderer/viewCount")?)
            })
            .and_then(|text| count(text.strip_suffix(" views").or(text.strip_suffix(" view"))?)),
        like_count: primary
            .and_then(|primary| primary.get("videoActions"))
            .and_then(like_count),
        categories: Vec::new(),
        tags: Vec::new(),
    };
    YoutubeVideo::from_page(page_url, Some(video_id), description.as_deref())
        .map(|video| video.with_details(details))
}

fn plain_text(value: &Value) -> Option<String> {
    if let Some(text) = value.get("simpleText").and_then(Value::as_str) {
        return Some(text.trim().to_owned());
    }
    let runs = value.get("runs")?.as_array()?;
    let text: String = runs
        .iter()
        .filter_map(|run| run.get("text")?.as_str())
        .collect();
    Some(text.trim().to_owned())
}

fn count(text: &str) -> Option<u64> {
    text.trim().replace(',', "").parse().ok()
}

/// `Oct 31, 2026`, also after `Premiered` or `Streamed live on`.
fn date(text: &str) -> Option<String> {
    let mut words = text.split_whitespace().rev();
    let year: u32 = words.next()?.parse().ok()?;
    let day: u32 = words.next()?.strip_suffix(',')?.parse().ok()?;
    let name = words.next()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|month| *month == name)?
        + 1;
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// The exact number is only in the button's accessibility text.
fn like_count(actions: &Value) -> Option<u64> {
    match actions {
        Value::String(text) => count(
            text.strip_prefix("like this video along with ")?
                .split_whitespace()
                .next()?,
        ),
        Value::Array(items) => items.iter().find_map(like_count),
        Value::Object(map) => map.values().find_map(like_count),
        _ => None,
    }
}

/// The creator's text. YouTube shortens the links it shows
/// (`https://example.com/a-long-na...`), so put the real addresses back.
fn full_text(description: &Value) -> Option<String> {
    let content = description.get("content")?.as_str()?;
    // The offsets count UTF-16 units.
    let units: Vec<u16> = content.encode_utf16().collect();
    let mut links: Vec<(usize, usize, String)> = description
        .get("commandRuns")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|run| {
            let start = usize::try_from(run.get("startIndex")?.as_u64()?).ok()?;
            let end = start.checked_add(usize::try_from(run.get("length")?.as_u64()?).ok()?)?;
            let shown = String::from_utf16_lossy(units.get(start..end)?);
            let command = run.pointer("/onTap/innertubeCommand")?;
            let target = link_target(command, &shown)?;
            let lead = &shown[..shown.len() - shown.trim_start().len()];
            let tail = &shown[shown.trim_end().len()..];
            Some((start, end, format!("{lead}{target}{tail}")))
        })
        .collect();
    links.sort_by_key(|(start, _, _)| *start);
    let mut text = String::with_capacity(content.len());
    let mut at = 0;
    for (start, end, url) in links {
        if start < at {
            continue;
        }
        text.push_str(&String::from_utf16_lossy(&units[at..start]));
        text.push_str(&url);
        at = end;
    }
    text.push_str(&String::from_utf16_lossy(&units[at..]));
    Some(text)
}

/// Where a link leads. `None` keeps the shown text: a timestamp, a hashtag or
/// a channel's name.
fn link_target(command: &Value, shown: &str) -> Option<String> {
    if let Some(url) = command.pointer("/urlEndpoint/url").and_then(Value::as_str) {
        let Some((_, query)) = url.split_once("youtube.com/redirect?") else {
            return Some(url.to_owned());
        };
        let target = query.split('&').find_map(|pair| pair.strip_prefix("q="))?;
        return String::from_utf8(percent_decode_lenient(target)).ok();
    }
    let video = command.pointer("/watchEndpoint/videoId")?.as_str()?;
    let shown = shown.trim_start();
    (shown.starts_with('•') || shown.starts_with("http"))
        .then(|| format!("https://www.youtube.com/watch?v={video}"))
}
