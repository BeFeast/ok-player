//! What a public `/youtubei/v1/next` reply says about the video itself: the
//! description, the channel, the date and the counts.
//!
//! The signed-in player reply names none of them (#1407), and a video played
//! from the replay cache has no player reply at all.

use serde_json::Value;

use crate::media_formats::percent_decode_lenient;
use crate::youtube_access::{YoutubeVideo, YoutubeVideoDetails, contains_private_locator};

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
        channel_url: secondary
            .pointer(
                "/owner/videoOwnerRenderer/title/runs/0/navigationEndpoint/browseEndpoint/browseId",
            )
            .and_then(Value::as_str)
            .map(str::to_owned),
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
            // One such address would withhold the whole description.
            let target =
                link_target(command, &shown).filter(|url| !contains_private_locator(url))?;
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
    if !shown.starts_with('•') && !shown.starts_with("http") {
        return None;
    }
    let start = command
        .pointer("/watchEndpoint/startTimeSeconds")
        .and_then(Value::as_u64)
        .filter(|seconds| *seconds > 0)
        .map(|seconds| format!("&t={seconds}s"))
        .unwrap_or_default();
    Some(format!("https://www.youtube.com/watch?v={video}{start}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PAGE: &str = "https://www.youtube.com/watch?v=fixture1407";

    fn reply(primary: Value, secondary: Value) -> Value {
        json!({ "contents": { "twoColumnWatchNextResults": { "results": { "results": {
            "contents": [
                { "videoPrimaryInfoRenderer": primary },
                { "videoSecondaryInfoRenderer": secondary }
            ]
        } } } } })
    }

    #[test]
    fn page_facts_come_from_the_public_reply() {
        let next = reply(
            json!({
                "dateText": { "simpleText": "Premiered Oct 3, 2026" },
                "viewCount": { "videoViewCountRenderer": {
                    "viewCount": { "simpleText": "2,323,066 views" }
                } },
                "videoActions": { "buttons": [
                    { "accessibilityText": "Dislike this video" },
                    { "accessibilityText": "like this video along with 19,625 other people" }
                ] }
            }),
            json!({
                "owner": { "videoOwnerRenderer": { "title": { "runs": [{
                    "text": "Channel",
                    "navigationEndpoint": { "browseEndpoint": {
                        "browseId": "UCaaaaaaaaaaaaaaaaaaaaaa"
                    } }
                }] } } },
                "attributedDescription": { "content": "Text" }
            }),
        );
        let video = from_next_reply(PAGE, "fixture1407", &next).unwrap();
        assert_eq!(video.page_url, PAGE);
        assert_eq!(video.description.as_deref(), Some("Text"));
        assert_eq!(video.details.channel.as_deref(), Some("Channel"));
        assert_eq!(
            video.details.channel_url.as_deref(),
            Some("https://www.youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(video.details.published.as_deref(), Some("2026-10-03"));
        assert_eq!(video.details.view_count, Some(2_323_066));
        assert_eq!(video.details.like_count, Some(19_625));
        assert!(from_next_reply(PAGE, "fixture1408", &next).is_none());
        assert!(from_next_reply(PAGE, "fixture1407", &json!({})).is_none());
    }

    #[test]
    fn what_the_reply_words_differently_is_left_out() {
        let next = reply(
            json!({
                "dateText": { "simpleText": "Streamed live 5 hours ago" },
                "viewCount": { "videoViewCountRenderer": {
                    "viewCount": { "simpleText": "1,234 watching now" }
                } }
            }),
            json!({ "owner": { "videoOwnerRenderer": {
                "attributedTitle": { "content": "One and Two" }
            } } }),
        );
        let video = from_next_reply(PAGE, "fixture1407", &next).unwrap();
        assert_eq!(video.description, None);
        assert_eq!(video.details.channel.as_deref(), Some("One and Two"));
        assert_eq!(video.details.published, None);
        assert_eq!(video.details.view_count, None);
        assert_eq!(video.details.like_count, None);
    }

    #[test]
    fn shortened_links_get_their_addresses_back() {
        // The emoji is two UTF-16 units, which is what YouTube counts in.
        let content = "\u{1F534} Site: https://example.org/a-lo...\n  \u{2022} Other video  \n0:42 Start #tag";
        let run = |shown: &str, command: Value| {
            let start = content[..content.find(shown).unwrap()]
                .encode_utf16()
                .count();
            json!({
                "startIndex": start,
                "length": shown.encode_utf16().count(),
                "onTap": { "innertubeCommand": command }
            })
        };
        let description = json!({ "content": content, "commandRuns": [
            run("0:42", json!({ "watchEndpoint": { "videoId": "fixture1407" } })),
            run("  \u{2022} Other video  ", json!({ "watchEndpoint": { "videoId": "fixture1408" } })),
            run("https://example.org/a-lo...", json!({ "urlEndpoint": { "url":
                "https://www.youtube.com/redirect?event=video_description&redir_token=x&q=https%3A%2F%2Fexample.org%2Fa-long-name%3Fa%3D1%26b%3D2&v=fixture1407"
            } })),
            run("#tag", json!({ "browseEndpoint": { "browseId": "FEhashtag" } })),
        ] });
        assert_eq!(
            full_text(&description).as_deref(),
            Some(
                "\u{1F534} Site: https://example.org/a-long-name?a=1&b=2\n  \
                 https://www.youtube.com/watch?v=fixture1408  \n0:42 Start #tag"
            )
        );
        let broken = json!({ "content": "Short", "commandRuns": [
            { "startIndex": 3, "length": 90, "onTap": { "innertubeCommand": {
                "urlEndpoint": { "url": "https://example.org" } } } }
        ] });
        assert_eq!(full_text(&broken).as_deref(), Some("Short"));
    }

    #[test]
    fn a_link_with_a_private_parameter_does_not_hide_the_description() {
        let shown = "https://example.org/join...";
        let next = reply(
            json!({}),
            json!({ "attributedDescription": { "content": shown, "commandRuns": [{
                "startIndex": 0, "length": shown.len(),
                "onTap": { "innertubeCommand": { "urlEndpoint": {
                    "url": "https://example.org/join?token=fixture"
                } } }
            }] } }),
        );
        let video = from_next_reply(PAGE, "fixture1407", &next).unwrap();
        assert_eq!(video.description.as_deref(), Some(shown));
    }

    #[test]
    fn a_link_to_another_video_keeps_its_start_time() {
        let link = |start: u64| {
            let command = json!({ "watchEndpoint": {
                "videoId": "fixture1408", "startTimeSeconds": start
            } });
            link_target(&command, "https://youtu.be/fixtu...").unwrap()
        };
        assert_eq!(
            link(95),
            "https://www.youtube.com/watch?v=fixture1408&t=95s"
        );
        assert_eq!(link(0), "https://www.youtube.com/watch?v=fixture1408");
    }
}
